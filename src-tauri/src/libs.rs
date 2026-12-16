use std::path::PathBuf;
use std::collections::HashMap;
use serde::Deserialize;
use crate::{file::download_file, version::VersionData};
use std::fs::{self, File};

use crate::progress::ProgressFn;

#[derive(Debug, Deserialize, Clone)]
pub struct Library {
    pub name: String,
    pub downloads: Option<LibraryDownloads>,
    pub rules: Option<Vec<Rule>>,
    pub url: Option<String>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct Rule {
    #[serde(default = "default_allow")]
    pub action: String,
    #[serde(default)]
    pub os: Option<OsRule>,
    #[serde(default)]
    pub features: Option<HashMap<String, serde_json::Value>>,
}

fn default_allow() -> String {
    "allow".to_string()
}

#[derive(Debug, Deserialize, Clone)]
pub struct OsRule {
    /// Real profiles include arch-only rules without a name, and
    /// name-only rules without an arch: both fields are optional.
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub arch: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    pub version: Option<String>,
}

/// Does an OS/arch constraint match this machine? `None`/absent parts
/// always match; present parts must match (arch aliases included).
pub(crate) fn os_rule_matches(name: &Option<String>, arch: &Option<String>) -> bool {
    if let Some(n) = name {
        if n != current_os_name() {
            return false;
        }
    }
    if let Some(a) = arch {
        let mine: &[&str] = if cfg!(target_arch = "x86_64") {
            &["x86_64", "x64", "amd64"]
        } else if cfg!(target_arch = "aarch64") {
            &["aarch64", "arm64"]
        } else if cfg!(target_arch = "x86") {
            &["x86"]
        } else {
            &[]
        };
        if !mine.contains(&a.as_str()) {
            return false;
        }
    }
    true
}

#[derive(Debug, Deserialize, Clone)]
pub struct Artifact {
    pub path: Option<String>,
    pub url: String,
}

#[derive(Debug, Deserialize, Clone)]
pub struct LibraryDownloads {
    pub artifact: Option<Artifact>,
    pub classifiers: Option<HashMap<String, Artifact>>,
}

/// Dedup key for classpath normalization: `group:artifact:classifier`.
/// Same GA+classifier from a later profile (the loader) replaces the
/// earlier (vanilla) entry instead of sitting next to it in `-cp`
/// (duplicate asm/guava classes are a classic Fabric/Forge crash).
/// Classifier is part of the key because e.g. Forge's
/// `forge:...:universal` and `forge:...:client` are different jars
/// that must both stay on the classpath.
pub(crate) fn lib_dedup_key(name: &str) -> String {
    let parts: Vec<&str> = name.split(':').collect();
    if parts.len() >= 2 {
        let classifier = parts.get(3).copied().unwrap_or("");
        format!("{}:{}:{}", parts[0], parts[1], classifier)
    } else {
        name.to_string()
    }
}

pub async fn download_and_collect_lib(
    lib: &Library,
    libraries_dir: &PathBuf,
    http_client: &reqwest::Client,
    natives_dir: &PathBuf,
) -> Option<String> {
    if !should_download_library(&lib.rules) {
        return None;
    }

    if let Some(downloads) = &lib.downloads {
        if let Some(classifiers) = &downloads.classifiers {
            // Older libraries use plain "natives-windows"; newer ones may use
            // arch-specific keys like "natives-windows-x86_64".
            let os_name = current_os_name();
            let mut classifier_keys = vec![format!("natives-{}", os_name)];
            if cfg!(target_arch = "x86_64") {
                classifier_keys.push(format!("natives-{}-x86_64", os_name));
                classifier_keys.push(format!("natives-{}-x64", os_name));
            } else if cfg!(target_arch = "aarch64") {
                classifier_keys.push(format!("natives-{}-arm64", os_name));
                classifier_keys.push(format!("natives-{}-aarch64", os_name));
            }
            for key in &classifier_keys {
                if let Some(native) = classifiers.get(key) {
                    let filename = native.url.split('/').last().unwrap_or("native.jar");
                    let native_jar = libraries_dir.join("natives_downloads").join(filename);
                    if download_file(http_client, &native.url, &native_jar)
                        .await
                        .is_ok()
                    {
                        extract_natives_cached(&native_jar, natives_dir);
                    }
                    break;
                }
            }
        }
    }

    let rel_path = match maven_name_to_path(&lib.name) {
        Some(p) => p,
        None => return None,
    };

    let lib_path = if let Some(downloads) = &lib.downloads {
        if let Some(artifact) = &downloads.artifact {
            if let Some(path_str) = &artifact.path {
                libraries_dir.join(path_str)
            } else {
                libraries_dir.join(&rel_path)
            }
        } else {
            libraries_dir.join(&rel_path)
        }
    } else {
        libraries_dir.join(&rel_path)
    };

    let mut urls = Vec::new();
    if let Some(downloads) = &lib.downloads {
        if let Some(artifact) = &downloads.artifact {
            // Forge's generated client artifact has an empty URL: the jar
            // is produced locally by the installer, never downloaded.
            if !artifact.url.trim().is_empty() {
                urls.push(artifact.url.clone());
            }
        }
    }
    if let Some(base_url) = &lib.url {
        let rel_str = rel_path.to_string_lossy().replace('\\', "/");
        urls.push(format!("{}/{}", base_url.trim_end_matches('/'), rel_str));
    }
    let rel_str = rel_path.to_string_lossy().replace('\\', "/");
    urls.push(format!("https://maven.minecraftforge.net/{}", rel_str));
    urls.push(format!("https://maven.neoforged.net/releases/{}", rel_str));
    urls.push(format!("https://maven.quiltmc.org/repository/release/{}", rel_str));
    urls.push(format!("https://maven.fabricmc.net/{}", rel_str));
    urls.push(format!("https://repo1.maven.org/maven2/{}", rel_str));
    urls.push(format!("https://libraries.minecraft.net/{}", rel_str));

    // NOTE: size>0 + valid-zip, NOT >100: Mojang ships dummy 22-byte
    // empty-zip artifacts for natives-only libraries (e.g.
    // lwjgl-platform in 1.12.2 and older). Those are valid entries;
    // requiring >100 bytes made them look "failed to download" and
    // (with the new fail-fast check) broke every LWJGL2-era version.
    let mut success = false;
    if lib_path.exists() {
        if let Ok(meta) = fs::metadata(&lib_path) {
            if meta.len() > 0 {
                if let Ok(file) = File::open(&lib_path) {
                    if zip::ZipArchive::new(file).is_ok() {
                        success = true;
                    }
                }
            }
        }
    }

    if !success {
        for url in &urls {
            if download_file(http_client, url, &lib_path).await.is_ok() {
                if let Ok(meta) = fs::metadata(&lib_path) {
                    if meta.len() > 0 {
                        if let Ok(file) = File::open(&lib_path) {
                            if zip::ZipArchive::new(file).is_ok() {
                                success = true;
                                break;
                            }
                        }
                    }
                }
            }
        }
    }

    if success {
        Some(lib_path.to_string_lossy().to_string())
    } else {
        None
    }
}

fn current_os_name() -> &'static str {
    if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "macos") {
        "osx"
    } else {
        "linux"
    }
}

fn should_download_library(rules: &Option<Vec<Rule>>) -> bool {
    let Some(rules) = rules else {
        return true;
    };
    if rules.is_empty() {
        return true;
    }
    // Mojang semantics: last matching rule wins. If a library has rules but
    // none of them mention the current OS, it isn't meant for us — unless
    // every rule is a "disallow" (then it applies everywhere else).
    let mut allow = rules.iter().all(|r| r.action != "allow");
    for rule in rules {
        // Feature-gated rules (demo user, custom resolution, ...) are not
        // used by this offline launcher; don't let them flip the result.
        if rule.features.is_some() {
            continue;
        }
        let os_matches = match &rule.os {
            Some(os) => os_rule_matches(&os.name, &os.arch),
            None => true,
        };
        if os_matches {
            allow = rule.action == "allow";
        }
    }
    allow
}

fn maven_name_to_path(name: &str) -> Option<PathBuf> {
    let parts: Vec<&str> = name.split(':').collect();
    if parts.len() >= 3 {
        let group = parts[0].replace('.', "/");
        let artifact = parts[1];
        // Version may carry an "@ext" suffix; a 4th segment is the
        // classifier ("forge:1.21.1-52.1.21:client" -> "...-client.jar").
        let (version, ext) = match parts[2].split_once('@') {
            Some((v, e)) => (v, e),
            None => (parts[2], "jar"),
        };
        let filename = match parts.get(3) {
            Some(classifier) if !classifier.is_empty() => {
                format!("{}-{}-{}.{}", artifact, version, classifier, ext)
            }
            _ => format!("{}-{}.{}", artifact, version, ext),
        };
        Some(
            PathBuf::from(group)
                .join(artifact)
                .join(version)
                .join(filename),
        )
    } else {
        None
    }
}

/// Extract a natives jar unless it was already extracted (per-jar marker
/// file in the natives dir). Re-extracting every native on every launch was
/// a chunk of the startup lag; now it's done once per jar version.
fn extract_natives_cached(jar_path: &PathBuf, target_dir: &PathBuf) {
    let stem = jar_path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "native".to_string());
    let marker = target_dir.join(format!(".extracted_{}", stem));

    let already_done = match (fs::metadata(jar_path), fs::metadata(&marker)) {
        (Ok(jar_meta), Ok(marker_meta)) => match (jar_meta.modified(), marker_meta.modified()) {
            (Ok(jar_time), Ok(marker_time)) => marker_time >= jar_time,
            _ => false,
        },
        _ => false,
    };
    if already_done {
        return;
    }

    if extract_natives(jar_path, target_dir).is_ok() {
        let _ = fs::create_dir_all(target_dir);
        let _ = File::create(&marker);
    }
}

fn extract_natives(
    jar_path: &PathBuf,
    target_dir: &PathBuf,
) -> Result<(), Box<dyn std::error::Error>> {
    let file = File::open(jar_path)?;
    let mut archive = zip::ZipArchive::new(file)?;
    fs::create_dir_all(target_dir)?;

    for i in 0..archive.len() {
        let mut file = match archive.by_index(i) {
            Ok(f) => f,
            Err(_) => continue,
        };
        // Skip directory entries: File::create on a dir path used to abort
        // the whole extraction, leaving native DLLs/.so/.dylib missing and
        // crashing the game with UnsatisfiedLinkError.
        if file.is_dir() {
            continue;
        }
        let name = file.name().to_string();
        if name.starts_with("META-INF") || name.ends_with(".class") {
            continue;
        }
        let out_path = target_dir.join(&name);
        if let Some(parent) = out_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        // Continue past a single bad entry instead of dropping all natives.
        if let Ok(mut outfile) = File::create(&out_path) {
            let _ = std::io::copy(&mut file, &mut outfile);
        }
    }
    Ok(())
}

#[cfg(test)]
mod maven_path_tests {
    use super::{lib_dedup_key, maven_name_to_path};

    #[test]
    fn dedup_key_ignores_version_but_keeps_classifier() {
        assert_eq!(
            lib_dedup_key("org.ow2.asm:asm:9.6"),
            lib_dedup_key("org.ow2.asm:asm:9.7")
        );
        assert_ne!(
            lib_dedup_key("net.minecraftforge:forge:1.21.1-52.1.21:universal"),
            lib_dedup_key("net.minecraftforge:forge:1.21.1-52.1.21:client")
        );
    }

    #[test]
    fn plain_and_classifier_names_map_to_jar_paths() {
        let plain = maven_name_to_path("org.ow2.asm:asm:9.6").unwrap();
        assert!(plain.to_string_lossy().ends_with("asm\\9.6\\asm-9.6.jar")
            || plain.to_string_lossy().ends_with("asm/9.6/asm-9.6.jar"));

        let client = maven_name_to_path("net.minecraftforge:forge:1.21.1-52.1.21:client").unwrap();
        assert!(
            client.to_string_lossy().ends_with("forge-1.21.1-52.1.21-client.jar"),
            "got: {}",
            client.display()
        );
    }
}

/// A library that MUST end up on the classpath (as opposed to a
/// natives-only classifier entry, which is extracted but not added).
/// Missing required libraries used to be skipped silently, so the
/// game launched with a broken classpath and died with a cryptic
/// Java stack trace instead of a readable launcher error.
fn lib_is_required(lib: &Library) -> bool {
    if !should_download_library(&lib.rules) {
        return false;
    }
    match &lib.downloads {
        // Artifact entries (including Forge's locally-generated
        // "client" jar with an empty URL) are required.
        Some(d) => d.artifact.is_some(),
        // No downloads block at all (Fabric/Quilt meta libraries):
        // the jar is fetched from the maven base URL, so it is
        // required too.
        None => true,
    }
}

pub async fn download_minecraft_libraries(
    data: &mut VersionData,
    current_lib_idx: &mut i32,
    progress: ProgressFn<'_>,
    total_libs: &usize,
    seen_libs: &mut HashMap<String, String>,
    libraries_dir: &PathBuf,
    http_client: &reqwest::Client,
    classpath: &mut Vec<String>,
    natives_dir: &PathBuf,
) -> Result<(), String> {
    for lib in &data.libraries {
            *current_lib_idx += 1;
            let lib_name_short = lib.name.split(':').nth(1).unwrap_or("library");
            let pct = 45 + ((*current_lib_idx as f32 / *total_libs as f32) * 25.0) as u32;
            progress(pct.min(70), &format!("Downloading library: {} ({}/{})", lib_name_short, current_lib_idx, total_libs));

            match download_and_collect_lib(lib, libraries_dir, http_client, natives_dir).await {
                Some(path) => {
                    // Classpath normalization by Maven coordinates: vanilla
                    // libs are collected first, loader libs second - on a
                    // GA+classifier collision the later (loader) jar replaces
                    // the earlier entry in place instead of duplicating it.
                    let key = lib_dedup_key(&lib.name);
                    match seen_libs.insert(key, path.clone()) {
                        Some(old_path) => {
                            if let Some(pos) = classpath.iter().position(|p| p == &old_path) {
                                classpath[pos] = path;
                            } else {
                                classpath.push(path);
                            }
                        }
                        None => classpath.push(path),
                    }
                }
                None => {
                    if lib_is_required(lib) {
                        return Err(format!(
                            "Failed to download required library {} (network error, or a locally-generated jar is missing - for Forge/NeoForge try deleting the version folder and launching again)",
                            lib.name
                        ));
                    }
                }
            }
        }
    Ok(())
}
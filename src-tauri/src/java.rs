

use crate::file::download_file;
use crate::dir::{RUNTIMES_DIR, get_dir};
use serde::Deserialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::fs::{self, File};
use std::io::Read;
use flate2::read::GzDecoder;
use tar::Archive;
use sha1::{Digest, Sha1};
use crate::progress::ProgressFn;

/// Mojang's Java runtime index (same document the official
/// launcher polls to learn which runtime build to install).
const JAVA_RUNTIME_INDEX_URL: &str =
    "https://piston-meta.mojang.com/v1/products/java-runtime/2ec0cc96c44e5a76b9c8b7c39df7210883d12871/all.json";

/// Windowless twin of a `java[.exe]` launcher path: on Windows every
/// JDK/JRE ships `javaw.exe` next to `java.exe` - same VM, but a GUI
/// subsystem binary that never allocates a console window, no matter
/// what the parent process looks like. Preferring it for the game and
/// for the Forge/NeoForge installers is what kills the stray black
/// console window users saw at launch (the `CREATE_NO_WINDOW` flag
/// alone was not enough in every parent environment, e.g. a launcher
/// started from `cargo tauri dev`'s terminal). Stdout/stderr pipes
/// still capture the child's output normally under `javaw`.
/// Falls back to the original path when no `javaw` sits beside it
/// (macOS/Linux runtimes have none).
pub fn windowless_java(java_path: &Path) -> PathBuf {
    if cfg!(target_os = "windows") {
        let javaw = java_path.with_file_name("javaw.exe");
        if javaw.exists() {
            return javaw;
        }
    }
    java_path.to_path_buf()
}

/// Component name for a Java major when the version manifest does
/// not carry one (ancient versions, loader profiles).
pub fn component_for_major(major: u32) -> &'static str {
    match major {
        0..=8 => "jre-legacy",
        9..=15 => "jre-legacy",
        16 => "java-runtime-alpha",
        17..=20 => "java-runtime-gamma",
        21..=24 => "java-runtime-delta",
        _ => "java-runtime-epsilon",
    }
}

fn mojang_platform_key() -> &'static str {
    if cfg!(target_os = "windows") {
        if cfg!(target_arch = "aarch64") {
            "windows-arm64"
        } else if cfg!(target_arch = "x86") {
            "windows-x86"
        } else {
            "windows-x64"
        }
    } else if cfg!(target_os = "macos") {
        if cfg!(target_arch = "aarch64") {
            "mac-os-arm64"
        } else {
            "mac-os"
        }
    } else if cfg!(target_arch = "x86") {
        "linux-i386"
    } else {
        "linux"
    }
}

fn java_exe_in(home: &Path) -> PathBuf {
    if cfg!(target_os = "windows") {
        home.join("bin").join("java.exe")
    } else {
        home.join("bin").join("java")
    }
}

/// A component name comes from remote manifests; never let it
/// escape the runtimes folder.
fn safe_component(name: &str) -> Option<String> {
    if name.is_empty()
        || name.contains("..")
        || name.contains('/')
        || name.contains('\\')
        || name.chars().any(|c| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
    {
        None
    } else {
        Some(name.to_string())
    }
}

#[derive(Debug, Deserialize)]
struct RuntimeIndexEntry {
    manifest: RuntimeManifestRef,
}

#[derive(Debug, Deserialize)]
struct RuntimeManifestRef {
    url: String,
    #[allow(dead_code)]
    #[serde(default)]
    sha1: Option<String>,
    #[allow(dead_code)]
    #[serde(default)]
    size: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct RuntimeManifest {
    files: HashMap<String, RuntimeFile>,
}

#[derive(Debug, Deserialize)]
struct RuntimeFile {
    #[serde(rename = "type", default = "default_file_type")]
    kind: String,
    #[serde(default)]
    downloads: Option<HashMap<String, RuntimeDownload>>,
    #[serde(default)]
    executable: bool,
    /// Symlink target for `"type": "link"` entries (unix runtimes).
    #[serde(default)]
    #[allow(dead_code)] // read only under cfg(unix)
    target: Option<String>,
}

fn default_file_type() -> String {
    "file".to_string()
}

#[derive(Debug, Deserialize, Clone)]
struct RuntimeDownload {
    url: String,
    #[serde(default)]
    sha1: Option<String>,
    #[serde(default)]
    size: Option<u64>,
}

fn sha1_hex_of_file(path: &Path) -> Option<String> {
    let mut f = File::open(path).ok()?;
    let mut hasher = Sha1::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        match f.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => hasher.update(&buf[..n]),
            Err(_) => return None,
        }
    }
    Some(hasher.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

fn runtime_file_ok(path: &Path, expected: &RuntimeDownload) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if let Some(size) = expected.size {
        if meta.len() != size {
            return false;
        }
    } else if meta.len() == 0 {
        return false;
    }
    if let Some(sha1) = &expected.sha1 {
        if !sha1.is_empty() {
            return sha1_hex_of_file(path).as_deref() == Some(sha1.as_str());
        }
    }
    true
}

pub async fn ensure_java_runtime(
    client: &reqwest::Client,
    major_version: u32,
    component: Option<&str>,
    progress: ProgressFn<'_>,
) -> Result<PathBuf, Box<dyn std::error::Error + Send + Sync>> {
    let component = component
        .and_then(safe_component)
        .unwrap_or_else(|| component_for_major(major_version).to_string());
    progress(30, &format!("Checking Java {} runtime ({})...", major_version, component));

    let runtimes_dir = get_dir(RUNTIMES_DIR);
    let mojang_home = runtimes_dir.join(&component);
    let mojang_exe = java_exe_in(&mojang_home);
    if mojang_exe.exists() {
        return Ok(mojang_exe);
    }

    // Primary path: Mojang runtime, exactly like the official
    // launcher. Only fall back to the old Adoptium scheme when
    // Mojang has nothing usable for this platform/component or
    // the downloads fail - a fresh Adoptium folder from an older
    // launcher build is still honoured by that fallback, so
    // existing offline installs don't break.
    match ensure_mojang_runtime(client, &component, &mojang_home, progress).await {
        Ok(()) if mojang_exe.exists() => return Ok(mojang_exe),
        Ok(()) => {
            crate::applog::push(format!("[java] Mojang runtime {} finished without java.exe, falling back", component));
        }
        Err(e) => {
            crate::applog::push(format!("[java] Mojang runtime {} unavailable ({e}), falling back to Adoptium/legacy", component));
            progress(33, &format!("Mojang Java {} unavailable ({e}) - using fallback runtime...", major_version));
        }
    }

    ensure_adoptium_runtime(client, major_version, &runtimes_dir, progress).await
}

async fn ensure_mojang_runtime(
    client: &reqwest::Client,
    component: &str,
    home: &Path,
    progress: ProgressFn<'_>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let platform = mojang_platform_key();

    // 1) Runtime index -> manifest URL for this platform+component.
    let index_text = get_text(client, JAVA_RUNTIME_INDEX_URL).await?;
    let index: HashMap<String, HashMap<String, Vec<RuntimeIndexEntry>>> =
        serde_json::from_str(&index_text).map_err(|e| format!("bad Java runtime index: {e}"))?;
    let entry = index
        .get(platform)
        .and_then(|by_component| by_component.get(component))
        .and_then(|entries| entries.first())
        .ok_or_else(|| format!("no Mojang runtime '{component}' for platform '{platform}'"))?;

    // 2) Per-component manifest -> every file of the JRE.
    let manifest_text = get_text(client, &entry.manifest.url).await?;
    let manifest: RuntimeManifest =
        serde_json::from_str(&manifest_text).map_err(|e| format!("bad Java runtime manifest: {e}"))?;

    fs::create_dir_all(home)?;

    // Directories first (explicit entries; files also create their
    // parents via download_file, but empty dirs matter for a JRE).
    for (rel, file) in &manifest.files {
        if file.kind == "directory" {
            fs::create_dir_all(home.join(rel))?;
        }
    }

    // Files to fetch: prefer the `raw` piston-data object. The
    // `lzma` variant is the same bytes compressed; if a file only
    // ships lzma we cannot lay it out correctly without an LZMA
    // decoder, so fail the Mojang path wholesale (the Adoptium
    // fallback then takes over) instead of installing a subtly
    // broken JRE.
    let mut jobs: Vec<(String, RuntimeDownload, bool)> = Vec::new();
    for (rel, file) in &manifest.files {
        match file.kind.as_str() {
            "directory" => {}
            "link" => {
                // Unix-only symlinks (macOS/Linux runtimes); there
                // are none in the Windows manifests.
                #[cfg(unix)]
                if let Some(target) = &file.target {
                    let dest = home.join(rel);
                    if let Some(parent) = dest.parent() {
                        let _ = fs::create_dir_all(parent);
                    }
                    let _ = fs::remove_file(&dest);
                    let _ = std::os::unix::fs::symlink(target, &dest);
                }
                let _ = file;
            }
            _ => {
                let downloads = file
                    .downloads
                    .as_ref()
                    .ok_or_else(|| format!("runtime file {rel} has no downloads"))?;
                let raw = downloads.get("raw");
                let chosen = match raw {
                    Some(d) => d.clone(),
                    None => {
                        return Err(format!(
                            "runtime file {rel} ships only lzma (unsupported here)"
                        )
                        .into());
                    }
                };
                jobs.push((rel.clone(), chosen, file.executable));
            }
        }
    }

    let total = jobs.len().max(1);
    progress(31, &format!("Downloading Java runtime ({component}, {} files)...", jobs.len()));

    let semaphore = std::sync::Arc::new(tokio::sync::Semaphore::new(8));
    let mut set = tokio::task::JoinSet::new();
    for (rel, expected, executable) in jobs {
        let client = client.clone();
        let sem = semaphore.clone();
        let home = home.to_path_buf();
        set.spawn(async move {
            let _permit = sem.acquire_owned().await;
            let dest = home.join(&rel);
            if runtime_file_ok(&dest, &expected) {
                return Ok::<(), String>(());
            }
            // Wrong size / wrong hash / truncated: start clean so
            // download_file's "non-empty is fine" reuse can't keep
            // a corrupt file.
            let _ = fs::remove_file(&dest);
            download_file(&client, &expected.url, &dest)
                .await
                .map_err(|e| e.to_string())?;
            if !runtime_file_ok(&dest, &expected) {
                return Err(format!("downloaded {rel} failed size/SHA-1 verification"));
            }
            #[cfg(unix)]
            if executable {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&dest, fs::Permissions::from_mode(0o755));
            }
            let _ = executable;
            Ok::<(), String>(())
        });
    }

    let mut done = 0usize;
    let mut first_error: Option<String> = None;
    while let Some(res) = set.join_next().await {
        match res {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                if first_error.is_none() {
                    first_error = Some(e);
                }
            }
            Err(e) => {
                if first_error.is_none() {
                    first_error = Some(e.to_string());
                }
            }
        }
        done += 1;
        if done % 10 == 0 || done == total {
            let pct = 31 + ((done as f32 / total as f32) * 12.0) as u32;
            progress(pct.min(43), &format!("Downloading Java runtime ({done}/{total} files)..."));
        }
    }

    if let Some(e) = first_error {
        return Err(e.into());
    }
    Ok(())
}

async fn get_text(
    client: &reqwest::Client,
    url: &str,
) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
    let resp = client.get(url).send().await?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {} for {url}", resp.status()).into());
    }
    Ok(resp.text().await?)
}

/// Previous behaviour, kept as fallback: an Adoptium *JDK* under
/// `runtimes/java-runtime-<major>` (or the Mojang-component folder
/// already containing the launch `java` binary).
async fn ensure_adoptium_runtime(
    client: &reqwest::Client,
    major_version: u32,
    runtimes_dir: &Path,
    progress: ProgressFn<'_>,
) -> Result<PathBuf, Box<dyn std::error::Error + Send + Sync>> {
    let java_folder_name = format!("java-runtime-{}", major_version);
    let java_home = runtimes_dir.join(&java_folder_name);
    let java_exe = java_exe_in(&java_home);
    if java_exe.exists() {
        return Ok(java_exe);
    }

    progress(44, &format!("Downloading Java {} runtime (fallback)...", major_version));

    let target_os = if cfg!(target_os = "windows") {"windows"}
                        else if cfg!(target_os = "macos") {"mac"}
                        else {"linux"};

    let target_arch = if cfg!(target_arch = "x86_64") {
        "x86_64"
    } else if cfg!(target_arch = "x86") {
        "x86"
    } else if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else {
        ""
    };

    let api_url = format!(
        "https://api.adoptium.net/v3/binary/latest/{}/ga/{}/{}/jdk/hotspot/normal/eclipse",
        major_version, target_os, target_arch
    );

    let file_extension = if target_os == "windows" {"zip"}
                            else {"tar.gz"};

    let zip_path = runtimes_dir.join(format!(
        "java_{}_{}_{}.{}",
        major_version, target_os, target_arch, file_extension
    ));
    download_file(client, &api_url, &zip_path).await?;

    progress(44, "Extracting Java runtime files...");

    if target_os == "windows" {
        let file = File::open(&zip_path)?;
        let mut archive = zip::ZipArchive::new(file)?;

        fs::create_dir_all(&java_home)?;

        for i in 0..archive.len() {
            let mut file = archive.by_index(i)?;
            let name = file.name().to_string();
            let parts: Vec<&str> = name.split('/').collect();
            if parts.len() <= 1 {
                continue;
            }
            let relative_path: PathBuf = parts[1..].iter().collect();
            let out_path = java_home.join(relative_path);

            if file.is_dir() {
                fs::create_dir_all(&out_path)?;
            } else {
                if let Some(parent) = out_path.parent() {
                    fs::create_dir_all(parent)?;
                }
                let mut outfile = File::create(&out_path)?;
                std::io::copy(&mut file, &mut outfile)?;
            }
        }
    } else {
        // Adoptium tarballs wrap everything in one top-level folder
        // (jdk-21.0.5+11/...): unpack that folder next to java_home,
        // then move its contents into place (mirrors the zip branch).
        let tar_gz = File::open(&zip_path)?;
        let tar = GzDecoder::new(tar_gz);
        let mut archive = Archive::new(tar);

        let staging = runtimes_dir.join(format!(".adoptium-staging-{}", major_version));
        let _ = fs::remove_dir_all(&staging);
        fs::create_dir_all(&staging)?;
        for entry in archive.entries()? {
            let mut entry = entry?;
            entry.unpack_in(&staging)?;
        }
        let mut top: Vec<PathBuf> = fs::read_dir(&staging)?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_dir())
            .collect();
        fs::create_dir_all(&java_home)?;
        if top.len() == 1 {
            let inner = top.pop().unwrap();
            for child in fs::read_dir(&inner)? {
                let child = child?;
                let dest = java_home.join(child.file_name());
                let _ = fs::remove_dir_all(&dest);
                let _ = fs::remove_file(&dest);
                fs::rename(child.path(), &dest)?;
            }
        } else {
            for child in fs::read_dir(&staging)? {
                let child = child?;
                let dest = java_home.join(child.file_name());
                fs::rename(child.path(), &dest)?;
            }
        }
        let _ = fs::remove_dir_all(&staging);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&java_exe, fs::Permissions::from_mode(0o755));
        }
    }

    let _ = fs::remove_file(&zip_path);

    if java_exe.exists() {
        Ok(java_exe)
    } else {
        Err("Could not find the Java executable file after unpacking".into())
    }
}

#[cfg(test)]
mod component_tests {
    use super::{component_for_major, mojang_platform_key, safe_component, windowless_java};
    use std::path::{Path, PathBuf};

    #[test]
    fn majors_map_to_mojang_components() {
        assert_eq!(component_for_major(8), "jre-legacy");
        assert_eq!(component_for_major(16), "java-runtime-alpha");
        assert_eq!(component_for_major(17), "java-runtime-gamma");
        assert_eq!(component_for_major(21), "java-runtime-delta");
        assert_eq!(component_for_major(25), "java-runtime-epsilon");
    }

    #[test]
    fn unsafe_components_are_rejected() {
        assert_eq!(safe_component("../evil"), None);
        assert_eq!(safe_component("a/b"), None);
        assert_eq!(safe_component(""), None);
        assert_eq!(safe_component("jre-legacy").as_deref(), Some("jre-legacy"));
    }

    #[test]
    fn windowless_java_falls_back_without_javaw() {
        // No javaw.exe next to this (nonexistent) java path: unchanged.
        let p = Path::new("definitely_missing_runtime/bin/java.exe");
        assert_eq!(windowless_java(p), PathBuf::from(p));
    }

    #[test]
    fn platform_key_is_known() {
        assert!([
            "windows-x64", "windows-x86", "windows-arm64",
            "mac-os", "mac-os-arm64", "linux", "linux-i386",
        ].contains(&mojang_platform_key()));
    }
}

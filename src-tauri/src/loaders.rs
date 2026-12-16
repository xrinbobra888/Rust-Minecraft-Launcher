use serde::Deserialize;
use std::fs::{self, File};
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::process::Command;
use crate::progress::ProgressFn;
use reqwest::Client;
use crate::{file::download_file, java::windowless_java, libs::Library, version::VersionData};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoaderKind {
    Vanilla,
    Fabric,
    Quilt,
    Forge,
    NeoForge,
    LiteLoader,
    OptiFine,
    ForgeOptiFine,
}

impl LoaderKind {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "fabric" => Self::Fabric,
            "quilt" => Self::Quilt,
            "forge" => Self::Forge,
            "neoforge" | "neo-forge" => Self::NeoForge,
            "liteloader" | "lite_loader" | "lite-loader" => Self::LiteLoader,
            "optifine" | "opti_fine" | "opti-fine" => Self::OptiFine,
            "forge_optifine" | "forge-optifine" | "forgeoptifine" | "optifine_forge" => {
                Self::ForgeOptiFine
            }
            _ => Self::Vanilla,
        }
    }
    pub fn suffix(&self) -> &'static str {
        match self {
            Self::Vanilla => "",
            Self::Fabric => "fabric",
            Self::Quilt => "quilt",
            Self::Forge => "forge",
            Self::NeoForge => "neoforge",
            Self::LiteLoader => "liteloader",
            Self::OptiFine => "optifine",
            Self::ForgeOptiFine => "forgeoptifine",
        }
    }
    pub fn display_name(&self) -> &'static str {
        match self {
            Self::Vanilla => "Vanilla",
            Self::Fabric => "Fabric",
            Self::Quilt => "Quilt",
            Self::Forge => "Forge",
            Self::NeoForge => "NeoForge",
            Self::LiteLoader => "LiteLoader",
            Self::OptiFine => "OptiFine",
            Self::ForgeOptiFine => "Forge + OptiFine",
        }
    }
}

/// Split an old-style instance id ("1.21.1-fabric") (or a loader hint from
/// the new UI) into (pure game version, loader kind).
pub fn split_instance_version(version: &str, loader_hint: Option<&str>) -> (String, LoaderKind) {
    let mut kind = loader_hint.map(LoaderKind::parse).unwrap_or(LoaderKind::Vanilla);
    let mut game = version.trim().to_string();
    let suffixes: [(&str, LoaderKind); 8] = [
        ("-forgeoptifine", LoaderKind::ForgeOptiFine),
        ("-forge-optifine", LoaderKind::ForgeOptiFine),
        ("-neoforge", LoaderKind::NeoForge),
        ("-liteloader", LoaderKind::LiteLoader),
        ("-fabric", LoaderKind::Fabric),
        ("-quilt", LoaderKind::Quilt),
        ("-forge", LoaderKind::Forge),
        ("-optifine", LoaderKind::OptiFine),
    ];
    for (suf, k) in suffixes {
        if game.ends_with(suf) {
            game.truncate(game.len() - suf.len());
            if kind == LoaderKind::Vanilla {
                kind = k;
            }
            break;
        }
    }
    (game, kind)
}

#[derive(Debug, Default)]
pub struct LoaderOutcome {
    /// Jars that must go to the front of the classpath (OptiFine/LiteLoader).
    pub prepend_classpath: Vec<PathBuf>,
    /// Extra game arguments (e.g. LiteLoader's --tweakClass).
    pub extra_game_args: Vec<String>,
}

fn emit(progress: ProgressFn<'_>, percent: u32, message: &str) {
    progress(percent, message);
}

fn leading_nums(v: &str) -> Vec<u32> {
    v.split('.')
        .map(|p| {
            let d: String = p.chars().take_while(|c| c.is_ascii_digit()).collect();
            d.parse().unwrap_or(0)
        })
        .collect()
}

async fn fetch_text(http: &Client, url: &str) -> Result<String, String> {
    let resp = http.get(url).send().await.map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {} for {}", resp.status(), url));
    }
    resp.text().await.map_err(|e| e.to_string())
}

fn zip_is_valid(path: &Path) -> bool {
    File::open(path)
        .ok()
        .map(|f| zip::ZipArchive::new(f).is_ok())
        .unwrap_or(false)
}

// ---------------- Quilt ----------------
#[derive(Debug, Deserialize)]
struct QuiltEntry {
    loader: QuiltLoader,
    #[serde(rename = "launcherMeta")]
    launcher_meta: QuiltLauncherMeta,
}
#[derive(Debug, Deserialize)]
struct QuiltLoader {
    version: String,
}
#[derive(Debug, Deserialize)]
struct QuiltLauncherMeta {
    libraries: QuiltLibraries,
    #[serde(rename = "mainClass")]
    main_class: QuiltMainClass,
}
#[derive(Debug, Deserialize)]
struct QuiltLibraries {
    #[serde(default)]
    common: Vec<QuiltLib>,
}
#[derive(Debug, Deserialize)]
struct QuiltLib {
    name: String,
    #[serde(default)]
    url: Option<String>,
}
#[derive(Debug, Deserialize)]
struct QuiltMainClass {
    #[serde(default)]
    client: Option<String>,
}

fn quilt_score(v: &str) -> (Vec<u32>, bool) {
    (leading_nums(v), !v.contains("beta") && !v.contains("alpha"))
}

async fn get_quilt_version_data(
    instance: &str,
    game: &str,
    http: &Client,
    progress: ProgressFn<'_>,
    target: &mut VersionData,
) -> Result<(), String> {
    emit(progress, 28, "Fetching Quilt loader profile...");
    let url = format!("https://meta.quiltmc.org/v3/versions/loader/{}", game);
    let entries: Vec<QuiltEntry> = http
        .get(&url)
        .send()
        .await
        .map_err(|e| e.to_string())?
        .json()
        .await
        .map_err(|e| e.to_string())?;
    if entries.is_empty() {
        return Err(format!("Quilt is not available for Minecraft {}", game));
    }
    let best = entries
        .into_iter()
        .max_by(|a, b| quilt_score(&a.loader.version).cmp(&quilt_score(&b.loader.version)))
        .unwrap();
    let loader_version = best.loader.version.clone();

    // Preferred path: the official profile endpoint returns a complete
    // version profile (libraries include quilt-loader + hashed +
    // intermediary, which the bare launcherMeta list does NOT contain —
    // synthesizing from it launches Knot without its own jar and fails).
    let profile_url = format!(
        "https://meta.quiltmc.org/v3/versions/loader/{}/{}/profile/json",
        game, loader_version
    );
    if let Ok(text) = fetch_text(http, &profile_url).await {
        if let Ok(mut profile) = serde_json::from_str::<VersionData>(&text) {
            profile.id = instance.to_string();
            if profile.main_class.is_none() {
                profile.main_class = best.launcher_meta.main_class.client.clone();
            }
            *target = profile;
            return Ok(());
        }
    }

    // Fallback: synthesize from launcherMeta, but add the loader jar
    // itself (org.quiltmc:quilt-loader:<version>) which is not in
    // libraries.common.
    target.id = instance.to_string();
    target.main_class = best.launcher_meta.main_class.client.clone();
    target.libraries = best
        .launcher_meta
        .libraries
        .common
        .into_iter()
        .map(|l| Library {
            name: l.name,
            downloads: None,
            rules: None,
            url: l.url,
        })
        .collect();
    let loader_name = format!("org.quiltmc:quilt-loader:{}", loader_version);
    if !target.libraries.iter().any(|l| l.name == loader_name) {
        target.libraries.push(Library {
            name: loader_name,
            downloads: None,
            rules: None,
            url: Some("https://maven.quiltmc.org/repository/release/".to_string()),
        });
    }
    Ok(())
}

// ---------------- Forge / NeoForge (official installer) ----------------
fn xml_versions(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("<version>") {
        rest = &rest[start + "<version>".len()..];
        if let Some(end) = rest.find("</version>") {
            out.push(rest[..end].trim().to_string());
            rest = &rest[end..];
        } else {
            break;
        }
    }
    out
}

fn neoforge_prefix(game: &str) -> Option<String> {
    let nums = leading_nums(game);
    if nums.first() == Some(&1) && nums.len() >= 2 {
        // 1.21.1 -> "21.1", 1.20.2 -> "20.2"
        Some(format!("{}.{}", nums[1], nums.get(2).copied().unwrap_or(0)))
    } else if nums.len() >= 2 {
        // New schemes dropped the leading "1.": 26.3 -> "26.3"
        // (NeoForge publishes e.g. 26.3.0.119 for Minecraft 26.3).
        Some(format!("{}.{}", nums[0], nums[1]))
    } else {
        None
    }
}

fn read_installer_profile_name(installer: &Path) -> Option<String> {
    let file = File::open(installer).ok()?;
    let mut archive = zip::ZipArchive::new(file).ok()?;
    let mut entry = archive.by_name("install_profile.json").ok()?;
    let mut content = String::new();
    entry.read_to_string(&mut content).ok()?;
    let value: serde_json::Value = serde_json::from_str(&content).ok()?;
    // Old installers: {"install": {"profile": "..."}}.
    if let Some(p) = value
        .get("install")
        .and_then(|i| i.get("profile"))
        .and_then(|p| p.as_str())
    {
        return Some(p.to_string());
    }
    // New installers (Forge 1.17+/NeoForge): top-level "version" is the
    // generated profile id ("1.21.1-forge-52.1.21"), while "profile" is
    // just the loader family name ("forge").
    value.get("version").and_then(|v| v.as_str()).map(|s| s.to_string())
}

/// The official installer refuses to touch a folder without an existing
/// `launcher_profiles.json` ("you need to run the launcher first").
/// Seed a minimal one (never overwrite an existing file).
fn ensure_launcher_profiles_seed(mc_dir: &Path) {
    let path = mc_dir.join("launcher_profiles.json");
    if !path.exists() {
        let _ = fs::create_dir_all(mc_dir);
        let _ = fs::write(
            &path,
            r#"{"profiles":{},"settings":{"enableSound":true,"enableIntrospection":true,"isMaximizeOnStartup":false},"version":3}"#,
        );
    }
}

fn run_installer_attempt(
    java_path: &Path,
    installer: &Path,
    mc_dir: &Path,
    args: &[&str],
) -> Result<String, String> {
    // javaw.exe twin (Windows): the installer must not pop a console
    // window either; its output is captured through pipes regardless.
    let java_path = windowless_java(java_path);
    let mut cmd = Command::new(&java_path);
    // The launcher is a GUI-subsystem app with no console; without
    // CREATE_NO_WINDOW the java installer (a console app) would pop
    // a black console window for the whole installation.
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    let output = cmd
        .arg("-jar")
        .arg(installer)
        .args(args)
        .arg(mc_dir)
        .output()
        .map_err(|e| e.to_string())?;
    let mut text = String::from_utf8_lossy(&output.stdout).to_string();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    let failed = !output.status.success()
        || text.contains("There was an error during installation")
        || text.contains("you need to run the launcher first");
    if failed {
        Err(text)
    } else {
        Ok(text)
    }
}

fn tail_text(text: &str, max_chars: usize) -> String {
    let cleaned: String = text.chars().filter(|c| *c != '\0').collect();
    if cleaned.len() <= max_chars {
        return cleaned;
    }
    let skip = cleaned.len() - max_chars;
    let boundary = cleaned[skip..]
        .char_indices()
        .next()
        .map(|(i, _)| skip + i)
        .unwrap_or(skip);
    cleaned[boundary..].to_string()
}

fn parse_profile_file(path: &Path) -> Result<VersionData, String> {
    let content = fs::read_to_string(path).map_err(|e| e.to_string())?;
    serde_json::from_str(&content).map_err(|e| e.to_string())
}

/// True when every library artifact that CANNOT be downloaded (empty
/// URL - the patched Forge/NeoForge "client" jar the installer
/// generates locally) is present and is a valid zip.
///
/// This guards against a stale half-finished install: if the user
/// closed the launcher mid-install (or the installer was killed),
/// the profile JSON can exist while the 79 MB patched client jar is
/// missing/truncated. Reusing such a profile launches a classpath
/// without `.forge_patched_minecraft` and Forge dies instantly with
/// "Could not find .forge_patched_minecraft in classloader".
/// Artifacts WITH a URL are fine to be missing here - the normal
/// library download step fetches them at launch.
fn profile_is_complete(profile: &VersionData, mc_dir: &Path) -> bool {
    let libraries_dir = mc_dir.join("libraries");
    for lib in &profile.libraries {
        let Some(downloads) = &lib.downloads else {
            continue;
        };
        let Some(artifact) = &downloads.artifact else {
            continue;
        };
        if !artifact.url.trim().is_empty() {
            continue; // downloadable later
        }
        // Empty URL: only the installer can produce this file.
        let rel = artifact
            .path
            .clone()
            .filter(|p| !p.trim().is_empty())
            .unwrap_or_else(|| mc_dir_from_maven_name(&lib.name));
        if rel.is_empty() {
            continue;
        }
        let path = libraries_dir.join(&rel);
        if !zip_is_valid(&path) {
            return false;
        }
    }
    true
}

/// `net.minecraftforge:forge:1.21.1-52.1.21:client` ->
/// `net/minecraftforge/forge/1.21.1-52.1.21/forge-...-client.jar`
/// (fallback when a profile artifact carries no explicit path).
fn mc_dir_from_maven_name(name: &str) -> String {
    let parts: Vec<&str> = name.split(':').collect();
    if parts.len() < 3 {
        return String::new();
    }
    let group = parts[0].replace('.', "/");
    let (version, ext) = match parts[2].split_once('@') {
        Some((v, e)) => (v, e),
        None => (parts[2], "jar"),
    };
    let file = match parts.get(3) {
        Some(c) if !c.is_empty() => format!("{}-{}-{}.{}", parts[1], version, c, ext),
        _ => format!("{}-{}.{}", parts[1], version, ext),
    };
    format!("{}/{}/{}/{}", group, parts[1], version, file)
}

fn scan_generated_profile(mc_dir: &Path, game: &str, fragment: &str) -> Option<PathBuf> {
    let versions_dir = mc_dir.join("versions");
    for entry in fs::read_dir(&versions_dir).ok()? {
        let entry = entry.ok()?;
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let Some(stem) = dir.file_name().map(|s| s.to_string_lossy().to_string()) else {
            continue;
        };
        let candidate = dir.join(format!("{}.json", stem));
        if let Ok(data) = parse_profile_file(&candidate) {
            if data.inherits_from.as_deref() == Some(game)
                && (data.id.contains(fragment) || stem.contains(fragment))
            {
                return Some(candidate);
            }
        }
    }
    None
}

async fn get_forge_like_version_data(
    kind: LoaderKind,
    game: &str,
    mc_dir: &Path,
    http: &Client,
    progress: ProgressFn<'_>,
    java_path: &Path,
    target: &mut VersionData,
) -> Result<(), String> {
    emit(progress, 28, &format!("Checking {} builds...", kind.display_name()));
    let (metadata_url, chosen) = match kind {
        LoaderKind::Forge | LoaderKind::ForgeOptiFine => {
            let meta =
                fetch_text(http, "https://maven.minecraftforge.net/net/minecraftforge/forge/maven-metadata.xml")
                    .await?;
            let prefix = format!("{}-", game);
            let chosen = xml_versions(&meta)
                .into_iter()
                .filter(|v| v.starts_with(&prefix))
                .last();
            ((), chosen)
        }
        LoaderKind::NeoForge => {
            let meta = fetch_text(
                http,
                "https://maven.neoforged.net/releases/net/neoforged/neoforge/maven-metadata.xml",
            )
            .await?;
            let prefix = neoforge_prefix(game)
                .ok_or_else(|| format!("NeoForge has no build mapping for '{}'", game))?;
            let chosen = xml_versions(&meta)
                .into_iter()
                .filter(|v| v.starts_with(&format!("{}.", prefix)) || *v == prefix)
                .last();
            ((), chosen)
        }
        _ => unreachable!(),
    };
    let _ = metadata_url;
    let chosen = chosen.ok_or_else(|| {
        format!(
            "{} is not available for Minecraft {} (no build in the official Maven metadata)",
            kind.display_name(),
            game
        )
    })?;

    let installer_url = match kind {
        LoaderKind::NeoForge => format!(
            "https://maven.neoforged.net/releases/net/neoforged/neoforge/{0}/neoforge-{0}-installer.jar",
            chosen
        ),
        _ => format!(
            "https://maven.minecraftforge.net/net/minecraftforge/forge/{0}/forge-{0}-installer.jar",
            chosen
        ),
    };
    let installers_dir = mc_dir.join("installers");
    fs::create_dir_all(&installers_dir).map_err(|e| e.to_string())?;
    let installer_path = installers_dir.join(format!(
        "{}-{}-installer.jar",
        kind.suffix(),
        chosen
    ));
    download_file(http, &installer_url, &installer_path)
        .await
        .map_err(|e| e.to_string())?;

    let fragment = match kind {
        LoaderKind::NeoForge => chosen.clone(),
        _ => chosen.split_once('-').map(|(_, rest)| rest.to_string()).unwrap_or_else(|| chosen.clone()),
    };

    // If the installer already generated this profile AND it is
    // complete (patched client jar present), reuse it (fast path).
    // An incomplete profile (interrupted first install) falls through
    // and the installer is re-run below.
    let generated = read_installer_profile_name(&installer_path)
        .map(|profile| mc_dir.join("versions").join(&profile).join(format!("{}.json", profile)));
    if let Some(path) = &generated {
        if path.exists() {
            if let Ok(data) = parse_profile_file(path) {
                if profile_is_complete(&data, mc_dir) {
                    *target = data;
                    return Ok(());
                }
                emit(
                    progress,
                    30,
                    &format!(
                        "{} profile is incomplete (missing patched client jar) - reinstalling...",
                        kind.display_name()
                    ),
                );
            }
        }
    }
    if let Some(existing) = scan_generated_profile(mc_dir, game, &fragment) {
        if let Ok(data) = parse_profile_file(&existing) {
            if profile_is_complete(&data, mc_dir) {
                *target = data;
                return Ok(());
            }
        }
    }

    emit(
        progress,
        32,
        &format!("Running {} installer (first launch only)...", kind.display_name()),
    );
    ensure_launcher_profiles_seed(mc_dir);

    // Modern installers (Forge 1.17+/NeoForge) use `--installClient`;
    // ancient ones only understand `install-client`. Try the modern
    // syntax first, then the legacy one. (The legacy invocation on a
    // modern installer exits 0 while printing an error, so success is
    // judged by the generated profile appearing, not the exit code.)
    let mut attempts_log = String::new();
    let mut profile_path: Option<PathBuf> = None;
    for args in [&["--installClient"][..], &["install-client"][..]] {
        match run_installer_attempt(java_path, &installer_path, mc_dir, args) {
            Ok(text) => attempts_log.push_str(&text),
            Err(text) => attempts_log.push_str(&text),
        }
        let candidate = generated
            .clone()
            .filter(|p| p.exists())
            .or_else(|| scan_generated_profile(mc_dir, game, &fragment));
        // Only accept the profile once it is actually complete; a
        // profile written by a half-finished install must not stop us
        // from trying the next installer syntax / failing loudly.
        let complete = candidate.as_ref().map(|p| {
            parse_profile_file(p)
                .map(|d| profile_is_complete(&d, mc_dir))
                .unwrap_or(false)
        });
        profile_path = candidate;
        if complete == Some(true) {
            break;
        }
    }
    let profile_path = profile_path.ok_or_else(|| {
        format!(
            "{} installer failed to generate a profile for {} (last output): {}",
            kind.display_name(),
            game,
            tail_text(&attempts_log, 1500)
        )
    })?;
    *target = parse_profile_file(&profile_path)?;
    if !profile_is_complete(target, mc_dir) {
        return Err(format!(
            "{} installer for {} finished but the patched client jar is still missing \
             (previous install was interrupted?). Delete versions/{}* and libraries/{}/{} \
             and launch again. Installer output: {}",
            kind.display_name(),
            game,
            fragment,
            kind.suffix(),
            fragment,
            tail_text(&attempts_log, 1200)
        ));
    }
    Ok(())
}

// ---------------- OptiFine ----------------
pub fn optifine_standalone_supported(game: &str) -> bool {
    let nums = leading_nums(game);
    nums.first() == Some(&1) && nums.get(1).copied().unwrap_or(0) >= 13
}

async fn download_optifine_jar(
    game: &str,
    http: &Client,
    progress: ProgressFn<'_>,
    target: &Path,
) -> Result<PathBuf, String> {
    if target.exists() && zip_is_valid(target) {
        return Ok(target.to_path_buf());
    }
    emit(progress, 30, "Checking OptiFine downloads...");
    let page = fetch_text(http, "https://optifine.net/downloads").await?;
    let needle = format!("f=OptiFine_{}_", game);
    let mut fallback: Option<String> = None;
    let mut rest = page.as_str();
    while let Some(idx) = rest.find(&needle) {
        let start = idx + 2; // skip "f="
        let href_end = rest[start..]
            .find(|c: char| c == '"' || c == '\'' || c == '<' || c.is_whitespace())
            .map(|e| start + e)
            .unwrap_or(rest.len());
        let href = rest[start..href_end].replace("&amp;", "&");
        let is_forge_file = href.contains("_forge");
        if href.ends_with(".jar") && !href.contains("installer") {
            if !is_forge_file {
                fallback = Some(href);
                break;
            } else if fallback.is_none() {
                fallback = Some(href.clone());
            }
        }
        rest = &rest[idx + needle.len()..];
    }
    let href = fallback.ok_or_else(|| {
        format!("OptiFine is not available for Minecraft {} (checked optifine.net/downloads)", game)
    })?;
    let url = if href.starts_with("http") {
        href
    } else {
        format!("https://optifine.net/{}", href)
    };
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let target_buf = target.to_path_buf();
    download_file(http, &url, &target_buf)
        .await
        .map_err(|e| format!("Failed to download OptiFine: {}", e))?;
    Ok(target_buf)
}

// ---------------- LiteLoader ----------------
pub fn liteloader_installer_url(game: &str) -> Option<String> {
    let redist = |v: &str, f: &str| format!("http://dl.liteloader.com/redist/{}/{}", v, f);
    let jenkins = |v: &str| {
        format!(
            "http://jenkins.liteloader.com/job/LiteLoaderInstaller%20{0}/lastSuccessfulBuild/artifact/build/libs/liteloader-installer-{0}-00-SNAPSHOT.jar",
            v
        )
    };
    Some(match game {
        "1.5.2" => redist(game, "liteloader-installer-1.5.2-01.jar"),
        "1.6.2" => redist(game, "liteloader-installer-1.6.2-04.jar"),
        "1.6.4" => redist(game, "liteloader-installer-1.6.4-01.jar"),
        "1.7.2" => redist(game, "liteloader-installer-1.7.2-04.jar"),
        "1.7.10" => redist(game, "liteloader-installer-1.7.10-04.jar"),
        "1.8.0" => redist(game, "liteloader-installer-1.8.0-00.jar"),
        "1.9.4" => redist(game, "liteloader-installer-1.9.4-00.jar"),
        "1.10.2" => redist(game, "liteloader-installer-1.10.2-00.jar"),
        "1.8.9" | "1.9" | "1.9.0" | "1.10" | "1.11" | "1.11.2" | "1.12" | "1.12.1" | "1.12.2" => {
            jenkins(game)
        }
        _ => return None,
    })
}

#[allow(dead_code)]
pub fn liteloader_supported(game: &str) -> bool {
    liteloader_installer_url(game).is_some()
}

const LITELOADER_TWEAKER: &str = "com/mumfrey/liteloader/launch/LiteLoaderTweaker.class";

fn extract_liteloader_universal(installer: &Path, dest: &Path) -> Result<(), String> {
    let file = File::open(installer).map_err(|e| e.to_string())?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;
    // The installer jar itself may already carry the tweaker classes.
    if archive.by_name(LITELOADER_TWEAKER).is_ok() {
        drop(archive);
        fs::copy(installer, dest).map_err(|e| e.to_string())?;
        return Ok(());
    }
    for i in 0..archive.len() {
        let mut entry = match archive.by_index(i) {
            Ok(e) => e,
            Err(_) => continue,
        };
        if entry.is_dir() || !entry.name().ends_with(".jar") {
            continue;
        }
        let mut bytes = Vec::new();
        if entry.read_to_end(&mut bytes).is_err() {
            continue;
        }
        let mut nested = match zip::ZipArchive::new(Cursor::new(bytes.clone())) {
            Ok(z) => z,
            Err(_) => continue,
        };
        if nested.by_name(LITELOADER_TWEAKER).is_ok() {
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            fs::write(dest, bytes).map_err(|e| e.to_string())?;
            return Ok(());
        }
    }
    Err("Could not extract the LiteLoader universal jar from its installer (upstream layout changed)".to_string())
}

async fn get_liteloader(
    instance: &str,
    game: &str,
    version_dir: &Path,
    mc_dir: &Path,
    http: &Client,
    progress: ProgressFn<'_>,
    target: &mut VersionData,
    outcome: &mut LoaderOutcome,
) -> Result<(), String> {
    emit(progress, 28, "Fetching LiteLoader...");
    let url = liteloader_installer_url(game).ok_or_else(|| {
        format!(
            "LiteLoader is not available for Minecraft {} (supported: 1.5.2, 1.6.2, 1.6.4, 1.7.2, 1.7.10, 1.8.x, 1.9.x, 1.10.2, 1.11.x, 1.12.x)",
            game
        )
    })?;
    fs::create_dir_all(version_dir).map_err(|e| e.to_string())?;
    let installer = version_dir.join("liteloader-installer.jar");
    download_file(http, &url, &installer)
        .await
        .map_err(|e| format!("Failed to download LiteLoader installer: {}", e))?;

    let libraries_dir = mc_dir.join("libraries");
    let universal = libraries_dir
        .join("liteloader")
        .join(format!("liteloader-{}.jar", game));
    if !(universal.exists() && zip_is_valid(&universal)) {
        extract_liteloader_universal(&installer, &universal)?;
    }

    // Launchwrapper is required by the LiteLoader tweaker; vanilla already
    // ships it on newer versions, but make sure it is on the classpath.
    let minor = leading_nums(game).get(1).copied().unwrap_or(0);
    let lw_version = if minor >= 11 { "1.12" } else { "1.11" };
    let lw_path = libraries_dir
        .join("net/minecraft/launchwrapper")
        .join(lw_version)
        .join(format!("launchwrapper-{}.jar", lw_version));
    let lw_url = format!(
        "https://libraries.minecraft.net/net/minecraft/launchwrapper/{0}/launchwrapper-{0}.jar",
        lw_version
    );
    download_file(http, &lw_url, &lw_path)
        .await
        .map_err(|e| e.to_string())?;

    target.id = instance.to_string();
    target.main_class = Some("net.minecraft.launchwrapper.Launch".to_string());
    outcome.prepend_classpath = vec![universal, lw_path];
    outcome.extra_game_args = vec![
        "--tweakClass".to_string(),
        "com.mumfrey.liteloader.launch.LiteLoaderTweaker".to_string(),
    ];
    Ok(())
}

// ---------------- Availability (used by the native UI) ----------------
#[derive(Debug, Default)]
pub struct LoaderAvailability {
    pub fabric_games: Option<std::collections::HashSet<String>>,
    pub quilt_games: Option<std::collections::HashSet<String>>,
    pub forge_versions: Option<Vec<String>>,
    pub neoforge_versions: Option<Vec<String>>,
    pub optifine_games: Option<std::collections::HashSet<String>>,
}

impl LoaderAvailability {
    /// Unknown (fetch failed / not loaded yet) stays optimistic; the
    /// launcher backend re-validates authoritatively at launch time.
    pub fn is_available(&self, kind: LoaderKind, game: &str) -> bool {
        match kind {
            LoaderKind::Vanilla => true,
            LoaderKind::Fabric => match &self.fabric_games {
                None => true,
                Some(set) => set.contains(game),
            },
            LoaderKind::Quilt => match &self.quilt_games {
                None => true,
                Some(set) => set.contains(game),
            },
            LoaderKind::Forge | LoaderKind::ForgeOptiFine => {
                let forge_ok = match &self.forge_versions {
                    None => true,
                    Some(list) => list.iter().any(|v| v.starts_with(&format!("{}-", game))),
                };
                if kind == LoaderKind::Forge {
                    forge_ok
                } else {
                    forge_ok && self.is_available(LoaderKind::OptiFine, game)
                }
            }
            LoaderKind::NeoForge => match &self.neoforge_versions {
                None => true,
                Some(list) => match neoforge_prefix(game) {
                    Some(prefix) => list.iter().any(|v| *v == prefix || v.starts_with(&format!("{}.", prefix))),
                    None => false,
                },
            },
            LoaderKind::LiteLoader => liteloader_supported(game),
            LoaderKind::OptiFine => {
                if !optifine_standalone_supported(game) {
                    false
                } else {
                    match &self.optifine_games {
                        None => true,
                        Some(set) => set.contains(game),
                    }
                }
            }
        }
    }
}

#[derive(Debug, Deserialize)]
struct GameVersionEntry {
    version: String,
}

/// Fetch every official availability source once. Individual failures just
/// leave that source as `None` (optimistic), never fail the whole call.
pub async fn fetch_loader_availability(http: &Client) -> LoaderAvailability {
    let mut availability = LoaderAvailability::default();

    if let Ok(resp) = http.get("https://meta.fabricmc.net/v2/versions/game").send().await {
        if let Ok(entries) = resp.json::<Vec<GameVersionEntry>>().await {
            availability.fabric_games = Some(entries.into_iter().map(|e| e.version).collect());
        }
    }
    if let Ok(resp) = http.get("https://meta.quiltmc.org/v3/versions/game").send().await {
        if let Ok(entries) = resp.json::<Vec<GameVersionEntry>>().await {
            availability.quilt_games = Some(entries.into_iter().map(|e| e.version).collect());
        }
    }
    if let Ok(xml) = fetch_text(http, "https://maven.minecraftforge.net/net/minecraftforge/forge/maven-metadata.xml").await {
        availability.forge_versions = Some(xml_versions(&xml));
    }
    if let Ok(xml) = fetch_text(http, "https://maven.neoforged.net/releases/net/neoforged/neoforge/maven-metadata.xml").await {
        availability.neoforge_versions = Some(xml_versions(&xml));
    }
    if let Ok(page) = fetch_text(http, "https://optifine.net/downloads").await {
        let mut games = std::collections::HashSet::new();
        let mut rest = page.as_str();
        while let Some(idx) = rest.find("OptiFine_") {
            rest = &rest[idx + "OptiFine_".len()..];
            let digits: String = rest
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == '.')
                .collect();
            if !digits.is_empty() && !digits.starts_with('.') && !digits.ends_with('.') {
                games.insert(digits);
            }
        }
        availability.optifine_games = Some(games);
    }

    availability
}

// ---------------- Dispatcher ----------------
#[allow(clippy::too_many_arguments)]
pub async fn get_loader_version_data(
    kind: LoaderKind,
    instance: &str,
    game: &str,
    version_dir: &Path,
    mc_dir: &Path,
    game_dir: &Path,
    http: &mut Client,
    progress: ProgressFn<'_>,
    target: &mut VersionData,
    java_path: Option<&Path>,
) -> Result<LoaderOutcome, String> {
    let mut outcome = LoaderOutcome::default();
    match kind {
        LoaderKind::Vanilla => Ok(outcome),
        LoaderKind::Fabric => {
            let mut gv = game.to_string();
            crate::fabric::get_fabric_version_data(
                instance.to_string(),
                version_dir.to_path_buf(),
                &mut gv,
                http,
                progress,
                target,
            )
            .await?;
            Ok(outcome)
        }
        LoaderKind::Quilt => {
            get_quilt_version_data(instance, game, http, progress, target).await?;
            Ok(outcome)
        }
        LoaderKind::Forge | LoaderKind::NeoForge => {
            let java = java_path.ok_or("Java runtime is required for the Forge/NeoForge installer")?;
            get_forge_like_version_data(kind, game, mc_dir, http, progress, java, target).await?;
            Ok(outcome)
        }
        LoaderKind::LiteLoader => {
            get_liteloader(instance, game, version_dir, mc_dir, http, progress, target, &mut outcome)
                .await?;
            Ok(outcome)
        }
        LoaderKind::OptiFine => {
            if !optifine_standalone_supported(game) {
                return Err(format!(
                    "Standalone OptiFine supports Minecraft 1.13+; for {} use 'Forge + OptiFine'",
                    game
                ));
            }
            let jar = mc_dir
                .join("libraries/optifine")
                .join(format!("OptiFine_{}.jar", game));
            let jar = download_optifine_jar(game, http, progress, &jar).await?;
            outcome.prepend_classpath = vec![jar];
            Ok(outcome)
        }
        LoaderKind::ForgeOptiFine => {
            let java = java_path.ok_or("Java runtime is required for the Forge installer")?;
            get_forge_like_version_data(LoaderKind::Forge, game, mc_dir, http, progress, java, target)
                .await?;
            let mods_dir = game_dir.join("mods");
            fs::create_dir_all(&mods_dir).map_err(|e| e.to_string())?;
            let jar = mods_dir.join(format!("OptiFine_{}.jar", game));
            download_optifine_jar(game, http, progress, &jar).await?;
            emit(progress, 40, "OptiFine placed into mods/ for Forge");
            Ok(outcome)
        }
    }
}

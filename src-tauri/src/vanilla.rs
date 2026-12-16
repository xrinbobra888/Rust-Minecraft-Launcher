use crate::{file::download_file, version::AssetIndexInfo};
use std::path::PathBuf;
use std::time::Duration;
use crate::version::{VersionData, VersionManifest};
use reqwest::Client;

use std::fs::{self};
use crate::progress::ProgressFn;

/// Manifest cache lifetime. Mojang's manifest is huge and changes rarely,
/// so re-fetching + parsing it on every launch was a noticeable startup lag.
const MANIFEST_CACHE_TTL: Duration = Duration::from_secs(24 * 60 * 60);

fn parse_version_parts(version: &str) -> Option<(u32, u32, u32)> {
    let mut nums = [0u32; 3];
    for (i, part) in version.split('.').take(3).enumerate() {
        // Strip suffixes like "5-pre1", "16w39a" (digits prefix only).
        let digits: String = part.chars().take_while(|c| c.is_ascii_digit()).collect();
        if digits.is_empty() {
            return None;
        }
        nums[i] = digits.parse().ok()?;
    }
    Some((nums[0], nums[1], nums[2]))
}

/// Required Java major for a game version. The Mojang manifest only carries
/// `javaVersion` for newer entries; everything else used to fall back to
/// Java 21 here, which crashes old game versions (removed APIs / LWJGL 2).
/// Infer it from the version id instead, covering **every** version family
/// in the Mojang manifest:
///   releases:   <= 1.16.x -> 8, 1.17-1.20.4 -> 17, >= 1.20.5 -> 21, >= 26.x -> 25
///   snapshots:  YYwWWx    -> <=20w: 8, 21w/22w: 17, >=23w: 21
///   everything else (rd-*, pre-classic, c*, a*, b*, 1.0.x, april-fools
///   names like "3D Shareware", ...): Java 8 — the newest JVM that still
///   runs LWJGL-2-era clients reliably.
pub fn infer_java_major(version: &str) -> u32 {
    let v = version.trim();

    // Weekly snapshots: "23w51a", "20w14a", ...
    let bytes = v.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i >= 1 && i < bytes.len() && bytes[i] == b'w' {
        if let Ok(yy) = v[..i].parse::<u32>() {
            return match yy {
                0..=20 => 8,
                21..=22 => 17,
                _ => 21,
            };
        }
    }

    match parse_version_parts(v) {
        Some((1, minor, patch)) => {
            if minor > 20 || (minor == 20 && patch >= 5) {
                21
            } else if minor >= 17 {
                17
            } else {
                8
            }
        }
        Some((major, _, _)) if major >= 26 => 25,
        // Plain future releases ("2.0", "25.1") -> 21. Joke/special ids
        // ("3D Shareware", "2.0_BLUE") carry letters/spaces and are based
        // on old clients -> Java 8.
        Some((major, _, _)) if major > 1 => {
            if v.chars().any(|c| c.is_alphabetic() || c.is_whitespace()) {
                8
            } else {
                21
            }
        }
        // rd-132211, c0.30_bc, a1.2.6, b1.7.3, 1.0, "3D Shareware", ...
        _ => 8,
    }
}

#[cfg(test)]
mod infer_java_tests {
    use super::infer_java_major;

    #[test]
    fn ancient_versions_get_java_8() {
        for v in [
            "rd-132211", "rd-160052", "c0.30_bc", "a1.2.6", "b1.7.3", "b1.8.1",
            "1.0", "1.4.7", "1.5.2", "1.8.9", "1.12.2", "1.16.5",
            "20w14a", "19w02a", "3D Shareware", "1.16.5-rc1",
        ] {
            assert_eq!(infer_java_major(v), 8, "{v} should run on Java 8");
        }
    }

    #[test]
    fn mid_and_new_versions_get_17_21_25() {
        assert_eq!(infer_java_major("1.17.1"), 17);
        assert_eq!(infer_java_major("1.20.4"), 17);
        assert_eq!(infer_java_major("21w38a"), 17);
        assert_eq!(infer_java_major("22w11a"), 17);
        assert_eq!(infer_java_major("1.20.5"), 21);
        assert_eq!(infer_java_major("1.21.1"), 21);
        assert_eq!(infer_java_major("23w51a"), 21);
        assert_eq!(infer_java_major("24w12a"), 21);
        assert_eq!(infer_java_major("26.1"), 25);
        assert_eq!(infer_java_major("26.3"), 25);
    }
}

pub async fn load_manifest(
    http_client: &Client,
    mc_dir: &PathBuf,
) -> Result<VersionManifest, String> {
    let manifest_url = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";
    let cache_path = mc_dir.join("version_manifest_cache.json");

    // Fresh disk cache -> no network round-trip at all (big launch-lag win,
    // and lets already-downloaded old versions launch while offline).
    if let Ok(meta) = fs::metadata(&cache_path) {
        if let Ok(modified) = meta.modified() {
            if modified.elapsed().map(|age| age < MANIFEST_CACHE_TTL).unwrap_or(false) {
                if let Ok(content) = fs::read_to_string(&cache_path) {
                    if let Ok(manifest) = serde_json::from_str::<VersionManifest>(&content) {
                        return Ok(manifest);
                    }
                }
            }
        }
    }

    match http_client.get(manifest_url).send().await {
        Ok(resp) if resp.status().is_success() => {
            let text = resp.text().await.map_err(|e| e.to_string())?;
            let manifest: VersionManifest =
                serde_json::from_str(&text).map_err(|e| e.to_string())?;
            // Refresh cache for the next launches (best effort).
            let _ = fs::create_dir_all(mc_dir);
            let _ = fs::write(&cache_path, &text);
            Ok(manifest)
        }
        // Network failed / bad status: fall back to any cached copy so that
        // previously downloaded (incl. old) versions still launch offline.
        _ => {
            if let Ok(content) = fs::read_to_string(&cache_path) {
                if let Ok(manifest) = serde_json::from_str::<VersionManifest>(&content) {
                    return Ok(manifest);
                }
            }
            Err("Could not fetch the Mojang version manifest (no network and no cached copy)".to_string())
        }
    }
}

pub async fn get_vanilla_version_data(
    vanilla_jar_path: &mut PathBuf,
    game_version: & String,
    http_client: &mut Client,
    progress: ProgressFn<'_>,
    target_data: &mut VersionData,
    vanilla_data: &mut VersionData,
    mc_dir: & PathBuf,
    required_java_major: &mut u32,
    required_java_component: &mut Option<String>,
    asset_index_info: &mut AssetIndexInfo
)-> Result<(), String>{
    progress(12, "Fetching version manifest...");
    let manifest = load_manifest(http_client, mc_dir).await?;

    let game_version_info = manifest.versions.iter()
        .find(|v| v.id == *game_version)
        .ok_or_else(|| format!("Version {} not found in the Mojang manifest", game_version))?;

    // Manifest `javaVersion` wins when present; otherwise infer from the
    // version number so old versions get Java 8/17 instead of 21. The
    // component name (`jre-legacy`, `java-runtime-delta`, ...) is what
    // selects the exact Mojang runtime build to download, launcher-style.
    *required_java_major = infer_java_major(game_version);
    *required_java_component = None;
    if let Some(j_info) = &game_version_info.java_version {
        *required_java_major = j_info.major_version;
        if !j_info.component.trim().is_empty() {
            *required_java_component = Some(j_info.component.clone());
        }
    }

    let vanilla_dir = mc_dir.join("versions").join(&game_version);
    fs::create_dir_all(&vanilla_dir).map_err(|e| e.to_string())?;
    let vanilla_json_path = vanilla_dir.join(format!("{}.json", game_version));
    *vanilla_jar_path = vanilla_dir.join(format!("{}.jar", game_version));

    progress(18, "Downloading version JSON data...");
    download_file(http_client, &game_version_info.url, &vanilla_json_path).await.map_err(|e| e.to_string())?;
    let vanilla_json_content = fs::read_to_string(&vanilla_json_path).map_err(|e| e.to_string())?;
    *vanilla_data = serde_json::from_str(&vanilla_json_content).map_err(|e| e.to_string())?;

    // The profile JSON repeats `javaVersion`; prefer it when the
    // manifest entry had none (ancient snapshots).
    if let Some(j_info) = &vanilla_data.java_version {
        *required_java_major = j_info.major_version;
        if !j_info.component.trim().is_empty() {
            *required_java_component = Some(j_info.component.clone());
        }
    }

    match &vanilla_data.downloads {
        Some(downloads) => {
            progress(24, "Downloading client JAR file...");
            download_file(http_client, &downloads.client.url, vanilla_jar_path).await.map_err(|e| e.to_string())?;
        }
        None => {
            // Ancient versions (<= 1.5.2) have no `downloads` block; their
            // client jar lives at the legacy S3 location.
            progress(24, "Downloading client JAR file...");
            let legacy_url = format!(
                "https://s3.amazonaws.com/Minecraft.Download/versions/{0}/{0}.jar",
                game_version
            );
            download_file(http_client, &legacy_url, vanilla_jar_path).await.map_err(|e| e.to_string())?;
        }
    }

    // Very old versions have no asset index. Don't hard-fail the launch:
    // leave it empty and let the caller skip asset downloading / args.
    *asset_index_info = vanilla_data.asset_index.clone()
        .filter(|a| !a.id.is_empty())
        .unwrap_or_default();

    *target_data = vanilla_data.clone();
    Ok(())
}

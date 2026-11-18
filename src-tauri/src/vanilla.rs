use crate::{file::download_file, version::AssetIndexInfo};
use std::path::PathBuf;
use crate::version::{VersionData, VersionManifest};
use reqwest::Client;

use std::fs::{self};
use tauri::Emitter;

pub async fn get_vanilla_version_data(
    vanilla_jar_path: &mut PathBuf,
    game_version: & String,
    http_client: &mut Client,
    app: &tauri::AppHandle,
    target_data: &mut VersionData,
    vanilla_data: &mut VersionData,
    mc_dir: & PathBuf,
    required_java_major: &mut u32,
    asset_index_info: &mut AssetIndexInfo
)-> Result<(), String>{
    let _ = app.emit("launcher-progress", serde_json::json!({ "percent": 12, "message": "Fetching version manifest..." }));
    let manifest_url = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";
    let manifest: VersionManifest = http_client.get(manifest_url).send().await.map_err(|e| e.to_string())?.json().await.map_err(|e| e.to_string())?;

    let game_version_info = manifest.versions.iter()
        .find(|v| v.id == *game_version)
        .ok_or_else(|| format!("Version {} not found in the Mojang manifest", game_version))?;

    *required_java_major = if game_version.starts_with("26.") { 25 } else { 21 };
    if let Some(j_info) = &game_version_info.java_version {
        *required_java_major = j_info.major_version;
    }

    let vanilla_dir = mc_dir.join("versions").join(&game_version);
    fs::create_dir_all(&vanilla_dir).map_err(|e| e.to_string())?;
    let vanilla_json_path = vanilla_dir.join(format!("{}.json", game_version));
    *vanilla_jar_path = vanilla_dir.join(format!("{}.jar", game_version));

    let _ = app.emit("launcher-progress", serde_json::json!({ "percent": 18, "message": "Downloading version JSON data..." }));
    download_file(&http_client, &game_version_info.url, &vanilla_json_path).await.map_err(|e| e.to_string())?;
    let vanilla_json_content = fs::read_to_string(&vanilla_json_path).map_err(|e| e.to_string())?;
    *vanilla_data = serde_json::from_str(&vanilla_json_content).map_err(|e| e.to_string())?;

    if let Some(downloads) = &vanilla_data.downloads {
        let _ = app.emit("launcher-progress", serde_json::json!({ "percent": 24, "message": "Downloading client JAR file..." }));
        download_file(&http_client, &downloads.client.url, &vanilla_jar_path).await.map_err(|e| e.to_string())?;
    }

    *asset_index_info = vanilla_data.asset_index.clone()
        .ok_or_else(|| "The version does not have an assetindex ".to_string())?;

    *target_data = vanilla_data.clone();
    Ok(())
}
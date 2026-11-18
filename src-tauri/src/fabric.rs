use serde::Deserialize;
use std::path::PathBuf;
use crate::{file::download_file, version::VersionData};
use reqwest::Client;

use std::fs::{self};
use tauri::Emitter;

#[derive(Debug, Deserialize)]
pub struct FabricLoaderResponse { loader: FabricLoaderDetails }

#[derive(Debug, Deserialize)]
pub struct FabricLoaderDetails { version: String }

pub async fn get_fabric_version_data(
    version: String,
    version_dir: PathBuf,
    game_version: &mut String,
    http_client: &mut Client,
    app: &tauri::AppHandle,
    target_data: &mut VersionData
) -> Result<(), String>
{ 
    let _ = app.emit("launcher-progress", serde_json::json!({ "percent": 28, "message": "Fetching Fabric loader profile..." }));
    let fabric_json_path = version_dir.join(format!("{}.json", version));
    if !fabric_json_path.exists() {
        let loaders_url = format!("https://meta.fabricmc.net/v2/versions/loader/{}", game_version);
        let loaders_resp: Vec<FabricLoaderResponse> = http_client.get(&loaders_url).send()
        .await.map_err(|e| e.to_string())?.json().await.map_err(|e| e.to_string())?;
     
        let loader_ver = loaders_resp.first()
                .ok_or_else(|| format!("No Fabric loader found for {}", game_version))?
            .loader.version.clone();
        let profile_url = format!("https://meta.fabricmc.net/v2/versions/loader/{}/{}/profile/json", game_version, loader_ver);
        download_file(&http_client, &profile_url, &fabric_json_path).await.map_err(|e| e.to_string())?;
    }
    let fabric_content = fs::read_to_string(&fabric_json_path)
                                .map_err(|e| e.to_string())?;

    *target_data = serde_json::from_str(&fabric_content).map_err(|e| e.to_string())?;
    Ok(())
}
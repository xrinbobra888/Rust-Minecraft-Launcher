mod dir;
mod settings;
mod java;
mod file;
mod libs;
mod fabric;
mod version;
mod vanilla;

use settings::{LauncherSettings, load_settings, save_settings};
use std::collections::{HashSet};
use std::fs::{self};
use std::process::Command;
use tauri::Emitter;
use uuid::Uuid;
use std::path::PathBuf;

use dir::{HOME_DIR, MINECRAFT_DIR, get_dir};
use java::{ensure_java_runtime};
use file::{download_file};
use fabric::{get_fabric_version_data};
use version::{VersionData, AssetIndexInfo, AssetIndexJson};
use vanilla::get_vanilla_version_data;
use libs::download_minecraft_libraries;

#[tauri::command]
fn open_minecraft_folder() -> Result<(), String> {
    let mc_dir = get_dir(MINECRAFT_DIR);
    if !mc_dir.exists() {
        fs::create_dir_all(&mc_dir).map_err(|e| e.to_string())?;
    }

    #[cfg(target_os = "windows")]
    {
        Command::new("explorer")
            .arg(mc_dir)
            .spawn()
            .map_err(|e| e.to_string())?;
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg(mc_dir)
            .spawn()
            .map_err(|e| e.to_string())?;
    }
    #[cfg(target_os = "linux")]
    {
        Command::new("xdg-open")
            .arg(mc_dir)
            .spawn()
            .map_err(|e| e.to_string())?;
    }

    Ok(())
}

#[tauri::command]
fn get_settings() -> LauncherSettings {
    load_settings()
}

#[tauri::command]
fn save_settings_cmd(settings: LauncherSettings) -> Result<(), String> {
    save_settings(&settings).map_err(|e| e.to_string())
}

#[tauri::command]
async fn launch_minecraft(
    app: tauri::AppHandle,
    username: String,
    ram_gb: u32,
    version: String,
) -> Result<String, String> {
    let result: Result<String, String> = async move {
        let _ = app.emit("launcher-progress", serde_json::json!({ "percent": 5, "message": "Initializing launcher environment..." }));

        let mc_dir = get_dir(MINECRAFT_DIR);
        let home_dir = get_dir(HOME_DIR);
        let game_dir = home_dir.join(&version);
        fs::create_dir_all(&game_dir).map_err(|e| e.to_string())?;

        let libraries_dir = mc_dir.join("libraries");
        let natives_dir = mc_dir.join("versions").join(&version).join("natives");
        let mut http_client = reqwest::Client::new();

        let is_fabric = version.ends_with("-fabric");
        let mut game_version = if is_fabric { version.replace("-fabric", "") } else { version.clone() };

        let version_dir = mc_dir.join("versions").join(&version);
        fs::create_dir_all(&version_dir).map_err(|e| e.to_string())?;

        let mut required_java_major: u32 = 0;
        let mut target_data: VersionData = VersionData::default();
        let mut vanilla_data: VersionData = VersionData::default();
        let mut asset_index_info: AssetIndexInfo = AssetIndexInfo::default();
        let mut vanilla_jar_path: PathBuf = PathBuf::new();

        get_vanilla_version_data(&mut vanilla_jar_path, &mut game_version, &mut http_client, 
                                &app, &mut target_data, &mut vanilla_data, 
                                &mc_dir, &mut required_java_major, &mut asset_index_info
                            ).await?;

        if is_fabric {
            if get_fabric_version_data(version, version_dir, &mut game_version, 
                                    &mut http_client, &app, &mut target_data)
                                    .await.is_err(){
                                        println!("Unable to retrieve fabric version data");
                                    };
        }

        let java_path = ensure_java_runtime(&http_client, required_java_major, &app).await
            .map_err(|e| format!("Java configuration error: {}", e))?;

        let _ = app.emit("launcher-progress", serde_json::json!({ "percent": 45, "message": "Processing and downloading libraries..." }));
        let mut classpath = Vec::new();
        let mut seen_libs = HashSet::new();

        let total_libs = vanilla_data.libraries.len() + if is_fabric { target_data.libraries.len() } else { 0 };
        let mut current_lib_idx = 0;

        download_minecraft_libraries(&mut vanilla_data, &mut current_lib_idx, &app, // downloading libs for vanilla
                                    &total_libs, &mut seen_libs, &libraries_dir, 
                                    &http_client, &mut classpath, &natives_dir
                                    ).await;

        if is_fabric{
            download_minecraft_libraries(&mut target_data, &mut current_lib_idx, &app, 
                                        &total_libs, &mut seen_libs, &libraries_dir, 
                                        &http_client, &mut classpath, &natives_dir
                                        ).await;
        }

        classpath.push(vanilla_jar_path.to_string_lossy().to_string());

        let _ = app.emit("launcher-progress", serde_json::json!({ "percent": 75, "message": "Downloading asset index and assets..." }));
        let asset_index_path = mc_dir.join("assets").join("indexes").join(format!("{}.json", asset_index_info.id));
        download_file(&http_client, &asset_index_info.url, &asset_index_path).await.map_err(|e| e.to_string())?;

        if let Ok(content) = fs::read_to_string(&asset_index_path) {
            if let Ok(index_json) = serde_json::from_str::<AssetIndexJson>(&content) {
                let objects_dir = mc_dir.join("assets").join("objects");
                let total_assets = index_json.objects.len();
                let mut current_asset_idx = 0;

                for (_, obj) in index_json.objects {
                    current_asset_idx += 1;
                    let hash = obj.hash;
                    if hash.len() >= 2 {
                        let sub = &hash[0..2];
                        let asset_path = objects_dir.join(sub).join(&hash);
                        if !asset_path.exists() {
                            if current_asset_idx % 20 == 0 {
                                let pct = 75 + ((current_asset_idx as f32 / total_assets as f32) * 20.0) as u32;
                                let _ = app.emit("launcher-progress", serde_json::json!({ 
                                    "percent": pct.min(95), 
                                    "message": format!("Verifying/downloading assets ({}/{})", current_asset_idx, total_assets) 
                                }));
                            }
                            let url = format!("https://resources.download.minecraft.net/{}/{}", sub, hash);
                            let _ = download_file(&http_client, &url, &asset_path).await;
                        }
                    }
                }
            }
        }

        let _ = app.emit("launcher-progress", serde_json::json!({ "percent": 98, "message": "Launching Minecraft process..." }));
        let cp_string = if cfg!(target_os = "windows") { classpath.join(";") }
                                else { classpath.join(":") };

        let offline_uuid = Uuid::new_v3(&Uuid::NAMESPACE_DNS, format!("OfflinePlayer:{}", username).as_bytes())
            .simple()
            .to_string();

        let main_class = target_data.main_class.unwrap_or_else(|| {
            if is_fabric { "net.fabricmc.loader.impl.launch.knot.KnotClient".to_string()} 
            else {"net.minecraft.client.main.Main".to_string()}
        });

        let assets_dir = mc_dir.join("assets");

        let mut cmd = Command::new(&java_path);
        cmd.arg(format!("-Xmx{}G", ram_gb))
            .arg("-XX:+UseG1GC")
            .arg("-XX:-UseAdaptiveSizePolicy")
            .arg("-XX:-OmitStackTraceInFastThrow")
            .arg("--enable-native-access=ALL-UNNAMED")
            .arg(format!("-Djava.library.path={}", natives_dir.to_string_lossy()))
            .arg("-Dfile.encoding=UTF-8")
            .arg("-cp")
            .arg(cp_string)
            .arg(main_class)
            .arg("--username").arg(&username)
            .arg("--version").arg(&game_version)
            .arg("--gameDir").arg(&game_dir) // Isolated version-specific folder in home/
            .arg("--assetsDir").arg(&assets_dir)
            .arg("--assetIndex").arg(&asset_index_info.id)
            .arg("--uuid").arg(offline_uuid)
            .arg("--accessToken").arg("0")
            .arg("--userType").arg("legacy");

        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
        }

        let status = cmd.status()
            .map_err(|e| format!("Failed to launch Java: {}.", e))?;

        if status.success() {
            let _ = app.emit("launcher-progress", serde_json::json!({ "percent": 100, "message": "Minecraft closed successfully." }));
            Ok(format!("The game ended successfully."))
        } else {
            Err(format!("The game ended with code: {:?}.", status.code()))
        }
    }.await;

    result
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .setup(|_app| Ok(()))
        .invoke_handler(tauri::generate_handler![
            get_settings,
            save_settings_cmd,
            launch_minecraft,
            open_minecraft_folder
        ])
        .run(tauri::generate_context!())
        .expect("error while building tauri application");
}
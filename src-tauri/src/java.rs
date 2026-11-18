use crate::file::{download_file};
use crate::dir::{RUNTIMES_DIR, get_dir};
use serde::Deserialize;
use std::path::PathBuf;
use std::fs::{self, File};
use flate2::read::GzDecoder;
use tar::Archive;
use tauri::Emitter;

#[allow(dead_code)]
#[derive(Debug, Deserialize, Clone)]
struct JavaVersionInfo {
    #[allow(dead_code)]
    component: String,
    #[serde(rename = "majorVersion")]
    major_version: u32,
}

pub async fn ensure_java_runtime(
    client: &reqwest::Client,
    major_version: u32,
    app: &tauri::AppHandle,
) -> Result<PathBuf, Box<dyn std::error::Error + Send + Sync>> {
    let _ = app.emit("launcher-progress", serde_json::json!({ "percent": 30, "message": format!("Checking Java {} runtime...", major_version) }));

    let runtimes_dir = get_dir(RUNTIMES_DIR);
    let java_folder_name = format!("java-runtime-{}", major_version);
    let java_home = runtimes_dir.join(&java_folder_name);

    let java_exe = if cfg!(target_os = "windows") {
        java_home.join("bin").join("java.exe")
    } else {
        java_home.join("bin").join("java")
    };

    println!("{}", java_exe.display());

    if java_exe.exists() { return Ok(java_exe); }

    let _ = app.emit("launcher-progress", serde_json::json!({ "percent": 35, "message": format!("Downloading Java {} runtime...", major_version) }));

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

    let _ = app.emit(
        "launcher-progress",
        serde_json::json!({ "percent": 42, "message": "Extracting Java runtime files..." }),
    );

    let file = File::open(&zip_path)?;

    if target_os == "windows" {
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
        let tar_gz = File::open(&zip_path)?;
        let java_path = runtimes_dir.join(format!("java-runtime-{}", major_version));

        fs::create_dir_all(&java_home)?;

        let tar = GzDecoder::new(tar_gz);
        let mut archive = Archive::new(tar);

        let mut dir_name = PathBuf::new();

        println!("Extracted the following files:");
        _ = archive
            .entries()?
            .filter_map(|e| e.ok())
            .map(|mut entry| -> Result<PathBuf, Box<dyn std::error::Error>> {
                let path = runtimes_dir.join(entry.path()?.strip_prefix("")?.to_owned());

                if dir_name.is_empty() {
                    dir_name = path.to_path_buf();
                    println!("{}", dir_name.display())
                }

                entry.unpack(&path)?;
                Ok(path)
            })
            .filter_map(|e| e.ok())
            .for_each(|x| println!("Unpacked: {}", x.display()));

        fs::rename(dir_name, runtimes_dir.join(java_path))?
    }

    let _ = fs::remove_file(&zip_path);

    if java_exe.exists() {
        Ok(java_exe)
    } else {
        Err("Could not find the Java executable file after unpacking".into())
    }
}

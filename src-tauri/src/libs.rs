use std::{collections::HashSet, path::PathBuf};
use std::collections::HashMap;
use serde::Deserialize;
use crate::{file::download_file, version::VersionData};
use std::fs::{self, File};

use tauri::Emitter;

#[derive(Debug, Deserialize, Clone)]
pub struct Library {
    pub name: String,
    pub downloads: Option<LibraryDownloads>,
    pub rules: Option<Vec<Rule>>,
    pub url: Option<String>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct Rule {
    pub action: String,
    pub os: Option<OsRule>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct OsRule {
    pub name: String,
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

pub async fn download_and_collect_lib(
    lib: &Library,
    libraries_dir: &PathBuf,
    http_client: &reqwest::Client,
    classpath: &mut Vec<String>,
    natives_dir: &PathBuf,
) {
    if !should_download_library(&lib.rules) {
        return;
    }

    if let Some(downloads) = &lib.downloads {
        if let Some(classifiers) = &downloads.classifiers {
            if let Some(native) = classifiers.get("natives-windows") {
                let filename = native.url.split('/').last().unwrap_or("native.jar");
                let native_jar = libraries_dir.join("natives_downloads").join(filename);
                if download_file(http_client, &native.url, &native_jar)
                    .await
                    .is_ok()
                {
                    let _ = extract_natives(&native_jar, natives_dir);
                }
            }
        }
    }

    let rel_path = match maven_name_to_path(&lib.name) {
        Some(p) => p,
        None => return,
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
            urls.push(artifact.url.clone());
        }
    }
    if let Some(base_url) = &lib.url {
        let rel_str = rel_path.to_string_lossy().replace('\\', "/");
        urls.push(format!("{}/{}", base_url.trim_end_matches('/'), rel_str));
    }
    let rel_str = rel_path.to_string_lossy().replace('\\', "/");
    urls.push(format!("https://maven.fabricmc.net/{}", rel_str));
    urls.push(format!("https://repo1.maven.org/maven2/{}", rel_str));
    urls.push(format!("https://libraries.minecraft.net/{}", rel_str));

    let mut success = false;
    if lib_path.exists() {
        if let Ok(meta) = fs::metadata(&lib_path) {
            if meta.len() > 100 {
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
                    if meta.len() > 100 {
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
        classpath.push(lib_path.to_string_lossy().to_string());
    }
}

fn should_download_library(rules: &Option<Vec<Rule>>) -> bool {
    let Some(rules) = rules else {
        return true;
    };
    let mut allow = true;
    for rule in rules {
        let mut os_matches = true;
        if let Some(os) = &rule.os {
            if os.name != "windows" {
                os_matches = false;
            }
        }
        if os_matches {
            if rule.action == "allow" {
                allow = true;
            } else if rule.action == "disallow" {
                allow = false;
            }
        }
    }
    allow
}

fn maven_name_to_path(name: &str) -> Option<PathBuf> {
    let parts: Vec<&str> = name.split(':').collect();
    if parts.len() >= 3 {
        let group = parts[0].replace('.', "/");
        let artifact = parts[1];
        let version = parts[2];
        Some(
            PathBuf::from(group)
                .join(artifact)
                .join(version)
                .join(format!("{}-{}.jar", artifact, version)),
        )
    } else {
        None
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
        let mut file = archive.by_index(i)?;
        let name = file.name().to_string();
        if name.starts_with("META-INF") {
            continue;
        }
        let out_path = target_dir.join(&name);
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut outfile = File::create(&out_path)?;
        std::io::copy(&mut file, &mut outfile)?;
    }
    Ok(())
}

pub async fn download_minecraft_libraries(
    data: &mut VersionData,
    current_lib_idx: &mut i32,
    app: &tauri::AppHandle,
    total_libs: &usize,
    seen_libs: &mut HashSet<String>

    , libraries_dir: &PathBuf
    , http_client: &reqwest::Client
    , classpath: &mut Vec<String>
    , natives_dir: &PathBuf
){
    for lib in &data.libraries {
            *current_lib_idx += 1;
            let lib_name_short = lib.name.split(':').nth(1).unwrap_or("library");
            let pct = 45 + ((*current_lib_idx as f32 / *total_libs as f32) * 25.0) as u32;
            let _ = app.emit("launcher-progress", serde_json::json!({ 
                "percent": pct.min(70), 
                "message": format!("Downloading library: {} ({}/{})", lib_name_short, current_lib_idx, total_libs) 
            }));

            let parts: Vec<&str> = lib.name.split(':').collect();
            if parts.len() >= 2 { seen_libs.insert(format!("{}:{}", parts[0], parts[1]));}

            download_and_collect_lib(lib, &libraries_dir, &http_client, classpath, &natives_dir).await;
        }
}
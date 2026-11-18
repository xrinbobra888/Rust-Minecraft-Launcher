use std::io::Write;
use std::fs::{self, File};
use std::path::PathBuf;


pub async fn download_file(
    client: &reqwest::Client,
    url: &str,
    target_path: &PathBuf,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    if let Some(parent) = target_path.parent() {
        fs::create_dir_all(parent)?;
    }

    if target_path.exists() {
        if let Ok(metadata) = fs::metadata(target_path) {
            if metadata.len() > 100 {
                if let Ok(file) = File::open(target_path) {
                    println!("{}", target_path.display());
                    if target_path
                        .extension()
                        .map_or(false, |e| e == "zip" || e == "jar")
                    {
                        if zip::ZipArchive::new(file).is_ok() {
                            return Ok(());
                        }
                    } else {
                        return Ok(());
                    }
                }
            }
        }
        let _ = fs::remove_file(target_path);
    }

    let response = client.get(url).send().await?;
    if !response.status().is_success() {
        return Err(format!("HTTP статус {} для {}", response.status(), url).into());
    }

    let bytes = response.bytes().await?;
    let mut file = File::create(target_path)?;
    file.write_all(&bytes)?;

    Ok(())
}
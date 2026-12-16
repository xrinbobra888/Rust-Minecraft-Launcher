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
        let valid_existing = fs::metadata(target_path).map(|meta| {
            if meta.len() == 0 {
                return false;
            }
            let is_zip_ext = target_path
                .extension()
                .map_or(false, |e| e == "zip" || e == "jar");
            if is_zip_ext {
                File::open(target_path)
                    .ok()
                    .map(|file| zip::ZipArchive::new(file).is_ok())
                    .unwrap_or(false)
            } else {
                // JSON/text files: any non-empty existing file is reused,
                // even small ones (previously <=100 bytes were deleted
                // and re-downloaded on every launch).
                true
            }
        }).unwrap_or(false);
        if valid_existing {
            return Ok(());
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
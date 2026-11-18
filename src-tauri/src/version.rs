use serde::Deserialize;
use std::collections::HashMap;
use crate::libs::Library;

#[derive(Debug, Deserialize)]
pub struct VersionManifest {
    pub versions: Vec<VersionInfo>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct VersionInfo {
    pub id: String,
    #[serde(rename = "type")]
    #[allow(dead_code)]
    pub version_type: String,
    pub url: String,
    #[serde(rename = "javaVersion")]
    pub java_version: Option<JavaVersionInfo>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct JavaVersionInfo {
    #[allow(dead_code)]
    pub component: String,
    #[serde(rename = "majorVersion")]
    pub major_version: u32,
}

#[derive(Debug, Deserialize, Clone)]
pub struct DownloadFile {
    pub url: String,
}

#[derive(Debug, Deserialize, Clone)]
pub struct VersionDownloads {
    pub client: DownloadFile,
}

#[derive(Debug, Default, Deserialize, Clone)]
pub struct AssetIndexInfo {
    pub id: String,
    pub url: String,
}

#[derive(Debug, Deserialize)]
pub struct AssetIndexJson {
    pub objects: HashMap<String, AssetObject>,
}

#[derive(Debug, Deserialize)]
pub struct AssetObject {
    pub hash: String,
}

#[derive(Debug, Default, Deserialize, Clone)]
pub struct VersionData {
    #[allow(dead_code)]
    pub id: String,
    pub downloads: Option<VersionDownloads>,
    pub libraries: Vec<Library>,
    #[serde(rename = "mainClass")]
    pub main_class: Option<String>,
    #[serde(rename = "assetIndex")]
    pub asset_index: Option<AssetIndexInfo>,
    #[serde(rename = "inheritsFrom")]
    #[allow(dead_code)]
    pub inherits_from: Option<String>,
}
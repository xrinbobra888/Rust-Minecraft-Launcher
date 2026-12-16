use std::path::PathBuf;
use std::sync::RwLock;

pub static MINECRAFT_DIR: &str = ".minecraft";
pub static RUNTIMES_DIR: &str = if cfg!(target_os = "windows"){".minecraft\\runtimes"}
                                    else {".minecraft/runtimes"};
pub static HOME_DIR: &str = if cfg!(target_os = "windows"){".minecraft\\home"}
                                else {".minecraft/home"};

/// User-chosen Minecraft folder (Settings -> General). When set, every
/// `.minecraft`-relative path resolves under it instead of the default
/// `%APPDATA%/.minecraft`, so the game can live on any disk/folder.
static MC_OVERRIDE: RwLock<Option<PathBuf>> = RwLock::new(None);

pub fn set_minecraft_dir_override(path: Option<PathBuf>) {
    let cleaned = path.filter(|p| !p.as_os_str().is_empty());
    if let Ok(mut slot) = MC_OVERRIDE.write() {
        *slot = cleaned;
    }
}

pub fn minecraft_dir_override() -> Option<PathBuf> {
    MC_OVERRIDE.read().ok().and_then(|slot| slot.clone())
}

pub fn get_dir(dir: &str) -> PathBuf {
    if let Some(base) = minecraft_dir_override() {
        // ".minecraft"            -> base
        // ".minecraft\home"       -> base/home
        // ".minecraft\runtimes\x" -> base/runtimes/x
        let rest = dir
            .strip_prefix(".minecraft\\")
            .or_else(|| dir.strip_prefix(".minecraft/"))
            .or_else(|| if dir == ".minecraft" { Some("") } else { None });
        if let Some(rest) = rest {
            if rest.is_empty() {
                let _ = rest;
                return base;
            }
            return base.join(rest);
        }
    }
    let mut path = dirs::data_dir().expect("Could not find Appdata");
    path.push(dir);
    path
}

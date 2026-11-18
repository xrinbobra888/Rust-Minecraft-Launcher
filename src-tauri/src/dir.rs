use std::path::PathBuf;

pub static MINECRAFT_DIR: &str = ".minecraft";
pub static RUNTIMES_DIR: &str = if cfg!(target_os = "windows"){".minecraft\\runtimes"}
                                    else {".minecraft/runtimes"};
pub static HOME_DIR: &str = if cfg!(target_os = "windows"){".minecraft\\home"}
                                else {".minecraft/home"};

pub fn get_dir(dir: &str) -> PathBuf {
    let mut path = dirs::data_dir().expect("Could not find Appdata");
    path.push(dir);
    path
}

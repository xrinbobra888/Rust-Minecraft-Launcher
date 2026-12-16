use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")] 
pub struct LauncherSettings {
    pub username: String,
    pub selected_version: String,
    pub ram_gb: u32,
    pub java_path: String,
    #[serde(default)]
    pub loader: String,
    /// RAM in MB (the web UI edited MB with 512MB steps). `ram_gb` stays
    /// as the derived whole-GB value the launch command receives.
    #[serde(default)]
    pub ram_mb: u32,
    #[serde(default)]
    pub gc_type: String,
    #[serde(default)]
    pub accent_color: String,
    #[serde(default)]
    pub button_color: String,
    #[serde(default)]
    pub bg_image: String,
    /// Solid background color used when no background image is set.
    #[serde(default)]
    pub bg_color: String,
    #[serde(default)]
    pub sidebar_color: String,
    /// Black overlay alpha (0..=90, percent) over a background image.
    #[serde(default = "default_bg_dim")]
    pub bg_dim: u32,
    /// UI scale percent (80..=150). 100 = default.
    #[serde(default = "default_ui_scale")]
    pub ui_scale_percent: u32,
    /// User-created instances (game version + loader combos). The first
    /// entry is the most recently created one.
    #[serde(default)]
    pub instances: Vec<InstanceInfo>,
    #[serde(default)]
    pub instances_emptied: bool,
    #[serde(default)]
    pub eula_accepted: bool,
    /// "dark" or "light" appearance mode.
    #[serde(default)]
    pub theme_mode: String,
    /// Instance icon pack: "cube" | "blocks" | "diamond" | "letters".
    #[serde(default)]
    pub icon_pack: String,
    /// All offline accounts (usernames). `username` is the active one.
    #[serde(default)]
    pub accounts: Vec<String>,
    /// Custom Minecraft folder (path to the `.minecraft` dir itself).
    /// Empty = default `%APPDATA%/.minecraft`.
    #[serde(default)]
    pub minecraft_dir: String,
    /// Discord Rich Presence on/off.
    #[serde(default = "default_true")]
    pub discord_rpc: bool,
    /// Discord application Client ID for Rich Presence (from
    /// discord.com/developers). Empty = integration inactive.
    #[serde(default)]
    pub discord_client_id: String,
}

fn default_true() -> bool {
    true
}

/// One launcher instance: a named game-version + loader combination.
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct InstanceInfo {
    pub name: String,
    pub game_version: String,
    /// Loader suffix ("vanilla", "fabric", "forge", ...).
    pub loader: String,
    /// Unix seconds when the instance was created (0 = legacy/default).
    #[serde(default)]
    pub created_at: u64,
}

/// Seed a single instance from the currently selected version/loader
/// when the user has none yet (migration from the old single-instance
/// settings and instances lists).
pub fn seed_instance_if_empty(settings: &mut LauncherSettings) {
    if settings.instances.is_empty() && !settings.instances_emptied && !settings.selected_version.is_empty() {
        let name = if settings.loader.is_empty() || settings.loader == "vanilla" {
            settings.selected_version.clone()
        } else {
            format!("{}-{}", settings.selected_version, settings.loader)
        };
        settings.instances.push(InstanceInfo {
            name,
            game_version: settings.selected_version.clone(),
            loader: if settings.loader.is_empty() {
                "vanilla".to_string()
            } else {
                settings.loader.clone()
            },
            created_at: 0,
        });
    }
}

fn default_bg_dim() -> u32 {
    65
}

fn default_ui_scale() -> u32 {
    100
}

impl Default for LauncherSettings {
    fn default() -> Self {
        Self {
            username: "Player".to_string(),
            selected_version: "1.21.4".to_string(),
            ram_gb: 4,
            java_path: "java".to_string(),
            loader: "vanilla".to_string(),
            ram_mb: 4096,
            gc_type: "G1GC".to_string(),
            accent_color: "#00b37e".to_string(),
            button_color: "#202024".to_string(),
            bg_image: String::new(),
            bg_color: "#121214".to_string(),
            sidebar_color: "#1a1a1e".to_string(),
            bg_dim: 65,
            ui_scale_percent: 100,
            instances: Vec::new(),
            instances_emptied: false,
            eula_accepted: false,
            theme_mode: "dark".to_string(),
            icon_pack: "cube".to_string(),
            accounts: Vec::new(),
            minecraft_dir: String::new(),
            discord_rpc: true,
            discord_client_id: String::new(),
        }
    }
}

pub fn get_settings_path() -> PathBuf {
    let mut path = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
    path.push("minecraft_launcher_rust");
    fs::create_dir_all(&path).ok();
    path.push("launcher_settings.json");
    path
}

fn is_light_hex(hex: &str) -> bool {
    let h = hex.trim().trim_start_matches('#');
    if h.len() < 6 {
        return false;
    }
    let Ok(r) = u32::from_str_radix(&h[0..2], 16) else { return false };
    let Ok(g) = u32::from_str_radix(&h[2..4], 16) else { return false };
    let Ok(b) = u32::from_str_radix(&h[4..6], 16) else { return false };
    (0.2126 * r as f32 + 0.7152 * g as f32 + 0.0722 * b as f32) > 140.0
}

/// Fill defaults for fields missing in older config files and keep the
/// derived fields (`ram_mb`/`ram_gb`, empty strings) consistent.
pub fn normalize_settings(settings: &mut LauncherSettings) {
    if settings.ram_mb == 0 {
        settings.ram_mb = if settings.ram_gb > 0 {
            settings.ram_gb.saturating_mul(1024)
        } else {
            4096
        };
    }
    settings.ram_mb = settings.ram_mb.clamp(512, 65536);
    settings.ram_gb = ((settings.ram_mb as f32 / 1024.0).round() as u32).max(1);
    if settings.gc_type.is_empty() {
        settings.gc_type = "G1GC".to_string();
    }
    if settings.accent_color.is_empty() {
        settings.accent_color = "#00b37e".to_string();
    }
    if settings.button_color.is_empty() {
        settings.button_color = "#202024".to_string();
    }
    if settings.bg_color.is_empty() {
        settings.bg_color = "#121214".to_string();
    }
    if settings.sidebar_color.is_empty() {
        settings.sidebar_color = "#1a1a1e".to_string();
    }
    if settings.theme_mode != "light" && settings.theme_mode != "dark" {
        settings.theme_mode = if is_light_hex(&settings.bg_color) {
            "light".to_string()
        } else {
            "dark".to_string()
        };
    }
    if !matches!(settings.icon_pack.as_str(), "cube" | "blocks" | "diamond" | "letters" | "void") {
        settings.icon_pack = "cube".to_string();
    }
    settings.bg_dim = settings.bg_dim.min(90);
    if settings.ui_scale_percent == 0 {
        settings.ui_scale_percent = 100;
    }
    settings.ui_scale_percent = settings.ui_scale_percent.clamp(80, 140);
    if settings.loader.is_empty() {
        settings.loader = "vanilla".to_string();
    }
    settings.minecraft_dir = settings.minecraft_dir.trim().to_string();
    settings.discord_client_id = settings.discord_client_id.trim().to_string();
    // Accounts: trim, drop empties/dupes, seed from the active username
    // and make sure the active account is in the list.
    let mut seen: Vec<String> = Vec::new();
    for account in settings.accounts.drain(..) {
        let account = account.trim().to_string();
        if !account.is_empty() && !seen.contains(&account) {
            seen.push(account);
        }
    }
    if settings.username.trim().is_empty() {
        settings.username = "Player".to_string();
    }
    if !seen.iter().any(|a| a == &settings.username) {
        seen.insert(0, settings.username.clone());
    }
    settings.accounts = seen;
}

/// Effective Minecraft folder override from settings (None = default).
pub fn minecraft_dir_override_from(settings: &LauncherSettings) -> Option<PathBuf> {
    let trimmed = settings.minecraft_dir.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(PathBuf::from(trimmed))
    }
}

pub fn load_settings() -> LauncherSettings {
    let path = get_settings_path();

    if path.exists() {
        if let Ok(data) = fs::read_to_string(&path) {
            if let Ok(mut settings) = serde_json::from_str::<LauncherSettings>(&data) {
                normalize_settings(&mut settings);
                crate::applog::push(format!("[Config] Прочитано конфіг: {:?}", path));
                return settings;
            }
        }
    }

    crate::applog::push(format!("[Config] Створюємо дефолтний конфіг: {:?}", path));
    let default_settings = LauncherSettings::default();
    let _ = save_settings(&default_settings);
    default_settings
}

pub fn save_settings(settings: &LauncherSettings) -> Result<(), std::io::Error> {
    save_settings_inner(settings, true)
}

/// Native UI save: writes exactly what is in memory (the user may have
/// intentionally cleared the folder override / Discord ID / group).
pub fn save_settings_native(settings: &LauncherSettings) -> Result<(), std::io::Error> {
    save_settings_inner(settings, false)
}

fn save_settings_inner(settings: &LauncherSettings, preserve_existing: bool) -> Result<(), std::io::Error> {
    let path = get_settings_path();
    let mut normalized = settings.clone();
    // The old web frontend knows nothing about instances/accounts/dir
    // overrides/Discord and would wipe them on save; preserve the
    // on-disk values for fields the payload leaves empty (Discord on/off
    // is always preserved - the web UI has no such control).
    if preserve_existing {
        if let Ok(existing) = fs::read_to_string(&path) {
            if let Ok(existing_settings) = serde_json::from_str::<LauncherSettings>(&existing) {
            if existing_settings.instances_emptied {
                normalized.instances_emptied = true;
            } else if normalized.instances.is_empty() && !existing_settings.instances.is_empty() {
                normalized.instances = existing_settings.instances.clone();
            }
            if normalized.accounts.is_empty() && !existing_settings.accounts.is_empty() {
                normalized.accounts = existing_settings.accounts.clone();
            }
            if normalized.minecraft_dir.trim().is_empty() && !existing_settings.minecraft_dir.trim().is_empty() {
                normalized.minecraft_dir = existing_settings.minecraft_dir.clone();
            }
            if normalized.discord_client_id.trim().is_empty()
                && !existing_settings.discord_client_id.trim().is_empty()
            {
                normalized.discord_client_id = existing_settings.discord_client_id.clone();
            }
            if existing_settings.eula_accepted {
                normalized.eula_accepted = true;
            }
            if normalized.theme_mode.is_empty() {
                normalized.theme_mode = existing_settings.theme_mode.clone();
            }
            if normalized.icon_pack.is_empty() {
                normalized.icon_pack = existing_settings.icon_pack.clone();
            }
            normalized.discord_rpc = existing_settings.discord_rpc;
            }
        }
    }
    normalize_settings(&mut normalized);
    let data = serde_json::to_string_pretty(&normalized)?;
    fs::write(&path, data)?;
    Ok(())
}
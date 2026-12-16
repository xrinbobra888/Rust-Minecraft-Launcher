pub mod dir;
pub mod settings;
pub mod java;
pub mod file;
pub mod libs;
pub mod fabric;
pub mod version;
pub mod vanilla;
pub mod loaders;
pub mod progress;
pub mod discord_rpc;
pub mod news;
pub mod native_ui;
pub mod username_gen;
pub mod applog;

use settings::{LauncherSettings, load_settings, save_settings};
use std::collections::HashMap;
use std::fs::{self};
use std::process::Command;
use tauri::Emitter;
use uuid::Uuid;
use std::path::PathBuf;

use dir::{HOME_DIR, MINECRAFT_DIR, get_dir};
use java::{ensure_java_runtime, windowless_java};
use file::{download_file};
use version::{ArgumentEntry, ArgumentRule, ArgumentValue, VersionData, AssetIndexInfo, AssetIndexJson};
use vanilla::get_vanilla_version_data;
use loaders::{LoaderKind, LoaderOutcome, split_instance_version, get_loader_version_data};
use libs::download_minecraft_libraries;
use progress::ProgressFn;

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

fn argument_rule_matches(rule: &ArgumentRule) -> bool {
    if let Some(os) = &rule.os {
        // `name` and `arch` are independently optional in real profiles:
        // e.g. {"os":{"arch":"x86"}} must not match an x86_64 JVM.
        if !libs::os_rule_matches(&os.name, &os.arch) {
            return false;
        }
    }
    if let Some(features) = &rule.features {
        // We launch offline, windowed, non-demo, no quick-play: every
        // feature Mojang/Forge profiles may ask about is false for us.
        for (name, required) in features {
            let _ = name;
            if *required {
                return false;
            }
        }
    }
    true
}

/// Resolve a modern `arguments.jvm`/`arguments.game` list to plain strings
/// (applying OS/feature rules; last matching rule wins).
pub fn resolve_argument_entries(entries: &[ArgumentEntry]) -> Vec<String> {
    let mut out = Vec::new();
    for entry in entries {
        match entry {
            ArgumentEntry::Plain(s) => {
                if !s.is_empty() {
                    out.push(s.clone());
                }
            }
            ArgumentEntry::Ruled(ruled) => {
                let mut allow = ruled.rules.iter().all(|r| r.action != "allow");
                for rule in &ruled.rules {
                    if argument_rule_matches(rule) {
                        allow = rule.action == "allow";
                    }
                }
                if allow {
                    match &ruled.value {
                        ArgumentValue::Single(s) => {
                            if !s.is_empty() {
                                out.push(s.clone());
                            }
                        }
                        ArgumentValue::Multiple(v) => {
                            out.extend(v.iter().filter(|s| !s.is_empty()).cloned())
                        }
                    }
                }
            }
        }
    }
    out
}

/// Merge inherited (vanilla) game arguments with a loader profile's own
/// arguments. Loader profiles that `inheritsFrom` vanilla typically only
/// carry their extras (Forge: just `--launchTarget forge_client`), so the
/// vanilla flags (`--username`, `--gameDir`, ...) must be kept. When a
/// flag appears in both, the later (loader) occurrence wins.
pub fn merge_game_args(base: &[String], extra: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for token in base.iter().chain(extra.iter()) {
        if token.starts_with("--") {
            if let Some(pos) = out.iter().position(|t| t == token) {
                // Drop the earlier occurrence (and its value, if any).
                out.remove(pos);
                if pos < out.len() && !out[pos].starts_with("--") && !out[pos].starts_with('-') {
                    out.remove(pos);
                }
            }
        }
        out.push(token.clone());
    }
    out
}

#[cfg(test)]
mod merge_game_args_tests {
    use super::merge_game_args;

    fn v(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn forge_extras_inherit_vanilla_flags() {
        // Real Forge 1.21.1 case: profile game args are only
        // "--launchTarget forge_client"; username/gameDir must survive.
        let merged = merge_game_args(
            &v(&["--username", "Player", "--version", "1.21.1", "--gameDir", "C:\\mc"]),
            &v(&["--launchTarget", "forge_client"]),
        );
        assert_eq!(
            merged,
            v(&[
                "--username", "Player", "--version", "1.21.1", "--gameDir", "C:\\mc",
                "--launchTarget", "forge_client"
            ])
        );
    }

    #[test]
    fn legacy_user_properties_becomes_empty_json() {
        // 1.8.9-1.11 legacy args verbatim: the literal token used to
        // crash Gson ("MalformedJsonException at line 1 column 3").
        let vars: Vec<(String, String)> = vec![
            ("user_properties".to_string(), "{}".to_string()),
            ("auth_player_name".to_string(), "Player".to_string()),
        ];
        let out = super::substitute_placeholders(
            "--username ${auth_player_name} --userProperties ${user_properties} --xuid ${auth_xuid}",
            &vars,
        );
        assert_eq!(out, "--username Player --userProperties {} --xuid ");
    }

    #[test]
    fn unresolved_tokens_are_stripped_not_passed_through() {
        let out = super::substitute_placeholders(
            "-Dlog4j.x=${path} --quickPlayPath=${quickPlayPath} end",
            &[],
        );
        assert_eq!(out, "-Dlog4j.x= --quickPlayPath= end");
        // No closing brace: leave the text untouched rather than loop.
        let out = super::substitute_placeholders("a ${unclosed", &[]);
        assert_eq!(out, "a ${unclosed");
    }

    #[test]
    fn later_flag_wins_and_drops_earlier_value() {
        let merged = merge_game_args(
            &v(&["--width", "854", "--username", "Player"]),
            &v(&["--width", "1920"]),
        );
        assert_eq!(merged, v(&["--username", "Player", "--width", "1920"]));
    }
}

/// Replace `${placeholder}` tokens using the given map, then strip
/// any token that is still unresolved.
///
/// The strip step matters: profiles are full of placeholders this
/// offline launcher has no value for (`${user_properties}` in
/// <=1.11 legacy args, `${auth_xuid}` in modern ones, quick-play
/// tokens, loader inventions...). Passing a literal `${...}` to the
/// game is fatal in the worst case - 1.8.9/1.9/1.10/1.11 died
/// instantly with `MalformedJsonException at line 1 column 3`
/// because `--userProperties ${user_properties}` reached Gson
/// verbatim. Empty is always safer than literal here.
pub fn substitute_placeholders(text: &str, vars: &[(String, String)]) -> String {
    let mut result = text.to_string();
    for (key, value) in vars {
        result = result.replace(&format!("${{{}}}", key), value);
    }
    loop {
        let Some(start) = result.find("${") else {
            break;
        };
        let Some(end_rel) = result[start..].find('}') else {
            break;
        };
        result.replace_range(start..start + end_rel + 1, "");
    }
    result
}

/// UI-agnostic launch core used by both the Tauri frontend and the
/// native egui frontend. Progress is reported through `progress`.
pub async fn launch_minecraft_core(
    username: String,
    ram_gb: u32,
    version: String,
    loader: Option<String>,
    gc_type: Option<String>,
    // Cooperative cancel flag (native UI "Cancel launch" button):
    // checked between download/install phases, in the asset loop,
    // and every 50ms while the game runs (kills the child).
    cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    progress: ProgressFn<'_>,
) -> Result<String, String> {
        progress(5, "Initializing launcher environment...");
        let is_cancelled = || {
            cancel
                .as_ref()
                .map(|c| c.load(std::sync::atomic::Ordering::Relaxed))
                .unwrap_or(false)
        };
        if is_cancelled() {
            return Err("Launch cancelled by user.".to_string());
        }

        let mc_dir = get_dir(MINECRAFT_DIR);
        let home_dir = get_dir(HOME_DIR);

        // New UI sends loader separately; old saved ids ("1.21.1-fabric")
        // are still understood for backward compatibility.
        let (game_version, loader_kind) = split_instance_version(&version, loader.as_deref());
        let instance_id = if loader_kind == LoaderKind::Vanilla {
            game_version.clone()
        } else {
            format!("{}-{}", game_version, loader_kind.suffix())
        };

        let game_dir = home_dir.join(&instance_id);
        fs::create_dir_all(&game_dir).map_err(|e| e.to_string())?;

        let libraries_dir = mc_dir.join("libraries");
        let natives_dir = mc_dir.join("versions").join(&instance_id).join("natives");
        let mut http_client = reqwest::Client::new();

        let mut game_version = game_version;
        let version_dir = mc_dir.join("versions").join(&instance_id);
        fs::create_dir_all(&version_dir).map_err(|e| e.to_string())?;

        let mut required_java_major: u32 = 0;
        let mut required_java_component: Option<String> = None;
        let mut target_data: VersionData = VersionData::default();
        let mut vanilla_data: VersionData = VersionData::default();
        let mut asset_index_info: AssetIndexInfo = AssetIndexInfo::default();
        let mut vanilla_jar_path: PathBuf = PathBuf::new();

        get_vanilla_version_data(&mut vanilla_jar_path, &mut game_version, &mut http_client,
                                progress, &mut target_data, &mut vanilla_data,
                                &mc_dir, &mut required_java_major, &mut required_java_component,
                                &mut asset_index_info
                            ).await?;
        if is_cancelled() {
            return Err("Launch cancelled by user.".to_string());
        }

        // Java first: the Forge/NeoForge official installer is a Java program.
        // Downloaded Mojang-style (piston-meta runtime manifest) for the
        // component this game version names; see java.rs.
        let java_path = ensure_java_runtime(&http_client, required_java_major, required_java_component.as_deref(), progress).await
            .map_err(|e| format!("Java configuration error: {}", e))?;
        if is_cancelled() {
            return Err("Launch cancelled by user.".to_string());
        }

        // Loader profile (Fabric/Quilt/Forge/NeoForge/LiteLoader/OptiFine).
        // Availability is validated here: an unsupported loader for this
        // game version fails fast with a clear error instead of launching
        // plain vanilla silently (the old behaviour).
        let mut loader_outcome = LoaderOutcome::default();
        if loader_kind != LoaderKind::Vanilla {
            loader_outcome = get_loader_version_data(
                loader_kind,
                &instance_id,
                &game_version,
                &version_dir,
                &mc_dir,
                &game_dir,
                &mut http_client,
                progress,
                &mut target_data,
                Some(&java_path),
            )
            .await
            .map_err(|e| format!("{}: {}", loader_kind.display_name(), e))?;
        }
        if is_cancelled() {
            return Err("Launch cancelled by user.".to_string());
        }
        let loader_has_profile = matches!(
            loader_kind,
            LoaderKind::Fabric
                | LoaderKind::Quilt
                | LoaderKind::Forge
                | LoaderKind::NeoForge
                | LoaderKind::ForgeOptiFine
        );

        progress(45, "Processing and downloading libraries...");
        let mut classpath = Vec::new();
        // GA+classifier -> classpath entry, for loader-over-vanilla dedup.
        let mut seen_libs: HashMap<String, String> = HashMap::new();

        let total_libs = vanilla_data.libraries.len() + if loader_has_profile { target_data.libraries.len() } else { 0 };
        let mut current_lib_idx = 0;

        download_minecraft_libraries(&mut vanilla_data, &mut current_lib_idx, progress, // downloading libs for vanilla
                                    &total_libs, &mut seen_libs, &libraries_dir,
                                    &http_client, &mut classpath, &natives_dir
                                    ).await?;

        if loader_has_profile {
            download_minecraft_libraries(&mut target_data, &mut current_lib_idx, progress,
                                        &total_libs, &mut seen_libs, &libraries_dir,
                                        &http_client, &mut classpath, &natives_dir
                                        ).await?;
        }

        classpath.push(vanilla_jar_path.to_string_lossy().to_string());

        // Loader jars that must shadow the vanilla ones (standalone OptiFine
        // patched classes, LiteLoader + launchwrapper) go first.
        for path in loader_outcome.prepend_classpath.iter().rev() {
            classpath.insert(0, path.to_string_lossy().to_string());
        }

        progress(75, "Downloading asset index and assets...");
        // Ancient versions have no asset index: skip downloading entirely
        // instead of failing the launch on an empty URL.
        let has_asset_index = !asset_index_info.id.is_empty() && !asset_index_info.url.is_empty();
        let asset_index_path = mc_dir.join("assets").join("indexes").join(format!("{}.json", asset_index_info.id));
        if has_asset_index {
            download_file(&http_client, &asset_index_info.url, &asset_index_path).await.map_err(|e| e.to_string())?;
        }

        // Legacy asset layouts (see AssetIndexJson): flags drive both
        // the reconstruction below and the ${assets_root}/${game_assets}
        // placeholder values further down.
        let mut asset_index_virtual = false;
        let mut asset_index_map_to_resources = false;

        if has_asset_index {
            if let Ok(content) = fs::read_to_string(&asset_index_path) {
            if let Ok(index_json) = serde_json::from_str::<AssetIndexJson>(&content) {
                asset_index_virtual = index_json.is_virtual;
                asset_index_map_to_resources = index_json.map_to_resources;
                let objects_dir = mc_dir.join("assets").join("objects");
                let total_assets = index_json.objects.len().max(1);

                // Collect the missing assets first, then download them
                // with bounded concurrency. Sequentially this was
                // ~10 assets/sec - a fresh version sat at 83% for
                // several minutes looking completely frozen.
                // `entries` keeps (logical path, hash, size) for the
                // legacy reconstruction step after downloading.
                let mut missing: Vec<(String, PathBuf)> = Vec::new();
                let mut entries: Vec<(String, String, Option<u64>)> = Vec::new();
                for (logical, obj) in index_json.objects {
                    let hash = obj.hash;
                    entries.push((logical, hash.clone(), obj.size));
                    if hash.len() >= 2 {
                        let sub = &hash[0..2];
                        let asset_path = objects_dir.join(sub).join(&hash);
                        if !asset_path.exists() {
                            let url = format!("https://resources.download.minecraft.net/{}/{}", sub, hash);
                            missing.push((url, asset_path));
                        }
                    }
                }
                if !missing.is_empty() {
                    progress(75, &format!("Downloading assets ({} missing)...", missing.len()));
                    let semaphore = std::sync::Arc::new(tokio::sync::Semaphore::new(16));
                    let mut set = tokio::task::JoinSet::new();
                    for (url, asset_path) in missing {
                        let client = http_client.clone();
                        let sem = semaphore.clone();
                        set.spawn(async move {
                            let _permit = sem.acquire_owned().await;
                            let _ = download_file(&client, &url, &asset_path).await;
                        });
                    }
                    let total_missing = set.len();
                    let mut done = 0usize;
                    while let Some(_) = set.join_next().await {
                        if is_cancelled() {
                            return Err("Launch cancelled by user.".to_string());
                        }
                        done += 1;
                        if done % 25 == 0 || done == total_missing {
                            let pct = 75 + ((done as f32 / total_missing.max(1) as f32) * 20.0) as u32;
                            progress(pct.min(95), &format!("Downloading assets ({}/{})", done, total_missing));
                        }
                    }
                    let _ = total_assets;
                }

                // Legacy layouts: hashed objects alone are not enough.
                // - `virtual` indexes (1.6-era): files at logical paths
                //   under assets/virtual/<index id>/, which is also what
                //   ${assets_root}/${game_assets} must point at.
                // - `map_to_resources` (pre-1.6): files at logical paths
                //   under <game dir>/resources/ (${game_assets}). This is
                //   where newsound/*.ogg & co. live; without it those
                //   versions ran silent (their own CDN hosts are dead).
                // Runs even when nothing was missing: installs made by
                // older launcher builds may have the objects but never
                // had the reconstructed tree.
                let reconstruct_target: Option<PathBuf> =
                    if asset_index_virtual {
                        Some(mc_dir.join("assets").join("virtual").join(&asset_index_info.id))
                    } else if asset_index_map_to_resources {
                        Some(game_dir.join("resources"))
                    } else {
                        None
                    };
                if let Some(target_root) = reconstruct_target {
                    progress(96, &format!("Reconstructing legacy assets ({})...", target_root.display()));
                    for (logical, hash, size) in &entries {
                        if hash.len() < 2 {
                            continue;
                        }
                        // Logical paths come from a remote index: keep
                        // them inside the target root.
                        let rel = PathBuf::from(logical);
                        if rel.components().any(|c| matches!(
                            c,
                            std::path::Component::ParentDir
                                | std::path::Component::RootDir
                                | std::path::Component::Prefix(_)
                        )) {
                            continue;
                        }
                        let dest = target_root.join(&rel);
                        let dest_ok = match (fs::metadata(&dest), size) {
                            (Ok(m), Some(want)) => m.len() == *want,
                            (Ok(m), None) => m.len() > 0,
                            _ => false,
                        };
                        if dest_ok {
                            continue;
                        }
                        let src = objects_dir.join(&hash[0..2]).join(hash);
                        if !src.exists() {
                            continue; // download failed; game will cope/report
                        }
                        let _ = fs::remove_file(&dest);
                        if let Some(parent) = dest.parent() {
                            let _ = fs::create_dir_all(parent);
                        }
                        // Hardlink first (free, same volume), copy as
                        // fallback - matches what other launchers do.
                        if fs::hard_link(&src, &dest).is_err() {
                            let _ = fs::copy(&src, &dest);
                        }
                    }
                }
            }
            }
        }

        progress(98, "Launching Minecraft process...");
        let cp_string = if cfg!(target_os = "windows") { classpath.join(";") }
                                else { classpath.join(":") };

        let offline_uuid = Uuid::new_v3(&Uuid::NAMESPACE_DNS, format!("OfflinePlayer:{}", username).as_bytes())
            .simple()
            .to_string();

        let main_class = target_data.main_class.clone().unwrap_or_else(|| {
            match loader_kind {
                LoaderKind::Fabric => "net.fabricmc.loader.impl.launch.knot.KnotClient".to_string(),
                LoaderKind::Quilt => "org.quiltmc.loader.impl.launch.knot.KnotClient".to_string(),
                LoaderKind::LiteLoader => "net.minecraft.launchwrapper.Launch".to_string(),
                _ => "net.minecraft.client.main.Main".to_string(),
            }
        });

        // ${assets_root} is the hashed-objects root, except for
        // `virtual` indexes where it (and ${game_assets}) is the
        // reconstructed virtual dir. ${game_assets} additionally
        // points at <game dir>/resources for pre-1.6
        // `map_to_resources` indexes - see the reconstruction above.
        let assets_dir = mc_dir.join("assets");
        let virtual_assets_dir = assets_dir.join("virtual").join(&asset_index_info.id);
        let effective_assets_root = if asset_index_virtual {
            virtual_assets_dir.clone()
        } else {
            assets_dir.clone()
        };
        let effective_game_assets = if asset_index_virtual {
            virtual_assets_dir
        } else if asset_index_map_to_resources {
            game_dir.join("resources")
        } else {
            assets_dir.clone()
        };

        // Placeholder substitution for profile arguments (modern structured
        // `arguments`, legacy `minecraftArguments`, Forge profiles, ...).
        // Every token found in real Mojang/loader profiles is listed;
        // anything else is stripped by substitute_placeholders.
        let placeholder_vars: Vec<(String, String)> = vec![
            ("auth_player_name".to_string(), username.clone()),
            ("auth_uuid".to_string(), offline_uuid.clone()),
            ("auth_access_token".to_string(), "0".to_string()),
            ("auth_session_token".to_string(), "0".to_string()),
            ("auth_session".to_string(), format!("0:{}", offline_uuid)),
            ("auth_xuid".to_string(), String::new()),
            // <=1.11 legacy args: `--userProperties ${user_properties}`.
            // The game Gson-parses this value; it must be a JSON object
            // (empty = no properties, correct for offline accounts).
            // Leaving the literal token crashed those versions on boot.
            ("user_properties".to_string(), "{}".to_string()),
            ("user_type".to_string(), "legacy".to_string()),
            ("version_type".to_string(), "release".to_string()),
            ("version_name".to_string(), game_version.clone()),
            ("profile_name".to_string(), instance_id.clone()),
            ("game_directory".to_string(), game_dir.to_string_lossy().to_string()),
            ("game_assets".to_string(), effective_game_assets.to_string_lossy().to_string()),
            ("assets_root".to_string(), effective_assets_root.to_string_lossy().to_string()),
            ("assets_index_name".to_string(), asset_index_info.id.clone()),
            ("natives_directory".to_string(), natives_dir.to_string_lossy().to_string()),
            ("library_directory".to_string(), libraries_dir.to_string_lossy().to_string()),
            ("classpath".to_string(), cp_string.clone()),
            // Forge 1.20.1's `-p` module path lists jars joined by
            // ${classpath_separator} (older Forge/NeoForge profiles
            // spell the modules out instead of using ${classpath}).
            // Without a value it was stripped to "" and the jars
            // glued into one invalid path - the JVM died during
            // boot-layer init before writing any log.
            ("classpath_separator".to_string(), if cfg!(windows) {
                ";".to_string()
            } else {
                ":".to_string()
            }),
            ("launcher_name".to_string(), "void-launcher".to_string()),
            ("launcher_version".to_string(), "0.0.1".to_string()),
            ("clientid".to_string(), String::new()),
            ("xuid".to_string(), String::new()),
            ("resolution_width".to_string(), "854".to_string()),
            ("resolution_height".to_string(), "480".to_string()),
            // Quick-play args are feature-gated off (see
            // argument_rule_matches); if a profile ever passes them
            // unconditionally, empty values beat literal tokens.
            ("quickPlaySingleplayer".to_string(), String::new()),
            ("quickPlayMultiplayer".to_string(), String::new()),
            ("quickPlayRealms".to_string(), String::new()),
            ("quickPlayPath".to_string(), String::new()),
            // "${arch}" appears in natives classifier templates
            // (e.g. text2speech `natives-windows-${arch}`).
            ("arch".to_string(), if cfg!(target_arch = "aarch64") {
                "aarch64".to_string()
            } else if cfg!(target_arch = "x86") {
                "x86".to_string()
            } else {
                "x86_64".to_string()
            }),
        ];
        let resolve_profile = |entries: &[ArgumentEntry]| -> Vec<String> {
            resolve_argument_entries(entries)
                .iter()
                .map(|s| substitute_placeholders(s, &placeholder_vars))
                .collect()
        };
        // Loader profiles inherit the vanilla profile: merge JVM args the
        // same way (vanilla first, loader extras after). Without this,
        // Forge loses e.g. its `-p ${classpath}` module-path handling when
        // only the loader half is applied, and vice versa.
        let inherits_vanilla = target_data.inherits_from.is_some();
        let mut profile_jvm_args: Vec<String> = Vec::new();
        if inherits_vanilla {
            if let Some(a) = &vanilla_data.arguments {
                profile_jvm_args.extend(resolve_profile(&a.jvm));
            }
        }
        if let Some(a) = &target_data.arguments {
            profile_jvm_args.extend(resolve_profile(&a.jvm));
        }

        // Garbage collector from settings (the web UI had this selector
        // but never wired it up; now it actually reaches the JVM).
        let gc_flag = match gc_type.as_deref().unwrap_or("G1GC") {
            "ZGC" => "-XX:+UseZGC",
            "Parallel" => "-XX:+UseParallelGC",
            _ => "-XX:+UseG1GC",
        };

        // Mojang log4j config, like the official launcher: download
        // the profile's logging XML to assets/log_configs and pass
        // `-Dlog4j.configurationFile=<that file>`. Without it the
        // game prints to console only and the per-instance
        // logs/latest.log the user expects is missing/thin (which
        // also hid old-version sound-system lines when debugging).
        let mut logging_arg: Option<String> = None;
        if let Some(client_logging) = vanilla_data.logging.as_ref().and_then(|l| l.client.as_ref()) {
            if let (Some(argument), Some(file)) = (&client_logging.argument, &client_logging.file) {
                if !file.url.trim().is_empty() && !file.id.trim().is_empty() {
                    let log_config_path = mc_dir
                        .join("assets")
                        .join("log_configs")
                        .join(&file.id);
                    match download_file(&http_client, &file.url, &log_config_path).await {
                        Ok(()) => {
                            // Pre-1.13 Mojang configs render the
                            // *console* appender as raw XML events
                            // (the official launcher parses them back
                            // into pretty lines; ours would spam the
                            // Console tab with markup). For those,
                            // skip the flag and keep the game's
                            // built-in config, which already writes a
                            // readable logs/latest.log in the game dir.
                            let xml_console = fs::read_to_string(&log_config_path)
                                // <XMLLayout /> and <LegacyXMLLayout /> both spam markup.
                                .map(|c| c.contains("XMLLayout"))
                                .unwrap_or(false);
                            if !xml_console {
                                logging_arg = Some(argument.replace(
                                    "${path}",
                                    &log_config_path.to_string_lossy(),
                                ));
                            }
                        }
                        Err(e) => {
                            progress(97, &format!("Could not download log config ({}), continuing without it", e));
                        }
                    }
                }
            }
        }

        // javaw.exe (Windows) instead of java.exe: same VM, but never
        // opens a console window at game launch. Output is still
        // piped/captured below. CREATE_NO_WINDOW is kept as well.
        let game_java = windowless_java(&java_path);
        let mut cmd = Command::new(&game_java);
        cmd.arg(format!("-Xmx{}G", ram_gb)).arg(gc_flag);
        if gc_flag == "-XX:+UseG1GC" {
            cmd.arg("-XX:-UseAdaptiveSizePolicy");
        }
        cmd.arg("-XX:-OmitStackTraceInFastThrow")
            .arg(format!("-Djava.library.path={}", natives_dir.to_string_lossy()))
            .arg("-Dfile.encoding=UTF-8");
        if let Some(arg) = &logging_arg {
            cmd.arg(arg);
        }
        // "--enable-native-access" is unknown to Java 8/17 JVMs and makes
        // them refuse to start ("Unrecognized option"). Old versions run on
        // Java 8/17, so only pass it to Java 21+ where MC expects it.
        if required_java_major >= 21 {
            cmd.arg("--enable-native-access=ALL-UNNAMED");
        }

        // Profile JVM args (Forge uses "-p ${classpath}" module path, etc.).
        let mut profile_has_classpath = false;
        let mut jvm_idx = 0;
        while jvm_idx < profile_jvm_args.len() {
            let arg = &profile_jvm_args[jvm_idx];
            if arg == "-p" || arg == "--module-path" {
                cmd.arg(arg);
                if jvm_idx + 1 < profile_jvm_args.len() {
                    cmd.arg(&profile_jvm_args[jvm_idx + 1]);
                    jvm_idx += 1;
                }
            } else if arg == "-cp" || arg == "-classpath" || arg == "--class-path" {
                // Pass the profile classpath through (vanilla ends
                // its JVM args with `-cp ${classpath}`, already
                // substituted above). It must NOT be skipped when a
                // module path is present: Forge 1.20.1's
                // BootstrapLauncher 1.1.2 reads its jars from
                // `java.class.path` (the "legacy classpath") and
                // dies with NoSuchElementException when it is empty,
                // even though `-p` carries the bootstrap jars.
                profile_has_classpath = true;
                cmd.arg(arg);
                if jvm_idx + 1 < profile_jvm_args.len() {
                    cmd.arg(&profile_jvm_args[jvm_idx + 1]);
                    jvm_idx += 1;
                }
            } else if arg.starts_with("-Djava.library.path=") {
                // Already set above with the same natives dir.
            } else if arg == "--enable-native-access=ALL-UNNAMED" && required_java_major >= 21 {
                // Already added above.
            } else {
                cmd.arg(arg);
            }
            jvm_idx += 1;
        }
        if !profile_has_classpath {
            cmd.arg("-cp").arg(&cp_string);
        }
        cmd.arg(&main_class);

        // Game arguments: modern profile -> legacy string -> hardcoded.
        // Loader profiles inherit vanilla and often only carry their own
        // extras (Forge: just "--launchTarget forge_client"), so when the
        // target inherits, merge vanilla game args first and let the
        // loader's flags win on duplicates. Without this Forge launched
        // with no --username/--gameDir and died instantly.
        let resolve_game_args = |data: &VersionData| -> Vec<String> {
            if let Some(args) = &data.arguments {
                let resolved = resolve_profile(&args.game);
                if !resolved.is_empty() {
                    return resolved;
                }
            }
            if let Some(legacy) = &data.minecraft_arguments {
                let substituted = substitute_placeholders(legacy, &placeholder_vars);
                return substituted.split_whitespace().map(|s| s.to_string()).collect();
            }
            Vec::new()
        };
        let target_game_args = resolve_game_args(&target_data);
        let mut final_game_args: Vec<String> = Vec::new();
        if !target_game_args.is_empty() {
            if inherits_vanilla {
                let vanilla_game_args = resolve_game_args(&vanilla_data);
                final_game_args = merge_game_args(&vanilla_game_args, &target_game_args);
            } else {
                final_game_args = target_game_args;
            }
        }
        let used_profile_game_args = !final_game_args.is_empty();
        if used_profile_game_args {
            for a in &final_game_args {
                cmd.arg(a);
            }
        }
        if !used_profile_game_args {
            cmd.arg("--username").arg(&username)
                .arg("--version").arg(&game_version)
                .arg("--gameDir").arg(&game_dir); // Isolated version-specific folder in home/
            if has_asset_index {
                cmd.arg("--assetsDir").arg(&effective_assets_root)
                    .arg("--assetIndex").arg(&asset_index_info.id);
            }
            cmd.arg("--uuid").arg(&offline_uuid)
                .arg("--accessToken").arg("0")
                .arg("--userType").arg("legacy")
                .arg("--versionType").arg("release");
        }
        for extra in &loader_outcome.extra_game_args {
            cmd.arg(extra);
        }

        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
        }

        // Capture game stdout/stderr instead of inheriting the
        // launcher's terminal: neither frontend shows the terminal,
        // so game crashes used to be completely invisible in the GUI
        // (just "game ended with code 1"). Lines are forwarded as
        // progress/log updates (throttled) and the tail is included
        // in the error text on failure.
        // Run the game with the instance folder as working directory,
        // like the official launcher: log4j writes logs/latest.log
        // relative to the CWD, so without this the logs (and crash
        // reports) landed in whatever folder the launcher itself was
        // started from (e.g. src-tauri/logs) and the instance's own
        // logs/ folder stayed empty.
        cmd.current_dir(&game_dir);
        cmd.stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        if is_cancelled() {
            return Err("Launch cancelled by user.".to_string());
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Failed to launch Java: {}.", e))?;
        // 100%, not 99%: the game process is already running at this
        // point. The native UI treats >=100 as "running"; raw game
        // stdout/stderr lines below use the 101 sentinel (mapped back
        // to 100 for display, and into the Minecraft-log tab).
        progress(100, "Minecraft launched.");

        let (line_tx, line_rx) = std::sync::mpsc::channel::<String>();
        let mut readers = Vec::new();
        let mut streams: Vec<Box<dyn std::io::Read + Send>> = Vec::new();
        if let Some(s) = child.stdout.take() {
            streams.push(Box::new(s));
        }
        if let Some(s) = child.stderr.take() {
            streams.push(Box::new(s));
        }
        for stream in streams {
            {
                let stream = stream;
                let tx = line_tx.clone();
                readers.push(std::thread::spawn(move || {
                    use std::io::BufRead;
                    let mut reader = std::io::BufReader::new(stream);
                    let mut buf = Vec::new();
                    loop {
                        buf.clear();
                        match reader.read_until(b'\n', &mut buf) {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {
                                let line = String::from_utf8_lossy(&buf)
                                    .trim_end_matches(['\n', '\r'])
                                    .to_string();
                                if tx.send(line).is_err() {
                                    break;
                                }
                            }
                        }
                    }
                }));
            }
        }
        drop(line_tx);

        let mut tail: std::collections::VecDeque<String> = std::collections::VecDeque::new();
        let drain_lines = |line_rx: &std::sync::mpsc::Receiver<String>,
                               tail: &mut std::collections::VecDeque<String>| {
            while let Ok(line) = line_rx.try_recv() {
                // 101 = a raw Minecraft stdout/stderr line, not launcher
                // progress (frontends clamp it to 100% for display and
                // route it to the Minecraft log view).
                progress(101, &line);
                tail.push_back(line);
                if tail.len() > 80 {
                    tail.pop_front();
                }
            }
        };

        let status = loop {
            drain_lines(&line_rx, &mut tail);
            if is_cancelled() {
                // "Cancel launch" while the game runs: kill the
                // child and report the cancel instead of the
                // killed process's exit code.
                let _ = child.kill();
                let _ = child.wait();
                return Err("Launch cancelled by user.".to_string());
            }
            match child.try_wait() {
                Ok(Some(s)) => break s,
                Ok(None) => std::thread::sleep(std::time::Duration::from_millis(50)),
                Err(e) => return Err(format!("Failed to wait for Java process: {}.", e)),
            }
        };
        for h in readers {
            let _ = h.join();
        }
        drain_lines(&line_rx, &mut tail);

        if status.success() {
            progress(100, "Minecraft closed successfully.");
            Ok("The game ended successfully.".to_string())
        } else {
            let tail_text = tail
                .iter()
                .rev()
                .take(12)
                .cloned()
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>()
                .join("\n");
            Err(format!(
                "The game ended with code: {:?}.\nLast game output:\n{}",
                status.code(),
                tail_text
            ))
        }
}

#[tauri::command]
async fn launch_minecraft(
    app: tauri::AppHandle,
    username: String,
    ram_gb: u32,
    version: String,
    loader: Option<String>,
    gc_type: Option<String>,
) -> Result<String, String> {
    let app2 = app.clone();
    let progress = |percent: u32, message: &str| {
        let _ = app2.emit(
            "launcher-progress",
            // 101 is the internal game-line sentinel; never show >100%.
            serde_json::json!({ "percent": percent.min(100), "message": message }),
        );
    };
    launch_minecraft_core(username, ram_gb, version, loader, gc_type, None, &progress).await
}

/// Default entry point: native egui UI. Pass `--tauri` (or set
/// `VOID_LAUNCHER_TAURI=1`) to use the old web/Tauri frontend instead.
pub fn run() {
    // Apply the custom Minecraft folder (if any) before either frontend
    // touches the filesystem.
    crate::dir::set_minecraft_dir_override(
        crate::settings::minecraft_dir_override_from(&crate::settings::load_settings()),
    );
    let args: Vec<String> = std::env::args().collect();
    let use_tauri = args.iter().any(|a| a == "--tauri")
        || std::env::var_os("VOID_LAUNCHER_TAURI").is_some();
    if use_tauri {
        run_tauri();
    } else {
        let mut launch_instance: Option<String> = None;
        let mut it = args.iter();
        while let Some(a) = it.next() {
            if a == "--instance" {
                launch_instance = it.next().cloned();
            } else if let Some(v) = a.strip_prefix("--instance=") {
                launch_instance = Some(v.to_string());
            }
        }
        native_ui::run_native(launch_instance);
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run_tauri() {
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
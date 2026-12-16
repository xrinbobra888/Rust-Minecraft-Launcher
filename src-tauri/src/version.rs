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
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub url: String,
}

#[derive(Debug, Deserialize)]
pub struct AssetIndexJson {
    pub objects: HashMap<String, AssetObject>,
    /// Legacy indexes (1.6-era snapshots) whose files the launcher
    /// must lay out under `assets/virtual/<id>/` at their logical
    /// paths, instead of (only) as hashed objects.
    #[serde(rename = "virtual", default)]
    pub is_virtual: bool,
    /// Pre-1.6 indexes: files belong under the game dir's
    /// `resources/` folder at their logical paths - this is where
    /// `newsound/`, `music/`, ... live for those versions. Skipping
    /// this made pre-1.6 games launch with no sounds at all (the
    /// game then tried its long-dead CDN hosts and gave up silently).
    #[serde(rename = "map_to_resources", default)]
    pub map_to_resources: bool,
}

#[derive(Debug, Deserialize)]
pub struct AssetObject {
    pub hash: String,
    #[serde(default)]
    pub size: Option<u64>,
}

/// One entry in a modern version's `arguments.jvm` / `arguments.game` list:
/// either a plain string, or `{rules: [...], value: string | string[]}`.
///
/// Real-world profiles are messy: rules may carry only `os.arch` (no
/// `name`), values may be numbers/bools, some entries have no `rules` at
/// all. A strict untagged enum failed on those ("data did not match any
/// variant of untagged enum ArgumentEntry" on literally every modern
/// Mojang version, whose jvm list contains
/// `{"rules":[{"action":"allow","os":{"arch":"x86"}}],...}`), so both
/// enums below deserialize tolerantly from `serde_json::Value`.
#[derive(Debug, Clone)]
pub enum ArgumentEntry {
    Plain(String),
    Ruled(RuledArgument),
}

fn value_to_string(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Null => String::new(),
        other => other.to_string(),
    }
}

impl<'de> Deserialize<'de> for ArgumentEntry {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let v = serde_json::Value::deserialize(deserializer)?;
        Ok(match v {
            serde_json::Value::String(s) => ArgumentEntry::Plain(s),
            serde_json::Value::Object(map) => {
                // Re-parse the object as a RuledArgument; on any mismatch
                // fall back to using its `value` unconditionally.
                let fallback = map.get("value").cloned().unwrap_or(serde_json::Value::Null);
                let obj = serde_json::Value::Object(map);
                match serde_json::from_value::<RuledArgument>(obj) {
                    Ok(r) => ArgumentEntry::Ruled(r),
                    Err(_) => ArgumentEntry::Ruled(RuledArgument {
                        rules: Vec::new(),
                        value: serde_json::from_value(fallback)
                            .unwrap_or(ArgumentValue::Single(String::new())),
                    }),
                }
            }
            other => ArgumentEntry::Plain(value_to_string(&other)),
        })
    }
}

#[derive(Debug, Deserialize, Clone)]
pub struct RuledArgument {
    #[serde(default)]
    pub rules: Vec<ArgumentRule>,
    #[serde(default)]
    pub value: ArgumentValue,
}

#[derive(Debug, Clone)]
pub enum ArgumentValue {
    Single(String),
    Multiple(Vec<String>),
}

impl Default for ArgumentValue {
    fn default() -> Self {
        ArgumentValue::Single(String::new())
    }
}

impl<'de> Deserialize<'de> for ArgumentValue {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let v = serde_json::Value::deserialize(deserializer)?;
        Ok(match v {
            serde_json::Value::Array(items) => {
                ArgumentValue::Multiple(items.iter().map(value_to_string).collect())
            }
            other => ArgumentValue::Single(value_to_string(&other)),
        })
    }
}

fn default_allow_action() -> String {
    "allow".to_string()
}

#[derive(Debug, Deserialize, Clone)]
pub struct ArgumentRule {
    #[serde(default = "default_allow_action")]
    pub action: String,
    #[serde(default)]
    pub os: Option<ArgumentOsRule>,
    #[serde(default)]
    pub features: Option<HashMap<String, bool>>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct ArgumentOsRule {
    /// Either field may be absent in real profiles (e.g. arch-only rules).
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    pub arch: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    pub version: Option<String>,
}

#[derive(Debug, Default, Deserialize, Clone)]
pub struct VersionArguments {
    #[serde(default)]
    pub jvm: Vec<ArgumentEntry>,
    #[serde(default)]
    pub game: Vec<ArgumentEntry>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct LoggingFile {
    pub id: String,
    #[serde(default)]
    pub url: String,
    #[allow(dead_code)]
    #[serde(default)]
    pub sha1: Option<String>,
    #[allow(dead_code)]
    #[serde(default)]
    pub size: Option<u64>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct LoggingClient {
    /// JVM flag template, usually `-Dlog4j.configurationFile=${path}`.
    #[serde(default)]
    pub argument: Option<String>,
    #[serde(default)]
    pub file: Option<LoggingFile>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct LoggingInfo {
    #[serde(default)]
    pub client: Option<LoggingClient>,
}

#[derive(Debug, Default, Deserialize, Clone)]
pub struct VersionData {
    #[allow(dead_code)]
    pub id: String,
    pub downloads: Option<VersionDownloads>,
    #[serde(default)]
    pub libraries: Vec<Library>,
    #[serde(rename = "mainClass")]
    pub main_class: Option<String>,
    #[serde(rename = "assetIndex")]
    pub asset_index: Option<AssetIndexInfo>,
    #[serde(rename = "inheritsFrom")]
    #[allow(dead_code)]
    pub inherits_from: Option<String>,
    /// Legacy (pre-1.13) single-string game arguments.
    #[serde(rename = "minecraftArguments", default)]
    pub minecraft_arguments: Option<String>,
    /// Modern structured JVM/game arguments (also used by Forge profiles).
    #[serde(default)]
    pub arguments: Option<VersionArguments>,
    /// Runtime this version expects (`jre-legacy`, `java-runtime-delta`,
    /// ... + major). The version *manifest* entry carries the same
    /// field; the profile JSON repeats it for standalone use.
    #[serde(rename = "javaVersion", default)]
    pub java_version: Option<JavaVersionInfo>,
    /// Mojang logging config (log4j2 XML). Without it the game still
    /// runs, but `logs/latest.log` in the game dir is not written the
    /// way the official launcher produces it.
    #[serde(default)]
    pub logging: Option<LoggingInfo>,
}

#[cfg(test)]
mod argument_parsing_tests {
    use super::*;

    // The exact shape that used to crash every modern launch:
    // an arch-only OS rule (no "name") at ~column 1600 of 1.20.1/1.21.x.
    #[test]
    fn arch_only_os_rule_parses() {
        let json = r#"{"id":"1.21.4","arguments":{"jvm":[
            {"rules":[{"action":"allow","os":{"arch":"x86"}}],"value":["-Xss1M","-XX:+UnlockDiagnosticVMOptions"]},
            "-Djava.library.path=${natives_directory}",
            {"rules":[{"action":"allow","os":{"name":"osx"}}],"value":["-XstartOnFirstThread"]},
            {"rules":[{"action":"allow","features":{"is_demo_user":true}}],"value":"--demo"},
            {"value":["--no-rules-entry", 42, true]}
        ],"game":["--username","${auth_player_name}"]}}"#;
        let data: VersionData = serde_json::from_str(json).expect("profile must parse");
        let args = data.arguments.expect("arguments present");
        assert_eq!(args.jvm.len(), 5);
        match &args.jvm[0] {
            ArgumentEntry::Ruled(r) => {
                assert_eq!(r.rules[0].os.as_ref().unwrap().arch.as_deref(), Some("x86"));
                assert!(r.rules[0].os.as_ref().unwrap().name.is_none());
            }
            other => panic!("expected ruled, got {other:?}"),
        }
        match &args.jvm[4] {
            ArgumentEntry::Ruled(r) => match &r.value {
                ArgumentValue::Multiple(v) => {
                    assert_eq!(v, &["--no-rules-entry".to_string(), "42".to_string(), "true".to_string()])
                }
                other => panic!("expected multiple, got {other:?}"),
            },
            other => panic!("expected ruled, got {other:?}"),
        }
    }

    /// Regression guard against the real Mojang CDN payloads (needs
    /// network): run with `cargo test -- --ignored real_mojang`.
    #[test]
    #[ignore]
    fn real_mojang_profiles_parse() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let http = reqwest::Client::new();
            let manifest_text = http
                .get("https://piston-meta.mojang.com/mc/game/version_manifest_v2.json")
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap();
            let manifest: serde_json::Value = serde_json::from_str(&manifest_text).unwrap();
            for id in ["1.21.4", "1.20.1", "1.20.5", "1.16.5", "1.12.2", "1.5.2", "26.3"] {
                let url = manifest["versions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|v| v["id"] == id)
                    .unwrap_or_else(|| panic!("{id} not in manifest"))["url"]
                    .as_str()
                    .unwrap()
                    .to_string();
                let text = http.get(&url).send().await.unwrap().text().await.unwrap();
                let parsed: Result<VersionData, _> = serde_json::from_str(&text);
                assert!(parsed.is_ok(), "{id} failed to parse: {:?}", parsed.err());
            }
        });
    }

    #[test]
    fn full_modern_version_json_parses() {
        let json = r#"{"id":"1.21.4","mainClass":"net.minecraft.client.main.Main",
            "downloads":{"client":{"sha1":"abc","size":1,"url":"https://example.invalid/client.jar"}},
            "libraries":[{"name":"org.lwjgl:lwjgl:3.3.3","rules":[{"action":"allow","os":{"name":"windows","arch":"x86"}}]}],
            "arguments":{"game":[{"rules":[{"action":"allow","features":{"has_custom_resolution":true}}],"value":["--width","854"]}],"jvm":[]}}"#;
        let data: VersionData = serde_json::from_str(json).expect("version must parse");
        assert_eq!(data.id, "1.21.4");
        assert_eq!(data.libraries.len(), 1);
    }
}
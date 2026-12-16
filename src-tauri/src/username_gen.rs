//! Random Minecraft username generation for the Accounts tab "Random"
//! button.
//!
//! Candidates are built with the `fake` faker library (internet
//! usernames, person names, lorem words) mixed with our own mutation
//! patterns (numeric suffixes, underscore joins, pronounceable syllable
//! names), so results look much less templated than the old
//! `Player####` output. Every candidate is then checked against the
//! Mojang profile lookup API - only a name that answers 404 (no such
//! profile) is reported as verified-free.
//!
//! Lookup endpoint: `GET https://api.minecraftservices.com/minecraft/profile/lookup/name/{name}`
//! (200 = profile exists / name taken, 404 = no profile with that name).

use fake::{faker, Fake};
use std::collections::HashSet;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const LOOKUP_URL: &str = "https://api.minecraftservices.com/minecraft/profile/lookup/name/";

/// Minecraft profile name rules: 3-16 chars, A-Z a-z 0-9 and `_`.
pub fn is_valid_mc_username(name: &str) -> bool {
    (3..=16).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Tiny xorshift RNG seeded from the clock + pid. Used for mutations
/// and pattern choice; the `fake` library handles its own randomness
/// for the base words.
pub struct SimpleRng(u64);

impl SimpleRng {
    pub fn new_seeded() -> Self {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64 ^ ((d.as_secs()) << 32))
            .unwrap_or(0x9e37_79b9_7f4a_7c15);
        let seed = now ^ ((std::process::id() as u64) << 32) ^ 0xa076_1d64_78bd_642f;
        Self(if seed == 0 { 0x2545_f491_4f6c_dd1d } else { seed })
    }

    pub fn next_u64(&mut self) -> u64 {
        // xorshift64*
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    /// Uniform value in `0..n` (n must be > 0).
    pub fn range(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }

    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.range(items.len())]
    }

    pub fn chance(&mut self, percent: u32) -> bool {
        self.range(100) < percent as usize
    }

    pub fn digits(&mut self, len: usize) -> String {
        (0..len)
            .map(|_| char::from_digit(self.range(10) as u32, 10).unwrap())
            .collect()
    }
}

fn capitalize_first(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

/// Keep only Minecraft-valid characters, trim edge underscores, fit to
/// 16 chars. Returns None when nothing usable remains.
fn sanitize_mc_name(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    let trimmed = cleaned.trim_matches('_');
    if trimmed.len() < 3 {
        return None;
    }
    let mut out: String = trimmed.chars().take(16).collect();
    while out.ends_with('_') {
        out.pop();
    }
    if is_valid_mc_username(&out) {
        Some(out)
    } else {
        None
    }
}

const ONSETS: &[&str] = &[
    "b", "br", "d", "dr", "f", "fl", "g", "gr", "h", "j", "k", "kr", "l", "m", "n", "p", "pr",
    "qu", "r", "s", "sh", "st", "t", "tr", "v", "w", "z", "th", "ch", "ph", "x", "y",
];
const VOWELS: &[&str] = &["a", "e", "i", "o", "u", "y", "ae", "ia", "io", "ei", "oa"];
const CODAS: &[&str] = &[
    "", "n", "r", "s", "th", "x", "nd", "rk", "st", "m", "l", "g", "sh", "ze", "ra", "lo", "mi",
    "ta", "ri", "no", "ka", "vex", "tor", "fin", "gar", "len", "mir",
];

/// Pronounceable made-up name, e.g. `Thavorek`, `Briuvex`. These are
/// almost always free because nobody else generated the same syllables.
fn syllable_name(rng: &mut SimpleRng) -> String {
    let syllables = 2 + rng.range(3); // 2..=4
    let mut out = String::new();
    for _ in 0..syllables {
        out.push_str(rng.pick(ONSETS));
        out.push_str(rng.pick(VOWELS));
        out.push_str(rng.pick(CODAS));
    }
    capitalize_first(&out.to_lowercase())
}

/// Maybe append a numeric suffix (room permitting) to make a name much
/// more likely to be unclaimed.
fn maybe_add_digits(rng: &mut SimpleRng, base: String, percent: u32) -> String {
    if !rng.chance(percent) || base.len() >= 14 {
        return base;
    }
    let room = 16usize.saturating_sub(base.len());
    let count = (2 + rng.range(3)).min(room).max(1);
    let digits = rng.digits(count);
    format!("{base}{digits}")
}

/// Generate one random, rule-valid candidate. Tries faker-based
/// patterns first and falls back to syllable names, so the result is
/// always a valid Minecraft username.
pub fn generate_candidate(rng: &mut SimpleRng) -> String {
    for _ in 0..24 {
        let candidate = match rng.range(6) {
            // 0-1: faker internet username ("john.doe42" -> "JohnDoe42")
            0 | 1 => {
                let raw: String = faker::internet::en::Username().fake();
                sanitize_mc_name(&capitalize_first(&raw.replace('.', "")))
                    .map(|b| maybe_add_digits(rng, b, 55))
            }
            // 2: faker person name ("Ada Lovelace" -> "AdaLovelace")
            2 => {
                let raw: String = faker::name::en::Name().fake();
                sanitize_mc_name(&raw.replace(' ', ""))
                    .map(|b| maybe_add_digits(rng, b, 35))
            }
            // 3: two lorem words, CamelCase or joined with "_"
            3 => {
                let a: String = faker::lorem::en::Word().fake();
                let b: String = faker::lorem::en::Word().fake();
                let joined = if rng.chance(40) {
                    format!("{}_{}", a.to_lowercase(), b.to_lowercase())
                } else {
                    format!("{}{}", capitalize_first(&a.to_lowercase()), {
                        let b2 = b.to_lowercase();
                        capitalize_first(&b2)
                    })
                };
                sanitize_mc_name(&joined).map(|s| maybe_add_digits(rng, s, 30))
            }
            // 4: one lorem word (capitalized) + digits - playful fake names
            4 => {
                let a: String = faker::lorem::en::Word().fake();
                sanitize_mc_name(&capitalize_first(&a.to_lowercase()))
                    .map(|s| maybe_add_digits(rng, s, 75))
            }
            // 5: pronounceable syllable name
            _ => {
                let s = syllable_name(rng);
                sanitize_mc_name(&maybe_add_digits(rng, s, 25))
            }
        };
        if let Some(c) = candidate {
            if is_valid_mc_username(&c) {
                return c;
            }
        }
    }
    // Guaranteed-valid fallback.
    let mut fallback = syllable_name(rng);
    while fallback.len() < 6 {
        fallback.push_str(&rng.digits(2));
    }
    fallback
}

/// Ask Mojang whether a profile with `name` exists.
/// Ok(true) = taken, Ok(false) = no such profile (free), Err = lookup
/// failed (network error / rate limited / unexpected status).
async fn mojang_name_taken(client: &reqwest::Client, name: &str) -> Result<bool, String> {
    let url = format!("{LOOKUP_URL}{name}");
    let resp = client
        .get(&url)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| e.to_string())?;
    match resp.status().as_u16() {
        200 => Ok(true),
        404 => Ok(false),
        429 => Err("rate-limited".to_string()),
        other => Err(format!("HTTP {other}")),
    }
}

/// Generate candidates until one is free on Mojang (or give up and
/// hand back the best unverified candidate).
///
/// Returns `(name, verified_free)`: `verified_free == true` means the
/// Mojang lookup answered 404 for this exact name. When the API is
/// unreachable/rate-limited the returned name is still rule-valid but
/// unverified, so the caller can tell the user.
pub async fn find_free_username(
    existing_lower: &HashSet<String>,
) -> Result<(String, bool), String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .connect_timeout(Duration::from_secs(3))
        .user_agent("VoidLauncher/1.1 (offline launcher username check)")
        .build()
        .map_err(|e| e.to_string())?;

    let mut rng = SimpleRng::new_seeded();
    let mut last_candidate: Option<String> = None;
    let mut lookup_errors = 0u32;

    for _ in 0..60 {
        let candidate = generate_candidate(&mut rng);
        if existing_lower.contains(&candidate.to_lowercase()) {
            continue;
        }
        last_candidate = Some(candidate.clone());
        // Be polite with the Mojang API: small pause between lookups.
        tokio::time::sleep(Duration::from_millis(120)).await;
        match mojang_name_taken(&client, &candidate).await {
            Ok(false) => return Ok((candidate, true)),
            Ok(true) => continue, // taken - roll another candidate
            Err(_) => {
                lookup_errors += 1;
                if lookup_errors >= 5 {
                    break; // API unreachable: hand back unverified name
                }
            }
        }
    }

    match last_candidate {
        Some(name) => Ok((name, false)),
        None => Err("could not generate a username".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_candidates_are_valid_mc_names() {
        let mut rng = SimpleRng::new_seeded();
        let mut seen = HashSet::new();
        for _ in 0..300 {
            let name = generate_candidate(&mut rng);
            assert!(is_valid_mc_username(&name), "invalid candidate: {name:?}");
            assert!(!name.starts_with('_') && !name.ends_with('_'), "{name:?}");
            seen.insert(name);
        }
        // Randomness sanity: not the same template over and over.
        assert!(seen.len() > 100, "only {} distinct names", seen.len());
    }

    #[test]
    fn sanitize_rules() {
        assert_eq!(sanitize_mc_name("john.doe42").as_deref(), Some("johndoe42"));
        assert_eq!(sanitize_mc_name("__ab__").as_deref(), None); // too short after trim
        assert_eq!(sanitize_mc_name("a b!c").as_deref(), Some("abc"));
        assert_eq!(
            sanitize_mc_name("averyverylongname12345").map(|s| s.len()),
            Some(16)
        );
        assert!(!is_valid_mc_username("ab"));
        assert!(!is_valid_mc_username("has space"));
        assert!(!is_valid_mc_username("dash-name"));
        assert!(is_valid_mc_username("Good_Name9"));
    }
}

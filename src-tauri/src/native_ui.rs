//! Native egui launcher UI.
//!
//! Same look as the old web frontend (dark `#121214` background, `#1a1a1e`
//! sidebar, green `#00b37e` accent, big PLAY button), but a real native
//! window. All launch work runs on a background thread with its own tokio
//! runtime and reports progress back through an mpsc channel.
use crate::dir::{get_dir, MINECRAFT_DIR};
use crate::loaders::{
    fetch_loader_availability, split_instance_version, LoaderAvailability, LoaderKind,
};
use crate::settings::{load_settings, minecraft_dir_override_from, normalize_settings, save_settings_native, seed_instance_if_empty, InstanceInfo, LauncherSettings};
use crate::vanilla::load_manifest;
use eframe::egui;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    /// First tab: opens on launch, holds Void Launcher changelogs and
    /// Minecraft news.
    News,
    Instances,
    Accounts,
    Console,
    Settings,
    About,
}

/// Which log stream the Console tab shows: the launcher's own lines
/// (progress, actions, errors) or the game's stdout/stderr.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ConsoleTab {
    Launcher,
    Minecraft,
}

/// Sub-tabs inside News: Launcher News opens first (default),
/// Minecraft News is the live Mojang feed.
#[derive(Clone, Copy, PartialEq, Eq)]
enum NewsSection {
    Launcher,
    Minecraft,
}

/// Sub-tabs inside Accounts (top row): the account list, and the
/// Ely.by placeholder.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AccountsSection {
    Accounts,
    ElyBy,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsSection {
    General,
    Performance,
    Appearance,
}

enum BootMsg {
    /// Truthful boot-stage line for the splash window. Only sent at
    /// points where that stage really started/finished.
    Status(String),
    Ready {
        /// (version id, build category from the Mojang manifest `type`)
        versions: Vec<(String, VersionKind)>,
        availability: LoaderAvailability,
        /// Newest release / snapshot ids from the manifest (first
        /// tab's "latest Minecraft" fallback cards). Empty if none.
        latest_release: String,
        latest_snapshot: String,
    },
}

enum LaunchMsg {
    Progress(u32, String),
    Done(Result<String, String>),
}

struct ActiveLaunch {
    id: String,
    name: String,
    rx: Receiver<LaunchMsg>,
    running: bool,
    percent: u32,
    /// Set by the launch bar's "Cancel launch" button; the launch
    /// core checks it between phases and kills the game with it.
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LaunchStatus {
    None,
    Downloading(u32),
    Running,
}

fn instance_id_for(game_version: &str, loader: &str) -> String {
    let kind = LoaderKind::parse(loader);
    if kind == LoaderKind::Vanilla {
        game_version.to_string()
    } else {
        format!("{}-{}", game_version, kind.suffix())
    }
}

const EULA_TEXT: &str = include_str!("eula.txt");

/// Startup window sizes (egui points): the launcher opens as a
/// small rectangular splash window in the center of the screen,
/// then grows into the full main window once boot finishes.
const SPLASH_WIN_SIZE: [f32; 2] = [470.0, 400.0];
const MAIN_WIN_SIZE: [f32; 2] = [940.0, 620.0];
const MAIN_WIN_MIN: [f32; 2] = [760.0, 480.0];

/// Actions from the instance right-click context menu.
enum InstanceAction {
    Launch(usize),
    Kill(usize),
    Edit(usize),
    Delete(usize),
    Copy(usize),
    Update(usize),
    Folder(usize),
    Logs(usize),
    Mods(usize),
    Screenshots(usize),
    MinecraftFolder,
    Export(usize),
    Shortcut(usize),
}

/// Avatar color per loader (list rows).
fn loader_color(kind: LoaderKind) -> egui::Color32 {
    match kind {
        LoaderKind::Vanilla => egui::Color32::from_rgb(0x8a, 0x8a, 0x93),
        LoaderKind::Fabric => egui::Color32::from_rgb(0x5b, 0x8d, 0xef),
        LoaderKind::Quilt => egui::Color32::from_rgb(0x9b, 0x6d, 0xd6),
        LoaderKind::Forge => egui::Color32::from_rgb(0xd9, 0x8a, 0x3d),
        LoaderKind::NeoForge => egui::Color32::from_rgb(0xe0, 0x67, 0x3a),
        LoaderKind::LiteLoader => egui::Color32::from_rgb(0xb0, 0x51, 0x51),
        LoaderKind::OptiFine => egui::Color32::from_rgb(0x7f, 0xb0, 0x69),
        LoaderKind::ForgeOptiFine => egui::Color32::from_rgb(0xc9, 0xa2, 0x27),
    }
}

fn draw_instance_icon(painter: &egui::Painter, center: egui::Pos2, radius: f32, pack: &str, kind: LoaderKind, base: egui::Color32) {
    let s = radius;
    match pack {
        "blocks" => {
            let rect = egui::Rect::from_center_size(center, egui::vec2(s * 2.0, s * 2.0));
            let top = egui::Rect::from_min_max(rect.min, egui::pos2(rect.max.x, rect.min.y + s * 0.7));
            let bottom = egui::Rect::from_min_max(egui::pos2(rect.min.x, top.max.y), rect.max);
            painter.rect_filled(top, 2.0, egui::Color32::from_rgb(0x5f, 0xae, 0x3f));
            painter.rect_filled(bottom, 2.0, egui::Color32::from_rgb(0x8a, 0x5a, 0x2b));
            painter.rect_stroke(rect, 2.0, egui::Stroke::new(1.0_f32, egui::Color32::from_rgba_unmultiplied(0, 0, 0, 90)));
            painter.rect_filled(egui::Rect::from_min_size(rect.min + egui::vec2(s * 0.35, top.max.y - rect.min.y + s * 0.25), egui::vec2(s * 0.45, s * 0.45)), 1.0, egui::Color32::from_rgb(0x6e, 0x45, 0x20));
            painter.rect_filled(egui::Rect::from_min_size(rect.min + egui::vec2(s * 1.15, top.max.y - rect.min.y + s * 0.7), egui::vec2(s * 0.4, s * 0.4)), 1.0, egui::Color32::from_rgb(0x6e, 0x45, 0x20));
        }
        "diamond" => {
            let pts = vec![
                egui::pos2(center.x, center.y - s),
                egui::pos2(center.x + s, center.y),
                egui::pos2(center.x, center.y + s),
                egui::pos2(center.x - s, center.y),
            ];
            painter.add(egui::Shape::convex_polygon(pts.clone(), egui::Color32::from_rgb(0x4d, 0xd6, 0xd0), egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(0x2a, 0xa8, 0xa4))));
            painter.add(egui::Shape::line_segment([pts[3], egui::pos2(center.x, center.y - s * 0.25)], egui::Stroke::new(1.0_f32, egui::Color32::from_rgba_unmultiplied(255, 255, 255, 170))));
            painter.add(egui::Shape::line_segment([pts[1], egui::pos2(center.x, center.y - s * 0.25)], egui::Stroke::new(1.0_f32, egui::Color32::from_rgba_unmultiplied(255, 255, 255, 170))));
            painter.add(egui::Shape::line_segment([egui::pos2(center.x - s * 0.5, center.y - s * 0.25), egui::pos2(center.x + s * 0.5, center.y - s * 0.25)], egui::Stroke::new(1.0_f32, egui::Color32::from_rgba_unmultiplied(255, 255, 255, 170))));
            painter.add(egui::Shape::line_segment([egui::pos2(center.x, center.y - s * 0.25), pts[2]], egui::Stroke::new(1.0_f32, egui::Color32::from_rgba_unmultiplied(0, 80, 80, 120))));
        }
        "void" => {
            // Void pack: the black outlined cube from the launcher
            // logo, with dark glass faces and glowing edges tinted
            // by loader color.
            let accent = if kind == LoaderKind::Vanilla {
                egui::Color32::from_rgb(0x8b, 0x7c, 0xff)
            } else {
                shade(base, 1.30)
            };
            let void_black = egui::Color32::from_rgb(0x05, 0x06, 0x0a);
            let top_pt = egui::pos2(center.x, center.y - s);
            let right_top = egui::pos2(center.x + s * 0.85, center.y - s * 0.5);
            let left_top = egui::pos2(center.x - s * 0.85, center.y - s * 0.5);
            let mid = egui::pos2(center.x, center.y);
            let bottom = egui::pos2(center.x, center.y + s);
            let left_bottom = egui::pos2(center.x - s * 0.85, center.y + s * 0.5);
            let right_bottom = egui::pos2(center.x + s * 0.85, center.y + s * 0.5);
            let top = vec![top_pt, right_top, mid, left_top];
            let left = vec![left_top, mid, bottom, left_bottom];
            let right = vec![mid, right_top, right_bottom, bottom];
            painter.add(egui::Shape::convex_polygon(top, lerp_color(void_black, accent, 0.36), egui::Stroke::NONE));
            painter.add(egui::Shape::convex_polygon(left, lerp_color(void_black, accent, 0.15), egui::Stroke::NONE));
            painter.add(egui::Shape::convex_polygon(right, lerp_color(void_black, accent, 0.25), egui::Stroke::NONE));
            let edge_w = (s * 0.15).max(1.5);
            let glow = egui::Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 70);
            let edges = [
                [top_pt, right_top],
                [right_top, right_bottom],
                [right_bottom, bottom],
                [bottom, left_bottom],
                [left_bottom, left_top],
                [left_top, top_pt],
                [left_top, mid],
                [right_top, mid],
                [mid, bottom],
            ];
            for [a, b] in edges {
                painter.add(egui::Shape::line_segment([a, b], egui::Stroke::new(edge_w * 2.6, glow)));
            }
            for [a, b] in edges {
                painter.add(egui::Shape::line_segment([a, b], egui::Stroke::new(edge_w, accent)));
            }
            painter.circle_filled(mid, s * 0.13, accent);
            painter.circle_filled(mid - egui::vec2(s * 0.04, s * 0.04), s * 0.05, egui::Color32::from_rgb(255, 255, 255));
        }
        "letters" => {
            painter.circle_filled(center, s, base);
            let initial = kind.display_name().chars().next().unwrap_or('V').to_string();
            painter.text(center, egui::Align2::CENTER_CENTER, initial, egui::FontId::proportional(s), best_text_on(base));
        }
        _ => {
            let top = vec![
                egui::pos2(center.x, center.y - s),
                egui::pos2(center.x + s * 0.85, center.y - s * 0.5),
                egui::pos2(center.x, center.y),
                egui::pos2(center.x - s * 0.85, center.y - s * 0.5),
            ];
            let left = vec![
                egui::pos2(center.x - s * 0.85, center.y - s * 0.5),
                egui::pos2(center.x, center.y),
                egui::pos2(center.x, center.y + s),
                egui::pos2(center.x - s * 0.85, center.y + s * 0.5),
            ];
            let right = vec![
                egui::pos2(center.x, center.y),
                egui::pos2(center.x + s * 0.85, center.y - s * 0.5),
                egui::pos2(center.x + s * 0.85, center.y + s * 0.5),
                egui::pos2(center.x, center.y + s),
            ];
            painter.add(egui::Shape::convex_polygon(top, shade(base, 1.45), egui::Stroke::NONE));
            painter.add(egui::Shape::convex_polygon(left, shade(base, 1.0), egui::Stroke::NONE));
            painter.add(egui::Shape::convex_polygon(right, shade(base, 0.62), egui::Stroke::NONE));
        }
    }
}

/// "NEW / recently added" badge: created within the last 24 hours.
fn instance_is_new(created_at: u64) -> bool {
    if created_at == 0 {
        return false;
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(created_at);
    now.saturating_sub(created_at) < 24 * 3600
}

/// The NEW badge is hidden in the UI for now. The detection above
/// and the badge drawing code below stay in place; flip this to
/// `true` to show the badge again.
const SHOW_INSTANCE_NEW_BADGE: bool = false;

/// Build category of a Mojang version id, for the Create dialog filter:
/// finished releases (1.21.1) vs unfinished ones (1.21.1-pre1, 24w33a)
/// vs ancient ones (b1.7.3, rd-132211).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum VersionKind {
    Release,
    PreRelease,
    Snapshot,
    Old,
    Classic,
}

fn version_kind(id: &str) -> VersionKind {
    let lower = id.to_lowercase();
    let bytes = lower.as_bytes();
    // rd-132211, c0.30_1c ...
    if lower.starts_with("rd-") || lower.starts_with("c0.") || lower.starts_with("classic") {
        return VersionKind::Classic;
    }
    // b1.7.3 (beta), a1.2.6 (alpha), inf-20100618 (indev)
    let old_prefix = bytes.len() >= 2
        && (bytes[0] == b'b' || bytes[0] == b'a')
        && bytes[1].is_ascii_digit();
    if old_prefix || lower.starts_with("inf-") {
        return VersionKind::Old;
    }
    // 1.21.1-pre1, 1.20-rc2, 1.RV-Pre1, 26.4-pre-1, 26.4.1-rc-2 ...
    if lower.contains("-pre") || lower.contains("-rc") {
        return VersionKind::PreRelease;
    }
    // New-style snapshot ids (26.x): 26.4-snapshot-10 ...
    if lower.contains("-snapshot") {
        return VersionKind::Snapshot;
    }
    // Classic snapshot ids carry '<week>w<day><letter>': 24w33a, 13w36a ...
    for i in 1..bytes.len().saturating_sub(1) {
        if bytes[i] == b'w' && bytes[i - 1].is_ascii_digit() && bytes[i + 1].is_ascii_digit() {
            return VersionKind::Snapshot;
        }
    }
    VersionKind::Release
}

/// Build category from the Mojang manifest's own `type` field
/// (`release` / `snapshot` / `old_alpha` / `old_beta`) - authoritative,
/// unlike guessing from the id string. Guessing broke with the 26.x
/// versioning scheme: `26.4-snapshot-10` classified as a *Release*
/// (so the Releases filter showed snapshots and the Snapshots filter
/// missed the newest ones entirely) and `inf-20100618` as a Release.
/// Pre/RC builds are `snapshot` in the manifest, split out by the
/// `-pre`/`-rc` id marker; RD/Classic are `old_alpha`, split out by
/// their `rd-`/`c0.` prefixes.
fn kind_from_manifest_type(id: &str, manifest_type: &str) -> VersionKind {
    let lower = id.to_lowercase();
    match manifest_type {
        "release" => VersionKind::Release,
        "snapshot" => {
            if lower.contains("-pre") || lower.contains("-rc") {
                VersionKind::PreRelease
            } else {
                VersionKind::Snapshot
            }
        }
        "old_alpha" | "old_beta" => {
            if lower.starts_with("rd-")
                || lower.starts_with("c0.")
                || lower.starts_with("classic")
            {
                VersionKind::Classic
            } else {
                VersionKind::Old
            }
        }
        _ => version_kind(id),
    }
}

/// Outcome flags produced by the Create/Edit window body.
#[derive(Default)]
struct CreateDialogState {
    confirmed: bool,
    cancelled: bool,
    version_changed: bool,
    loader_changed: bool,
    type_changed: bool,
}

const LOADERS: [LoaderKind; 8] = [
    LoaderKind::Vanilla,
    LoaderKind::Fabric,
    LoaderKind::Quilt,
    LoaderKind::Forge,
    LoaderKind::NeoForge,
    LoaderKind::LiteLoader,
    LoaderKind::OptiFine,
    LoaderKind::ForgeOptiFine,
];

fn parse_hex_fb(s: &str, fallback: egui::Color32) -> egui::Color32 {
    let h = s.trim().trim_start_matches('#');
    if h.len() == 6 {
        if let Ok(v) = u32::from_str_radix(h, 16) {
            return egui::Color32::from_rgb(
                ((v >> 16) & 0xff) as u8,
                ((v >> 8) & 0xff) as u8,
                (v & 0xff) as u8,
            );
        }
    }
    fallback
}

fn parse_hex(s: &str) -> egui::Color32 {
    parse_hex_fb(s, egui::Color32::from_rgb(0x00, 0xb3, 0x7e))
}

fn luminance(c: egui::Color32) -> f32 {
    (0.2126 * c.r() as f32 + 0.7152 * c.g() as f32 + 0.0722 * c.b() as f32) / 255.0
}

fn is_light(c: egui::Color32) -> bool {
    luminance(c) > 0.55
}

/// (main text, muted text) colors that stay readable on `bg`:
/// dark background -> light text, light background -> dark text.
fn contrast_text_colors(bg: egui::Color32) -> (egui::Color32, egui::Color32) {
    if is_light(bg) {
        (
            egui::Color32::from_rgb(0x14, 0x14, 0x18),
            egui::Color32::from_rgb(0x4a, 0x4a, 0x52),
        )
    } else {
        (
            egui::Color32::from_rgb(0xe1, 0xe1, 0xe6),
            egui::Color32::from_rgb(0xbc, 0xbc, 0xc4),
        )
    }
}

/// Text color that reads well on top of `bg` (button fills, badges...).
fn best_text_on(bg: egui::Color32) -> egui::Color32 {
    let lum = luminance(bg);
    // Accent fills are often saturated mid-tones: white reads best on
    // them unless the fill is genuinely pale.
    if lum > 0.62 {
        egui::Color32::from_rgb(0x14, 0x14, 0x18)
    } else {
        egui::Color32::WHITE
    }
}

fn error_color_on(bg: egui::Color32) -> egui::Color32 {
    if is_light(bg) {
        egui::Color32::from_rgb(0xb0, 0x23, 0x2e)
    } else {
        egui::Color32::from_rgb(0xff, 0x7a, 0x85)
    }
}

/// Uniform, nicer-looking button: rounded, same min height everywhere,
/// readable text on the given fill.
fn styled_button(
    label: String,
    fill: egui::Color32,
    text_color: egui::Color32,
) -> egui::Button<'static> {
    egui::Button::new(egui::RichText::new(label).color(text_color))
        .fill(fill)
        .rounding(egui::Rounding::same(8.0))
        .min_size(egui::vec2(0.0, 32.0))
}

/// Advance width (points) of `text` at `size` in the default
/// proportional font - used to size instance-row buttons to their
/// label ("Play" is narrow, "Launching" needs more room) instead of
/// one fixed width that either wastes space or clips the text.
fn measure_text_width(ctx: &egui::Context, text: &str, size: f32) -> f32 {
    ctx.fonts(|fonts| {
        fonts
            .layout_no_wrap(text.to_string(), egui::FontId::proportional(size), egui::Color32::WHITE)
            .size()
            .x
    })
}

/// Shrink `text` with an ellipsis until it fits `max_w` points at
/// `size` (instance names/subtitles must never run under the buttons
/// when those grow for a longer label).
fn fit_text_width(ctx: &egui::Context, text: &str, size: f32, max_w: f32) -> String {
    if max_w <= 0.0 || measure_text_width(ctx, text, size) <= max_w {
        return text.to_string();
    }
    let mut out: Vec<char> = text.chars().collect();
    while out.len() > 1 {
        out.pop();
        let candidate: String = out.iter().collect::<String>() + "…";
        if measure_text_width(ctx, &candidate, size) <= max_w {
            return candidate;
        }
    }
    "…".to_string()
}

/// One-click appearance presets (accent / buttons / background / sidebar).
struct ThemePreset {
    name: &'static str,
    accent: &'static str,
    button: &'static str,
    bg: &'static str,
    sidebar: &'static str,
}

const PRESETS: &[ThemePreset] = &[
    ThemePreset { name: "Void Dark", accent: "#00b37e", button: "#232329", bg: "#121215", sidebar: "#1a1a1f" },
    ThemePreset { name: "Fluent Light", accent: "#0067c8", button: "#e9e9e9", bg: "#f6f6f6", sidebar: "#ececec" },
    ThemePreset { name: "Graphite", accent: "#7cc7ff", button: "#2b2f36", bg: "#17191d", sidebar: "#202329" },
    ThemePreset { name: "Deep Ocean", accent: "#22c3d6", button: "#14313a", bg: "#0a151a", sidebar: "#102028" },
    ThemePreset { name: "Violet Dusk", accent: "#b07fff", button: "#2a2140", bg: "#14101f", sidebar: "#1d172d" },
    ThemePreset { name: "Crimson Night", accent: "#ff5c6c", button: "#332027", bg: "#180f13", sidebar: "#24161c" },
    ThemePreset { name: "Forest Deep", accent: "#8fd14f", button: "#23331f", bg: "#0f1710", sidebar: "#192518" },
    ThemePreset { name: "Sky Light", accent: "#0078d4", button: "#dfeefb", bg: "#f2f7fc", sidebar: "#e3eef7" },
    ThemePreset { name: "Sand Light", accent: "#c2611a", button: "#f0e4cf", bg: "#faf4e8", sidebar: "#f1e7d3" },
];

/// Label + color picker button + hex text field, kept in sync.
/// Returns true when the value changed.
fn color_hex_row(ui: &mut egui::Ui, label: &str, value: &mut String) -> bool {
    ui.label(label);
    let mut changed = false;
    ui.horizontal(|ui| {
        let c = parse_hex(value);
        let mut rgb = [c.r(), c.g(), c.b()];
        if egui::color_picker::color_edit_button_srgb(ui, &mut rgb).changed() {
            *value = to_hex(egui::Color32::from_rgb(rgb[0], rgb[1], rgb[2]));
            changed = true;
        }
        if ui
            .add(egui::TextEdit::singleline(value).desired_width(110.0))
            .changed()
        {
            changed = true;
        }
    });
    changed
}

fn to_hex(c: egui::Color32) -> String {
    format!("#{:02x}{:02x}{:02x}", c.r(), c.g(), c.b())
}

fn lerp_color(a: egui::Color32, b: egui::Color32, t: f32) -> egui::Color32 {
    let t = t.clamp(0.0, 1.0);
    let mix = |x: u8, y: u8| ((x as f32) + ((y as f32) - (x as f32)) * t).round() as u8;
    egui::Color32::from_rgb(mix(a.r(), b.r()), mix(a.g(), b.g()), mix(a.b(), b.b()))
}

fn shade(c: egui::Color32, f: f32) -> egui::Color32 {
    egui::Color32::from_rgb(
        (c.r() as f32 * f) as u8,
        (c.g() as f32 * f) as u8,
        (c.b() as f32 * f) as u8,
    )
}

/// Void Launcher News entries (changelogs), newest first. Shown in
/// the Launcher News sub-tab of the News tab.
struct VoidNewsEntry {
    title: &'static str,
    date: &'static str,
    lines: &'static [&'static str],
}

const VOID_NEWS: &[VoidNewsEntry] = &[
    VoidNewsEntry {
        title: "News tabs, logs, instances, Discord",
        date: "December 2026",
        lines: &[
            "News is the first tab and opens on launch.",
            "Launcher News and Minecraft News are separate sub-tabs.",
            "Every Minecraft news post has an Open post button.",
            "Console and Logs now has Launcher Log and Minecraft Log.",
            "The Instances list fills the whole launcher height.",
            "Instance buttons fit their labels. Rows fit their buttons.",
            "Instance groups are removed.",
            "The instance side menu is gray when nothing is selected.",
            "Accounts now has an Ely.by sub-tab.",
            "The RAM slider thumb is smaller.",
            "Launch progress shows 100% when Minecraft starts.",
            "The .minecraft folder is scanned on launch. Installed versions become instances.",
            "About shows contributors, your OS and the build version.",
            "Startup shows a borderless splash rectangle in the center of the screen, like Blender. Then the launcher opens.",
            "Console and Logs can open in a separate window.",
            "A launch can be cancelled while it is running.",
            "Forge 1.20.1 launches again.",
            "A fifth Void icon pack recolors the black cube.",
        ],
    },
    VoidNewsEntry {
        title: "Previous build",
        date: "",
        lines: &[
            "Instance context menu: Launch, Kill, Edit, Folder, Export, Copy, Delete, Create Shortcut, Update Instance.",
            "Version filter in Create Instance: Releases, Pre-releases, Snapshots, Old Alpha and Beta, RD and Classic.",
            "Create and Edit Instance open in their own windows.",
            "Multiple offline accounts in the Accounts tab.",
            "Custom Minecraft folder in Settings, General.",
            "Theme-aware text contrast and refreshed buttons everywhere.",
        ],
    },
];

pub struct LauncherApp {
    settings: LauncherSettings,
    tab: Tab,
    section: SettingsSection,
    versions: Vec<String>,
    /// Build category per version id, from the Mojang manifest `type`.
    version_kinds: HashMap<String, VersionKind>,
    versions_loaded: bool,
    availability: Option<LoaderAvailability>,
    boot_rx: Option<Receiver<BootMsg>>,
    /// One-line truthful boot stage shown on the splash window
    /// (updated from `BootMsg::Status`, never invented locally).
    boot_status: String,
    /// When the app started; the splash stays at least ~5s and
    /// until the real boot work (versions + news) has finished.
    splash_started_at: Instant,
    splash_done: bool,
    splash_texture: Option<egui::TextureHandle>,
    splash_texture_tried: bool,
    /// Small splash window already centered on the monitor.
    splash_window_centered: bool,
    /// Window already grown from splash size to main size.
    main_window_promoted: bool,
    launches: Vec<ActiveLaunch>,
    selected_instance_idx: Option<usize>,
    eula_check: bool,
    launch_on_start: Option<String>,
    launching: bool,
    instance_deselected: bool,
    percent: u32,
    display_percent: f32,
    message: String,
    /// Launcher progress/action/error lines (Console -> Launcher Log).
    launcher_log: Vec<String>,
    /// Minecraft stdout/stderr lines (Console -> Minecraft Log).
    minecraft_log: Vec<String>,
    console_tab: ConsoleTab,
    /// Console / Logs also openable in its own OS window.
    console_window_open: bool,
    /// News tab state: fetched Minecraft entries + loading/error.
    news_section: NewsSection,
    accounts_section: AccountsSection,
    minecraft_news: Vec<crate::news::MinecraftNewsEntry>,
    news_rx: Option<Receiver<Result<Vec<crate::news::MinecraftNewsEntry>, String>>>,
    news_loading: bool,
    news_error: String,
    /// Minecraft news illustrations: decoded textures by image URL,
    /// plus the bookkeeping for the small background downloader.
    news_textures: HashMap<String, egui::TextureHandle>,
    news_images_inflight: HashSet<String>,
    news_images_failed: HashSet<String>,
    news_img_tx: Option<Sender<(String, Result<Vec<u8>, String>)>>,
    news_img_rx: Option<Receiver<(String, Result<Vec<u8>, String>)>>,
    /// Newest release / snapshot ids from the boot manifest (News
    /// fallback cards). Empty until the manifest arrives.
    latest_release: String,
    latest_snapshot: String,
    page_changed_at: Instant,
    slider_thumb: f32,
    saved_flash_at: Option<Instant>,
    bg_texture: Option<egui::TextureHandle>,
    bg_rx: Option<Receiver<Result<Vec<u8>, String>>>,
    bg_status: String,
    version_filter: String,
    // Create Instance dialog state.
    create_dialog_open: bool,
    create_modded: bool,
    create_loader: LoaderKind,
    create_version: String,
    create_filter: String,
    create_name: String,
    create_name_dirty: bool,
    /// 0=All 1=Releases 2=Pre/RC 3=Snapshots 4=Old AB 5=RD/Classic
    create_kind_filter: u8,
    /// Some(idx) while the dialog edits an existing instance.
    editing_instance_idx: Option<usize>,
    /// UI scale actually applied via set_pixels_per_point (changed only
    /// on slider release / preset click, never live while dragging).
    applied_scale_percent: u32,
    /// Slider draft; copied into settings when the drag ends.
    ui_scale_draft: u32,
    /// Completion lines from background jobs (export zip etc.).
    misc_rx: Option<Receiver<String>>,
    /// Discord Rich Presence update channel (None = RPC inactive).
    discord_tx: Option<Sender<crate::discord_rpc::DiscordActivity>>,
    discord_start_ts: i64,
    /// Throttle for progress lines pushed into the log (download loops
    /// emit one per file - pushing/rendering all of them lags frames).
    last_progress_log_at: Instant,
    last_logged_percent: u32,
    /// Name typed in the Accounts tab "add account" field.
    new_account_name: String,
    /// Random-username search (Accounts tab): Mojang-checked candidate
    /// generation running on a background thread.
    name_gen_rx: Option<Receiver<Result<(String, bool), String>>>,
    generating_name: bool,
}

impl LauncherApp {
    fn new(settings: LauncherSettings) -> Self {
        // Migrate old saved ids like "1.21.1-fabric".
        let saved_version = settings.selected_version.clone();
        let saved_loader = settings.loader.clone();
        let (game, kind) = split_instance_version(
            &saved_version,
            if saved_loader.is_empty() {
                None
            } else {
                Some(&saved_loader)
            },
        );
        let mut settings = settings;
        normalize_settings(&mut settings);
        settings.selected_version = game;
        if settings.loader.is_empty() {
            settings.loader = kind.suffix().to_string();
            if settings.loader.is_empty() {
                settings.loader = "vanilla".to_string();
            }
        }

        let (boot_tx, boot_rx) = channel::<BootMsg>();
        std::thread::spawn(move || {
            let _ = boot_thread(boot_tx);
        });

        let scale_init = settings.ui_scale_percent.clamp(80, 140);
        let mut app = Self {
            settings,
            // News is the first tab and the one that opens on launch.
            tab: Tab::News,
            section: SettingsSection::General,
            versions: Vec::new(),
            version_kinds: HashMap::new(),
            versions_loaded: false,
            availability: None,
            boot_rx: Some(boot_rx),
            boot_status: "Starting Void Launcher…".to_string(),
            splash_started_at: Instant::now(),
            splash_done: false,
            splash_texture: None,
            splash_texture_tried: false,
            splash_window_centered: false,
            main_window_promoted: false,
            launches: Vec::new(),
            selected_instance_idx: None,
            eula_check: false,
            launch_on_start: None,
            launching: false,
            instance_deselected: false,
            percent: 0,
            display_percent: 0.0,
            message: "Initializing...".to_string(),
            launcher_log: Vec::new(),
            minecraft_log: Vec::new(),
            console_tab: ConsoleTab::Launcher,
            console_window_open: false,
            news_section: NewsSection::Launcher,
            accounts_section: AccountsSection::Accounts,
            minecraft_news: Vec::new(),
            news_rx: None,
            news_loading: false,
            news_error: String::new(),
            news_textures: HashMap::new(),
            news_images_inflight: HashSet::new(),
            news_images_failed: HashSet::new(),
            news_img_tx: None,
            news_img_rx: None,
            latest_release: String::new(),
            latest_snapshot: String::new(),
            page_changed_at: Instant::now(),
            slider_thumb: 0.0,
            saved_flash_at: None,
            bg_texture: None,
            bg_rx: None,
            bg_status: String::new(),
            version_filter: String::new(),
            create_dialog_open: false,
            create_modded: false,
            create_loader: LoaderKind::Fabric,
            create_version: String::new(),
            create_filter: String::new(),
            create_name: String::new(),
            create_name_dirty: false,
            create_kind_filter: 0,
            editing_instance_idx: None,
            applied_scale_percent: scale_init,
            ui_scale_draft: scale_init,
            misc_rx: None,
            discord_tx: None,
            discord_start_ts: crate::discord_rpc::now_ts(),
            last_progress_log_at: Instant::now(),
            last_logged_percent: 0,
            new_account_name: String::new(),
            name_gen_rx: None,
            generating_name: false,
        };
        seed_instance_if_empty(&mut app.settings);
        app.selected_instance_idx = app.current_instance_index();
        crate::dir::set_minecraft_dir_override(minecraft_dir_override_from(&app.settings));
        // Whatever is already installed in .minecraft becomes
        // instances, so a fresh launcher does not start from zero.
        app.scan_minecraft_instances();
        app.selected_instance_idx = app.current_instance_index();
        // Discord Rich Presence is currently unavailable (greyed out
        // in Settings as "coming soon"), so no RPC thread is started
        // even if a Client ID is still saved from before.
        app.refresh_discord();
        // News loads in the background while the launcher boots
        // (it is the default tab, so it should be ready/populated
        // by the time the user looks at it).
        app.start_news_fetch();
        if !app.settings.bg_image.trim().is_empty() {
            app.start_bg_load();
        }
        app
    }

    fn loader_kind(&self) -> LoaderKind {
        LoaderKind::parse(&self.settings.loader)
    }

    fn loader_available(&self, kind: LoaderKind) -> bool {
        match &self.availability {
            None => true, // optimistic until fetched; backend validates again
            Some(a) => a.is_available(kind, &self.settings.selected_version),
        }
    }

    fn persist(&self) {
        let _ = save_settings_native(&self.settings);
    }

    /// Re-apply the Settings -> General Minecraft folder override now
    /// (all path helpers read it), so switching disks needs no restart.
    fn apply_minecraft_dir_override(&self) {
        crate::dir::set_minecraft_dir_override(minecraft_dir_override_from(&self.settings));
    }

    /// Append a launcher log line, dropping the oldest chunk past
    /// the cap so rendering the Console stays cheap during huge
    /// downloads.
    fn push_log_capped(&mut self, line: String) {
        self.launcher_log.push(line);
        if self.launcher_log.len() > 2000 {
            self.launcher_log.drain(..500);
        }
    }

    /// Append a Minecraft stdout/stderr line (Console -> Minecraft
    /// Log). The game can be far chattier than the launcher, so the
    /// cap is higher.
    fn push_mc_log_capped(&mut self, line: String) {
        self.minecraft_log.push(line);
        if self.minecraft_log.len() > 5000 {
            self.minecraft_log.drain(..1000);
        }
    }

    // NOTE: no restart_discord on purpose - the integration is
    // unavailable (greyed out in Settings) until the new version
    // lands, so nothing ever spawns the RPC thread.

    /// Push current state to Discord Rich Presence (no-op if inactive).
    /// Fully automatic: sitting in the launcher shows "Void Launcher",
    /// downloading/starting shows "Launching Minecraft ...", and a
    /// running game shows "Playing Minecraft ...". Called on tab
    /// switches, instance/account changes and every launch-state
    /// transition, so nobody has to press anything.
    fn refresh_discord(&self) {
        let Some(tx) = &self.discord_tx else {
            return;
        };
        let any_running = self.launches.iter().any(|l| l.running);
        let active = self
            .launches
            .iter()
            .find(|l| l.running)
            .or_else(|| self.launches.first());
        let (details, state) = if let Some(session) = active {
            let (game, kind) = split_instance_version(&session.id, None);
            let verb = if any_running { "Playing" } else { "Launching" };
            (
                format!("{} Minecraft {}", verb, game),
                format!(
                    "{} · {} · {}",
                    session.name,
                    kind.display_name(),
                    self.settings.username
                ),
            )
        } else {
            let version = self.settings.selected_version.clone();
            let inst_name = match self.current_instance_index() {
                Some(idx) => self.settings.instances[idx].name.clone(),
                None => version.clone(),
            };
            (
                "Void Launcher".to_string(),
                format!(
                    "{} · {} · {}",
                    inst_name,
                    self.loader_kind().display_name(),
                    self.settings.username
                ),
            )
        };
        let _ = tx.send(crate::discord_rpc::DiscordActivity {
            details,
            state,
            start_ts: self.discord_start_ts,
            large_image: "void_launcher".to_string(),
            large_text: "Void Launcher".to_string(),
            small_image: String::new(),
            small_text: String::new(),
        });
    }

    /// Fetch Minecraft news on a background thread (News tab). Safe
    /// to call again for Refresh; ignored while a fetch is running.
    fn start_news_fetch(&mut self) {
        if self.news_loading {
            return;
        }
        self.news_loading = true;
        self.news_error.clear();
        let (tx, rx) = channel::<Result<Vec<crate::news::MinecraftNewsEntry>, String>>();
        self.news_rx = Some(rx);
        std::thread::spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(r) => r,
                Err(e) => {
                    let _ = tx.send(Err(e.to_string()));
                    return;
                }
            };
            let result = runtime.block_on(crate::news::fetch_minecraft_news());
            let _ = tx.send(result);
        });
    }

    /// Queue illustration downloads for the given news image URLs.
    /// At most a few run at once, each URL is fetched once (failed
    /// URLs are remembered), and results land in `poll_news_images`.
    /// Called every frame the Minecraft News sub-tab is shown; it
    /// only ever starts work for URLs that are still missing.
    fn request_news_images(&mut self, urls: &[String]) {
        const MAX_INFLIGHT: usize = 6;
        let mut batch: Vec<String> = Vec::new();
        for url in urls {
            if self.news_images_inflight.len() + batch.len() >= MAX_INFLIGHT {
                break;
            }
            if url.is_empty()
                || self.news_textures.contains_key(url)
                || self.news_images_failed.contains(url)
                || self.news_images_inflight.contains(url)
                || batch.contains(url)
            {
                continue;
            }
            batch.push(url.clone());
        }
        if batch.is_empty() {
            return;
        }
        if self.news_img_rx.is_none() {
            let (tx, rx) = channel::<(String, Result<Vec<u8>, String>)>();
            self.news_img_tx = Some(tx);
            self.news_img_rx = Some(rx);
        }
        let Some(tx) = self.news_img_tx.clone() else {
            return;
        };
        for url in &batch {
            self.news_images_inflight.insert(url.clone());
        }
        std::thread::spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(r) => r,
                Err(e) => {
                    for url in &batch {
                        let _ = tx.send((url.clone(), Err(e.to_string())));
                    }
                    return;
                }
            };
            runtime.block_on(async move {
                let client = reqwest::Client::builder()
                    .timeout(Duration::from_secs(15))
                    .connect_timeout(Duration::from_secs(5))
                    .user_agent("Void-Launcher (native Minecraft launcher)")
                    .build()
                    .unwrap_or_else(|_| reqwest::Client::new());
                for url in &batch {
                    let result = async {
                        let resp = client.get(url).send().await.map_err(|e| e.to_string())?;
                        if !resp.status().is_success() {
                            return Err(format!("HTTP {}", resp.status()));
                        }
                        resp.bytes()
                            .await
                            .map(|b| b.to_vec())
                            .map_err(|e| e.to_string())
                    }
                    .await;
                    let _ = tx.send((url.clone(), result));
                }
            });
        });
    }

    /// Drain finished illustration downloads: decode them (same way
    /// as the background image) and turn them into textures. Failed
    /// or undecodable images are remembered so cards render without
    /// an illustration instead of retrying every frame.
    fn poll_news_images(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.news_img_rx else { return };
        loop {
            match rx.try_recv() {
                Ok((url, Ok(bytes))) => {
                    self.news_images_inflight.remove(&url);
                    match image::load_from_memory(&bytes) {
                        Ok(img) => {
                            let rgba = img.to_rgba8();
                            let (w, h) = rgba.dimensions();
                            let pixels = rgba.into_raw();
                            let ci = egui::ColorImage::from_rgba_unmultiplied(
                                [w as usize, h as usize],
                                &pixels,
                            );
                            let tex = ctx.load_texture(
                                format!("news-img-{}", url),
                                ci,
                                egui::TextureOptions::LINEAR,
                            );
                            self.news_textures.insert(url, tex);
                        }
                        Err(_) => {
                            self.news_images_failed.insert(url);
                        }
                    }
                    ctx.request_repaint();
                }
                Ok((url, Err(_))) => {
                    self.news_images_inflight.remove(&url);
                    self.news_images_failed.insert(url);
                    ctx.request_repaint();
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    if !self.news_images_inflight.is_empty() {
                        ctx.request_repaint();
                    }
                    break;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.news_img_rx = None;
                    self.news_img_tx = None;
                    self.news_images_inflight.clear();
                    break;
                }
            }
        }
    }

    fn accent(&self) -> egui::Color32 {
        parse_hex(&self.settings.accent_color)
    }

    fn button_bg(&self) -> egui::Color32 {
        parse_hex(&self.settings.button_color)
    }

    fn bg_color(&self) -> egui::Color32 {
        parse_hex_fb(&self.settings.bg_color, egui::Color32::from_rgb(0x12, 0x12, 0x14))
    }

    fn sidebar_color(&self) -> egui::Color32 {
        parse_hex_fb(&self.settings.sidebar_color, egui::Color32::from_rgb(0x1a, 0x1a, 0x1e))
    }

    /// Background the main text sits on (image overlay is darkened, so
    /// text on it stays light).
    fn effective_bg(&self) -> egui::Color32 {
        if self.bg_texture.is_some() {
            egui::Color32::from_rgb(0x12, 0x12, 0x14)
        } else {
            self.bg_color()
        }
    }

    fn text_main(&self) -> egui::Color32 {
        contrast_text_colors(self.effective_bg()).0
    }

    fn text_muted(&self) -> egui::Color32 {
        contrast_text_colors(self.effective_bg()).1
    }

    fn error_color(&self) -> egui::Color32 {
        error_color_on(self.effective_bg())
    }

    /// Sidebar sits on its own color, so its text follows that, not the
    /// central background.
    fn sidebar_text_main(&self) -> egui::Color32 {
        contrast_text_colors(self.sidebar_color()).0
    }

    fn sidebar_text_muted(&self) -> egui::Color32 {
        contrast_text_colors(self.sidebar_color()).1
    }

    /// Build category of a version: manifest `type` when known,
    /// id-string heuristic otherwise (e.g. a not-yet-loaded id).
    fn kind_of(&self, id: &str) -> VersionKind {
        self.version_kinds
            .get(id)
            .copied()
            .unwrap_or_else(|| version_kind(id))
    }

    /// Current UI scale as a factor (100% -> 1.0).
    fn scale_factor(&self) -> f32 {
        (self.applied_scale_percent.clamp(80, 140) as f32) / 100.0
    }

    /// Physical-size-preserving width: a 260pt column stays 260 physical
    /// pixels at any UI scale instead of overflowing the window.
    fn phys(&self, points: f32) -> f32 {
        points / self.scale_factor()
    }

    /// Apply a new UI scale (only called on slider release / preset
    /// click) and remember it so update() does not re-apply every frame.
    fn apply_ui_scale(&mut self, percent: u32) {
        let percent = percent.clamp(80, 140);
        self.settings.ui_scale_percent = percent;
        self.ui_scale_draft = percent;
        self.applied_scale_percent = percent;
        normalize_settings(&mut self.settings);
        self.persist();
    }

    fn apply_preset(&mut self, preset: &ThemePreset) {
        self.settings.accent_color = preset.accent.to_string();
        self.settings.button_color = preset.button.to_string();
        self.settings.bg_color = preset.bg.to_string();
        self.settings.sidebar_color = preset.sidebar.to_string();
        self.settings.theme_mode = if is_light(parse_hex(preset.bg)) { "light" } else { "dark" }.to_string();
        self.persist();
        self.saved_flash_at = Some(Instant::now());
    }

    fn loader_available_for(&self, kind: LoaderKind, game: &str) -> bool {
        match &self.availability {
            None => true,
            Some(a) => a.is_available(kind, game),
        }
    }

    /// Index of the instance matching the current selection, if any.
    fn current_instance_index(&self) -> Option<usize> {
        let current_kind = self.loader_kind();
        if let Some(idx) = self.selected_instance_idx {
            if let Some(inst) = self.settings.instances.get(idx) {
                if inst.game_version == self.settings.selected_version
                    && LoaderKind::parse(&inst.loader) == current_kind
                {
                    return Some(idx);
                }
            }
        }
        self.settings.instances.iter().position(|inst| {
            inst.game_version == self.settings.selected_version
                && LoaderKind::parse(&inst.loader) == current_kind
        })
    }

    fn launch_status_for_id(&self, id: &str) -> LaunchStatus {
        match self.launches.iter().find(|l| l.id == id) {
            Some(l) if l.running => LaunchStatus::Running,
            Some(l) => LaunchStatus::Downloading(l.percent),
            None => LaunchStatus::None,
        }
    }

    fn launch_status_for_inst(&self, inst: &InstanceInfo) -> LaunchStatus {
        self.launch_status_for_id(&instance_id_for(&inst.game_version, &inst.loader))
    }

    fn desired_create_name(&self) -> String {
        if self.create_modded {
            format!("{}-{}", self.create_version, self.create_loader.suffix())
        } else {
            self.create_version.clone()
        }
    }

    fn refresh_create_name(&mut self) {
        if !self.create_name_dirty {
            self.create_name = self.desired_create_name();
        }
    }

    fn open_create_dialog(&mut self) {
        self.editing_instance_idx = None;
        let current = self.loader_kind();
        self.create_modded = current != LoaderKind::Vanilla;
        self.create_loader = if current == LoaderKind::Vanilla {
            LoaderKind::Fabric
        } else {
            current
        };
        self.create_version = if self.versions.iter().any(|v| v == &self.settings.selected_version) {
            self.settings.selected_version.clone()
        } else {
            self.settings.selected_version.clone()
        };
        self.create_filter.clear();
        self.create_kind_filter = 0;
        self.create_name_dirty = false;
        self.create_name = self.desired_create_name();
        self.adjust_create_after_version_change();
        self.create_dialog_open = true;
    }

    /// Open the same dialog prefilled to edit instance `idx`.
    fn open_edit_dialog(&mut self, idx: usize) {
        let Some(inst) = self.settings.instances.get(idx).cloned() else {
            return;
        };
        let kind = LoaderKind::parse(&inst.loader);
        self.editing_instance_idx = Some(idx);
        self.create_modded = kind != LoaderKind::Vanilla;
        self.create_loader = if kind == LoaderKind::Vanilla {
            LoaderKind::Fabric
        } else {
            kind
        };
        self.create_version = inst.game_version.clone();
        self.create_filter.clear();
        self.create_kind_filter = 0;
        self.create_name = inst.name.clone();
        // Keep the existing name as-is even if type/version changes.
        self.create_name_dirty = true;
        self.create_dialog_open = true;
    }

    /// After the dialog's game version changes: refresh the auto name
    /// and, for modded instances, fall back to an available loader.
    fn adjust_create_after_version_change(&mut self) {
        self.refresh_create_name();
        if self.create_modded && !self.loader_available_for(self.create_loader, &self.create_version.clone()) {
            for kind in [
                LoaderKind::Fabric,
                LoaderKind::Quilt,
                LoaderKind::Forge,
                LoaderKind::NeoForge,
                LoaderKind::OptiFine,
                LoaderKind::LiteLoader,
                LoaderKind::ForgeOptiFine,
            ] {
                if self.loader_available_for(kind, &self.create_version.clone()) {
                    self.create_loader = kind;
                    break;
                }
            }
            self.refresh_create_name();
        }
    }

    fn confirm_create_instance(&mut self) {
        let game = self.create_version.clone();
        let kind = if self.create_modded { self.create_loader } else { LoaderKind::Vanilla };
        let loader_str = if kind == LoaderKind::Vanilla {
            "vanilla".to_string()
        } else {
            kind.suffix().to_string()
        };
        let mut name = self.create_name.trim().to_string();
        if name.is_empty() {
            name = self.desired_create_name();
        }

        // Edit mode: update the existing entry in place (keep its
        // created_at so the NEW badge stays honest).
        if let Some(idx) = self.editing_instance_idx {
            if let Some(inst) = self.settings.instances.get_mut(idx) {
                inst.name = name.clone();
                inst.game_version = game.clone();
                inst.loader = loader_str.clone();
                self.settings.selected_version = game;
                self.settings.loader = loader_str;
                self.selected_instance_idx = Some(idx);
                self.instance_deselected = false;
                self.settings.instances_emptied = false;
                self.launcher_log.push(format!("Instance updated: {}", name));
                self.persist();
                self.create_dialog_open = false;
                self.editing_instance_idx = None;
                self.page_changed_at = Instant::now();
                return;
            }
            self.editing_instance_idx = None;
        }

        let existing = self.settings.instances.iter().position(|inst| {
            inst.game_version == game && LoaderKind::parse(&inst.loader) == kind && inst.name == name
        });
        match existing {
            Some(idx) => {
                let inst = self.settings.instances[idx].clone();
                self.settings.selected_version = inst.game_version;
                self.settings.loader = inst.loader;
                self.selected_instance_idx = Some(idx);
                self.instance_deselected = false;
                self.settings.instances_emptied = false;
                self.launcher_log.push(format!("Instance \"{}\" already exists - selected it", inst.name));
            }
            None => {
                let created_at = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                // Newest first: the freshly created instance is visible
                // at the top of the list with its NEW badge.
                self.settings.instances.insert(0, crate::settings::InstanceInfo {
                    name: name.clone(),
                    game_version: game.clone(),
                    loader: loader_str.clone(),
                    created_at,
                });
                self.settings.selected_version = game;
                self.settings.loader = loader_str;
                self.selected_instance_idx = Some(0);
                self.instance_deselected = false;
                self.settings.instances_emptied = false;
                self.launcher_log.push(format!("Instance created: {}", name));
            }
        }
        self.persist();
        self.create_dialog_open = false;
        self.page_changed_at = Instant::now();
    }

    /// Instance game directory (`.../.minecraft/home/<version>`).
    fn instance_dir(&self) -> PathBuf {
        self.instance_dir_for(&self.settings.selected_version.clone(), &self.settings.loader.clone())
    }

    fn instance_dir_for(&self, game_version: &str, loader: &str) -> PathBuf {
        let mut dir = get_dir(MINECRAFT_DIR);
        dir.push("home");
        dir.push(instance_id_for(game_version, loader));
        dir
    }

    fn instance_dir_for_inst(&self, inst: &InstanceInfo) -> PathBuf {
        self.instance_dir_for(&inst.game_version, &inst.loader)
    }

    /// Read the `.minecraft` folder and turn what is installed there
    /// into instances: our own per-instance homes (`home/<id>`) and
    /// every complete entry under `versions/<id>/<id>.json` (vanilla
    /// installs and loader profiles from other launchers, where the
    /// profile's `inheritsFrom` gives the real game version).
    /// Duplicates (same game version + loader) are skipped, in
    /// particular instances the user already created by hand.
    fn scan_minecraft_instances(&mut self) {
        fn mod_secs(p: &PathBuf) -> u64 {
            p.metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0)
        }
        fn loader_str(kind: LoaderKind) -> String {
            let s = kind.suffix();
            if s.is_empty() {
                "vanilla".to_string()
            } else {
                s.to_string()
            }
        }
        fn infer_loader(haystack: &str) -> LoaderKind {
            let h = haystack.to_lowercase();
            if h.contains("forgeoptifine") || h.contains("forge-optifine") {
                LoaderKind::ForgeOptiFine
            } else if h.contains("neoforge") {
                LoaderKind::NeoForge
            } else if h.contains("liteloader") || h.contains("lite-loader") {
                LoaderKind::LiteLoader
            } else if h.contains("quilt") {
                LoaderKind::Quilt
            } else if h.contains("fabric") {
                LoaderKind::Fabric
            } else if h.contains("optifine") {
                LoaderKind::OptiFine
            } else if h.contains("forge") {
                LoaderKind::Forge
            } else {
                LoaderKind::Vanilla
            }
        }

        let mc = get_dir(MINECRAFT_DIR);
        let mut imported: Vec<InstanceInfo> = Vec::new();
        let already = |settings: &LauncherSettings, imported: &[InstanceInfo], game: &str, kind: LoaderKind| {
            settings
                .instances
                .iter()
                .chain(imported.iter())
                .any(|i| i.game_version == game && LoaderKind::parse(&i.loader) == kind)
        };

        // 1) Our instance homes: home/<game-version>[-<loader>].
        const NOT_AN_INSTANCE: &[&str] = &[
            "saves",
            "mods",
            "resourcepacks",
            "shaderpacks",
            "screenshots",
            "logs",
            "config",
            "assets",
            "libraries",
            "versions",
            "crash-reports",
            "backups",
            "datapacks",
        ];
        if let Ok(rd) = fs::read_dir(mc.join("home")) {
            let mut dirs: Vec<PathBuf> = rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            dirs.sort();
            for dir in dirs {
                let Some(name) = dir.file_name().map(|n| n.to_string_lossy().to_string()) else {
                    continue;
                };
                if NOT_AN_INSTANCE.contains(&name.to_lowercase().as_str()) {
                    continue;
                }
                let (game, kind) = split_instance_version(&name, None);
                if game.is_empty() || already(&self.settings, &imported, &game, kind) {
                    continue;
                }
                imported.push(InstanceInfo {
                    name,
                    game_version: game,
                    loader: loader_str(kind),
                    created_at: mod_secs(&dir),
                });
            }
        }

        // 2) Installed versions: versions/<id>/<id>.json.
        if let Ok(rd) = fs::read_dir(mc.join("versions")) {
            let mut dirs: Vec<PathBuf> = rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            dirs.sort();
            for dir in dirs {
                let Some(id) = dir.file_name().map(|n| n.to_string_lossy().to_string()) else {
                    continue;
                };
                let json_path = dir.join(format!("{}.json", id));
                let Ok(text) = fs::read_to_string(&json_path) else {
                    continue; // partial download, not an install yet
                };
                let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
                    continue;
                };
                let profile_id = value
                    .get("id")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&id)
                    .to_string();
                let kind = infer_loader(&format!("{} {}", id, profile_id));
                let game = value
                    .get("inheritsFrom")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| id.clone());
                if game.is_empty() || already(&self.settings, &imported, &game, kind) {
                    continue;
                }
                imported.push(InstanceInfo {
                    name: id,
                    game_version: game,
                    loader: loader_str(kind),
                    created_at: mod_secs(&dir),
                });
            }
        }

        if imported.is_empty() {
            return;
        }
        // Newest folders first, appended after what the user already
        // has (their hand-made order stays untouched).
        imported.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        let names: Vec<String> = imported.iter().map(|i| i.name.clone()).collect();
        self.launcher_log.push(format!(
            "Imported {} instance(s) from {}: {}",
            imported.len(),
            mc.display(),
            names.join(", ")
        ));
        self.settings.instances.extend(imported);
        self.settings.instances_emptied = false;
        self.persist();
    }

    /// Make instance `idx` the current selection.
    fn select_instance_idx(&mut self, idx: usize) {
        self.instance_deselected = false;
        self.selected_instance_idx = Some(idx);
        if let Some(inst) = self.settings.instances.get(idx).cloned() {
            let kind = LoaderKind::parse(&inst.loader);
            if inst.game_version != self.settings.selected_version || kind != self.loader_kind() {
                self.settings.selected_version = inst.game_version;
                self.settings.loader = if inst.loader.is_empty() {
                    "vanilla".to_string()
                } else {
                    inst.loader
                };
                self.after_version_changed();
                self.refresh_discord();
            }
        }
    }

    /// Delete instance by index (context menu). Files on disk are kept.
    fn delete_instance_at(&mut self, idx: usize) {
        if idx >= self.settings.instances.len() {
            return;
        }
        let was_current = self.current_instance_index() == Some(idx);
        let removed = self.settings.instances.remove(idx);
        match self.selected_instance_idx {
            Some(sel) if sel > idx => self.selected_instance_idx = Some(sel - 1),
            Some(sel) if sel == idx => self.selected_instance_idx = None,
            _ => {}
        }
        if self.settings.instances.is_empty() {
            self.selected_instance_idx = None;
            self.instance_deselected = true;
            self.settings.instances_emptied = true;
        } else if was_current {
            let first = self.settings.instances[0].clone();
            self.settings.selected_version = first.game_version;
            self.settings.loader = if first.loader.is_empty() { "vanilla".to_string() } else { first.loader };
            self.selected_instance_idx = Some(0);
            self.instance_deselected = false;
            self.after_version_changed();
        }
        self.persist();
        self.refresh_discord();
        self.launcher_log.push(format!("Instance removed: {}", removed.name));
    }

    fn copy_instance_at(&mut self, idx: usize) {
        let Some(mut inst) = self.settings.instances.get(idx).cloned() else {
            return;
        };
        let base_name = inst.name.clone();
        let mut name = format!("{} copy", base_name);
        let mut n = 2;
        while self.settings.instances.iter().any(|i| i.name == name) {
            name = format!("{} copy {}", base_name, n);
            n += 1;
        }
        let copy_suffix = if n == 2 { "-copy".to_string() } else { format!("-copy{}", n) };
        inst.name = name.clone();
        inst.created_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let source_id = instance_id_for(&inst.game_version, &inst.loader);
        let home_src = self.instance_dir_for_inst(&self.settings.instances[idx]);
        let mut dir_suffix = copy_suffix.clone();
        let mut k = 2u32;
        while home_src.parent().map(|p| p.join(format!("{}{}", source_id, dir_suffix)).exists()).unwrap_or(false) {
            dir_suffix = format!("{}-{}", copy_suffix, k);
            k += 1;
        }
        let mc_dir = get_dir(MINECRAFT_DIR);
        let versions_root = mc_dir.join("versions");
        let mut pairs: Vec<(PathBuf, PathBuf)> = Vec::new();
        if home_src.exists() {
            let dst = home_src.parent().unwrap().join(format!("{}{}", source_id, dir_suffix));
            pairs.push((home_src, dst));
        }
        let id_version_src = versions_root.join(&source_id);
        if id_version_src.exists() {
            pairs.push((id_version_src, versions_root.join(format!("{}{}", source_id, dir_suffix))));
        }
        if inst.game_version != source_id {
            let base_src = versions_root.join(&inst.game_version);
            if base_src.exists() {
                pairs.push((base_src, versions_root.join(format!("{}{}", inst.game_version, dir_suffix))));
            }
        }
        self.settings.instances.insert(idx + 1, inst);
        if let Some(sel) = self.selected_instance_idx {
            if sel > idx {
                self.selected_instance_idx = Some(sel + 1);
            }
        }
        self.persist();
        self.launcher_log.push(format!("Instance copied: {} (copying home and versions folders...)", name));
        if !pairs.is_empty() {
            let (tx, rx) = channel::<String>();
            self.misc_rx = Some(rx);
            let display_name = name.clone();
            std::thread::spawn(move || {
                fn copy_rec(src: &std::path::Path, dst: &std::path::Path) -> Result<(), String> {
                    fs::create_dir_all(dst).map_err(|e| e.to_string())?;
                    for entry in fs::read_dir(src).map_err(|e| e.to_string())? {
                        let entry = entry.map_err(|e| e.to_string())?;
                        let from = entry.path();
                        let to = dst.join(entry.file_name());
                        if from.is_dir() {
                            copy_rec(&from, &to)?;
                        } else {
                            fs::copy(&from, &to).map_err(|e| e.to_string())?;
                        }
                    }
                    Ok(())
                }
                let result = pairs.iter().try_for_each(|(s, d)| copy_rec(s, d));
                match result {
                    Ok(()) => { let _ = tx.send(format!("Copy folders done: {}", display_name)); }
                    Err(e) => { let _ = tx.send(format!("Error: copy folders failed: {e}")); }
                }
            });
        }
    }

    /// Update an instance: drop the downloaded version/profile files
    /// for its build so the next launch re-downloads the current build
    /// (latest loader profile, jars and assets are re-fetched).
    fn newer_patch_version(&self, current: &str, kind: LoaderKind) -> Option<String> {
        let parse = |s: &str| -> Option<Vec<u64>> {
            let mut out = Vec::new();
            for part in s.split('.') {
                out.push(part.parse::<u64>().ok()?);
            }
            if out.len() < 2 { None } else { Some(out) }
        };
        let cur = parse(current)?;
        let mut candidates: Vec<(Vec<u64>, String)> = Vec::new();
        for v in &self.versions {
            if self.version_kinds.contains_key(v) && self.version_kinds.get(v) != Some(&VersionKind::Release) {
                continue;
            }
            let Some(parts) = parse(v) else { continue; };
            if parts.len() != cur.len() { continue; }
            if parts[..parts.len() - 1] != cur[..cur.len() - 1] { continue; }
            if parts <= cur { continue; }
            candidates.push((parts, v.clone()));
        }
        candidates.sort_by(|a, b| b.0.cmp(&a.0));
        candidates.into_iter().find(|(_, v)| self.loader_available_for(kind, v)).map(|(_, v)| v)
    }

    fn update_instance_at(&mut self, idx: usize) {
        let Some(mut inst) = self.settings.instances.get(idx).cloned() else {
            return;
        };
        let kind = LoaderKind::parse(&inst.loader);
        if let Some(new_ver) = self.newer_patch_version(&inst.game_version.clone(), kind) {
            let old_ver = inst.game_version.clone();
            inst.game_version = new_ver.clone();
            if inst.name == old_ver {
                inst.name = new_ver.clone();
            } else if let Some(rest) = inst.name.strip_prefix(&old_ver) {
                inst.name = format!("{}{}", new_ver, rest);
            }
            let was_current = self.current_instance_index() == Some(idx);
            self.settings.instances[idx] = inst.clone();
            if was_current {
                self.settings.selected_version = new_ver.clone();
            }
            self.persist();
            self.launcher_log.push(format!("Instance {} updated: Minecraft {} -> {}", inst.name, old_ver, new_ver));
            return;
        }
        let versions_dir = get_dir(MINECRAFT_DIR).join("versions");
        let mut removed: Vec<String> = Vec::new();
        let mut candidates = vec![inst.game_version.clone()];
        if kind != LoaderKind::Vanilla {
            candidates.push(format!("{}-{}", inst.game_version, kind.suffix()));
        }
        // Forge/NeoForge generated profiles look like 1.21.1-forge-52.1.21
        // - catch them by prefix scan.
        if let Ok(entries) = fs::read_dir(&versions_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                let prefix = format!("{}-{}", inst.game_version, kind.suffix());
                if name.starts_with(&prefix) && !candidates.contains(&name) {
                    candidates.push(name);
                }
            }
        }
        for cand in candidates {
            let dir = versions_dir.join(&cand);
            if dir.exists() {
                match fs::remove_dir_all(&dir) {
                    Ok(()) => removed.push(cand),
                    Err(e) => self.launcher_log.push(format!("Update {}: could not remove {} ({})", inst.name, cand, e)),
                }
            }
        }
        if removed.is_empty() {
            self.launcher_log.push(format!("Instance {} is already up to date (no cached build files)", inst.name));
        } else {
            self.launcher_log.push(format!(
                "Instance {} updated - cleared {} cached build(s); they will be re-downloaded on next launch",
                inst.name,
                removed.len()
            ));
        }
        self.persist();
    }

    /// Export the instance game folder as a .zip (background thread).
    fn export_instance_at(&mut self, idx: usize) {
        let Some(inst) = self.settings.instances.get(idx).cloned() else {
            return;
        };
        let src = self.instance_dir_for_inst(&inst);
        let safe_name: String = inst
            .name
            .chars()
            .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
            .collect();
        let Some(dest) = rfd::FileDialog::new()
            .set_title("Export instance as .zip")
            .set_file_name(format!("{}.zip", safe_name))
            .add_filter("Zip archive", &["zip"])
            .save_file()
        else {
            return;
        };
        let mc_base = get_dir(MINECRAFT_DIR);
        let versions_root = mc_base.join("versions");
        let exp_kind = LoaderKind::parse(&inst.loader);
        let exp_id = instance_id_for(&inst.game_version, &inst.loader);
        let mut cand_names = vec![exp_id.clone()];
        if inst.game_version != exp_id {
            cand_names.push(inst.game_version.clone());
        }
        if let Ok(entries) = fs::read_dir(&versions_root) {
            let prefix = format!("{}-{}", inst.game_version, exp_kind.suffix());
            for entry in entries.flatten() {
                let nm = entry.file_name().to_string_lossy().to_string();
                if nm.starts_with(&prefix) && !cand_names.contains(&nm) {
                    cand_names.push(nm);
                }
            }
        }
        let mut version_dirs: Vec<PathBuf> = Vec::new();
        for cn in &cand_names {
            let d = versions_root.join(cn);
            if d.exists() {
                version_dirs.push(d);
            }
        }
        if !src.exists() && version_dirs.is_empty() {
            self.launcher_log.push(format!("Export: instance folder does not exist yet ({}) - launch once first", src.display()));
            return;
        }
        let (tx, rx) = channel::<String>();
        self.misc_rx = Some(rx);
        self.launcher_log.push(format!("Exporting {} ...", inst.name));
        std::thread::spawn(move || {
            let result = (|| -> Result<String, String> {
                let file = fs::File::create(&dest).map_err(|e| e.to_string())?;
                let mut zip = zip::ZipWriter::new(file);
                fn walk(
                    mut zip: &mut zip::ZipWriter<fs::File>,
                    base: &PathBuf,
                    dir: &PathBuf,
                ) -> Result<(), String> {
                    for entry in fs::read_dir(dir).map_err(|e| e.to_string())? {
                        let entry = entry.map_err(|e| e.to_string())?;
                        let path = entry.path();
                        if path.is_dir() {
                            walk(zip, base, &path)?;
                        } else {
                            let rel = path.strip_prefix(base).unwrap_or(&path).to_path_buf();
                            let rel_str = rel.to_string_lossy().replace('\\', "/");
                            zip.start_file(rel_str, zip::write::FileOptions::default())
                                .map_err(|e| e.to_string())?;
                            let mut f = fs::File::open(&path).map_err(|e| e.to_string())?;
                            std::io::copy(&mut f, &mut zip).map_err(|e| e.to_string())?;
                        }
                    }
                    Ok(())
                }
                if src.exists() {
                    walk(&mut zip, &src, &src)?;
                }
                for d in &version_dirs {
                    walk(&mut zip, &mc_base, d)?;
                }
                zip.finish().map_err(|e| e.to_string())?;
                Ok(format!("Export done: {}", dest.display()))
            })();
            match result {
                Ok(msg) => {
                    let _ = tx.send(msg);
                }
                Err(e) => {
                    let _ = tx.send(format!("Error: export failed: {e}"));
                }
            }
        });
    }

    /// Create a desktop shortcut (.lnk) for this instance via
    /// PowerShell's WScript.Shell COM object (Windows).
    fn create_shortcut_at(&mut self, idx: usize) {
        let Some(inst) = self.settings.instances.get(idx).cloned() else {
            return;
        };
        let exe = std::env::current_exe().unwrap_or_default();
        let desktop = dirs::desktop_dir().unwrap_or_else(|| PathBuf::from("."));
        let safe_file: String = inst.name.chars().map(|c| if "\\/:*?\"<>|".contains(c) { '_' } else { c }).collect();
        let shortcut_path = desktop.join(format!("{}.lnk", safe_file));
        let exe_dir = exe.parent().map(|p| p.to_path_buf()).unwrap_or_default();
        let ps_escape = |s: &str| s.replace('\'', "''");
        let arg_name = ps_escape(&inst.name.replace('"', ""));
        let script = format!(
            "$ws = New-Object -ComObject WScript.Shell; \
             $s = $ws.CreateShortcut('{}'); \
             $s.TargetPath = '{}'; \
             $s.WorkingDirectory = '{}'; \
             $s.Arguments = '--instance \"{}\"'; \
             $s.Description = 'Void Launcher - {}'; \
             $s.Save()",
            ps_escape(&shortcut_path.to_string_lossy()),
            ps_escape(&exe.to_string_lossy()),
            ps_escape(&exe_dir.to_string_lossy()),
            arg_name,
            ps_escape(&inst.name),
        );
        let mut cmd = Command::new("powershell");
        hide_console_window(&mut cmd);
        match cmd
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .spawn()
        {
            Ok(_) => self.launcher_log.push(format!("Shortcut created: {}", shortcut_path.display())),
            Err(e) => self.launcher_log.push(format!("Error: could not create shortcut: {e}")),
        }
    }

    /// Kill the running game process for the current instance (finds
    /// the java process whose command line references our game folder).
    fn kill_running_game(&mut self, inst: &InstanceInfo) {
        let needle = self.instance_dir_for_inst(inst).to_string_lossy().to_string();
        let needle_ps = needle.replace('\'', "''");
        let script = format!(
            "Get-CimInstance Win32_Process -Filter \"Name='java.exe' OR Name='javaw.exe'\" | \
             Where-Object {{ $_.CommandLine -like '*{}*' }} | \
             ForEach-Object {{ $_.ProcessId }}",
            needle_ps
        );
        let killed = (|| -> Result<Vec<String>, String> {
            let mut cmd = Command::new("powershell");
            hide_console_window(&mut cmd);
            let out = cmd
                .args(["-NoProfile", "-NonInteractive", "-Command", &script])
                .output()
                .map_err(|e| e.to_string())?;
            let text = String::from_utf8_lossy(&out.stdout).to_string();
            let mut pids = Vec::new();
            for line in text.lines() {
                let pid = line.trim();
                if !pid.is_empty() && pid.chars().all(|c| c.is_ascii_digit()) {
                    let mut cmd = Command::new("taskkill");
                    hide_console_window(&mut cmd);
                    let _ = cmd
                        .args(["/PID", pid, "/F"])
                        .output();
                    pids.push(pid.to_string());
                }
            }
            Ok(pids)
        })();
        match killed {
            Ok(pids) if !pids.is_empty() => {
                self.launcher_log.push(format!("Game process killed (PID {})", pids.join(", ")));
            }
            Ok(_) => {
                self.launcher_log.push("Kill: game process not found for this instance".to_string());
            }
            Err(e) => {
                self.launcher_log.push(format!("Error: kill failed: {e}"));
            }
        }
    }

    fn switch_tab(&mut self, tab: Tab) {
        if self.tab != tab {
            self.tab = tab;
            self.page_changed_at = Instant::now();
            self.refresh_discord();
        }
    }

    /// After a version change, drop a now-unavailable loader back to
    /// Vanilla (visibly) instead of erroring at launch.
    fn after_version_changed(&mut self) {
        if !self.loader_available(self.loader_kind()) {
            self.settings.loader = "vanilla".to_string();
            self.launcher_log.push(format!(
                "Loader not available for {}; switched to Vanilla",
                self.settings.selected_version
            ));
        }
        self.persist();
        self.refresh_discord();
    }

    fn start_bg_load(&mut self) {
        let url = self.settings.bg_image.trim().to_string();
        if url.is_empty() {
            self.bg_texture = None;
            self.bg_status.clear();
            return;
        }
        self.bg_status = "Loading background...".to_string();
        let (tx, rx) = channel::<Result<Vec<u8>, String>>();
        self.bg_rx = Some(rx);
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build();
            // Local file (picked from disk or typed as a path, incl.
            // file:// URLs) is read straight from the filesystem.
            let local_path: Option<PathBuf> = if let Some(p) = url.strip_prefix("file://") {
                let p = p.strip_prefix('/').unwrap_or(p);
                if cfg!(windows) {
                    Some(PathBuf::from(p.replace('/', "\\")))
                } else {
                    Some(PathBuf::from(p))
                }
            } else if PathBuf::from(&url).is_file() {
                Some(PathBuf::from(&url))
            } else {
                None
            };
            let result = if let Some(path) = local_path {
                fs::read(&path).map_err(|e| format!("Cannot read {}: {e}", path.display()))
            } else if let Some(rest) = url.strip_prefix("data:") {
                // data:<mime>;base64,<payload> (what the web UI stored).
                use base64::Engine;
                match rest.split_once(',') {
                    Some((_, payload)) => {
                        let clean: String = payload.chars().filter(|c| !c.is_whitespace()).collect();
                        base64::engine::general_purpose::STANDARD
                            .decode(clean.as_bytes())
                            .map_err(|e| format!("bad base64 data URI: {e}"))
                    }
                    None => Err("bad data URI (no comma)".to_string()),
                }
            } else {
                match runtime {
                    Ok(rt) => rt.block_on(async move {
                        let client = reqwest::Client::builder()
                            .timeout(Duration::from_secs(30))
                            .build()
                            .map_err(|e| e.to_string())?;
                        let resp = client.get(&url).send().await.map_err(|e| e.to_string())?;
                        if !resp.status().is_success() {
                            return Err(format!("HTTP {}", resp.status()));
                        }
                        resp.bytes().await.map(|b| b.to_vec()).map_err(|e| e.to_string())
                    }),
                    Err(e) => Err(e.to_string()),
                }
            };
            let _ = tx.send(result);
        });
    }

    fn poll_bg(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.bg_rx else { return };
        match rx.try_recv() {
            Ok(Ok(bytes)) => {
                match image::load_from_memory(&bytes) {
                    Ok(img) => {
                        let rgba = img.to_rgba8();
                        let (w, h) = rgba.dimensions();
                        let pixels = rgba.into_raw();
                        let ci = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &pixels);
                        self.bg_texture = Some(ctx.load_texture("bg-image", ci, egui::TextureOptions::LINEAR));
                        self.bg_status = "Background loaded".to_string();
                    }
                    Err(e) => self.bg_status = format!("Bad image: {e}"),
                }
                self.bg_rx = None;
            }
            Ok(Err(e)) => {
                self.bg_status = format!("Background failed: {e}");
                self.bg_rx = None;
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => ctx.request_repaint(),
            Err(std::sync::mpsc::TryRecvError::Disconnected) => self.bg_rx = None,
        }
    }

    /// "Random" in Accounts: generate candidates (faker library +
    /// mutation patterns) on a background thread and keep only ones
    /// the Mojang lookup says are free. Result arrives via
    /// `name_gen_rx` and is polled in `poll_channels`.
    fn start_name_generation(&mut self) {
        if self.generating_name {
            return;
        }
        self.generating_name = true;
        let mut taken: HashSet<String> = self
            .settings
            .accounts
            .iter()
            .map(|a| a.trim().to_lowercase())
            .collect();
        taken.insert(self.settings.username.trim().to_lowercase());
        let (tx, rx) = channel::<Result<(String, bool), String>>();
        self.name_gen_rx = Some(rx);
        std::thread::spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(r) => r,
                Err(e) => {
                    let _ = tx.send(Err(e.to_string()));
                    return;
                }
            };
            let result = runtime.block_on(crate::username_gen::find_free_username(&taken));
            let _ = tx.send(result);
        });
    }

    fn start_launch(&mut self) {
        let (name, version, loader) = match self.current_instance_index().and_then(|i| self.settings.instances.get(i).cloned()) {
            Some(inst) => (inst.name.clone(), inst.game_version.clone(), inst.loader.clone()),
            None => (self.settings.selected_version.clone(), self.settings.selected_version.clone(), self.settings.loader.clone()),
        };
        self.start_launch_named(name, version, loader);
    }

    fn start_launch_named(&mut self, name: String, version: String, loader: String) {
        let id = instance_id_for(&version, &loader);
        if self.launches.iter().any(|l| l.id == id) {
            return;
        }
        self.persist();
        let first = self.launches.is_empty();
        self.launching = true;
        self.refresh_discord();
        if first {
            self.percent = 0;
            self.display_percent = 0.0;
            self.last_logged_percent = 0;
            self.last_progress_log_at = Instant::now();
            self.message = "Initializing launcher environment...".to_string();
            self.launcher_log.clear();
            self.minecraft_log.clear();
        }
        let username = self.settings.username.clone();
        let ram_gb = self.settings.ram_gb.max(1);
        let loader_arg = if loader.is_empty() { "vanilla".to_string() } else { loader };
        let gc_type = self.settings.gc_type.clone();
        let (tx, rx) = channel::<LaunchMsg>();
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.launches.push(ActiveLaunch { id, name, rx, running: false, percent: 0, cancel: cancel.clone() });
        std::thread::spawn(move || {
            let _ = launch_thread(tx, username, ram_gb, version, loader_arg, gc_type, cancel);
        });
    }

    fn poll_channels(&mut self) {
        for line in crate::applog::drain() {
            self.push_log_capped(line);
        }
        if let Some(rx) = &self.boot_rx {
            let mut got = None;
            let mut disconnected = false;
            loop {
                match rx.try_recv() {
                    // Truthful splash stage line from the boot thread.
                    Ok(BootMsg::Status(s)) => {
                        self.boot_status = s;
                    }
                    Ok(msg @ BootMsg::Ready { .. }) => {
                        got = Some(msg);
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
            if disconnected && got.is_none() {
                // Boot thread died before Ready (e.g. runtime build
                // failed): tell the splash/user honestly instead of
                // spinning on "Loading…" forever.
                self.boot_status = "Version data unavailable…".to_string();
                self.boot_rx = None;
            }
            if let Some(BootMsg::Ready {
                versions,
                availability,
                latest_release,
                latest_snapshot,
            }) = got
            {
                self.latest_release = latest_release;
                self.latest_snapshot = latest_snapshot;
                self.version_kinds = versions.iter().map(|(id, kind)| (id.clone(), *kind)).collect();
                self.versions = versions.into_iter().map(|(id, _)| id).collect();
                self.boot_status = format!("Loaded {} versions…", self.versions.len());
                self.versions_loaded = true;
                self.availability = Some(availability);
                if !self
                    .versions
                    .iter()
                    .any(|v| v == &self.settings.selected_version)
                {
                    self.settings.selected_version =
                        self.versions.first().cloned().unwrap_or_else(|| "1.21.4".into());
                }
                // If the saved loader doesn't exist for this version, fall
                // back to Vanilla visibly instead of silently launching it.
                if !self.loader_available(self.loader_kind()) {
                    self.settings.loader = "vanilla".to_string();
                    self.persist();
                }
                self.boot_rx = None;
            }
        }

        let was_launching = self.launching;
        let was_any_running = self.launches.iter().any(|l| l.running);
        let mut sess_idx = 0usize;
        while sess_idx < self.launches.len() {
            let mut msgs: Vec<LaunchMsg> = Vec::new();
            let mut disconnected = false;
            {
                let rx = &self.launches[sess_idx].rx;
                loop {
                    match rx.try_recv() {
                        Ok(m) => msgs.push(m),
                        Err(std::sync::mpsc::TryRecvError::Empty) => break,
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                            disconnected = true;
                            break;
                        }
                    }
                }
            }
            let mut done_msg: Option<Result<String, String>> = None;
            for msg in msgs {
                match msg {
                    LaunchMsg::Progress(pct, text) => {
                        if pct >= 101 {
                            // Raw Minecraft stdout/stderr line (101
                            // sentinel from the launch core): belongs
                            // to the Minecraft Log tab, and the bar
                            // stays at a full 100% while the game runs.
                            let was_running = self.launches[sess_idx].running;
                            self.launches[sess_idx].percent = 100;
                            self.launches[sess_idx].running = true;
                            self.percent = 100;
                            self.push_mc_log_capped(text);
                            if !was_running && self.tab == Tab::Console {
                                // The game just started while the user
                                // is watching the console: show its log.
                                self.console_tab = ConsoleTab::Minecraft;
                            }
                        } else {
                            self.launches[sess_idx].percent = pct;
                            if pct >= 100 {
                                self.launches[sess_idx].running = true;
                            }
                            self.percent = pct;
                            if text != self.message {
                                let due = self.last_progress_log_at.elapsed() >= Duration::from_millis(750)
                                    || pct >= 98
                                    || pct.abs_diff(self.last_logged_percent) >= 5;
                                if due {
                                    self.push_log_capped(text.clone());
                                    self.last_progress_log_at = Instant::now();
                                    self.last_logged_percent = pct;
                                }
                                self.message = text;
                            }
                        }
                    }
                    LaunchMsg::Done(r) => {
                        done_msg = Some(r);
                    }
                }
            }
            if done_msg.is_some() || disconnected {
                let session = self.launches.remove(sess_idx);
                match done_msg {
                    Some(Ok(text)) => {
                        self.percent = 100;
                        self.message = text.clone();
                        self.launcher_log.push(text);
                    }
                    Some(Err(err)) => {
                        self.message = err.clone();
                        self.launcher_log.push(format!("Error: {err}"));
                    }
                    None => {
                        self.launcher_log.push(format!("Error: launch of {} ended unexpectedly", session.name));
                    }
                }
            } else {
                sess_idx += 1;
            }
        }
        self.launching = !self.launches.is_empty();
        let is_any_running = self.launches.iter().any(|l| l.running);
        if (was_launching && !self.launching) || was_any_running != is_any_running {
            // Launching -> Playing -> back to "Void Launcher": keep
            // Discord in step without anyone pressing anything.
            self.refresh_discord();
        }

        // Random-username search result (single receive per frame).
        if self.name_gen_rx.is_some() {
            enum NamePoll {
                Ready(Result<(String, bool), String>),
                Pending,
                Gone,
            }
            let poll = {
                let rx = self.name_gen_rx.as_ref().unwrap();
                match rx.try_recv() {
                    Ok(v) => NamePoll::Ready(v),
                    Err(std::sync::mpsc::TryRecvError::Empty) => NamePoll::Pending,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => NamePoll::Gone,
                }
            };
            match poll {
                NamePoll::Ready(Ok((name, true))) => {
                    self.new_account_name = name.clone();
                    self.launcher_log.push(format!("Random username (free on Mojang): {}", name));
                    self.generating_name = false;
                    self.name_gen_rx = None;
                }
                NamePoll::Ready(Ok((name, false))) => {
                    self.new_account_name = name.clone();
                    self.launcher_log.push(format!(
                        "Random username (Mojang check unavailable, not verified): {}",
                        name
                    ));
                    self.generating_name = false;
                    self.name_gen_rx = None;
                }
                NamePoll::Ready(Err(e)) => {
                    self.launcher_log.push(format!("Error: random username failed: {}", e));
                    self.generating_name = false;
                    self.name_gen_rx = None;
                }
                NamePoll::Pending => {}
                NamePoll::Gone => {
                    self.generating_name = false;
                    self.name_gen_rx = None;
                }
            }
        }

        if let Some(rx) = &self.misc_rx {
            let mut lines = Vec::new();
            while let Ok(line) = rx.try_recv() {
                lines.push(line);
            }
            if !lines.is_empty() {
                for line in lines {
                    self.launcher_log.push(line);
                }
                self.misc_rx = None;
            }
        }

        // Minecraft news fetch result (News tab, background thread).
        if self.news_rx.is_some() {
            enum NewsPoll {
                Ready(Result<Vec<crate::news::MinecraftNewsEntry>, String>),
                Pending,
                Gone,
            }
            let poll = {
                let rx = self.news_rx.as_ref().unwrap();
                match rx.try_recv() {
                    Ok(v) => NewsPoll::Ready(v),
                    Err(std::sync::mpsc::TryRecvError::Empty) => NewsPoll::Pending,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => NewsPoll::Gone,
                }
            };
            match poll {
                NewsPoll::Ready(Ok(entries)) => {
                    self.minecraft_news = entries;
                    self.news_error.clear();
                    self.news_loading = false;
                    self.news_rx = None;
                }
                NewsPoll::Ready(Err(e)) => {
                    self.news_error = e;
                    self.news_loading = false;
                    self.news_rx = None;
                }
                NewsPoll::Pending => {}
                NewsPoll::Gone => {
                    self.news_loading = false;
                    self.news_rx = None;
                }
            }
        }
    }
}

fn boot_thread(tx: Sender<BootMsg>) -> Result<(), String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    runtime.block_on(async move {
        let _ = tx.send(BootMsg::Status("Loading version data…".to_string()));
        let mc_dir = get_dir(MINECRAFT_DIR);
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .connect_timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        // Manifest and availability in parallel: the version list no
        // longer waits for all five loader sources to finish first.
        let (availability, manifest) = tokio::join!(
            fetch_loader_availability(&http),
            load_manifest(&http, &mc_dir)
        );
        // The fetches really finished; what remains is parsing the
        // manifest into the version list below.
        let _ = tx.send(BootMsg::Status("Preparing version list…".to_string()));
        let mut ids: HashSet<String> = HashSet::new();
        let mut versions = Vec::new();
        if let Ok(manifest) = manifest {
            for v in manifest.versions {
                // Keep the manifest `type` with the id: it is the only
                // reliable source for the Create-dialog category
                // filter (see kind_from_manifest_type).
                let kind = kind_from_manifest_type(&v.id, &v.version_type);
                if ids.insert(v.id.clone()) {
                    versions.push((v.id, kind));
                }
            }
        }
        if versions.is_empty() {
            versions.push(("1.21.4".to_string(), VersionKind::Release));
        }
        // The manifest lists versions newest-first, so the first
        // release / snapshot-or-pre entries are the current ones
        // (News tab fallback cards when the news feeds are down).
        let latest_release = versions
            .iter()
            .find(|(_, k)| *k == VersionKind::Release)
            .map(|(id, _)| id.clone())
            .unwrap_or_default();
        let latest_snapshot = versions
            .iter()
            .find(|(_, k)| matches!(k, VersionKind::Snapshot | VersionKind::PreRelease))
            .map(|(id, _)| id.clone())
            .unwrap_or_default();
        let _ = tx.send(BootMsg::Ready {
            versions,
            availability,
            latest_release,
            latest_snapshot,
        });
        Ok(())
    })
}

fn launch_thread(
    tx: Sender<LaunchMsg>,
    username: String,
    ram_gb: u32,
    version: String,
    loader: String,
    gc_type: String,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<(), String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    runtime.block_on(async move {
        let tx_progress = tx.clone();
        let progress = move |percent: u32, message: &str| {
            let _ = tx_progress.send(LaunchMsg::Progress(percent, message.to_string()));
        };
        let result = crate::launch_minecraft_core(
            username,
            ram_gb,
            version,
            Some(loader),
            Some(gc_type),
            Some(cancel),
            &progress,
        )
        .await;
        let _ = tx.send(LaunchMsg::Done(result));
        Ok(())
    })
}

fn open_dir_native(dir: &std::path::Path) {
    let _ = fs::create_dir_all(dir);
    #[cfg(target_os = "windows")]
    {
        let _ = Command::new("explorer").arg(dir).spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("open").arg(dir).spawn();
    }
    #[cfg(target_os = "linux")]
    {
        let _ = Command::new("xdg-open").arg(dir).spawn();
    }
}

fn open_minecraft_folder_native() {
    open_dir_native(&get_dir(MINECRAFT_DIR));
}

fn program_folder() -> PathBuf {
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(_) => return PathBuf::from("."),
    };
    let parent = exe.parent().map(|d| d.to_path_buf()).unwrap_or_else(|| PathBuf::from("."));
    let mut cur: Option<&std::path::Path> = Some(&parent);
    while let Some(p) = cur {
        if p.file_name().map(|n| n == "target").unwrap_or(false) {
            return p.parent().map(|d| d.to_path_buf()).unwrap_or(parent);
        }
        cur = p.parent();
    }
    parent
}

fn open_config_native() {
    let path = crate::settings::get_settings_path();
    #[cfg(target_os = "windows")]
    {
        let mut cmd = Command::new("explorer.exe");
        cmd.arg(format!("/select,{}", path.display()));
        hide_console_window(&mut cmd);
        let _ = cmd.spawn();
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Some(parent) = path.parent() {
            open_dir_native(parent);
        }
    }
}

/// Spawn a console helper (powershell/taskkill/...) without flashing
/// a black console window. The launcher itself is a GUI-subsystem
/// app (no console of its own), so Windows would otherwise allocate
/// a visible console for every console child process.
#[cfg(target_os = "windows")]
fn hide_console_window(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
}

#[cfg(not(target_os = "windows"))]
fn hide_console_window(_cmd: &mut Command) {}

fn apply_style(
    ctx: &egui::Context,
    accent: egui::Color32,
    button_bg: egui::Color32,
    bg_color: egui::Color32,
    sidebar_color: egui::Color32,
    has_image: bool,
) {
    // Text follows the theme: light background -> dark text, dark
    // background -> light text. A background image is darkened by an
    // overlay, so text on it stays light.
    let effective_bg = if has_image {
        egui::Color32::from_rgb(0x12, 0x12, 0x14)
    } else {
        bg_color
    };
    let light_theme = is_light(effective_bg);
    let mut visuals = if light_theme {
        egui::Visuals::light()
    } else {
        egui::Visuals::dark()
    };
    let (text_main, _text_muted) = contrast_text_colors(effective_bg);
    visuals.override_text_color = Some(text_main);
    let border = if light_theme {
        shade(bg_color, 0.82)
    } else {
        shade(bg_color, 1.8)
    };
    // With a background image the central panel must be transparent or
    // the opaque panel fill would cover the painting underneath.
    visuals.panel_fill = if has_image {
        egui::Color32::TRANSPARENT
    } else {
        bg_color
    };
    visuals.window_fill = if has_image { sidebar_color } else { shade(bg_color, 1.3) };
    // Text inputs use extreme_bg_color: on a light theme it must stay
    // light even if the user picked dark buttons, or the (dark) text
    // would vanish inside the field. Buttons keep button_bg.
    visuals.extreme_bg_color = if light_theme {
        shade(bg_color, 0.92)
    } else {
        button_bg
    };
    visuals.widgets.noninteractive.bg_fill = button_bg;
    visuals.widgets.noninteractive.bg_stroke.color = border;
    visuals.widgets.inactive.bg_fill = button_bg;
    visuals.widgets.inactive.bg_stroke.color = border;
    let hover_factor = if is_light(button_bg) { 0.9 } else { 1.3 };
    visuals.widgets.hovered.bg_fill = shade(button_bg, hover_factor);
    visuals.widgets.hovered.bg_stroke.color = accent;
    visuals.widgets.active.bg_fill = shade(button_bg, hover_factor);
    visuals.widgets.active.bg_stroke.color = accent;
    visuals.selection.bg_fill = accent;
    visuals.selection.stroke.color = accent;
    visuals.selection.stroke.width = 0.0;
    // Rounded widgets everywhere + a bit more air around buttons.
    let rounding = egui::Rounding::same(8.0);
    visuals.widgets.inactive.rounding = rounding;
    visuals.widgets.hovered.rounding = rounding;
    visuals.widgets.active.rounding = rounding;
    visuals.widgets.open.rounding = rounding;
    visuals.widgets.noninteractive.rounding = rounding;
    ctx.set_visuals(visuals);

    let mut style = (*ctx.style()).clone();
    style.spacing.button_padding = egui::vec2(12.0, 7.0);
    style.spacing.item_spacing = egui::vec2(8.0, 7.0);
    style.spacing.window_margin = egui::Margin::same(14.0);
    style.animation_time = 0.18;
    ctx.set_style(style);
}

/// Animated sidebar nav item: background pill and text color ease between
/// states via `animate_bool`, plus a small accent bar that grows in.
fn nav_item(
    ui: &mut egui::Ui,
    label: &str,
    active: bool,
    accent: egui::Color32,
    button_bg: egui::Color32,
    text_main: egui::Color32,
    text_muted: egui::Color32,
) -> bool {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 42.0), egui::Sense::click());
    let t = ui.ctx().animate_bool(egui::Id::new(("nav", label)), active);
    let painter = ui.painter();
    if t > 0.01 {
        let mut bg = button_bg;
        bg[3] = (255.0 * t) as u8;
        painter.rect_filled(rect, 10.0, bg);
        let bar = egui::Rect::from_min_size(rect.min, egui::vec2(3.0 * t, rect.height()));
        painter.rect_filled(bar, 1.5, accent);
    }
    if resp.hovered() && t < 0.5 {
        let mut bg = button_bg;
        bg[3] = 90;
        painter.rect_filled(rect, 10.0, bg);
    }
    let lerp_c = |a: egui::Color32, b: egui::Color32| {
        egui::Color32::from_rgb(
            (a.r() as f32 + (b.r() as f32 - a.r() as f32) * t).round().clamp(0.0, 255.0) as u8,
            (a.g() as f32 + (b.g() as f32 - a.g() as f32) * t).round().clamp(0.0, 255.0) as u8,
            (a.b() as f32 + (b.b() as f32 - a.b() as f32) * t).round().clamp(0.0, 255.0) as u8,
        )
    };
    // Active text must read on the button fill; inactive on the sidebar.
    let active_text = best_text_on(button_bg);
    let text_color = lerp_c(text_muted, active_text);
    let _ = text_main;
    painter.text(
        rect.min + egui::vec2(16.0, rect.height() / 2.0),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(15.0),
        text_color,
    );
    resp.clicked()
}

impl LauncherApp {
    /// Splash shows until the real boot work is done: the version
    /// manifest/loader check (`boot_rx` alive), then the background
    /// Minecraft-news fetch - and for at least about five seconds
    /// total, so it reads as a startup window instead of a flash.
    /// A 30s failsafe means a dead/hung boot thread can never trap
    /// the user on the splash forever.
    fn splash_should_show(&self) -> bool {
        if self.splash_done {
            return false;
        }
        let elapsed = self.splash_started_at.elapsed();
        if elapsed >= Duration::from_secs(30) {
            return false;
        }
        if self.boot_rx.is_some() {
            return true;
        }
        if self.news_loading {
            return true;
        }
        elapsed < Duration::from_secs(5)
    }

    /// The single status line under the logo. Every variant is a
    /// stage that is genuinely in flight right now (boot thread
    /// status from `BootMsg::Status`, the news fetch, or the
    /// finished boot on its way to the main window).
    fn splash_status_text(&self) -> String {
        if self.boot_rx.is_some() {
            if self.boot_status.trim().is_empty() {
                "Starting Void Launcher…".to_string()
            } else {
                self.boot_status.clone()
            }
        } else if !self.versions_loaded {
            // Boot thread gone without Ready: its failure line wins.
            self.boot_status.clone()
        } else if self.news_loading {
            "Loading Minecraft news…".to_string()
        } else {
            "Ready — opening launcher…".to_string()
        }
    }

    /// Center the small splash window on the monitor (once, as
    /// soon as egui reports the monitor size). Retries silently
    /// while the size is unknown; OS default placement is fine.
    fn center_splash_window(&mut self, ctx: &egui::Context) {
        if self.splash_window_centered {
            return;
        }
        let pos = ctx.input(|i| {
            let vp = i.viewport();
            match (vp.monitor_size, vp.outer_rect) {
                (Some(mon), Some(outer)) => Some(egui::pos2(
                    ((mon.x - outer.width()) / 2.0).max(0.0),
                    ((mon.y - outer.height()) / 2.0).max(0.0),
                )),
                _ => None,
            }
        });
        if let Some(pos) = pos {
            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos));
            self.splash_window_centered = true;
        }
    }

    /// Grow the splash window into the main launcher window,
    /// centered on the same monitor (once, when boot finished).
    fn promote_main_window(&mut self, ctx: &egui::Context) {
        // Splash was borderless (Blender-style rectangle): the
        // main window gets its chrome back.
        ctx.send_viewport_cmd(egui::ViewportCommand::Decorations(true));
        // MAIN_WIN_SIZE is in native points (what the window
        // builder used at startup, before the UI scale override
        // changes pixels-per-point). InnerSize commands are in
        // current points, so scale by native/current to land on
        // the same physical size the launcher always opened at.
        let native_ppp = ctx
            .input(|i| i.viewport().native_pixels_per_point)
            .unwrap_or(1.0);
        let size_factor = native_ppp / ctx.pixels_per_point().max(0.01);
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(
            MAIN_WIN_SIZE[0] * size_factor,
            MAIN_WIN_SIZE[1] * size_factor,
        )));
        ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(egui::vec2(
            MAIN_WIN_MIN[0] * size_factor,
            MAIN_WIN_MIN[1] * size_factor,
        )));
        let pos = ctx.input(|i| {
            let vp = i.viewport();
            let mon = vp.monitor_size?;
            // Decoration thickness from the current small window,
            // so the grown window centers by its OUTER rect.
            let measured_deco = match (vp.outer_rect, vp.inner_rect) {
                (Some(o), Some(inn)) => o.size() - inn.size(),
                _ => egui::vec2(0.0, 0.0),
            };
            // The splash is borderless (outer == inner); the grown
            // window will have standard chrome, so fall back to
            // the usual decoration thickness when measured ~0.
            let deco = if measured_deco.x < 1.0 && measured_deco.y < 1.0 {
                // Physical chrome on this display (outer-client of
                // the promoted window measured ~18x47 px).
                egui::vec2(18.0, 47.0)
            } else {
                measured_deco
            };
            // Same scaled sizes as the InnerSize commands above,
            // so the OUTER rect lands centered on the monitor.
            let outer_w = MAIN_WIN_SIZE[0] * size_factor + deco.x.max(0.0);
            let outer_h = MAIN_WIN_SIZE[1] * size_factor + deco.y.max(0.0);
            Some(egui::pos2(
                ((mon.x - outer_w) / 2.0).max(0.0),
                ((mon.y - outer_h) / 2.0).max(0.0),
            ))
        });
        if let Some(pos) = pos {
            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos));
        }
    }

    /// Startup splash: just the name on top, the logo under it and
    /// one status line below the logo - nothing else in the window.
    /// The logo (`icons/Square310x310Logo.png`) is decoded lazily on
    /// the first frame (textures need an egui context).
    fn ui_splash(&mut self, ctx: &egui::Context) {
        if self.splash_texture.is_none() && !self.splash_texture_tried {
            self.splash_texture_tried = true;
            if let Ok(img) = image::load_from_memory(include_bytes!("../icons/Square310x310Logo.png")) {
                let rgba = img.to_rgba8();
                let (w, h) = rgba.dimensions();
                let ci = egui::ColorImage::from_rgba_unmultiplied(
                    [w as usize, h as usize],
                    &rgba.into_raw(),
                );
                self.splash_texture = Some(ctx.load_texture(
                    "void-launcher-splash-logo",
                    ci,
                    egui::TextureOptions::LINEAR,
                ));
            }
        }
        let status = self.splash_status_text();
        let title_color = self.text_main();
        let muted = self.text_muted();
        let artwork = self.splash_texture.as_ref().map(|t| {
            (
                t.id(),
                egui::vec2(t.size()[0] as f32, t.size()[1] as f32),
            )
        });
        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(self.bg_color()))
            .show(ctx, |ui| {
                // Center by half the panel WIDTH: during splash
                // frames egui hands us a full-width panel rect
                // shifted right by the (not shown) sidebar, so
                // neither rect center nor right edge is the window
                // center - but width == window width either way,
                // and the window's left edge is at x=0.
                let panel_rect = ui.max_rect();
                let splash_rect = egui::Rect::from_center_size(
                    egui::pos2(panel_rect.width() / 2.0, panel_rect.min.y + 40.0 + 180.0),
                    egui::vec2(450.0, 360.0),
                );
                ui.allocate_new_ui(egui::UiBuilder::new().max_rect(splash_rect), |ui| {
                    ui.vertical_centered(|ui| {
                        ui.label(
                            egui::RichText::new("Void Launcher")
                                .size(30.0)
                                .strong()
                                .color(title_color),
                        );
                        ui.add_space(22.0);
                        if let Some((tex_id, tex_size)) = artwork {
                            ui.add(
                                egui::Image::new((tex_id, tex_size))
                                    .max_width(205.0)
                                    .max_height(205.0)
                                    .rounding(egui::Rounding::same(12.0)),
                            );
                            ui.add_space(20.0);
                        }
                        ui.label(egui::RichText::new(status).color(muted).size(14.0));
                    });
                });
            });
    }

    fn ui_eula(&mut self, ctx: &egui::Context) {
        let win_bg = egui::Color32::from_rgb(0xf3, 0xf3, 0xf3);
        let card_bg = egui::Color32::from_rgb(0xff, 0xff, 0xff);
        let card_border = egui::Color32::from_rgb(0xd8, 0xd8, 0xd8);
        let ink = egui::Color32::from_rgb(0x1b, 0x1b, 0x1b);
        let ink_muted = egui::Color32::from_rgb(0x5d, 0x5d, 0x5d);
        let accent_blue = egui::Color32::from_rgb(0x00, 0x60, 0xc8);
        let mut accepted_now = false;
        egui::CentralPanel::default().frame(egui::Frame::none().fill(win_bg)).show(ctx, |ui| {
            let fade = ctx.animate_value_with_time(egui::Id::new("eula_fade"), 1.0, 0.35);
            ui.set_opacity(fade);
            ui.vertical_centered(|ui| {
                ui.add_space(26.0);
                egui::Frame::none()
                    .fill(card_bg)
                    .stroke(egui::Stroke::new(1.0_f32, card_border))
                    .rounding(egui::Rounding::same(8.0))
                    .inner_margin(egui::Margin::same(28.0))
                    .show(ui, |ui| {
                        ui.set_width(640.0);
                        ui.label(egui::RichText::new("Void Launcher").color(ink).size(28.0).strong());
                        ui.add_space(4.0);
                        ui.label(egui::RichText::new("End User License Agreement").color(ink_muted).size(15.0));
                        ui.add_space(14.0);
                        egui::Frame::none()
                            .fill(egui::Color32::from_rgb(0xfb, 0xfb, 0xfb))
                            .stroke(egui::Stroke::new(1.0_f32, card_border))
                            .rounding(egui::Rounding::same(6.0))
                            .inner_margin(egui::Margin::same(14.0))
                            .show(ui, |ui| {
                                egui::ScrollArea::vertical()
                                    .id_salt("eula_text")
                                    .max_height(300.0)
                                    .auto_shrink([false, false])
                                    .show(ui, |ui| {
                                        ui.label(egui::RichText::new(EULA_TEXT.trim()).color(ink).size(13.0));
                                    });
                            });
                        ui.add_space(14.0);
                        ui.checkbox(&mut self.eula_check, egui::RichText::new("I confirm that I am 13+ years old and fully accept the Void Launcher EULA. I acknowledge that the Author bears zero responsibility for my device, and any exploded PCs or wiped BIOS are strictly my own problem.").color(ink).size(13.0));
                        ui.add_space(14.0);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let (fill, txt) = if self.eula_check {
                                (accent_blue, egui::Color32::WHITE)
                            } else {
                                (egui::Color32::from_rgb(0xe6, 0xe6, 0xe6), egui::Color32::from_rgb(0x9a, 0x9a, 0x9a))
                            };
                            let btn = egui::Button::new(egui::RichText::new("Continue").color(txt).size(14.0).strong())
                                .fill(fill)
                                .rounding(egui::Rounding::same(4.0))
                                .min_size(egui::vec2(160.0, 34.0));
                            if ui.add_enabled(self.eula_check, btn).clicked() {
                                accepted_now = true;
                            }
                        });
                    });
            });
        });
        if accepted_now {
            self.settings.eula_accepted = true;
            self.persist();
            self.page_changed_at = Instant::now();
        }
    }
}

impl eframe::App for LauncherApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_channels();
        self.poll_bg(ctx);
        self.poll_news_images(ctx);
        // Apply UI scale only when it actually changed (slider release /
        // preset click). Re-applying every frame while dragging made the
        // slider fight its own rescaled rect - pure chaos.
        let scale_now = self.applied_scale_percent.clamp(80, 140) as f32 / 100.0;
        if (ctx.pixels_per_point() - scale_now).abs() > 0.001 {
            ctx.set_pixels_per_point(scale_now);
            ctx.request_repaint();
        }
        apply_style(
            ctx,
            self.accent(),
            self.button_bg(),
            self.bg_color(),
            self.sidebar_color(),
            self.bg_texture.is_some(),
        );

        // Startup splash first: name, logo, one truthful status
        // line. It yields to the EULA/main UI only once the boot
        // work behind it has actually finished (see
        // `splash_should_show`).
        if self.splash_should_show() {
            // Borderless Blender-style rectangle. The builder flag
            // alone is not always honored by eframe's root window,
            // so restate it every splash frame (idempotent).
            ctx.send_viewport_cmd(egui::ViewportCommand::Decorations(false));
            self.center_splash_window(ctx);
            self.ui_splash(ctx);
            ctx.request_repaint_after(Duration::from_millis(50));
            return;
        }
        if !self.main_window_promoted {
            self.main_window_promoted = true;
            self.promote_main_window(ctx);
        }
        self.splash_done = true;

        if !self.settings.eula_accepted {
            self.ui_eula(ctx);
            return;
        }
        if let Some(name) = self.launch_on_start.take() {
            match self.settings.instances.iter().position(|i| i.name == name) {
                Some(idx) => {
                    let inst = self.settings.instances[idx].clone();
                    self.select_instance_idx(idx);
                    self.start_launch_named(inst.name.clone(), inst.game_version.clone(), inst.loader.clone());
                }
                None => self.launcher_log.push(format!("Shortcut instance not found: {}", name)),
            }
        }

        // Background image (painted behind everything, darkened by the
        // user-tunable overlay so text stays readable).
        if let Some(tex) = &self.bg_texture {
            let rect = ctx.screen_rect();
            let painter = ctx.layer_painter(egui::LayerId::background());
            painter.image(tex.id(), rect, egui::Rect::from_min_max(egui::Pos2::ZERO, egui::Pos2::new(1.0, 1.0)), egui::Color32::WHITE);
            let alpha = ((self.settings.bg_dim.min(90) as u32 * 255) / 100) as u8;
            painter.rect_filled(rect, 0.0, egui::Color32::from_black_alpha(alpha));
        }

        // Ease the displayed percent toward the real one, but snap when
        // the launch stage restarts (percent drops) or jumps far - the
        // old always-lerp made the loading bar slide backwards and
        // chase stale values, which read as "buggy".
        let dt = ctx.input(|i| i.predicted_dt).min(0.05);
        let target = self.percent as f32;
        let diff = target - self.display_percent;
        if diff < -0.5 || diff.abs() > 25.0 {
            self.display_percent = target;
        } else if diff.abs() > 0.05 {
            self.display_percent += diff * (dt * 10.0).min(1.0);
        } else {
            self.display_percent = target;
        }
        if self.launching || !self.versions_loaded || self.generating_name || self.news_loading || self.console_window_open {
            // ~20fps is plenty for spinner/bar and avoids rebuilding
            // the whole UI 60x/sec during downloads (the lag).
            ctx.request_repaint_after(Duration::from_millis(50));
        }

        let accent = self.accent();
        let button_bg = self.button_bg();
        let sidebar_fill = if self.bg_texture.is_some() {
            let c = self.sidebar_color();
            egui::Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), 225)
        } else {
            self.sidebar_color()
        };
        let sidebar_main = self.sidebar_text_main();
        let sidebar_muted = self.sidebar_text_muted();
        egui::SidePanel::left("sidebar")
            .exact_width(self.phys(214.0))
            .frame(egui::Frame::side_top_panel(&ctx.style()).fill(sidebar_fill))
            .show(ctx, |ui| {
                ui.add_space(14.0);
                ui.label(
                    egui::RichText::new("MC LAUNCHER")
                        .color(accent)
                        .size(19.0)
                        .strong(),
                );
                ui.label(
                    egui::RichText::new("MINECRAFT · JAVA EDITION")
                        .color(sidebar_muted)
                        .size(10.0),
                );
                ui.add_space(22.0);
                for (tab, label) in [
                    (Tab::News, "News"),
                    (Tab::Instances, "Instances"),
                    (Tab::Accounts, "Accounts"),
                    (Tab::Console, "Console / Logs"),
                    (Tab::Settings, "Settings"),
                ] {
                    if nav_item(ui, label, self.tab == tab, accent, button_bg, sidebar_main, sidebar_muted) {
                        self.switch_tab(tab);
                    }
                    ui.add_space(4.0);
                }
                // About pinned to the bottom-left corner of the sidebar.
                ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                    ui.add_space(10.0);
                    ui.label(
                        egui::RichText::new("Void Launcher by xrinbobra888")
                            .color(sidebar_muted)
                            .size(10.0),
                    );
                    if nav_item(ui, "About", self.tab == Tab::About, accent, button_bg, sidebar_main, sidebar_muted) {
                        self.switch_tab(Tab::About);
                    }
                });
            });

        // Persistent bottom launch bar: selected instance, account and
        // the PLAY button stay reachable from every tab - no digging
        // through menus before a launch.
        egui::TopBottomPanel::bottom("launch_bar")
            .frame(egui::Frame::side_top_panel(&ctx.style()).fill(sidebar_fill))
            .show(ctx, |ui| {
                self.ui_launch_bar(ui);
            });

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.set_min_width(self.phys(380.0));
            // Page transition: fade + slight rise when switching tabs.
            let elapsed = self.page_changed_at.elapsed().as_secs_f32();
            let t = (elapsed / 0.32).min(1.0);
            if t < 1.0 {
                ctx.request_repaint_after(Duration::from_millis(16));
                let eased = 1.0 - (1.0 - t).powi(3);
                ui.set_opacity(eased);
                ui.add_space((1.0 - eased) * 10.0);
            }
            match self.tab {
                Tab::News => self.ui_news(ui),
                Tab::Instances => self.ui_instances(ui),
                Tab::Accounts => self.ui_accounts(ui),
                Tab::Console => self.ui_console(ui),
                Tab::Settings => self.ui_settings(ui),
                Tab::About => self.ui_about(ui),
            }
        });

        self.ui_create_dialog(ctx);
        self.ui_console_window(ctx);
    }
}

/// Fixed-size progress bar drawn manually (track + accent fill).
///
/// The built-in `egui::ProgressBar` kept misbehaving in our layouts:
/// in the right-to-left launch bar it stretched across the whole
/// bottom of the window and its text sat clipped at the left edge
/// (the ugly full-width strip from the screenshot), and in the
/// Console it squeezed its long `"{pct}%  {message}"` text inside the
/// track. Here the bar is exactly `width` points wide, 14pt tall, and
/// any percent/message text is rendered by the caller as a normal
/// label next to / above it - never inside the track.
fn progress_bar(ui: &mut egui::Ui, fraction: f32, accent: egui::Color32, track: egui::Color32, width: f32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width.max(40.0), 14.0), egui::Sense::hover());
    let painter = ui.painter().clone();
    painter.rect_filled(rect, 7.0, track);
    let filled_w = (rect.width() * fraction.clamp(0.0, 1.0)).max(0.0);
    if filled_w > 1.0 {
        let fill_rect = egui::Rect::from_min_size(rect.min, egui::vec2(filled_w, rect.height()));
        // Inner rounding only matters at the ends; the outer left/right
        // rounding of the fill matches the track when (almost) full.
        painter.rect_filled(fill_rect, 7.0, accent);
    }
    resp
}

fn launch_button(ui: &mut egui::Ui, label: &str, pulsing: bool, enabled: bool, fill: egui::Color32, min_size: egui::Vec2) -> bool {
    let time = ui.ctx().input(|i| i.time);
    let fill = if pulsing {
        let pulse = (0.5 + 0.5 * (time * 5.0).sin()) as f32;
        let dark = shade(fill, 0.7);
        egui::Color32::from_rgb(
            (dark.r() as f32 + (fill.r() - dark.r()) as f32 * pulse) as u8,
            (dark.g() as f32 + (fill.g() - dark.g()) as f32 * pulse) as u8,
            (dark.b() as f32 + (fill.b() - dark.b()) as f32 * pulse) as u8,
        )
    } else {
        fill
    };
    let btn = egui::Button::new(
        egui::RichText::new(label)
            .color(best_text_on(fill))
            .size(18.0)
            .strong(),
    )
    .fill(fill)
    .min_size(min_size)
    .rounding(10.0);
    ui.add_enabled(enabled, btn).clicked()
}

/// Custom RAM slider (MB, 512MB steps): thick rounded track, accent fill,
/// and a small round thumb (kept small on purpose so the 1G-16G tick
/// labels underneath stay readable). Also supports mouse wheel and
/// arrow keys when focused/clicked.
fn ram_slider(ui: &mut egui::Ui, value_mb: &mut u32, thumb_anim: &mut f32, accent: egui::Color32, track_bg: egui::Color32, muted: egui::Color32) -> egui::Response {
    const MIN: f32 = 1024.0;
    const MAX: f32 = 16384.0;
    // Stretch to the available width (capped) instead of a fixed 360pt
    // that overflowed/clipped at higher UI scales.
    let width = ui.available_width().min(560.0).max(180.0);
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, 30.0), egui::Sense::click_and_drag());
    let painter = ui.painter().clone();
    let center_y = rect.center().y;
    let track = egui::Rect::from_x_y_ranges(
        rect.min.x + 12.0..=rect.max.x - 12.0,
        (center_y - 5.0)..=(center_y + 5.0),
    );
    let ratio = ((*value_mb as f32 - MIN) / (MAX - MIN)).clamp(0.0, 1.0);
    let thumb_x = track.min.x + track.width() * ratio;

    // Interactions: drag/click to position, wheel and arrows to step.
    if resp.dragged() || resp.clicked() {
        if let Some(pos) = ui.ctx().input(|i| i.pointer.latest_pos()) {
            if rect.contains(pos) || resp.dragged() {
                let r = ((pos.x - track.min.x) / track.width()).clamp(0.0, 1.0);
                let raw = MIN + r * (MAX - MIN);
                *value_mb = ((raw / 512.0).round() * 512.0) as u32;
            }
        }
    }
    if resp.hovered() {
        let scroll = ui.ctx().input(|i| i.smooth_scroll_delta.y);
        if scroll > 0.0 {
            *value_mb = value_mb.saturating_sub(512).max(1024);
        } else if scroll < 0.0 {
            *value_mb = (*value_mb + 512).min(16384);
        }
    }
    if resp.has_focus() {
        if ui.ctx().input(|i| i.key_pressed(egui::Key::ArrowLeft)) {
            *value_mb = value_mb.saturating_sub(512).max(1024);
        }
        if ui.ctx().input(|i| i.key_pressed(egui::Key::ArrowRight)) {
            *value_mb = (*value_mb + 512).min(16384);
        }
    }

    // Animate thumb size toward hover/drag state.
    let target = if resp.hovered() || resp.dragged() { 1.0 } else { 0.0 };
    let dt = ui.ctx().input(|i| i.predicted_dt).min(0.05);
    *thumb_anim += (target - *thumb_anim) * (dt * 12.0).min(1.0);
    // Small thumb: 7pt resting, 9pt hovered/dragged (was 11-14pt,
    // big enough to cover the value/tick text under the track).
    let radius = 7.0 + 2.0 * *thumb_anim;

    painter.rect_filled(track, 4.0, track_bg);
    let fill = egui::Rect::from_x_y_ranges(track.min.x..=thumb_x, track.min.y..=track.max.y);
    painter.rect_filled(fill, 4.0, accent);
    // Tick labels under the track, positioned by real value.
    for (label, mb) in [("1G", 1024.0f32), ("4G", 4096.0), ("8G", 8192.0), ("12G", 12288.0), ("16G", 16384.0)] {
        let frac = ((mb - MIN) / (MAX - MIN)).clamp(0.0, 1.0);
        let x = track.min.x + track.width() * frac;
        painter.text(
            egui::Pos2::new(x, rect.max.y - 1.0),
            egui::Align2::CENTER_BOTTOM,
            label,
            egui::FontId::proportional(11.0),
            muted,
        );
    }
    painter.circle_filled(egui::Pos2::new(thumb_x, center_y), radius, accent);
    painter.circle_stroke(egui::Pos2::new(thumb_x, center_y), radius, egui::Stroke::new(1.5_f32, egui::Color32::WHITE));
    painter.circle_filled(egui::Pos2::new(thumb_x, center_y), radius * 0.35, egui::Color32::WHITE);
    resp
}

impl LauncherApp {
    /// Create/Edit runs in its own OS window (egui viewport) - movable
    /// and resizable like a separate little program, not a fixed popup.
    /// Pick type (Vanilla / Modded), game build, loader and name,
    /// then Create/Save.
    fn ui_create_dialog(&mut self, ctx: &egui::Context) {
        if !self.create_dialog_open {
            return;
        }
        let editing = self.editing_instance_idx.is_some();
        let mut st = CreateDialogState::default();
        let mut close_requested = false;
        ctx.show_viewport_immediate(
            egui::ViewportId::from_hash_of("void_create_instance_window"),
            egui::ViewportBuilder::default()
                .with_title(if editing {
                    "Edit Instance - Void Launcher"
                } else {
                    "Create Instance - Void Launcher"
                })
                .with_inner_size([self.phys(600.0), self.phys(720.0)])
                .with_min_inner_size([self.phys(420.0), self.phys(540.0)])
                .with_resizable(true),
            |ctx, _class| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            self.create_dialog_content(ui, &mut st);
                        });
                });
                if ctx.input(|i| i.viewport().close_requested()) {
                    close_requested = true;
                }
            },
        );
        if close_requested {
            self.create_dialog_open = false;
            self.editing_instance_idx = None;
        }
        if st.cancelled {
            self.create_dialog_open = false;
        }
        if st.version_changed || st.type_changed {
            self.adjust_create_after_version_change();
        } else if st.loader_changed {
            self.refresh_create_name();
        }
        if st.confirmed {
            self.confirm_create_instance();
        }
    }

    /// Body of the Create/Edit window (rendered inside the viewport).
    fn create_dialog_content(&mut self, ui: &mut egui::Ui, st: &mut CreateDialogState) {
        let accent = self.accent();
        let button_bg = self.button_bg();
        let editing = self.editing_instance_idx.is_some();
        let dialog_w = (ui.available_width() - 24.0).clamp(300.0, 600.0);
        {
                ui.set_width(dialog_w);

                // Step 1: type.
                ui.label(egui::RichText::new("1. INSTANCE TYPE").color(self.text_muted()).size(12.0).strong());
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let card_w = (dialog_w - 12.0) / 2.0;
                    let vanilla_fill = if !self.create_modded { shade(accent, 0.8) } else { button_bg };
                    let vanilla_btn = egui::Button::new(
                        egui::RichText::new("Vanilla\nPlain Minecraft, no mods").color(best_text_on(vanilla_fill)),
                    )
                    .fill(vanilla_fill)
                    .min_size(egui::vec2(card_w, 56.0))
                    .rounding(10.0);
                    if ui.add(vanilla_btn).clicked() && self.create_modded {
                        self.create_modded = false;
                        st.type_changed = true;
                    }
                    let modded_fill = if self.create_modded { shade(accent, 0.8) } else { button_bg };
                    let modded_btn = egui::Button::new(
                        egui::RichText::new("Modded\nFabric, Quilt, Forge, NeoForge...").color(best_text_on(modded_fill)),
                    )
                    .fill(modded_fill)
                    .min_size(egui::vec2(card_w, 56.0))
                    .rounding(10.0);
                    if ui.add(modded_btn).clicked() && !self.create_modded {
                        self.create_modded = true;
                        st.type_changed = true;
                    }
                });

                // Step 2: game build.
                ui.add_space(14.0);
                ui.label(egui::RichText::new("2. GAME VERSION").color(self.text_muted()).size(12.0).strong());
                ui.add_space(6.0);
                if !self.versions_loaded {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Loading version list...");
                    });
                }
                ui.add(
                    egui::TextEdit::singleline(&mut self.create_filter)
                        .hint_text("Search")
                        .desired_width(dialog_w),
                );
                ui.add_space(6.0);
                // Ready builds (1.21.1) vs unfinished (1.21.1-pre1,
                // snapshots) vs ancient (b1.7.3, rd-132211) filter.
                ui.horizontal_wrapped(|ui| {
                    for (value, label) in [
                        (0u8, "All"),
                        (1u8, "Releases"),
                        (2u8, "Pre / RC"),
                        (3u8, "Snapshots"),
                        (4u8, "Old Alpha/Beta"),
                        (5u8, "RD / Classic"),
                    ] {
                        let selected = self.create_kind_filter == value;
                        let fill = if selected { shade(accent, 0.8) } else { button_bg };
                        let btn = egui::Button::new(
                            egui::RichText::new(label).color(best_text_on(fill)),
                        )
                        .fill(fill)
                        .rounding(8.0)
                        .min_size(egui::vec2(0.0, 28.0));
                        if ui.add(btn).clicked() {
                            self.create_kind_filter = value;
                        }
                    }
                });
                ui.add_space(6.0);
                let create_filter = self.create_filter.trim().to_lowercase();
                let kind_filter = self.create_kind_filter;
                let version_kinds = &self.version_kinds;
                let filtered: Vec<String> = self
                    .versions
                    .iter()
                    .filter(|v| {
                        if !create_filter.is_empty() && !v.to_lowercase().contains(&create_filter) {
                            return false;
                        }
                        if kind_filter == 0 {
                            return true;
                        }
                        // Manifest `type`-derived category (see
                        // kind_from_manifest_type); heuristic fallback
                        // for ids the manifest map does not know.
                        let kind = version_kinds
                            .get(v.as_str())
                            .copied()
                            .unwrap_or_else(|| version_kind(v));
                        match (kind_filter, kind) {
                            (1, VersionKind::Release) => true,
                            (2, VersionKind::PreRelease) => true,
                            (3, VersionKind::Snapshot) => true,
                            (4, VersionKind::Old) => true,
                            (5, VersionKind::Classic) => true,
                            _ => false,
                        }
                    })
                    .cloned()
                    .collect();
                if self.versions_loaded {
                    ui.label(
                        egui::RichText::new(format!("{} version(s) shown", filtered.len()))
                            .color(self.text_muted())
                            .size(12.0),
                    );
                    ui.add_space(4.0);
                }
                egui::ComboBox::from_id_salt("create_version")
                    .selected_text(if self.create_version.is_empty() {
                        "Select a version...".to_string()
                    } else {
                        self.create_version.clone()
                    })
                    .width(dialog_w)
                    .show_ui(ui, |ui| {
                        if filtered.is_empty() && self.versions_loaded {
                            ui.label(format!("No versions match \"{}\"", self.create_filter));
                        }
                        for v in filtered.iter().cloned() {
                            let label = match self.kind_of(&v) {
                                VersionKind::Release => v.clone(),
                                VersionKind::PreRelease => format!("{} (pre-release)", v),
                                VersionKind::Snapshot => format!("{} (snapshot)", v),
                                VersionKind::Old => format!("{} (old)", v),
                                VersionKind::Classic => format!("{} (classic)", v),
                            };
                            if ui
                                .selectable_value(&mut self.create_version, v.clone(), label)
                                .clicked()
                            {
                                st.version_changed = true;
                            }
                        }
                    });

                // Step 3 (modded only): loader.
                if self.create_modded {
                    ui.add_space(14.0);
                    ui.label(egui::RichText::new("3. MOD LOADER").color(self.text_muted()).size(12.0).strong());
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        for kind in LOADERS.iter().skip(1) {
                            let kind = *kind;
                            let avail = self.loader_available_for(kind, &self.create_version.clone());
                            let selected = kind == self.create_loader;
                            let label = if avail {
                                kind.display_name().to_string()
                            } else {
                                format!("{} (n/a)", kind.display_name())
                            };
                            let fill = if selected { shade(accent, 0.8) } else { button_bg };
                            let btn = egui::Button::new(
                                egui::RichText::new(label).color(best_text_on(fill)),
                            )
                            .fill(fill)
                            .rounding(8.0)
                            .min_size(egui::vec2(0.0, 32.0));
                            if ui.add_enabled(avail, btn).clicked() {
                                self.create_loader = kind;
                                st.loader_changed = true;
                            }
                        }
                    });
                    if !self.create_version.is_empty()
                        && !self.loader_available_for(self.create_loader, &self.create_version.clone())
                    {
                        ui.label(
                            egui::RichText::new(format!(
                                "{} is not available for Minecraft {} - pick another loader.",
                                self.create_loader.display_name(),
                                self.create_version
                            ))
                            .color(self.error_color()),
                        );
                    }
                }

                // Name.
                ui.add_space(14.0);
                let name_step = if self.create_modded { 4 } else { 3 };
                ui.label(egui::RichText::new(format!("{}. INSTANCE NAME", name_step)).color(self.text_muted()).size(12.0).strong());
                ui.add_space(6.0);
                let name_resp = ui.add(
                    egui::TextEdit::singleline(&mut self.create_name)
                        .hint_text("Instance name")
                        .desired_width(dialog_w),
                );
                if name_resp.changed() {
                    self.create_name_dirty = true;
                }

                ui.add_space(18.0);
                ui.separator();
                ui.add_space(6.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let can_create = !self.create_version.is_empty()
                        && (!self.create_modded
                            || self.loader_available_for(self.create_loader, &self.create_version.clone()));
                    let create_fill = shade(accent, 0.8);
                    let create_btn = egui::Button::new(
                        egui::RichText::new(if editing { "Save Instance" } else { "Create Instance" })
                            .color(best_text_on(create_fill))
                            .strong(),
                    )
                    .fill(create_fill)
                    .min_size(egui::vec2(170.0, 40.0))
                    .rounding(8.0);
                    if ui.add_enabled(can_create, create_btn).clicked() {
                        st.confirmed = true;
                    }
                    if ui.add(styled_button("Cancel".to_string(), button_bg, best_text_on(button_bg))).clicked() {
                        st.cancelled = true;
                    }
                });
        }
    }

    /// Persistent bottom launch bar (visible on every tab): current
    /// instance + account on the left, progress/Console/PLAY on the right.
    fn ui_launch_bar(&mut self, ui: &mut egui::Ui) {
        let accent = self.accent();
        let button_bg = self.button_bg();
        let btn_text = best_text_on(button_bg);
        let sidebar_muted = self.sidebar_text_muted();
        let target_id = match self.current_instance_index().and_then(|i| self.settings.instances.get(i)) {
            Some(inst) => instance_id_for(&inst.game_version, &inst.loader),
            None => instance_id_for(&self.settings.selected_version, &self.settings.loader),
        };
        let (btn_label, btn_pulsing, btn_enabled, btn_fill) = match self.launch_status_for_id(&target_id) {
            LaunchStatus::Running => ("LAUNCHED", false, false, button_bg),
            LaunchStatus::Downloading(_) => ("LAUNCHING...", true, false, accent),
            LaunchStatus::None => ("PLAY", false, true, shade(accent, 0.75)),
        };
        let target_launching = self.launches.iter().any(|l| l.id == target_id);
        let mut launch_clicked = false;
        let mut cancel_clicked = false;
        let mut console_clicked = false;
        ui.horizontal(|ui| {
            ui.add_space(4.0);
            let version_label = if self.versions_loaded {
                match self.current_instance_index() {
                    Some(idx) => self.settings.instances[idx].name.clone(),
                    None => self.settings.selected_version.clone(),
                }
            } else {
                "Loading...".to_string()
            };
            if ui
                .add(styled_button(version_label, button_bg, btn_text))
                .clicked()
            {
                self.switch_tab(Tab::Instances);
            }
            ui.label(
                egui::RichText::new(format!(
                    "{} · {}",
                    self.settings.selected_version,
                    self.loader_kind().display_name()
                ))
                .color(sidebar_muted),
            );
            ui.separator();
            let account_label = if self.settings.username.trim().is_empty() {
                "No account".to_string()
            } else {
                self.settings.username.clone()
            };
            if ui
                .add(styled_button(account_label, button_bg, btn_text))
                .clicked()
            {
                self.switch_tab(Tab::Accounts);
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if launch_button(ui, btn_label, btn_pulsing, btn_enabled, btn_fill, egui::vec2(self.phys(150.0), self.phys(42.0))) {
                    launch_clicked = true;
                }
                if btn_pulsing {
                    ui.spinner();
                }
                if ui
                    .add(styled_button("Console".to_string(), button_bg, btn_text))
                    .clicked()
                {
                    console_clicked = true;
                }
                if target_launching {
                    // Launch already started: offer to cancel it
                    // (download/install phase aborts cooperatively,
                    // a running game is killed).
                    let cancel_fill = egui::Color32::from_rgb(0xc0, 0x39, 0x2b);
                    if ui
                        .add(styled_button(
                            "Cancel launch".to_string(),
                            cancel_fill,
                            best_text_on(cancel_fill),
                        ))
                        .clicked()
                    {
                        cancel_clicked = true;
                    }
                }
                if self.launching {
                    // Fixed-width custom bar + a separate text label.
                    // (The old egui::ProgressBar here stretched over the
                    // whole bottom bar with clipped text - see
                    // `progress_bar`.) Right-to-left layout: this group
                    // ends up left of the Console button.
                    ui.horizontal(|ui| {
                        progress_bar(
                            ui,
                            self.display_percent / 100.0,
                            accent,
                            button_bg,
                            self.phys(160.0),
                        );
                        let mut msg = self.message.clone();
                        if msg.chars().count() > 46 {
                            msg = format!("{}…", msg.chars().take(45).collect::<String>());
                        }
                        ui.label(
                            egui::RichText::new(format!(
                                "{}%  {}",
                                self.display_percent.round() as u32,
                                msg
                            ))
                            .color(sidebar_muted),
                        );
                    });
                } else {
                    ui.label(egui::RichText::new("Ready").color(sidebar_muted));
                }
            });
        });
        if console_clicked {
            self.switch_tab(Tab::Console);
        }
        if cancel_clicked {
            if let Some(l) = self.launches.iter().find(|l| l.id == target_id) {
                l.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                self.message = "Cancelling launch...".to_string();
                self.launcher_log.push(format!("Cancelling launch of {}...", l.name));
            }
        }
        if launch_clicked {
            self.start_launch();
        }
    }

    /// Instances view: a plain full-width list of instance rows
    /// (avatar, name, version/loader, Play + Edit buttons, right-click
    /// menu for everything else).
    ///
    /// This replaces the old two-column "master-detail block" (narrow
    /// list on the left + a big detail pane on the right with the mod
    /// loader combo, RAM slider and a progress/log strip at the
    /// bottom). That layout had two problems: the detail pane claimed
    /// the height first, so after creating a second instance the
    /// first one visually "hid", and the loader/RAM controls cluttered
    /// the instances page (loader is chosen in Create/Edit, RAM lives
    /// in Settings -> Performance, launch progress lives in the
    /// bottom launch bar + Console tab).
    ///
    /// The list spans the whole launcher height: rows simply stack
    /// until they no longer fit the window, and only then does the
    /// scroll area hide the overflow (no artificial row cap cutting
    /// the list off at ~6-7 instances).
    fn ui_instances(&mut self, ui: &mut egui::Ui) {

        ui.add_space(8.0);
        let accent = self.accent();
        let button_bg = self.button_bg();
        let muted = self.text_muted();
        let main_text = self.text_main();
        let error_c_menu = self.error_color();
        let row_h = self.phys(56.0);
        let filter = self.version_filter.trim().to_lowercase();
        let instances_snapshot = self.settings.instances.clone();
        let filtered_indices: Vec<usize> = instances_snapshot
            .iter()
            .enumerate()
            .filter(|(_, inst)| {
                filter.is_empty()
                    || inst.name.to_lowercase().contains(&filter)
                    || inst.game_version.to_lowercase().contains(&filter)
                    || inst.loader.to_lowercase().contains(&filter)
            })
            .map(|(i, _)| i)
            .collect();
        let raw_selected = self.current_instance_index();
        let selected_active = raw_selected
            .and_then(|i| self.settings.instances.get(i))
            .map(|inst| self.launch_status_for_inst(inst) != LaunchStatus::None)
            .unwrap_or(false);
        let is_launching = selected_active;
        let selected_idx = if self.instance_deselected && !selected_active {
            None
        } else {
            raw_selected
        };
        let mut deselect = false;
        let mut pending_index: Option<usize> = None;
        let mut action: Option<InstanceAction> = None;
        let mut open_create = false;
        let mut open_mc_folder = false;
        let mut rescan_clicked = false;

        // Header: title left, actions right.
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("Instances").size(22.0).strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let fill = shade(accent, 0.85);
                let btn = egui::Button::new(
                    egui::RichText::new("+ Create")
                        .color(best_text_on(fill))
                        .strong(),
                )
                .fill(fill)
                .min_size(egui::vec2(self.phys(100.0), 36.0))
                .rounding(8.0);
                if ui.add(btn).clicked() {
                    open_create = true;
                }
                if ui
                    .add(styled_button("Open .minecraft".to_string(), button_bg, best_text_on(button_bg)))
                    .clicked()
                {
                    open_mc_folder = true;
                }
                if ui
                    .add(styled_button("Rescan .minecraft".to_string(), button_bg, best_text_on(button_bg)))
                    .clicked()
                {
                    rescan_clicked = true;
                }
            });
        });
        ui.add_space(6.0);
        if rescan_clicked {
            let before = self.settings.instances.len();
            self.scan_minecraft_instances();
            if self.settings.instances.len() == before {
                self.launcher_log.push(format!(
                    "Rescanned {} - no new instances found",
                    get_dir(MINECRAFT_DIR).display()
                ));
            }
        }

        // Filter row.
        ui.horizontal(|ui| {
            let filter_w = (ui.available_width() * 0.6).clamp(140.0, 420.0);
            ui.add(
                egui::TextEdit::singleline(&mut self.version_filter)
                    .hint_text("Search")
                    .desired_width(filter_w),
            );
            if !self.version_filter.is_empty()
                && ui
                    .add(styled_button("x".to_string(), button_bg, best_text_on(button_bg)))
                    .clicked()
            {
                self.version_filter.clear();
            }
        });
        ui.add_space(4.0);
        ui.separator();
        ui.add_space(4.0);

        if !self.versions_loaded {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(egui::RichText::new("Loading version data...").color(muted));
            });
            ui.add_space(4.0);
        }

        if open_mc_folder {
            open_minecraft_folder_native();
        }

        if instances_snapshot.is_empty() {
            ui.label(
                egui::RichText::new("No instances yet. Create one to get started.")
                    .color(muted),
            );
            ui.add_space(6.0);
            if ui
                .add(styled_button(
                    "Create your first instance".to_string(),
                    shade(accent, 0.85),
                    best_text_on(shade(accent, 0.85)),
                ))
                .clicked()
            {
                open_create = true;
            }
        } else if filtered_indices.is_empty() {
            ui.label(
                egui::RichText::new("No instances match this filter.")
                    .color(muted),
            );
            if ui
                .add(styled_button("Clear filter".to_string(), button_bg, best_text_on(button_bg)))
                .clicked()
            {
                self.version_filter.clear();
            }
        } else {
            let mut ordered_indices = filtered_indices.clone();
            let launches_snapshot: Vec<(String, bool, u32)> = self.launches.iter().map(|l| (l.id.clone(), l.running, l.percent)).collect();
            ordered_indices.sort_by(|&a, &b| {
                let rank = |idx: usize| {
                    let inst = &instances_snapshot[idx];
                    let id = instance_id_for(&inst.game_version, &inst.loader);
                    match launches_snapshot.iter().find(|(lid, _, _)| *lid == id) {
                        Some((_, true, _)) => 0usize,
                        Some(_) => 1usize,
                        None => 2usize,
                    }
                };
                rank(a).cmp(&rank(b))
            });
            let col_w = self.phys(202.0);
            let total_w = ui.available_width();
            let list_w = (total_w - col_w - 12.0).max(200.0);
            // Full remaining launcher height - scrolling only kicks
            // in when the rows genuinely overflow the window.
            let list_h = ui.available_height().max(row_h + 4.0);
            let list_row_w = (list_w - self.phys(20.0)).max(180.0);
            // Buttons are no longer fixed-width (88/72pt made "Play"
            // fat and still squeezed "Launching"): each row measures
            // its own Play/Edit labels below and sizes the buttons -
            // and the row height itself - to fit them.
            let btn_font_size = 13.0f32;
            let btn_pad_x = 28.0f32; // total horizontal breathing room
            let btn_gap = 8.0f32;
            let btn_pad = 10.0f32;
            let badge_w = 44.0f32;

            {
                let instances_snapshot = &instances_snapshot;
                let ordered_indices = &ordered_indices;
                let icon_pack = self.settings.icon_pack.clone();
                let draw_rows = |ui: &mut egui::Ui,
                                     action: &mut Option<InstanceAction>,
                                     pending_index: &mut Option<usize>,
                                     deselect: &mut bool| {
                    for &inst_idx in ordered_indices.iter() {
                        let inst = &instances_snapshot[inst_idx];
                        let is_selected = Some(inst_idx) == selected_idx;

                        // --- Row scales with its buttons ---
                        // Status first (it decides the Play-button
                        // label), then measure the labels so the
                        // buttons are exactly as wide as their text
                        // needs ("Play" narrow, "Launching" wider)
                        // and the row height follows button + text
                        // height instead of a fixed 56pt.
                        let row_status = {
                            let rid = instance_id_for(&inst.game_version, &inst.loader);
                            match launches_snapshot.iter().find(|(lid, _, _)| *lid == rid) {
                                Some((_, true, _)) => LaunchStatus::Running,
                                Some((_, false, pct)) => LaunchStatus::Downloading(*pct),
                                None => LaunchStatus::None,
                            }
                        };
                        let (play_label, play_fill) = match row_status {
                            LaunchStatus::Running => ("Launched".to_string(), button_bg),
                            LaunchStatus::Downloading(_) => ("Launching".to_string(), shade(accent, 0.6)),
                            LaunchStatus::None => ("Play".to_string(), shade(accent, 0.85)),
                        };
                        let play_text_w = measure_text_width(ui.ctx(), &play_label, btn_font_size);
                        let edit_text_w = measure_text_width(ui.ctx(), "Edit", btn_font_size);
                        let play_w = (play_text_w + btn_pad_x).max(52.0);
                        let edit_w = (edit_text_w + btn_pad_x).max(48.0);
                        // Button height from its own text line, row
                        // height from buttons + the two text lines.
                        let btn_h = (btn_font_size * 1.25 + 14.0).clamp(28.0, 38.0);
                        let row_h_dyn = (btn_h + 16.0).max(15.0 * 1.2 + 3.0 + 11.0 * 1.2 + 14.0);

                        let row_w = list_row_w;
                        let (rect, resp) = ui.allocate_exact_size(
                            egui::vec2(row_w, row_h_dyn),
                            egui::Sense::click(),
                        );
                        let painter = ui.painter().clone();
                        let sel_t = ui.ctx().animate_value_with_time(
                            egui::Id::new(("instance_row_sel", inst_idx)),
                            if is_selected { 1.0 } else { 0.0 },
                            0.24,
                        );
                        if sel_t > 0.01 {
                            painter.rect_filled(
                                rect,
                                8.0,
                                egui::Color32::from_rgba_unmultiplied(
                                    accent.r(),
                                    accent.g(),
                                    accent.b(),
                                    (85.0 * sel_t) as u8,
                                ),
                            );
                            let bar = egui::Rect::from_min_size(
                                rect.min,
                                egui::vec2(3.0, rect.height()),
                            );
                            painter.rect_filled(
                                bar,
                                1.5,
                                egui::Color32::from_rgba_unmultiplied(
                                    accent.r(),
                                    accent.g(),
                                    accent.b(),
                                    (255.0 * sel_t) as u8,
                                ),
                            );
                        } else {
                            let hover_t = ui.ctx().animate_bool(egui::Id::new(("instance_row_hover", inst_idx)), resp.hovered());
                            if hover_t > 0.01 {
                                let mut bg = button_bg;
                                bg[3] = (110.0 * hover_t) as u8;
                                painter.rect_filled(rect, 8.0, bg);
                            }
                        }
                        let name_color = lerp_color(main_text, best_text_on(accent), sel_t);
                        let sub_color = lerp_color(muted, best_text_on(accent), sel_t);
                        // Loader avatar: colored circle with the
                        // loader's initial letter.
                        let kind = LoaderKind::parse(&inst.loader);
                        let avatar_c = loader_color(kind);
                        let avatar_center =
                            egui::Pos2::new(rect.min.x + 26.0, rect.center().y);
                        draw_instance_icon(&painter, avatar_center, 15.0, &icon_pack, kind, avatar_c);
                        // Name / version-loader text: fitted to the
                        // space actually left once the (now variable-
                        // width) buttons and NEW badge are placed, so
                        // it can never run under them.
                        let buttons_start_x =
                            row_w - btn_pad - edit_w - btn_gap - play_w;
                        let badge_reserve = if SHOW_INSTANCE_NEW_BADGE
                            && instance_is_new(inst.created_at)
                        {
                            badge_w + btn_gap
                        } else {
                            0.0
                        };
                        let text_avail_w =
                            (buttons_start_x - badge_reserve - 52.0 - 6.0).max(24.0);
                        let display_name =
                            fit_text_width(ui.ctx(), &inst.name, 15.0, text_avail_w);
                        let sub_text = fit_text_width(
                            ui.ctx(),
                            &format!("{} · {}", inst.game_version, kind.display_name()),
                            11.0,
                            text_avail_w,
                        );
                        painter.text(
                            rect.min + egui::vec2(52.0, row_h_dyn * 0.30),
                            egui::Align2::LEFT_CENTER,
                            display_name,
                            egui::FontId::proportional(15.0),
                            name_color,
                        );
                        painter.text(
                            rect.min + egui::vec2(52.0, row_h_dyn * 0.68),
                            egui::Align2::LEFT_CENTER,
                            sub_text,
                            egui::FontId::proportional(11.0),
                            sub_color,
                        );

                        let mut row_action: Option<InstanceAction> = None;

                        // Play / Edit buttons pinned to the right edge
                        // of the row.
                        let edit_rect = egui::Rect::from_min_size(
                            egui::Pos2::new(
                                rect.max.x - btn_pad - edit_w,
                                rect.center().y - btn_h / 2.0,
                            ),
                            egui::vec2(edit_w, btn_h),
                        );
                        let play_rect = egui::Rect::from_min_size(
                            egui::Pos2::new(
                                edit_rect.min.x - btn_gap - play_w,
                                rect.center().y - btn_h / 2.0,
                            ),
                            egui::vec2(play_w, btn_h),
                        );
                        let play_resp = ui.put(
                            play_rect,
                            egui::Button::new(
                                egui::RichText::new(play_label)
                                    .color(best_text_on(play_fill))
                                    .size(btn_font_size),
                            )
                            .fill(play_fill)
                            .min_size(egui::vec2(play_w, btn_h))
                            .rounding(8.0),
                        );
                        if play_resp.clicked() && row_status == LaunchStatus::None {
                            row_action = Some(InstanceAction::Launch(inst_idx));
                        }
                        let edit_resp = ui.put(
                            edit_rect,
                            egui::Button::new(
                                egui::RichText::new("Edit")
                                    .color(best_text_on(button_bg))
                                    .size(btn_font_size),
                            )
                            .fill(button_bg)
                            .min_size(egui::vec2(edit_w, btn_h))
                            .rounding(8.0),
                        );
                        if edit_resp.clicked() {
                            row_action = Some(InstanceAction::Edit(inst_idx));
                        }

                        #[allow(unreachable_code)]
                        if SHOW_INSTANCE_NEW_BADGE && instance_is_new(inst.created_at) {
                            let badge = egui::Rect::from_min_size(
                                egui::Pos2::new(
                                    play_rect.min.x - badge_w - btn_gap,
                                    rect.min.y + 5.0,
                                ),
                                egui::vec2(badge_w, 18.0),
                            );
                            painter.rect_filled(badge, 9.0, accent);
                            painter.text(
                                badge.center(),
                                egui::Align2::CENTER_CENTER,
                                "NEW",
                                egui::FontId::proportional(10.0),
                                best_text_on(accent),
                            );
                        }

                        if resp.clicked() && row_action.is_none() {
                            if Some(inst_idx) == selected_idx {
                                if !is_launching {
                                    *deselect = true;
                                }
                            } else {
                                *pending_index = Some(inst_idx);
                            }
                        }
                        if resp.hovered() {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        }

                        // Right-click context menu.
                        resp.context_menu(|ui| {
                            match row_status {
                                LaunchStatus::None => {
                                    if ui.button("Launch").clicked() {
                                        row_action = Some(InstanceAction::Launch(inst_idx));
                                        ui.close_menu();
                                    }
                                }
                                LaunchStatus::Running => {
                                    let _ = ui.button("Launched");
                                }
                                LaunchStatus::Downloading(_) => {
                                    let _ = ui.button("Launching");
                                }
                            }
                            if ui.button("Kill Game").clicked() {
                                row_action = Some(InstanceAction::Kill(inst_idx));
                                ui.close_menu();
                            }
                            ui.separator();
                            if ui.button("Edit Instance").clicked() {
                                row_action = Some(InstanceAction::Edit(inst_idx));
                                ui.close_menu();
                            }
                            ui.separator();
                            if ui.button("Open Instance Folder").clicked() {
                                row_action = Some(InstanceAction::Folder(inst_idx));
                                ui.close_menu();
                            }
                            if ui.button("Open .minecraft Folder").clicked() {
                                row_action = Some(InstanceAction::MinecraftFolder);
                                ui.close_menu();
                            }
                            if ui.button("Open Logs Folder").clicked() {
                                row_action = Some(InstanceAction::Logs(inst_idx));
                                ui.close_menu();
                            }
                            if ui.button("Open Mods Folder").clicked() {
                                row_action = Some(InstanceAction::Mods(inst_idx));
                                ui.close_menu();
                            }
                            if ui.button("Open Screenshots Folder").clicked() {
                                row_action = Some(InstanceAction::Screenshots(inst_idx));
                                ui.close_menu();
                            }
                            if ui.button("Export (.zip)").clicked() {
                                row_action = Some(InstanceAction::Export(inst_idx));
                                ui.close_menu();
                            }
                            if ui.button("Copy Instance").clicked() {
                                row_action = Some(InstanceAction::Copy(inst_idx));
                                ui.close_menu();
                            }
                            if ui.button("Update Instance").clicked() {
                                row_action = Some(InstanceAction::Update(inst_idx));
                                ui.close_menu();
                            }
                            if ui.button("Create Shortcut").clicked() {
                                row_action = Some(InstanceAction::Shortcut(inst_idx));
                                ui.close_menu();
                            }
                            ui.separator();
                            if ui
                                .add(egui::Button::new(
                                    egui::RichText::new("Delete Instance")
                                        .color(error_c_menu),
                                ))
                                .clicked()
                            {
                                row_action = Some(InstanceAction::Delete(inst_idx));
                                ui.close_menu();
                            }
                        });

                        if row_action.is_some() {
                            *action = row_action;
                        }
                        ui.add_space(4.0);
                    }
                };
                // To the right of the list sits a column with the same
                // functions as the row right-click menu. While no
                // instance is selected the whole column is simply
                // gray and inert; once an instance is selected the
                // buttons take the normal accent theme colors.
                ui.horizontal_top(|ui| {
                    let (list_rect, _) = ui.allocate_exact_size(egui::vec2(list_w, list_h), egui::Sense::hover());
                    let mut list_ui = ui.new_child(egui::UiBuilder::new().max_rect(list_rect).layout(egui::Layout::top_down(egui::Align::Min)));
                    egui::ScrollArea::vertical()
                        .id_salt("instance_list")
                        .max_width(list_w)
                        .max_height(list_h)
                        .auto_shrink([false, false])
                        .show(&mut list_ui, |ui| {
                            draw_rows(ui, &mut action, &mut pending_index, &mut deselect);
                        });
                    ui.add_space(12.0);
                    ui.vertical(|ui| {
                        ui.set_width(col_w);
                        ui.set_max_width(col_w);
                        ui.style_mut().spacing.button_padding = egui::vec2(10.0, 4.0);
                        ui.style_mut().spacing.item_spacing.y = 3.0;
                        let eff_idx = pending_index.or(selected_idx);
                        let has_sel = eff_idx.is_some();
                        // Inactive = the whole menu is simply gray.
                        // No animation, no striped overlay: solid gray
                        // buttons with light-gray text, clicks ignored.
                        // Selected = normal accent theme.
                        let accent_fill = shade(accent, 0.85);
                        let (fill, txt, err_txt) = if has_sel {
                            (
                                accent_fill,
                                best_text_on(accent_fill),
                                error_c_menu,
                            )
                        } else {
                            (
                                egui::Color32::from_rgb(0x5a, 0x5a, 0x60),
                                egui::Color32::from_rgb(0xc9, 0xc9, 0xcf),
                                egui::Color32::from_rgb(0xc9, 0xc9, 0xcf),
                            )
                        };
                        let col_button =
                            |ui: &mut egui::Ui, label: &str, color: egui::Color32| {
                                // Plain (not add_enabled) on purpose:
                                // egui's disabled state washes the fill
                                // out, which is how the striped overlay
                                // hack happened. Inertness is enforced
                                // in col_action! below instead.
                                ui.add(
                                    egui::Button::new(
                                        egui::RichText::new(label).color(color).size(12.0),
                                    )
                                    .fill(fill)
                                    .min_size(egui::vec2(col_w, self.phys(24.0)))
                                    .rounding(8.0),
                                )
                            };
                        macro_rules! col_action {
                            ($label:expr, $color:expr, $variant:ident) => {{
                                if col_button(ui, $label, $color).clicked() {
                                    if let Some(idx) = eff_idx {
                                        action = Some(InstanceAction::$variant(idx));
                                    }
                                }
                                ui.add_space(3.0);
                            }};
                        }
                        let launch_col_label = match eff_idx.and_then(|i| instances_snapshot.get(i)) {
                            Some(einst) => {
                                let eid = instance_id_for(&einst.game_version, &einst.loader);
                                match launches_snapshot.iter().find(|(lid, _, _)| *lid == eid) {
                                    Some((_, true, _)) => "Launched",
                                    Some(_) => "Launching",
                                    None => "Launch",
                                }
                            }
                            None => "Launch",
                        };
                        col_action!(launch_col_label, txt, Launch);
                        col_action!("Kill Game", txt, Kill);
                        col_action!("Edit Instance", txt, Edit);
                        col_action!("Instance Folder", txt, Folder);
                        col_action!("Logs Folder", txt, Logs);
                        col_action!("Mods Folder", txt, Mods);
                        col_action!("Screenshots Folder", txt, Screenshots);
                        col_action!("Export (.zip)", txt, Export);
                        col_action!("Copy Instance", txt, Copy);
                        col_action!("Update Instance", txt, Update);
                        col_action!("Create Shortcut", txt, Shortcut);
                        col_action!("Delete Instance", err_txt, Delete);
                    });
                });
            }
        }

        let (_, bg_resp) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), ui.available_height().max(0.0)),
            egui::Sense::click(),
        );
        if bg_resp.clicked() && !is_launching {
            deselect = true;
        }

        if open_create {
            self.open_create_dialog();
        }
        if let Some(act) = action {
            match act {
                InstanceAction::Launch(idx) => {
                    if let Some(inst) = self.settings.instances.get(idx).cloned() {
                        self.select_instance_idx(idx);
                        self.start_launch_named(inst.name.clone(), inst.game_version.clone(), inst.loader.clone());
                    }
                }
                InstanceAction::Kill(idx) => {
                    if let Some(inst) = self.settings.instances.get(idx).cloned() {
                        self.kill_running_game(&inst);
                    }
                }
                InstanceAction::Edit(idx) => {
                    self.select_instance_idx(idx);
                    self.open_edit_dialog(idx);
                }
                InstanceAction::Delete(idx) => self.delete_instance_at(idx),
                InstanceAction::Copy(idx) => self.copy_instance_at(idx),
                InstanceAction::Update(idx) => self.update_instance_at(idx),
                InstanceAction::Folder(idx) => {
                    if let Some(inst) = self.settings.instances.get(idx).cloned() {
                        let dir = self.instance_dir_for_inst(&inst);
                        open_dir_native(&dir);
                    }
                }
                InstanceAction::Logs(idx) => {
                    if let Some(inst) = self.settings.instances.get(idx).cloned() {
                        let dir = self.instance_dir_for_inst(&inst).join("logs");
                        open_dir_native(&dir);
                    }
                }
                InstanceAction::Mods(idx) => {
                    if let Some(inst) = self.settings.instances.get(idx).cloned() {
                        let dir = self.instance_dir_for_inst(&inst).join("mods");
                        open_dir_native(&dir);
                    }
                }
                InstanceAction::Screenshots(idx) => {
                    if let Some(inst) = self.settings.instances.get(idx).cloned() {
                        let dir =
                            self.instance_dir_for_inst(&inst).join("screenshots");
                        open_dir_native(&dir);
                    }
                }
                InstanceAction::MinecraftFolder => {
                    open_minecraft_folder_native();
                }
                InstanceAction::Export(idx) => self.export_instance_at(idx),
                InstanceAction::Shortcut(idx) => self.create_shortcut_at(idx),
            }
        } else if let Some(idx) = pending_index {
            self.select_instance_idx(idx);
        } else if deselect {
            self.instance_deselected = true;
            self.selected_instance_idx = None;
        }
    }

    fn ui_accounts(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        ui.add_space(10.0);
        ui.heading("Accounts");
        ui.add_space(10.0);

        // Sub-tabs at the top of Accounts: the offline account list
        // and the Ely.by placeholder.
        {
            let sub_accent = self.accent();
            let sub_bg = self.button_bg();
            ui.horizontal(|ui| {
                for (section, label) in [
                    (AccountsSection::Accounts, "Accounts"),
                    (AccountsSection::ElyBy, "Ely.by"),
                ] {
                    let active = self.accounts_section == section;
                    let fill = if active { shade(sub_accent, 0.85) } else { sub_bg };
                    let btn = egui::Button::new(
                        egui::RichText::new(label)
                            .color(best_text_on(fill))
                            .strong(),
                    )
                    .fill(fill)
                    .rounding(8.0)
                    .min_size(egui::vec2(0.0, 32.0));
                    if ui.add(btn).clicked() {
                        self.accounts_section = section;
                    }
                }
            });
        }
        ui.add_space(14.0);

        if self.accounts_section == AccountsSection::ElyBy {
            // Ely.by (skins/auth for skin-lovers) - not implemented
            // yet, just a placeholder so users see it's coming.
            let muted = self.text_muted();
            let fill = self.button_bg();
            egui::Frame::none()
                .fill(fill)
                .rounding(egui::Rounding::same(8.0))
                .inner_margin(egui::Margin::same(16.0))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(egui::RichText::new("Ely.by").size(20.0).strong());
                    ui.add_space(6.0);
                    ui.label(
                        egui::RichText::new(
                            "Soon, skinodrocher, soon. It will come when I get a star from you and figure out how to do it.",
                        )
                        .color(muted),
                    );
                    ui.add_space(6.0);
                    ui.label(
                        egui::RichText::new(
                            "Ely.by skins and accounts are not connected yet - this tab is a placeholder for now.",
                        )
                        .color(muted)
                        .size(12.0),
                    );
                });
            return;
        }

        let accent = self.accent();
        let bb = self.button_bg();
        let bb_text = best_text_on(bb);
        let muted = self.text_muted();
        let active_name = self.settings.username.trim().to_string();
        let accounts_snapshot = if self.settings.accounts.is_empty() {
            vec![active_name.clone()]
        } else {
            self.settings.accounts.clone()
        };

        let mut use_account: Option<String> = None;
        let mut remove_account: Option<String> = None;
        let mut add_clicked = false;
        let mut random_clicked = false;

        ui.label(egui::RichText::new("Saved accounts:").strong());
        ui.add_space(6.0);
        for acc in accounts_snapshot.iter() {
            let is_active = *acc == active_name;
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(if is_active { "●" } else { "○" })
                        .color(if is_active { accent } else { muted }),
                );
                if is_active {
                    ui.label(egui::RichText::new(acc.clone()).strong());
                    ui.label(egui::RichText::new("(active)").color(muted));
                } else {
                    ui.label(acc.clone());
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add(styled_button("Remove".to_string(), bb, bb_text))
                        .clicked()
                    {
                        remove_account = Some(acc.clone());
                    }
                    if !is_active
                        && ui
                            .add(styled_button("Use".to_string(), shade(accent, 0.85), best_text_on(shade(accent, 0.85))))
                            .clicked()
                    {
                        use_account = Some(acc.clone());
                    }
                });
            });
            ui.add_space(2.0);
        }

        ui.add_space(10.0);
        ui.separator();
        ui.add_space(10.0);
        ui.label("Add account:");
        let new_name_w = self.phys(240.0);
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.new_account_name)
                    .hint_text("Username")
                    .desired_width(new_name_w),
            );
            if ui.add(styled_button("Add".to_string(), shade(accent, 0.85), best_text_on(shade(accent, 0.85)))).clicked() {
                add_clicked = true;
            }
            // Random: faker-library candidates checked against the
            // Mojang API on a background thread (see
            // `start_name_generation` / `username_gen`). While the
            // search runs the button shows a spinner and is disabled.
            let random_label = if self.generating_name {
                "Searching…".to_string()
            } else {
                "Random".to_string()
            };
            let random_resp = ui.add_enabled(
                !self.generating_name,
                styled_button(random_label, bb, bb_text),
            );
            if random_resp.clicked()
            {
                random_clicked = true;
            }
            if self.generating_name {
                ui.spinner();
            }
        });
        if random_clicked {
            self.start_name_generation();
        }
        if self.generating_name {
            ui.label(
                egui::RichText::new("Checking candidates on Mojang…")
                    .color(muted)
                    .size(12.0),
            );
        }

        ui.add_space(14.0);
        let name = active_name.clone();
        if name.is_empty() {
            ui.label(
                egui::RichText::new("Username is empty - launches will use \"Player\".")
                    .color(self.error_color()),
            );
        } else {
            let uuid = uuid::Uuid::new_v3(
                &uuid::Uuid::NAMESPACE_DNS,
                format!("OfflinePlayer:{}", name).as_bytes(),
            );
            ui.label(format!("Offline UUID (active account): {uuid}"));
        }

        if let Some(acc) = use_account {
            self.settings.username = acc.clone();
            normalize_settings(&mut self.settings);
            self.persist();
            self.refresh_discord();
            self.launcher_log.push(format!("Account switched: {}", acc));
        }
        if let Some(acc) = remove_account {
            if self.settings.accounts.len() <= 1 {
                self.launcher_log.push("Cannot remove the last account".to_string());
            } else {
                self.settings.accounts.retain(|a| a != &acc);
                if active_name == acc {
                    self.settings.username = self
                        .settings
                        .accounts
                        .first()
                        .cloned()
                        .unwrap_or_else(|| "Player".to_string());
                }
                normalize_settings(&mut self.settings);
                self.persist();
                self.refresh_discord();
                self.launcher_log.push(format!("Account removed: {}", acc));
            }
        }
        if add_clicked {
            let candidate = self.new_account_name.trim().to_string();
            let valid = (3..=16).contains(&candidate.len())
                && candidate
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_');
            if !valid {
                self.launcher_log.push(
                    "Error: username must be 3-16 characters (A-Z, 0-9, _)".to_string(),
                );
            } else {
                if !self.settings.accounts.iter().any(|a| a == &candidate) {
                    self.settings.accounts.push(candidate.clone());
                }
                self.settings.username = candidate.clone();
                self.new_account_name.clear();
                normalize_settings(&mut self.settings);
                self.persist();
                self.refresh_discord();
                self.launcher_log.push(format!("Account added and active: {}", candidate));
            }
        }
        });
    }

    fn ui_console(&mut self, ui: &mut egui::Ui) {
        let button_bg = self.button_bg();
        let btn_text = best_text_on(button_bg);
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.heading("Console / Logs");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let label = if self.console_window_open {
                    "Close separate window"
                } else {
                    "Open in separate window"
                };
                if ui.add(styled_button(label.to_string(), button_bg, btn_text)).clicked() {
                    self.console_window_open = !self.console_window_open;
                }
            });
        });
        ui.add_space(10.0);
        self.ui_console_body(ui, false);
    }

    /// Console / Logs body shared by the tab and the separate
    /// window (same logs, same Launcher/Minecraft sub-tabs).
    /// `in_window` only picks a distinct scroll-area id so the
    /// two views keep independent scroll state.
    fn ui_console_body(&mut self, ui: &mut egui::Ui, in_window: bool) {
        let accent = self.accent();
        let button_bg = self.button_bg();
        let btn_text = best_text_on(button_bg);
        let main_text = self.text_main();
        let error_c = self.error_color();
        // Progress as a label line + full-width custom bar below it
        // (text inside the egui ProgressBar track got clipped).
        if self.launching || self.percent > 0 {
            ui.label(format!(
                "{}%  {}",
                self.display_percent.round() as u32,
                self.message
            ));
            ui.add_space(4.0);
            progress_bar(
                ui,
                self.display_percent / 100.0,
                accent,
                button_bg,
                ui.available_width(),
            );
            ui.add_space(4.0);
        }
        ui.add_space(8.0);
        // Two log streams, two tabs: the launcher's own lines and
        // Minecraft's stdout/stderr (kept strictly separate).
        let is_mc = self.console_tab == ConsoleTab::Minecraft;
        ui.horizontal(|ui| {
            for (tab, label, count) in [
                (
                    ConsoleTab::Launcher,
                    "Launcher Log",
                    self.launcher_log.len(),
                ),
                (
                    ConsoleTab::Minecraft,
                    "Minecraft Log",
                    self.minecraft_log.len(),
                ),
            ] {
                let active = self.console_tab == tab;
                let fill = if active { shade(accent, 0.85) } else { button_bg };
                let btn = egui::Button::new(
                    egui::RichText::new(format!("{} ({})", label, count))
                        .color(best_text_on(fill))
                        .strong(),
                )
                .fill(fill)
                .rounding(8.0)
                .min_size(egui::vec2(0.0, 32.0));
                if ui.add(btn).clicked() {
                    self.console_tab = tab;
                }
            }
        });
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui.add(styled_button("Copy Log".to_string(), button_bg, btn_text)).clicked() {
                let text = if is_mc {
                    self.minecraft_log.join("\n")
                } else {
                    self.launcher_log.join("\n")
                };
                ui.ctx().copy_text(text);
            }
            if ui.add(styled_button("Clear Log".to_string(), button_bg, btn_text)).clicked() {
                if is_mc {
                    self.minecraft_log.clear();
                } else {
                    self.launcher_log.clear();
                }
            }
        });
        ui.add_space(8.0);
        let active_log: &Vec<String> = if is_mc {
            &self.minecraft_log
        } else {
            &self.launcher_log
        };
        if active_log.is_empty() {
            ui.label(
                egui::RichText::new(if is_mc {
                    "No Minecraft output yet. Launch a game - everything it prints will appear here, separate from the launcher log."
                } else {
                    "No launcher log lines yet. Launch the game and progress/errors will appear here."
                })
                    .color(self.text_muted()),
            );
        }
        egui::ScrollArea::both()
            .id_salt(match (is_mc, in_window) {
                (true, true) => "console_minecraft_log_win",
                (true, false) => "console_minecraft_log",
                (false, true) => "console_launcher_log_win",
                (false, false) => "console_launcher_log",
            })
            .stick_to_bottom(true)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for line in active_log {
                    let is_error = line.starts_with("Error:");
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(line.clone()).color(if is_error {
                                error_c
                            } else {
                                main_text
                            }),
                        )
                        .wrap_mode(egui::TextWrapMode::Extend),
                    );
                }
            });
    }

    /// Console / Logs in its own OS window (same pattern as the
    /// Create Instance window): movable/resizable, live-updating
    /// while open, toggled from the Console tab button.
    fn ui_console_window(&mut self, ctx: &egui::Context) {
        if !self.console_window_open {
            return;
        }
        let mut close_requested = false;
        ctx.show_viewport_immediate(
            egui::ViewportId::from_hash_of("void_console_window"),
            egui::ViewportBuilder::default()
                .with_title("Console / Logs - Void Launcher")
                .with_inner_size([self.phys(760.0), self.phys(540.0)])
                .with_min_inner_size([self.phys(420.0), self.phys(300.0)])
                .with_resizable(true),
            |ctx, _class| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.add_space(10.0);
                    ui.heading("Console / Logs");
                    ui.add_space(10.0);
                    self.ui_console_body(ui, true);
                });
                if ctx.input(|i| i.viewport().close_requested()) {
                    close_requested = true;
                }
                ctx.request_repaint_after(Duration::from_millis(250));
            },
        );
        if close_requested {
            self.console_window_open = false;
        }
    }

    /// News tab (first tab, opens on launch): Void Launcher
    /// changelogs first, then official Minecraft news fetched in the
    /// background from Mojang's feeds, with newest-version cards
    /// from the version manifest as an offline-proof fallback.
    fn ui_news(&mut self, ui: &mut egui::Ui) {
        let accent = self.accent();
        let button_bg = self.button_bg();
        let muted = self.text_muted();
        let main_text = self.text_main();
        let mut refresh_clicked = false;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.add_space(10.0);
            ui.heading("News");
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new("Void Launcher changelogs and official Minecraft news.")
                    .color(muted),
            );
            ui.add_space(12.0);

            // Two sub-tabs: Launcher News opens first (default),
            // Minecraft News is the second one.
            ui.horizontal(|ui| {
                for (section, label) in [
                    (NewsSection::Launcher, "Launcher News"),
                    (NewsSection::Minecraft, "Minecraft News"),
                ] {
                    let active = self.news_section == section;
                    let fill = if active { shade(accent, 0.85) } else { button_bg };
                    let btn = egui::Button::new(
                        egui::RichText::new(label)
                            .color(best_text_on(fill))
                            .strong(),
                    )
                    .fill(fill)
                    .rounding(8.0)
                    .min_size(egui::vec2(0.0, 32.0));
                    if ui.add(btn).clicked() {
                        self.news_section = section;
                    }
                }
            });
            ui.add_space(16.0);

            if self.news_section == NewsSection::Launcher {
            // --- Void Launcher News (changelogs) ---
            ui.label(egui::RichText::new("Void Launcher News").size(20.0).strong());
            ui.add_space(8.0);
            for entry in VOID_NEWS {
                egui::Frame::none()
                    .fill(button_bg)
                    .rounding(egui::Rounding::same(8.0))
                    .inner_margin(egui::Margin::same(14.0))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal_wrapped(|ui| {
                            ui.label(egui::RichText::new(entry.title).strong());
                            if !entry.date.is_empty() {
                                ui.label(egui::RichText::new(entry.date).color(muted).size(12.0));
                            }
                        });
                        ui.add_space(4.0);
                        for line in entry.lines {
                            ui.label(egui::RichText::new(format!("• {}", line)).color(main_text));
                        }
                    });
                ui.add_space(10.0);
            }

            } else {
            // --- Minecraft News (live from Mojang) ---
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Minecraft News").size(20.0).strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if self.news_loading {
                        ui.spinner();
                        ui.label(egui::RichText::new("Loading...").color(muted));
                    } else if ui
                        .add(styled_button(
                            "Refresh".to_string(),
                            button_bg,
                            best_text_on(button_bg),
                        ))
                        .clicked()
                    {
                        refresh_clicked = true;
                    }
                });
            });
            ui.add_space(8.0);

            if self.news_loading && self.minecraft_news.is_empty() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(
                        egui::RichText::new("Loading Minecraft news from Mojang...")
                            .color(muted),
                    );
                });
                ui.add_space(8.0);
            }

            // Displayed entries: newest manifest versions first
            // (always available once the manifest loaded, even
            // offline), then the fetched feed entries.
            let mut entries: Vec<crate::news::MinecraftNewsEntry> = Vec::new();
            if !self.latest_release.is_empty() {
                // Slug pattern verified against minecraft.net:
                // "Minecraft Java Edition 1.21.4" ->
                // /en-us/article/minecraft-java-edition-1-21-4
                let release_slug = self.latest_release.replace('.', "-");
                entries.push(crate::news::MinecraftNewsEntry {
                    title: format!("Minecraft {} - latest release", self.latest_release),
                    text: "The newest stable Java Edition version in Mojang's version manifest. Create an instance with it from the Instances tab.".to_string(),
                    date: String::new(),
                    link: format!(
                        "https://www.minecraft.net/en-us/article/minecraft-java-edition-{}",
                        release_slug
                    ),
                    category: "Minecraft: Java Edition".to_string(),
                    image_url: String::new(),
                });
            }
            if !self.latest_snapshot.is_empty() {
                let snap_slug = if self.latest_snapshot.contains('w')
                    && !self.latest_snapshot.contains('.')
                {
                    format!("minecraft-snapshot-{}", self.latest_snapshot)
                } else {
                    // e.g. 1.22-pre1 -> minecraft-java-edition-1-22-pre-release-1
                    let transformed = self
                        .latest_snapshot
                        .replace("-pre", "-pre-release-")
                        .replace("-rc", "-release-candidate-")
                        .replace('.', "-");
                    format!("minecraft-java-edition-{}", transformed)
                };
                entries.push(crate::news::MinecraftNewsEntry {
                    title: format!("Minecraft {} - latest snapshot / pre-release", self.latest_snapshot),
                    text: "The newest unfinished Java Edition build in Mojang's version manifest - try what's coming next.".to_string(),
                    date: String::new(),
                    link: format!(
                        "https://www.minecraft.net/en-us/article/{}",
                        snap_slug
                    ),
                    category: "Minecraft: Java Edition".to_string(),
                    image_url: String::new(),
                });
            }
            for e in &self.minecraft_news {
                if !entries.iter().any(|x| x.title == e.title) {
                    entries.push(e.clone());
                }
            }

            // Illustrations: only the first posts get artwork (the
            // feeds list hundreds of entries; downloading every
            // banner up front would be silly). Missing ones are
            // fetched in the background, a few at a time.
            let img_urls: Vec<String> = entries
                .iter()
                .take(30)
                .map(|e| e.image_url.clone())
                .collect();
            self.request_news_images(&img_urls);

            if entries.is_empty() {
                if !self.news_loading {
                    if !self.news_error.is_empty() {
                        ui.label(
                            egui::RichText::new(format!(
                                "Could not load Minecraft news ({})",
                                self.news_error
                            ))
                            .color(self.error_color()),
                        );
                    }
                    ui.label(
                        egui::RichText::new(
                            "No Minecraft news yet - press Refresh (needs internet), newest versions will appear here once the version list loads.",
                        )
                        .color(muted),
                    );
                }
            } else {
                if !self.news_error.is_empty() && self.minecraft_news.is_empty() {
                    ui.label(
                        egui::RichText::new(format!(
                            "Live Minecraft news unavailable ({}), showing the newest versions from the manifest.",
                            self.news_error
                        ))
                        .color(muted)
                        .size(12.0),
                    );
                    ui.add_space(6.0);
                }
                for (entry_idx, entry) in entries.iter().enumerate() {
                    // Illustration state resolved before the card
                    // closure (texture id/size are Copy, no borrow
                    // of self needed while painting).
                    let show_artwork =
                        entry_idx < 30 && !entry.image_url.trim().is_empty();
                    let artwork_tex = if show_artwork {
                        self.news_textures.get(&entry.image_url).map(|t| {
                            (
                                t.id(),
                                egui::vec2(t.size()[0] as f32, t.size()[1] as f32),
                            )
                        })
                    } else {
                        None
                    };
                    let artwork_failed = show_artwork
                        && artwork_tex.is_none()
                        && self.news_images_failed.contains(&entry.image_url);
                    egui::Frame::none()
                        .fill(button_bg)
                        .rounding(egui::Rounding::same(8.0))
                        .inner_margin(egui::Margin::same(14.0))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            if let Some((tex_id, tex_size)) = artwork_tex {
                                let w = ui.available_width().max(120.0);
                                ui.add(
                                    egui::Image::new((tex_id, tex_size))
                                        .max_width(w)
                                        .max_height(200.0)
                                        .rounding(egui::Rounding::same(6.0)),
                                );
                                ui.add_space(8.0);
                            } else if show_artwork && !artwork_failed {
                                ui.horizontal(|ui| {
                                    ui.spinner();
                                    ui.label(
                                        egui::RichText::new("Loading image…")
                                            .color(muted)
                                            .size(12.0),
                                    );
                                });
                                ui.add_space(8.0);
                            }
                            ui.label(egui::RichText::new(entry.title.clone()).strong());
                            let mut meta = entry.category.clone();
                            if !entry.date.is_empty() {
                                meta = format!("{} · {}", meta, entry.date);
                            }
                            if !meta.is_empty() {
                                ui.label(
                                    egui::RichText::new(meta).color(muted).size(12.0),
                                );
                            }
                            if !entry.text.trim().is_empty() {
                                ui.add_space(4.0);
                                ui.label(
                                    egui::RichText::new(entry.text.clone())
                                        .color(main_text),
                                );
                            }
                            // Every post gets a button that opens
                            // the full news post on minecraft.net.
                            if !entry.link.trim().is_empty() {
                                ui.add_space(8.0);
                                let fill = shade(accent, 0.85);
                                if ui
                                    .add(styled_button(
                                        "Open post ↗".to_string(),
                                        fill,
                                        best_text_on(fill),
                                    ))
                                    .clicked()
                                {
                                    ui.ctx().open_url(egui::OpenUrl::new_tab(
                                        entry.link.clone(),
                                    ));
                                }
                            }
                        });
                    ui.add_space(10.0);
                }
            }

            ui.add_space(6.0);
            ui.label(
                egui::RichText::new(
                    "Minecraft news sources: launchercontent.mojang.com (Mojang launcher content, Java patch notes) and the minecraft.net RSS feed - loaded in the background at launcher start.",
                )
                .color(muted)
                .size(11.0),
            );
            ui.add_space(10.0);
            } // Minecraft News sub-tab
        });
        if refresh_clicked {
            self.start_news_fetch();
        }
    }

    fn ui_about(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        let accent = self.accent();
        let button_bg = self.button_bg();
        let muted = self.text_muted();
        ui.add_space(10.0);
        ui.heading(egui::RichText::new("Void Launcher").size(28.0).strong());
        ui.add_space(8.0);

        ui.label("Void Launcher downloads and runs Minecraft with the right Java version for every game build - from the oldest rd/classic releases to the newest snapshots - and manages modded instances without the bloat of a giant launcher.");
        ui.add_space(16.0);

        // Changelogs moved to the News tab (first tab, opens on
        // launch) together with live Minecraft news.
        ui.label(egui::RichText::new("What's New").size(18.0).strong());
        ui.add_space(6.0);
        ui.label(
            egui::RichText::new("See the News tab for Void Launcher changelogs and Minecraft news.")
                .color(muted),
        );
        ui.add_space(16.0);
        ui.separator();
        ui.add_space(10.0);

        ui.label(egui::RichText::new("Author").size(16.0).strong());
        ui.label("Made by xrinbobra888, built with Rust and egui. If Void Launcher works for you, a star on GitHub costs nothing and means everything.");
        ui.add_space(14.0);

        ui.label(egui::RichText::new("Contributors").size(16.0).strong());
        ui.label("• xrinbobra888 — creator and maintainer");
        ui.label("• ne0nz");
        ui.add_space(14.0);

        ui.label(egui::RichText::new("System").size(16.0).strong());
        {
            let os_name = match std::env::consts::OS {
                "windows" => "Windows",
                "macos" => "macOS",
                "linux" => "Linux",
                other => other,
            };
            let arch = match std::env::consts::ARCH {
                "x86_64" => "x86_64",
                "aarch64" => "ARM64",
                other => other,
            };
            let profile = if cfg!(debug_assertions) { "debug" } else { "release" };
            ui.label(
                egui::RichText::new(format!("OS: {} ({})", os_name, arch)).color(muted),
            );
            ui.label(
                egui::RichText::new(format!(
                    "Build: Void Launcher v{} · {} build",
                    env!("CARGO_PKG_VERSION"),
                    profile
                ))
                .color(muted),
            );
            ui.label(
                egui::RichText::new(format!(
                    "Package: {} v{}",
                    env!("CARGO_PKG_NAME"),
                    env!("CARGO_PKG_VERSION")
                ))
                .color(muted)
                .size(12.0),
            );
        }
        ui.add_space(14.0);

        ui.label(egui::RichText::new("More from the author: Void Browser").size(16.0).strong());
        ui.add_space(6.0);
        ui.label(
            egui::RichText::new("Check out Void Browser on GitHub - another project by the author:")
                .color(muted),
        );
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let fill = shade(accent, 0.85);
            if ui
                .add(styled_button("Void Browser on GitHub".to_string(), fill, best_text_on(fill)))
                .clicked()
            {
                ui.ctx().open_url(egui::OpenUrl::new_tab("https://github.com/xrinbobra888/Void-Browser"));
            }
            let _ = button_bg;
        });
        ui.add_space(4.0);
        ui.hyperlink("https://github.com/xrinbobra888/Void-Browser");

        ui.add_space(20.0);
        ui.separator();
        ui.add_space(8.0);
        ui.label(
            egui::RichText::new(format!(
                "Instances: {}  ·  Minecraft folder: {}",
                self.settings.instances.len(),
                get_dir(MINECRAFT_DIR).display()
            ))
            .color(muted)
            .size(12.0),
        );
        ui.label(
            egui::RichText::new("Minecraft is a trademark of Mojang AB. This is an unofficial launcher, not affiliated with Mojang or Microsoft.")
                .color(muted)
                .size(11.0),
        );
        });
    }

    fn ui_settings(&mut self, ui: &mut egui::Ui) {
        let accent = self.accent();
        ui.add_space(10.0);
        ui.heading("Launcher Settings");
        ui.add_space(14.0);

        // Sub-navigation like the web UI (General / Performance /
        // Appearance), with an animated underline on the active section.
        ui.horizontal(|ui| {
            for (section, label) in [
                (SettingsSection::General, "General"),
                (SettingsSection::Performance, "Performance"),
                (SettingsSection::Appearance, "Appearance"),
            ] {
                let active = self.section == section;
                // Transparent button (not selectable_label): selectable
                // paints the accent as the selected background, which made
                // accent-colored text invisible (gray block in the tab).
                let resp = ui.add(
                    egui::Button::new(egui::RichText::new(label).color(if active {
                        accent
                    } else {
                        self.text_muted()
                    }))
                    .fill(egui::Color32::TRANSPARENT)
                    .stroke(egui::Stroke::NONE),
                );
                let t = ui.ctx().animate_bool(egui::Id::new(("sec", label)), active);
                if t > 0.01 {
                    let rect = resp.rect;
                    let bar = egui::Rect::from_min_size(
                        egui::Pos2::new(rect.min.x, rect.max.y + 2.0),
                        egui::vec2(rect.width() * t, 2.0),
                    );
                    ui.painter().rect_filled(bar, 1.0, accent);
                }
                if resp.clicked() {
                    self.section = section;
                    self.page_changed_at = Instant::now();
                }
                ui.add_space(10.0);
            }
        });
        ui.add_space(6.0);
        ui.separator();
        ui.add_space(10.0);

        let settings_body_h = (ui.available_height() - 118.0).max(140.0);
        egui::ScrollArea::vertical().id_salt("settings_body").max_height(settings_body_h).auto_shrink([false, false]).show(ui, |ui| {
        match self.section {
            SettingsSection::General => {
                // Player username lives only in the Accounts tab now
                // (no duplicate field here).
                ui.label("Java Executable Path:");
                if ui
                    .add(egui::TextEdit::singleline(&mut self.settings.java_path).hint_text("Java executable path").desired_width(380.0))
                    .changed()
                {
                    self.persist();
                }
                ui.label("Managed runtimes for the selected version are downloaded automatically.");

                ui.add_space(16.0);
                ui.label("Minecraft Folder:");
                ui.horizontal_wrapped(|ui| {
                    let bb = self.button_bg();
                    let bb_text = best_text_on(bb);
                    if ui
                        .add(
                            egui::TextEdit::singleline(&mut self.settings.minecraft_dir)
                                .hint_text("Minecraft folder")
                                .desired_width(360.0),
                        )
                        .changed()
                    {
                        self.apply_minecraft_dir_override();
                        self.persist();
                    }
                    if ui.add(styled_button("Choose Folder...".to_string(), bb, bb_text)).clicked() {
                        if let Some(path) = rfd::FileDialog::new()
                            .set_title("Choose Minecraft folder (.minecraft)")
                            .pick_folder()
                        {
                            self.settings.minecraft_dir =
                                path.to_string_lossy().to_string();
                            self.apply_minecraft_dir_override();
                            self.persist();
                            self.launcher_log.push(format!(
                                "Minecraft folder: {}",
                                get_dir(MINECRAFT_DIR).display()
                            ));
                            // New folder = new installs to find.
                            self.scan_minecraft_instances();
                        }
                    }
                    if ui.add(styled_button("Clear".to_string(), bb, bb_text)).clicked() {
                        self.settings.minecraft_dir.clear();
                        self.apply_minecraft_dir_override();
                        self.persist();
                        self.scan_minecraft_instances();
                    }
                });
                ui.label(
                    egui::RichText::new(format!(
                        "Current folder: {} - can be on any disk, takes effect immediately.",
                        get_dir(MINECRAFT_DIR).display()
                    ))
                    .color(self.text_muted())
                    .size(12.0),
                );

                ui.add_space(16.0);
                // Discord Rich Presence is currently UNAVAILABLE:
                // everything below is greyed out and impossible to
                // toggle, so users can see a new version is coming.
                // When it lands, it will work fully automatically
                // (no Client ID fields, no Apply buttons).
                {
                    let grey = self.text_muted();
                    ui.label(
                        egui::RichText::new("Discord Rich Presence").color(grey),
                    );
                    ui.add_enabled(
                        false,
                        egui::Checkbox::new(
                            &mut self.settings.discord_rpc,
                            egui::RichText::new(
                                "Show Void Launcher / Minecraft status in Discord",
                            )
                            .color(grey),
                        ),
                    );
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new("Client ID:").color(grey));
                        ui.add_enabled(
                            false,
                            egui::TextEdit::singleline(
                                &mut self.settings.discord_client_id,
                            )
                            .hint_text("Coming soon")
                            .desired_width(260.0),
                        );
                    });
                }
            }
            SettingsSection::Performance => {
                ui.label("Allocated RAM (in MB):");
                // Slider gets its own row (full available width), the
                // numeric field sits below - they no longer fight for
                // half-widths and clip each other.
                let before = self.settings.ram_mb;
                let btn_bg = self.button_bg();
                let muted_c = self.text_muted();
                let resp = ram_slider(ui, &mut self.settings.ram_mb, &mut self.slider_thumb, accent, btn_bg, muted_c);
                if self.settings.ram_mb != before {
                    normalize_settings(&mut self.settings);
                    self.persist();
                }
                let _ = resp;
                ui.horizontal(|ui| {
                    ui.label("Exact MB:");
                    if ui
                        .add(
                            egui::DragValue::new(&mut self.settings.ram_mb)
                                .range(512..=65536)
                                .speed(64.0)
                                .suffix(" MB"),
                        )
                        .changed()
                    {
                        if self.settings.ram_mb % 512 != 0 {
                            self.settings.ram_mb = (self.settings.ram_mb / 512 * 512).max(512);
                        }
                        normalize_settings(&mut self.settings);
                        self.persist();
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    ui.label("Quick RAM:");
                    let bb = self.button_bg();
                    for mb in [2048u32, 4096, 6144, 8192, 12288, 16384] {
                        if ui
                            .add(styled_button(format!("{} GB", mb / 1024), bb, best_text_on(bb)))
                            .clicked()
                        {
                            self.settings.ram_mb = mb;
                            normalize_settings(&mut self.settings);
                            self.persist();
                        }
                    }
                });
                ui.add_space(14.0);
                ui.label("Garbage Collector (GC):");
                egui::ComboBox::from_id_salt("gc")
                    .selected_text(match self.settings.gc_type.as_str() {
                        "ZGC" => "ZGC (Low Latency)",
                        "Parallel" => "Parallel GC",
                        _ => "G1GC (Default / Recommended)",
                    })
                    .width(380.0)
                    .show_ui(ui, |ui| {
                        for (value, label) in [
                            ("G1GC", "G1GC (Default / Recommended)"),
                            ("ZGC", "ZGC (Low Latency)"),
                            ("Parallel", "Parallel GC"),
                        ] {
                            if ui
                                .selectable_label(self.settings.gc_type == value, label)
                                .clicked()
                            {
                                self.settings.gc_type = value.to_string();
                                self.persist();
                            }
                        }
                    });
            }
            SettingsSection::Appearance => {
                ui.label("Theme Mode:");
                ui.horizontal(|ui| {
                    let bb = self.button_bg();
                    for (mode, label) in [("dark", "Dark"), ("light", "Light")] {
                        let active = self.settings.theme_mode == mode;
                        let fill = if active { shade(accent, 0.85) } else { bb };
                        if ui.add(styled_button(label.to_string(), fill, best_text_on(fill))).clicked() {
                            let preset = if mode == "light" {
                                PRESETS.iter().find(|p| p.name == "Fluent Light").unwrap()
                            } else {
                                PRESETS.iter().find(|p| p.name == "Void Dark").unwrap()
                            };
                            self.apply_preset(preset);
                        }
                    }
                });
                ui.add_space(10.0);
                ui.label("Icon Pack:");
                ui.horizontal_wrapped(|ui| {
                    let bb = self.button_bg();
                    for (pack, label) in [("cube", "Cube"), ("blocks", "Blocks"), ("diamond", "Diamond"), ("letters", "Letters"), ("void", "Void")] {
                        let active = self.settings.icon_pack == pack;
                        let fill = if active { shade(accent, 0.85) } else { bb };
                        if ui.add(styled_button(label.to_string(), fill, best_text_on(fill))).clicked() {
                            self.settings.icon_pack = pack.to_string();
                            self.persist();
                        }
                    }
                });
                ui.add_space(10.0);
                ui.label("Theme Presets:");
                ui.horizontal_wrapped(|ui| {
                    let bb = self.button_bg();
                    for preset in PRESETS {
                        // Preset accent as text, darkened on light buttons
                        // so it stays readable on any theme.
                        let accent_text = if is_light(bb) {
                            shade(parse_hex(preset.accent), 0.65)
                        } else {
                            parse_hex(preset.accent)
                        };
                        let btn = egui::Button::new(
                            egui::RichText::new(preset.name).color(accent_text),
                        )
                        .fill(bb)
                        .rounding(egui::Rounding::same(8.0))
                        .min_size(egui::vec2(0.0, 32.0));
                        if ui.add(btn).clicked()
                        {
                            self.apply_preset(preset);
                        }
                    }
                });
                ui.add_space(10.0);

                if color_hex_row(ui, "Accent Color (text / highlights):", &mut self.settings.accent_color) {
                    self.persist();
                }
                ui.add_space(8.0);
                if color_hex_row(ui, "Buttons Color:", &mut self.settings.button_color) {
                    self.persist();
                }
                ui.add_space(8.0);
                if color_hex_row(ui, "Background Color:", &mut self.settings.bg_color) {
                    self.settings.theme_mode = if is_light(parse_hex(&self.settings.bg_color)) { "light" } else { "dark" }.to_string();
                    self.persist();
                }
                ui.add_space(8.0);
                if color_hex_row(ui, "Sidebar Color:", &mut self.settings.sidebar_color) {
                    self.persist();
                }

                ui.add_space(14.0);
                ui.label("Background Image:");
                ui.horizontal_wrapped(|ui| {
                    let bb = self.button_bg();
                    let bb_text = best_text_on(bb);
                    ui.add(
                        egui::TextEdit::singleline(&mut self.settings.bg_image)
                            .hint_text("Background image")
                            .desired_width(340.0),
                    );
                    if ui.add(styled_button("Apply".to_string(), bb, bb_text)).clicked() {
                        self.persist();
                        self.start_bg_load();
                    }
                    if ui.add(styled_button("Choose File...".to_string(), bb, bb_text)).clicked() {
                        if let Some(path) = rfd::FileDialog::new()
                            .set_title("Choose background image")
                            .add_filter("Images", &["png", "jpg", "jpeg", "gif", "webp", "bmp"])
                            .pick_file()
                        {
                            self.settings.bg_image = path.to_string_lossy().to_string();
                            self.persist();
                            self.start_bg_load();
                        }
                    }
                    if ui.add(styled_button("Clear".to_string(), bb, bb_text)).clicked() {
                        self.settings.bg_image.clear();
                        self.bg_texture = None;
                        self.bg_status.clear();
                        self.persist();
                    }
                });
                if self.bg_rx.is_some() {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(&self.bg_status);
                    });
                } else if !self.bg_status.is_empty() {
                    ui.label(&self.bg_status);
                }
                ui.add_space(10.0);
                ui.label(format!("Background Darken: {}%", self.settings.bg_dim));
                let mut dim_changed = false;
                if ui
                    .add(
                        egui::Slider::new(&mut self.settings.bg_dim, 0..=90)
                            .show_value(false),
                    )
                    .changed()
                {
                    dim_changed = true;
                }
                if dim_changed {
                    self.persist();
                }

                // UI Scale: the slider edits a draft only. The real scale
                // (and the layout widths derived from it) changes when
                // the drag ends or a preset chip is clicked - applying it
                // live rescaled the slider under the cursor every frame
                // and the whole window went to chaos.
                ui.add_space(10.0);
                ui.label(format!(
                    "UI Scale: {}% (applied {})",
                    self.ui_scale_draft, self.applied_scale_percent
                ));
                let scale_resp = ui.add(
                    egui::Slider::new(&mut self.ui_scale_draft, 80..=140)
                        .step_by(5.0)
                        .show_value(false),
                );
                let mut apply_scale: Option<u32> = None;
                if scale_resp.drag_stopped() {
                    apply_scale = Some(self.ui_scale_draft);
                }
                ui.horizontal_wrapped(|ui| {
                    let bb = self.button_bg();
                    for pct in [90u32, 100, 110, 120, 130, 140] {
                        let fill = if pct == self.applied_scale_percent {
                            shade(accent, 0.85)
                        } else {
                            bb
                        };
                        if ui
                            .add(styled_button(format!("{}%", pct), fill, best_text_on(fill)))
                            .clicked()
                        {
                            apply_scale = Some(pct);
                        }
                    }
                });
                if let Some(pct) = apply_scale {
                    self.apply_ui_scale(pct);
                }
            }
        }
        });

        ui.add_space(18.0);
        ui.horizontal(|ui| {
            let fill = shade(accent, 0.85);
            if ui.add(styled_button("Save Settings".to_string(), fill, best_text_on(fill))).clicked() {
                normalize_settings(&mut self.settings);
                self.persist();
                self.saved_flash_at = Some(Instant::now());
            }
            let bb2 = self.button_bg();
            if ui.add(styled_button("Open Program Folder".to_string(), bb2, best_text_on(bb2))).clicked() {
                open_dir_native(&program_folder());
            }
            if ui.add(styled_button("Open Config File".to_string(), bb2, best_text_on(bb2))).clicked() {
                open_config_native();
            }
            if let Some(at) = self.saved_flash_at {
                if at.elapsed() < Duration::from_secs(2) {
                    ui.label(egui::RichText::new("Settings saved successfully!").color(accent));
                    ui.ctx().request_repaint_after(Duration::from_millis(200));
                } else {
                    self.saved_flash_at = None;
                }
            }
        });

        ui.add_space(10.0);
        ui.label(format!("Minecraft folder: {}", get_dir(MINECRAFT_DIR).display()));
        ui.label(egui::RichText::new(format!("Program folder: {}", program_folder().display())).size(12.0).color(self.text_muted()));
        ui.label(egui::RichText::new(format!("Config file: {}", crate::settings::get_settings_path().display())).size(12.0).color(self.text_muted()));
        let _: PathBuf = get_dir(MINECRAFT_DIR);
    }
}

/// Embedded program icon (icons/icon.png), shown in the title bar /
/// taskbar for the native window.
fn load_app_icon() -> Option<egui::IconData> {
    let img = image::load_from_memory(include_bytes!("../icons/icon.png")).ok()?;
    let img = img.to_rgba8();
    let (width, height) = img.dimensions();
    Some(egui::IconData {
        rgba: img.into_raw(),
        width,
        height,
    })
}

pub fn run_native(launch_instance: Option<String>) {
    // Opens as the small centered splash window; grows to
    // MAIN_WIN_SIZE in `promote_main_window` once boot finishes.
    // Borderless splash rectangle (like Blender/Roblox Studio
    // splash screens); decorations come back in
    // `promote_main_window` together with the main window size.
    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size(SPLASH_WIN_SIZE)
        .with_min_inner_size([340.0, 300.0])
        .with_decorations(false)
        .with_title("Void Launcher");
    if let Some(icon) = load_app_icon() {
        viewport = viewport.with_icon(std::sync::Arc::new(icon));
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    let _ = eframe::run_native(
        "Void Launcher",
        options,
        Box::new(move |cc| {
            apply_style(
                &cc.egui_ctx,
                egui::Color32::from_rgb(0x00, 0xb3, 0x7e),
                egui::Color32::from_rgb(0x20, 0x20, 0x24),
                egui::Color32::from_rgb(0x12, 0x12, 0x14),
                egui::Color32::from_rgb(0x1a, 0x1a, 0x1e),
                false,
            );
            let mut app = LauncherApp::new(load_settings());
            app.launch_on_start = launch_instance;
            Ok(Box::new(app))
        }),
    );
}

#[cfg(test)]
mod version_kind_tests {
    use super::*;

    #[test]
    fn manifest_type_drives_the_category() {
        // Authoritative mapping from real manifest entries.
        assert_eq!(kind_from_manifest_type("26.4", "release"), VersionKind::Release);
        assert_eq!(kind_from_manifest_type("1.21.1", "release"), VersionKind::Release);
        assert_eq!(kind_from_manifest_type("26.4-snapshot-10", "snapshot"), VersionKind::Snapshot);
        assert_eq!(kind_from_manifest_type("25w03a", "snapshot"), VersionKind::Snapshot);
        assert_eq!(kind_from_manifest_type("26.4-pre-3", "snapshot"), VersionKind::PreRelease);
        assert_eq!(kind_from_manifest_type("26.4.1-rc-2", "snapshot"), VersionKind::PreRelease);
        assert_eq!(kind_from_manifest_type("1.21.1-pre1", "snapshot"), VersionKind::PreRelease);
        assert_eq!(kind_from_manifest_type("b1.7.3", "old_beta"), VersionKind::Old);
        assert_eq!(kind_from_manifest_type("a1.2.6", "old_alpha"), VersionKind::Old);
        assert_eq!(kind_from_manifest_type("inf-20100618", "old_alpha"), VersionKind::Old);
        assert_eq!(kind_from_manifest_type("rd-132211", "old_alpha"), VersionKind::Classic);
        assert_eq!(kind_from_manifest_type("c0.30_01c", "old_alpha"), VersionKind::Classic);
    }

    #[test]
    fn heuristic_fallback_covers_new_id_schemes() {
        // The 26.x ids that used to leak into "Releases".
        assert_eq!(version_kind("26.4-snapshot-10"), VersionKind::Snapshot);
        assert_eq!(version_kind("26.4"), VersionKind::Release);
        assert_eq!(version_kind("26.4-pre-1"), VersionKind::PreRelease);
        assert_eq!(version_kind("inf-20100618"), VersionKind::Old);
        assert_eq!(version_kind("24w33a"), VersionKind::Snapshot);
    }
}

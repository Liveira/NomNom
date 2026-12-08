//! The context-aware radial tool wheel: one global shortcut (`Alt+Q` by default) opens a two-ring
//! wheel centered on the mouse pointer. All 16 quick tools are always visible in fixed slots for
//! muscle memory, while tools that match the detected foreground context (selected text, selected
//! files, media links, tracking links, JSON/colors, clipboard image, pinned window, or an active
//! recording) are highlighted and run directly on that captured context.

use crate::i18n::{lang_of, tr};
use crate::state::AppState;
use crate::toast::{self, Toast};
use crate::windows::shared_webview_args;
use nomnom_core::links;
use nomnom_core::settings::Shortcuts;
use nomnom_downloads::url_check;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::{
    AppHandle, Emitter, Manager, PhysicalPosition, WebviewUrl, WebviewWindow, WebviewWindowBuilder,
    WindowEvent,
};
use tauri_plugin_clipboard_manager::ClipboardExt;

const LABEL: &str = "wheel";
/// Logical window size (fits the 2-ring wheel + bottom quick bar with breathing room for shadows).
const WIDTH: f64 = 610.0;
const HEIGHT: f64 = 656.0;
/// Logical Y coordinate of the wheel center inside the window (shifted slightly up to make room
/// for the bottom bar so the cursor starts dead-center in the hub).
const CENTER_Y: f64 = 294.0;
/// Ignore focus loss right after opening while Windows finishes handing focus to the webview.
const BLUR_GRACE: Duration = Duration::from_millis(420);

/// Raw snapshot captured right before opening the wheel.
#[derive(Debug, Clone, Default)]
pub struct RawContext {
    pub source_hwnd: isize,
    pub app_title: String,
    pub app_exe: String,
    pub is_topmost: bool,
    pub is_shell: bool,
    pub is_desktop: bool,
    pub is_terminal: bool,
    pub is_file_manager: bool,
    pub is_browser: bool,
    pub is_editor: bool,
    pub selected_text: Option<String>,
    pub selected_files: Vec<String>,
    pub clipboard_text: Option<String>,
    pub clipboard_files: Vec<String>,
    pub clipboard_has_image: bool,
    pub recording_active: bool,
}

/// What kind of situation the wheel detected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextKind {
    Recording,
    ArchiveFiles,
    SelectedFiles,
    SelectedFolders,
    MediaUrl,
    TrackingUrl,
    WebUrl,
    JsonText,
    ColorText,
    SelectedText,
    ClipboardImage,
    ClipboardFiles,
    ClipboardText,
    PinnedWindow,
    Window,
    Idle,
}

/// Summary displayed in the wheel's center hub and bottom pill.
#[derive(Debug, Clone, Serialize)]
pub struct ContextSummary {
    pub kind: ContextKind,
    /// Short English label (translated by the frontend catalog).
    pub label: String,
    /// Raw snippet / file name / site / app name (shown verbatim).
    pub detail: String,
    /// Friendly name of the foreground app, when known.
    pub app_name: String,
    /// Number of highlighted suggestions.
    pub highlighted_count: usize,
}

/// One fixed slot on the two-ring wheel.
#[derive(Debug, Clone, Serialize)]
pub struct WheelItem {
    pub id: &'static str,
    /// "inner" (6 core slots) or "outer" (10 contextual/power slots).
    pub ring: &'static str,
    pub label: String,
    pub description: String,
    pub icon: &'static str,
    pub shortcut: String,
    pub highlighted: bool,
    /// 0 = normal, 1 = soft match, 2 = strong contextual match, 3 = urgent/primary match.
    pub priority: u8,
    /// Short contextual hint shown when hovering or as a subtle badge (e.g. "Selected text").
    pub reason: Option<String>,
    /// True for urgent active states (like stopping an active recording).
    pub urgent: bool,
}

/// Complete payload sent to `WheelPanel.svelte`.
#[derive(Debug, Clone, Serialize)]
pub struct WheelPayload {
    pub summary: ContextSummary,
    pub items: Vec<WheelItem>,
    pub launcher_shortcut: String,
    pub wheel_shortcut: String,
    pub open_app_shortcut: String,
    pub is_windows: bool,
}

/// Contextual handoff stored when the wheel opens an in-app page (ZIP, QR, Text Toolbox)
/// so the page pre-fills itself immediately on mount or on `wheel://handoff`.
#[derive(Debug, Clone, Serialize)]
pub struct WheelHandoff {
    pub target: String,
    pub mode: Option<String>,
    pub text: Option<String>,
    pub paths: Vec<String>,
}

struct ActiveSession {
    raw: RawContext,
    payload: WheelPayload,
    shown_at: Option<Instant>,
}

static SESSION: Mutex<Option<ActiveSession>> = Mutex::new(None);
static HANDOFF: Mutex<Option<WheelHandoff>> = Mutex::new(None);
static OPENING: AtomicBool = AtomicBool::new(false);

// ---- text & file classification (pure, cross-platform, unit-tested) --------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct TextAnalysis {
    is_url: bool,
    media_site: Option<String>,
    has_tracking: bool,
    is_json: bool,
    is_color: bool,
    is_base64: bool,
    is_url_encoded: bool,
    is_timestamp: bool,
    char_count: usize,
    /// Suggested Text Toolbox tab, if one clearly matches.
    toolbox_tab: &'static str,
}

fn looks_like_hex_or_rgb_color(trimmed: &str) -> bool {
    if let Some(hex) = trimmed.strip_prefix('#') {
        return matches!(hex.len(), 3 | 4 | 6 | 8) && hex.chars().all(|c| c.is_ascii_hexdigit());
    }
    let lower = trimmed.to_ascii_lowercase();
    (lower.starts_with("rgb(") || lower.starts_with("rgba(") || lower.starts_with("hsl("))
        && lower.ends_with(')')
        && trimmed.len() <= 48
}

fn looks_like_json(trimmed: &str) -> bool {
    if trimmed.len() < 2 || trimmed.len() > 200_000 {
        return false;
    }
    let starts_container = (trimmed.starts_with('{') && trimmed.ends_with('}'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']'));
    starts_container && serde_json::from_str::<serde_json::Value>(trimmed).is_ok()
}

fn looks_like_base64(trimmed: &str) -> bool {
    if trimmed.len() < 16 || trimmed.len() > 4096 || !trimmed.len().is_multiple_of(4) {
        return false;
    }
    if trimmed.contains(char::is_whitespace) {
        return false;
    }
    let valid_chars = trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'-' | b'_'));
    // Avoid flagging plain English/camelCase words: require padding or mixed char classes.
    let has_digit = trimmed.bytes().any(|b| b.is_ascii_digit());
    let has_upper = trimmed.bytes().any(|b| b.is_ascii_uppercase());
    let has_lower = trimmed.bytes().any(|b| b.is_ascii_lowercase());
    let has_pad_or_sym = trimmed.ends_with('=') || trimmed.contains('+') || trimmed.contains('/');
    valid_chars && (has_pad_or_sym || (has_digit && has_upper && has_lower))
}

fn looks_like_timestamp(trimmed: &str) -> bool {
    if (trimmed.len() == 10 || trimmed.len() == 13) && trimmed.bytes().all(|b| b.is_ascii_digit()) {
        if let Ok(n) = trimmed.parse::<u64>() {
            // Reasonable Unix timestamps between 2001 and 2100.
            return (1_000_000_000..=4_102_444_800).contains(&n)
                || (1_000_000_000_000..=4_102_444_800_000).contains(&n);
        }
    }
    false
}

fn looks_like_url_encoded(trimmed: &str) -> bool {
    if trimmed.len() < 6 || trimmed.len() > 4096 || trimmed.contains('\n') {
        return false;
    }
    let bytes = trimmed.as_bytes();
    let mut hits = 0usize;
    let mut i = 0;
    while i + 2 < bytes.len() {
        if bytes[i] == b'%' && bytes[i + 1].is_ascii_hexdigit() && bytes[i + 2].is_ascii_hexdigit()
        {
            hits += 1;
            i += 3;
        } else {
            i += 1;
        }
    }
    hits >= 2
}

fn analyze_text(text: &str) -> TextAnalysis {
    let trimmed = text.trim();
    let char_count = trimmed.chars().count();
    let validated_url = url_check::validate_url(trimmed).ok();
    let is_url = validated_url.is_some();
    let media_site = if let Ok(url) = url_check::check_clipboard(trimmed) {
        // Treat known media sites and direct media links as downloadable media.
        let site = url_check::site_label(&url);
        let host = url.host_str().unwrap_or("").to_ascii_lowercase();
        let known_media = matches!(
            host.trim_start_matches("www.").trim_start_matches("m."),
            "youtube.com"
                | "youtu.be"
                | "music.youtube.com"
                | "tiktok.com"
                | "vm.tiktok.com"
                | "instagram.com"
                | "twitter.com"
                | "x.com"
                | "vimeo.com"
                | "twitch.tv"
                | "clips.twitch.tv"
                | "soundcloud.com"
                | "reddit.com"
                | "v.redd.it"
                | "dailymotion.com"
                | "facebook.com"
                | "fb.watch"
                | "bilibili.com"
                | "pinterest.com"
                | "bandcamp.com"
                | "rumble.com"
                | "kick.com"
                | "streamable.com"
        ) || host.ends_with(".bandcamp.com");
        known_media.then_some(site)
    } else {
        None
    };
    let has_tracking = is_url && links::clean(trimmed).is_some();
    let is_json = !is_url && looks_like_json(trimmed);
    let is_color = !is_url && looks_like_hex_or_rgb_color(trimmed);
    let is_timestamp = !is_url && looks_like_timestamp(trimmed);
    let is_url_encoded = !is_url && looks_like_url_encoded(trimmed);
    let is_base64 = !is_url && !is_json && !is_color && !is_timestamp && looks_like_base64(trimmed);

    let toolbox_tab = if is_json {
        "json"
    } else if is_color {
        "colour"
    } else if is_base64 {
        "base64"
    } else if is_url || is_url_encoded {
        "url"
    } else if is_timestamp {
        "time"
    } else {
        "words"
    };

    TextAnalysis {
        is_url,
        media_site,
        has_tracking,
        is_json,
        is_color,
        is_base64,
        is_url_encoded,
        is_timestamp,
        char_count,
        toolbox_tab,
    }
}

#[derive(Debug, Clone, Default)]
struct FileAnalysis {
    total: usize,
    folders: usize,
    zips: usize,
    images: usize,
    convertible: usize,
    first_name: String,
}

fn ext_lower(path: &str) -> String {
    Path::new(path)
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

fn is_image_ext(ext: &str) -> bool {
    matches!(
        ext,
        "png" | "jpg" | "jpeg" | "webp" | "bmp" | "gif" | "tif" | "tiff" | "ico" | "avif" | "heic"
    )
}

fn is_convertible_ext(ext: &str) -> bool {
    is_image_ext(ext)
        || matches!(
            ext,
            "mp4"
                | "mkv"
                | "webm"
                | "mov"
                | "avi"
                | "wmv"
                | "flv"
                | "m4v"
                | "mp3"
                | "wav"
                | "flac"
                | "ogg"
                | "opus"
                | "m4a"
                | "aac"
                | "wma"
                | "pdf"
                | "svg"
        )
}

fn analyze_files(paths: &[String]) -> FileAnalysis {
    let mut out = FileAnalysis {
        total: paths.len(),
        ..Default::default()
    };
    if let Some(first) = paths.first() {
        out.first_name = Path::new(first)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| first.clone());
    }
    for p in paths {
        let path = Path::new(p);
        let ext = ext_lower(p);
        if path.is_dir() || (ext.is_empty() && !path.is_file()) {
            out.folders += 1;
            continue;
        }
        if ext == "zip" {
            out.zips += 1;
        }
        if is_image_ext(&ext) {
            out.images += 1;
        }
        if is_convertible_ext(&ext) {
            out.convertible += 1;
        }
    }
    out
}

fn friendly_app_name(exe: &str, title: &str) -> String {
    let lower = exe.to_ascii_lowercase();
    let known = match lower.as_str() {
        "chrome.exe" | "chrome" | "google-chrome" | "google-chrome-stable" => Some("Chrome"),
        "chromium" | "chromium-browser" => Some("Chromium"),
        "msedge.exe" | "microsoft-edge" => Some("Edge"),
        "firefox.exe" | "firefox" | "firefox-esr" | "firefox-bin" | "org.mozilla.firefox" => {
            Some("Firefox")
        }
        "librewolf.exe" | "librewolf" => Some("LibreWolf"),
        "floorp.exe" | "floorp" => Some("Floorp"),
        "zen.exe" | "zen" | "zen-browser" | "zen-alpha" => Some("Zen"),
        "brave.exe" | "brave" | "brave-browser" => Some("Brave"),
        "opera.exe" | "opera" => Some("Opera"),
        "vivaldi.exe" | "vivaldi" | "vivaldi-bin" | "vivaldi-stable" => Some("Vivaldi"),
        "arc.exe" => Some("Arc"),
        "code.exe" | "code" | "code-oss" | "codium" | "vscodium" => Some("VS Code"),
        "cursor.exe" | "cursor" => Some("Cursor"),
        "zed.exe" | "zed" | "zed-editor" | "dev.zed.zed" => Some("Zed"),
        "kate" | "org.kde.kate" => Some("Kate"),
        "explorer.exe" => Some("Explorer"),
        "files.exe" | "nautilus" | "org.gnome.nautilus" => Some("Files"),
        "dolphin" | "org.kde.dolphin" => Some("Dolphin"),
        "nemo" => Some("Nemo"),
        "thunar" => Some("Thunar"),
        "pcmanfm" | "pcmanfm-qt" => Some("PCManFM"),
        "caja" => Some("Caja"),
        "windowsterminal.exe" | "gnome-terminal" | "gnome-terminal-server" | "kgx" | "ptyxis" => {
            Some("Terminal")
        }
        "konsole" | "org.kde.konsole" => Some("Konsole"),
        "kitty" => Some("Kitty"),
        "alacritty" => Some("Alacritty"),
        "wezterm-gui.exe" | "wezterm" | "wezterm-gui" => Some("WezTerm"),
        "ghostty" | "com.mitchellh.ghostty" => Some("Ghostty"),
        "foot" | "footclient" => Some("Foot"),
        "powershell.exe" | "pwsh.exe" | "pwsh" => Some("PowerShell"),
        "cmd.exe" => Some("Command Prompt"),
        "notepad.exe" => Some("Notepad"),
        "notepad++.exe" => Some("Notepad++"),
        "discord.exe" | "discord" => Some("Discord"),
        "slack.exe" | "slack" => Some("Slack"),
        "telegram.exe" | "telegram-desktop" => Some("Telegram"),
        "whatsapp.exe" => Some("WhatsApp"),
        "spotify.exe" | "spotify" => Some("Spotify"),
        "winword.exe" => Some("Word"),
        "excel.exe" => Some("Excel"),
        "powerpnt.exe" => Some("PowerPoint"),
        "gimp" | "gimp-2.10" | "gimp-3.0" => Some("GIMP"),
        "blender" | "blender.exe" => Some("Blender"),
        "obs64.exe" | "obs" => Some("OBS Studio"),
        "nomnom.exe" | "nomnom" => Some("NomNom"),
        _ => None,
    };
    if let Some(name) = known {
        return name.to_string();
    }
    if !exe.is_empty() {
        let stem = Path::new(exe)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        if !stem.is_empty() {
            let mut chars = stem.chars();
            if let Some(first) = chars.next() {
                return format!("{}{}", first.to_uppercase(), chars.as_str());
            }
        }
    }
    clip_preview(title, 28)
}

fn clip_preview(text: &str, max_chars: usize) -> String {
    let single: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let count = single.chars().count();
    if count <= max_chars {
        single
    } else {
        format!(
            "{}…",
            single
                .chars()
                .take(max_chars.saturating_sub(1))
                .collect::<String>()
        )
    }
}

fn format_files_detail(files: &FileAnalysis) -> String {
    if files.total == 0 {
        return String::new();
    }
    if files.total == 1 {
        clip_preview(&files.first_name, 30)
    } else {
        format!(
            "{} +{}",
            clip_preview(&files.first_name, 20),
            files.total - 1
        )
    }
}

/// Pure function that scores every wheel slot based on `ctx` and returns the complete wheel
/// payload. All 16 items are always returned in fixed order so positions never jump around.
pub fn build_payload(ctx: &RawContext, shortcuts: &Shortcuts, is_windows: bool) -> WheelPayload {
    let sel_text_info = ctx.selected_text.as_deref().map(analyze_text);
    let cb_text_info = ctx.clipboard_text.as_deref().map(analyze_text);
    let active_text_info = sel_text_info.as_ref().or(cb_text_info.as_ref());
    let has_sel_text = sel_text_info.is_some();
    let has_cb_text = cb_text_info.is_some();

    let sel_files_info = analyze_files(&ctx.selected_files);
    let cb_files_info = analyze_files(&ctx.clipboard_files);
    let files_info = if sel_files_info.total > 0 {
        &sel_files_info
    } else {
        &cb_files_info
    };
    let has_sel_files = sel_files_info.total > 0;

    let app_name = friendly_app_name(&ctx.app_exe, &ctx.app_title);

    // Helper closure to build a slot cleanly.
    let make = |id: &'static str,
                ring: &'static str,
                label: &str,
                description: &str,
                icon: &'static str,
                shortcut: &str,
                priority: u8,
                reason: Option<&str>,
                urgent: bool| WheelItem {
        id,
        ring,
        label: label.to_string(),
        description: description.to_string(),
        icon,
        shortcut: shortcut.to_string(),
        highlighted: priority > 0,
        priority,
        reason: reason.map(str::to_string),
        urgent,
    };

    // ---- Compute per-slot priority & contextual reason ----

    // 1. Screenshot (inner)
    let (shot_p, shot_r) = if ctx.clipboard_has_image {
        (2, Some("Image on clipboard"))
    } else if !has_sel_text && !has_sel_files && (ctx.is_browser || ctx.is_desktop) {
        (1, Some("Capture area"))
    } else {
        (0, None)
    };

    // 2. Clipboard (inner)
    let (cb_p, cb_r) = if ctx.clipboard_has_image {
        (2, Some("Image ready"))
    } else if !has_sel_text && !has_sel_files && (has_cb_text || ctx.is_terminal || ctx.is_editor) {
        (
            if has_cb_text { 2 } else { 1 },
            Some(if has_cb_text {
                "Copied text"
            } else {
                "Recent copies"
            }),
        )
    } else {
        (0, None)
    };

    // 3. Translate popup (inner)
    let (tr_pop_p, tr_pop_r) = if let Some(t) = &sel_text_info {
        if !t.is_url && !t.is_color && !t.is_json && !t.is_timestamp {
            (3, Some("Selected text"))
        } else {
            (0, None)
        }
    } else if let Some(t) = &cb_text_info {
        if !has_sel_files && !t.is_url && !t.is_color && !t.is_json && t.char_count >= 4 {
            (1, Some("Clipboard text"))
        } else {
            (0, None)
        }
    } else {
        (0, None)
    };

    // 4. Quick Download (inner)
    let (dl_p, dl_r) =
        if let Some(site) = sel_text_info.as_ref().and_then(|t| t.media_site.as_deref()) {
            (3, Some(site))
        } else if let Some(site) = cb_text_info.as_ref().and_then(|t| t.media_site.as_deref()) {
            (3, Some(site))
        } else {
            (0, None)
        };

    // 5. Read text / OCR (inner)
    let (ocr_p, ocr_r) = if ctx.clipboard_has_image {
        (3, Some("Read from image"))
    } else if files_info.images > 0 {
        (2, Some("Image selected"))
    } else if !has_sel_text && !has_sel_files && ctx.is_browser {
        (1, Some("Copy screen text"))
    } else {
        (0, None)
    };

    // 6. Screen recorder (inner)
    let (rec_p, rec_r, rec_urgent) = if ctx.recording_active {
        (3, Some("Recording now"), true)
    } else {
        (0, None, false)
    };

    // 7. Color picker (outer)
    let (pick_p, pick_r) = if active_text_info.is_some_and(|t| t.is_color) {
        (2, Some("Color detected"))
    } else if ctx.clipboard_has_image || files_info.images > 0 {
        (2, Some("Sample color"))
    } else {
        (0, None)
    };

    // 8. Pin window on top (outer)
    let (pin_p, pin_r) = if ctx.is_topmost && !ctx.is_shell {
        (3, Some("Pinned on top"))
    } else if !ctx.is_shell
        && !has_sel_text
        && !has_sel_files
        && !ctx.clipboard_has_image
        && dl_p == 0
    {
        (1, Some("Keep above others"))
    } else {
        (0, None)
    };

    // 9. Paste plain text (outer)
    let (paste_p, paste_r) = if has_cb_text && !has_sel_files {
        (
            if !has_sel_text { 2 } else { 1 },
            Some("Without formatting"),
        )
    } else {
        (0, None)
    };

    // 10. Clean link (outer)
    let (clean_p, clean_r) = if sel_text_info.as_ref().is_some_and(|t| t.has_tracking) {
        (3, Some("Tracking detected"))
    } else if cb_text_info.as_ref().is_some_and(|t| t.has_tracking) {
        (3, Some("Tracking on clipboard"))
    } else {
        (0, None)
    };

    // 11. Translate & replace (outer)
    let (tr_rep_p, tr_rep_r) = if let Some(t) = &sel_text_info {
        if !t.is_url && !t.is_color && !t.is_json && !t.is_timestamp {
            (2, Some("Replace in place"))
        } else {
            (0, None)
        }
    } else {
        (0, None)
    };

    // 12. File Tools / Convert (outer)
    let (ft_p, ft_r) = if has_sel_files && sel_files_info.convertible > 0 {
        (3, Some("Convert selected"))
    } else if !has_sel_files && cb_files_info.convertible > 0 {
        (2, Some("Convert copied"))
    } else {
        (0, None)
    };

    // 13. ZIP Archives (outer)
    let (zip_p, zip_r) = if has_sel_files
        && sel_files_info.zips > 0
        && sel_files_info.total == sel_files_info.zips
    {
        (3, Some("Open ZIP"))
    } else if has_sel_files {
        (
            3,
            Some(if sel_files_info.folders > 0 {
                "Pack folder"
            } else {
                "Pack into ZIP"
            }),
        )
    } else if cb_files_info.total > 0 {
        (
            2,
            Some(
                if cb_files_info.zips > 0 && cb_files_info.total == cb_files_info.zips {
                    "Open copied ZIP"
                } else {
                    "Pack copied files"
                },
            ),
        )
    } else {
        (0, None)
    };

    // 14. Quick Note (outer)
    let (note_p, note_r) = if has_sel_text {
        (2, Some("Save selection"))
    } else {
        (0, None)
    };

    // 15. QR Code (outer)
    let (qr_p, qr_r) = if sel_text_info.as_ref().is_some_and(|t| t.is_url) {
        (3, Some("QR for link"))
    } else if cb_text_info.as_ref().is_some_and(|t| t.is_url) && !has_sel_files {
        (2, Some("QR for link"))
    } else if sel_text_info.as_ref().is_some_and(|t| t.char_count <= 240) {
        (1, Some("QR from text"))
    } else {
        (0, None)
    };

    // 16. Text Toolbox (outer)
    let (tb_p, tb_r) = if let Some(t) = active_text_info {
        if t.is_json {
            (3, Some("Format JSON"))
        } else if t.is_color {
            (3, Some("Convert color"))
        } else if t.is_base64 {
            (3, Some("Decode Base64"))
        } else if t.is_url_encoded {
            (3, Some("Decode URL"))
        } else if t.is_timestamp {
            (3, Some("Read timestamp"))
        } else if has_sel_text {
            (2, Some("Count & transform"))
        } else {
            (0, None)
        }
    } else {
        (0, None)
    };

    let items = vec![
        // Inner ring (6 core everyday tools)
        make(
            "screenshot",
            "inner",
            "Screenshot",
            "Capture and mark up an area of the screen",
            "camera",
            &shortcuts.screenshot,
            shot_p,
            shot_r,
            false,
        ),
        make(
            "clipboard",
            "inner",
            "Clipboard",
            "Open your saved clipboard history",
            "clipboard",
            &shortcuts.clipboard,
            cb_p,
            cb_r,
            false,
        ),
        make(
            "translate_popup",
            "inner",
            "Translate",
            "Show a quick translation popup",
            "languages",
            &shortcuts.translate_popup,
            tr_pop_p,
            tr_pop_r,
            false,
        ),
        make(
            "quick_download",
            "inner",
            "Download",
            "Download video or audio from the link",
            "download",
            &shortcuts.quick_download,
            dl_p,
            dl_r,
            false,
        ),
        make(
            "ocr",
            "inner",
            "Read text",
            "Copy text from any area of the screen",
            "eye",
            &shortcuts.capture_text,
            ocr_p,
            ocr_r,
            false,
        ),
        make(
            "record",
            "inner",
            if ctx.recording_active {
                "Stop rec"
            } else {
                "Record"
            },
            if ctx.recording_active {
                "Stop the active screen recording"
            } else {
                "Record a region of the screen"
            },
            if ctx.recording_active {
                "square"
            } else {
                "record"
            },
            &shortcuts.record,
            rec_p,
            rec_r,
            rec_urgent,
        ),
        // Outer ring (10 contextual & power tools)
        make(
            "pick_color",
            "outer",
            "Color picker",
            "Pick any pixel color from the screen",
            "palette",
            &shortcuts.pick_color,
            pick_p,
            pick_r,
            false,
        ),
        make(
            "pin_top",
            "outer",
            if ctx.is_topmost {
                "Unpin"
            } else {
                "Pin window"
            },
            if ctx.is_topmost {
                "Let the active window return to normal"
            } else {
                "Keep the active window above all others"
            },
            "pin",
            &shortcuts.pin_top,
            pin_p,
            pin_r,
            false,
        ),
        make(
            "paste_plain",
            "outer",
            "Paste plain",
            "Paste clipboard text without formatting",
            "file-text",
            &shortcuts.paste_plain,
            paste_p,
            paste_r,
            false,
        ),
        make(
            "clean_link",
            "outer",
            "Clean link",
            "Strip tracking parameters from the link",
            "link",
            &shortcuts.clean_link,
            clean_p,
            clean_r,
            false,
        ),
        make(
            "translate_replace",
            "outer",
            "Replace tr.",
            "Translate selected text and replace it in place",
            "arrow",
            &shortcuts.translate_replace,
            tr_rep_p,
            tr_rep_r,
            false,
        ),
        make(
            "file_convert",
            "outer",
            "File tools",
            "Convert images, audio, video, or PDFs",
            "convert",
            "",
            ft_p,
            ft_r,
            false,
        ),
        make(
            "zip_archive",
            "outer",
            "ZIP files",
            "Pack files into a ZIP or unpack one",
            "package",
            "",
            zip_p,
            zip_r,
            false,
        ),
        make(
            "quick_note",
            "outer",
            "Quick note",
            if has_sel_text {
                "Save the selected text straight to Notes"
            } else {
                "Open Quick Notes"
            },
            "pencil",
            &shortcuts.notes,
            note_p,
            note_r,
            false,
        ),
        make(
            "qr_code",
            "outer",
            "QR code",
            "Generate a QR code or scan one on screen",
            "layers",
            "",
            qr_p,
            qr_r,
            false,
        ),
        make(
            "text_toolbox",
            "outer",
            "Text tools",
            "Format JSON, colors, Base64, URLs, and text",
            "wrench",
            "",
            tb_p,
            tb_r,
            false,
        ),
    ];

    let highlighted_count = items.iter().filter(|i| i.highlighted).count();

    // Determine primary ContextSummary for the center hub.
    let (kind, label, detail) = if ctx.recording_active {
        (ContextKind::Recording, "Recording active", app_name.clone())
    } else if has_sel_files
        && sel_files_info.zips > 0
        && sel_files_info.total == sel_files_info.zips
    {
        (
            ContextKind::ArchiveFiles,
            "Selected ZIP",
            format_files_detail(&sel_files_info),
        )
    } else if has_sel_files && sel_files_info.folders == sel_files_info.total {
        (
            ContextKind::SelectedFolders,
            if sel_files_info.total == 1 {
                "Selected folder"
            } else {
                "Selected folders"
            },
            format_files_detail(&sel_files_info),
        )
    } else if has_sel_files {
        (
            ContextKind::SelectedFiles,
            if sel_files_info.total == 1 {
                "Selected file"
            } else {
                "Selected files"
            },
            format_files_detail(&sel_files_info),
        )
    } else if let Some(site) = sel_text_info.as_ref().and_then(|t| t.media_site.as_deref()) {
        (ContextKind::MediaUrl, "Media link", site.to_string())
    } else if sel_text_info.as_ref().is_some_and(|t| t.has_tracking) {
        (
            ContextKind::TrackingUrl,
            "Link with tracking",
            clip_preview(ctx.selected_text.as_deref().unwrap_or(""), 30),
        )
    } else if sel_text_info.as_ref().is_some_and(|t| t.is_url) {
        (
            ContextKind::WebUrl,
            "Web link",
            clip_preview(ctx.selected_text.as_deref().unwrap_or(""), 30),
        )
    } else if sel_text_info.as_ref().is_some_and(|t| t.is_json) {
        (
            ContextKind::JsonText,
            "JSON snippet",
            clip_preview(ctx.selected_text.as_deref().unwrap_or(""), 28),
        )
    } else if sel_text_info.as_ref().is_some_and(|t| t.is_color) {
        (
            ContextKind::ColorText,
            "Color code",
            clip_preview(ctx.selected_text.as_deref().unwrap_or(""), 24),
        )
    } else if let Some(text) = &ctx.selected_text {
        (
            ContextKind::SelectedText,
            "Selected text",
            clip_preview(text, 30),
        )
    } else if ctx.clipboard_has_image {
        (
            ContextKind::ClipboardImage,
            "Image on clipboard",
            app_name.clone(),
        )
    } else if cb_files_info.total > 0 {
        (
            ContextKind::ClipboardFiles,
            "Files on clipboard",
            format_files_detail(&cb_files_info),
        )
    } else if let Some(site) = cb_text_info.as_ref().and_then(|t| t.media_site.as_deref()) {
        (ContextKind::MediaUrl, "Media link", site.to_string())
    } else if cb_text_info.as_ref().is_some_and(|t| t.has_tracking) {
        (
            ContextKind::TrackingUrl,
            "Link with tracking",
            clip_preview(ctx.clipboard_text.as_deref().unwrap_or(""), 30),
        )
    } else if cb_text_info.as_ref().is_some_and(|t| t.is_json) {
        (
            ContextKind::JsonText,
            "JSON on clipboard",
            clip_preview(ctx.clipboard_text.as_deref().unwrap_or(""), 28),
        )
    } else if cb_text_info.as_ref().is_some_and(|t| t.is_color) {
        (
            ContextKind::ColorText,
            "Color on clipboard",
            clip_preview(ctx.clipboard_text.as_deref().unwrap_or(""), 24),
        )
    } else if let Some(text) = &ctx.clipboard_text {
        (
            ContextKind::ClipboardText,
            "Text on clipboard",
            clip_preview(text, 30),
        )
    } else if ctx.is_topmost && !ctx.is_shell {
        (ContextKind::PinnedWindow, "Pinned window", app_name.clone())
    } else if !app_name.is_empty() {
        (ContextKind::Window, "Active window", app_name.clone())
    } else {
        (ContextKind::Idle, "Ready", String::new())
    };

    WheelPayload {
        summary: ContextSummary {
            kind,
            label: label.to_string(),
            detail,
            app_name,
            highlighted_count,
        },
        items,
        launcher_shortcut: shortcuts.launcher.clone(),
        wheel_shortcut: shortcuts.wheel.clone(),
        open_app_shortcut: shortcuts.open_app.clone(),
        is_windows,
    }
}

// ---- Platform context capture ----------------------------------------------------------------------

#[cfg(windows)]
fn capture_context(app: &AppHandle) -> RawContext {
    let mut ctx = RawContext {
        recording_active: crate::recorder::is_recording(),
        ..Default::default()
    };

    if let Some(fg) = nomnom_win::window::foreground_info() {
        ctx.source_hwnd = fg.hwnd;
        ctx.app_title = fg.title;
        ctx.app_exe = fg.exe_name;
        ctx.is_topmost = fg.is_topmost;
        ctx.is_shell = fg.is_shell;
        ctx.is_desktop = fg.is_desktop;
        ctx.is_terminal = fg.is_terminal;
        ctx.is_file_manager = fg.is_file_manager;
        ctx.is_browser = fg.is_browser;
        ctx.is_editor = fg.is_editor;
    }

    // Never touch or inspect a password-manager private copy.
    if nomnom_win::clipboard::private_copy() {
        return ctx;
    }

    // Inspect existing clipboard state before probing.
    ctx.clipboard_has_image = nomnom_win::clipboard::has_image();
    ctx.clipboard_files = nomnom_win::clipboard::read_files();
    ctx.clipboard_text = app
        .clipboard()
        .read_text()
        .ok()
        .filter(|s| !s.trim().is_empty());

    // Safe universal selection probe:
    // - Never send Ctrl+C to terminals (would send SIGINT!)
    // - Never send Ctrl+C to taskbar shell surfaces
    // - Never clobber an image already on the clipboard outside file managers
    let is_taskbar = ctx.is_shell && !ctx.is_desktop;
    let can_probe =
        !ctx.is_terminal && !is_taskbar && !(ctx.clipboard_has_image && !ctx.is_file_manager);

    if can_probe && nomnom_win::clipboard::wait_modifiers_released(450) {
        let prior_text = ctx.clipboard_text.clone();
        let had_prior_files = !ctx.clipboard_files.is_empty();
        crate::clipboard::suppress(2500);
        let seq_before = nomnom_win::clipboard::sequence();
        nomnom_win::clipboard::press_copy();

        let started = Instant::now();
        let mut changed = false;
        while started.elapsed() < Duration::from_millis(160) {
            if nomnom_win::clipboard::sequence() != seq_before {
                changed = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }

        if changed {
            // Give the source app a short beat to finish writing clipboard formats.
            std::thread::sleep(Duration::from_millis(28));
            let probed_files = nomnom_win::clipboard::read_files();
            if !probed_files.is_empty() {
                ctx.selected_files = probed_files;
            } else if let Ok(text) = app.clipboard().read_text() {
                if !text.trim().is_empty() {
                    ctx.selected_text = Some(text);
                }
            }

            // Put the user's previous text clipboard back so opening the wheel never pollutes it.
            if let Some(prev) = prior_text {
                if !had_prior_files {
                    crate::clipboard::suppress(2000);
                    let _ = app.clipboard().write_text(prev);
                }
            }
        }
    }

    ctx
}

#[cfg(not(windows))]
fn capture_context(app: &AppHandle) -> RawContext {
    let mut ctx = RawContext {
        recording_active: crate::recorder::is_recording(),
        ..Default::default()
    };

    if let Some(fg) = nomnom_linux::context::foreground_info() {
        ctx.source_hwnd = fg.window_id;
        ctx.app_title = fg.title;
        ctx.app_exe = if !fg.exe_name.is_empty() {
            fg.exe_name
        } else {
            fg.class
        };
        ctx.is_topmost = fg.is_topmost;
        ctx.is_shell = fg.is_shell;
        ctx.is_desktop = fg.is_desktop;
        ctx.is_terminal = fg.is_terminal;
        ctx.is_file_manager = fg.is_file_manager;
        ctx.is_browser = fg.is_browser;
        ctx.is_editor = fg.is_editor;
    }

    let cb = nomnom_linux::context::read_clipboard_context();
    ctx.selected_text = cb.selected_text;
    ctx.selected_files = cb.selected_files;
    ctx.clipboard_files = cb.clipboard_files;
    ctx.clipboard_has_image = cb.clipboard_has_image;
    ctx.clipboard_text = cb.clipboard_text.or_else(|| {
        if ctx.clipboard_has_image || !ctx.clipboard_files.is_empty() {
            return None;
        }
        app.clipboard()
            .read_text()
            .ok()
            .filter(|s| !s.trim().is_empty())
    });

    ctx
}

// ---- Window open / close / placement ---------------------------------------------------------------

/// Hides the wheel immediately (0 ms visual feedback) and destroys its WebView off the calling
/// IPC / WNDPROC thread after `delay_ms`, so WebView2 COM callbacks finish cleanly and never race
/// with opening the main window.
fn destroy_deferred(app: &AppHandle, delay_ms: u64) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
        if SESSION.lock().unwrap().is_none() {
            if let Some(win) = app.get_webview_window(LABEL) {
                let _ = win.destroy();
            }
        }
    });
}

fn hide_now(app: &AppHandle) {
    if let Some(win) = app.get_webview_window(LABEL) {
        let _ = win.hide();
    }
}

/// Global shortcut entry point: opens the context-aware wheel at the pointer, or closes it.
pub fn toggle(app: &AppHandle) {
    if app.get_webview_window(LABEL).is_some() {
        let active = SESSION.lock().unwrap().take().is_some();
        if active {
            hide_now(app);
            destroy_deferred(app, 40);
            return;
        }
    }
    if !app.state::<AppState>().settings.get().shortcuts.wheel_on {
        return;
    }
    if OPENING.swap(true, Ordering::SeqCst) {
        return;
    }

    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                OPENING.store(false, Ordering::SeqCst);
            }
        }
        let _reset = Reset;

        let capture_app = app.clone();
        let Ok(raw) = tokio::task::spawn_blocking(move || capture_context(&capture_app)).await
        else {
            return;
        };

        let shortcuts = app.state::<AppState>().settings.get().shortcuts;
        let payload = build_payload(&raw, &shortcuts, cfg!(windows));
        *SESSION.lock().unwrap() = Some(ActiveSession {
            raw,
            payload,
            shown_at: Some(Instant::now()),
        });

        #[cfg(target_os = "linux")]
        let see_through = false;
        #[cfg(not(target_os = "linux"))]
        let see_through = true;

        // Clear any hidden wheel window still waiting for deferred destroy before creating a new one.
        if let Some(stale) = app.get_webview_window(LABEL) {
            let _ = stale.destroy();
            tokio::time::sleep(Duration::from_millis(30)).await;
        }

        let built =
            WebviewWindowBuilder::new(&app, LABEL, WebviewUrl::App("panel.html?kind=wheel".into()))
                .title("NomNom tool wheel")
                .inner_size(WIDTH, HEIGHT)
                .decorations(false)
                .transparent(see_through)
                .shadow(false)
                .always_on_top(true)
                .skip_taskbar(true)
                .resizable(false)
                .visible(false);

        match shared_webview_args(built).build() {
            Ok(win) => {
                place_at_cursor(&app, &win);
                let watched = win.clone();
                win.on_window_event(move |event| {
                    if let WindowEvent::Focused(false) = event {
                        let should_close = {
                            let mut guard = SESSION.lock().unwrap();
                            let elapsed =
                                guard.as_ref().and_then(|s| s.shown_at).map(|t| t.elapsed());
                            if elapsed.is_some_and(|e| e > BLUR_GRACE) {
                                *guard = None;
                                true
                            } else {
                                false
                            }
                        };
                        if should_close {
                            let _ = watched.hide();
                            let to_close = watched.clone();
                            tauri::async_runtime::spawn(async move {
                                tokio::time::sleep(Duration::from_millis(60)).await;
                                if SESSION.lock().unwrap().is_none() {
                                    let _ = to_close.destroy();
                                }
                            });
                        }
                    }
                });
            }
            Err(e) => {
                tracing::warn!("couldn't open the tool wheel: {e}");
                *SESSION.lock().unwrap() = None;
            }
        }
    });
}

/// Centers the wheel hub directly over the mouse pointer, clamped cleanly inside the monitor's
/// work area so no slice is ever clipped off-screen.
fn place_at_cursor(app: &AppHandle, win: &WebviewWindow) {
    let cursor = app.cursor_position().ok();
    let monitor = cursor
        .and_then(|c| app.monitor_from_point(c.x, c.y).ok().flatten())
        .or_else(|| app.primary_monitor().ok().flatten());
    let (Some(m), Ok(size)) = (monitor, win.outer_size()) else {
        return;
    };
    let area = m.work_area();
    let scale = win.scale_factor().unwrap_or(1.0);
    let (w, h) = (size.width as i32, size.height as i32);
    let hub_y = (CENTER_Y * scale) as i32;

    let (raw_x, raw_y) = match cursor {
        Some(c) => (c.x as i32 - w / 2, c.y as i32 - hub_y),
        None => (
            area.position.x + (area.size.width as i32 - w) / 2,
            area.position.y + (area.size.height as i32 - h) / 2,
        ),
    };

    let max_x = (area.position.x + area.size.width as i32 - w).max(area.position.x);
    let max_y = (area.position.y + area.size.height as i32 - h).max(area.position.y);
    let x = raw_x.clamp(area.position.x, max_x);
    let y = raw_y.clamp(area.position.y, max_y);
    let _ = win.set_position(PhysicalPosition::new(x, y));
}

// ---- Contextual action dispatch --------------------------------------------------------------------

async fn store_handoff_and_go(app: &AppHandle, handoff: WheelHandoff) {
    let target = handoff.target.clone();
    *HANDOFF.lock().unwrap() = Some(handoff);
    let was_open = app.get_webview_window("main").is_some();
    crate::launcher::go_async(app, &target).await;
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        if !was_open {
            tokio::time::sleep(Duration::from_millis(950)).await;
        } else {
            tokio::time::sleep(Duration::from_millis(120)).await;
        }
        let _ = app.emit("wheel://handoff", target);
    });
}

/// Commands exposed to `WheelPanel.svelte` and in-app pages.

#[tauri::command]
pub fn wh_context() -> Option<WheelPayload> {
    SESSION.lock().unwrap().as_ref().map(|s| s.payload.clone())
}

#[tauri::command]
pub fn wh_ready(app: AppHandle) {
    if let Some(win) = app.get_webview_window(LABEL) {
        let _ = win.show();
        let _ = win.set_focus();
        if let Some(s) = SESSION.lock().unwrap().as_mut() {
            s.shown_at = Some(Instant::now());
        }
    }
}

#[tauri::command]
pub async fn wh_close(app: AppHandle) {
    *SESSION.lock().unwrap() = None;
    hide_now(&app);
    destroy_deferred(&app, 60);
}

#[tauri::command]
pub fn wh_take_handoff(target: String) -> Option<WheelHandoff> {
    let mut guard = HANDOFF.lock().unwrap();
    if guard.as_ref().is_some_and(|h| h.target == target) {
        guard.take()
    } else {
        None
    }
}

#[tauri::command]
pub async fn wh_run(app: AppHandle, action: String) {
    // Atomically clear SESSION first so the blur handler cannot race to destroy the wheel
    // while we hand off focus to the main window or another tool.
    let raw = SESSION
        .lock()
        .unwrap()
        .take()
        .map(|s| s.raw)
        .unwrap_or_default();
    hide_now(&app);

    let active_text = raw
        .selected_text
        .clone()
        .or_else(|| raw.clipboard_text.clone());
    let active_files: Vec<String> = if !raw.selected_files.is_empty() {
        raw.selected_files.clone()
    } else {
        raw.clipboard_files.clone()
    };

    match action.as_str() {
        // Screen-capture actions wait briefly so DWM clears the hidden wheel before freezing screen.
        "screenshot" => {
            destroy_deferred(&app, 60);
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(Duration::from_millis(120)).await;
                crate::shots::start(&app);
            });
        }
        "ocr" => {
            destroy_deferred(&app, 60);
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(Duration::from_millis(120)).await;
                crate::ocr::capture(&app);
            });
        }
        "pick_color" => {
            destroy_deferred(&app, 60);
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(Duration::from_millis(120)).await;
                crate::colorpick::start(&app);
            });
        }
        "record" => {
            destroy_deferred(&app, 60);
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(Duration::from_millis(120)).await;
                crate::recorder::toggle(&app);
            });
        }
        "clipboard" => {
            let enabled = app.state::<AppState>().settings.get().clipboard.enabled;
            if enabled {
                destroy_deferred(&app, 60);
                crate::clipboard::open_popup_for(&app, raw.source_hwnd);
            } else {
                crate::launcher::go_async(&app, "clipboard").await;
                destroy_deferred(&app, 80);
            }
        }
        "translate_popup" => {
            if let Some(text) = active_text {
                destroy_deferred(&app, 60);
                crate::translate::popup_with_text(&app, text, raw.source_hwnd);
            } else {
                crate::launcher::go_async(&app, "text").await;
                destroy_deferred(&app, 80);
            }
        }
        "translate_replace" => {
            if let Some(text) = raw.selected_text {
                destroy_deferred(&app, 60);
                crate::translate::replace_with_text(&app, text, raw.source_hwnd);
            } else if let Some(text) = raw.clipboard_text {
                destroy_deferred(&app, 60);
                crate::translate::popup_with_text(&app, text, raw.source_hwnd);
            } else {
                crate::launcher::go_async(&app, "text").await;
                destroy_deferred(&app, 80);
            }
        }
        "quick_download" => {
            let url = active_text
                .filter(|t| url_check::check_clipboard(t).is_ok())
                .unwrap_or_default();
            if url.is_empty() {
                crate::launcher::go_async(&app, "downloads").await;
                destroy_deferred(&app, 80);
            } else {
                destroy_deferred(&app, 60);
                crate::quick::trigger_with_url(&app, url);
            }
        }
        "pin_top" => {
            destroy_deferred(&app, 60);
            crate::mini::pin_hwnd(&app, raw.source_hwnd);
        }
        "paste_plain" => {
            destroy_deferred(&app, 60);
            crate::mini::paste_plain_into(&app, raw.source_hwnd);
        }
        "clean_link" => {
            destroy_deferred(&app, 60);
            let candidate = active_text.filter(|t| links::clean(t).is_some());
            crate::mini::clean_text(&app, candidate);
        }
        "file_convert" => {
            let paths: Vec<PathBuf> = active_files.into_iter().map(PathBuf::from).collect();
            crate::filetools::open_with_files_async(&app, paths).await;
            destroy_deferred(&app, 80);
        }
        "zip_archive" => {
            let info = analyze_files(&active_files);
            let mode = if info.total > 0 && info.zips == info.total {
                "open"
            } else {
                "make"
            };
            store_handoff_and_go(
                &app,
                WheelHandoff {
                    target: "archives".into(),
                    mode: Some(mode.into()),
                    text: None,
                    paths: active_files,
                },
            )
            .await;
            destroy_deferred(&app, 80);
        }
        "quick_note" => {
            if let Some(text) = raw.selected_text {
                destroy_deferred(&app, 60);
                match crate::notes::quick_save(&app, &text) {
                    Ok(_) => {
                        let lang = lang_of(&app.state::<AppState>().settings.get());
                        toast::show(
                            &app,
                            Toast::new(
                                "success",
                                tr(lang, "Saved to Notes"),
                                clip_preview(&text, 80),
                            )
                            .opens("notes"),
                        );
                    }
                    Err(e) => {
                        let lang = lang_of(&app.state::<AppState>().settings.get());
                        toast::show(
                            &app,
                            Toast::new("error", tr(lang, "Notes"), e).opens("notes"),
                        );
                    }
                }
            } else {
                crate::launcher::go_async(&app, "notes").await;
                destroy_deferred(&app, 80);
            }
        }
        "qr_code" => {
            store_handoff_and_go(
                &app,
                WheelHandoff {
                    target: "qr".into(),
                    mode: Some("text".into()),
                    text: active_text,
                    paths: Vec::new(),
                },
            )
            .await;
            destroy_deferred(&app, 80);
        }
        "text_toolbox" => {
            let tab = active_text
                .as_deref()
                .map(|t| analyze_text(t).toolbox_tab.to_string());
            store_handoff_and_go(
                &app,
                WheelHandoff {
                    target: "toolbox".into(),
                    mode: tab,
                    text: active_text,
                    paths: Vec::new(),
                },
            )
            .await;
            destroy_deferred(&app, 80);
        }
        "launcher" => {
            destroy_deferred(&app, 60);
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(Duration::from_millis(80)).await;
                crate::launcher::toggle(&app);
            });
        }
        "open_app" => {
            let _ = crate::windows::ensure_main_open(&app).await;
            destroy_deferred(&app, 80);
        }
        _ => {
            destroy_deferred(&app, 60);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item<'a>(payload: &'a WheelPayload, id: &str) -> &'a WheelItem {
        payload.items.iter().find(|i| i.id == id).unwrap()
    }

    #[test]
    fn wheel_always_shows_all_sixteen_fixed_tools() {
        let payload = build_payload(&RawContext::default(), &Shortcuts::default(), true);
        assert_eq!(payload.items.len(), 16);
        assert_eq!(
            payload.items.iter().filter(|i| i.ring == "inner").count(),
            6
        );
        assert_eq!(
            payload.items.iter().filter(|i| i.ring == "outer").count(),
            10
        );
    }

    #[test]
    fn selected_text_highlights_translate_note_and_toolbox() {
        let ctx = RawContext {
            selected_text: Some("Good morning, how are you doing today?".into()),
            app_exe: "chrome.exe".into(),
            is_browser: true,
            ..Default::default()
        };
        let payload = build_payload(&ctx, &Shortcuts::default(), true);
        assert_eq!(payload.summary.kind, ContextKind::SelectedText);
        assert!(item(&payload, "translate_popup").highlighted);
        assert!(item(&payload, "translate_replace").highlighted);
        assert!(item(&payload, "quick_note").highlighted);
        assert!(item(&payload, "text_toolbox").highlighted);
        assert!(!item(&payload, "file_convert").highlighted);
    }

    #[test]
    fn media_url_with_tracking_highlights_download_clean_link_and_qr() {
        let ctx = RawContext {
            selected_text: Some(
                "https://www.youtube.com/watch?v=dQw4w9WgXcQ&si=abc123&utm_source=share".into(),
            ),
            ..Default::default()
        };
        let payload = build_payload(&ctx, &Shortcuts::default(), true);
        assert_eq!(payload.summary.kind, ContextKind::MediaUrl);
        assert!(item(&payload, "quick_download").highlighted);
        assert_eq!(item(&payload, "quick_download").priority, 3);
        assert!(item(&payload, "clean_link").highlighted);
        assert!(item(&payload, "qr_code").highlighted);
        assert!(!item(&payload, "translate_popup").highlighted);
    }

    #[test]
    fn selected_images_highlight_file_tools_zip_ocr_and_color_picker() {
        let ctx = RawContext {
            selected_files: vec![r"C:\Photos\cat.png".into(), r"C:\Photos\dog.jpg".into()],
            is_file_manager: true,
            ..Default::default()
        };
        let payload = build_payload(&ctx, &Shortcuts::default(), true);
        assert_eq!(payload.summary.kind, ContextKind::SelectedFiles);
        assert!(item(&payload, "file_convert").highlighted);
        assert!(item(&payload, "zip_archive").highlighted);
        assert!(item(&payload, "ocr").highlighted);
        assert!(item(&payload, "pick_color").highlighted);
    }

    #[test]
    fn selected_zip_highlights_open_zip() {
        let ctx = RawContext {
            selected_files: vec![r"C:\Downloads\backup.zip".into()],
            is_file_manager: true,
            ..Default::default()
        };
        let payload = build_payload(&ctx, &Shortcuts::default(), true);
        assert_eq!(payload.summary.kind, ContextKind::ArchiveFiles);
        assert_eq!(
            item(&payload, "zip_archive").reason.as_deref(),
            Some("Open ZIP")
        );
    }

    #[test]
    fn json_and_color_selections_route_to_matching_toolbox_tabs() {
        let json_info = analyze_text(r#"{"name":"NomNom","ok":true}"#);
        assert!(json_info.is_json);
        assert_eq!(json_info.toolbox_tab, "json");

        let color_info = analyze_text("#ff8a3d");
        assert!(color_info.is_color);
        assert_eq!(color_info.toolbox_tab, "colour");

        let b64_info = analyze_text("SGVsbG8gTm9tTm9tIQ==");
        assert!(b64_info.is_base64);
        assert_eq!(b64_info.toolbox_tab, "base64");

        let ts_info = analyze_text("1735689600");
        assert!(ts_info.is_timestamp);
        assert_eq!(ts_info.toolbox_tab, "time");
    }

    #[test]
    fn active_recording_is_urgent_and_top_priority() {
        let ctx = RawContext {
            recording_active: true,
            ..Default::default()
        };
        let payload = build_payload(&ctx, &Shortcuts::default(), true);
        assert_eq!(payload.summary.kind, ContextKind::Recording);
        let rec = item(&payload, "record");
        assert!(rec.highlighted);
        assert!(rec.urgent);
        assert_eq!(rec.label, "Stop rec");
    }

    #[test]
    fn clipboard_image_highlights_visual_tools() {
        let ctx = RawContext {
            clipboard_has_image: true,
            ..Default::default()
        };
        let payload = build_payload(&ctx, &Shortcuts::default(), true);
        assert_eq!(payload.summary.kind, ContextKind::ClipboardImage);
        assert!(item(&payload, "ocr").highlighted);
        assert!(item(&payload, "screenshot").highlighted);
        assert!(item(&payload, "pick_color").highlighted);
        assert!(item(&payload, "clipboard").highlighted);
    }

    #[test]
    fn handoff_is_consumed_only_by_matching_target() {
        *HANDOFF.lock().unwrap() = Some(WheelHandoff {
            target: "archives".into(),
            mode: Some("open".into()),
            text: None,
            paths: vec![r"C:\test.zip".into()],
        });
        assert!(wh_take_handoff("qr".into()).is_none());
        let taken = wh_take_handoff("archives".into()).unwrap();
        assert_eq!(taken.mode.as_deref(), Some("open"));
        assert_eq!(taken.paths, vec![r"C:\test.zip"]);
        assert!(wh_take_handoff("archives".into()).is_none());
    }
}

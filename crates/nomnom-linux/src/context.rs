//! Linux foreground-window, selection, and clipboard context detection for the radial tool wheel.
//!
//! Supports both **Wayland** (`wl-paste`, Hyprland IPC, Sway IPC, `hyprpicker`) and **X11**
//! (`xclip`/`xsel`, `xdotool`, `xprop`, `wmctrl`, `xcolor`/`grabc`).
//!
//! All parsers, URI decoders, and app classifiers are pure functions compiled and tested on every
//! platform; live OS probes run under `#[cfg(unix)]` with short timeouts so a slow desktop
//! clipboard owner can never stall the tool wheel.

use std::path::Path;

/// Snapshot of the focused window on Linux.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinuxForeground {
    /// X11 window ID when known (0 on Wayland).
    pub window_id: isize,
    pub title: String,
    pub class: String,
    pub exe_name: String,
    pub is_topmost: bool,
    pub is_shell: bool,
    pub is_desktop: bool,
    pub is_terminal: bool,
    pub is_file_manager: bool,
    pub is_browser: bool,
    pub is_editor: bool,
}

/// Snapshot of the Linux PRIMARY selection and CLIPBOARD contents.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinuxClipboard {
    /// Highlighted text from PRIMARY selection (non-URI).
    pub selected_text: Option<String>,
    /// File/folder paths from PRIMARY selection (when it holds `file://` URIs).
    pub selected_files: Vec<String>,
    /// Plain text currently on CLIPBOARD.
    pub clipboard_text: Option<String>,
    /// File/folder paths on CLIPBOARD (`text/uri-list` or `x-special/gnome-copied-files`).
    pub clipboard_files: Vec<String>,
    /// True when CLIPBOARD advertises an `image/*` MIME type.
    pub clipboard_has_image: bool,
}

// ---- Pure classifiers & parsers (compiled and unit-tested on all platforms) ------------------------

fn norm(s: &str) -> String {
    s.trim().to_ascii_lowercase()
}

/// Desktop surfaces (wallpaper / desktop icons).
pub fn is_desktop_app(class: &str) -> bool {
    let c = norm(class);
    matches!(
        c.as_str(),
        "plasmashell"
            | "xfdesktop"
            | "nemo-desktop"
            | "caja-desktop"
            | "pcmanfm-desktop"
            | "desktop_window"
    )
}

/// Desktop panels, docks, and shell chrome that cannot be pinned.
pub fn is_shell_app(class: &str) -> bool {
    let c = norm(class);
    is_desktop_app(&c)
        || matches!(
            c.as_str(),
            "waybar" | "polybar" | "xfce4-panel" | "mate-panel" | "gnome-shell" | "plank" | "docky"
        )
}

/// Linux terminal emulators.
pub fn is_terminal_app(exe: &str, class: &str) -> bool {
    let check = |s: &str| {
        matches!(
            s,
            "kitty"
                | "alacritty"
                | "wezterm"
                | "wezterm-gui"
                | "org.wezfurlong.wezterm"
                | "ghostty"
                | "com.mitchellh.ghostty"
                | "foot"
                | "footclient"
                | "konsole"
                | "org.kde.konsole"
                | "gnome-terminal"
                | "gnome-terminal-server"
                | "org.gnome.terminal"
                | "kgx"
                | "org.gnome.console"
                | "ptyxis"
                | "org.gnome.ptyxis"
                | "tilix"
                | "terminator"
                | "xfce4-terminal"
                | "mate-terminal"
                | "lxterminal"
                | "qterminal"
                | "xterm"
                | "uxterm"
                | "urxvt"
                | "rxvt"
                | "st"
                | "rio"
                | "hyper"
                | "tabby"
                | "warp-terminal"
        )
    };
    check(&norm(exe)) || check(&norm(class))
}

/// Linux file managers.
pub fn is_file_manager_app(exe: &str, class: &str) -> bool {
    let check = |s: &str| {
        matches!(
            s,
            "dolphin"
                | "org.kde.dolphin"
                | "nautilus"
                | "org.gnome.nautilus"
                | "nemo"
                | "thunar"
                | "pcmanfm"
                | "pcmanfm-qt"
                | "caja"
                | "spacefm"
                | "doublecmd"
                | "krusader"
                | "cosmic-files"
                | "com.system76.cosmicfiles"
        )
    };
    check(&norm(exe)) || check(&norm(class)) || is_desktop_app(class)
}

/// Linux web browsers.
pub fn is_browser_app(exe: &str, class: &str) -> bool {
    let check = |s: &str| {
        matches!(
            s,
            "firefox"
                | "firefox-esr"
                | "firefox-bin"
                | "org.mozilla.firefox"
                | "librewolf"
                | "floorp"
                | "zen"
                | "zen-browser"
                | "zen-alpha"
                | "chromium"
                | "chromium-browser"
                | "google-chrome"
                | "google-chrome-stable"
                | "chrome"
                | "brave"
                | "brave-browser"
                | "vivaldi"
                | "vivaldi-bin"
                | "vivaldi-stable"
                | "opera"
                | "microsoft-edge"
                | "epiphany"
                | "falkon"
                | "qutebrowser"
        )
    };
    check(&norm(exe)) || check(&norm(class))
}

/// Linux code and text editors / IDEs.
pub fn is_editor_app(exe: &str, class: &str) -> bool {
    let check = |s: &str| {
        matches!(
            s,
            "code"
                | "code-oss"
                | "codium"
                | "vscodium"
                | "cursor"
                | "windsurf"
                | "zed"
                | "zed-editor"
                | "dev.zed.zed"
                | "subl"
                | "sublime_text"
                | "kate"
                | "org.kde.kate"
                | "kwrite"
                | "gedit"
                | "gnome-text-editor"
                | "org.gnome.texteditor"
                | "mousepad"
                | "geany"
                | "neovide"
                | "emacs"
                | "idea"
                | "rustrover"
                | "pycharm"
                | "webstorm"
                | "clion"
                | "antigravity"
        )
    };
    check(&norm(exe)) || check(&norm(class))
}

/// Checks a newline-separated MIME / X11 TARGETS list for image formats.
pub fn has_image_mime(types_output: &str) -> bool {
    types_output.lines().any(|line| {
        let t = line.trim().to_ascii_lowercase();
        t.starts_with("image/")
            && !t.contains("svg")
            && (t.contains("png")
                || t.contains("jpeg")
                || t.contains("jpg")
                || t.contains("bmp")
                || t.contains("webp")
                || t.contains("tiff")
                || t.contains("gif"))
    })
}

/// Checks a newline-separated MIME / X11 TARGETS list for file URI formats.
pub fn has_uri_mime(types_output: &str) -> bool {
    types_output.lines().any(|line| {
        let t = line.trim().to_ascii_lowercase();
        t == "text/uri-list"
            || t == "x-special/gnome-copied-files"
            || t == "application/x-kde-cutselection"
    })
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Percent-decodes a `file://` URI path into UTF-8 bytes cleanly.
pub fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parses `text/uri-list` or `x-special/gnome-copied-files` text into absolute file paths.
pub fn parse_file_uris(raw: &str) -> Vec<String> {
    let mut paths = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with('#')
            || trimmed.eq_ignore_ascii_case("copy")
            || trimmed.eq_ignore_ascii_case("cut")
        {
            continue;
        }
        let rest = if let Some(r) = trimmed.strip_prefix("file://localhost/") {
            format!("/{r}")
        } else if let Some(r) = trimmed.strip_prefix("file://") {
            r.to_string()
        } else {
            continue;
        };
        let decoded = percent_decode(&rest);
        if decoded.starts_with('/') && !decoded.contains('\0') {
            paths.push(decoded);
        }
        if paths.len() >= 500 {
            break;
        }
    }
    paths
}

/// Parses Hyprland `j/activewindow` JSON into `(pid, title, class, is_pinned)`.
pub fn parse_hyprland_window(json: &str) -> Option<(u32, String, String, bool)> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let pid = v.get("pid").and_then(|p| p.as_i64()).unwrap_or(0);
    if pid <= 0 {
        return None;
    }
    let title = v
        .get("title")
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .to_string();
    let class = v
        .get("class")
        .and_then(|c| c.as_str())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            v.get("initialClass")
                .and_then(|c| c.as_str())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or("")
        .to_string();
    let pinned = v.get("pinned").and_then(|b| b.as_bool()).unwrap_or(false);
    Some((pid as u32, title, class, pinned))
}

/// Finds the focused node inside a Sway/i3 `GET_TREE` JSON tree: `(pid, title, class, sticky)`.
pub fn parse_sway_tree_focused(json: &str) -> Option<(u32, String, String, bool)> {
    let tree: serde_json::Value = serde_json::from_str(json).ok()?;
    find_sway_focused(&tree)
}

fn find_sway_focused(node: &serde_json::Value) -> Option<(u32, String, String, bool)> {
    if node.get("focused").and_then(|b| b.as_bool()) == Some(true) {
        let pid = node.get("pid").and_then(|p| p.as_u64()).unwrap_or(0) as u32;
        if pid > 0 {
            let title = node
                .get("name")
                .and_then(|s| s.as_str())
                .unwrap_or("")
                .to_string();
            let class = node
                .get("app_id")
                .and_then(|s| s.as_str())
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    node.get("window_properties")
                        .and_then(|w| w.get("class"))
                        .and_then(|s| s.as_str())
                        .filter(|s| !s.is_empty())
                })
                .unwrap_or("")
                .to_string();
            let sticky = node
                .get("sticky")
                .and_then(|b| b.as_bool())
                .unwrap_or(false);
            return Some((pid, title, class, sticky));
        }
    }
    for key in ["nodes", "floating_nodes"] {
        if let Some(arr) = node.get(key).and_then(|a| a.as_array()) {
            for child in arr {
                if let Some(found) = find_sway_focused(child) {
                    return Some(found);
                }
            }
        }
    }
    None
}

/// Parses `xprop -id <wid> _NET_WM_NAME WM_NAME WM_CLASS _NET_WM_STATE _NET_WM_PID` output
/// into `(pid, title, class, is_above)`.
pub fn parse_xprop_output(raw: &str) -> (u32, String, String, bool) {
    let mut pid = 0u32;
    let mut net_title = String::new();
    let mut wm_title = String::new();
    let mut class = String::new();
    let mut above = false;

    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("_NET_WM_PID(CARDINAL) = ") {
            pid = rest.trim().parse::<u32>().unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("_NET_WM_NAME(UTF8_STRING) = ") {
            net_title = unquote_xprop(rest);
        } else if let Some(rest) = line.strip_prefix("WM_NAME(STRING) = ") {
            wm_title = unquote_xprop(rest);
        } else if let Some(rest) = line.strip_prefix("WM_NAME(UTF8_STRING) = ") {
            wm_title = unquote_xprop(rest);
        } else if let Some(rest) = line.strip_prefix("WM_CLASS(STRING) = ") {
            // WM_CLASS is usually `"instance", "Class"` — prefer the second quoted value.
            let quoted: Vec<String> = rest
                .split(',')
                .map(unquote_xprop)
                .filter(|s| !s.is_empty())
                .collect();
            if let Some(last) = quoted.last() {
                class = last.clone();
            }
        } else if line.starts_with("_NET_WM_STATE(ATOM) = ") && line.contains("_NET_WM_STATE_ABOVE")
        {
            above = true;
        }
    }

    let title = if !net_title.is_empty() {
        net_title
    } else {
        wm_title
    };
    (pid, title, class, above)
}

fn unquote_xprop(raw: &str) -> String {
    let t = raw.trim();
    t.strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(t)
        .replace("\\\"", "\"")
        .replace("\\\\", "\\")
}

/// Extracts a `#RRGGBB` hex code from a color picker CLI stdout (e.g. `hyprpicker`, `xcolor`, `grabc`).
pub fn extract_hex_color(raw: &str) -> Option<String> {
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.len() == 7
            && trimmed.starts_with('#')
            && trimmed[1..].chars().all(|c| c.is_ascii_hexdigit())
        {
            return Some(trimmed.to_ascii_lowercase());
        }
    }
    None
}

/// Builds a classified `LinuxForeground` from raw window metadata.
pub fn classify_foreground(
    window_id: isize,
    title: String,
    class: String,
    exe_name: String,
    is_topmost: bool,
) -> LinuxForeground {
    let is_desktop = is_desktop_app(&class);
    let is_shell = is_shell_app(&class);
    let is_terminal = is_terminal_app(&exe_name, &class);
    let is_file_manager = is_file_manager_app(&exe_name, &class);
    let is_browser = is_browser_app(&exe_name, &class);
    let is_editor = is_editor_app(&exe_name, &class);
    LinuxForeground {
        window_id,
        title,
        class,
        exe_name,
        is_topmost,
        is_shell,
        is_desktop,
        is_terminal,
        is_file_manager,
        is_browser,
        is_editor,
    }
}

/// Extracts the basename from a `/proc/<pid>/exe` target string.
pub fn exe_basename(target: &str) -> String {
    let clean = target.strip_suffix(" (deleted)").unwrap_or(target);
    Path::new(clean)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

// ---- Live Unix / Linux implementation --------------------------------------------------------------

#[cfg(unix)]
mod unix_impl {
    use super::*;
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    /// Runs a short-lived desktop CLI probe with a hard timeout so a hung clipboard owner
    /// never freezes the radial tool wheel.
    fn run_bounded(cmd: &str, args: &[&str], timeout_ms: u64) -> Option<String> {
        let mut child = Command::new(cmd)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;

        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    if !status.success() {
                        return None;
                    }
                    let mut out = Vec::new();
                    if let Some(mut stdout) = child.stdout.take() {
                        let _ = stdout.read_to_end(&mut out);
                    }
                    return Some(String::from_utf8_lossy(&out).into_owned());
                }
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        return None;
                    }
                    std::thread::sleep(Duration::from_millis(12));
                }
                Err(_) => return None,
            }
        }
    }

    fn resolve_proc_exe(pid: u32) -> String {
        if pid == 0 {
            return String::new();
        }
        std::fs::read_link(format!("/proc/{pid}/exe"))
            .ok()
            .map(|p| exe_basename(&p.to_string_lossy()))
            .unwrap_or_default()
    }

    fn hyprland_socket_path() -> Option<PathBuf> {
        let sig = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").ok()?;
        if sig.is_empty() || sig.contains("..") {
            return None;
        }
        if let Ok(rt) = std::env::var("XDG_RUNTIME_DIR") {
            let p = PathBuf::from(rt)
                .join("hypr")
                .join(&sig)
                .join(".socket.sock");
            if p.exists() {
                return Some(p);
            }
        }
        let fallback = PathBuf::from("/tmp/hypr").join(sig).join(".socket.sock");
        fallback.exists().then_some(fallback)
    }

    fn query_hyprland() -> Option<LinuxForeground> {
        let sock = hyprland_socket_path()?;
        let mut stream = UnixStream::connect(sock).ok()?;
        let _ = stream.set_read_timeout(Some(Duration::from_millis(120)));
        let _ = stream.set_write_timeout(Some(Duration::from_millis(120)));
        stream.write_all(b"j/activewindow").ok()?;
        let mut resp = String::new();
        stream.read_to_string(&mut resp).ok()?;
        let (pid, title, class, pinned) = parse_hyprland_window(&resp)?;
        let exe = resolve_proc_exe(pid);
        Some(classify_foreground(0, title, class, exe, pinned))
    }

    fn query_sway_or_i3() -> Option<LinuxForeground> {
        let sock = std::env::var_os("SWAYSOCK")
            .or_else(|| std::env::var_os("I3SOCK"))
            .map(PathBuf::from)?;
        let mut stream = UnixStream::connect(sock).ok()?;
        let _ = stream.set_read_timeout(Some(Duration::from_millis(150)));
        let _ = stream.set_write_timeout(Some(Duration::from_millis(150)));
        let mut hdr = [0u8; 14];
        hdr[..6].copy_from_slice(b"i3-ipc");
        hdr[10..14].copy_from_slice(&4u32.to_le_bytes()); // GET_TREE
        stream.write_all(&hdr).ok()?;

        let mut resp_hdr = [0u8; 14];
        stream.read_exact(&mut resp_hdr).ok()?;
        if &resp_hdr[..6] != b"i3-ipc" {
            return None;
        }
        let len = u32::from_le_bytes([resp_hdr[6], resp_hdr[7], resp_hdr[8], resp_hdr[9]]) as usize;
        if len == 0 || len > 8 * 1024 * 1024 {
            return None;
        }
        let mut payload = vec![0u8; len];
        stream.read_exact(&mut payload).ok()?;
        let json = String::from_utf8_lossy(&payload);
        let (pid, title, class, sticky) = parse_sway_tree_focused(&json)?;
        let exe = resolve_proc_exe(pid);
        Some(classify_foreground(0, title, class, exe, sticky))
    }

    fn query_x11() -> Option<LinuxForeground> {
        if std::env::var_os("DISPLAY").is_none() {
            return None;
        }
        let wid_str = run_bounded("xdotool", &["getactivewindow"], 250)?;
        let wid_trimmed = wid_str.trim();
        let wid = wid_trimmed.parse::<isize>().ok()?;
        if wid <= 0 {
            return None;
        }
        let props = run_bounded(
            "xprop",
            &[
                "-id",
                wid_trimmed,
                "_NET_WM_NAME",
                "WM_NAME",
                "WM_CLASS",
                "_NET_WM_STATE",
                "_NET_WM_PID",
            ],
            250,
        )?;
        let (pid, title, class, above) = parse_xprop_output(&props);
        let exe = resolve_proc_exe(pid);
        Some(classify_foreground(wid, title, class, exe, above))
    }

    pub fn foreground_info() -> Option<LinuxForeground> {
        query_hyprland()
            .or_else(query_sway_or_i3)
            .or_else(query_x11)
    }

    pub fn read_clipboard_context() -> LinuxClipboard {
        let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
        let mut out = LinuxClipboard::default();

        if wayland {
            if let Some(primary) = run_bounded("wl-paste", &["--primary", "--no-newline"], 300) {
                let uris = parse_file_uris(&primary);
                if !uris.is_empty() {
                    out.selected_files = uris;
                } else if !primary.trim().is_empty() {
                    out.selected_text = Some(primary);
                }
            }
            if let Some(types) = run_bounded("wl-paste", &["--list-types"], 250) {
                out.clipboard_has_image = has_image_mime(&types);
                if has_uri_mime(&types) {
                    let uri_raw = run_bounded("wl-paste", &["--type", "text/uri-list"], 300)
                        .or_else(|| {
                            run_bounded(
                                "wl-paste",
                                &["--type", "x-special/gnome-copied-files"],
                                300,
                            )
                        });
                    if let Some(raw) = uri_raw {
                        out.clipboard_files = parse_file_uris(&raw);
                    }
                }
            }
            if !out.clipboard_has_image {
                if let Some(text) = run_bounded("wl-paste", &["--no-newline"], 300) {
                    if !text.trim().is_empty() && out.clipboard_files.is_empty() {
                        out.clipboard_text = Some(text);
                    }
                }
            }
        } else {
            let primary = run_bounded("xclip", &["-o", "-selection", "primary"], 300)
                .or_else(|| run_bounded("xsel", &["-p", "-o"], 300));
            if let Some(p) = primary {
                let uris = parse_file_uris(&p);
                if !uris.is_empty() {
                    out.selected_files = uris;
                } else if !p.trim().is_empty() {
                    out.selected_text = Some(p);
                }
            }
            if let Some(targets) = run_bounded(
                "xclip",
                &["-o", "-selection", "clipboard", "-t", "TARGETS"],
                250,
            ) {
                out.clipboard_has_image = has_image_mime(&targets);
                if has_uri_mime(&targets) {
                    let uri_raw = run_bounded(
                        "xclip",
                        &["-o", "-selection", "clipboard", "-t", "text/uri-list"],
                        300,
                    )
                    .or_else(|| {
                        run_bounded(
                            "xclip",
                            &[
                                "-o",
                                "-selection",
                                "clipboard",
                                "-t",
                                "x-special/gnome-copied-files",
                            ],
                            300,
                        )
                    });
                    if let Some(raw) = uri_raw {
                        out.clipboard_files = parse_file_uris(&raw);
                    }
                }
            }
            if !out.clipboard_has_image {
                let text = run_bounded("xclip", &["-o", "-selection", "clipboard"], 300)
                    .or_else(|| run_bounded("xsel", &["-b", "-o"], 300));
                if let Some(t) = text {
                    if !t.trim().is_empty() && out.clipboard_files.is_empty() {
                        out.clipboard_text = Some(t);
                    }
                }
            }
        }

        out
    }

    pub fn toggle_pin_window(window_id: isize) -> Result<String, String> {
        if let Some(sock) = hyprland_socket_path() {
            if let Ok(mut stream) = UnixStream::connect(sock) {
                let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
                let _ = stream.set_write_timeout(Some(Duration::from_millis(200)));
                if stream.write_all(b"dispatch pin").is_ok() {
                    return Ok("Toggled pin on the active window.".into());
                }
            }
        }
        if std::env::var_os("SWAYSOCK").is_some()
            && run_bounded("swaymsg", &["sticky", "toggle"], 400).is_some()
        {
            return Ok("Toggled pin on the active window.".into());
        }
        if std::env::var_os("I3SOCK").is_some()
            && run_bounded("i3-msg", &["sticky", "toggle"], 400).is_some()
        {
            return Ok("Toggled pin on the active window.".into());
        }
        if std::env::var_os("DISPLAY").is_some() {
            let wid_s = window_id.to_string();
            let args: Vec<&str> = if window_id > 0 {
                vec!["-i", "-r", &wid_s, "-b", "toggle,above"]
            } else {
                vec!["-r", ":ACTIVE:", "-b", "toggle,above"]
            };
            if run_bounded("wmctrl", &args, 400).is_some() {
                return Ok("Toggled pin on the active window.".into());
            }
        }
        Err("Pinning windows on Linux needs Hyprland, Sway, i3, or wmctrl (X11).".into())
    }

    pub fn paste_plain_x11(window_id: isize) -> bool {
        if std::env::var_os("WAYLAND_DISPLAY").is_some() || std::env::var_os("DISPLAY").is_none() {
            return false;
        }
        if window_id > 0 {
            let wid = window_id.to_string();
            let _ = run_bounded("xdotool", &["windowactivate", "--sync", &wid], 500);
        }
        std::thread::sleep(Duration::from_millis(60));
        run_bounded("xdotool", &["key", "--clearmodifiers", "ctrl+v"], 500).is_some()
    }

    pub fn pick_color_hex() -> Result<String, String> {
        let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
        let candidates: &[(&str, &[&str])] = if wayland {
            &[("hyprpicker", &["-n"])]
        } else {
            &[("xcolor", &[]), ("grabc", &[])]
        };
        for (cmd, args) in candidates {
            if let Ok(out) = Command::new(cmd)
                .args(*args)
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
            {
                if out.status.success() {
                    let stdout = String::from_utf8_lossy(&out.stdout);
                    if let Some(hex) = extract_hex_color(&stdout) {
                        return Ok(hex);
                    }
                    return Err("Nothing was selected.".into());
                }
                return Err("Nothing was selected.".into());
            }
        }
        Err(if wayland {
            "To pick a colour on Wayland, install hyprpicker.".into()
        } else {
            "To pick a colour on X11, install xcolor or grabc.".into()
        })
    }
}

/// Returns information about the focused window on Linux.
pub fn foreground_info() -> Option<LinuxForeground> {
    #[cfg(unix)]
    {
        unix_impl::foreground_info()
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// Reads PRIMARY selection and CLIPBOARD metadata (text, file URIs, image presence) on Linux.
pub fn read_clipboard_context() -> LinuxClipboard {
    #[cfg(unix)]
    {
        unix_impl::read_clipboard_context()
    }
    #[cfg(not(unix))]
    {
        LinuxClipboard::default()
    }
}

/// Toggles always-on-top / pinned state on the active window (Hyprland, Sway, i3, or X11 `wmctrl`).
pub fn toggle_pin_window(window_id: isize) -> Result<String, String> {
    #[cfg(unix)]
    {
        unix_impl::toggle_pin_window(window_id)
    }
    #[cfg(not(unix))]
    {
        let _ = window_id;
        Err("Pinning windows on Linux needs Hyprland, Sway, i3, or wmctrl (X11).".into())
    }
}

/// Activates `window_id` on X11 and sends Ctrl+V via `xdotool`. Returns false on Wayland or when
/// `xdotool` is not installed.
pub fn paste_plain_x11(window_id: isize) -> bool {
    #[cfg(unix)]
    {
        unix_impl::paste_plain_x11(window_id)
    }
    #[cfg(not(unix))]
    {
        let _ = window_id;
        false
    }
}

/// Picks a pixel color on Linux using `hyprpicker` (Wayland) or `xcolor`/`grabc` (X11).
pub fn pick_color_hex() -> Result<String, String> {
    #[cfg(unix)]
    {
        unix_impl::pick_color_hex()
    }
    #[cfg(not(unix))]
    {
        Err("To pick a colour on X11, install xcolor or grabc.".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_uri_list_and_gnome_copied_files_with_percent_encoding() {
        let gnome = "copy\nfile:///home/user/My%20Photos/caf%C3%A9.png\nfile://localhost/tmp/test%20file.zip\n";
        assert_eq!(
            parse_file_uris(gnome),
            vec![
                "/home/user/My Photos/café.png".to_string(),
                "/tmp/test file.zip".to_string(),
            ]
        );

        let uri_list = "# comment\nfile:///var/tmp/doc.pdf\nhttps://example.com\n";
        assert_eq!(parse_file_uris(uri_list), vec!["/var/tmp/doc.pdf"]);
    }

    #[test]
    fn detects_image_and_uri_mime_types() {
        let image_mimes = "TIMESTAMP\nTARGETS\nimage/png\nimage/bmp\n";
        assert!(has_image_mime(image_mimes));
        assert!(!has_uri_mime(image_mimes));

        let file_mimes = "x-special/gnome-copied-files\ntext/uri-list\nUTF8_STRING\n";
        assert!(!has_image_mime(file_mimes));
        assert!(has_uri_mime(file_mimes));
    }

    #[test]
    fn parses_hyprland_sway_and_xprop_windows() {
        let hypr =
            r#"{"pid": 4242, "title": "NomNom — VS Code", "class": "code-oss", "pinned": true}"#;
        assert_eq!(
            parse_hyprland_window(hypr),
            Some((4242, "NomNom — VS Code".into(), "code-oss".into(), true))
        );

        let sway = r#"{"nodes":[{"focused":false,"nodes":[{"focused":true,"pid":77,"name":"Downloads","app_id":"org.kde.dolphin","sticky":false}]}]}"#;
        assert_eq!(
            parse_sway_tree_focused(sway),
            Some((77, "Downloads".into(), "org.kde.dolphin".into(), false))
        );

        let xprop = "\
_NET_WM_NAME(UTF8_STRING) = \"Firefox — GitHub\"\n\
WM_CLASS(STRING) = \"Navigator\", \"firefox\"\n\
_NET_WM_STATE(ATOM) = _NET_WM_STATE_ABOVE, _NET_WM_STATE_FOCUSED\n\
_NET_WM_PID(CARDINAL) = 1999\n";
        assert_eq!(
            parse_xprop_output(xprop),
            (1999, "Firefox — GitHub".into(), "firefox".into(), true)
        );
    }

    #[test]
    fn classifies_linux_desktop_apps() {
        assert!(is_terminal_app("kitty", "kitty"));
        assert!(is_terminal_app("gnome-terminal-server", "Gnome-terminal"));
        assert!(is_file_manager_app("dolphin", "org.kde.dolphin"));
        assert!(is_file_manager_app("nautilus", "org.gnome.Nautilus"));
        assert!(is_browser_app("firefox", "firefox"));
        assert!(is_editor_app("zed-editor", "dev.zed.Zed"));
        assert!(is_desktop_app("plasmashell"));
        assert!(!is_terminal_app("firefox", "firefox"));
    }

    #[test]
    fn extracts_hex_color_from_picker_stdout() {
        assert_eq!(extract_hex_color("#FF8A3D\n"), Some("#ff8a3d".into()));
        assert_eq!(extract_hex_color("not a color"), None);
    }
}

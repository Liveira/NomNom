//! The small everyday tools: keep a window on top, paste without formatting, and clean the
//! tracking off a link. Each one is a shortcut that does one thing and says what it did.

use crate::i18n::{lang_of, tr};
use crate::state::AppState;
use crate::toast::{self, Toast};
use nomnom_core::links;
use tauri::{AppHandle, Manager};
use tauri_plugin_clipboard_manager::ClipboardExt;

fn say(app: &AppHandle, kind: &str, title: &str, body: &str) {
    let lang = lang_of(&app.state::<AppState>().settings.get());
    toast::show(
        app,
        Toast::new(kind, tr(lang, title), tr(lang, body)).opens("mini"),
    );
}

/// Keeps a specific window (captured before opening the wheel) above the others, or unpins it.
pub fn pin_hwnd(app: &AppHandle, hwnd: isize) {
    #[cfg(windows)]
    {
        let app = app.clone();
        std::thread::spawn(move || {
            let result = if hwnd != 0 {
                nomnom_win::window::toggle_topmost_hwnd(hwnd)
            } else {
                nomnom_win::window::toggle_topmost()
            };
            match result {
                Some(p) => {
                    let title: String = p.title.chars().take(80).collect();
                    let lang = lang_of(&app.state::<AppState>().settings.get());
                    let head = if p.on_top {
                        tr(lang, "Pinned on top")
                    } else {
                        tr(lang, "Not on top any more")
                    };
                    toast::show(&app, Toast::new("info", head, title).opens("mini"));
                }
                None => say(&app, "info", "NomNom", "There is no window to pin."),
            }
        });
    }
    #[cfg(not(windows))]
    {
        let app = app.clone();
        std::thread::spawn(
            move || match nomnom_linux::context::toggle_pin_window(hwnd) {
                Ok(msg) => say(&app, "info", "Window pin toggled", &msg),
                Err(msg) => say(&app, "info", "NomNom", &msg),
            },
        );
    }
}

/// Keeps the window that has the keyboard above the others, or lets it go back.
pub fn pin_top(app: &AppHandle) {
    pin_hwnd(app, 0);
}

/// Takes the tracking off `candidate` (when given) or the link on the clipboard.
pub fn clean_text(app: &AppHandle, candidate: Option<String>) {
    let text = match candidate.filter(|s| !s.trim().is_empty()) {
        Some(t) => t,
        None => match app.clipboard().read_text() {
            Ok(t) if !t.trim().is_empty() => t,
            _ => return say(app, "info", "NomNom", "The clipboard has no text."),
        },
    };
    match links::clean(&text) {
        Some(clean) => {
            crate::clipboard::suppress(1500);
            if app.clipboard().write_text(clean.clone()).is_ok() {
                say(app, "success", "Link cleaned", &clean);
            }
        }
        None => say(
            app,
            "info",
            "Link cleaned",
            "There was no tracking in the link on the clipboard.",
        ),
    }
}

/// Takes the tracking off the link on the clipboard.
pub fn clean_clipboard(app: &AppHandle) {
    clean_text(app, None);
}

/// Pastes clipboard text without formatting into `hwnd` (or the foreground window when `hwnd == 0`).
#[cfg(windows)]
pub fn paste_plain_into(app: &AppHandle, hwnd: isize) {
    let text = match app.clipboard().read_text() {
        Ok(t) if !t.is_empty() => t,
        _ => return say(app, "info", "NomNom", "The clipboard has no text."),
    };
    crate::clipboard::suppress(2500);
    if app.clipboard().write_text(text).is_err() {
        return;
    }
    std::thread::spawn(move || {
        nomnom_win::clipboard::wait_modifiers_released(1500);
        if hwnd != 0 {
            nomnom_win::clipboard::paste_into(hwnd);
        } else {
            nomnom_win::clipboard::press_paste();
        }
    });
}

#[cfg(not(windows))]
pub fn paste_plain_into(app: &AppHandle, hwnd: isize) {
    let text = match app.clipboard().read_text() {
        Ok(t) if !t.is_empty() => t,
        _ => return say(app, "info", "NomNom", "The clipboard has no text."),
    };
    crate::clipboard::suppress(2500);
    if app.clipboard().write_text(text).is_err() {
        return;
    }
    let app = app.clone();
    std::thread::spawn(move || {
        if !nomnom_linux::context::paste_plain_x11(hwnd) {
            say(
                &app,
                "success",
                "Plain text copied",
                "Press Ctrl+V to paste without formatting.",
            );
        }
    });
}

/// Pastes what is on the clipboard with no formatting: only its text.
#[cfg(windows)]
pub fn paste_plain(app: &AppHandle) {
    paste_plain_into(app, 0);
}

#[cfg(not(windows))]
pub fn paste_plain(app: &AppHandle) {
    paste_plain_into(app, 0);
}

/// Windows: takes the tracking off links as they are copied, when that is switched on.
#[cfg(windows)]
pub fn spawn(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut last = nomnom_win::clipboard::sequence();
        loop {
            if !app.state::<AppState>().settings.get().mini.clean_links_auto {
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                last = nomnom_win::clipboard::sequence();
                continue;
            }
            tokio::time::sleep(std::time::Duration::from_millis(700)).await;
            let seq = nomnom_win::clipboard::sequence();
            if seq == last {
                continue;
            }
            last = seq;
            if nomnom_win::clipboard::private_copy() {
                continue;
            }
            let Ok(text) = app.clipboard().read_text() else {
                continue;
            };
            if let Some(clean) = links::clean(&text) {
                crate::clipboard::suppress(1500);
                if app.clipboard().write_text(clean.clone()).is_ok() {
                    last = nomnom_win::clipboard::sequence();
                    say(&app, "success", "Link cleaned", &clean);
                }
            }
        }
    });
}

/// The button on the page: the same as the shortcut.
#[tauri::command]
pub fn mini_clean_now(app: AppHandle) {
    clean_clipboard(&app);
}

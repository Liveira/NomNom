use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tauri::{AppHandle, Manager, Runtime, WebviewUrl, WebviewWindowBuilder};

pub const MAIN: &str = "main";
static OPENING_MAIN: AtomicBool = AtomicBool::new(false);

/// Debug builds on Windows only: lets automated UI checks attach to WebView2 on a local port.
/// Compiled out of release builds, so shipped NOMNOM never opens a debugging port.
#[cfg(all(debug_assertions, windows))]
pub fn shared_webview_args<'a, R: Runtime, M: Manager<R>>(
    builder: WebviewWindowBuilder<'a, R, M>,
) -> WebviewWindowBuilder<'a, R, M> {
    // `NOMNOM_WEBVIEW_ARGS` lets a test try extra browser flags (memory experiments).
    let port = std::env::var("NOMNOM_DEBUG_PORT")
        .ok()
        .filter(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()));
    let extra = std::env::var("NOMNOM_WEBVIEW_ARGS").unwrap_or_default();
    if port.is_none() && extra.is_empty() {
        return builder;
    }
    let mut args = Vec::new();
    if let Some(port) = port {
        args.push(format!("--remote-debugging-port={port}"));
    }
    if !extra.contains("--disable-features=") {
        args.push("--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection".to_string());
    }
    if !extra.is_empty() {
        args.push(extra);
    }
    builder.additional_browser_args(&args.join(" "))
}

#[cfg(not(all(debug_assertions, windows)))]
pub fn shared_webview_args<'a, R: Runtime, M: Manager<R>>(
    builder: WebviewWindowBuilder<'a, R, M>,
) -> WebviewWindowBuilder<'a, R, M> {
    builder
}

fn focus_existing_main(app: &AppHandle) -> bool {
    if let Some(win) = app.get_webview_window(MAIN) {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
        return true;
    }
    false
}

fn build_main_window(app: &AppHandle) {
    if focus_existing_main(app) {
        return;
    }
    let builder = WebviewWindowBuilder::new(app, MAIN, WebviewUrl::App("index.html".into()))
        .title("NomNom")
        .inner_size(1040.0, 700.0)
        .min_inner_size(760.0, 520.0)
        // NomNom draws its own title bar (see TitleBar.svelte).
        .decorations(false)
        .center();

    if let Err(e) = shared_webview_args(builder).build() {
        tracing::error!("couldn't create the main window: {e}");
    }
}

/// Builds the main window directly during Tauri `.setup(...)` before the event loop begins.
pub fn open_main_at_startup(app: &AppHandle) {
    build_main_window(app);
}

/// Ensures the main window is created and focused, always building off the main UI thread so
/// calling this from any command or event callback can never deadlock WebView2 on Windows.
/// Returns `true` if the main window was already open.
pub async fn ensure_main_open(app: &AppHandle) -> bool {
    if focus_existing_main(app) {
        return true;
    }
    if OPENING_MAIN.swap(true, Ordering::SeqCst) {
        // Another task is already building the main window; wait briefly for it to appear.
        for _ in 0..40 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            if focus_existing_main(app) {
                return false;
            }
        }
        return false;
    }
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            OPENING_MAIN.store(false, Ordering::SeqCst);
        }
    }
    let _reset = Reset;
    let app_clone = app.clone();
    let _ = tokio::task::spawn_blocking(move || build_main_window(&app_clone)).await;
    false
}

/// Shows the main window, creating it asynchronously off the main thread if needed.
/// The window is destroyed when closed (not hidden), so a background-only NOMNOM carries no
/// WebView at all.
pub fn open_main(app: &AppHandle) {
    if focus_existing_main(app) {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let _ = ensure_main_open(&app).await;
    });
}

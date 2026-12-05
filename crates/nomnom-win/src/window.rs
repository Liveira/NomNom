//! Other programs' windows: inspecting the foreground window and keeping one above the rest.

use std::path::Path;
use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, HWND};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetForegroundWindow, GetWindowLongW, GetWindowTextW, GetWindowThreadProcessId,
    SetForegroundWindow, SetWindowPos, GWL_EXSTYLE, HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, WS_EX_TOPMOST,
};

/// What `toggle_topmost` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pinned {
    pub title: String,
    /// True when the window now stays on top.
    pub on_top: bool,
}

/// Snapshot of the window that currently has the keyboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForegroundInfo {
    pub hwnd: isize,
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

fn text_of(f: impl Fn(PWSTR, i32) -> i32) -> String {
    let mut buf = [0u16; 256];
    let n = f(PWSTR(buf.as_mut_ptr()), buf.len() as i32);
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// The desktop surface (where desktop icons can still be selected).
pub fn is_desktop(class: &str) -> bool {
    matches!(class, "Progman" | "WorkerW")
}

/// The desktop and the taskbar can't be pinned.
pub fn is_shell(class: &str) -> bool {
    is_desktop(class)
        || matches!(
            class,
            "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "NotifyIconOverflowWindow"
        )
}

/// Terminals where sending Ctrl+C would send SIGINT to a running command.
pub fn is_terminal_exe(exe_lower: &str) -> bool {
    matches!(
        exe_lower,
        "windowsterminal.exe"
            | "cmd.exe"
            | "powershell.exe"
            | "pwsh.exe"
            | "conhost.exe"
            | "alacritty.exe"
            | "wezterm-gui.exe"
            | "mintty.exe"
            | "kitty.exe"
            | "putty.exe"
            | "hyper.exe"
            | "tabby.exe"
            | "warp.exe"
            | "conemu64.exe"
            | "conemu.exe"
            | "cmder.exe"
    )
}

/// File managers (including Windows Explorer and Desktop).
pub fn is_file_manager(exe_lower: &str, class: &str) -> bool {
    class == "CabinetWClass"
        || is_desktop(class)
        || matches!(
            exe_lower,
            "files.exe"
                | "totalcmd.exe"
                | "totalcmd64.exe"
                | "dopus.exe"
                | "onecommander.exe"
                | "xyplorer.exe"
                | "freecommander.exe"
                | "doublecmd.exe"
        )
}

/// Web browsers.
pub fn is_browser_exe(exe_lower: &str) -> bool {
    matches!(
        exe_lower,
        "chrome.exe"
            | "msedge.exe"
            | "firefox.exe"
            | "brave.exe"
            | "opera.exe"
            | "vivaldi.exe"
            | "arc.exe"
            | "zen.exe"
            | "floorp.exe"
            | "librewolf.exe"
            | "waterfox.exe"
    )
}

/// Code and text editors / IDEs.
pub fn is_editor_exe(exe_lower: &str) -> bool {
    matches!(
        exe_lower,
        "code.exe"
            | "cursor.exe"
            | "windsurf.exe"
            | "devenv.exe"
            | "idea64.exe"
            | "rustrover64.exe"
            | "pycharm64.exe"
            | "webstorm64.exe"
            | "clion64.exe"
            | "sublime_text.exe"
            | "notepad++.exe"
            | "zed.exe"
            | "antigravity.exe"
    )
}

fn exe_name_for_hwnd(hwnd: HWND) -> String {
    // SAFETY: reads process image name with limited query rights and always closes the handle.
    unsafe {
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return String::new();
        }
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if !ok || len == 0 {
            return String::new();
        }
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        Path::new(&full)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    }
}

/// Returns details about the foreground window right now.
pub fn foreground_info() -> Option<ForegroundInfo> {
    // SAFETY: read-only window queries on the handle Windows returned.
    unsafe {
        let hwnd: HWND = GetForegroundWindow();
        if hwnd.0.is_null() {
            return None;
        }
        let class =
            text_of(|p, n| GetClassNameW(hwnd, std::slice::from_raw_parts_mut(p.0, n as usize)));
        let title =
            text_of(|p, n| GetWindowTextW(hwnd, std::slice::from_raw_parts_mut(p.0, n as usize)));
        let is_topmost = (GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0) != 0;
        let exe_name = exe_name_for_hwnd(hwnd);
        let exe_lower = exe_name.to_ascii_lowercase();
        Some(ForegroundInfo {
            hwnd: hwnd.0 as isize,
            title,
            is_shell: is_shell(&class),
            is_desktop: is_desktop(&class),
            is_terminal: is_terminal_exe(&exe_lower),
            is_file_manager: is_file_manager(&exe_lower, &class),
            is_browser: is_browser_exe(&exe_lower),
            is_editor: is_editor_exe(&exe_lower),
            class,
            exe_name,
            is_topmost,
        })
    }
}

/// Gives keyboard focus back to a previously captured window handle.
pub fn focus_window(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    // SAFETY: a stale handle simply causes SetForegroundWindow to return false.
    unsafe {
        let _ = SetForegroundWindow(HWND(hwnd as *mut _));
    }
}

/// Puts a specific window above the rest, or lets it go back to normal.
pub fn toggle_topmost_hwnd(raw: isize) -> Option<Pinned> {
    if raw == 0 {
        return None;
    }
    // SAFETY: plain window calls on the handle Windows gave; a window that closes meanwhile just fails.
    unsafe {
        let hwnd = HWND(raw as *mut _);
        let class =
            text_of(|p, n| GetClassNameW(hwnd, std::slice::from_raw_parts_mut(p.0, n as usize)));
        if class.is_empty() || is_shell(&class) {
            return None;
        }
        let title =
            text_of(|p, n| GetWindowTextW(hwnd, std::slice::from_raw_parts_mut(p.0, n as usize)));
        let now = (GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0) != 0;
        SetWindowPos(
            hwnd,
            if now { HWND_NOTOPMOST } else { HWND_TOPMOST },
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        )
        .ok()?;
        Some(Pinned {
            title: if title.trim().is_empty() {
                class
            } else {
                title
            },
            on_top: !now,
        })
    }
}

/// Puts the window in front of the rest, or lets it go back to normal. Acts on the window that has
/// the keyboard now. `None` when there is none, or it is part of the desktop.
pub fn toggle_topmost() -> Option<Pinned> {
    // SAFETY: reads foreground HWND and delegates to toggle_topmost_hwnd.
    let raw = unsafe { GetForegroundWindow().0 as isize };
    toggle_topmost_hwnd(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_desktop_and_taskbar_are_not_windows_to_pin() {
        assert!(is_shell("Progman"));
        assert!(is_shell("Shell_TrayWnd"));
        assert!(!is_shell("Notepad"));
    }

    #[test]
    fn terminals_browsers_and_file_managers_are_recognised() {
        assert!(is_terminal_exe("windowsterminal.exe"));
        assert!(is_terminal_exe("pwsh.exe"));
        assert!(!is_terminal_exe("chrome.exe"));

        assert!(is_file_manager("explorer.exe", "CabinetWClass"));
        assert!(is_file_manager("explorer.exe", "Progman"));
        assert!(is_file_manager("files.exe", "WinUIDesktopWin32WindowClass"));
        assert!(!is_file_manager("notepad.exe", "Notepad"));

        assert!(is_browser_exe("firefox.exe"));
        assert!(is_browser_exe("msedge.exe"));
        assert!(is_editor_exe("code.exe"));
    }
}

//! The Windows side of the clipboard history: noticing that the clipboard changed, leaving out what
//! a password manager marked as private, and pasting into the window that was in front.

use windows::core::w;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::DataExchange::{
    CloseClipboard, GetClipboardData, GetClipboardSequenceNumber, IsClipboardFormatAvailable,
    OpenClipboard, RegisterClipboardFormatW,
};
use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
    VIRTUAL_KEY, VK_C, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT, VK_V,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, SetForegroundWindow};

/// A number that changes every time anything is copied. Cheap enough to read many times a second.
pub fn sequence() -> u32 {
    // SAFETY: no arguments, no side effects.
    unsafe { GetClipboardSequenceNumber() }
}

/// Did the program that copied this ask not to be recorded (password managers do)?
pub fn private_copy() -> bool {
    // SAFETY: only reads whether a registered format is on the clipboard.
    unsafe {
        let id = RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing"));
        id != 0 && IsClipboardFormatAvailable(id).is_ok()
    }
}

/// Standard Win32 clipboard formats used for context detection.
const CF_BITMAP: u32 = 2;
const CF_DIB: u32 = 8;
const CF_HDROP: u32 = 15;
const MAX_DROPPED_FILES: u32 = 500;

/// Does the clipboard currently hold an image (e.g. a screenshot)?
pub fn has_image() -> bool {
    // SAFETY: only queries format availability on the clipboard.
    unsafe {
        IsClipboardFormatAvailable(CF_DIB).is_ok()
            || IsClipboardFormatAvailable(CF_BITMAP).is_ok()
    }
}

/// Does the clipboard currently hold a file/folder drop list (`CF_HDROP`)?
pub fn has_files() -> bool {
    // SAFETY: only queries format availability on the clipboard.
    unsafe { IsClipboardFormatAvailable(CF_HDROP).is_ok() }
}

/// Reads the file/folder paths currently on the Windows clipboard (`CF_HDROP`).
/// Returns an empty list if there are no files or the clipboard is busy.
pub fn read_files() -> Vec<String> {
    if !has_files() {
        return Vec::new();
    }
    // Explorer or another app may briefly hold the clipboard right after Ctrl+C.
    let mut opened = false;
    for _ in 0..6 {
        // SAFETY: passing NULL HWND opens the clipboard for the current task.
        if unsafe { OpenClipboard(HWND(std::ptr::null_mut())) }.is_ok() {
            opened = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    if !opened {
        return Vec::new();
    }
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            // SAFETY: paired with a successful OpenClipboard above.
            let _ = unsafe { CloseClipboard() };
        }
    }
    let _guard = Guard;

    // SAFETY: clipboard is open and CF_HDROP handle belongs to the clipboard until CloseClipboard.
    unsafe {
        let Ok(handle) = GetClipboardData(CF_HDROP) else {
            return Vec::new();
        };
        if handle.0.is_null() {
            return Vec::new();
        }
        let hdrop = HDROP(handle.0);
        let count = DragQueryFileW(hdrop, 0xFFFF_FFFF, None).min(MAX_DROPPED_FILES);
        let mut out = Vec::with_capacity(count as usize);
        for i in 0..count {
            let len = DragQueryFileW(hdrop, i, None);
            if len == 0 {
                continue;
            }
            let mut buf = vec![0u16; (len as usize) + 1];
            let written = DragQueryFileW(hdrop, i, Some(&mut buf));
            if written > 0 {
                out.push(String::from_utf16_lossy(&buf[..written as usize]));
            }
        }
        out
    }
}

/// The window in front now, to give it back the keyboard later.
pub fn foreground() -> isize {
    // SAFETY: returns a handle or null.
    unsafe { GetForegroundWindow().0 as isize }
}

fn key(code: VIRTUAL_KEY, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: code,
                wScan: 0,
                dwFlags: if up {
                    KEYEVENTF_KEYUP
                } else {
                    Default::default()
                },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

/// Presses Ctrl+V in whatever window has the keyboard.
pub fn press_paste() {
    let inputs = [
        key(VK_CONTROL, false),
        key(VK_V, false),
        key(VK_V, true),
        key(VK_CONTROL, true),
    ];
    // SAFETY: the array is valid for the call and the size is that of one INPUT.
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

/// Presses Ctrl+C in whatever window has the keyboard.
pub fn press_copy() {
    let inputs = [
        key(VK_CONTROL, false),
        key(VK_C, false),
        key(VK_C, true),
        key(VK_CONTROL, true),
    ];
    // SAFETY: the array is valid for the call and the size is that of one INPUT.
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

/// Are Ctrl, Alt, Shift or Windows held down right now?
pub fn modifiers_down() -> bool {
    // SAFETY: only reads key state.
    unsafe {
        [VK_CONTROL, VK_MENU, VK_SHIFT, VK_LWIN, VK_RWIN]
            .iter()
            .any(|k| (GetAsyncKeyState(i32::from(k.0)) as u16) & 0x8000 != 0)
    }
}

/// Waits (at most `max_ms`) until the person lets go of the keys of a shortcut, so that a Ctrl+C
/// sent after it isn't read as Ctrl+Alt+C. Returns whether they were released.
pub fn wait_modifiers_released(max_ms: u64) -> bool {
    let start = std::time::Instant::now();
    while modifiers_down() {
        if start.elapsed().as_millis() as u64 > max_ms {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    true
}

/// Puts `window` (from `foreground()`) back in front, then pastes into it.
pub fn paste_into(window: isize) {
    if window != 0 {
        // SAFETY: a stale handle just makes the call fail.
        unsafe {
            let _ = SetForegroundWindow(HWND(window as *mut _));
        }
    }
    std::thread::sleep(std::time::Duration::from_millis(120));
    press_paste();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sequence_number_is_readable_and_a_private_copy_is_not_assumed() {
        let a = sequence();
        assert_eq!(a, sequence(), "nothing copied in between");
        let _ = private_copy();
        let _ = foreground();
    }
}

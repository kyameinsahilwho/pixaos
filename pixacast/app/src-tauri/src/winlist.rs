//! Titles of the top-level app windows, for "Cast a window" (the sender's `--window TITLE` matches the
//! exact title first, then a case-insensitive substring). Same filter as the Alt+Tab list, roughly:
//! visible, titled, unowned, not a tool window, not cloaked (other virtual desktops, suspended UWP), and
//! not PixaCast itself.

use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM};
use windows_sys::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindow, GetWindowLongW, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
    GWL_EXSTYLE, GW_OWNER, WS_EX_TOOLWINDOW,
};

unsafe extern "system" fn collect(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let out = &mut *(lparam as *mut Vec<String>);
    if IsWindowVisible(hwnd) == 0 || !GetWindow(hwnd, GW_OWNER).is_null() {
        return 1;
    }
    if (GetWindowLongW(hwnd, GWL_EXSTYLE) as u32) & WS_EX_TOOLWINDOW != 0 {
        return 1;
    }
    let mut cloaked = 0u32;
    if DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED as u32, &mut cloaked as *mut u32 as *mut _, 4) == 0 && cloaked != 0 {
        return 1;
    }
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, &mut pid);
    if pid == std::process::id() {
        return 1;
    }
    let len = GetWindowTextLengthW(hwnd);
    if len <= 0 {
        return 1;
    }
    let mut buf = vec![0u16; len as usize + 1];
    let n = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
    let title = String::from_utf16_lossy(&buf[..n.max(0) as usize]).trim().to_string();
    if !title.is_empty() && title != "Program Manager" && title != "Windows Input Experience" {
        out.push(title);
    }
    1
}

pub fn list() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    unsafe { EnumWindows(Some(collect), &mut out as *mut Vec<String> as LPARAM) };
    let mut seen = std::collections::HashSet::new();
    out.retain(|t| seen.insert(t.clone()));
    out
}

#[tauri::command]
pub async fn list_windows() -> Vec<String> {
    tauri::async_runtime::spawn_blocking(list).await.unwrap_or_default()
}

#[cfg(test)]
mod tests {
    #[test]
    fn lists_without_panicking() {
        let l = super::list();
        assert!(l.iter().all(|t| !t.is_empty()));
    }
}

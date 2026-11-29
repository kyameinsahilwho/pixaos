//! WGC "keep-alive" pixel. Windows.Graphics.Capture (ffmpeg gfxcapture) delivers a frame
//! only when the desktop changes, and ffmpeg's CFR stage (and our AUD splitter) can only
//! release a frame once the *next* one arrives. On a static screen (a slide after a page
//! flip) the last change was therefore held back for seconds (measured: 2.6 s). This
//! thread owns a 2x2 px, click-through, no-activate, topmost layered window in the
//! primary monitor's top-left corner whose alpha toggles between 1/255 and 2/255 every
//! 15 ms. That forces DWM to compose a new frame continuously, so WGC runs at its
//! max_framerate; the pixel change is invisible (at most 2/255 blend of 2 px).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use windows::core::w;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

unsafe extern "system" fn wndproc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    DefWindowProcW(h, m, w, l)
}

pub fn spawn(stop: Arc<AtomicBool>) -> JoinHandle<()> {
    thread::Builder::new()
        .name("wgc-keepalive".into())
        .spawn(move || unsafe {
            let hinst = match GetModuleHandleW(None) {
                Ok(h) => h,
                Err(_) => return,
            };
            let class = w!("PixaCastKeepAlive");
            let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: hinst.into(), lpszClassName: class, ..Default::default() };
            RegisterClassW(&wc);
            let ex = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE;
            let hwnd = match CreateWindowExW(ex, class, w!(""), WS_POPUP, 0, 0, 2, 2, None, None, Some(hinst.into()), None) {
                Ok(h) => h,
                Err(e) => {
                    eprintln!("keepalive: cannot create window: {}", e);
                    return;
                }
            };
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 1, LWA_ALPHA);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let mut k = 0u8;
            let mut msg = MSG::default();
            while !stop.load(Ordering::Relaxed) {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&msg);
                }
                k ^= 1;
                let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 1 + k, LWA_ALPHA);
                thread::sleep(Duration::from_millis(15));
            }
            let _ = DestroyWindow(hwnd);
        })
        .expect("spawn keepalive")
}

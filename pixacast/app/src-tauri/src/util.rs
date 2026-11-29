//! Small Win32 helpers: wide strings, theme, process clock, single instance, job object.
//! Single instance is trimmed from the rusty-apps template (util.rs): PixaCast never elevates, so the
//! startup-prompt / takeover parts are gone.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, Ordering};

pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;
pub const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

/// UTF-16, NUL-terminated.
pub fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

#[allow(dead_code)]
pub fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Whether Windows apps are set to the light theme (`AppsUseLightTheme`). `None` if the value is missing.
pub fn system_uses_light_theme() -> Option<bool> {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
    let key = wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let value = wide("AppsUseLightTheme");
    let mut data = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    let err = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            &mut data as *mut u32 as *mut std::ffi::c_void,
            &mut size,
        )
    };
    (err == 0).then_some(data != 0)
}

/// Milliseconds between this process being created and now (covers loader time before `main`).
pub fn ms_since_process_created() -> Option<f64> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut created, mut exited, mut kernel, mut user, mut now) = (zero, zero, zero, zero, zero);
    let ok = unsafe { GetProcessTimes(GetCurrentProcess(), &mut created, &mut exited, &mut kernel, &mut user) };
    if ok == 0 {
        return None;
    }
    unsafe { GetSystemTimePreciseAsFileTime(&mut now) };
    let t = |f: FILETIME| (f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64;
    Some(t(now).saturating_sub(t(created)) as f64 / 10_000.0)
}

// ------------------------------------------------------------------------------------ job object
//
// Every sender process is put in one job with KILL_ON_JOB_CLOSE: when PixaCast exits for any reason
// (crash and Task Manager included) Windows closes the job handle and the sender dies with it, so a
// cast can never keep running without a window to stop it.

static JOB: std::sync::OnceLock<usize> = std::sync::OnceLock::new();

fn job() -> usize {
    *JOB.get_or_init(|| unsafe {
        use windows_sys::Win32::System::JobObjects::{
            CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };
        let h = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if h.is_null() {
            return 0;
        }
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok = SetInformationJobObject(
            h,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const std::ffi::c_void,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        if ok == 0 {
            // A job without kill-on-close would only pretend to protect us: don't use it.
            windows_sys::Win32::Foundation::CloseHandle(h);
            return 0;
        }
        h as usize
    })
}

/// Put a child process in the kill-on-close job. False if Windows refused (the child then still runs,
/// and is killed explicitly on Stop and on exit).
pub fn assign_to_job(process: std::os::windows::io::RawHandle) -> bool {
    let j = job();
    if j == 0 {
        return false;
    }
    unsafe { windows_sys::Win32::System::JobObjects::AssignProcessToJobObject(j as _, process as _) != 0 }
}

// ------------------------------------------------------------------------- graceful stop
//
// The sender ends a cast cleanly (BYE to the projector, encoder flushed) from its console control
// handler, which accepts any control event. It runs with CREATE_NO_WINDOW (its own hidden console) and
// CREATE_NEW_PROCESS_GROUP, so it can be sent Ctrl+Break by process group: unlike Ctrl+C, Ctrl+Break can't
// be switched off by an "ignore Ctrl+C" flag inherited from whatever started PixaCast. A process can only
// signal the console it is attached to, so a short-lived copy of this exe (`--send-ctrl-c <pid>`) detaches
// from its own console, attaches to the sender's and raises Ctrl+Break for the sender's group. That keeps
// the GUI process's own console state untouched.

pub const SEND_CTRL_C_ARG: &str = "--send-ctrl-c";

unsafe extern "system" fn swallow_ctrl(_t: u32) -> windows_sys::Win32::Foundation::BOOL {
    1
}

/// Body of the `--send-ctrl-c <pid>` helper mode. Returns the process exit code.
pub fn send_ctrl_c_mode(pid: u32) -> i32 {
    use windows_sys::Win32::System::Console::{AttachConsole, FreeConsole, GenerateConsoleCtrlEvent, SetConsoleCtrlHandler, CTRL_BREAK_EVENT};
    unsafe {
        FreeConsole();
        if AttachConsole(pid) == 0 {
            return 2;
        }
        // The event targets the sender's process group only, but should it ever reach this helper,
        // the helper must survive it and report success.
        SetConsoleCtrlHandler(Some(swallow_ctrl), 1);
        let ok = GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, pid) != 0;
        // Give the event a moment to be dispatched before this console reference goes away.
        std::thread::sleep(std::time::Duration::from_millis(50));
        FreeConsole();
        if ok {
            0
        } else {
            3
        }
    }
}

/// Clear an inherited "ignore Ctrl+C" flag (harmless; Stop uses Ctrl+Break, which that flag can't block).
pub fn allow_ctrl_c_in_children() {
    unsafe {
        windows_sys::Win32::System::Console::SetConsoleCtrlHandler(None, 0);
    }
}

/// Ask the console process `pid` (started with CREATE_NEW_PROCESS_GROUP) to stop as if Ctrl+Break was
/// pressed. True if the event was raised. Gives up (false) at `deadline`.
pub fn request_ctrl_c(pid: u32, deadline: std::time::Instant) -> bool {
    use std::os::windows::process::CommandExt;
    let Ok(exe) = std::env::current_exe() else { return false };
    let child = std::process::Command::new(exe)
        .args([SEND_CTRL_C_ARG, &pid.to_string()])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
    match child {
        Ok(mut c) => loop {
            match c.try_wait() {
                Ok(Some(s)) => return s.success(),
                Ok(None) if std::time::Instant::now() < deadline => std::thread::sleep(std::time::Duration::from_millis(10)),
                _ => {
                    let _ = c.kill();
                    let _ = c.wait();
                    return false;
                }
            }
        },
        Err(_) => false,
    }
}

/// Debug test child for `--selftest-ctrlc`: behaves like the sender's control handler (any event sets a
/// flag, then a clean exit 0). Exits 1 if nothing arrives within 30 s.
#[cfg(debug_assertions)]
pub fn ctrl_child_mode() -> i32 {
    use std::sync::atomic::AtomicBool;
    static GOT: AtomicBool = AtomicBool::new(false);
    unsafe extern "system" fn h(_t: u32) -> windows_sys::Win32::Foundation::BOOL {
        GOT.store(true, std::sync::atomic::Ordering::SeqCst);
        1
    }
    unsafe { windows_sys::Win32::System::Console::SetConsoleCtrlHandler(Some(h), 1) };
    for _ in 0..3000 {
        if GOT.load(std::sync::atomic::Ordering::SeqCst) {
            return 0;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    1
}

// ---------------------------------------------------------------------------------------------
// Single instance
//
// The first PixaCast in a session holds a named mutex. A second launch finds the main window by its
// class name, asks it (through a registered window message) to come forward, and exits before any
// WebView2 work starts.

const INSTANCE_MUTEX: &str =
    if cfg!(debug_assertions) { r"Local\com.pixaos.pixacast.instance.debug" } else { r"Local\com.pixaos.pixacast.instance" };
/// Window class of the main window, so another launch can find it with `FindWindowW`.
pub const MAIN_WINDOW_CLASS: &str = if cfg!(debug_assertions) { "PixaCastMainWindowDebug" } else { "PixaCastMainWindow" };
const ACTIVATE_MESSAGE: &str = "com.pixaos.pixacast.activate";
const ACTIVATE_ACK: isize = 0x5058_4341; // "PXCA"
const ACTIVATE_CLOSING: isize = 0x5058_4358; // "PXCX"

static CLOSING: AtomicBool = AtomicBool::new(false);

/// True if this process should run as the single instance; false if another one already runs.
pub fn claim_single_instance() -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS};
    use windows_sys::Win32::System::Threading::CreateMutexW;
    let name = wide(INSTANCE_MUTEX);
    let h = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
    let err = unsafe { GetLastError() };
    if h.is_null() {
        return err != ERROR_ACCESS_DENIED;
    }
    if err == ERROR_ALREADY_EXISTS {
        unsafe { CloseHandle(h) };
        return false;
    }
    // The handle stays open for the life of the process; Windows releases it on exit.
    true
}

fn activate_message() -> u32 {
    use windows_sys::Win32::UI::WindowsAndMessaging::RegisterWindowMessageW;
    let name = wide(ACTIVATE_MESSAGE);
    unsafe { RegisterWindowMessageW(name.as_ptr()) }
}

/// Another PixaCast holds the mutex: bring its window forward. True = this launch should exit; false =
/// the other instance went away and this process now holds the mutex. Polls up to 10 s (the other one
/// may still be starting or closing), then starts anyway: nothing on screen is worse than two windows.
pub fn defer_to_existing_instance() -> bool {
    let class = wide(MAIN_WINDOW_CLASS);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let h = unsafe { windows_sys::Win32::UI::WindowsAndMessaging::FindWindowW(class.as_ptr(), std::ptr::null()) };
        if !h.is_null() && activate_window(h) {
            return true;
        }
        if claim_single_instance() {
            return false;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

fn activate_window(hwnd: windows_sys::Win32::Foundation::HWND) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, SendMessageTimeoutW,
        SetForegroundWindow, ShowWindow, SMTO_ABORTIFHUNG, SW_RESTORE,
    };
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid != 0 {
            AllowSetForegroundWindow(pid);
        }
        let mut answer = 0usize;
        let sent = SendMessageTimeoutW(hwnd, activate_message(), 0, 0, SMTO_ABORTIFHUNG, 3000, &mut answer);
        if sent != 0 && answer as isize == ACTIVATE_ACK {
            return true;
        }
        if (sent != 0 && answer as isize == ACTIVATE_CLOSING) || IsWindow(hwnd) == 0 {
            return false;
        }
        if IsWindowVisible(hwnd) != 0 {
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            }
            SetForegroundWindow(hwnd);
        }
    }
    true
}

/// From now on another launch is told this window is going away and waits for the mutex instead.
pub fn note_main_window_closing() {
    CLOSING.store(true, Ordering::SeqCst);
}

/// Let another launch bring `hwnd` (the main window) forward. Call on the window's own thread.
pub fn install_activation_handler(hwnd: usize) {
    use windows_sys::Win32::UI::Shell::SetWindowSubclass;
    let hwnd = hwnd as windows_sys::Win32::Foundation::HWND;
    let msg = activate_message();
    if hwnd.is_null() || msg == 0 {
        return;
    }
    unsafe {
        SetWindowSubclass(hwnd, Some(activation_proc), 0x5058, msg as usize);
    }
}

unsafe extern "system" fn activation_proc(
    hwnd: windows_sys::Win32::Foundation::HWND,
    msg: u32,
    wparam: windows_sys::Win32::Foundation::WPARAM,
    lparam: windows_sys::Win32::Foundation::LPARAM,
    _id: usize,
    activate_msg: usize,
) -> windows_sys::Win32::Foundation::LRESULT {
    use windows_sys::Win32::UI::Shell::DefSubclassProc;
    use windows_sys::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindowVisible, SetForegroundWindow, ShowWindow, SW_RESTORE};
    if msg == activate_msg as u32 {
        if CLOSING.load(Ordering::SeqCst) {
            return ACTIVATE_CLOSING;
        }
        if IsWindowVisible(hwnd) != 0 {
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            }
            SetForegroundWindow(hwnd);
        }
        return ACTIVATE_ACK;
    }
    DefSubclassProc(hwnd, msg, wparam, lparam)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_roundtrip() {
        assert_eq!(from_wide(&wide("PixaCast")), "PixaCast");
        assert_eq!(*wide("").last().unwrap(), 0);
    }

    #[test]
    fn process_clock() {
        let ms = ms_since_process_created().expect("process times");
        assert!(ms > 0.0 && ms < 3_600_000.0, "{ms}");
        let _ = system_uses_light_theme();
    }
}

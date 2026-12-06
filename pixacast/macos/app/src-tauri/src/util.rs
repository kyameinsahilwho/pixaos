//! POSIX / macOS helpers: timestamps, appearance detection, Mac computer name,
//! graceful SIGINT stop for the sender, and single-instance flock.

use std::fs::File;
use std::os::unix::io::AsRawFd;
use std::process::Command;
use std::sync::OnceLock;

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Whether macOS is currently set to light appearance.
/// `defaults read -g AppleInterfaceStyle` exits 0 and prints "Dark" in dark mode,
/// and exits non-zero in light mode.
pub fn system_uses_light_theme() -> Option<bool> {
    #[cfg(target_os = "macos")]
    {
        match Command::new("defaults").args(["read", "-g", "AppleInterfaceStyle"]).output() {
            Ok(out) if out.status.success() => {
                let s = String::from_utf8_lossy(&out.stdout);
                Some(!s.trim().eq_ignore_ascii_case("dark"))
            }
            Ok(_) => Some(true),
            Err(_) => None,
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

pub fn computer_name() -> String {
    #[cfg(target_os = "macos")]
    if let Ok(out) = Command::new("scutil").args(["--get", "ComputerName"]).output() {
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !s.is_empty() {
            return s;
        }
    }
    if let Ok(out) = Command::new("hostname").arg("-s").output() {
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !s.is_empty() {
            return s;
        }
    }
    std::env::var("HOSTNAME").unwrap_or_else(|_| "Mac".into())
}

/// Ask the sender process `pid` to stop cleanly via SIGINT (it sends BYE and exits).
pub fn request_stop(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    unsafe { libc::kill(pid as libc::pid_t, libc::SIGINT) == 0 }
}

// ------------------------------------------------------------------------------- single instance

static LOCK_FILE: OnceLock<File> = OnceLock::new();

/// Claim an exclusive non-blocking flock so only one PixaCast instance runs per user session.
/// The kernel automatically releases the lock on exit or crash.
pub fn claim_single_instance() -> bool {
    let lock_name = if cfg!(debug_assertions) {
        "com.pixaos.pixacast.debug.lock"
    } else {
        "com.pixaos.pixacast.lock"
    };
    let path = std::env::temp_dir().join(lock_name);
    let Ok(f) = std::fs::OpenOptions::new().create(true).read(true).write(true).open(path) else {
        return true;
    };
    let rc = unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        let _ = LOCK_FILE.set(f);
        true
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_and_name() {
        assert!(now_ms() > 1_700_000_000_000);
        assert!(!computer_name().is_empty());
    }
}

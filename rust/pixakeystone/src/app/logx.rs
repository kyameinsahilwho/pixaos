//! Event-only log: <dir>/pixaks.log, rotated at 64 KiB (one .1 copy). Never written per poll.
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_s() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

pub fn log(msg: &str) {
    let path = super::paths::log();
    if let Ok(md) = fs::metadata(&path) {
        if md.len() > 64 * 1024 {
            let _ = fs::rename(&path, path.with_extension("log.1"));
        }
    }
    let mut o = OpenOptions::new();
    o.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    if let Ok(mut f) = o.open(&path) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = f.set_permissions(fs::Permissions::from_mode(0o600));
        }
        let _ = writeln!(f, "{} [{}] {}", now_s(), super::sys::pid(), msg);
    }
}

//! System properties through /system/bin/getprop and setprop (no bionic in a static musl binary).
use std::io;
use std::process::{Command, Stdio};

const GETPROP: &str = "/system/bin/getprop";
const SETPROP: &str = "/system/bin/setprop";

fn run(cmd: &str, args: &[&str]) -> io::Result<String> {
    let out = Command::new(cmd).args(args).stdin(Stdio::null()).stderr(Stdio::null()).output()?;
    if !out.status.success() {
        return Err(io::Error::new(io::ErrorKind::Other, format!("{cmd} {:?} failed: {}", args, out.status)));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

pub fn get(key: &str) -> io::Result<String> {
    let s = run(GETPROP, &[key])?;
    Ok(s.strip_suffix('\n').unwrap_or(&s).to_string())
}

pub fn get_or_empty(key: &str) -> String {
    get(key).unwrap_or_default()
}

/// Full listing.
pub fn all() -> io::Result<Vec<(String, String)>> {
    let text = run(GETPROP, &[])?;
    let v = pixaks::parse::parse_getprop_listing(&text);
    if v.is_empty() {
        return Err(io::Error::new(io::ErrorKind::Other, "empty getprop listing"));
    }
    Ok(v)
}

pub fn set(key: &str, val: &str) -> io::Result<()> {
    run(SETPROP, &[key, val]).map(|_| ())
}

/// Shell helper for the few things only a shell tool can tell (dumpsys, logcat).
pub fn sh(cmdline: &str) -> io::Result<String> {
    run("/system/bin/sh", &["-c", cmdline])
}

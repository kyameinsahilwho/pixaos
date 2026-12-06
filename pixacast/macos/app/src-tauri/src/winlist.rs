//! Titles of visible macOS application windows, for "Cast a window" (`--window TITLE`).
//! Queries System Events via `osascript`, excluding PixaCast itself.

use std::collections::HashSet;
#[cfg(target_os = "macos")]
use std::process::Command;

pub fn parse_window_list(raw: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty() || t == "PixaCast" || t.ends_with(" — PixaCast") {
            continue;
        }
        if seen.insert(t.to_string()) {
            out.push(t.to_string());
        }
    }
    out
}

#[cfg(target_os = "macos")]
pub fn list() -> Vec<String> {
    let script = r#"
tell application "System Events"
  set outList to ""
  repeat with p in (application processes whose visible is true)
    try
      set pname to name of p
      if pname is not "PixaCast" and pname is not "pixacast-app" then
        repeat with w in windows of p
          try
            set wname to name of w
            if wname is not "" then
              set outList to outList & wname & " — " & pname & linefeed
            end if
          end try
        end repeat
      end if
    end try
  end repeat
  return outList
end tell
"#;
    Command::new("osascript")
        .args(["-e", script])
        .output()
        .ok()
        .map(|o| parse_window_list(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or_default()
}

#[cfg(not(target_os = "macos"))]
pub fn list() -> Vec<String> {
    Vec::new()
}

#[tauri::command]
pub async fn list_windows() -> Vec<String> {
    tauri::async_runtime::spawn_blocking(list).await.unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_dedups_windows() {
        let raw = "Safari — Safari\nPixaCast\nNotes — Notes\nSafari — Safari\nMain — PixaCast\n";
        assert_eq!(parse_window_list(raw), vec!["Safari — Safari", "Notes — Notes"]);
    }

    #[test]
    fn lists_without_panicking() {
        let l = list();
        assert!(l.iter().all(|t| !t.is_empty()));
    }
}

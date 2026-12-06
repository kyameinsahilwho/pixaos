//! macOS platform helpers: AVFoundation device discovery, window crop lookup,
//! Mac computer name, and persistent sender ID path.

use std::path::PathBuf;
use std::process::Command;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AvfDevices {
    /// Video devices whose name starts with "Capture screen" (index, name).
    pub screens: Vec<(u32, String)>,
    /// All audio input devices (index, name).
    pub audio: Vec<(u32, String)>,
}

/// Parse `ffmpeg -f avfoundation -list_devices true -i ""` stderr output.
pub fn parse_avfoundation_devices(stderr: &str) -> AvfDevices {
    let mut out = AvfDevices::default();
    let mut section = 0u8; // 1 = video, 2 = audio
    for raw in stderr.lines() {
        let line = raw.trim();
        if line.contains("AVFoundation video devices:") {
            section = 1;
            continue;
        }
        if line.contains("AVFoundation audio devices:") {
            section = 2;
            continue;
        }
        if section == 0 {
            continue;
        }
        // Format: `[AVFoundation indev @ 0x...] [0] Capture screen 0`
        if let Some(idx_pos) = line.rfind("] [") {
            let after = &line[idx_pos + 3..];
            if let Some((num_s, rest)) = after.split_once(']') {
                if let Ok(idx) = num_s.trim().parse::<u32>() {
                    let name = rest.trim().to_string();
                    if section == 1 {
                        if name.to_ascii_lowercase().contains("capture screen") {
                            out.screens.push((idx, name));
                        }
                    } else if section == 2 {
                        out.audio.push((idx, name));
                    }
                }
            }
        }
    }
    out
}

/// Query ffmpeg on macOS for available AVFoundation screen & audio devices.
pub fn probe_avfoundation_devices(ffmpeg: &str) -> AvfDevices {
    let out = Command::new(ffmpeg)
        .args(["-hide_banner", "-f", "avfoundation", "-list_devices", "true", "-i", ""])
        .output();
    match out {
        Ok(o) => parse_avfoundation_devices(&String::from_utf8_lossy(&o.stderr)),
        Err(_) => AvfDevices::default(),
    }
}

/// Pick the AVFoundation video device index for `--monitor N` (defaults to first "Capture screen", or 1).
pub fn pick_screen_index(devs: &AvfDevices, monitor: u32) -> u32 {
    if let Some((idx, _)) = devs.screens.get(monitor as usize) {
        return *idx;
    }
    if let Some((idx, _)) = devs.screens.first() {
        return *idx;
    }
    // Typical macOS layout: [0] FaceTime HD Camera, [1] Capture screen 0
    1 + monitor
}

/// Auto-detect a virtual loopback audio device (BlackHole, Soundflower, Loopback, VB-Cable).
pub fn pick_loopback_audio(devs: &AvfDevices) -> Option<(u32, String)> {
    const PATTERNS: &[&str] = &["blackhole", "loopback", "soundflower", "vb-cable", "existential"];
    for pat in PATTERNS {
        if let Some((idx, name)) = devs.audio.iter().find(|(_, n)| n.to_ascii_lowercase().contains(pat)) {
            return Some((*idx, name.clone()));
        }
    }
    None
}

/// Window crop rectangle in capture pixels: (x, y, width, height).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CropRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// Parse `"x, y, w, h"` (in points) and scale by display backing factor (e.g. 2 for Retina).
#[allow(dead_code)]
pub fn parse_window_bounds(raw: &str, scale: f64) -> Option<CropRect> {
    let parts: Vec<f64> = raw
        .trim()
        .split(',')
        .filter_map(|s| s.trim().parse::<f64>().ok())
        .collect();
    if parts.len() != 4 {
        return None;
    }
    let scale = if scale.is_finite() && scale >= 1.0 { scale } else { 1.0 };
    let x = (parts[0] * scale).round().max(0.0) as i32;
    let y = (parts[1] * scale).round().max(0.0) as i32;
    let w = ((parts[2] * scale).round() as i32) & !1; // even dimensions for NV12
    let h = ((parts[3] * scale).round() as i32) & !1;
    if w >= 64 && h >= 64 {
        Some(CropRect { x, y, w, h })
    } else {
        None
    }
}

/// Find the bounding rectangle of a visible macOS window matching `title` (exact first, then substring).
#[cfg(target_os = "macos")]
pub fn find_window_crop(title: &str) -> Result<CropRect, String> {
    let target = title.trim();
    if target.is_empty() {
        return Err("empty window title".into());
    }
    let script = r#"
on run argv
  set targetTitle to item 1 of argv
  tell application "System Events"
    set exactMatch to ""
    set subMatch to ""
    repeat with p in (application processes whose visible is true)
      try
        set pname to name of p
        repeat with w in windows of p
          try
            set wname to name of w
            if wname is not "" then
              set fullTitle to wname & " — " & pname
              set pos to position of w
              set sz to size of w
              set rectStr to ((item 1 of pos) as text) & "," & ((item 2 of pos) as text) & "," & ((item 1 of sz) as text) & "," & ((item 2 of sz) as text)
              if wname is equal to targetTitle or fullTitle is equal to targetTitle then
                set exactMatch to rectStr
              else if subMatch is "" and (wname contains targetTitle or fullTitle contains targetTitle) then
                set subMatch to rectStr
              end if
            end if
          end try
        end repeat
      end try
    end repeat
    if exactMatch is not "" then
      return exactMatch
    else
      return subMatch
    end if
  end tell
end run
"#;
    let out = Command::new("osascript")
        .args(["-e", script, "--", target])
        .output()
        .map_err(|e| format!("no visible window matching '{}': {}", target, e))?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if stdout.is_empty() {
        return Err(format!("no visible window matching '{}'", target));
    }
    let scale = display_scale_factor();
    parse_window_bounds(&stdout, scale).ok_or_else(|| format!("no visible window matching '{}'", target))
}

#[cfg(not(target_os = "macos"))]
pub fn find_window_crop(title: &str) -> Result<CropRect, String> {
    Err(format!("no visible window matching '{}' (window capture requires macOS)", title))
}

#[cfg(target_os = "macos")]
fn display_scale_factor() -> f64 {
    // Check if primary display is Retina via system_profiler (fast fallback: 2.0 on Retina, 1.0 otherwise).
    if let Ok(out) = Command::new("osascript")
        .args(["-l", "JavaScript", "-e", "ObjC.import('AppKit'); $.NSScreen.mainScreen.backingScaleFactor;"])
        .output()
    {
        if let Ok(v) = String::from_utf8_lossy(&out.stdout).trim().parse::<f64>() {
            if v.is_finite() && v >= 1.0 {
                return v;
            }
        }
    }
    1.0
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

pub fn sender_id_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    #[cfg(target_os = "macos")]
    {
        Some(PathBuf::from(home).join("Library/Application Support/com.pixaos.pixacast/sender_id"))
    }
    #[cfg(not(target_os = "macos"))]
    {
        Some(PathBuf::from(home).join(".config/com.pixaos.pixacast/sender_id"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_AVF: &str = r#"
[AVFoundation indev @ 0x7f8a1c004080] AVFoundation video devices:
[AVFoundation indev @ 0x7f8a1c004080] [0] FaceTime HD Camera
[AVFoundation indev @ 0x7f8a1c004080] [1] Capture screen 0
[AVFoundation indev @ 0x7f8a1c004080] [2] Capture screen 1
[AVFoundation indev @ 0x7f8a1c004080] AVFoundation audio devices:
[AVFoundation indev @ 0x7f8a1c004080] [0] MacBook Pro Microphone
[AVFoundation indev @ 0x7f8a1c004080] [1] BlackHole 2ch
"#;

    #[test]
    fn parses_avfoundation_list() {
        let d = parse_avfoundation_devices(SAMPLE_AVF);
        assert_eq!(d.screens, vec![(1, "Capture screen 0".into()), (2, "Capture screen 1".into())]);
        assert_eq!(d.audio.len(), 2);
        assert_eq!(pick_screen_index(&d, 0), 1);
        assert_eq!(pick_screen_index(&d, 1), 2);
        assert_eq!(pick_loopback_audio(&d), Some((1, "BlackHole 2ch".into())));
    }

    #[test]
    fn parses_window_bounds_with_retina_scale() {
        let r = parse_window_bounds("100, 50, 801, 601", 2.0).unwrap();
        assert_eq!(r, CropRect { x: 200, y: 100, w: 1602, h: 1202 });
        assert!(parse_window_bounds("bad", 2.0).is_none());
        assert!(parse_window_bounds("0, 0, 10, 10", 1.0).is_none());
    }
}

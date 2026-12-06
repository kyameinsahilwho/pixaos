//! Remembered options in `~/Library/Application Support/com.pixaos.pixacast/prefs.json`
//! (written atomically via temp file + rename). Unknown or broken files fall back to defaults.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Mutex;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Prefs {
    /// "balanced" (8 Mbps) | "high" (12) | "max" (16)
    pub quality: String,
    /// 30 | 60
    pub fps: u32,
    pub hevc: bool,
    pub audio: bool,
    /// Title of the one window to cast; None = the whole screen.
    pub window: Option<String>,
    /// Last projector found (kept by the backend; set_prefs never overwrites these).
    pub last_ip: Option<String>,
    pub last_name: Option<String>,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs { quality: "balanced".into(), fps: 30, hevc: false, audio: true, window: None, last_ip: None, last_name: None }
    }
}

impl Prefs {
    pub fn sanitized(mut self) -> Self {
        if !matches!(self.quality.as_str(), "balanced" | "high" | "max") {
            self.quality = "balanced".into();
        }
        if self.fps != 60 {
            self.fps = 30;
        }
        self.window = self
            .window
            .map(|w| w.trim().to_string())
            .filter(|w| !w.is_empty())
            .map(|w| w.chars().take(256).collect());
        self
    }
}

static LOCK: Mutex<()> = Mutex::new(());

fn path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    #[cfg(target_os = "macos")]
    {
        Some(PathBuf::from(home).join("Library/Application Support/com.pixaos.pixacast/prefs.json"))
    }
    #[cfg(not(target_os = "macos"))]
    {
        Some(PathBuf::from(home).join(".config/com.pixaos.pixacast/prefs.json"))
    }
}

pub fn load() -> Prefs {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    load_unlocked()
}

fn load_unlocked() -> Prefs {
    path()
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|b| serde_json::from_slice::<Prefs>(&b).ok())
        .unwrap_or_default()
        .sanitized()
}

fn save_unlocked(p: &Prefs) -> Result<(), String> {
    let dst = path().ok_or("macOS didn't give PixaCast a settings folder.")?;
    if let Some(d) = dst.parent() {
        std::fs::create_dir_all(d).map_err(|_| "PixaCast couldn't create its settings folder.".to_string())?;
    }
    let tmp = dst.with_extension(format!("{}.tmp", std::process::id()));
    let bytes = serde_json::to_vec_pretty(p).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, bytes).map_err(|_| "PixaCast couldn't save its settings.".to_string())?;
    std::fs::rename(&tmp, &dst).map_err(|_| {
        let _ = std::fs::remove_file(&tmp);
        "PixaCast couldn't save its settings.".to_string()
    })
}

pub fn save_options(new: Prefs) -> Result<Prefs, String> {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let old = load_unlocked();
    let p = Prefs { last_ip: old.last_ip.clone(), last_name: old.last_name.clone(), ..new }.sanitized();
    if p != old {
        save_unlocked(&p)?;
    }
    Ok(p)
}

pub fn remember_projector(ip: &str, name: &str) {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut p = load_unlocked();
    if p.last_ip.as_deref() != Some(ip) || p.last_name.as_deref() != Some(name) {
        p.last_ip = Some(ip.to_string());
        p.last_name = Some(name.to_string());
        let _ = save_unlocked(&p);
    }
}

#[tauri::command(async)]
pub fn get_prefs() -> Prefs {
    load()
}

#[tauri::command]
pub async fn set_prefs(prefs: Prefs) -> Result<Prefs, String> {
    tauri::async_runtime::spawn_blocking(move || save_options(prefs))
        .await
        .map_err(|_| "PixaCast couldn't save its settings.".to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_junk() {
        let p = Prefs { quality: "ultra".into(), fps: 45, window: Some("   ".into()), ..Prefs::default() }.sanitized();
        assert_eq!(p.quality, "balanced");
        assert_eq!(p.fps, 30);
        assert_eq!(p.window, None);
        let p = Prefs { quality: "max".into(), fps: 60, window: Some(" Safari ".into()), ..Prefs::default() }.sanitized();
        assert_eq!((p.quality.as_str(), p.fps, p.window.as_deref()), ("max", 60, Some("Safari")));
    }

    #[test]
    fn partial_json_uses_defaults() {
        let p: Prefs = serde_json::from_str(r#"{"fps":60}"#).unwrap();
        assert_eq!(p.fps, 60);
        assert!(p.audio);
        assert_eq!(p.quality, "balanced");
    }
}

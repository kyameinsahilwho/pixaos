//! macOS Internet Sharing & Wi-Fi status.
//!
//! macOS does not allow third-party apps to toggle Internet Sharing silently without user
//! approval in System Settings. PixaCast detects whether Internet Sharing (`bridge100`) is
//! active, reads the Mac's Wi-Fi network name and connected client count, and opens
//! System Settings > General > Sharing when the user clicks the toggle.

use serde::Serialize;
#[cfg(target_os = "macos")]
use std::process::Command;

#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct HotspotStatus {
    /// "on" | "off" | "changing" | "unavailable"
    pub state: String,
    pub ssid: String,
    pub passphrase: String,
    pub clients: u32,
    pub max_clients: u32,
    pub message: Option<String>,
}

/// Parse `networksetup -getairportnetwork en0` output -> `Some("MyWiFi")`.
pub fn parse_airport_network(raw: &str) -> Option<String> {
    let line = raw.trim();
    let (_, ssid) = line.split_once(':')?;
    let ssid = ssid.trim();
    if ssid.is_empty() || ssid.to_ascii_lowercase().contains("not associated") {
        None
    } else {
        Some(ssid.to_string())
    }
}

/// Count active IPv4 leases in `/var/db/dhcpd_leases` (used by macOS Internet Sharing).
pub fn count_dhcpd_leases(raw: &str) -> u32 {
    raw.lines().filter(|l| l.trim().starts_with("ip_address=")).count() as u32
}

#[cfg(target_os = "macos")]
fn bridge100_active() -> bool {
    Command::new("ifconfig")
        .arg("bridge100")
        .output()
        .map(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).contains("inet "))
        .unwrap_or(false)
}

#[cfg(not(target_os = "macos"))]
fn bridge100_active() -> bool {
    false
}

#[cfg(target_os = "macos")]
fn current_wifi_ssid() -> Option<String> {
    for iface in ["en0", "en1"] {
        if let Ok(out) = Command::new("networksetup").args(["-getairportnetwork", iface]).output() {
            if out.status.success() {
                if let Some(ssid) = parse_airport_network(&String::from_utf8_lossy(&out.stdout)) {
                    return Some(ssid);
                }
            }
        }
    }
    None
}

#[cfg(not(target_os = "macos"))]
fn current_wifi_ssid() -> Option<String> {
    None
}

pub fn status() -> HotspotStatus {
    let sharing_on = bridge100_active();
    let wifi = current_wifi_ssid();
    if sharing_on {
        let clients = std::fs::read_to_string("/var/db/dhcpd_leases")
            .map(|s| count_dhcpd_leases(&s))
            .unwrap_or(0);
        HotspotStatus {
            state: "on".into(),
            ssid: wifi.unwrap_or_else(|| "Mac Internet Sharing".into()),
            passphrase: String::new(),
            clients,
            max_clients: 8,
            message: None,
        }
    } else if let Some(ssid) = wifi {
        HotspotStatus {
            state: "off".into(),
            ssid,
            passphrase: String::new(),
            clients: 0,
            max_clients: 8,
            message: Some("Both Mac and PixaPlay can share the same Wi-Fi, or turn on Internet Sharing in System Settings.".into()),
        }
    } else {
        HotspotStatus {
            state: "off".into(),
            ssid: String::new(),
            passphrase: String::new(),
            clients: 0,
            max_clients: 8,
            message: Some("Connect your Mac and PixaPlay to the same Wi-Fi, or enable Internet Sharing in System Settings.".into()),
        }
    }
}

/// macOS requires toggling Internet Sharing in System Settings. Open the Sharing pane directly.
pub fn set(_on: bool) -> Result<HotspotStatus, String> {
    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("open")
            .arg("x-apple.systempreferences:com.apple.Sharing-Settings.extension")
            .spawn();
        Err("Toggle Internet Sharing in System Settings > General > Sharing (or connect both to the same Wi-Fi).".into())
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err("Internet Sharing settings are only available on macOS.".into())
    }
}

#[tauri::command]
pub async fn hotspot_status() -> HotspotStatus {
    tauri::async_runtime::spawn_blocking(status)
        .await
        .unwrap_or_else(|_| HotspotStatus {
            state: "unavailable".into(),
            message: Some("PixaCast couldn't read the network status.".into()),
            ..Default::default()
        })
}

#[tauri::command]
pub async fn hotspot_set(on: bool) -> Result<HotspotStatus, String> {
    tauri::async_runtime::spawn_blocking(move || set(on))
        .await
        .map_err(|_| "Couldn't open System Settings.".to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_airport_and_leases() {
        assert_eq!(parse_airport_network("Current Wi-Fi Network: Home5G\n"), Some("Home5G".into()));
        assert_eq!(parse_airport_network("You are not associated with an AirPort network."), None);
        let leases = "{\n\tname=PixaPlay\n\tip_address=192.168.2.5\n}\n{\n\tip_address=192.168.2.6\n}\n";
        assert_eq!(count_dhcpd_leases(leases), 2);
    }

    #[test]
    fn reads_hotspot_state() {
        let s = status();
        assert!(["on", "off", "changing", "unavailable"].contains(&s.state.as_str()));
    }
}

//! Windows Mobile Hotspot through WinRT (Windows.Networking.NetworkOperators), the same API the old
//! PixaCast.ps1 used. The hotspot shares the laptop's current internet connection, so the laptop stays on
//! its Wi-Fi while the projector joins the hotspot (192.168.137.x). Works unelevated (checked on this
//! laptop 2026-11-30: state, SSID and passphrase all readable as a standard user).
//! Every call here blocks (WinRT async joined): commands run them through spawn_blocking.

use serde::Serialize;
use windows::Networking::Connectivity::NetworkInformation;
use windows::Networking::NetworkOperators::{
    NetworkOperatorTetheringManager, TetheringCapability, TetheringOperationStatus, TetheringOperationalState,
};

#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct HotspotStatus {
    /// "on" | "off" | "changing" | "unavailable"
    pub state: String,
    pub ssid: String,
    pub passphrase: String,
    pub clients: u32,
    pub max_clients: u32,
    /// Why it is unavailable, as one sentence that says what to do.
    pub message: Option<String>,
}

fn unavailable(msg: &str) -> HotspotStatus {
    HotspotStatus { state: "unavailable".into(), message: Some(msg.into()), ..Default::default() }
}

fn manager() -> Result<NetworkOperatorTetheringManager, String> {
    let profile = NetworkInformation::GetInternetConnectionProfile()
        .map_err(|_| "Connect the laptop to Wi-Fi first: the hotspot shares that connection.".to_string())?;
    match NetworkOperatorTetheringManager::GetTetheringCapabilityFromConnectionProfile(&profile) {
        Ok(TetheringCapability::Enabled) => {}
        Ok(TetheringCapability::DisabledByGroupPolicy) => {
            return Err("Mobile hotspot is turned off by your organisation's policy.".into())
        }
        Ok(TetheringCapability::DisabledByHardwareLimitation) | Ok(TetheringCapability::DisabledDueToUnknownCause) => {
            return Err("This connection can't be shared. Connect the laptop to Wi-Fi and try again.".into())
        }
        Ok(_) => return Err("Windows won't share this connection. Turn on Mobile hotspot in Settings once, then try again.".into()),
        Err(_) => {}
    }
    NetworkOperatorTetheringManager::CreateFromConnectionProfile(&profile)
        .map_err(|_| "Windows couldn't open Mobile hotspot. Turn it on in Settings > Network & internet.".to_string())
}

fn read(tm: &NetworkOperatorTetheringManager) -> HotspotStatus {
    let state = match tm.TetheringOperationalState() {
        Ok(TetheringOperationalState::On) => "on",
        Ok(TetheringOperationalState::Off) => "off",
        Ok(TetheringOperationalState::InTransition) => "changing",
        // Unknown: trust the client count rather than claiming "off".
        _ if tm.ClientCount().unwrap_or(0) > 0 => "on",
        _ => "off",
    };
    let (ssid, passphrase) = tm
        .GetCurrentAccessPointConfiguration()
        .map(|c| {
            (
                c.Ssid().map(|s| s.to_string()).unwrap_or_default(),
                c.Passphrase().map(|s| s.to_string()).unwrap_or_default(),
            )
        })
        .unwrap_or_default();
    HotspotStatus {
        state: state.into(),
        ssid,
        passphrase,
        clients: tm.ClientCount().unwrap_or(0),
        max_clients: tm.MaxClientCount().unwrap_or(0),
        message: None,
    }
}

pub fn status() -> HotspotStatus {
    match manager() {
        Ok(tm) => read(&tm),
        Err(m) => unavailable(&m),
    }
}

/// Turn the hotspot on or off and return the state afterwards.
pub fn set(on: bool) -> Result<HotspotStatus, String> {
    let tm = manager()?;
    let now = read(&tm);
    if (on && now.state == "on") || (!on && now.state == "off") {
        return Ok(now);
    }
    let op = if on { tm.StartTetheringAsync() } else { tm.StopTetheringAsync() };
    let what = if on { "turn on" } else { "turn off" };
    let result = op
        .and_then(|o| o.join())
        .map_err(|_| format!("Windows couldn't {what} the hotspot. Try again, or use Settings > Mobile hotspot."))?;
    match result.Status() {
        Ok(TetheringOperationStatus::Success) => Ok(read(&tm)),
        Ok(TetheringOperationStatus::WiFiDeviceOff) => Err("Wi-Fi is off. Turn Wi-Fi on and try again.".into()),
        Ok(TetheringOperationStatus::OperationInProgress) => {
            Err("Windows is already switching the hotspot. Wait a moment and try again.".into())
        }
        _ => {
            let extra = result.AdditionalErrorMessage().map(|s| s.to_string()).unwrap_or_default();
            if extra.trim().is_empty() {
                Err(format!("Windows couldn't {what} the hotspot. Try again, or use Settings > Mobile hotspot."))
            } else {
                Err(format!("Windows couldn't {what} the hotspot ({}). Try again, or use Settings > Mobile hotspot.", extra.trim()))
            }
        }
    }
}

#[tauri::command]
pub async fn hotspot_status() -> HotspotStatus {
    tauri::async_runtime::spawn_blocking(status).await.unwrap_or_else(|_| unavailable("PixaCast couldn't read the hotspot. Try again."))
}

#[tauri::command]
pub async fn hotspot_set(on: bool) -> Result<HotspotStatus, String> {
    tauri::async_runtime::spawn_blocking(move || set(on)).await.map_err(|_| "The hotspot change stopped unexpectedly. Try again.".to_string())?
}

#[cfg(test)]
mod tests {
    /// Read-only: never switches the hotspot.
    #[test]
    fn reads_hotspot_state() {
        let s = super::status();
        println!("{s:?}");
        assert!(["on", "off", "changing", "unavailable"].contains(&s.state.as_str()));
    }
}

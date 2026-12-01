//! Handle projector media commands off the casting thread.

use std::sync::atomic::Ordering;
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use pixacast_proto::proto::MediaControl;
use windows::core::{Result, PWSTR};
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session,
    GlobalSystemMediaTransportControlsSessionManager as Manager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as PlaybackStatus,
};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

const TICKS_PER_SECOND: i64 = 10_000_000;

pub fn start(shared: Arc<crate::Shared>) -> SyncSender<MediaControl> {
    let (tx, rx) = sync_channel(1);
    thread::spawn(move || {
        if unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.is_err() {
            return;
        }
        let mut manager = None;
        let mut pending = None;
        while let Ok(action) = rx.recv() {
            if shared.stop.load(Ordering::Relaxed) || crate::CTRL_C.load(Ordering::Relaxed) {
                break;
            }
            let handled = if let Some(result) = foreground_vlc(action) {
                pending = None;
                Ok(result)
            } else {
                control_session(action, &mut manager, &mut pending)
            };
            match handled {
                Ok(true) => shared.log(format!("media: {action:?}")),
                Ok(false) => shared.log(format!("media: {action:?} unavailable")),
                Err(e) => {
                    manager = None;
                    pending = None;
                    shared.log(format!("media: {action:?} unavailable ({e})"));
                }
            }
        }
        drop(pending);
        drop(manager);
        unsafe { RoUninitialize() };
    });
    tx
}

struct PendingSeek {
    session: Session,
    timeline_updated: i64,
    position: i64,
    sent: Instant,
}

fn control_session(
    action: MediaControl,
    manager: &mut Option<Manager>,
    pending: &mut Option<PendingSeek>,
) -> Result<bool> {
    if manager.is_none() {
        *manager = Some(Manager::RequestAsync()?.get()?);
    }
    let session = match manager.as_ref().unwrap().GetCurrentSession() {
        // The projection reports a null session as an error with a successful HRESULT.
        Err(e) if e.code().is_ok() => {
            *pending = None;
            return Ok(false);
        }
        result => result?,
    };
    if action == MediaControl::Toggle {
        *pending = None;
        return session.TryTogglePlayPauseAsync()?.get();
    }

    let info = session.GetPlaybackInfo()?;
    if !info.Controls()?.IsPlaybackPositionEnabled()? {
        *pending = None;
        return Ok(false);
    }
    let timeline = session.GetTimelineProperties()?;
    let updated = timeline.LastUpdatedTime()?.UniversalTime;
    let min = timeline.MinSeekTime()?.Duration;
    let max = timeline.MaxSeekTime()?.Duration;
    if max <= min {
        *pending = None;
        return Ok(false);
    }
    let now = Instant::now();
    let rate = if info.PlaybackStatus()? == PlaybackStatus::Playing {
        info.PlaybackRate()
            .and_then(|rate| rate.Value())
            .unwrap_or(1.0)
    } else {
        0.0
    };
    // With fast repeats, a player may accept a seek before publishing its new timeline.
    // Keep accumulating on that accepted position while the timeline is still unchanged.
    let position = if let Some(seek) = pending.as_ref().filter(|seek| {
        seek.session == session
            && seek.timeline_updated == updated
            && now.duration_since(seek.sent) < Duration::from_secs(2)
    }) {
        let elapsed = now.duration_since(seek.sent).as_secs_f64() * TICKS_PER_SECOND as f64;
        seek.position.saturating_add((elapsed * rate) as i64)
    } else {
        let utc = unsafe { GetSystemTimeAsFileTime() };
        let ticks = ((utc.dwHighDateTime as i64) << 32) | utc.dwLowDateTime as i64;
        let elapsed = if updated > 0 { ticks.saturating_sub(updated).max(0) } else { 0 };
        timeline.Position()?.Duration.saturating_add((elapsed as f64 * rate) as i64)
    };
    let delta = match action {
        MediaControl::Back => -10,
        MediaControl::Forward => 10,
        MediaControl::BackLong => -120,
        MediaControl::ForwardLong => 120,
        MediaControl::Toggle => unreachable!(),
    } * TICKS_PER_SECOND;
    let target = position.clamp(min, max).saturating_add(delta).clamp(min, max);
    let accepted = session.TryChangePlaybackPositionAsync(target)?.get()?;
    *pending = accepted.then_some(PendingSeek {
        session,
        timeline_updated: updated,
        position: target,
        sent: now,
    });
    Ok(accepted)
}

/// VLC 3 for Windows can be controlled with its default shortcuts when it has focus.
/// Check the actual foreground process so these keys cannot go to another player by design.
fn foreground_vlc(action: MediaControl) -> Option<bool> {
    let foreground = unsafe { GetForegroundWindow() };
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(foreground, Some(&mut pid)) };
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut path = [0u16; 1024];
    let mut len = path.len() as u32;
    let name = unsafe {
        let result =
            QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(path.as_mut_ptr()), &mut len);
        let _ = CloseHandle(process);
        result.ok()?;
        String::from_utf16_lossy(&path[..len as usize])
    };
    if !name.rsplit('\\').next()?.eq_ignore_ascii_case("vlc.exe") {
        return None;
    }
    if [VK_MENU, VK_CONTROL, VK_SHIFT, VK_LWIN, VK_RWIN]
        .into_iter()
        .any(|key| unsafe { GetAsyncKeyState(key.0.into()) } < 0)
    {
        return Some(false);
    }

    let send = |keys: &[INPUT]| {
        foreground == unsafe { GetForegroundWindow() }
            && unsafe { SendInput(keys, std::mem::size_of::<INPUT>() as i32) } == keys.len() as u32
    };
    let key = match action {
        MediaControl::Toggle => {
            return Some(send(&[
                keyboard(VK_SPACE, KEYBD_EVENT_FLAGS(0)),
                keyboard(VK_SPACE, KEYEVENTF_KEYUP),
            ]));
        }
        MediaControl::Back | MediaControl::BackLong => VK_LEFT,
        MediaControl::Forward | MediaControl::ForwardLong => VK_RIGHT,
    };
    let long_seek = matches!(action, MediaControl::BackLong | MediaControl::ForwardLong);
    let modifier = if long_seek { VK_CONTROL } else { VK_MENU };
    let keys = [
        keyboard(modifier, KEYBD_EVENT_FLAGS(0)),
        keyboard(key, KEYEVENTF_EXTENDEDKEY),
        keyboard(key, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP),
        keyboard(modifier, KEYEVENTF_KEYUP),
    ];
    let first = send(&keys);
    if first && long_seek {
        // VLC's default medium jump is 60 seconds. Let the player apply it before the second one.
        thread::sleep(Duration::from_millis(150));
        return Some(send(&keys));
    }
    Some(first)
}

fn keyboard(key: VIRTUAL_KEY, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: key,
                dwFlags: flags,
                ..Default::default()
            },
        },
    }
}

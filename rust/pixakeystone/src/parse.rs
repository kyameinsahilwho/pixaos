//! Parsers for device text: getprop listings, vendor positions, ZYModuleOrientation log lines,
//! /proc/msp/vfmw_vpp, dumpsys focus lines. Pure, host-tested.
use crate::geometry::{Pt, Quad};

/// Prefixes saved by `snapshot` and restored by `restore`.
pub const SNAPSHOT_PREFIXES: [&str; 4] =
    ["persist.sys.keystone.", "persist.hisi.keystone.", "persist.newlink.autokeystone_", "vendor.zy.power.aks."];

pub fn is_snapshot_key(k: &str) -> bool {
    SNAPSHOT_PREFIXES.iter().any(|p| k.starts_with(p))
}

/// Keys whose foreign change means "the user (or the vendor UI) changed the picture" (review S3).
/// Excludes the update trigger and SurfaceFlinger's own timestamp.
pub fn is_override_key(k: &str) -> bool {
    (k.starts_with("persist.sys.keystone.")
        || k.starts_with("persist.hisi.keystone.")
        || k.starts_with("persist.newlink.autokeystone_"))
        && !k.ends_with("updatetime")
        && k != "persist.sys.keystone.update"
}

/// `getprop` listing lines: `[key]: [value]`.
pub fn parse_getprop_listing(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in text.lines() {
        let l = line.trim_end_matches('\r');
        if !l.starts_with('[') {
            continue;
        }
        if let Some(end) = l.find("]: [") {
            let key = &l[1..end];
            let rest = &l[end + 4..];
            if let Some(val) = rest.strip_suffix(']') {
                out.push((key.to_string(), val.to_string()));
            }
        }
    }
    out
}

pub fn parse_point(s: &str) -> Option<Pt> {
    let (a, b) = s.trim().split_once(',')?;
    let x: f64 = a.trim().parse().ok()?;
    let y: f64 = b.trim().parse().ok()?;
    if x.is_finite() && y.is_finite() {
        Some((x, y))
    } else {
        None
    }
}

/// "x,y|x,y|x,y|x,y" (ints or floats, optional surrounding brackets).
pub fn parse_positions(s: &str) -> Option<Quad> {
    let s = s.trim().trim_start_matches('[').trim_end_matches(']');
    let parts: Vec<&str> = s.split('|').collect();
    if parts.len() != 4 {
        return None;
    }
    Some([parse_point(parts[0])?, parse_point(parts[1])?, parse_point(parts[2])?, parse_point(parts[3])?])
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VendorOrientation {
    pub stable: bool,
    pub roll: f64,
    pub pitch: f64,
    pub yaw: f64,
}

fn num_after(s: &str, key: &str) -> Option<f64> {
    let i = s.find(key)? + key.len();
    let rest = s[i..].trim_start();
    let rest = rest.strip_prefix('=')?.trim_start();
    let end = rest.find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-' || c == '+')).unwrap_or(rest.len());
    let v = rest[..end].trim_end_matches('.');
    v.parse().ok()
}

/// "ZYModuleOrientation: [Stable@10761610]Roll = -0.6, Pitch = -3.3, Yaw = 0.0."
pub fn parse_zy_orientation(line: &str) -> Option<VendorOrientation> {
    let stable = if line.contains("[Stable@") {
        true
    } else if line.contains("[Change@") {
        false
    } else {
        return None;
    };
    Some(VendorOrientation {
        stable,
        roll: num_after(line, "Roll")?,
        pitch: num_after(line, "Pitch")?,
        yaw: num_after(line, "Yaw").unwrap_or(0.0),
    })
}

/// Last orientation line in a log dump, preferring Stable lines.
pub fn last_zy_orientation(text: &str, stable_only: bool) -> Option<VendorOrientation> {
    text.lines().rev().filter_map(parse_zy_orientation).find(|o| o.stable || !stable_only)
}

/// Vendor regex `receive\(try/OK\):\s*\d+/(\d+)` over /proc/msp/vfmw_vpp.
pub fn parse_vfmw_receive_ok(text: &str) -> Option<u64> {
    let key = "receive(try/OK):";
    let i = text.find(key)? + key.len();
    let rest = text[i..].trim_start();
    let (_, b) = rest.split_once('/')?;
    let end = b.find(|c: char| !c.is_ascii_digit()).unwrap_or(b.len());
    b[..end].parse().ok()
}

/// Package of `mCurrentFocus=Window{... u0 com.pkg/com.pkg.Activity}`.
pub fn parse_focus_package(text: &str) -> Option<String> {
    parse_focus_component(text).map(|(p, _)| p)
}

/// (package, fully qualified activity class) of the focused window; a leading "." in the class
/// is expanded with the package.
pub fn parse_focus_component(text: &str) -> Option<(String, String)> {
    let line = text.lines().find(|l| l.contains("mCurrentFocus") || l.contains("mFocusedApp"))?;
    let tok = line.split_whitespace().find(|t| t.contains('/'))?;
    let (pkg, cls) = tok.split_once('/')?;
    let pkg = pkg.trim_start_matches('{');
    let cls = cls.trim_end_matches('}');
    if !pkg.contains('.') {
        return None;
    }
    let cls = if cls.starts_with('.') { format!("{pkg}{cls}") } else { cls.to_string() };
    Some((pkg.to_string(), cls))
}

/// Vendor settings package (also the general Settings app: Wi-Fi, Bluetooth, date...).
pub const SETTINGS_PKG: &str = "com.zhiying.settings";
/// Activities of SETTINGS_PKG that change the picture geometry (review M3).
pub const KEYSTONE_PAGES: [&str; 4] = [".newscale.", ".projection.", ".dlpsetting.", ".picturesetting."];

#[derive(Clone, Debug, PartialEq)]
pub enum Focus {
    /// A keystone/picture-geometry page is in front: the user is changing the picture.
    KeystonePage(String),
    /// Another activity of the settings app (Wi-Fi, ...): defer, do not stop.
    SettingsOther(String),
    Other,
}

pub fn classify_focus(text: &str) -> Focus {
    match parse_focus_component(text) {
        Some((pkg, cls)) if pkg == SETTINGS_PKG => {
            let l = cls.to_ascii_lowercase();
            if KEYSTONE_PAGES.iter().any(|k| l.contains(k)) {
                Focus::KeystonePage(cls)
            } else {
                Focus::SettingsOther(cls)
            }
        }
        _ => Focus::Other,
    }
}

/// Prop values compared the way the vendor HAL can rewrite them: quads ("x,y|x,y|x,y|x,y") and
/// points ("x,y") match within `tol_px` per coordinate (the HAL rounds outward, review finding
/// 10 / H4), anything else must be identical.
pub fn prop_values_match(a: &str, b: &str, tol_px: f64) -> bool {
    if a == b {
        return true;
    }
    if let (Some(qa), Some(qb)) = (parse_positions(a), parse_positions(b)) {
        return qa.iter().zip(qb.iter()).all(|(p, q)| (p.0 - q.0).abs() <= tol_px && (p.1 - q.1).abs() <= tol_px);
    }
    if let (Some(p), Some(q)) = (parse_point(a), parse_point(b)) {
        return (p.0 - q.0).abs() <= tol_px && (p.1 - q.1).abs() <= tol_px;
    }
    false
}

/// "roll,pitch,yaw" (vendor_angle_prop fallback; same format as vendor.keystone.calibration.bias).
pub fn parse_rpy(s: &str) -> Option<(f64, f64, f64)> {
    let v = crate::kv::parse_vec3(s)?;
    Some((v[0], v[1], v[2]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn getprop_listing() {
        let t = "[persist.sys.keystone.positions]: [47,693|1232,693|55,31|1225,31]\n\
                 [persist.sys.keystone.lt]: [0,720]\r\n[empty.key]: []\nnoise line\n\
                 [vendor.zy.power.aks.fov]: [43.0]\n";
        let v = parse_getprop_listing(t);
        assert_eq!(v.len(), 4);
        assert_eq!(v[0].1, "47,693|1232,693|55,31|1225,31");
        assert_eq!(v[2], ("empty.key".to_string(), String::new()));
        assert!(is_snapshot_key(&v[3].0));
        assert!(!is_snapshot_key("persist.sys.mountingmode"));
        assert!(is_override_key("persist.sys.keystone.lt"));
        assert!(!is_override_key("persist.sys.keystone.update"));
        assert!(!is_override_key("persist.sys.keystone.positions.updatetime"));
        assert!(!is_override_key("vendor.zy.power.aks.level"));
    }

    #[test]
    fn tolerant_prop_compare() {
        assert!(prop_values_match("99,670|1229,692|105,59|1222,27", "99,670|1229,692|105,59|1222,26", 1.0));
        assert!(!prop_values_match("99,670|1229,692|105,59|1222,27", "99,670|1229,692|105,59|1222,25", 1.0));
        assert!(prop_values_match("1221.6,27.0|0,0|0,0|0,0", "1222.0,26.0|0,0|0,0|0,0", 1.0));
        assert!(prop_values_match("0,720", "1,719", 1.0));
        assert!(!prop_values_match("0,720", "3,720", 1.0));
        assert!(prop_values_match("2", "2", 1.0));
        assert!(!prop_values_match("2", "1", 1.0));
        assert!(!prop_values_match("", "0", 1.0));
    }

    #[test]
    fn positions() {
        let q = parse_positions("99,670|1229,692|105,59|1222,27").unwrap();
        assert_eq!(q[3], (1222.0, 27.0));
        let f = parse_positions("[99.1,669.7|1228.9,691.4|105.3,59.1|1221.6,27.0]").unwrap();
        assert_eq!(f[0], (99.1, 669.7));
        assert!(parse_positions("1,2|3,4|5,6").is_none());
        assert!(parse_positions("a,b|1,2|3,4|5,6").is_none());
        assert_eq!(parse_point(" 0,720 "), Some((0.0, 720.0)));
    }

    #[test]
    fn zy_lines() {
        let l = "11-29 19:20:55.123  2019  2100 I ZYModuleOrientation: [Stable@10761610]Roll = -0.6, Pitch = -3.3, Yaw = 0.0.";
        let o = parse_zy_orientation(l).unwrap();
        assert!(o.stable);
        assert_eq!((o.roll, o.pitch, o.yaw), (-0.6, -3.3, 0.0));
        let c = parse_zy_orientation("I/ZYModuleOrientation( 2019): [Change@5]Roll = 1.5, Pitch = 12.0, Yaw = 0.0.").unwrap();
        assert!(!c.stable);
        assert_eq!(c.pitch, 12.0);
        assert!(parse_zy_orientation("ZYSensorsManager: PostMsg => #3").is_none());
        let dump = format!("{l}\nI/ZYModuleOrientation: [Change@9]Roll = 0.1, Pitch = 2.0, Yaw = 0.0.\n");
        assert_eq!(last_zy_orientation(&dump, true).unwrap().pitch, -3.3);
        assert_eq!(last_zy_orientation(&dump, false).unwrap().pitch, 2.0);
    }

    #[test]
    fn vfmw_and_focus() {
        let t = "chan 0\n  receive(try/OK):  1234/1200 \n";
        assert_eq!(parse_vfmw_receive_ok(t), Some(1200));
        assert_eq!(parse_vfmw_receive_ok("nothing"), None);
        let f = "  mCurrentFocus=Window{6c1 u0 com.zhiying.settings/com.zhiying.settings.FourPointActivity}";
        assert_eq!(parse_focus_package(f).as_deref(), Some("com.zhiying.settings"));
        let k = "  mCurrentFocus=Window{6c1 u0 com.zhiying.settings/.NewScale.FourPointActivity}";
        assert_eq!(classify_focus(k), Focus::KeystonePage("com.zhiying.settings.NewScale.FourPointActivity".into()));
        let p = "mCurrentFocus=Window{1 u0 com.zhiying.settings/com.zhiying.settings.projection.ProjectionManualActivity}";
        assert!(matches!(classify_focus(p), Focus::KeystonePage(_)));
        let w = "mCurrentFocus=Window{2 u0 com.zhiying.settings/com.zhiying.settings.network.WifiSettingActivity}";
        assert!(matches!(classify_focus(w), Focus::SettingsOther(_)));
        let o = "mCurrentFocus=Window{3 u0 com.pixaos.launcher/com.pixaos.launcher.Home}";
        assert_eq!(classify_focus(o), Focus::Other);
        assert_eq!(classify_focus(""), Focus::Other);
        assert_eq!(parse_rpy("0.572366,-11.9573,-0"), Some((0.572366, -11.9573, -0.0)));
    }
}

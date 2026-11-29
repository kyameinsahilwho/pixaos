//! Tiny key=value store used for pixaks.conf, state.conf and original.props.
//! Lines: `key=value`, `#` comments, blank lines ignored. Order is preserved on save.
use std::fs;
use std::io::Write;
use std::path::Path;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Kv {
    pub items: Vec<(String, String)>,
}

/// Documented configuration keys and defaults.
pub const CONFIG_DEFAULTS: &[(&str, &str, &str)] = &[
    ("enabled", "0", "daemon auto-correction on/off"),
    ("source", "accel", "accel (own I2C reads) | vendor (ZYModuleOrientation log / prop)"),
    ("fov_deg", "43.0", "full field of view (ini value until measured)"),
    ("fov_kind", "diag", "diag | horiz"),
    ("fov_measured", "0", "1 after set-fov measure/explicit value"),
    ("fy_ratio", "1.0", "fy/fx (square pixels = 1.0)"),
    ("cy", "360", "vertical principal point, v-down panel px (360 centred, 720 = 100% offset)"),
    ("cy_measured", "0", "1 after set-cy"),
    ("yaw_user", "0", "stored yaw (deg, + nose right); yaw is not measurable"),
    ("trim_pitch", "0", "body trim (deg), from fix-from-measure"),
    ("trim_roll", "0", "body trim (deg), from fix-from-measure"),
    ("scale", "0.98", "rectangle scale (margin for the compositor edge blur)"),
    ("mapping", "fx=0,fy=0,swap=0", "logical -> vendor corner mapping"),
    ("mapping_set", "0", "1 after the corner-identification test"),
    ("g0", "", "gravity unit vector (sensor frame) with the projector optically level"),
    ("g1", "", "gravity unit vector with the nose raised (calibrate-axis)"),
    ("sign_pitch_ok", "0", "sign test: front shim gives +pitch"),
    ("sign_roll_ok", "0", "sign test: LEFT-side shim (right side down) gives +roll"),
    ("roll_sign", "1", "1 | -1: mirrors roll for a left-handed raw axis convention (set by sign-test roll)"),
    ("sigma_deg", "0.10", "per-sample angle noise from probe"),
    ("i2c_addr", "", "detected vendor address (0x31 or 0x33)"),
    ("vendor_zero_pitch", "0", "vendor source: level reading"),
    ("vendor_zero_roll", "0", "vendor source: level reading"),
    ("vendor_sign_pitch", "1", "vendor source: sign"),
    ("vendor_sign_roll", "1", "vendor source: sign"),
    ("vendor_angle_prop", "", "vendor source fallback: prop holding roll,pitch,yaw"),
    ("calib_mountingmode", "", "persist.sys.mountingmode at calibration"),
    ("calib_flipmode", "", "persist.sys.fac_flipmode at calibration"),
    ("max_pitch", "35", "refuse beyond (deg)"),
    ("max_roll", "15", "refuse beyond (deg)"),
    ("max_yaw", "30", "refuse beyond (deg)"),
    ("idle_poll_s", "5", "idle poll period (s)"),
    ("moving_hz", "5", "poll rate while moving"),
    ("defer_during_video", "1", "defer applies (< 3 deg) while video plays"),
    ("point_layer", "0", "1 = also write the vendor Point layer lt/rt/lb/rb (only after a screencap test shows a single warp)"),
];

impl Kv {
    pub fn parse(text: &str) -> Kv {
        let mut kv = Kv::default();
        for line in text.lines() {
            let l = line.trim_end_matches('\r');
            if l.trim().is_empty() || l.trim_start().starts_with('#') {
                continue;
            }
            if let Some((k, v)) = l.split_once('=') {
                kv.set(k.trim(), v);
            }
        }
        kv
    }

    pub fn load(path: &Path) -> std::io::Result<Kv> {
        Ok(Kv::parse(&fs::read_to_string(path)?))
    }

    pub fn load_or_default(path: &Path) -> Kv {
        Kv::load(path).unwrap_or_default()
    }

    pub fn render(&self, header: &str) -> String {
        let mut s = String::new();
        for h in header.lines() {
            s.push_str("# ");
            s.push_str(h);
            s.push('\n');
        }
        for (k, v) in &self.items {
            s.push_str(k);
            s.push('=');
            s.push_str(v);
            s.push('\n');
        }
        s
    }

    /// Atomic write: tmp file, fsync, rename.
    pub fn save(&self, path: &Path, header: &str) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("tmp");
        {
            let mut o = fs::OpenOptions::new();
            o.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                o.mode(0o600);
            }
            let mut f = o.open(&tmp)?;
            // Force 0600 regardless of the caller's umask (adb root shells run with umask 0,
            // which made probe create a 0666 file that the daemon's own check then refused).
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                f.set_permissions(fs::Permissions::from_mode(0o600))?;
            }
            f.write_all(self.render(header).as_bytes())?;
            f.sync_all()?;
        }
        fs::rename(&tmp, path)
    }

    pub fn raw(&self, k: &str) -> Option<&str> {
        self.items.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str())
    }

    /// Value, or the documented default.
    pub fn get(&self, k: &str) -> String {
        if let Some(v) = self.raw(k) {
            return v.to_string();
        }
        CONFIG_DEFAULTS.iter().find(|d| d.0 == k).map(|d| d.1.to_string()).unwrap_or_default()
    }

    pub fn f(&self, k: &str) -> f64 {
        self.get(k).trim().parse().unwrap_or(0.0)
    }

    pub fn b(&self, k: &str) -> bool {
        matches!(self.get(k).trim(), "1" | "true" | "yes" | "on")
    }

    pub fn vec3(&self, k: &str) -> Option<[f64; 3]> {
        parse_vec3(&self.get(k))
    }

    pub fn set(&mut self, k: &str, v: &str) {
        if let Some(e) = self.items.iter_mut().find(|(a, _)| a == k) {
            e.1 = v.to_string();
        } else {
            self.items.push((k.to_string(), v.to_string()));
        }
    }

    pub fn setf(&mut self, k: &str, v: f64) {
        self.set(k, &fmt_f(v));
    }

    pub fn remove(&mut self, k: &str) {
        self.items.retain(|(a, _)| a != k);
    }
}

pub fn fmt_f(v: f64) -> String {
    let s = format!("{v:.6}");
    let s = s.trim_end_matches('0').trim_end_matches('.').to_string();
    if s == "-0" || s.is_empty() {
        "0".into()
    } else {
        s
    }
}

pub fn fmt_vec3(v: [f64; 3]) -> String {
    format!("{:.7},{:.7},{:.7}", v[0], v[1], v[2])
}

pub fn parse_vec3(s: &str) -> Option<[f64; 3]> {
    let p: Vec<f64> = s
        .trim()
        .trim_matches(|c| c == '[' || c == ']')
        .split(',')
        .map(|x| x.trim().parse::<f64>())
        .collect::<Result<_, _>>()
        .ok()?;
    if p.len() == 3 && p.iter().all(|x| x.is_finite()) {
        Some([p[0], p[1], p[2]])
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_render_roundtrip() {
        let t = "# c\nenabled=1\n\nfov_deg = 40.5\nmapping=fx=1,fy=1,swap=0\nempty=\n";
        let kv = Kv::parse(t);
        assert_eq!(kv.get("enabled"), "1");
        assert!(kv.b("enabled"));
        assert_eq!(kv.f("fov_deg"), 40.5);
        assert_eq!(kv.get("mapping"), "fx=1,fy=1,swap=0");
        assert_eq!(kv.raw("empty"), Some(""));
        assert_eq!(kv.get("scale"), "0.98"); // default
        let again = Kv::parse(&kv.render("hdr"));
        assert_eq!(again, kv);
    }

    #[test]
    fn numbers() {
        assert_eq!(fmt_f(1.5), "1.5");
        assert_eq!(fmt_f(-0.0000001), "0");
        assert_eq!(fmt_f(2.0), "2");
        assert_eq!(parse_vec3("[0.572366,-11.9573,-0]"), Some([0.572366, -11.9573, -0.0]));
        assert_eq!(parse_vec3("1,2"), None);
        let v = [0.1234567, -0.9, 0.0];
        assert_eq!(parse_vec3(&fmt_vec3(v)), Some(v));
    }

    #[test]
    fn set_overwrites_in_place() {
        let mut kv = Kv::default();
        kv.set("a", "1");
        kv.set("b", "2");
        kv.set("a", "3");
        assert_eq!(kv.items, vec![("a".into(), "3".into()), ("b".into(), "2".into())]);
        kv.remove("a");
        assert_eq!(kv.items.len(), 1);
    }
}

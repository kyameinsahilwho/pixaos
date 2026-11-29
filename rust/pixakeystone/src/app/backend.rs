//! Prop backend: the composite positions, the hisi video copy and the update trigger, plus
//! (only with point_layer=1, review M4) the vendor Point layer persist.sys.keystone.lt/rt/lb/rb.
//! Point-layer corners are written shrink-first (src/plan.rs); positions/hisi are written once at
//! the end (review M5). After the update trigger the props are given time to settle (the vendor
//! HAL may rewrite positions with its own outward rounding, review H4) and are then verified
//! within 1 px. Nothing is written unless the originals could be read and snapshotted, and every
//! failure rolls back to the values read before the write, incl. the vendor 3D layer (H3).
use std::collections::BTreeMap;
use std::fs;
use std::thread::sleep;
use std::time::{Duration, Instant};

use pixaks::geometry::Quad;
use pixaks::kv::Kv;
use pixaks::parse::{self, Focus};
use pixaks::plan;
use pixaks::quad::{self, Mapping};

use super::logx::log;
use super::{paths, props};

pub const K_POS: &str = "persist.sys.keystone.positions";
pub const K_HISI: &str = "persist.hisi.keystone.positions";
pub const K_UPDATE: &str = "persist.sys.keystone.update";
/// Point layer in string-slot order TL, TR, BL, BR.
pub const K_POINT: [&str; 4] =
    ["persist.sys.keystone.lt", "persist.sys.keystone.rt", "persist.sys.keystone.lb", "persist.sys.keystone.rb"];
pub const K_3D: [&str; 3] =
    ["persist.newlink.autokeystone_pitch", "persist.newlink.autokeystone_yaw", "persist.newlink.autokeystone_roll"];
pub const K_3D_OVR: [&str; 3] = ["vendor.zy.power.aks.pitch", "vendor.zy.power.aks.yaw", "vendor.zy.power.aks.roll"];
/// vendor-off keys (props path; interceptAutoKeystone(2) level, toggle, boot/shift triggers).
/// The sensor mission is NOT touched (no abortSensorsMission: it may power the chip down).
pub const K_VENDOR_OFF: [(&str, &str); 4] = [
    ("vendor.zy.power.aks.level", "2"),
    ("persist.newlink.autokeystone_onoff", "0"),
    ("vendor.zy.power.aks.boot_trigger", "0"),
    ("vendor.zy.power.aks.shift_trigger", "0"),
];
/// Readback tolerance for quad/point props (the vendor HAL rounds outward by up to 1 px).
const TOL_PX: f64 = 1.0;

/// Every key a quad write may touch (and therefore backs up and rolls back).
pub fn quad_keys() -> Vec<&'static str> {
    let mut v = vec![K_POS, K_HISI];
    v.extend(K_POINT);
    v.extend(K_3D);
    v.extend(K_3D_OVR);
    v
}

#[derive(Clone, Copy, Debug)]
pub struct WriteOpts {
    /// also write the Point layer (config point_layer=1, only after the A5 screencap test)
    pub point_layer: bool,
    /// zero the vendor 3D layer in the same transaction (rolled back on failure)
    pub zero_3d: bool,
}

impl WriteOpts {
    pub fn from_cfg(cfg: &Kv) -> WriteOpts {
        WriteOpts { point_layer: cfg.b("point_layer"), zero_3d: true }
    }
}

fn setv(k: &str, v: &str) -> Result<(), String> {
    props::set(k, v).map_err(|e| format!("setprop {k}: {e}"))
}

/// Load original.props (must be a trusted root file, review H2).
fn load_snapshot() -> Result<Kv, String> {
    let p = paths::original();
    if fs::symlink_metadata(&p).is_err() {
        return Err(format!("no snapshot at {}", p.display()));
    }
    let kv = super::load_trusted(&p)?;
    if kv.raw(K_POS).is_none() {
        return Err(format!("{} is damaged (no {K_POS}); refusing", p.display()));
    }
    Ok(kv)
}

/// Snapshot all keystone-related props once, before the first write. Refuses (and nothing may be
/// written) if the listing cannot be read or lacks the positions prop.
pub fn ensure_snapshot() -> Result<Kv, String> {
    let p = paths::original();
    if fs::symlink_metadata(&p).is_ok() {
        return load_snapshot();
    }
    let all = props::all().map_err(|e| format!("readback of original props failed: {e}"))?;
    let mut kv = Kv::default();
    for (k, v) in all.iter().filter(|(k, _)| parse::is_snapshot_key(k)) {
        kv.set(k, v);
    }
    let pos = kv.raw(K_POS).ok_or("readback of original props failed: no positions prop")?;
    if parse::parse_positions(pos).is_none() {
        return Err(format!("original positions '{pos}' unparsable; refusing to write"));
    }
    kv.save(&p, "PixaKeystone snapshot of the original keystone props (written once, before the first write).\n`pixaks restore` writes these back exactly.")
        .map_err(|e| format!("save snapshot: {e}"))?;
    log(&format!("snapshot saved: {} keys", kv.items.len()));
    Ok(kv)
}

/// Current values of every key a quad write touches. Fails if any read fails.
pub fn read_quad_keys() -> Result<BTreeMap<String, String>, String> {
    let mut m = BTreeMap::new();
    for k in quad_keys() {
        let v = props::get(k).map_err(|e| format!("readback of {k} failed: {e}"))?;
        m.insert(k.to_string(), v);
    }
    Ok(m)
}

pub fn current_positions() -> Result<Quad, String> {
    let s = props::get(K_POS).map_err(|e| format!("readback of {K_POS} failed: {e}"))?;
    parse::parse_positions(&s).ok_or_else(|| format!("{K_POS}='{s}' unparsable"))
}

/// Point layer values as one "x,y|x,y|x,y|x,y" string (state.conf applied_points).
pub fn point_layer_string() -> Result<String, String> {
    let mut v = Vec::new();
    for k in K_POINT {
        v.push(props::get(k).map_err(|e| format!("readback of {k} failed: {e}"))?);
    }
    Ok(v.join("|"))
}

fn point_quad(get: impl Fn(&str) -> Option<String>) -> Option<Quad> {
    let mut q = [(0.0, 0.0); 4];
    for (i, k) in K_POINT.iter().enumerate() {
        q[i] = parse::parse_point(&get(k)?)?;
    }
    Some(q)
}

/// Point layer only, one corner per step, every intermediate quad convex.
fn run_point_steps(from: &Quad, to: &Quad, cyc: [usize; 4]) -> Result<(), String> {
    for st in plan::plan(from, to, cyc)? {
        setv(K_POINT[st.slot], &quad::fmt_point(st.quad[st.slot]))?;
    }
    Ok(())
}

/// Apply a vendor-space quad (positions order TL TR BL BR, y-up) through the vendor keystone
/// service. Verified on the device 2026-11-29: writing persist.sys.keystone.positions alone does
/// NOT move the warp (the props are only the service's record); CusEx.setNativeKeystone(int[8])
/// does, and the service then rewrites positions/hisi itself. Native format = per-corner insets
/// from the nearest panel edges: TL (x, H-y), TR (W-x, H-y), BL (x, y), BR (W-x, y).
pub fn native_set(q: &Quad) -> Result<(), String> {
    use pixaks::geometry::{H, W};
    let r = quad::round_clamp(q);
    let ins = [
        r[0].0, H - r[0].1,
        W - r[1].0, H - r[1].1,
        r[2].0, r[2].1,
        W - r[3].0, r[3].1,
    ];
    let args: Vec<String> = ins.iter().map(|v| format!("{}", v.round().max(0.0) as i64)).collect();
    let dex = paths::dir().join("ksbridge.dex");
    if !dex.is_file() {
        return Err(format!("{} missing (vendor bridge)", dex.display()));
    }
    let cp = format!("{}:/system/framework/HitvShare.jar", dex.display());
    let out = std::process::Command::new("/system/bin/app_process")
        .env("CLASSPATH", cp)
        .arg("/")
        .arg("KsBridge")
        .arg("set")
        .args(&args)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("bridge exec failed: {e}"))?;
    let s = String::from_utf8_lossy(&out.stdout);
    let rc = s.lines().last().unwrap_or("").trim().to_string();
    if !out.status.success() || rc != "0" {
        return Err(format!("setNativeKeystone({}) returned '{}'", args.join(" "), rc));
    }
    Ok(())
}

/// Review H4: after the update trigger the vendor HAL / SurfaceFlinger may rewrite positions.
/// Poll every 200 ms (max 3 s) until two consecutive reads of positions, hisi and the Point
/// layer are identical.
fn settle() {
    let keys: Vec<&str> = [K_POS, K_HISI].into_iter().chain(K_POINT).collect();
    let read = || keys.iter().map(|k| props::get_or_empty(k)).collect::<Vec<_>>();
    let t0 = Instant::now();
    let mut prev = read();
    while t0.elapsed() < Duration::from_secs(3) {
        sleep(Duration::from_millis(200));
        let cur = read();
        if cur == prev {
            return;
        }
        prev = cur;
    }
    log("props still changing 3 s after the update trigger");
}

fn verify(expect: &[(String, String)]) -> Vec<String> {
    let mut bad = Vec::new();
    for (k, v) in expect {
        match props::get(k) {
            Ok(got) if parse::prop_values_match(&got, v, TOL_PX) => {}
            Ok(got) => bad.push(format!("{k}: expected '{v}' got '{got}'")),
            Err(e) => bad.push(format!("{k}: readback failed: {e}")),
        }
    }
    bad
}

/// Zero the vendor 3D (Quadrilateral) layer so the vendor cannot re-apply it. Returns what is
/// expected afterwards. Only called inside write_quad, after the snapshot and the backup.
fn zero_3d() -> Result<Vec<(String, String)>, String> {
    let mut changed = Vec::new();
    let mut expect = Vec::new();
    for k in K_3D {
        let v = props::get(k).map_err(|e| format!("readback of {k} failed: {e}"))?;
        if v.trim() != "0" {
            setv(k, "0")?;
            changed.push(format!("{k}: {v} -> 0"));
        }
        expect.push((k.to_string(), "0".to_string()));
    }
    for k in K_3D_OVR {
        let v = props::get_or_empty(k);
        if !v.trim().is_empty() && v.trim().parse::<f64>().map(|x| x != 0.0).unwrap_or(true) {
            setv(k, "0")?;
            changed.push(format!("{k}: {v} -> 0"));
            expect.push((k.to_string(), "0".to_string()));
        }
    }
    if !changed.is_empty() {
        log(&format!("vendor 3D zeroed: {}", changed.join(", ")));
    }
    Ok(expect)
}

/// Write a vendor-space quad (string order): [vendor 3D zero] + [Point layer] + positions + hisi
/// + update, settle, readback within 1 px. On any failure every key of `quad_keys()` goes back
/// to the value read before the write.
pub fn write_quad(vendor: &Quad, hisi: &Quad, mapping: &Mapping, opts: WriteOpts) -> Result<(), String> {
    ensure_snapshot()?;
    let orig = read_quad_keys()?;
    let to = quad::round_clamp(vendor);
    let cyc = mapping.cyclic_slots();
    let res = (|| -> Result<(), String> {
        let mut expect: Vec<(String, String)> = Vec::new();
        if opts.zero_3d {
            expect.extend(zero_3d()?);
        }
        if opts.point_layer {
            if let Some(from) = point_quad(|k| orig.get(k).cloned()) {
                run_point_steps(&quad::round_clamp(&from), &to, cyc)?;
            }
            for i in 0..4 {
                let v = quad::fmt_point(to[i]);
                if props::get_or_empty(K_POINT[i]) != v {
                    setv(K_POINT[i], &v)?;
                }
                expect.push((K_POINT[i].to_string(), v));
            }
        }
        // The vendor service owns the warp: apply through it, then it rewrites positions + the
        // hisi video copy itself (hisi is the service's own float rounding, so only positions
        // is verified, within 1 px).
        let _ = hisi;
        native_set(&to)?;
        expect.push((K_POS.into(), quad::fmt_positions_int(&to)));
        settle();
        let bad = verify(&expect);
        if bad.is_empty() {
            Ok(())
        } else {
            Err(format!("readback mismatch: {}", bad.join("; ")))
        }
    })();
    if let Err(e) = res {
        log(&format!("write failed ({e}); rolling back"));
        let back: Vec<(String, String)> = orig.into_iter().collect();
        if let Err(e2) = restore_values(&back, mapping) {
            return Err(format!("{e}; ROLLBACK ALSO FAILED: {e2}"));
        }
        return Err(e);
    }
    log(&format!("wrote quad {}{}", quad::fmt_positions_int(&to), if opts.point_layer { " (+Point layer)" } else { "" }));
    Ok(())
}

/// Write exact prop values back (restore / identify reset / rollback). Only keystone keys
/// (snapshot prefixes) are ever written, whatever the file says (review H2). The Point layer
/// goes through the convex step plan; the hisi copy and the update trigger come last.
pub fn restore_values(target: &[(String, String)], mapping: &Mapping) -> Result<(), String> {
    let target: Vec<(String, String)> = target
        .iter()
        .filter(|(k, _)| {
            let ok = parse::is_snapshot_key(k);
            if !ok {
                log(&format!("restore: ignoring non-keystone key {k}"));
            }
            ok
        })
        .cloned()
        .collect();
    let get = |k: &str| target.iter().find(|(a, _)| a == k).map(|(_, v)| v.clone());
    if let (Some(t), Some(c)) = (point_quad(&get), point_quad(|k| props::get(k).ok())) {
        if let Err(e) = run_point_steps(&quad::round_clamp(&c), &quad::round_clamp(&t), mapping.cyclic_slots()) {
            log(&format!("restore: Point layer step plan not usable ({e}); writing directly"));
        }
    }
    let mut expect = Vec::new();
    for (k, v) in &target {
        if k == K_UPDATE || k == K_HISI || k.ends_with("updatetime") {
            continue;
        }
        if props::get(k).map(|c| c != *v).unwrap_or(true) {
            setv(k, v)?;
        }
        expect.push((k.clone(), v.clone()));
    }
    if let Some(h) = get(K_HISI) {
        setv(K_HISI, &h)?;
    }
    setv(K_UPDATE, &get(K_UPDATE).unwrap_or_else(|| "true".into()))?;
    // Props alone do not move the warp on this firmware: push the restored positions through
    // the vendor service so the screen matches the restored record.
    if let Some(q) = get(K_POS).and_then(|p| parse::parse_positions(&p)) {
        native_set(&q)?;
    }
    settle();
    let bad = verify(&expect);
    if bad.is_empty() {
        Ok(())
    } else {
        Err(format!("restore readback mismatch: {}", bad.join("; ")))
    }
}

/// Full restore from original.props.
pub fn restore(mapping: &Mapping) -> Result<usize, String> {
    let kv = load_snapshot()?;
    restore_values(&kv.items, mapping)?;
    log("restored original keystone props");
    Ok(kv.items.len())
}

pub fn vendor_off() -> Result<Vec<String>, String> {
    ensure_snapshot()?;
    let mut changed = Vec::new();
    for (k, v) in K_VENDOR_OFF {
        let cur = props::get(k).map_err(|e| format!("readback of {k} failed: {e}"))?;
        if cur != v {
            setv(k, v)?;
            changed.push(format!("{k}: '{cur}' -> '{v}'"));
        }
    }
    let bad = verify(&K_VENDOR_OFF.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<Vec<_>>());
    if !bad.is_empty() {
        return Err(bad.join("; "));
    }
    log(&format!("vendor-off: {}", if changed.is_empty() { "already off".into() } else { changed.join(", ") }));
    Ok(changed)
}

/// Vendor auto-keystone state back to the snapshot; keys that did not exist (boot/shift
/// triggers on this device) are set to "" again (review L1).
pub fn vendor_on() -> Result<Vec<String>, String> {
    let kv = load_snapshot()?;
    let mut changed = Vec::new();
    for (k, _) in K_VENDOR_OFF {
        let v = kv.raw(k).unwrap_or("").to_string();
        if props::get_or_empty(k) != v {
            setv(k, &v)?;
            changed.push(format!("{k} -> '{v}'"));
        }
    }
    log(&format!("vendor-on: {}", changed.join(", ")));
    Ok(changed)
}

/// Keystone props relevant for user-override detection (review S3).
pub fn override_view() -> Result<Vec<(String, String)>, String> {
    Ok(props::all().map_err(|e| e.to_string())?.into_iter().filter(|(k, _)| parse::is_override_key(k)).collect())
}

/// Differences between two views; quads and points compare within 1 px (vendor re-rounding is
/// not a user override, review finding 10).
pub fn diff_view(a: &[(String, String)], b: &[(String, String)]) -> Vec<String> {
    let ma: BTreeMap<_, _> = a.iter().cloned().collect();
    let mb: BTreeMap<_, _> = b.iter().cloned().collect();
    let mut out = Vec::new();
    for (k, v) in &mb {
        match ma.get(k) {
            Some(old) if parse::prop_values_match(old, v, TOL_PX) => {}
            old => out.push(format!("{k}='{v}' (was '{}')", old.cloned().unwrap_or_default())),
        }
    }
    for k in ma.keys() {
        if !mb.contains_key(k) {
            out.push(format!("{k} removed"));
        }
    }
    out
}

/// Focused activity class (only checked right before an apply; dumpsys is not cheap).
pub fn foreground() -> Focus {
    match props::sh("/system/bin/dumpsys window 2>/dev/null | /system/bin/grep -m1 mCurrentFocus") {
        Ok(t) => parse::classify_focus(&t),
        Err(_) => Focus::Other,
    }
}

pub fn snapshot_exists() -> bool {
    fs::symlink_metadata(paths::original()).is_ok()
}

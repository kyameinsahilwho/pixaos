//! Device side: CLI dispatch and commands.
mod backend;
mod daemon;
mod logx;
mod props;
mod sensor;
mod sys;

use pixaks::attitude::{self, Frame};
use pixaks::geometry::Quad;
use pixaks::filter::Sample;
use pixaks::geometry::{self, FovKind, Measure, ASPECT, W};
use pixaks::kv::{fmt_f, fmt_vec3, Kv, CONFIG_DEFAULTS};
use pixaks::parse;
use pixaks::pipeline::{self, Computed};
use pixaks::quad::{self, Mapping};

use logx::log;
use sensor::{Accel, Source};

pub mod paths {
    use std::path::PathBuf;
    /// /data/vendor is root:root 0771 under /data (system 0771): unlike /data/local (0777, no
    /// sticky bit) no other uid can rename or replace our directory (review H2).
    pub const DEFAULT_DIR: &str = "/data/vendor/pixaks";
    pub fn dir() -> PathBuf {
        PathBuf::from(std::env::var("PIXAKS_DIR").unwrap_or_else(|_| DEFAULT_DIR.into()))
    }
    pub fn config() -> PathBuf {
        dir().join("pixaks.conf")
    }
    pub fn state() -> PathBuf {
        dir().join("state.conf")
    }
    pub fn original() -> PathBuf {
        dir().join("original.props")
    }
    pub fn log() -> PathBuf {
        dir().join("pixaks.log")
    }
    pub fn pid() -> PathBuf {
        dir().join("pixaks.pid")
    }
    pub fn sock() -> PathBuf {
        dir().join("pixaks.sock")
    }
    pub fn disabled() -> PathBuf {
        dir().join("disabled")
    }
}

const CONF_HDR: &str = "PixaKeystone configuration (key=value). Edit with pixaks commands where possible.";
const STATE_HDR: &str = "PixaKeystone runtime state (written by pixaks).";

const USAGE: &str = "pixaks - PixaKeystone (exact auto keystone for the Hi3751 PixaPlay)

read-only:
  status                      config, calibration, blockers, props, daemon
  probe                       sensor sanity: chip id, mode/FS decode, burst check, sigma per axis
  compute [--pitch P --roll R --yaw Y]   dry run of apply
  grid                        (the test grid is shown by the PixaOS launcher Keystone tile)
bring-up (writes; in this order):
  snapshot                    save original keystone props to original.props (no prop writes)
  vendor-off | vendor-on      neutralise / restore vendor auto keystone (props path, chip stays on)
  apply --identity            exact full-panel quad, vendor 3D zeroed
  identify-corner <TL|TR|BL|BR> <px> | identify-corner reset
  set-mapping TL=<corner> TR=<corner> | set-mapping fx=0,fy=0,swap=0 | set-mapping identity
  calibrate-level --bl <h> --br <h> --width <w> [--force]
                              capture g0 after OPTICAL squaring (identity quad, tape-checked);
                              bl/br = bottom-corner heights from the floor, width = bottom width
  calibrate-axis              capture g1 with the nose raised 8..25 deg (mandatory)
  sign-test pitch|roll        pitch: shim under BOTH FRONT feet; roll: under BOTH LEFT feet (right side down)
  set-fov <deg> [diag|horiz] | set-fov throw <ratio>
  set-fov measure <distance> <width> [<height>] | set-fov measure2 <d1> <w1> <d2> <w2>   [--force]
  set-cy <px> | set-cy measure <lens_h> <bottom_h> <top_h> [--force]
  set-yaw <deg> | nudge-yaw <+-0.1..5>
  fix-from-measure <top> <bottom> <left> <right> [<bl_height> <br_height>]
  set <key> <value>           any documented config key
  enable                      enabled=1 (daemon auto mode)
run:
  apply [--pitch P --roll R --yaw Y] [--dry-run] [--force]
  daemon [--detach] [--delay S]
  ctl <status|apply|reapply|reload|pause|resume|stop>
  stop                        stop the daemon only
  off                         stop daemon, restore the original vendor state exactly, enabled=0
  restore                     write original.props back exactly
kill switch: touch /data/vendor/pixaks/disabled";

pub fn main() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().cloned().unwrap_or_default();
    let rest: Vec<String> = args.iter().skip(1).cloned().collect();
    let r = match cmd.as_str() {
        "status" => cmd_status(),
        "probe" => cmd_probe(),
        "snapshot" => backend::ensure_snapshot().map(|kv| {
            println!("snapshot {} ({} keys)", paths::original().display(), kv.items.len());
        }),
        "restore" => cmd_restore(),
        "identify-corner" => cmd_identify(&rest),
        "set-mapping" => cmd_set_mapping(&rest),
        "calibrate-level" => cmd_calibrate_level(&rest),
        "calibrate-axis" => cmd_calibrate_axis(),
        "sign-test" => cmd_sign_test(&rest),
        "set-yaw" => cmd_yaw(&rest, false),
        "nudge-yaw" => cmd_yaw(&rest, true),
        "set-fov" => cmd_set_fov(&rest),
        "set-cy" => cmd_set_cy(&rest),
        "set" => cmd_set(&rest),
        "fix-from-measure" => cmd_fix(&rest),
        "enable" => cmd_enable(),
        "apply" => cmd_apply(&rest, false),
        "compute" => cmd_apply(&rest, true),
        "grid" => {
            println!("The test grid (border, 16x9 grid, circles, diagonals) is drawn by the PixaOS launcher Keystone tile; pixaks draws nothing.");
            Ok(())
        }
        "daemon" => {
            let delay = opt(&rest, "--delay").and_then(|v| v.parse().ok()).unwrap_or(0);
            return daemon::run(flag(&rest, "--detach"), delay);
        }
        "ctl" => daemon::ctl(&rest.join(" ")).map(|s| println!("{s}")),
        "stop" => cmd_stop(),
        "off" => cmd_off(),
        "vendor-off" => require_writable().and_then(|_| backend::vendor_off()).map(|c| print_changes("vendor-off", &c)).and_then(|_| check_sensor_alive()),
        "vendor-on" => backend::vendor_on().map(|c| print_changes("vendor-on", &c)),
        "help" | "-h" | "--help" | "" => {
            println!("{USAGE}");
            Ok(())
        }
        x => Err(format!("unknown command '{x}'\n\n{USAGE}")),
    };
    match r {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("pixaks {cmd}: {e}");
            1
        }
    }
}

// ---------------------------------------------------------------------------------------------
// helpers

fn opt(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1).cloned())
}
fn flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}
fn num(s: Option<&String>, what: &str) -> Result<f64, String> {
    let s = s.ok_or_else(|| format!("missing {what}"))?;
    let v: f64 = s.trim().parse().map_err(|_| format!("bad {what} '{s}'"))?;
    if v.is_finite() {
        Ok(v)
    } else {
        Err(format!("bad {what}"))
    }
}

fn print_changes(what: &str, c: &[String]) {
    if c.is_empty() {
        println!("{what}: nothing to change");
    }
    for l in c {
        println!("{what}: {l}");
    }
}

pub fn kill_switch() -> bool {
    paths::disabled().exists()
}

fn require_writable() -> Result<(), String> {
    if kill_switch() {
        return Err(format!("kill switch {} present; remove it to allow writes", paths::disabled().display()));
    }
    Ok(())
}

/// Load a key=value file a root process will act on. As root the file and its directory must be
/// root-owned, not symlinks and not group/world-writable (review H2). Missing file = defaults.
pub fn load_trusted(p: &std::path::Path) -> Result<Kv, String> {
    if std::fs::symlink_metadata(p).is_err() {
        return Ok(Kv::default());
    }
    if sys::uid() == 0 {
        if let Some(d) = p.parent() {
            sys::check_trusted(d)?;
        }
        sys::check_trusted(p)?;
    }
    Kv::load(p).map_err(|e| format!("read {}: {e}", p.display()))
}

pub fn load_cfg() -> Result<Kv, String> {
    load_trusted(&paths::config())
}
fn save_cfg(cfg: &Kv) -> Result<(), String> {
    cfg.save(&paths::config(), CONF_HDR).map_err(|e| format!("save config: {e}"))
}

pub fn save_kv(k: &str, v: &str) {
    let mut st = Kv::load_or_default(&paths::state());
    st.set(k, v);
    let _ = st.save(&paths::state(), STATE_HDR);
}

pub fn save_error(e: &str) {
    save_kv("last_error", &format!("{} {e}", logx::now_s()));
}

pub fn save_applied(cfg: &Kv, m: Sample, c: &Computed, reason: &str) {
    let mut st = Kv::load_or_default(&paths::state());
    st.setf("applied_theta", m.theta);
    st.setf("applied_phi", m.phi);
    st.setf("applied_yaw", c.pose.yaw);
    st.set("applied_vendor", &quad::fmt_positions_int(&c.vendor));
    st.set("applied_logical", &quad::fmt_positions_int(&c.logical_gl));
    st.set("applied_mapping", &cfg.get("mapping"));
    // Point layer as it is after the write (ours with point_layer=1, else untouched): a later
    // difference means a user FourPoint edit (review M2)
    st.set("applied_points", &backend::point_layer_string().unwrap_or_default());
    st.set("applied_reason", reason);
    st.set("applied_at", &logx::now_s().to_string());
    st.set("forward", &format!(
        "aspect {:.4} top/bottom {:.4} left/right {:.4}",
        c.forward.aspect, c.forward.top_bottom, c.forward.left_right
    ));
    st.set("last_error", "");
    let _ = st.save(&paths::state(), STATE_HDR);
}

pub fn daemon_pid() -> Option<i32> {
    let pid: i32 = std::fs::read_to_string(paths::pid()).ok()?.trim().parse().ok()?;
    let cmd = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    if sys::process_alive(pid) && String::from_utf8_lossy(&cmd).contains("pixaks") {
        Some(pid)
    } else {
        None
    }
}

fn require_no_daemon() -> Result<(), String> {
    if let Some(p) = daemon_pid() {
        return Err(format!("daemon running (pid {p}); run `pixaks stop` first"));
    }
    Ok(())
}

/// Conditions for automatic (sensor-driven) operation.
pub fn auto_blockers(cfg: &Kv) -> Vec<String> {
    let mut b = Vec::new();
    if !cfg.b("mapping_set") {
        b.push("corner mapping not identified (identify-corner + set-mapping)".to_string());
    }
    if cfg.get("source").trim() != "vendor" {
        if let Err(e) = sensor::frame_from(cfg) {
            b.push(e);
        }
    }
    if !cfg.b("sign_pitch_ok") || !cfg.b("sign_roll_ok") {
        b.push("sign tests not passed (sign-test pitch, sign-test roll)".into());
    }
    if !cfg.b("fov_measured") {
        b.push("field of view not measured (set-fov)".into());
    }
    if !cfg.b("cy_measured") {
        b.push("lens offset cy not measured (set-cy measure)".into());
    }
    let mm = props::get_or_empty("persist.sys.mountingmode");
    let fm = props::get_or_empty("persist.sys.fac_flipmode");
    if cfg.get("calib_mountingmode") != mm || cfg.get("calib_flipmode") != fm {
        b.push(format!(
            "mounting/flip mode ({mm}/{fm}) differs from calibration ({}/{}); recalibrate",
            cfg.get("calib_mountingmode"),
            cfg.get("calib_flipmode")
        ));
    }
    b
}

fn print_computed(c: &Computed) {
    println!(
        "pose: pitch {:.2} roll {:.2} yaw {:.2} (trims {:.2}/{:.2})",
        c.pose.pitch, c.pose.roll, c.pose.yaw, c.pose.trim_pitch, c.pose.trim_roll
    );
    println!("logical GL TL|TR|BL|BR: {}", quad::fmt_positions_int(&c.logical_gl));
    println!("vendor positions:       {}", quad::fmt_positions_int(&c.vendor));
    println!("vendor hisi copy:       {}", quad::fmt_positions_float(&c.vendor_float));
    println!(
        "forward check (model, not physical proof): aspect {:.4} (16:9 = {:.4}) top/bottom {:.4} left/right {:.4}",
        c.forward.aspect, ASPECT, c.forward.top_bottom, c.forward.left_right
    );
}

/// One-shot write used by apply and config changes when no daemon runs.
fn write_computed(cfg: &Kv, m: Sample, c: &Computed, reason: &str) -> Result<(), String> {
    require_writable()?;
    backend::write_quad(&c.vendor, &c.vendor_float, &pipeline::mapping_from(cfg), backend::WriteOpts::from_cfg(cfg))?;
    save_applied(cfg, m, c, reason);
    log(&format!("applied ({reason}) {}", quad::fmt_positions_int(&c.vendor)));
    Ok(())
}

/// After a config change: let the daemon re-apply, or re-apply once with the last attitude.
fn reapply_after_change() -> Result<(), String> {
    if daemon_pid().is_some() {
        println!("{}", daemon::ctl("reapply")?);
        return Ok(());
    }
    let st = Kv::load_or_default(&paths::state());
    if st.raw("applied_theta").is_none() {
        println!("saved (nothing applied yet; run `pixaks apply`)");
        return Ok(());
    }
    let cfg = load_cfg()?;
    let m = Sample::new(st.f("applied_theta"), st.f("applied_phi"));
    let c = pipeline::compute(&cfg, m.theta, m.phi)?;
    write_computed(&cfg, m, &c, "config-change")?;
    print_computed(&c);
    Ok(())
}

fn check_sensor_alive() -> Result<(), String> {
    // review: after vendor-off the chip must still be sampling.
    let cfg = load_cfg()?;
    if cfg.get("source").trim() == "vendor" {
        return Ok(());
    }
    let acc = match Accel::open(&cfg) {
        Ok(a) => a,
        Err(e) => {
            println!("sensor check skipped: {e}");
            return Ok(());
        }
    };
    let b = sensor::burst(&acc, 10, 100).map_err(|e| e.to_string())?;
    let distinct = {
        let mut v = b.raws.clone();
        v.sort();
        v.dedup();
        v.len()
    };
    if !acc.info.powered || distinct < 2 {
        return Err(format!(
            "sensor data is NOT changing after vendor-off (ODR {} Hz, {distinct} distinct samples); run vendor-on",
            acc.info.odr_hz
        ));
    }
    println!("sensor still live: {distinct}/10 distinct samples, ODR {} Hz", acc.info.odr_hz);
    Ok(())
}

/// Is the full-panel identity quad on the wall (positions within 1 px, any slot order)?
fn identity_now(cfg: &Kv) -> Result<(bool, Quad), String> {
    let cur = backend::current_positions()?;
    let id = pipeline::identity(cfg);
    let ok = cur.iter().all(|p| id.iter().any(|q| (p.0 - q.0).abs() <= 1.0 && (p.1 - q.1).abs() <= 1.0));
    Ok((ok, cur))
}

/// Positional arguments (flags starting with "--" removed).
fn positional(rest: &[String]) -> Vec<String> {
    rest.iter().filter(|a| !a.starts_with("--")).cloned().collect()
}

/// Review finding 9: the optics formulas are only valid with the identity quad, the projector
/// level (pitch 0) and square to the wall. Checks the quad and, when the sensor is usable,
/// |pitch| < 0.3 deg. Squareness (left/right heights equal) is the user's tape check.
fn require_square_setup(cfg: &Kv, rest: &[String], what: &str) -> Result<(), String> {
    if flag(rest, "--force") {
        println!("--force: identity/level preconditions NOT checked");
        return Ok(());
    }
    let (ok, cur) = identity_now(cfg)?;
    if !ok {
        return Err(format!(
            "{what} needs the full-panel identity quad on the wall (current {}); run `pixaks apply --identity` (or --force)",
            quad::fmt_positions_int(&cur)
        ));
    }
    if sys::uid() == 0 {
        match Source::open(cfg) {
            Ok(src) => {
                let m = src.measure(cfg, 15.0)?;
                if m.theta.abs() >= 0.3 {
                    return Err(format!(
                        "{what} needs the projector level: pitch reads {:.2} deg (need |pitch| < 0.3); square it optically first (or --force)",
                        m.theta
                    ));
                }
                println!("level check: pitch {:.2} roll {:.2} deg", m.theta, m.phi);
            }
            Err(e) => println!("note: level not checked by the sensor ({e})"),
        }
    }
    println!("make sure the projector is square to the wall (left and right image heights equal)");
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// commands

fn cmd_status() -> Result<(), String> {
    let cfg = load_cfg()?;
    let st = Kv::load_or_default(&paths::state());
    println!("== config ({})", paths::config().display());
    for (k, _, _) in CONFIG_DEFAULTS {
        println!("  {k}={}", cfg.get(k));
    }
    let o = pipeline::optics_from(&cfg);
    println!(
        "  -> fx {:.1} fy {:.1} cx {:.1} cy {:.1} (throw ratio {:.3})",
        o.fx, o.fy, o.cx, o.cy, o.fx / W
    );
    println!("== warnings");
    if !cfg.b("fov_measured") {
        println!("  field of view UNMEASURED (ini 43 deg diag in use)");
    }
    if !cfg.b("cy_measured") {
        println!("  lens offset cy UNMEASURED");
    }
    if !cfg.b("point_layer") {
        println!("  point_layer=0: Point layer not written; a vendor recompute is detected as an override (see README A5)");
    }
    println!("  lens distortion (barrel/pincushion) cannot be corrected with 4 corners: edges may bow ~0.5-1%");
    println!("  the warp may be affine per triangle (A6): check grid diagonals for a kink");
    let bl = auto_blockers(&cfg);
    println!("== auto mode: {}", if bl.is_empty() { "ready".to_string() } else { "BLOCKED".to_string() });
    for b in &bl {
        println!("  - {b}");
    }
    if kill_switch() {
        println!("  - kill switch present");
    }
    println!("== state ({})", paths::state().display());
    for (k, v) in &st.items {
        println!("  {k}={v}");
    }
    println!("== props");
    for k in [backend::K_POS, backend::K_HISI, backend::K_UPDATE]
        .iter()
        .chain(backend::K_POINT.iter())
        .chain(backend::K_3D.iter())
        .chain(["persist.newlink.autokeystone_onoff", "vendor.zy.power.aks.level", "vendor.zy.power.aks.mode", "vendor.zy.power.aks.boot_trigger", "persist.sys.mountingmode", "persist.sys.fac_flipmode"].iter())
    {
        println!("  {k}={}", props::get_or_empty(k));
    }
    println!("  snapshot: {}", if backend::snapshot_exists() { "present" } else { "none yet" });
    println!("== daemon");
    match daemon_pid() {
        Some(p) => println!("  pid {p}\n{}", daemon::ctl("status").unwrap_or_else(|e| e)),
        None => println!("  not running"),
    }
    if sys::uid() == 0 && cfg.get("source").trim() != "vendor" {
        if let (Ok(acc), Ok(f)) = (Accel::open(&cfg), sensor::frame_from(&cfg)) {
            if let Ok(b) = sensor::burst(&acc, 8, 20) {
                if let Some(g) = attitude::mean_dir(&b.dirs) {
                    let (t, p) = f.angles(g);
                    println!("== sensor now: pitch {t:.2} roll {p:.2} (|a| {:.3} g)", b.mags.iter().sum::<f64>() / b.mags.len() as f64);
                }
            }
        }
    }
    Ok(())
}

fn cmd_probe() -> Result<(), String> {
    let mut cfg = load_cfg()?;
    let acc = Accel::open(&cfg)?;
    println!("bus {} addr 0x{:02x}: WHO_AM_I 0x{:02x} -> {}", pixaks::accel::I2C_BUS, acc.addr, acc.whoami, acc.chip.name());
    let i = &acc.info;
    println!(
        "CTRL1 0x{:02x}, FS reg 0x{:02x}: {}, ODR {} Hz, {} bit, FS +-{} g, {:.4} mg/LSB16{}",
        acc.ctrl1,
        acc.fsreg,
        i.mode,
        i.odr_hz,
        i.bits,
        i.fs_g,
        i.mg_per_lsb16,
        if i.low_noise { ", low-noise" } else { "" }
    );
    if let Ok(c2) = acc.reg(pixaks::accel::REG_CTRL2) {
        println!("CTRL2 0x{c2:02x}");
    }
    if !i.powered {
        println!("WARNING: ODR is 0 (chip powered down by the vendor); data will be stale");
    }
    if let Some(t) = acc.temp_raw() {
        println!("OUT_T raw {t} (~{} C)", 25 + t as i32);
    }
    let r1 = acc.read_raw().map_err(|e| e.to_string())?;
    let rs = acc.read_raw_single().map_err(|e| e.to_string())?;
    let r2 = acc.read_raw().map_err(|e| e.to_string())?;
    let dev = (0..3).map(|k| (rs[k] as i32 - (r1[k] as i32 + r2[k] as i32) / 2).abs()).max().unwrap_or(0);
    println!("burst {r1:?} / single {rs:?} / burst {r2:?}: max deviation {dev} LSB16 {}", if dev < 2000 { "(consistent)" } else { "(CHECK burst auto-increment)" });
    // freshness + noise
    let mut drdy = 0;
    let mut raws = Vec::new();
    for _ in 0..50 {
        if let Ok(s) = acc.status() {
            if s & acc.chip.drdy_mask() != 0 {
                drdy += 1;
            }
        }
        raws.push(acc.read_raw().map_err(|e| e.to_string())?);
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let mut d = raws.clone();
    d.sort();
    d.dedup();
    println!("50 samples over ~1 s: {} distinct, DRDY seen {drdy} times", d.len());
    let mg: Vec<[f64; 3]> = raws.iter().map(|r| pixaks::accel::to_g(*r, i.mg_per_lsb16)).collect();
    let mean = |k: usize| mg.iter().map(|v| v[k]).sum::<f64>() / mg.len() as f64;
    let sd = |k: usize| {
        let m = mean(k);
        (mg.iter().map(|v| (v[k] - m).powi(2)).sum::<f64>() / (mg.len() - 1) as f64).sqrt()
    };
    println!(
        "mean g ({:.4}, {:.4}, {:.4}) |g| {:.4}; sigma per axis {:.2} / {:.2} / {:.2} mg",
        mean(0),
        mean(1),
        mean(2),
        attitude::norm([mean(0), mean(1), mean(2)]),
        sd(0) * 1000.0,
        sd(1) * 1000.0,
        sd(2) * 1000.0
    );
    let dirs: Vec<_> = mg.iter().filter_map(|a| attitude::gravity_dir(*a)).collect();
    if let Some((_, dev)) = attitude::deviations(&dirs) {
        let n = dev.len() as f64;
        let s = |sel: fn(&(f64, f64)) -> f64| {
            let m = dev.iter().map(sel).sum::<f64>() / n;
            (dev.iter().map(|x| (sel(x) - m).powi(2)).sum::<f64>() / (n - 1.0)).sqrt()
        };
        let sigma = s(|x| x.0).max(s(|x| x.1)).max(0.005);
        println!("angle noise sigma {sigma:.3} deg/sample (stability limit {:.3} deg)", 0.08f64.max(3.0 * sigma));
        if d.len() < 5 {
            println!("WARNING: data looks stale; sigma not saved");
        } else {
            cfg.setf("sigma_deg", sigma);
            cfg.set("i2c_addr", &format!("0x{:02x}", acc.addr));
            save_cfg(&cfg)?;
            println!("saved sigma_deg and i2c_addr to {}", paths::config().display());
        }
    }
    if let Ok(f) = sensor::frame_from(&cfg) {
        if let Some(g) = attitude::mean_dir(&dirs) {
            let (t, p) = f.angles(g);
            println!("attitude: pitch {t:.2} roll {p:.2}");
        }
    }
    Ok(())
}

fn cmd_restore() -> Result<(), String> {
    require_no_daemon()?;
    let n = backend::restore(&pipeline::mapping_from(&load_cfg()?))?;
    let mut st = Kv::load_or_default(&paths::state());
    for k in ["applied_theta", "applied_phi", "applied_vendor", "applied_logical"] {
        st.remove(k);
    }
    let _ = st.save(&paths::state(), STATE_HDR);
    println!("restored {n} props from {}", paths::original().display());
    Ok(())
}

fn cmd_identify(rest: &[String]) -> Result<(), String> {
    require_no_daemon()?;
    let what = rest.first().ok_or("usage: identify-corner <TL|TR|BL|BR> <px> | identify-corner reset")?;
    let mut st = Kv::load_or_default(&paths::state());
    let cfg = load_cfg()?;
    let keys: Vec<String> = backend::quad_keys().iter().map(|k| format!("idbk.{k}")).collect();
    if what == "reset" {
        let back: Vec<(String, String)> = keys
            .iter()
            .filter_map(|k| st.raw(k).map(|v| (k.trim_start_matches("idbk.").to_string(), v.to_string())))
            .collect();
        if back.len() != keys.len() {
            return Err("no identify test in progress".into());
        }
        backend::restore_values(&back, &Mapping::IDENTITY)?;
        for k in &keys {
            st.remove(k);
        }
        let _ = st.save(&paths::state(), STATE_HDR);
        println!("identify test undone");
        return Ok(());
    }
    require_writable()?;
    let slot = quad::corner_index(what).ok_or("corner must be TL, TR, BL or BR")?;
    let px = num(rest.get(1), "px")?.clamp(10.0, 120.0);
    if st.raw(&keys[0]).is_none() {
        backend::ensure_snapshot()?;
        let cur = backend::read_quad_keys()?;
        for (k, v) in &cur {
            st.set(&format!("idbk.{k}"), v);
        }
        st.save(&paths::state(), STATE_HDR).map_err(|e| e.to_string())?;
    }
    let base = parse::parse_positions(st.raw(&format!("idbk.{}", backend::K_POS)).unwrap_or("")).ok_or("backup positions unparsable")?;
    let moved = quad::move_inward(&base, slot, px);
    if !quad::is_convex(&moved) {
        return Err("moved quad would not be convex".into());
    }
    // vendor 3D zeroed in the same transaction: otherwise a vendor recompute would apply the 3D
    // warp on top of a quad that already contains it (review nit)
    let opts = backend::WriteOpts { point_layer: cfg.b("point_layer"), zero_3d: true };
    backend::write_quad(&moved, &moved, &Mapping::IDENTITY, opts)?;
    println!(
        "moved vendor slot {} ({}) inward by {px:.0} px: {}",
        quad::NAMES[slot],
        backend::K_POINT[slot],
        quad::fmt_positions_int(&moved)
    );
    println!("Which WALL corner moved (TL/TR/BL/BR as you face the image)? Test slots TL and TR, then:");
    println!("  pixaks set-mapping TL=<wall corner> TR=<wall corner>    and    pixaks identify-corner reset");
    Ok(())
}

fn cmd_set_mapping(rest: &[String]) -> Result<(), String> {
    let joined = rest.join(",");
    let m = if joined == "identity" {
        Mapping::IDENTITY
    } else if let Some(m) = Mapping::decode(&joined) {
        m
    } else {
        let mut w0 = None;
        let mut w1 = None;
        for a in rest {
            let (k, v) = a.split_once('=').ok_or("usage: set-mapping TL=<corner> TR=<corner>")?;
            let wall = quad::corner_index(v).ok_or_else(|| format!("bad corner '{v}'"))?;
            match quad::corner_index(k) {
                Some(0) => w0 = Some(wall),
                Some(1) => w1 = Some(wall),
                _ => return Err("observations must be for slots TL and TR".into()),
            }
        }
        Mapping::from_observations(w0.ok_or("missing TL=")?, w1.ok_or("missing TR=")?)?
    };
    let mut cfg = load_cfg()?;
    cfg.set("mapping", &m.encode());
    cfg.set("mapping_set", "1");
    save_cfg(&cfg)?;
    println!("mapping {} saved", m.encode());
    for s in 0..4 {
        println!("  vendor slot {} -> wall {}", quad::NAMES[s], quad::NAMES[m.wall_of_slot(s)]);
    }
    Ok(())
}

fn record_modes(cfg: &mut Kv) {
    cfg.set("calib_mountingmode", &props::get_or_empty("persist.sys.mountingmode"));
    cfg.set("calib_flipmode", &props::get_or_empty("persist.sys.fac_flipmode"));
}

fn cmd_calibrate_level(rest: &[String]) -> Result<(), String> {
    let mut cfg = load_cfg()?;
    let force = flag(rest, "--force");
    // review #4: the zero must be taken with the image OPTICALLY square under the identity quad.
    let (is_id, cur) = identity_now(&cfg)?;
    if !is_id && !force {
        return Err(format!(
            "current quad {} is not the full-panel identity; run `pixaks apply --identity`, square the image optically \
             (top/bottom widths within 2 mm, left/right heights equal), then repeat (or --force)",
            quad::fmt_positions_int(&cur)
        ));
    }
    // geometry review finding 5: an identity image of a ROLLED projector is still a rectangle, so
    // squaring does not pin roll. The bottom-corner heights do: the residual roll becomes a body
    // roll trim (exact, see pipeline tests).
    let trim_roll = match (opt(rest, "--bl"), opt(rest, "--br"), opt(rest, "--width")) {
        (Some(bl), Some(br), Some(w)) => {
            let (bl, br, w) = (num(Some(&bl), "--bl")?, num(Some(&br), "--br")?, num(Some(&w), "--width")?);
            if w <= 0.0 {
                return Err("--width must be positive".into());
            }
            let r = attitude::roll_from_bottom_heights(bl, br, w);
            if r.abs() > 1.0 {
                return Err(format!(
                    "bottom corners differ by {:.1} (roll {r:.2} deg); shim the projector to within 1 deg of level and repeat",
                    bl - br
                ));
            }
            println!("bottom corners: left {bl} right {br} over {w} -> residual roll {r:.3} deg (stored as trim_roll)");
            r
        }
        (None, None, None) if force => {
            println!("WARNING: roll zero not pinned (no --bl/--br/--width): trim_roll = 0");
            0.0
        }
        _ => {
            return Err("usage: calibrate-level --bl <bottom-left height> --br <bottom-right height> --width <bottom width> \
                        (same unit, heights from the floor, as you face the image) [--force]"
                .into())
        }
    };
    if cfg.get("source").trim() == "vendor" {
        let o = sensor::vendor_raw(&cfg)?;
        cfg.setf("vendor_zero_pitch", o.pitch);
        cfg.setf("vendor_zero_roll", o.roll);
        println!("vendor zero: pitch {} roll {}", o.pitch, o.roll);
    } else {
        let acc = Accel::open(&cfg)?;
        println!("hold still: collecting (needs SE < 0.02 deg)...");
        let s = sensor::collect_stable(&acc, cfg.f("sigma_deg"), 0.02, 40.0)?;
        // geometry review finding 2: a nose-up capture made against a different level is stale
        if let (Some(old), Some(_)) = (cfg.vec3("g0"), cfg.vec3("g1")) {
            let moved = attitude::angle_between(old, s.dir);
            if moved > 0.1 {
                cfg.remove("g1");
                cfg.set("sign_pitch_ok", "0");
                cfg.set("sign_roll_ok", "0");
                println!("level differs by {moved:.2} deg from the previous calibration: forward axis and sign tests cleared (rerun calibrate-axis and both sign tests)");
            }
        }
        cfg.set("g0", &fmt_vec3(s.dir));
        if let Some(t) = acc.temp_raw() {
            cfg.set("calib_temp_raw", &t.to_string());
        }
        println!("g0 = {} ({} samples, std {:.3} deg, SE {:.4} deg)", fmt_vec3(s.dir), s.n, s.std_deg, s.se_deg);
    }
    cfg.set("trim_pitch", "0");
    cfg.setf("trim_roll", trim_roll);
    // optical squaring also forces the physical yaw to 0
    cfg.set("yaw_user", "0");
    record_modes(&mut cfg);
    save_cfg(&cfg)?;
    log("calibrate-level done");
    println!("level calibration saved (trim_pitch 0, trim_roll {}, yaw 0). Tip: calibrate after ~20 min warm-up (temperature drift).", fmt_f(trim_roll));
    Ok(())
}

fn cmd_calibrate_axis() -> Result<(), String> {
    let mut cfg = load_cfg()?;
    if cfg.get("source").trim() == "vendor" {
        return Err("vendor source: run sign-test pitch / sign-test roll instead".into());
    }
    let g0 = cfg.vec3("g0").ok_or("run calibrate-level first")?;
    let acc = Accel::open(&cfg)?;
    println!("nose raised {}..25 deg (shim under BOTH FRONT feet); hold still...", attitude::MIN_AXIS_TILT);
    let s = sensor::collect_stable(&acc, cfg.f("sigma_deg"), 0.03, 40.0)?;
    let f = Frame::from_level_and_nose_up(g0, s.dir)?;
    let (t, p) = f.angles(s.dir);
    cfg.set("g1", &fmt_vec3(s.dir));
    cfg.set("sign_pitch_ok", "0");
    cfg.set("sign_roll_ok", "0");
    save_cfg(&cfg)?;
    println!("forward axis saved (tilt {:.2} deg; reads pitch {t:.2} roll {p:.2}). Now run sign-test pitch and sign-test roll.", attitude::angle_between(g0, s.dir));
    Ok(())
}

fn cmd_sign_test(rest: &[String]) -> Result<(), String> {
    let axis = rest.first().map(|s| s.as_str()).ok_or("usage: sign-test pitch|roll")?;
    let (key, vkey) = match axis {
        "pitch" => ("sign_pitch_ok", "vendor_sign_pitch"),
        "roll" => ("sign_roll_ok", "vendor_sign_roll"),
        _ => return Err("axis must be pitch or roll".into()),
    };
    let mut cfg = load_cfg()?;
    let vendor = cfg.get("source").trim() == "vendor";
    // Measure with neutral signs in a COPY; only the sign this test determines is written back
    // (geometry review finding 4: the other axis' sign must survive).
    let mut mcfg = cfg.clone();
    mcfg.set("vendor_sign_pitch", "1");
    mcfg.set("vendor_sign_roll", "1");
    mcfg.set("roll_sign", "1");
    let src = Source::open(&mcfg)?;
    let m = src.measure(&mcfg, 20.0)?;
    println!("measured (neutral signs) pitch {:.2} roll {:.2}", m.theta, m.phi);
    let (main, other) = if axis == "pitch" { (m.theta, m.phi) } else { (m.phi, m.theta) };
    if main.abs() < 1.5 {
        return Err(format!("{axis} only {main:.2} deg; use a thicker shim (>= 1.5 deg)"));
    }
    // geometry review finding 3: 30% let a 17 deg forward-axis error through; 5% ~ 3 deg
    let lim = (0.05 * main.abs()).max(0.1);
    if other.abs() > lim {
        return Err(format!(
            "cross-axis {other:.2} deg exceeds {lim:.2} (5% of {main:.2}): put the shim under BOTH {} feet; \
             if it persists the forward axis is off (rerun calibrate-axis with the shim under both front feet)",
            if axis == "pitch" { "front" } else { "left" }
        ));
    }
    if vendor {
        cfg.set(vkey, if main > 0.0 { "1" } else { "-1" });
        cfg.set(key, "1");
        println!("vendor {axis} sign set to {}", if main > 0.0 { "+1" } else { "-1" });
    } else if axis == "pitch" {
        if main > 0.0 {
            cfg.set(key, "1");
            println!("pitch sign test PASSED");
        } else {
            cfg.set(key, "0");
            save_cfg(&cfg)?;
            return Err(format!(
                "pitch sign test FAILED ({main:.2} < 0): the shim must be under the FRONT; if it was, rerun calibrate-axis (nose raised)"
            ));
        }
    } else {
        // geometry review finding 11: a left-handed raw axis convention mirrors roll only
        let rs = if main > 0.0 { "1" } else { "-1" };
        cfg.set("roll_sign", rs);
        cfg.set(key, "1");
        if rs == "1" {
            println!("roll sign test PASSED");
        } else {
            println!("roll read {main:.2} with the LEFT side raised: sensor axes are mirrored, roll_sign set to -1. \
                      If the shim was NOT under the left side, fix it and run the test again.");
        }
    }
    save_cfg(&cfg)?;
    Ok(())
}

fn cmd_yaw(rest: &[String], nudge: bool) -> Result<(), String> {
    let v = num(rest.first(), "degrees")?;
    let mut cfg = load_cfg()?;
    let y = if nudge {
        if v.abs() > 5.0 {
            return Err("nudge must be within +-5 deg".into());
        }
        cfg.f("yaw_user") + v
    } else {
        v
    };
    let max = cfg.f("max_yaw");
    if y.abs() > if max > 0.0 { max } else { 30.0 } {
        return Err(format!("yaw {y:.2} out of range"));
    }
    cfg.setf("yaw_user", y);
    save_cfg(&cfg)?;
    println!("yaw_user = {}", fmt_f(y));
    reapply_after_change()
}

fn cmd_set_fov(rest_all: &[String]) -> Result<(), String> {
    let mut cfg = load_cfg()?;
    let rest = positional(rest_all);
    let mut fy_ratio: Option<f64> = None;
    let (fov, kind) = match rest.first().map(|s| s.as_str()) {
        Some("throw") => {
            let tr = num(rest.get(1), "throw ratio")?;
            (geometry::fov_from_focal(W * tr, FovKind::Diag), FovKind::Diag)
        }
        Some("measure") => {
            // projector level and square, identity quad: f = 1280 * D / W_img (review finding 9)
            require_square_setup(&cfg, rest_all, "set-fov measure")?;
            let d = num(rest.get(1), "distance")?;
            let w = num(rest.get(2), "image width")?;
            if d <= 0.0 || w <= 0.0 {
                return Err("distance and width must be positive".into());
            }
            let f = W * d / w;
            if rest.get(3).is_some() {
                // fy = 720 * D / H_img (square-pixel check, review G8)
                let h = num(rest.get(3), "image height")?;
                let r = (geometry::H * d / h) / f;
                if !(0.9..=1.1).contains(&r) {
                    return Err(format!("fy/fx {r:.3} implausible (image {w} x {h}); re-measure"));
                }
                fy_ratio = Some(r);
            }
            println!("note: D measured from the lens front biases f slightly; `set-fov measure2` avoids it");
            (geometry::fov_from_focal(f, FovKind::Diag), FovKind::Diag)
        }
        Some("measure2") => {
            // two distances: f = 1280 * dD / dW, independent of the projection centre (design §2.5)
            require_square_setup(&cfg, rest_all, "set-fov measure2")?;
            let d1 = num(rest.get(1), "d1")?;
            let w1 = num(rest.get(2), "w1")?;
            let d2 = num(rest.get(3), "d2")?;
            let w2 = num(rest.get(4), "w2")?;
            if (w2 - w1).abs() < 1e-9 || (d2 - d1) / (w2 - w1) <= 0.0 {
                return Err("need two different distances with the farther one giving the wider image".into());
            }
            (geometry::fov_from_focal(W * (d2 - d1) / (w2 - w1), FovKind::Diag), FovKind::Diag)
        }
        _ => {
            let deg = num(rest.first(), "fov degrees")?;
            let kind = match rest.get(1) {
                Some(k) => FovKind::parse(k).ok_or("kind must be diag or horiz")?,
                None => FovKind::Diag,
            };
            (deg, kind)
        }
    };
    if !(15.0..=90.0).contains(&fov) {
        return Err(format!("fov {fov:.2} deg implausible"));
    }
    cfg.setf("fov_deg", fov);
    cfg.set("fov_kind", kind.name());
    cfg.set("fov_measured", "1");
    if let Some(r) = fy_ratio {
        cfg.setf("fy_ratio", r);
        println!("fy/fx = {r:.4}");
    }
    save_cfg(&cfg)?;
    let f = geometry::focal_from_fov(fov, kind);
    println!("fov {} deg {} (f {:.1} px, throw ratio {:.3})", fmt_f(fov), kind.name(), f, f / W);
    reapply_after_change()
}

fn cmd_set_cy(rest_all: &[String]) -> Result<(), String> {
    let mut cfg = load_cfg()?;
    let rest = positional(rest_all);
    let cy = if rest.first().map(|s| s.as_str()) == Some("measure") {
        // cy = 720 (top - lens) / (top - bottom) holds only level + identity (review finding 9)
        require_square_setup(&cfg, rest_all, "set-cy measure")?;
        let lens = num(rest.get(1), "lens height")?;
        let bot = num(rest.get(2), "image bottom height")?;
        let top = num(rest.get(3), "image top height")?;
        if top <= bot {
            return Err("top must be above bottom".into());
        }
        720.0 * (top - lens) / (top - bot)
    } else {
        num(rest.first(), "cy px")?
    };
    if !(-360.0..=1440.0).contains(&cy) {
        return Err(format!("cy {cy:.1} implausible"));
    }
    cfg.setf("cy", cy);
    cfg.set("cy_measured", "1");
    save_cfg(&cfg)?;
    println!("cy = {cy:.1} px ({:.0}% offset)", (cy - 360.0) / 360.0 * 100.0);
    reapply_after_change()
}

fn cmd_set(rest: &[String]) -> Result<(), String> {
    let k = rest.first().ok_or("usage: set <key> <value>")?;
    let v = rest.get(1).cloned().unwrap_or_default();
    if !CONFIG_DEFAULTS.iter().any(|d| d.0 == k) {
        return Err(format!("unknown key '{k}'"));
    }
    let mut cfg = load_cfg()?;
    cfg.set(k, &v);
    save_cfg(&cfg)?;
    println!("{k}={v}");
    if daemon_pid().is_some() {
        println!("{}", daemon::ctl("reload")?);
    }
    Ok(())
}

fn cmd_fix(rest: &[String]) -> Result<(), String> {
    let n: Vec<f64> = rest.iter().map(|s| s.parse::<f64>()).collect::<Result<_, _>>().map_err(|_| "numbers expected")?;
    if n.len() != 4 && n.len() != 6 {
        return Err("usage: fix-from-measure <top> <bottom> <left> <right> [<bl_height> <br_height>]".into());
    }
    let m = Measure {
        top: n[0],
        bottom: n[1],
        left: n[2],
        right: n[3],
        bl_height: n.get(4).copied(),
        br_height: n.get(5).copied(),
    };
    let mut cfg = load_cfg()?;
    let st = Kv::load_or_default(&paths::state());
    let gl = st.raw("applied_logical").and_then(parse::parse_positions).ok_or("nothing applied yet")?;
    let used = pipeline::pose_from(&cfg, st.f("applied_theta"), st.f("applied_phi"));
    let fit = geometry::fit_trims(&pipeline::optics_from(&cfg), &used, &geometry::to_gl(&gl), &m)?;
    println!(
        "fit: trim_pitch {:.2} (was {:.2}), yaw {:.2} (was {:.2}), trim_roll {:.2} (was {:.2})",
        fit.trim_pitch, used.trim_pitch, fit.yaw, used.yaw, fit.trim_roll, used.trim_roll
    );
    cfg.setf("trim_pitch", fit.trim_pitch);
    cfg.setf("yaw_user", fit.yaw);
    cfg.setf("trim_roll", fit.trim_roll);
    save_cfg(&cfg)?;
    reapply_after_change()
}

fn cmd_enable() -> Result<(), String> {
    let mut cfg = load_cfg()?;
    cfg.set("enabled", "1");
    save_cfg(&cfg)?;
    let b = auto_blockers(&cfg);
    if b.is_empty() {
        println!("enabled; start now with `pixaks daemon --detach` (boot hook starts it after boot)");
    } else {
        println!("enabled, but auto mode stays blocked until:");
        for x in b {
            println!("  - {x}");
        }
    }
    if daemon_pid().is_some() {
        println!("{}", daemon::ctl("reload")?);
    }
    Ok(())
}

fn cmd_apply(rest: &[String], dry: bool) -> Result<(), String> {
    let dry = dry || flag(rest, "--dry-run");
    let mut cfg = load_cfg()?;
    if flag(rest, "--identity") {
        let q = pipeline::identity(&cfg);
        println!("identity quad {}", quad::fmt_positions_int(&q));
        if dry {
            return Ok(());
        }
        require_writable()?;
        require_no_daemon()?;
        backend::write_quad(&q, &q, &pipeline::mapping_from(&cfg), backend::WriteOpts::from_cfg(&cfg))?;
        let mut st = Kv::load_or_default(&paths::state());
        for k in ["applied_theta", "applied_phi", "applied_vendor", "applied_logical"] {
            st.remove(k);
        }
        st.set("applied_reason", "identity");
        let _ = st.save(&paths::state(), STATE_HDR);
        println!("identity applied");
        return Ok(());
    }
    let p = opt(rest, "--pitch");
    let r = opt(rest, "--roll");
    let y = opt(rest, "--yaw");
    let overrides = p.is_some() || r.is_some() || y.is_some();
    if !overrides && !dry && daemon_pid().is_some() {
        println!("{}", daemon::ctl("apply")?);
        return Ok(());
    }
    if y.is_some() {
        cfg.setf("yaw_user", num(y.as_ref(), "yaw")?);
    }
    let m = if p.is_some() || r.is_some() {
        let pv = if p.is_some() { num(p.as_ref(), "pitch")? } else { 0.0 };
        let rv = if r.is_some() { num(r.as_ref(), "roll")? } else { 0.0 };
        Sample::new(pv, rv)
    } else {
        let mut bl = auto_blockers(&cfg);
        bl.retain(|b| !b.starts_with("field of view") && !b.starts_with("corner mapping") && !b.starts_with("lens offset"));
        if !bl.is_empty() {
            return Err(format!("sensor attitude not usable: {}", bl.join("; ")));
        }
        let src = Source::open(&cfg)?;
        let m = src.measure(&cfg, 10.0)?;
        println!("sensor: pitch {:.2} roll {:.2}", m.theta, m.phi);
        m
    };
    let c = pipeline::compute(&cfg, m.theta, m.phi)?;
    print_computed(&c);
    if !cfg.b("fov_measured") {
        println!("note: field of view unmeasured (43 deg ini value)");
    }
    if !cfg.b("cy_measured") {
        println!("note: lens offset cy unmeasured (360 = centred)");
    }
    if dry {
        return Ok(());
    }
    require_no_daemon()?;
    if !cfg.b("mapping_set") && !flag(rest, "--force") {
        return Err("corner mapping not identified yet (identify-corner/set-mapping) - refusing (or --force)".into());
    }
    write_computed(&cfg, m, &c, if overrides { "manual" } else { "one-shot" })?;
    println!("applied");
    Ok(())
}

fn cmd_stop() -> Result<(), String> {
    match daemon_pid() {
        None => {
            println!("daemon not running");
            Ok(())
        }
        Some(pid) => {
            match daemon::ctl("stop") {
                Ok(s) => println!("{s}"),
                Err(_) => {
                    sys::terminate(pid);
                    println!("sent SIGTERM to {pid}");
                }
            }
            for _ in 0..50 {
                if daemon_pid().is_none() {
                    return Ok(());
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            Err("daemon did not stop".into())
        }
    }
}

fn cmd_off() -> Result<(), String> {
    cmd_stop()?;
    let mut cfg = load_cfg()?;
    cfg.set("enabled", "0");
    save_cfg(&cfg)?;
    if backend::snapshot_exists() {
        cmd_restore()?;
        // keys absent from the snapshot (boot/shift triggers) are set back to "" (review L1)
        print_changes("vendor-on", &backend::vendor_on()?);
    } else {
        println!("no snapshot: nothing was ever written, vendor state untouched");
    }
    log("off");
    println!("off: daemon stopped, original vendor keystone state restored, enabled=0");
    Ok(())
}

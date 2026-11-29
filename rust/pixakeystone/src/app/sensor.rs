//! Attitude sources: our own read-only accelerometer access, or the vendor's orientation output.
use std::cell::Cell;
use std::io;
use std::thread::sleep;
use std::time::{Duration, Instant};

use pixaks::accel::{self, Chip, ModeInfo};
use pixaks::attitude::{self, Frame};
use pixaks::filter::Sample;
use pixaks::geometry::V3;
use pixaks::kv::Kv;
use pixaks::parse;

use super::logx::log;
use super::props;
use super::sys::HiI2c;

pub struct Accel {
    i2c: HiI2c,
    /// last raw sample and since when it has not changed (stuck-data detection, design §6)
    stale: Cell<Option<([i16; 3], Instant)>>,
    /// a fully rejected burst was already reported (review L3: log once)
    scale_warned: bool,
    pub addr: u8,
    pub chip: Chip,
    pub whoami: u8,
    pub ctrl1: u8,
    pub fsreg: u8,
    pub info: ModeInfo,
}

impl Accel {
    /// Probe only the vendor addresses (0x31, 0x33), preferring the configured one.
    pub fn open(cfg: &Kv) -> Result<Accel, String> {
        let i2c = HiI2c::open().map_err(|e| format!("open /dev/hi_i2c: {e} (needs root)"))?;
        let pref = u8::from_str_radix(cfg.get("i2c_addr").trim().trim_start_matches("0x"), 16).ok();
        let mut order: Vec<u8> = accel::VENDOR_ADDRS.to_vec();
        if let Some(p) = pref {
            if let Some(i) = order.iter().position(|a| *a == p) {
                order.swap(0, i);
            }
        }
        let mut last = String::from("no answer");
        for addr in order {
            match i2c.read1(None, addr, accel::REG_WHO_AM_I) {
                Ok(w) => match accel::chip_from_whoami(w) {
                    Some(chip) => {
                        let ctrl1 = i2c.read1(Some(chip), addr, accel::REG_CTRL1).map_err(|e| e.to_string())?;
                        let fsreg = i2c.read1(Some(chip), addr, chip.fs_reg()).map_err(|e| e.to_string())?;
                        let info = accel::decode(chip, ctrl1, fsreg);
                        return Ok(Accel { i2c, stale: Cell::new(None), scale_warned: false, addr, chip, whoami: w, ctrl1, fsreg, info });
                    }
                    None => last = format!("0x{addr:02x}: WHO_AM_I 0x{w:02x} unknown"),
                },
                Err(e) => last = format!("0x{addr:02x}: {e}"),
            }
        }
        Err(format!("accelerometer not found on bus {} ({last})", accel::I2C_BUS))
    }

    pub fn reg(&self, r: u8) -> io::Result<u8> {
        self.i2c.read1(Some(self.chip), self.addr, r)
    }

    /// Review L3: the vendor may re-initialise the chip (e.g. a different full scale after
    /// resume). Re-read CTRL1 and the full-scale register; true if the decoded scale changed.
    pub fn refresh_mode(&mut self) -> io::Result<bool> {
        let ctrl1 = self.reg(accel::REG_CTRL1)?;
        let fsreg = self.reg(self.chip.fs_reg())?;
        let info = accel::decode(self.chip, ctrl1, fsreg);
        let changed = info != self.info;
        self.ctrl1 = ctrl1;
        self.fsreg = fsreg;
        self.info = info;
        Ok(changed)
    }

    pub fn read_raw(&self) -> io::Result<[i16; 3]> {
        let mut b = [0u8; 6];
        self.i2c.read(Some(self.chip), self.addr, self.chip.burst_reg(), &mut b)?;
        Ok(accel::raw_xyz(&b))
    }

    /// Six single-byte reads (probe cross-check of the burst read).
    pub fn read_raw_single(&self) -> io::Result<[i16; 3]> {
        let mut b = [0u8; 6];
        for (i, x) in b.iter_mut().enumerate() {
            *x = self.reg(accel::REG_OUT_X_L + i as u8)?;
        }
        Ok(accel::raw_xyz(&b))
    }

    /// Error if the output has not changed for more than 10 s (chip powered down / stuck bus).
    pub fn check_stale(&self, raws: &[[i16; 3]]) -> Result<(), String> {
        let last = match raws.last() {
            Some(r) => *r,
            None => return Ok(()),
        };
        let all_same = raws.iter().all(|r| *r == last);
        match self.stale.get() {
            Some((prev, since)) if all_same && prev == last => {
                if since.elapsed() > Duration::from_secs(10) {
                    return Err("sensor data stuck for > 10 s (ODR off?)".into());
                }
            }
            _ => self.stale.set(Some((last, Instant::now()))),
        }
        Ok(())
    }

    pub fn status(&self) -> io::Result<u8> {
        self.reg(accel::REG_STATUS)
    }

    pub fn temp_raw(&self) -> Option<i8> {
        if self.chip == Chip::Lis2dw12 {
            self.reg(accel::REG_OUT_T).ok().map(|v| v as i8)
        } else {
            None
        }
    }
}

/// Burst of samples: gravity directions (g = -a, unit) with magnitude/shake gating.
pub struct Burst {
    pub dirs: Vec<V3>,
    pub mags: Vec<f64>,
    pub raws: Vec<[i16; 3]>,
    pub rejected: usize,
}

pub fn burst(acc: &Accel, n: usize, interval_ms: u64) -> io::Result<Burst> {
    let mut b = Burst { dirs: Vec::new(), mags: Vec::new(), raws: Vec::new(), rejected: 0 };
    for i in 0..n {
        let raw = acc.read_raw()?;
        let a = accel::to_g(raw, acc.info.mg_per_lsb16);
        let m = attitude::norm(a);
        b.raws.push(raw);
        b.mags.push(m);
        if !accel::magnitude_ok(m) || accel::shake(m) {
            b.rejected += 1;
        } else if let Some(g) = attitude::gravity_dir(a) {
            b.dirs.push(g);
        }
        if i + 1 < n && interval_ms > 0 {
            sleep(Duration::from_millis(interval_ms));
        }
    }
    Ok(b)
}

/// Collected stable measurement.
pub struct Stable {
    pub dir: V3,
    pub n: usize,
    pub std_deg: f64,
    pub se_deg: f64,
}

/// Collect gravity directions at ~10 Hz until the per-sample spread is below
/// max(0.08, 3 sigma) and the standard error of the mean is below `se_target` (review #5).
pub fn collect_stable(acc: &Accel, sigma: f64, se_target: f64, max_secs: f64) -> Result<Stable, String> {
    let lim = 0.08f64.max(3.0 * sigma);
    let t0 = Instant::now();
    let mut dirs: Vec<V3> = Vec::new();
    let mut rejected = 0usize;
    loop {
        let b = burst(acc, 1, 0).map_err(|e| format!("i2c read: {e}"))?;
        rejected += b.rejected;
        dirs.extend(b.dirs);
        if dirs.len() > 300 {
            dirs.remove(0);
        }
        if dirs.len() >= 10 {
            let (mean, dev) = attitude::deviations(&dirs).ok_or("bad samples")?;
            let n = dev.len() as f64;
            let sd = |sel: fn(&(f64, f64)) -> f64| {
                let m = dev.iter().map(sel).sum::<f64>() / n;
                (dev.iter().map(|d| (sel(d) - m).powi(2)).sum::<f64>() / (n - 1.0)).sqrt()
            };
            let std = sd(|d| d.0).max(sd(|d| d.1));
            let se = std / n.sqrt();
            if std > lim {
                // still moving: restart the window
                dirs.clear();
            } else if se <= se_target {
                return Ok(Stable { dir: mean, n: dev.len(), std_deg: std, se_deg: se });
            }
        }
        if t0.elapsed().as_secs_f64() > max_secs {
            return Err(format!(
                "not stable within {max_secs:.0} s ({} samples kept, {rejected} rejected by the magnitude/shake gate)",
                dirs.len()
            ));
        }
        sleep(Duration::from_millis(100));
    }
}

/// Frame from config (g0 + mandatory g1, review #1) with the roll_sign of the sign test (#11).
pub fn frame_from(cfg: &Kv) -> Result<Frame, String> {
    let g0 = cfg.vec3("g0").ok_or("not level-calibrated (run calibrate-level)")?;
    let g1 = cfg.vec3("g1").ok_or("forward axis not calibrated (run calibrate-axis)")?;
    Ok(Frame::from_level_and_nose_up(g0, g1)?.with_roll_sign(cfg.f("roll_sign")))
}

// --------------------------------------------------------------------------------------------
// Vendor source: ZYModuleOrientation log lines, or a prop holding "roll,pitch,yaw".

/// Pid of the vendor tv service that logs ZYModuleOrientation (review L6: filter by pid in the
/// log daemon instead of parsing the whole log flood client-side).
pub fn vendor_service_pid() -> Option<u32> {
    let t = props::sh("/system/bin/pidof vendor.hisilicon.hardware.hwtvmw@1.0-service 2>/dev/null").ok()?;
    t.split_whitespace().next()?.parse().ok()
}

pub fn logcat_args(dump: bool) -> Vec<String> {
    let mut a: Vec<String> = vec!["-v".into(), "brief".into()];
    if dump {
        a.push("-d".into());
    } else {
        a.extend(["-T".into(), "1".into()]);
    }
    if let Some(p) = vendor_service_pid() {
        a.push(format!("--pid={p}"));
    }
    a.extend(["-s".into(), "ZYModuleOrientation:*".into()]);
    a
}

pub fn vendor_raw(cfg: &Kv) -> Result<parse::VendorOrientation, String> {
    let cmd = format!("/system/bin/logcat {} 2>/dev/null", logcat_args(true).join(" "));
    if let Ok(t) = props::sh(&cmd) {
        if let Some(o) = parse::last_zy_orientation(&t, true).or_else(|| parse::last_zy_orientation(&t, false)) {
            return Ok(o);
        }
    }
    let key = cfg.get("vendor_angle_prop");
    let key = key.trim();
    if !key.is_empty() {
        if let Some((r, p, y)) = parse::parse_rpy(&props::get_or_empty(key)) {
            return Ok(parse::VendorOrientation { stable: true, roll: r, pitch: p, yaw: y });
        }
    }
    Err("no vendor orientation available (no ZYModuleOrientation lines in the log, no vendor_angle_prop)".into())
}

pub fn vendor_to_sample(cfg: &Kv, o: &parse::VendorOrientation) -> Sample {
    let sp = if cfg.f("vendor_sign_pitch") < 0.0 { -1.0 } else { 1.0 };
    let sr = if cfg.f("vendor_sign_roll") < 0.0 { -1.0 } else { 1.0 };
    Sample::new(sp * (o.pitch - cfg.f("vendor_zero_pitch")), sr * (o.roll - cfg.f("vendor_zero_roll")))
}

/// Unified source for apply/daemon.
pub enum Source {
    Accel { acc: Accel, frame: Frame },
    Vendor,
}

impl Source {
    pub fn open(cfg: &Kv) -> Result<Source, String> {
        if cfg.get("source").trim() == "vendor" {
            return Ok(Source::Vendor);
        }
        let frame = frame_from(cfg)?;
        Ok(Source::Accel { acc: Accel::open(cfg)?, frame })
    }

    /// One-shot stable measurement (apply / sign tests).
    pub fn measure(&self, cfg: &Kv, max_secs: f64) -> Result<Sample, String> {
        match self {
            Source::Accel { acc, frame } => {
                let st = collect_stable(acc, cfg.f("sigma_deg"), 0.03, max_secs)?;
                let (t, p) = frame.angles(st.dir);
                Ok(Sample::new(t, p))
            }
            Source::Vendor => Ok(vendor_to_sample(cfg, &vendor_raw(cfg)?)),
        }
    }

    /// Short burst mean for the daemon (None if every sample was rejected).
    pub fn tick(&mut self, cfg: &Kv, n: usize) -> Result<Option<Sample>, String> {
        match self {
            Source::Accel { acc, frame } => {
                let b = burst(acc, n, 20).map_err(|e| format!("i2c read: {e}"))?;
                acc.check_stale(&b.raws)?;
                if b.dirs.is_empty() && b.rejected == n && n > 0 {
                    // every sample failed the magnitude gate: maybe the vendor changed the scale
                    let before = acc.info.clone();
                    match acc.refresh_mode() {
                        Ok(true) => {
                            log(&format!(
                                "sensor mode changed: FS +-{} g -> +-{} g, ODR {} -> {} Hz; scale updated",
                                before.fs_g, acc.info.fs_g, before.odr_hz, acc.info.odr_hz
                            ));
                            acc.scale_warned = false;
                        }
                        Ok(false) if !acc.scale_warned => {
                            let m = b.mags.iter().sum::<f64>() / b.mags.len() as f64;
                            log(&format!("whole burst rejected (|a| {m:.3} g, mode unchanged): shaking or wrong scale"));
                            acc.scale_warned = true;
                        }
                        Ok(false) => {}
                        Err(e) => return Err(format!("i2c read: {e}")),
                    }
                } else if !b.dirs.is_empty() {
                    acc.scale_warned = false;
                }
                Ok(attitude::mean_dir(&b.dirs).map(|g| {
                    let (t, p) = frame.angles(g);
                    Sample::new(t, p)
                }))
            }
            Source::Vendor => Ok(Some(vendor_to_sample(cfg, &vendor_raw(cfg)?))),
        }
    }
}

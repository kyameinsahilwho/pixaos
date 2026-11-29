//! Daemon: single thread blocked in poll() on the control socket (and, for the vendor source, the
//! logcat stream). Sensor reads at 0.2 Hz idle, 5 Hz only while moving; ~0% CPU idle.
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use pixaks::filter::{Mode, Params, Sample, Tracker};
use pixaks::kv::Kv;
use pixaks::parse::{self, Focus};
use pixaks::quad;

use super::logx::log;
use super::sensor::{self, Source};
use super::{backend, paths, props, sys};

const WATCH_S: u64 = 30;
/// Consecutive failed writes before auto mode blocks itself (review M1).
const MAX_FAILS: u32 = 3;
const ERR_OVERRIDE: &str = "user override";
const ERR_DEFERRED: &str = "deferred";

pub fn params_from(cfg: &Kv) -> Params {
    let mut p = Params::default();
    let s = cfg.f("sigma_deg");
    if s > 0.0 {
        p.sigma = s;
    }
    let idle = cfg.f("idle_poll_s");
    if idle >= 1.0 {
        p.idle_ms = (idle * 1000.0) as u64;
    }
    let hz = cfg.f("moving_hz");
    if hz > 0.0 && hz <= 20.0 {
        p.moving_ms = (1000.0 / hz) as u64;
    }
    p
}

struct Daemon {
    cfg: Kv,
    src: Option<Source>,
    tracker: Tracker,
    block: Option<String>,
    paused: bool,
    override_: Option<String>,
    /// Override-relevant props as we left them. None = unknown (a read failed): re-baseline at
    /// the next successful read instead of diffing against stale values (review L2).
    expected: Option<Vec<(String, String)>>,
    next_tick: Instant,
    next_watch: Instant,
    backoff_ms: u64,
    last_err: String,
    writes: Vec<Instant>,
    fails: u32,
    pending: Option<Sample>,
    vfmw: (Option<u64>, Option<u64>),
    vendor_child: Option<Child>,
    vendor_buf: String,
    t0: Instant,
    stop: bool,
}

impl Daemon {
    fn now(&self) -> f64 {
        self.t0.elapsed().as_secs_f64()
    }

    fn active(&self) -> bool {
        self.block.is_none() && !self.paused && self.override_.is_none() && self.src.is_some()
    }

    fn set_override(&mut self, o: String) {
        log(&format!("user override: {o}"));
        super::save_kv("override", &o);
        self.override_ = Some(o);
    }

    fn clear_override(&mut self) {
        self.override_ = None;
        super::save_kv("override", "");
    }

    fn setup(&mut self) {
        self.src = None;
        if let Some(c) = self.vendor_child.as_mut() {
            let _ = c.kill();
            let _ = c.wait();
        }
        self.vendor_child = None;
        self.cfg = match super::load_cfg() {
            Ok(c) => c,
            Err(e) => {
                self.cfg = Kv::default();
                self.block = Some(format!("config: {e}"));
                return;
            }
        };
        self.tracker.p = params_from(&self.cfg);
        let mut blockers = super::auto_blockers(&self.cfg);
        if !self.cfg.b("enabled") {
            blockers.insert(0, "enabled=0 in config".into());
        }
        if super::kill_switch() {
            blockers.insert(0, "kill switch file present".into());
        }
        if self.fails >= MAX_FAILS {
            blockers.push(format!("{} consecutive writes failed: {}", self.fails, self.last_err));
        }
        self.block = if blockers.is_empty() { None } else { Some(blockers.join("; ")) };
        if self.block.is_some() {
            return;
        }
        match Source::open(&self.cfg) {
            Ok(s) => {
                if matches!(s, Source::Vendor) {
                    self.vendor_child = Command::new("/system/bin/logcat")
                        .args(sensor::logcat_args(false))
                        .stdin(Stdio::null())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::null())
                        .spawn()
                        .ok();
                }
                self.src = Some(s);
            }
            Err(e) => self.block = Some(format!("sensor: {e}")),
        }
    }

    fn status(&self) -> String {
        let mut s = String::new();
        s += &format!("daemon pid {} uptime {:.0}s\n", sys::pid(), self.now());
        s += &format!(
            "auto: {}\n",
            if self.active() {
                "active".to_string()
            } else if let Some(o) = &self.override_ {
                format!("STOPPED by user override: {o} (run `pixaks apply` or `pixaks ctl resume`)")
            } else if self.paused {
                "paused".into()
            } else {
                format!("blocked: {}", self.block.clone().unwrap_or_default())
            }
        );
        s += &format!("mode: {:?} ({})\n", self.tracker.mode, self.tracker.reason);
        if let Some(a) = self.tracker.applied {
            s += &format!("applied attitude: pitch {:.2} roll {:.2}\n", a.theta, a.phi);
        }
        if let Some(p) = self.pending {
            s += &format!("pending (deferred): pitch {:.2} roll {:.2}\n", p.theta, p.phi);
        }
        if self.fails > 0 {
            s += &format!("consecutive failed writes: {}\n", self.fails);
        }
        if !self.last_err.is_empty() {
            s += &format!("last error: {}\n", self.last_err);
        }
        s
    }

    fn rate_ok(&mut self) -> bool {
        let now = Instant::now();
        self.writes.retain(|t| now.duration_since(*t) < Duration::from_secs(60));
        let recent = self.writes.iter().any(|t| now.duration_since(*t) < Duration::from_secs(2));
        !recent && self.writes.len() < 20
    }

    fn video_playing(&self) -> bool {
        matches!(self.vfmw, (Some(a), Some(b)) if b > a)
    }

    fn update_vfmw(&mut self) {
        let cur = std::fs::read_to_string("/proc/msp/vfmw_vpp").ok().and_then(|t| parse::parse_vfmw_receive_ok(&t));
        self.vfmw = (self.vfmw.1, cur);
    }

    /// Compute + write. `user` = explicit request (exempt from deferrals and override checks).
    fn write(&mut self, m: Sample, user: bool, reason: &str) -> Result<String, String> {
        if super::kill_switch() {
            return Err("kill switch present".into());
        }
        if !user {
            // review M3: only the keystone/picture pages of the settings app mean "user is
            // changing the picture"; Wi-Fi, Bluetooth, ... pages just defer the apply.
            match backend::foreground() {
                Focus::KeystonePage(cls) => {
                    self.set_override(format!("{cls} is in front"));
                    return Err(ERR_OVERRIDE.into());
                }
                Focus::SettingsOther(_) => {
                    self.pending = Some(m);
                    return Err(ERR_DEFERRED.into());
                }
                Focus::Other => {}
            }
            let view = backend::override_view()?;
            if let Some(exp) = &self.expected {
                let d = backend::diff_view(exp, &view);
                if !d.is_empty() {
                    self.set_override(format!("before write: {}", d.join(", ")));
                    return Err(ERR_OVERRIDE.into());
                }
            }
        }
        let c = pixaks::pipeline::compute(&self.cfg, m.theta, m.phi)?;
        // review M1: every attempt counts against the rate limit, not only successes
        self.writes.push(Instant::now());
        let opts = backend::WriteOpts::from_cfg(&self.cfg);
        if let Err(e) = backend::write_quad(&c.vendor, &c.vendor_float, &pixaks::pipeline::mapping_from(&self.cfg), opts) {
            self.fails += 1;
            self.last_err = e.clone();
            if self.fails >= MAX_FAILS {
                let b = format!("{} consecutive writes failed: {e}", self.fails);
                log(&format!("auto blocked: {b}"));
                self.block = Some(b);
            }
            // rolled back: re-baseline the override view on the next read
            self.expected = backend::override_view().ok();
            return Err(e);
        }
        self.fails = 0;
        self.tracker.set_applied(m);
        self.pending = None;
        super::save_applied(&self.cfg, m, &c, reason);
        // captured after write_quad's settle step (review H4)
        self.expected = match backend::override_view() {
            Ok(v) => Some(v),
            Err(e) => {
                log(&format!("override view unreadable after write ({e}); re-baselining later"));
                None
            }
        };
        log(&format!("applied ({reason}) pitch {:.2} roll {:.2} -> {}", m.theta, m.phi, quad::fmt_positions_int(&c.vendor)));
        Ok(format!("OK pitch {:.2} roll {:.2} yaw {:.2} {}", m.theta, m.phi, c.pose.yaw, quad::fmt_positions_int(&c.vendor)))
    }

    fn try_apply(&mut self, m: Sample, reason: &str) {
        if !self.active() {
            return;
        }
        if !self.rate_ok() {
            self.pending = Some(m);
            return;
        }
        let big = self.tracker.applied.map_or(true, |a| m.diff(&a) > 3.0);
        if self.cfg.b("defer_during_video") && self.video_playing() && !big {
            self.pending = Some(m);
            return;
        }
        if let Err(e) = self.write(m, false, reason) {
            if e != ERR_OVERRIDE && e != ERR_DEFERRED {
                self.last_err = e.clone();
                log(&format!("apply failed: {e}"));
                super::save_error(&e);
            }
        }
    }

    fn tick(&mut self) {
        self.update_vfmw();
        let interval;
        if !self.active() || matches!(self.src, Some(Source::Vendor)) {
            interval = if self.active() { self.tracker.p.idle_ms } else { 30_000 };
        } else {
            let n = if self.tracker.mode == Mode::Idle { 8 } else { 2 };
            let cfg = &self.cfg;
            let r = self.src.as_mut().map(|s| s.tick(cfg, n)).unwrap_or(Ok(None));
            match r {
                Ok(Some(s)) => {
                    if self.backoff_ms > 0 {
                        log("sensor recovered");
                    }
                    self.backoff_ms = 0;
                    let now = self.now();
                    if let Some(m) = self.tracker.feed(now, s) {
                        let reason = self.tracker.reason;
                        self.try_apply(m, reason);
                    } else if self.tracker.mode == Mode::Idle {
                        if let Some(p) = self.pending {
                            self.try_apply(p, "deferred");
                        }
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    self.backoff_ms = (self.backoff_ms * 2).clamp(1000, 30_000);
                    if e != self.last_err {
                        log(&format!("sensor error (back-off {} ms): {e}", self.backoff_ms));
                        self.last_err = e;
                    }
                }
            }
            interval = if self.backoff_ms > 0 { self.backoff_ms } else { self.tracker.interval_ms() };
        }
        self.next_tick = Instant::now() + Duration::from_millis(interval);
    }

    fn watchdog(&mut self) {
        self.next_watch = Instant::now() + Duration::from_secs(WATCH_S);
        if super::kill_switch() {
            log("kill switch appeared: stopping");
            self.stop = true;
            return;
        }
        if self.override_.is_some() || self.block.is_some() {
            return;
        }
        match backend::override_view() {
            Ok(view) => match &self.expected {
                None => self.expected = Some(view),
                Some(exp) => {
                    let d = backend::diff_view(exp, &view);
                    if !d.is_empty() {
                        // review S3: never fight the user; stop and report.
                        self.set_override(d.join(", "));
                    }
                }
            },
            Err(e) => log(&format!("watchdog: override view unreadable ({e}); keeping the previous baseline")),
        }
    }

    fn vendor_lines(&mut self) {
        let mut buf = [0u8; 2048];
        let n = match self.vendor_child.as_mut().and_then(|c| c.stdout.as_mut()) {
            Some(out) => out.read(&mut buf).unwrap_or(0),
            None => return,
        };
        if n == 0 {
            log("vendor logcat stream ended");
            self.vendor_child = None;
            return;
        }
        self.vendor_buf.push_str(&String::from_utf8_lossy(&buf[..n]));
        while let Some(i) = self.vendor_buf.find('\n') {
            let line: String = self.vendor_buf.drain(..=i).collect();
            if let Some(o) = parse::parse_zy_orientation(&line) {
                if o.stable {
                    let s = sensor::vendor_to_sample(&self.cfg, &o);
                    if self.tracker.applied.map_or(true, |a| s.diff(&a) > self.tracker.p.hysteresis) {
                        self.try_apply(s, "vendor-stable");
                    }
                }
            }
        }
        if self.vendor_buf.len() > 8192 {
            self.vendor_buf.clear();
        }
    }

    fn handle(&mut self, line: &str) -> String {
        let mut it = line.split_whitespace();
        match it.next().unwrap_or("") {
            "status" => self.status(),
            "stop" => {
                self.stop = true;
                "OK stopping".into()
            }
            "pause" => {
                self.paused = true;
                "OK paused".into()
            }
            "resume" => {
                self.paused = false;
                self.clear_override();
                self.fails = 0;
                self.setup();
                self.expected = backend::override_view().ok();
                self.tracker.force_moving(self.now(), "resume");
                format!("OK resumed; {}", self.status())
            }
            "reload" => {
                let was_blocked = self.block.is_some();
                self.setup();
                if was_blocked && self.block.is_none() && self.override_.is_none() {
                    // first time unblocked (e.g. `pixaks enable` after a boot-time block)
                    self.startup_checks(&Kv::load_or_default(&paths::state()));
                }
                format!("OK reloaded; {}", self.status())
            }
            "apply" => {
                self.clear_override();
                self.paused = false;
                self.fails = 0;
                self.setup();
                if let Some(b) = &self.block {
                    return format!("ERR auto blocked: {b}");
                }
                let m = match self.src.as_ref().map(|s| s.measure(&self.cfg, 8.0)) {
                    Some(Ok(m)) => m,
                    Some(Err(e)) => return format!("ERR {e}"),
                    None => return "ERR no sensor".into(),
                };
                match self.write(m, true, "user-apply") {
                    Ok(s) => s,
                    Err(e) => format!("ERR {e}"),
                }
            }
            "reapply" => {
                if let Ok(c) = super::load_cfg() {
                    self.cfg = c;
                } else {
                    return "ERR config not trusted/readable".into();
                }
                let st = Kv::load_or_default(&paths::state());
                let a = self.tracker.applied.or_else(|| {
                    st.raw("applied_theta").map(|_| Sample::new(st.f("applied_theta"), st.f("applied_phi")))
                });
                match a {
                    Some(m) => match self.write(m, true, "config-change") {
                        Ok(s) => s,
                        Err(e) => format!("ERR {e}"),
                    },
                    None => "ERR no applied attitude yet (run apply)".into(),
                }
            }
            "" => "ERR empty".into(),
            x => format!("ERR unknown command {x}"),
        }
    }

    fn serve(&mut self, mut st: UnixStream) {
        let uid = sys::peer_uid(st.as_raw_fd());
        if !matches!(uid, Some(0) | Some(2000)) {
            let _ = st.write_all(b"ERR permission denied\n");
            log(&format!("rejected control connection from uid {uid:?}"));
            return;
        }
        let _ = st.set_nonblocking(false);
        let _ = st.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = st.set_write_timeout(Some(Duration::from_secs(2)));
        let mut line = String::new();
        {
            let mut r = BufReader::new(&st);
            if r.read_line(&mut line).is_err() {
                return;
            }
        }
        let reply = self.handle(line.trim());
        let _ = st.write_all(reply.as_bytes());
        let _ = st.write_all(b"\n");
    }

    /// Review M2: decide at startup whether the applied attitude is still on the wall, whether
    /// the user changed the picture while we were down, and only then neutralise the vendor.
    fn startup_checks(&mut self, st: &Kv) {
        // (c) a saved override survives a reboot
        let saved = st.get("override");
        if !saved.trim().is_empty() {
            log(&format!("user override still in force from before: {saved}"));
            self.override_ = Some(saved);
            return;
        }
        // (a) the user switched the vendor auto keystone on in Settings: respect it
        if props::get_or_empty("persist.newlink.autokeystone_onoff").trim() == "1" {
            self.set_override("vendor auto keystone switched on in Settings (autokeystone_onoff=1)".into());
            return;
        }
        // (b) compare both the Point layer and the composite positions with what we applied
        if let Some(ours) = st.raw("applied_vendor").and_then(parse::parse_positions) {
            let pts_ok = match (st.raw("applied_points"), backend::point_layer_string()) {
                (Some(a), Ok(cur)) => {
                    let (a, cur): (Vec<&str>, Vec<&str>) = (a.split('|').collect(), cur.split('|').collect());
                    a.len() == cur.len() && a.iter().zip(cur.iter()).all(|(x, y)| parse::prop_values_match(x, y, 1.0))
                }
                (None, _) => true,
                (_, Err(_)) => false,
            };
            let pos_ok = props::get(backend::K_POS)
                .ok()
                .and_then(|s| parse::parse_positions(&s))
                .map_or(false, |cur| parse::prop_values_match(&quad::fmt_positions_int(&cur), &quad::fmt_positions_int(&ours), 1.0));
            if !pts_ok {
                self.set_override("Point layer changed while the daemon was not running".into());
                return;
            }
            if pos_ok {
                self.tracker.applied = st.raw("applied_theta").map(|_| Sample::new(st.f("applied_theta"), st.f("applied_phi")));
            } else {
                log("positions differ from ours at start (vendor recompute): re-applying");
                self.tracker.applied = None;
                let now = self.now();
                self.tracker.force_moving(now, "vendor-recompute");
            }
        }
        if let Err(e) = backend::vendor_off() {
            log(&format!("vendor-off at start failed: {e}"));
        }
    }
}

pub fn run(detach: bool, delay_s: u64) -> i32 {
    if super::kill_switch() {
        eprintln!("kill switch {} present: not starting", paths::disabled().display());
        return 0;
    }
    if let Some(pid) = super::daemon_pid() {
        eprintln!("daemon already running (pid {pid})");
        return 1;
    }
    let _ = std::fs::create_dir_all(paths::dir());
    if sys::uid() == 0 {
        if let Err(e) = sys::check_trusted(&paths::dir()) {
            eprintln!("{e}");
            return 1;
        }
    }
    if detach {
        // review H1: the grandchild escapes the hook's cgroups and writes the pid file BEFORE the
        // parent (and thus the boot hook) is allowed to return.
        match sys::daemonize(|| {
            let esc = sys::escape_cgroups();
            let _ = std::fs::write(paths::pid(), sys::pid().to_string());
            log(&format!("detached; cgroups: {}", if esc.is_empty() { "none moved".into() } else { esc.join(" ") }));
        }) {
            Ok(false) => return 0,
            Ok(true) => {}
            Err(e) => {
                eprintln!("fork: {e}");
                return 1;
            }
        }
    } else {
        let _ = std::fs::write(paths::pid(), sys::pid().to_string());
    }
    log(&format!("daemon start (delay {delay_s}s)"));
    for _ in 0..delay_s {
        if super::kill_switch() {
            log("kill switch present: exit");
            let _ = std::fs::remove_file(paths::pid());
            return 0;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    let sock = paths::sock();
    let _ = std::fs::remove_file(&sock);
    let listener = match UnixListener::bind(&sock) {
        Ok(l) => l,
        Err(e) => {
            log(&format!("bind {}: {e}", sock.display()));
            let _ = std::fs::remove_file(paths::pid());
            return 1;
        }
    };
    let _ = std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o600));
    let _ = listener.set_nonblocking(true);

    let st = Kv::load_or_default(&paths::state());
    let mut d = Daemon {
        cfg: Kv::default(),
        src: None,
        tracker: Tracker::new(Params::default(), None),
        block: None,
        paused: false,
        override_: None,
        expected: None,
        next_tick: Instant::now(),
        next_watch: Instant::now() + Duration::from_secs(WATCH_S),
        backoff_ms: 0,
        last_err: String::new(),
        writes: Vec::new(),
        fails: 0,
        pending: None,
        vfmw: (None, None),
        vendor_child: None,
        vendor_buf: String::new(),
        t0: Instant::now(),
        stop: false,
    };
    d.setup();
    if d.block.is_none() {
        d.startup_checks(&st);
    }
    // review L2: a transient getprop failure must not turn into a false override
    for i in 0..3 {
        match backend::override_view() {
            Ok(v) => {
                d.expected = Some(v);
                break;
            }
            Err(e) => {
                log(&format!("override view unreadable at start ({e}), try {}", i + 1));
                std::thread::sleep(Duration::from_secs(1));
            }
        }
    }
    log(&format!("daemon ready: {}", d.status().replace('\n', " | ")));

    let lfd = listener.as_raw_fd();
    while !d.stop {
        let now = Instant::now();
        let due = d.next_tick.min(d.next_watch);
        let timeout = due.saturating_duration_since(now).as_millis() as i64;
        let mut fds = vec![lfd];
        let vfd = d.vendor_child.as_ref().and_then(|c| c.stdout.as_ref()).map(|o| o.as_raw_fd());
        if let Some(v) = vfd {
            fds.push(v);
        }
        let ready = sys::wait_readable(&fds, timeout);
        if ready.contains(&0) {
            while let Ok((s, _)) = listener.accept() {
                d.serve(s);
                if d.stop {
                    break;
                }
            }
        }
        if ready.contains(&1) {
            d.vendor_lines();
        }
        let now = Instant::now();
        if now >= d.next_tick {
            d.tick();
        }
        if now >= d.next_watch {
            d.watchdog();
        }
    }
    if let Some(c) = d.vendor_child.as_mut() {
        let _ = c.kill();
        let _ = c.wait();
    }
    let _ = std::fs::remove_file(&sock);
    let _ = std::fs::remove_file(paths::pid());
    log("daemon stopped");
    0
}

/// Send one line to the running daemon.
pub fn ctl(line: &str) -> Result<String, String> {
    let mut s = UnixStream::connect(paths::sock()).map_err(|e| format!("daemon not reachable: {e}"))?;
    let _ = s.set_read_timeout(Some(Duration::from_secs(20)));
    s.write_all(line.as_bytes()).and_then(|_| s.write_all(b"\n")).map_err(|e| e.to_string())?;
    let _ = s.shutdown(std::net::Shutdown::Write);
    let mut out = String::new();
    s.read_to_string(&mut out).map_err(|e| e.to_string())?;
    Ok(out.trim_end().to_string())
}

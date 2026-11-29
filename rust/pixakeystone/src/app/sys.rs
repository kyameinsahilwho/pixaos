//! Raw libc calls (static musl) and the read-only /dev/hi_i2c accessor.
use std::fs::{File, OpenOptions};
use std::io;
use std::os::raw::{c_int, c_ulong, c_void};
use std::os::unix::fs::MetadataExt;
use std::os::unix::io::AsRawFd;
use std::path::Path;

use pixaks::accel::{self, Chip};

extern "C" {
    fn ioctl(fd: c_int, req: c_int, ...) -> c_int;
    fn poll(fds: *mut PollFd, nfds: c_ulong, timeout: c_int) -> c_int;
    fn fork() -> c_int;
    fn setsid() -> c_int;
    fn getpid() -> c_int;
    fn getuid() -> u32;
    fn kill(pid: c_int, sig: c_int) -> c_int;
    fn dup2(old: c_int, new: c_int) -> c_int;
    fn umask(mask: u32) -> u32;
    fn getsockopt(fd: c_int, level: c_int, name: c_int, val: *mut c_void, len: *mut u32) -> c_int;
    fn pipe2(fds: *mut c_int, flags: c_int) -> c_int;
    fn close(fd: c_int) -> c_int;
    fn read(fd: c_int, buf: *mut c_void, n: usize) -> isize;
    fn write(fd: c_int, buf: *const c_void, n: usize) -> isize;
    fn _exit(code: c_int) -> !;
}

const O_CLOEXEC: c_int = 0o2000000;

#[repr(C)]
pub struct PollFd {
    pub fd: c_int,
    pub events: i16,
    pub revents: i16,
}
pub const POLLIN: i16 = 1;

/// Wait until one of `fds` is readable or the timeout (ms) expires. Returns readable indexes.
pub fn wait_readable(fds: &[c_int], timeout_ms: i64) -> Vec<usize> {
    let mut p: Vec<PollFd> = fds.iter().map(|&fd| PollFd { fd, events: POLLIN, revents: 0 }).collect();
    let t = timeout_ms.clamp(0, i32::MAX as i64) as c_int;
    let n = unsafe { poll(p.as_mut_ptr(), p.len() as c_ulong, t) };
    if n <= 0 {
        return Vec::new();
    }
    p.iter().enumerate().filter(|(_, x)| x.revents != 0).map(|(i, _)| i).collect()
}

pub fn pid() -> i32 {
    unsafe { getpid() }
}
pub fn uid() -> u32 {
    unsafe { getuid() }
}
pub fn process_alive(pid: i32) -> bool {
    pid > 0 && unsafe { kill(pid, 0) } == 0
}
pub fn terminate(pid: i32) -> bool {
    pid > 0 && unsafe { kill(pid, 15) } == 0
}

/// Uid of the peer of a connected unix socket (SO_PEERCRED).
pub fn peer_uid(fd: c_int) -> Option<u32> {
    #[repr(C)]
    struct Ucred {
        pid: i32,
        uid: u32,
        gid: u32,
    }
    let mut c = Ucred { pid: 0, uid: u32::MAX, gid: 0 };
    let mut len = std::mem::size_of::<Ucred>() as u32;
    // SOL_SOCKET = 1, SO_PEERCRED = 17 on ARM linux
    let r = unsafe { getsockopt(fd, 1, 17, &mut c as *mut Ucred as *mut c_void, &mut len) };
    if r == 0 {
        Some(c.uid)
    } else {
        None
    }
}

/// Review H2: a root process must only trust files/directories that no other uid could have
/// planted or modified: not a symlink, owned by uid 0, not group- or world-writable.
pub fn check_trusted(p: &Path) -> Result<(), String> {
    let md = std::fs::symlink_metadata(p).map_err(|e| format!("{}: {e}", p.display()))?;
    if md.file_type().is_symlink() {
        return Err(format!("{} is a symlink; refusing", p.display()));
    }
    if md.uid() != 0 {
        return Err(format!("{} is owned by uid {}, not root; refusing", p.display(), md.uid()));
    }
    if md.mode() & 0o022 != 0 {
        return Err(format!("{} is group/world-writable (mode {:o}); refusing", p.display(), md.mode() & 0o7777));
    }
    Ok(())
}

/// Daemonise with a handshake (review H1): fork, setsid, fork again. The GRANDCHILD runs
/// `in_child` (cgroup escape + pid file) and only then signals the original parent through a
/// pipe, so the parent - and with it the boot hook's `sh` and init's cgroup kill - cannot return
/// before the daemon has left the hook's cgroups. The first child never escapes (its cgroup is
/// named after a pid that dies at once). Returns true in the grandchild, false in the parent
/// (which should exit 0; it waits at most 3 s).
pub fn daemonize<F: FnOnce()>(in_child: F) -> io::Result<bool> {
    let mut fds: [c_int; 2] = [-1, -1];
    if unsafe { pipe2(fds.as_mut_ptr(), O_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let (rfd, wfd) = (fds[0], fds[1]);
    let p = unsafe { fork() };
    if p < 0 {
        let e = io::Error::last_os_error();
        unsafe {
            close(rfd);
            close(wfd);
        }
        return Err(e);
    }
    if p > 0 {
        unsafe {
            close(wfd);
        }
        let ready = wait_readable(&[rfd], 3000);
        let mut b = [0u8; 1];
        let got = !ready.is_empty() && unsafe { read(rfd, b.as_mut_ptr() as *mut c_void, 1) } == 1;
        unsafe {
            close(rfd);
        }
        if !got {
            eprintln!("warning: daemon did not confirm its cgroup escape within 3 s");
        }
        return Ok(false);
    }
    unsafe {
        close(rfd);
        setsid();
    }
    let p2 = unsafe { fork() };
    if p2 < 0 {
        unsafe { _exit(1) }
    }
    if p2 > 0 {
        unsafe { _exit(0) }
    }
    unsafe {
        umask(0o022);
    }
    in_child();
    if let Ok(null) = OpenOptions::new().read(true).write(true).open("/dev/null") {
        let fd = null.as_raw_fd();
        unsafe {
            dup2(fd, 0);
            dup2(fd, 1);
            dup2(fd, 2);
        }
    }
    let _ = std::env::set_current_dir("/");
    unsafe {
        write(wfd, b"1".as_ptr() as *const c_void, 1);
        close(wfd);
    }
    Ok(true)
}

/// Leave the cgroups of the init `exec` that started us, so init's process-group/cgroup kill at
/// the end of the boot hook does not take the daemon with it (design §6 / A11).
pub fn escape_cgroups() -> Vec<String> {
    let me = pid();
    let mut done = Vec::new();
    for base in ["/sys/fs/cgroup", "/acct", "/dev/memcg/apps", "/sys/fs/cgroup/memory"] {
        if !std::path::Path::new(base).join("uid_0").is_dir() {
            continue;
        }
        let dir = format!("{base}/uid_0/pid_{me}");
        if std::fs::create_dir_all(&dir).is_ok() && std::fs::write(format!("{dir}/cgroup.procs"), me.to_string()).is_ok() {
            done.push(dir);
        }
    }
    done
}

// ---------------------------------------------------------------------------------------------
// /dev/hi_i2c, READ ONLY (review S4). The write ioctl (0x40204002) is intentionally absent.

/// struct as used by HI_UNF_I2C_Read in libhi_msp.so (design §3.1, assumption A1).
#[repr(C)]
struct HiI2cData {
    bus: u32,
    dev_addr: u8,
    _p: [u8; 3],
    reg_addr: u32,
    reg_addr_count: u32,
    data: u64,
    len: u32,
    _pad: u32,
}

const _: () = assert!(std::mem::size_of::<HiI2cData>() == 32);
const HI_I2C_READ: c_int = 0x4020_4001;

pub struct HiI2c {
    f: File,
}

impl HiI2c {
    pub fn open() -> io::Result<HiI2c> {
        // O_RDWR is what the vendor library uses; the driver needs it even for reads.
        Ok(HiI2c { f: OpenOptions::new().read(true).write(true).open("/dev/hi_i2c")? })
    }

    /// Whitelisted register read (vendor addresses 0x31/0x33, registers 0x0F and 0x20..0x2D;
    /// 0x26 only on a chip known to be a LIS2DW12). `chip` is None while probing WHO_AM_I.
    pub fn read(&self, chip: Option<Chip>, addr: u8, reg: u8, buf: &mut [u8]) -> io::Result<()> {
        if !accel::read_allowed(chip, addr, reg, buf.len()) {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, format!("read of 0x{addr:02x}/0x{reg:02x} not whitelisted")));
        }
        let mut d = HiI2cData {
            bus: accel::I2C_BUS,
            dev_addr: addr,
            _p: [0; 3],
            reg_addr: reg as u32,
            reg_addr_count: 1,
            data: buf.as_mut_ptr() as usize as u64,
            len: buf.len() as u32,
            _pad: 0,
        };
        let r = unsafe { ioctl(self.f.as_raw_fd(), HI_I2C_READ, &mut d as *mut HiI2cData) };
        if r < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    pub fn read1(&self, chip: Option<Chip>, addr: u8, reg: u8) -> io::Result<u8> {
        let mut b = [0u8; 1];
        self.read(chip, addr, reg, &mut b)?;
        Ok(b[0])
    }
}

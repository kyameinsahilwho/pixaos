//! pixahello: smoke test for native Rust on the PixaPlay (Hi3751, armv7 Android 12).
//! Reads /proc/uptime, enumerates /dev/input/event* and opens each read-only
//! (no read, no grab: nothing is consumed from other readers).
use std::fs::{self, File};
use std::io::Read;

fn main() {
    println!("pixahello: hello from Rust ({} {})",
             std::env::consts::ARCH, std::env::consts::OS);

    match fs::read_to_string("/proc/uptime") {
        Ok(s) => {
            let up: f64 = s.split_whitespace().next()
                .and_then(|v| v.parse().ok()).unwrap_or(-1.0);
            println!("uptime: {:.2} s (raw: {})", up, s.trim());
        }
        Err(e) => println!("uptime: error {e}"),
    }

    let mut names: Vec<String> = match fs::read_dir("/dev/input") {
        Ok(rd) => rd.filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect(),
        Err(e) => { println!("/dev/input: readdir error {e}"); Vec::new() }
    };
    names.sort();
    println!("/dev/input: {} entries", names.len());
    for n in &names {
        let path = format!("/dev/input/{n}");
        let open = match File::open(&path) {
            Ok(_) => "open OK".to_string(),
            Err(e) => format!("open ERR ({e})"),
        };
        let mut devname = String::new();
        if let Ok(mut f) = File::open(format!("/sys/class/input/{n}/device/name")) {
            let _ = f.read_to_string(&mut devname);
        }
        println!("  {path:<22} {open:<28} {}", devname.trim());
    }
    println!("pixahello: done");
}

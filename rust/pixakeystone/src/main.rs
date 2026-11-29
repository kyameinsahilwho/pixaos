//! pixaks: PixaKeystone single static binary (see README.md).
#[cfg(unix)]
mod app;

#[cfg(unix)]
fn main() {
    std::process::exit(app::main());
}

#[cfg(not(unix))]
fn main() {
    eprintln!("pixaks runs on the projector (armv7 linux) only; host builds are for unit tests");
    std::process::exit(2);
}

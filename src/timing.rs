//! `PORT_TIMING=1 port` prints where start-up time goes (stderr). Off by default; costs nothing then.
use std::sync::OnceLock;
use std::time::Instant;

static START: OnceLock<Instant> = OnceLock::new();

pub fn init() {
    START.get_or_init(Instant::now);
}

pub fn on() -> bool {
    std::env::var_os("PORT_TIMING").is_some()
}

pub fn mark(label: &str) {
    if on() {
        let ms = START.get().map_or(0, |s| s.elapsed().as_millis());
        eprintln!("[timing] {ms:>6} ms  {label}");
    }
}

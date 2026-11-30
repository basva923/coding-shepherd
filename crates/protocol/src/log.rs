//! Minimal leveled logger writing to stderr. Level comes from `SHEPHERD_LOG`
//! (`error`, `warn`, `info` (default), `debug`).

use std::sync::atomic::{AtomicU8, Ordering};

static LEVEL: AtomicU8 = AtomicU8::new(2);

pub fn init() {
    let level = match std::env::var("SHEPHERD_LOG").unwrap_or_default().to_ascii_lowercase().as_str() {
        "error" => 0,
        "warn" => 1,
        "debug" | "trace" => 3,
        _ => 2,
    };
    LEVEL.store(level, Ordering::Relaxed);
}

pub fn enabled(level: u8) -> bool {
    level <= LEVEL.load(Ordering::Relaxed)
}

pub fn write(level: u8, tag: &str, args: std::fmt::Arguments<'_>) {
    if !enabled(level) {
        return;
    }
    let ms = crate::now_ms();
    let (secs, millis) = (ms / 1000, ms % 1000);
    let (h, m, s) = ((secs / 3600) % 24, (secs / 60) % 60, secs % 60);
    eprintln!("{h:02}:{m:02}:{s:02}.{millis:03}Z {tag} {args}");
}

#[macro_export]
macro_rules! error { ($($arg:tt)*) => { $crate::log::write(0, "ERROR", format_args!($($arg)*)) } }
#[macro_export]
macro_rules! warn { ($($arg:tt)*) => { $crate::log::write(1, "WARN ", format_args!($($arg)*)) } }
#[macro_export]
macro_rules! info { ($($arg:tt)*) => { $crate::log::write(2, "INFO ", format_args!($($arg)*)) } }
#[macro_export]
macro_rules! debug { ($($arg:tt)*) => { $crate::log::write(3, "DEBUG", format_args!($($arg)*)) } }

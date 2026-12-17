//! Timestamped log lines to stderr and to ~/flick-log.txt (appended, so earlier runs are kept).

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

static START: OnceLock<Instant> = OnceLock::new();
static FILE: Mutex<Option<File>> = Mutex::new(None);

macro_rules! log {
    ($($arg:tt)*) => {
        $crate::linux::log::write(format_args!($($arg)*))
    };
}

/// Opens the log file. Returns its path, or None if it couldn't be opened (stderr still works).
pub fn init() -> Option<PathBuf> {
    START.get_or_init(Instant::now);
    let path = PathBuf::from(std::env::var_os("HOME")?).join("flick-log.txt");
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .ok()?;
    *FILE.lock().unwrap() = Some(file);

    std::panic::set_hook(Box::new(|info| {
        write(format_args!("PANIC: {info}"));
        write(format_args!(
            "{}",
            std::backtrace::Backtrace::force_capture()
        ));
    }));
    Some(path)
}

pub fn write(args: std::fmt::Arguments) {
    let t = START.get_or_init(Instant::now).elapsed().as_secs_f64();
    let line = format!("[{t:9.3}] {args}\n");
    eprint!("{line}");
    if let Ok(mut file) = FILE.lock()
        && let Some(file) = file.as_mut()
    {
        let _ = file.write_all(line.as_bytes());
    }
}

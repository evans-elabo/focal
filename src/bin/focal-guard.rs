//! `focal-guard.exe`, Windows only: started by Focal during a guest lock
//! (ADR-038), it locks the PC if Focal is ended before the lock is. A
//! program of its own, so Task Manager tells it apart from Focal.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
#[path = "../logger.rs"]
mod logger;

fn main() {
    #[cfg(windows)]
    {
        logger::init();
        let args: Vec<String> = std::env::args().skip(1).collect();
        std::process::exit(focal_windows::lock_guard(&args));
    }
    #[cfg(not(windows))]
    {
        eprintln!("focal-guard: Windows only");
        std::process::exit(2);
    }
}

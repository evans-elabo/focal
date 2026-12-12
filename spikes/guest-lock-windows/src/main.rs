//! Spike S12 (docs/guest-lock-research.md §4): can Focal lock a Windows PC
//! to chosen windows? One mode per question. Nothing here needs
//! administrator rights. Every mode ends by itself after a set time, so a
//! barrier can never strand the PC.
//!
//! Usage:
//!   guest-lock-windows layers [delay]        the visible top-level windows, front to back, after `delay` s
//!   guest-lock-windows keys                  Q2 (automated): inject shortcuts with and without the filter,
//!                                            and see what reaches the shell
//!   guest-lock-windows hook [seconds]        Q2 by hand: the filter alone, logging what it sees
//!                                            (keys and touchpad gestures)
//!   guest-lock-windows hello                 Q3: Windows Hello's availability, then its prompt
//!   guest-lock-windows lock [seconds]        Q1–Q5 by hand: lock to the window in front after GL_DELAY s:
//!                                            barrier, filter, watchdog, Hello on a caught click,
//!                                            sign-in signal, fail-closed helper
//!   guest-lock-windows failclosed dry|lock [--clean]
//!                                            Q6: a helper that locks the PC when we die (we kill
//!                                            ourselves after 3 s, or exit cleanly)
//!
//! Environment:
//!   GL_DELAY=15          lock: seconds before locking to the window in front
//!   GL_WIN=drop          the Windows key: drop (swallow it) or mask (let it through, cancel Start
//!                        with a dummy key, drop its combinations)
//!   GL_HOOK=0            lock: no keyboard filter (Basic)
//!   GL_SHAPE=below       lock: the blur directly under the locked window, as Focal's blur sits under
//!                        the window in front (default); `region` puts it above everything with the
//!                        hole cut out by a window region; `tiles` uses four blurred tiles per display
//!   GL_FULLSCREEN=1      lock: mark the barrier full-screen for the taskbar
//!   GL_FOLLOW=0          lock: don't rebuild the barrier on another virtual desktop
//!   GL_FAILCLOSED=lock   lock: off, dry (log only) or lock (LockWorkStation)

#[cfg(not(windows))]
fn main() {
    eprintln!("S12 is a Windows spike");
}

#[cfg(windows)]
mod common;
#[cfg(windows)]
mod failclosed;
#[cfg(windows)]
mod hello;
#[cfg(windows)]
mod hook;
#[cfg(windows)]
mod keys;
#[cfg(windows)]
mod lock;

#[cfg(windows)]
fn main() {
    common::init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rest = args.get(1..).unwrap_or(&[]);
    let seconds = |default: u64| rest.iter().find_map(|s| s.parse().ok()).unwrap_or(default);
    let result = match args.first().map(String::as_str) {
        Some("layers") => {
            common::layers(seconds(0));
            Ok(())
        }
        Some("keys") => keys::run(),
        Some("hook") => hook::watch(seconds(60)),
        Some("hello") => hello::standalone(),
        Some("lock") => lock::run(seconds(300)),
        Some("failclosed") => failclosed::run(rest),
        // Started by `lock` and `failclosed`, never by hand.
        Some("helper") => failclosed::helper(rest),
        _ => {
            eprintln!("usage: guest-lock-windows layers|keys|hook|hello|lock|failclosed (see src/main.rs)");
            std::process::exit(2);
        }
    };
    if let Err(e) = result {
        log!("error: {e}");
        std::process::exit(1);
    }
}

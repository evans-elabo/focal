//! Q2, automated: press shortcuts by `SendInput` and see what the shell
//! does, first with no filter (Win alone must open Start, or injection
//! proves nothing), then through the filter with each Windows-key
//! strategy. A shortcut leaked if the front window changed, a window
//! appeared, or the virtual desktop changed. Each leak is undone (Esc,
//! Win+D again, back a desktop, closing what opened).
//!
//! Injected keys go through low-level hooks like typed ones (flagged
//! `LLKHF_INJECTED`); Ctrl+Alt+Del can't be injected, so it's by hand.

use std::collections::HashSet;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::{IVirtualDesktopManager, VirtualDesktopManager};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::common::{class_name, describe, showing, z_order};
use crate::{hook, log};

const fn ch(c: char) -> VIRTUAL_KEY {
    VIRTUAL_KEY(c as u16)
}

const COMBOS: &[(&str, &[VIRTUAL_KEY])] = &[
    ("win", &[VK_LWIN]),
    ("win+tab", &[VK_LWIN, VK_TAB]),
    ("win+d", &[VK_LWIN, ch('D')]),
    ("win+r", &[VK_LWIN, ch('R')]),
    ("win+s", &[VK_LWIN, ch('S')]),
    ("win+a", &[VK_LWIN, ch('A')]),
    ("win+n", &[VK_LWIN, ch('N')]),
    ("win+x", &[VK_LWIN, ch('X')]),
    ("win+v", &[VK_LWIN, ch('V')]),
    ("win+e", &[VK_LWIN, ch('E')]),
    ("win+i", &[VK_LWIN, ch('I')]),
    ("win+shift+s", &[VK_LWIN, VK_SHIFT, ch('S')]),
    ("win+g", &[VK_LWIN, ch('G')]),
    ("win+period", &[VK_LWIN, VK_OEM_PERIOD]),
    ("win+ctrl+right", &[VK_LWIN, VK_CONTROL, VK_RIGHT]),
    ("alt+tab", &[VK_MENU, VK_TAB]),
    ("alt+esc", &[VK_MENU, VK_ESCAPE]),
    ("ctrl+esc", &[VK_CONTROL, VK_ESCAPE]),
    ("ctrl+shift+esc", &[VK_CONTROL, VK_SHIFT, VK_ESCAPE]),
];

/// Press `keys` together and let go in reverse, with `mark` on each.
fn press(keys: &[VIRTUAL_KEY], mark: usize) {
    let mut events: Vec<(VIRTUAL_KEY, bool)> = keys.iter().map(|&k| (k, true)).collect();
    events.extend(keys.iter().rev().map(|&k| (k, false)));
    hook::send_marked(&events, mark);
}

fn visible() -> HashSet<isize> {
    z_order().into_iter().filter(|&w| showing(w)).map(|w| w.0 as isize).collect()
}

struct Before {
    front: HWND,
    shown: HashSet<isize>,
}

/// What changed since `before`: a list of what shows the leak.
fn changes(before: &Before, desktops: Option<&IVirtualDesktopManager>) -> Vec<String> {
    let mut out = Vec::new();
    let front = unsafe { GetForegroundWindow() };
    if front != before.front {
        out.push(format!("front: {}", describe(front)));
    }
    for w in visible().difference(&before.shown) {
        out.push(format!("new: {}", describe(HWND(*w as *mut _))));
    }
    if let Some(d) = desktops
        && unsafe { d.IsWindowOnCurrentVirtualDesktop(before.front) }.is_ok_and(|on| !on.as_bool())
    {
        out.push("another virtual desktop".into());
    }
    out
}

fn undo(name: &str, before: &Before, desktops: Option<&IVirtualDesktopManager>) {
    let o = hook::OURS;
    press(&[VK_ESCAPE], o);
    std::thread::sleep(Duration::from_millis(300));
    let front = unsafe { GetForegroundWindow() };
    if matches!(class_name(front).as_str(), "WorkerW" | "Progman") || name == "win+d" {
        press(&[VK_LWIN, ch('D')], o);
    }
    if name == "win+ctrl+right"
        && let Some(d) = desktops
        && unsafe { d.IsWindowOnCurrentVirtualDesktop(before.front) }.is_ok_and(|on| !on.as_bool())
    {
        press(&[VK_LWIN, VK_CONTROL, VK_LEFT], o);
    }
    std::thread::sleep(Duration::from_millis(400));
    // Close app windows that opened (Explorer, Settings, Run), not the shell.
    for w in visible().difference(&before.shown) {
        let w = HWND(*w as *mut _);
        if !crate::common::shell(&class_name(w)) {
            unsafe {
                let _ = PostMessageW(Some(w), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
    }
    unsafe {
        let _ = SetForegroundWindow(before.front);
    }
    std::thread::sleep(Duration::from_millis(500));
}

pub fn run() -> windows::core::Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    let desktops: Option<IVirtualDesktopManager> = unsafe { CoCreateInstance(&VirtualDesktopManager, None, CLSCTX_ALL) }.ok();
    hook::QUIET.store(true, Relaxed);
    let snapshot = || Before { front: unsafe { GetForegroundWindow() }, shown: visible() };

    let before = snapshot();
    log!("front window: {}", describe(before.front));
    log!("control, no filter: Win alone");
    press(&[VK_LWIN], 0);
    std::thread::sleep(Duration::from_millis(900));
    let seen = changes(&before, desktops.as_ref());
    log!("  {}", if seen.is_empty() { "nothing happened: injection doesn't reach the shell, the rest proves nothing".into() } else { seen.join("; ") });
    undo("win", &before, desktops.as_ref());

    let mut leaks = Vec::new();
    for mask in [false, true] {
        hook::MASK.store(mask, Relaxed);
        let id = hook::start()?;
        std::thread::sleep(Duration::from_millis(200));
        for (name, keys) in COMBOS {
            let before = snapshot();
            let dropped = hook::DROPPED.load(Relaxed);
            press(keys, 0);
            std::thread::sleep(Duration::from_millis(900));
            let dropped = hook::DROPPED.load(Relaxed) - dropped;
            let seen = changes(&before, desktops.as_ref());
            if seen.is_empty() {
                log!("{:5} {name:15} held (filter dropped {dropped} events)", hook::strategy());
            } else {
                log!("{:5} {name:15} LEAKED (filter dropped {dropped} events): {}", hook::strategy(), seen.join("; "));
                leaks.push(format!("{} {name}", hook::strategy()));
                undo(name, &before, desktops.as_ref());
            }
        }
        hook::stop(id);
        std::thread::sleep(Duration::from_millis(300));
    }
    hook::report();
    log!("leaks: {}", if leaks.is_empty() { "none".into() } else { leaks.join(", ") });
    Ok(())
}

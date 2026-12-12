//! Q2: the Strict keyboard filter, a low-level keyboard hook
//! (`WH_KEYBOARD_LL`) on a thread of its own. It decides with the core's
//! real list (`focal_core::lock::windows_drops`) and adds the bare Windows
//! key. Plain typing (no Ctrl, Alt or Win) is never looked at or logged.
//!
//! The Windows key, two ways (`GL_WIN`):
//! - drop: swallow it, down and up. The shell never sees it, so Win+L
//!   can't work either (unless the system catches it before the hook).
//! - mask: let it through, drop the key pressed with it, and when it goes
//!   up, send a key that means nothing first, so Start doesn't open
//!   (AutoHotkey's "mask key"). Win+L passes.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use focal_core::hotkey::{Hotkey, Key};
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::log;

/// The filter drops keys only while on.
pub static ON: AtomicBool = AtomicBool::new(true);
/// The Windows key: false drop, true mask.
pub static MASK: AtomicBool = AtomicBool::new(false);
/// Don't log each key (the `keys` mode reports itself).
pub static QUIET: AtomicBool = AtomicBool::new(false);
pub static SEEN: AtomicU32 = AtomicU32::new(0);
pub static DROPPED: AtomicU32 = AtomicU32::new(0);
/// The longest the hook took, in microseconds (Windows removes a hook
/// that takes over LowLevelHooksTimeout, about 1 s, without a word).
pub static SLOWEST_US: AtomicU64 = AtomicU64::new(0);

const CTRL: u8 = 1;
const ALT: u8 = 2;
const SHIFT: u8 = 4;
const WIN: u8 = 8;
static MODS: AtomicU8 = AtomicU8::new(0);

/// Marks the keys we send ourselves, which the hook lets through.
pub const OURS: usize = 0x5312_F0CA;
/// An unassigned virtual key: the mask.
const MASK_KEY: VIRTUAL_KEY = VIRTUAL_KEY(0xE8);

pub fn strategy_from_env() {
    MASK.store(std::env::var("GL_WIN").is_ok_and(|v| v == "mask"), Relaxed);
}

pub fn strategy() -> &'static str {
    if MASK.load(Relaxed) { "mask" } else { "drop" }
}

/// Install the hook on a new thread; its thread ID, to stop it.
pub fn start() -> windows::core::Result<u32> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || unsafe {
        let module = GetModuleHandleW(None).ok().map(Into::into);
        let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(on_key), module, 0);
        let _ = tx.send(hook.as_ref().map(|_| GetCurrentThreadId()).map_err(Clone::clone));
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            DispatchMessageW(&msg);
        }
        if let Ok(h) = hook {
            let _ = UnhookWindowsHookEx(h);
        }
    });
    let id = rx.recv().expect("hook thread")?;
    log!("filter on (Windows key: {})", strategy());
    Ok(id)
}

pub fn stop(thread: u32) {
    unsafe {
        let _ = PostThreadMessageW(thread, WM_QUIT, WPARAM(0), LPARAM(0));
    }
}

/// `hook`: the filter alone, logging what it sees, for keys and gestures
/// tried by hand.
pub fn watch(seconds: u64) -> windows::core::Result<()> {
    strategy_from_env();
    let id = start()?;
    log!("try shortcuts and touchpad gestures for {seconds} s; every key event with Ctrl, Alt or Win is logged");
    std::thread::sleep(Duration::from_secs(seconds));
    stop(id);
    report();
    Ok(())
}

pub fn report() {
    log!(
        "filter: {} key events seen, {} dropped, slowest {} µs",
        SEEN.load(Relaxed),
        DROPPED.load(Relaxed),
        SLOWEST_US.load(Relaxed)
    );
}

unsafe extern "system" fn on_key(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code >= 0 {
        let started = Instant::now();
        let k = unsafe { &*(l.0 as *const KBDLLHOOKSTRUCT) };
        let verdict = decide(k, w.0 as u32);
        SLOWEST_US.fetch_max(started.elapsed().as_micros() as u64, Relaxed);
        if verdict {
            DROPPED.fetch_add(1, Relaxed);
            return LRESULT(1);
        }
    }
    unsafe { CallNextHookEx(None, code, w, l) }
}

/// Whether to drop this key event.
fn decide(k: &KBDLLHOOKSTRUCT, msg: u32) -> bool {
    if k.dwExtraInfo == OURS {
        return false;
    }
    SEEN.fetch_add(1, Relaxed);
    let down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
    let vk = VIRTUAL_KEY(k.vkCode as u16);
    let tag = if k.flags.0 & LLKHF_INJECTED.0 != 0 { " (injected)" } else { "" };
    let bit = modifier(vk);
    let before = MODS.load(Relaxed);
    if bit != 0 {
        if down {
            MODS.fetch_or(bit, Relaxed);
        } else {
            MODS.fetch_and(!bit, Relaxed);
        }
    }
    let quiet = QUIET.load(Relaxed);
    if !ON.load(Relaxed) {
        return false;
    }
    if bit == WIN {
        if MASK.load(Relaxed) {
            if down {
                return false;
            }
            // Up: mask, then let the Windows key go up after it.
            send(&[(MASK_KEY, true), (MASK_KEY, false), (vk, false)]);
            if !quiet {
                log!("filter: Win up → masked{tag}");
            }
            return true;
        }
        if down && before & WIN == 0 && !quiet {
            log!("filter: Win dropped{tag}");
        }
        return true;
    }
    if bit != 0 {
        return false;
    }
    let mods = MODS.load(Relaxed);
    if mods & (CTRL | ALT | WIN) == 0 {
        return false;
    }
    let key = key_of(vk);
    let drop = match key {
        Some(key) => focal_core::lock::windows_drops(&Hotkey {
            ctrl: mods & CTRL != 0,
            alt: mods & ALT != 0,
            shift: mods & SHIFT != 0,
            cmd: mods & WIN != 0,
            key,
        }),
        // Keys a Hotkey can't name: dropped with Win, else passed.
        None => mods & WIN != 0,
    };
    if down && !quiet {
        log!("filter: {} {}{tag}", name(mods, vk, key), if drop { "dropped" } else { "passed" });
    }
    drop
}

fn modifier(vk: VIRTUAL_KEY) -> u8 {
    match vk {
        VK_CONTROL | VK_LCONTROL | VK_RCONTROL => CTRL,
        VK_MENU | VK_LMENU | VK_RMENU => ALT,
        VK_SHIFT | VK_LSHIFT | VK_RSHIFT => SHIFT,
        VK_LWIN | VK_RWIN => WIN,
        _ => 0,
    }
}

fn key_of(vk: VIRTUAL_KEY) -> Option<Key> {
    let v = vk.0;
    Some(match vk {
        _ if (0x41..=0x5A).contains(&v) => Key::Char((v as u8 as char).to_ascii_lowercase()),
        _ if (0x30..=0x39).contains(&v) => Key::Char(v as u8 as char),
        _ if (VK_F1.0..=VK_F24.0).contains(&v) => Key::F((v - VK_F1.0 + 1) as u8),
        VK_TAB => Key::Tab,
        VK_ESCAPE => Key::Escape,
        VK_SPACE => Key::Space,
        VK_RETURN => Key::Return,
        VK_BACK => Key::Delete,
        VK_LEFT => Key::Left,
        VK_RIGHT => Key::Right,
        VK_UP => Key::Up,
        VK_DOWN => Key::Down,
        VK_OEM_COMMA => Key::Char(','),
        VK_OEM_PERIOD => Key::Char('.'),
        VK_OEM_MINUS => Key::Char('-'),
        VK_OEM_PLUS => Key::Char('='),
        VK_OEM_1 => Key::Char(';'),
        VK_OEM_2 => Key::Char('/'),
        VK_OEM_3 => Key::Char('`'),
        VK_OEM_4 => Key::Char('['),
        VK_OEM_5 => Key::Char('\\'),
        VK_OEM_6 => Key::Char(']'),
        VK_OEM_7 => Key::Char('\''),
        _ => return None,
    })
}

fn name(mods: u8, vk: VIRTUAL_KEY, key: Option<Key>) -> String {
    let mut s = String::new();
    for (bit, n) in [(CTRL, "ctrl+"), (ALT, "alt+"), (SHIFT, "shift+"), (WIN, "win+")] {
        if mods & bit != 0 {
            s.push_str(n);
        }
    }
    match key {
        Some(Key::Char(c)) => s.push(c),
        Some(Key::F(n)) => s.push_str(&format!("f{n}")),
        Some(k) => s.push_str(&format!("{k:?}").to_lowercase()),
        None => s.push_str(&format!("vk{:#04x}", vk.0)),
    }
    s
}

/// Send key events, marked as ours, so the hook lets them through.
pub fn send(keys: &[(VIRTUAL_KEY, bool)]) {
    send_marked(keys, OURS);
}

/// Send key events with `extra` as their mark (0: as if typed, so the
/// filter judges them).
pub fn send_marked(keys: &[(VIRTUAL_KEY, bool)], extra: usize) {
    let inputs: Vec<INPUT> = keys
        .iter()
        .map(|&(vk, down)| {
            let mut flags = KEYBD_EVENT_FLAGS(0);
            if !down {
                flags |= KEYEVENTF_KEYUP;
            }
            if matches!(vk, VK_LWIN | VK_RWIN | VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN) {
                flags |= KEYEVENTF_EXTENDEDKEY;
            }
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: flags, time: 0, dwExtraInfo: extra } },
            }
        })
        .collect();
    unsafe {
        SendInput(&inputs, size_of::<INPUT>() as i32);
    }
}

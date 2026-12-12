//! Guest Lock's Strict keyboard filter (ADR-038): a low-level keyboard
//! hook (`WH_KEYBOARD_LL`) on a thread of its own, on only while a Strict
//! lock is. It drops the shortcuts `focal_core::lock::windows_drops` names
//! (task switching, Task Manager's shortcut, closing the window, the app's
//! own new window, and everything on the Windows key but Win+L).
//!
//! As spike S12 found (`spikes/guest-lock-windows/RESULT.md`, finding 4):
//! - all 19 shortcuts tried held; Ctrl+Alt+Del can't be stopped by anyone;
//! - the bare Windows key is masked, not dropped: it goes through, and
//!   when it goes up a key that means nothing is sent first, so Start
//!   doesn't open. Win+L still locks the PC, the way out (and signing in
//!   ends the lock);
//! - the slowest call took 3.7 ms; Windows removes a hook that takes
//!   about a second, without a word, so the hook only looks at the key.
//!
//! Plain typing (no Ctrl, Alt or Win) is never looked at, and no key is
//! ever logged. A window running as administrator, in front, gets its keys
//! without the hook seeing them (UIPI): a lock never starts on one.

use std::sync::atomic::{AtomicU8, AtomicU32, Ordering::Relaxed};
use std::sync::mpsc;

use focal_core::hotkey::{Hotkey, Key};
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::guest;

const CTRL: u8 = 1;
const ALT: u8 = 2;
const SHIFT: u8 = 4;
const WIN: u8 = 8;

/// The modifiers held now, as the hook has seen them go down and up.
static MODS: AtomicU8 = AtomicU8::new(0);
/// The filter's thread, while it runs (0: off).
static THREAD: AtomicU32 = AtomicU32::new(0);

/// A key that means nothing (VK 0xE8 is unassigned): sent before the
/// Windows key goes up, so Windows doesn't take the Windows key alone as a
/// press of it, and Start stays shut.
const MASK: VIRTUAL_KEY = VIRTUAL_KEY(0xE8);

/// Start filtering. False if Windows refused the hook (the lock is then
/// Basic: the watchdog still sends back what the keys bring forward).
pub fn start() -> bool {
    if THREAD.load(Relaxed) != 0 {
        return true;
    }
    MODS.store(held(), Relaxed);
    let (tx, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new().name("focal-keyfilter".into()).spawn(move || unsafe {
        let module = GetModuleHandleW(None).ok().map(Into::into);
        let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(on_key), module, 0);
        let _ = tx.send(hook.as_ref().map(|_| GetCurrentThreadId()).map_err(Clone::clone));
        let Ok(hook) = hook else { return };
        // A low-level hook is called on the thread that set it, through
        // its message loop.
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            DispatchMessageW(&msg);
        }
        let _ = UnhookWindowsHookEx(hook);
    });
    if let Err(e) = spawned {
        log::warn!("guest lock: the keyboard filter's thread could not start ({e})");
        return false;
    }
    match rx.recv() {
        Ok(Ok(thread)) => {
            THREAD.store(thread, Relaxed);
            log::info!("guest lock: keyboard filter on");
            true
        }
        Ok(Err(e)) => {
            log::warn!("guest lock: Windows refused the keyboard filter ({e})");
            false
        }
        Err(_) => false,
    }
}

/// Stop filtering (nothing if it isn't on).
pub fn stop() {
    let thread = THREAD.swap(0, Relaxed);
    if thread != 0 {
        unsafe {
            let _ = PostThreadMessageW(thread, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        log::info!("guest lock: keyboard filter off");
    }
}

/// The modifiers held as the filter starts (the lock's own hotkey is
/// still down then), so their key-ups aren't missed.
fn held() -> u8 {
    let down = |vk: VIRTUAL_KEY| unsafe { GetAsyncKeyState(i32::from(vk.0)) } as u16 & 0x8000 != 0;
    let mut mods = 0;
    for (keys, bit) in [([VK_LCONTROL, VK_RCONTROL], CTRL), ([VK_LMENU, VK_RMENU], ALT), ([VK_LSHIFT, VK_RSHIFT], SHIFT), ([VK_LWIN, VK_RWIN], WIN)] {
        if keys.into_iter().any(down) {
            mods |= bit;
        }
    }
    mods
}

unsafe extern "system" fn on_key(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code >= 0 {
        let k = unsafe { &*(l.0 as *const KBDLLHOOKSTRUCT) };
        if drop_key(k, w.0 as u32) {
            return LRESULT(1);
        }
    }
    unsafe { CallNextHookEx(None, code, w, l) }
}

/// Whether to drop this key event.
fn drop_key(k: &KBDLLHOOKSTRUCT, msg: u32) -> bool {
    // Focal's own keys (bringing a window back, closing Task View, the mask).
    if k.dwExtraInfo == guest::OURS {
        return false;
    }
    let down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
    let vk = VIRTUAL_KEY(k.vkCode as u16);
    let bit = modifier(vk);
    if bit != 0 {
        if down {
            MODS.fetch_or(bit, Relaxed);
        } else {
            MODS.fetch_and(!bit, Relaxed);
        }
    }
    if bit == WIN {
        if down {
            return false;
        }
        // Up: the mask first, then the Windows key itself goes up.
        send(&[(MASK, true), (MASK, false), (vk, false)]);
        return true;
    }
    if bit != 0 {
        return false;
    }
    let mods = MODS.load(Relaxed);
    if mods & (CTRL | ALT | WIN) == 0 {
        return false;
    }
    match key_of(vk) {
        Some(key) => focal_core::lock::windows_drops(&Hotkey {
            ctrl: mods & CTRL != 0,
            alt: mods & ALT != 0,
            shift: mods & SHIFT != 0,
            cmd: mods & WIN != 0,
            key,
        }),
        // Keys a Hotkey can't name: dropped with Win, passed otherwise.
        None => mods & WIN != 0,
    }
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

/// Send key events marked as Focal's, so the filter lets them through.
fn send(keys: &[(VIRTUAL_KEY, bool)]) {
    let inputs: Vec<INPUT> = keys
        .iter()
        .map(|&(vk, down)| {
            let mut flags = if down { KEYBD_EVENT_FLAGS(0) } else { KEYEVENTF_KEYUP };
            if matches!(vk, VK_LWIN | VK_RWIN) {
                flags |= KEYEVENTF_EXTENDEDKEY;
            }
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: flags, time: 0, dwExtraInfo: guest::OURS } },
            }
        })
        .collect();
    unsafe {
        SendInput(&inputs, size_of::<INPUT>() as i32);
    }
}

//! Global hotkeys (ADR-011) with `RegisterHotKey`, delivered as
//! `WM_HOTKEY` to the main window.

use focal_core::Command;
use focal_core::hotkey::{Hotkey, Key};
use focal_core::settings::ResolvedHotkeys;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::*;

/// Hotkey IDs: toggle, ignore app, settings, pin, and the lock.
const IDS: [i32; 5] = [1, 2, 3, 4, LOCK_ID];

/// The Guest Lock hotkey (ADR-038): locks, or asks to unlock when locked.
/// Fixed (`focal_core::platform::LOCK_HOTKEY`), not in the settings file.
pub const LOCK_ID: i32 = 5;

/// The lock hotkey, unless one of the person's own hotkeys is the same.
pub fn lock_hotkey(taken: &ResolvedHotkeys) -> Option<Hotkey> {
    let lock = lock_key()?;
    (!taken_by_another(lock, taken)).then_some(lock)
}

fn lock_key() -> Option<Hotkey> {
    focal_core::hotkey::parse_hotkey(focal_core::platform::LOCK_HOTKEY).ok().flatten()
}

fn taken_by_another(lock: Hotkey, taken: &ResolvedHotkeys) -> bool {
    [taken.toggle, taken.ignore_app, taken.settings, taken.pin].contains(&Some(lock))
}

/// What each hotkey does.
pub fn command(id: i32) -> Option<Command> {
    match id {
        1 => Some(Command::Toggle),
        2 => Some(Command::ToggleIgnoreFrontmost),
        3 => Some(Command::OpenSettings),
        4 => Some(Command::TogglePinFocused),
        _ => None,
    }
}

/// The virtual-key code for `key` (US layout for punctuation).
fn vk(key: Key) -> Option<u32> {
    let code = match key {
        Key::Char(c) if c.is_ascii_alphanumeric() => c.to_ascii_uppercase() as u16,
        Key::Char(',') => VK_OEM_COMMA.0,
        Key::Char('.') => VK_OEM_PERIOD.0,
        Key::Char('-') => VK_OEM_MINUS.0,
        Key::Char('=') => VK_OEM_PLUS.0,
        Key::Char(';') => VK_OEM_1.0,
        Key::Char('/') => VK_OEM_2.0,
        Key::Char('`') => VK_OEM_3.0,
        Key::Char('[') => VK_OEM_4.0,
        Key::Char('\\') => VK_OEM_5.0,
        Key::Char(']') => VK_OEM_6.0,
        Key::Char('\'') => VK_OEM_7.0,
        Key::Char(_) => return None,
        Key::F(n) if (1..=24).contains(&n) => VK_F1.0 + u16::from(n) - 1,
        Key::F(_) => return None,
        Key::Space => VK_SPACE.0,
        Key::Tab => VK_TAB.0,
        Key::Return => VK_RETURN.0,
        Key::Escape => VK_ESCAPE.0,
        Key::Delete => VK_BACK.0,
        Key::Left => VK_LEFT.0,
        Key::Right => VK_RIGHT.0,
        Key::Up => VK_UP.0,
        Key::Down => VK_DOWN.0,
    };
    Some(u32::from(code))
}

fn modifiers(h: &Hotkey) -> HOT_KEY_MODIFIERS {
    let mut m = MOD_NOREPEAT;
    if h.ctrl {
        m |= MOD_CONTROL;
    }
    if h.alt {
        m |= MOD_ALT;
    }
    if h.shift {
        m |= MOD_SHIFT;
    }
    if h.cmd {
        m |= MOD_WIN;
    }
    m
}

/// Register the hotkeys on `hwnd`, replacing any registered before.
pub fn register(hwnd: HWND, keys: &ResolvedHotkeys) {
    // Said here, once per change of hotkeys, not each time the menu asks.
    if let Some(lock) = lock_key()
        && taken_by_another(lock, keys)
    {
        log::warn!("hotkey: {lock} is in use by another Focal action, so it won't lock");
    }
    for id in IDS {
        unsafe {
            let _ = UnregisterHotKey(Some(hwnd), id);
        }
    }
    for (id, key) in IDS.into_iter().zip([keys.toggle, keys.ignore_app, keys.settings, keys.pin, lock_hotkey(keys)]) {
        let Some(h) = key else { continue };
        let Some(code) = vk(h.key) else {
            log::warn!("hotkey {h}: that key can't be a hotkey on Windows");
            continue;
        };
        match unsafe { RegisterHotKey(Some(hwnd), id, modifiers(&h), code) } {
            Ok(()) => log::info!("hotkey {h} registered"),
            // Another app (or the shell) already has it.
            Err(e) => log::warn!("hotkey {h} is taken by another app: {e}"),
        }
    }
}

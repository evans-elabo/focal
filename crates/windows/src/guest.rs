//! Guest Lock's Windows parts (ADR-038), as spike S12 found they work
//! (`spikes/guest-lock-windows/RESULT.md`). The blur itself is the
//! ordinary overlay, kept under the locked window and taking clicks during
//! a lock (`overlay::set_locked`); this module has the rest:
//! - **taskbar catchers**: a clear window over each taskbar, so it shows
//!   but can't be used, and a click on it asks for the owner;
//! - **bringing the locked window back**, from the background;
//! - **closing Task View**, which the shell won't give the foreground back from;
//! - which windows a lock leaves alone (Windows' own prompts);
//! - the session notices that tell Focal the owner signed back in.

use std::cell::{Cell, RefCell};

use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{CombineRgn, CreateRectRgn, DeleteObject, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow, RGN_DIFF, SetWindowRgn};
use windows::Win32::System::RemoteDesktop::{NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification};
use windows::Win32::UI::Input::KeyboardAndMouse::{INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, Result, w};

use crate::displays::Screen;
use crate::windowlist;

const CLASS: PCWSTR = w!("FocalLockCatcher");

/// Posted to the main window when a catcher or the lock's blur is clicked.
pub const WM_LOCK_CLICK: u32 = WM_APP + 40;

/// Marks the keys Focal sends itself, so its own keyboard filter passes them.
pub const OURS: usize = 0x466F_6361;

/// A key that does nothing (VK 0xE8 is unassigned). Sending it before
/// `SetForegroundWindow` lets a background app bring a window forward
/// (S12: without it, `SetForegroundWindow` returned true and nothing
/// happened, 15 times).
const NOTHING: VIRTUAL_KEY = VIRTUAL_KEY(0xE8);

/// Processes a lock leaves alone when they come forward: Windows' own
/// prompts and screens.
const SYSTEM: [&str; 5] = ["CredentialUIBroker.exe", "LockApp.exe", "LogonUI.exe", "consent.exe", "ShellExperienceHost.exe"];

thread_local! {
    static MAIN: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) };
    static CATCHERS: RefCell<Vec<HWND>> = const { RefCell::new(Vec::new()) };
    static INSTANCE: Cell<HINSTANCE> = const { Cell::new(HINSTANCE(std::ptr::null_mut())) };
}

/// Register the catchers' class and the session notices (on the main thread).
pub fn init(instance: HINSTANCE, main: HWND) -> Result<()> {
    MAIN.set(main);
    INSTANCE.set(instance);
    let wc = WNDCLASSW {
        lpfnWndProc: Some(catcher_proc),
        hInstance: instance,
        lpszClassName: CLASS,
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW)? },
        ..Default::default()
    };
    if unsafe { RegisterClassW(&wc) } == 0 {
        return Err(windows::core::Error::from_thread());
    }
    // Sign-in after Win+L (or after the helper locked the PC) ends a lock.
    unsafe { WTSRegisterSessionNotification(main, NOTIFY_FOR_THIS_SESSION)? };
    Ok(())
}

/// A click on the lock: anywhere but the locked windows.
pub fn clicked() {
    unsafe {
        let _ = PostMessageW(Some(MAIN.get()), WM_LOCK_CLICK, WPARAM(0), LPARAM(0));
    }
}

unsafe extern "system" fn catcher_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTCLIENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN => {
            clicked();
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Put a catcher over each display's taskbar (the display less its work
/// area). The taskbar shows through it, clear, and can't be used. Called
/// when a lock starts and when the displays change.
pub fn cover_taskbars(screens: &[Screen]) {
    take_down_taskbars();
    let instance = INSTANCE.get();
    let mut made = Vec::new();
    for s in screens.iter().filter(|s| s.work != s.rect) {
        let r = s.rect;
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        let ex = WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_LAYERED;
        let Ok(hwnd) = (unsafe { CreateWindowExW(ex, CLASS, w!("Focal lock"), WS_POPUP, r.left, r.top, w, h, None, None, Some(instance), None) }) else {
            log::warn!("guest lock: the taskbar catcher could not be made; the taskbar stays usable");
            continue;
        };
        unsafe {
            // Alpha 1, not 0: a fully clear layered window isn't hit-tested (S12).
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 1, LWA_ALPHA);
            let at = |q: RECT| CreateRectRgn(q.left - r.left, q.top - r.top, q.right - r.left, q.bottom - r.top);
            let bar = at(r);
            let work = at(s.work);
            CombineRgn(Some(bar), Some(bar), Some(work), RGN_DIFF);
            let _ = DeleteObject(work.into());
            // The window owns the region from here on.
            SetWindowRgn(hwnd, Some(bar), false);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        made.push(hwnd);
    }
    CATCHERS.with_borrow_mut(|c| *c = made);
}

pub fn take_down_taskbars() {
    for hwnd in CATCHERS.with_borrow_mut(std::mem::take) {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}

pub fn catchers() -> Vec<HWND> {
    CATCHERS.with_borrow(Clone::clone)
}

/// The taskbar comes above the catchers now and then (S12, during
/// swipes): put them back on top when it has.
pub fn keep_above_taskbar() {
    for c in catchers() {
        let mut w = c;
        for _ in 0..64 {
            w = match unsafe { GetWindow(w, GW_HWNDPREV) } {
                Ok(p) if !p.is_invalid() => p,
                _ => break,
            };
            if matches!(windowlist::class_name(w).as_str(), "Shell_TrayWnd" | "Shell_SecondaryTrayWnd") {
                unsafe {
                    let _ = SetWindowPos(c, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                }
                break;
            }
        }
    }
}

fn key(vk: VIRTUAL_KEY, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) }, time: 0, dwExtraInfo: OURS },
        },
    }
}

fn tap(vk: VIRTUAL_KEY) {
    let keys = [key(vk, false), key(vk, true)];
    unsafe { SendInput(&keys, size_of::<INPUT>() as i32) };
}

/// Bring `window` forward, restoring it if minimised. Bringing it forward
/// also takes Windows back to its desktop when the guest went to another.
/// From the background, Windows allows it only after input from us.
pub fn bring_back(window: HWND) -> bool {
    unsafe {
        if !IsWindow(Some(window)).as_bool() {
            return false;
        }
        if IsIconic(window).as_bool() {
            let _ = ShowWindowAsync(window, SW_RESTORE);
        }
        tap(NOTHING);
        SetForegroundWindow(window).as_bool()
    }
}

/// Minimise another app's window that came forward. False when Windows
/// refuses (an elevated window: UIPI).
pub fn send_away(window: HWND) -> bool {
    if windowlist::elevated(window) {
        return false;
    }
    unsafe { ShowWindowAsync(window, SW_MINIMIZE).as_bool() }
}

/// Show a window the lock minimised again, when the lock ends.
pub fn restore(window: HWND) {
    unsafe {
        if IsWindow(Some(window)).as_bool() && IsIconic(window).as_bool() {
            let _ = ShowWindowAsync(window, SW_RESTORE);
        }
    }
}

/// Task View: the shell's Xaml host over (nearly) all of a display's work
/// area. Start, search and the notification centre use the same class,
/// smaller.
pub fn is_task_view(window: HWND) -> bool {
    if !windowlist::class_name(window).starts_with("XamlExplorerHostIslandWindow") {
        return false;
    }
    let f = windowlist::frame(window);
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    if !unsafe { GetMonitorInfoW(MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST), &mut info) }.as_bool() {
        return false;
    }
    let area = |r: RECT| i64::from(r.right - r.left) * i64::from(r.bottom - r.top);
    area(f) * 10 >= area(info.rcWork) * 9
}

/// Close Task View as a person would. The shell refuses to hand the
/// foreground back while it is open (S12, C3), but Esc goes to it.
pub fn close_task_view() {
    tap(VK_ESCAPE);
}

/// Windows' own prompts and screens: a lock never sends them away.
pub fn system_window(window: HWND) -> bool {
    windowlist::exe_name(windowlist::pid_of(window)).is_some_and(|n| SYSTEM.iter().any(|s| n.eq_ignore_ascii_case(s)))
}

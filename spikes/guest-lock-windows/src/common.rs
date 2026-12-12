//! What every mode uses: the log, and facts about other windows.

use std::sync::OnceLock;
use std::time::Instant;

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::Threading::{
    OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, PWSTR};

static START: OnceLock<Instant> = OnceLock::new();

pub fn init() {
    START.get_or_init(Instant::now);
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

/// Seconds since start.
pub fn t() -> f64 {
    START.get_or_init(Instant::now).elapsed().as_secs_f64()
}

#[macro_export]
macro_rules! log {
    ($($a:tt)*) => { println!("{:8.3} {}", $crate::common::t(), format!($($a)*)) };
}

pub fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

pub fn pid_of(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

pub fn exe_of(pid: u32) -> String {
    let Ok(process) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else {
        return "?".into();
    };
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) };
    unsafe {
        let _ = CloseHandle(process);
    }
    match ok {
        Ok(()) => {
            let path = String::from_utf16_lossy(&buf[..len as usize]);
            path.rsplit('\\').next().unwrap_or(&path).to_string()
        }
        Err(_) => "?".into(),
    }
}

/// Whether the process runs elevated. None when it can't be asked.
pub fn elevated(pid: u32) -> Option<bool> {
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut token = HANDLE::default();
    let mut out = TOKEN_ELEVATION::default();
    let mut len = 0u32;
    let ok = unsafe {
        OpenProcessToken(process, TOKEN_QUERY, &mut token).is_ok()
            && GetTokenInformation(token, TokenElevation, Some(&mut out as *mut _ as *mut _), size_of::<TOKEN_ELEVATION>() as u32, &mut len)
                .is_ok()
    };
    unsafe {
        if !token.is_invalid() {
            let _ = CloseHandle(token);
        }
        let _ = CloseHandle(process);
    }
    ok.then_some(out.TokenIsElevated != 0)
}

pub fn topmost(hwnd: HWND) -> bool {
    unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0 }
}

/// "class, exe (pid)", with elevated and topmost when they apply.
pub fn describe(hwnd: HWND) -> String {
    if hwnd.is_invalid() {
        return "(none)".into();
    }
    let pid = pid_of(hwnd);
    let mut s = format!("{} / {} ({pid})", class_name(hwnd), exe_of(pid));
    match elevated(pid) {
        Some(true) => s.push_str(" ELEVATED"),
        None => s.push_str(" (can't open)"),
        _ => {}
    }
    if topmost(hwnd) {
        s.push_str(" topmost");
    }
    s
}

/// Shell surfaces: the taskbar, Start, search, Task View, Alt+Tab, flyouts
/// (the list S5 settled on, matched by prefix for the `_WASDK` variants).
pub fn shell(class: &str) -> bool {
    class.starts_with("XamlExplorerHostIslandWindow")
        || matches!(
            class,
            "Shell_TrayWnd"
                | "Shell_SecondaryTrayWnd"
                | "Windows.UI.Core.CoreWindow"
                | "MultitaskingViewFrame"
                | "ForegroundStaging"
                | "TaskListThumbnailWnd"
                | "NotifyIconOverflowWindow"
                | "TopLevelWindowForOverflowXamlIsland"
                | "Xaml_WindowedPopupClass"
                | "VirtualDesktopHotkeySwitcher"
                | "VirtualDesktopGestureSwitcher"
                | "ApplicationManager_DesktopShellWindow"
                | "Progman"
                | "WorkerW"
        )
}

/// The window's visible frame (without the invisible resize borders).
pub fn frame(hwnd: HWND) -> RECT {
    let mut r = RECT::default();
    let ok = unsafe { DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut _ as *mut _, size_of::<RECT>() as u32) }.is_ok();
    if !ok {
        let _ = unsafe { GetWindowRect(hwnd, &mut r) };
    }
    r
}

pub fn cloaked(hwnd: HWND) -> bool {
    let mut c = 0u32;
    unsafe { DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut c as *mut _ as *mut _, size_of::<u32>() as u32) }.is_ok() && c != 0
}

/// Visible, not cloaked, not minimised, with some size.
pub fn showing(hwnd: HWND) -> bool {
    let f = frame(hwnd);
    let shown = unsafe { IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() };
    shown && !cloaked(hwnd) && f.right > f.left && f.bottom > f.top
}

pub fn monitors() -> Vec<RECT> {
    displays().into_iter().map(|(m, _)| m).collect()
}

/// Each display: its whole rectangle and its work area (less the taskbar).
pub fn displays() -> Vec<(RECT, RECT)> {
    unsafe extern "system" fn each(m: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        let list = unsafe { &mut *(data.0 as *mut Vec<(RECT, RECT)>) };
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if unsafe { GetMonitorInfoW(m, &mut info) }.as_bool() {
            list.push((info.rcMonitor, info.rcWork));
        }
        TRUE
    }
    let mut list: Vec<(RECT, RECT)> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(each), LPARAM(&mut list as *mut _ as isize));
    }
    list
}

pub fn intersect(a: RECT, b: RECT) -> Option<RECT> {
    let r = RECT { left: a.left.max(b.left), top: a.top.max(b.top), right: a.right.min(b.right), bottom: a.bottom.min(b.bottom) };
    (r.right > r.left && r.bottom > r.top).then_some(r)
}

pub fn rect(r: RECT) -> String {
    format!("{}×{} at ({}, {})", r.right - r.left, r.bottom - r.top, r.left, r.top)
}

/// Top-level windows front to back (all of them, visible or not).
pub fn z_order() -> Vec<HWND> {
    let mut out = Vec::new();
    let Ok(mut w) = (unsafe { GetTopWindow(None) }) else { return out };
    while !w.is_invalid() && out.len() < 5000 {
        out.push(w);
        w = match unsafe { GetWindow(w, GW_HWNDNEXT) } {
            Ok(next) => next,
            Err(_) => break,
        };
    }
    out
}

/// `layers`: what is on screen, front to back, so shell surfaces (Start,
/// notifications, Task View) can be seen against normal topmost windows.
pub fn layers(delay: u64) {
    if delay > 0 {
        log!("listing in {delay} s: open what you want listed (Start, the notification centre…)");
        std::thread::sleep(std::time::Duration::from_secs(delay));
    }
    log!("foreground: {}", describe(unsafe { GetForegroundWindow() }));
    let mut shown = 0;
    for w in z_order() {
        if !showing(w) {
            continue;
        }
        log!("  {} {}", describe(w), rect(frame(w)));
        shown += 1;
        if shown >= 40 {
            break;
        }
    }
}

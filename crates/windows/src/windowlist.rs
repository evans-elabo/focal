//! What is on screen: app windows front to back, and the app in front.
//! The rules come from spike S5 (`spikes/windows-backdrop/RESULT.md`).

use focal_core::{App, Window};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::UI::Shell::{SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGetFileInfoW};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::Threading::{OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::PWSTR;

use crate::displays::to_rect;

/// What a foreground window is, for placing the overlay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The bare desktop (wallpaper and icons).
    Desktop,
    /// Taskbar, Start, search, Alt-Tab, Task View, flyouts, desktop
    /// switching: keep the previous target. Ordering below a topmost shell
    /// window would make the overlay topmost and cover every app.
    Shell,
    Normal,
}

pub fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

pub fn kind(hwnd: HWND) -> Kind {
    let class = class_name(hwnd);
    // Variants carry suffixes, e.g. `XamlExplorerHostIslandWindow_WASDK`.
    if class.starts_with("XamlExplorerHostIslandWindow") {
        return Kind::Shell;
    }
    match class.as_str() {
        "Progman" | "WorkerW" => Kind::Desktop,
        "Shell_TrayWnd"
        | "Shell_SecondaryTrayWnd"
        | "Windows.UI.Core.CoreWindow"
        | "MultitaskingViewFrame"
        | "ForegroundStaging"
        | "TaskListThumbnailWnd"
        | "NotifyIconOverflowWindow"
        | "TopLevelWindowForOverflowXamlIsland"
        | "Xaml_WindowedPopupClass"
        | "#32768"
        | "VirtualDesktopHotkeySwitcher"
        | "VirtualDesktopGestureSwitcher"
        | "ApplicationManager_DesktopShellWindow" => Kind::Shell,
        _ => Kind::Normal,
    }
}

/// The window's visible frame, without the invisible resize borders.
pub fn frame(hwnd: HWND) -> RECT {
    let mut r = RECT::default();
    let ok = unsafe { DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut _ as *mut _, size_of::<RECT>() as u32) }.is_ok();
    if !ok {
        let _ = unsafe { GetWindowRect(hwnd, &mut r) };
    }
    r
}

/// Hidden by DWM though "visible": on another virtual desktop, or a
/// suspended Store app.
pub fn cloaked(hwnd: HWND) -> bool {
    let mut c = 0u32;
    unsafe { DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut c as *mut _ as *mut _, size_of::<u32>() as u32) }.is_ok() && c != 0
}

/// A window the user sees as an app window: visible, not minimised, not
/// cloaked, not a tool or always-on-top window, not the shell.
fn app_window(w: HWND) -> bool {
    unsafe {
        if !IsWindowVisible(w).as_bool() || IsIconic(w).as_bool() || cloaked(w) {
            return false;
        }
        let ex = GetWindowLongW(w, GWL_EXSTYLE) as u32;
        if ex & (WS_EX_TOOLWINDOW.0 | WS_EX_TOPMOST.0 | WS_EX_NOACTIVATE.0) != 0 {
            return false;
        }
    }
    let f = frame(w);
    kind(w) == Kind::Normal && f.right > f.left && f.bottom > f.top
}

pub fn pid_of(hwnd: HWND) -> i32 {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid as i32
}

/// Every app window, front to back, ours (`skip`) left out.
pub fn app_windows(skip: &[HWND]) -> Vec<Window> {
    let mut out = Vec::new();
    let Ok(mut w) = (unsafe { GetTopWindow(None) }) else { return out };
    for _ in 0..4096 {
        if w.is_invalid() {
            break;
        }
        if !skip.contains(&w) && app_window(w) {
            out.push(Window { id: w.0 as u64, pid: pid_of(w), frame: to_rect(frame(w)) });
        }
        w = match unsafe { GetWindow(w, GW_HWNDNEXT) } {
            Ok(n) => n,
            Err(_) => break,
        };
    }
    out
}

/// The foreground window, when it is always on top and covers a whole
/// monitor: a full-screen game, video player or slideshow (many set
/// `WS_EX_TOPMOST`). `app_windows` leaves topmost windows out, as they are
/// above the overlay anyway; this one goes in front of the list, so the
/// plan sees an app filling that display and hides its blur instead of
/// drawing it unseen. Other displays keep theirs.
pub fn full_screen_topmost(fg: HWND, monitors: &[RECT]) -> Option<Window> {
    unsafe {
        if !IsWindowVisible(fg).as_bool() || IsIconic(fg).as_bool() || cloaked(fg) {
            return None;
        }
        if GetWindowLongW(fg, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 == 0 {
            return None;
        }
    }
    if kind(fg) != Kind::Normal {
        return None;
    }
    let f = frame(fg);
    let covers = |m: &RECT| f.left <= m.left && f.top <= m.top && f.right >= m.right && f.bottom >= m.bottom;
    monitors.iter().any(covers).then(|| Window { id: fg.0 as u64, pid: pid_of(fg), frame: to_rect(f) })
}

/// The program's full path (`C:\\…\\chrome.exe`).
pub fn exe_path(pid: i32) -> Option<String> {
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid as u32) }.ok()?;
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) };
    unsafe {
        let _ = CloseHandle(process);
    }
    ok.ok()?;
    Some(String::from_utf16_lossy(&buf[..len as usize]))
}

/// The program's file name (`chrome.exe`): the app ID on Windows.
pub fn exe_name(pid: i32) -> Option<String> {
    exe_path(pid)?.rsplit('\\').next().map(str::to_string)
}

/// What to call an app in the app strip: the program's description
/// ("Google Chrome"), as Task Manager shows it. Store apps all run in the
/// Application Frame Host, so for those it is the window's title
/// ("Settings"). Failing both, the program's name without `.exe`.
pub fn display_name(pid: i32, window: HWND) -> String {
    if hosts_store_apps(pid) {
        // The app inside the frame, by its own program, else the title.
        let named = hosted_app(window).and_then(exe_path).and_then(|p| file_description(&p));
        return named.or_else(|| window_title(window)).unwrap_or_else(|| "App".into());
    }
    let path = exe_path(pid);
    let file = path.as_deref().and_then(|p| p.rsplit('\\').next()).unwrap_or_default().to_ascii_lowercase();
    let stem = || app(pid).name.unwrap_or_else(|| "App".into());
    match file.as_str() {
        // Its description says "Windows Explorer"; its windows are File Explorer.
        "explorer.exe" => "File Explorer".into(),
        _ => path.as_deref().and_then(file_description).unwrap_or_else(stem),
    }
}

/// Whether `pid` is the Application Frame Host, which draws the frames of
/// every Store app (Settings, Calculator…). They all share its process, so
/// the strip shows them as one app, named after the one nearest the front.
pub fn hosts_store_apps(pid: i32) -> bool {
    exe_name(pid).is_some_and(|n| n.eq_ignore_ascii_case("ApplicationFrameHost.exe"))
}

/// The process of the Store app inside frame `window`: its content is a
/// child window of the app's own process.
fn hosted_app(window: HWND) -> Option<i32> {
    let frame_pid = pid_of(window);
    let mut child = unsafe { FindWindowExW(Some(window), None, windows::core::w!("Windows.UI.Core.CoreWindow"), None) }.ok()?;
    for _ in 0..8 {
        if child.is_invalid() {
            return None;
        }
        let pid = pid_of(child);
        if pid != frame_pid {
            return Some(pid);
        }
        child = unsafe { FindWindowExW(Some(window), Some(child), windows::core::w!("Windows.UI.Core.CoreWindow"), None) }.ok()?;
    }
    None
}

/// A window's title. No permission is needed on Windows.
fn window_title(window: HWND) -> Option<String> {
    let mut buf = [0u16; 256];
    let n = unsafe { GetWindowTextW(window, &mut buf) };
    let title = String::from_utf16_lossy(&buf[..n.max(0) as usize]).trim().to_string();
    (!title.is_empty()).then_some(title)
}

/// The FileDescription in a program's version resource.
fn file_description(path: &str) -> Option<String> {
    use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
    let path = windows::core::HSTRING::from(path);
    let size = unsafe { GetFileVersionInfoSizeW(&path, None) };
    if size == 0 {
        return None;
    }
    let mut data = vec![0u8; size as usize];
    unsafe { GetFileVersionInfoW(&path, None, size, data.as_mut_ptr().cast()) }.ok()?;
    let query = |key: &str| -> Option<&[u8]> {
        let mut ptr = std::ptr::null_mut();
        let mut len = 0u32;
        let key = windows::core::HSTRING::from(key);
        unsafe { VerQueryValueW(data.as_ptr().cast(), &key, &mut ptr, &mut len) }.as_bool().then_some(())?;
        (!ptr.is_null() && len > 0).then(|| unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), len as usize) })
    };
    // The language and code page the resource lists first, then the two
    // US English blocks most programs use, in case the list doesn't match.
    let listed = query("\\VarFileInfo\\Translation").and_then(|t| {
        Some(format!("{:04x}{:04x}", u16::from_le_bytes([*t.first()?, *t.get(1)?]), u16::from_le_bytes([*t.get(2)?, *t.get(3)?])))
    });
    let bytes = listed
        .into_iter()
        .chain(["040904b0".to_string(), "040904e4".to_string()])
        .find_map(|block| query(&format!("\\StringFileInfo\\{block}\\FileDescription")))?;
    // UTF-16, `len` in characters with the terminator: read up to it.
    let words: Vec<u16> = unsafe { std::slice::from_raw_parts(bytes.as_ptr().cast::<u16>(), bytes.len()) }.iter().copied().take_while(|c| *c != 0).collect();
    let name = String::from_utf16_lossy(&words).trim().to_string();
    (!name.is_empty()).then_some(name)
}

/// An icon for `window`'s app, as Alt-Tab picks it: the window's own, its
/// class's, or else its program's. `owned`: the caller must destroy it.
pub fn icon(window: HWND, pid: i32) -> Option<(HICON, bool)> {
    unsafe {
        let mut result = 0usize;
        // A hung app must not hang Focal: give up after 50 ms.
        let sent = SendMessageTimeoutW(window, WM_GETICON, WPARAM(ICON_BIG as usize), LPARAM(0), SMTO_ABORTIFHUNG | SMTO_BLOCK, 50, Some(&mut result));
        if sent.0 != 0 && result != 0 {
            return Some((HICON(result as *mut _), false));
        }
        let class = GetClassLongPtrW(window, GCLP_HICON);
        if class != 0 {
            return Some((HICON(class as *mut _), false));
        }
    }
    // A Store app's frame: the icon of the app inside it.
    let owner = if hosts_store_apps(pid) { hosted_app(window).unwrap_or(pid) } else { pid };
    let path = windows::core::HSTRING::from(exe_path(owner)?);
    let mut info = SHFILEINFOW::default();
    let found = unsafe {
        SHGetFileInfoW(&path, windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES(0), Some(&mut info), size_of::<SHFILEINFOW>() as u32, SHGFI_ICON | SHGFI_LARGEICON)
    };
    (found != 0 && !info.hIcon.is_invalid()).then_some((info.hIcon, true))
}

/// The app of process `pid`, named after its program (`chrome`).
pub fn app(pid: i32) -> App {
    let id = exe_name(pid);
    let name = id.as_deref().map(|n| n.strip_suffix(".exe").or_else(|| n.strip_suffix(".EXE")).unwrap_or(n).to_string());
    App { pid, id, name }
}

/// Whether `hwnd`'s process runs elevated. Focal can't order its overlay
/// below such a window (UIPI), so the blur pauses while one is in front.
pub fn elevated(hwnd: HWND) -> bool {
    let Ok(process) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid_of(hwnd) as u32) }) else { return false };
    let mut token = HANDLE::default();
    let mut out = TOKEN_ELEVATION::default();
    let mut len = 0u32;
    let ok = unsafe {
        OpenProcessToken(process, TOKEN_QUERY, &mut token).is_ok()
            && GetTokenInformation(token, TokenElevation, Some(&mut out as *mut _ as *mut _), size_of::<TOKEN_ELEVATION>() as u32, &mut len).is_ok()
    };
    unsafe {
        if !token.is_invalid() {
            let _ = CloseHandle(token);
        }
        let _ = CloseHandle(process);
    }
    ok && out.TokenIsElevated != 0
}

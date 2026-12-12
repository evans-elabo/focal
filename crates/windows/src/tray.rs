//! The notification-area (tray) icon and its menu: the Windows form of the
//! macOS menu-bar item (ADR-018). Left click toggles the blur or opens the
//! menu, per `general.menu_bar_click`; right click always opens the menu.

use focal_core::Status;
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits, HGDIOBJ, ReleaseDC, SetDIBits,
};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetSystemMetricsForDpi};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIIF_NONE, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION, NOTIFYICON_VERSION_4,
    NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, w};

/// The message the icon sends to the main window.
pub const WM_TRAY: u32 = WM_APP + 1;
const ICON_ID: u32 = 1;

/// Menu item IDs.
pub const ID_TOGGLE: u32 = 10;
pub const ID_IGNORE: u32 = 11;
pub const ID_LOGIN: u32 = 12;
pub const ID_SETTINGS: u32 = 13;
pub const ID_UPDATES: u32 = 14;
pub const ID_QUIT: u32 = 15;
pub const ID_PIN: u32 = 16;
pub const ID_UNPIN_ALL: u32 = 17;
pub const ID_LOCK: u32 = 18;

/// The macOS menu-bar glyphs (36 px, black on transparent).
const GLYPHS: [&[u8]; 3] = [
    include_bytes!("../../macos/assets/menubar-on.png"),
    include_bytes!("../../macos/assets/menubar-off.png"),
    include_bytes!("../../macos/assets/menubar-paused.png"),
];

/// Which glyph: on, off, paused.
pub fn glyph(status: &Status) -> usize {
    match (status.enabled, status.suspended.is_empty() && status.bypass.is_none()) {
        (false, _) => 1,
        (true, true) => 0,
        (true, false) => 2,
    }
}

/// Whether the taskbar is light (then the glyphs stay black).
fn light_taskbar() -> bool {
    let mut value = 0u32;
    let mut size = size_of::<u32>() as u32;
    let ok = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut _ as *mut _),
            Some(&mut size),
        )
    };
    ok.is_ok() && value == 1
}

/// An icon from a PNG, scaled to the tray's size, white on a dark taskbar,
/// and with a dot at its top right when `dot` (an update is waiting).
fn icon(png: &[u8], white: bool, dot: bool) -> Option<HICON> {
    let dpi = unsafe { GetDpiForSystem() };
    let size = unsafe { GetSystemMetricsForDpi(SM_CXSMICON, dpi) };
    let icon = unsafe { CreateIconFromResourceEx(png, true, 0x0003_0000, size, size, LR_DEFAULTCOLOR) }.ok()?;
    if !white && !dot {
        return Some(icon);
    }
    // Recolour (every pixel white, keeping its alpha) and draw the dot.
    let mut info = ICONINFO::default();
    unsafe { GetIconInfo(icon, &mut info) }.ok()?;
    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size,
            biHeight: -size,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut pixels = vec![0u8; (size * size * 4) as usize];
    let white_icon = unsafe {
        let dc = GetDC(None);
        let read = GetDIBits(dc, info.hbmColor, 0, size as u32, Some(pixels.as_mut_ptr().cast()), &mut bmi, DIB_RGB_COLORS);
        if read > 0 {
            let ink = if white { 255 } else { 0 };
            if white {
                for px in pixels.as_chunks_mut::<4>().0 {
                    px[0] = 255;
                    px[1] = 255;
                    px[2] = 255;
                }
            }
            if dot {
                // A dot of 40% of the icon in its top-right corner, with a
                // clear ring round it so it stands apart from the glyph.
                let s = size as f64;
                let r = s * 0.2;
                let (cx, cy) = (s - r, r);
                for (i, px) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    let (x, y) = ((i % size as usize) as f64 + 0.5, (i / size as usize) as f64 + 0.5);
                    let d = ((x - cx).powi(2) + (y - cy).powi(2)).sqrt();
                    if d <= r {
                        *px = [ink, ink, ink, 255];
                    } else if d <= r + s * 0.08 {
                        *px = [0, 0, 0, 0];
                    }
                }
            }
            SetDIBits(Some(dc), info.hbmColor, 0, size as u32, pixels.as_ptr().cast(), &bmi, DIB_RGB_COLORS);
        }
        ReleaseDC(None, dc);
        let made = (read > 0).then(|| CreateIconIndirect(&info).ok()).flatten();
        let _ = DeleteObject(HGDIOBJ(info.hbmColor.0));
        let _ = DeleteObject(HGDIOBJ(info.hbmMask.0));
        made
    };
    match white_icon {
        Some(w) => {
            unsafe {
                let _ = DestroyIcon(icon);
            }
            Some(w)
        }
        None => Some(icon),
    }
}

fn copy_into(dst: &mut [u16], text: &str) {
    let wide: Vec<u16> = text.encode_utf16().take(dst.len() - 1).collect();
    dst[..wide.len()].copy_from_slice(&wide);
    dst[wide.len()] = 0;
}

pub struct Tray {
    hwnd: HWND,
    icons: Vec<HICON>,
    shown: Option<(usize, String)>,
    added: bool,
}

impl Tray {
    pub fn new(hwnd: HWND) -> Self {
        let mut tray = Self { hwnd, icons: Vec::new(), shown: None, added: false };
        tray.load_icons();
        tray
    }

    fn load_icons(&mut self) {
        for i in self.icons.drain(..) {
            unsafe {
                let _ = DestroyIcon(i);
            }
        }
        let white = !light_taskbar();
        // The glyphs, then the same with the update dot.
        self.icons = [false, true].iter().flat_map(|&dot| GLYPHS.iter().filter_map(move |png| icon(png, white, dot))).collect();
        if self.icons.len() != 2 * GLYPHS.len() {
            log::warn!("tray icons could not be loaded");
        }
    }

    fn data(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: self.hwnd, uID: ICON_ID, ..Default::default() }
    }

    /// Show `glyph` with `tip`, adding the icon if it isn't there yet;
    /// with the update dot when `dot`.
    pub fn update(&mut self, glyph: usize, dot: bool, tip: &str) {
        let glyph = if dot { glyph + GLYPHS.len() } else { glyph };
        if self.added && self.shown.as_ref().is_some_and(|(g, t)| *g == glyph && t == tip) {
            return;
        }
        let mut nid = self.data();
        nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP;
        nid.uCallbackMessage = WM_TRAY;
        nid.hIcon = self.icons.get(glyph).copied().unwrap_or_default();
        copy_into(&mut nid.szTip, tip);
        unsafe {
            if self.added {
                let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
            } else if Shell_NotifyIconW(NIM_ADD, &nid).as_bool()
                // Windows also announces a new taskbar when the old one is
                // still there, with our icon on it: then adding fails, and
                // the icon only needs updating.
                || Shell_NotifyIconW(NIM_MODIFY, &nid).as_bool()
            {
                nid.Anonymous.uVersion = NOTIFYICON_VERSION_4;
                let _ = Shell_NotifyIconW(NIM_SETVERSION, &nid);
                self.added = true;
            } else {
                log::warn!("could not add the tray icon");
            }
        }
        self.shown = Some((glyph, tip.to_string()));
    }

    /// A short notification from the icon (Guest Lock's "Locked" and
    /// "Unlocked"). Windows decides how long it shows, and may leave it in
    /// the notification centre.
    pub fn notify(&self, title: &str, text: &str) {
        if !self.added {
            return;
        }
        let mut nid = self.data();
        nid.uFlags = NIF_INFO;
        nid.dwInfoFlags = NIIF_NONE;
        copy_into(&mut nid.szInfoTitle, title);
        copy_into(&mut nid.szInfo, text);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    /// Explorer restarted (the taskbar is new), or the theme changed: add
    /// the icon again, with glyphs for the taskbar's colour.
    pub fn recreate(&mut self) {
        self.added = false;
        self.load_icons();
        if let Some((g, t)) = self.shown.take() {
            // `g` already counts the dot.
            self.update(g, false, &t);
        }
    }

    /// The taskbar may have changed colour: reload the glyphs and show
    /// the current one again.
    pub fn refresh(&mut self) {
        self.load_icons();
        if let Some((g, t)) = self.shown.take() {
            // `g` already counts the dot.
            self.update(g, false, &t);
        }
    }

    pub fn remove(&mut self) {
        if self.added {
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &self.data());
            }
            self.added = false;
        }
    }
}

/// One item of the tray menu.
pub enum Item {
    Text(String),
    Action { id: u32, label: String, enabled: bool, checked: bool },
    Separator,
}

/// Show `items` at the pointer and return the chosen item's ID. Call it
/// without holding the controller: the menu runs a message loop.
pub fn pop_menu(hwnd: HWND, items: &[Item]) -> Option<u32> {
    unsafe {
        let menu = CreatePopupMenu().ok()?;
        for item in items {
            let _ = match item {
                Item::Text(text) => AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, &HSTRING::from(text.as_str())),
                Item::Separator => AppendMenuW(menu, MF_SEPARATOR, 0, None),
                Item::Action { id, label, enabled, checked } => {
                    let mut flags = MF_STRING;
                    if !enabled {
                        flags |= MF_GRAYED;
                    }
                    if *checked {
                        flags |= MF_CHECKED;
                    }
                    AppendMenuW(menu, flags, *id as usize, &HSTRING::from(label.as_str()))
                }
            };
        }
        let mut at = POINT::default();
        let _ = GetCursorPos(&mut at);
        // The menu closes on a click elsewhere only if its window is in
        // front (a documented quirk of notification-area menus).
        let _ = SetForegroundWindow(hwnd);
        let chosen = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, at.x, at.y, None, hwnd, None);
        let _ = PostMessageW(Some(hwnd), WM_NULL, Default::default(), Default::default());
        let _ = DestroyMenu(menu);
        (chosen.0 != 0).then_some(chosen.0 as u32)
    }
}

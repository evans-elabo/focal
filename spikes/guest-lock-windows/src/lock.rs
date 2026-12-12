//! Q1, Q4, Q5 (and Q2, Q3, Q6 together): a whole lock, tried by hand.
//!
//! After `GL_DELAY` seconds the window in front is locked:
//! - **Barrier:** on each display, four topmost windows around the locked
//!   window (above, below, left, right; the gap is the hole), each showing
//!   the host backdrop under a dark tint, and each taking clicks (no
//!   `WS_EX_TRANSPARENT`). The taskbar is taken out of the hole, so a
//!   maximised locked window still has the taskbar covered. The tiles
//!   follow the locked window every 15 ms and are put back on top every
//!   100 ms when something else is above them; what was above is logged.
//! - **Filter** (`hook`), unless `GL_HOOK=0`.
//! - **Watchdog:** another app coming forward is minimised and the locked
//!   window asked forward; both results are logged.
//! - **Virtual desktops:** if the barrier isn't on the current desktop, it
//!   is rebuilt there (new windows go on the current desktop).
//! - **Unlock:** a click on the barrier asks Windows Hello; Verified ends
//!   the lock. Win+L and signing back in end it too.
//! - **Fail closed:** the helper locks the PC if this process dies.
//!
//! It ends by itself after `seconds`.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::time::Instant;

use windows::System::DispatcherQueueController;
use windows::UI::Color;
use windows::UI::Composition::Compositor;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DWMWA_USE_HOSTBACKDROPBRUSH, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    CombineRgn, CreateRectRgn, DeleteObject, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, MonitorFromWindow, RGN_DIFF,
    SetWindowRgn,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::RemoteDesktop::{NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification};
use windows::Win32::System::WinRT::Composition::ICompositorDesktopInterop;
use windows::Win32::System::WinRT::{CreateDispatcherQueueController, DQTAT_COM_STA, DQTYPE_THREAD_CURRENT, DispatcherQueueOptions};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Shell::{ITaskbarList2, IVirtualDesktopManager, TaskbarList, VirtualDesktopManager};
use windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Interface, w};
use windows_numerics::Vector2;

use crate::common::*;
use crate::failclosed::Helper;
use crate::{hello, hook, log};

const WM_HELLO: u32 = WM_APP + 1;
const WM_FRONT: u32 = WM_APP + 2;
const T_START: usize = 1;
const T_FRAME: usize = 2;
const T_CHECK: usize = 3;
const T_END: usize = 4;
const T_AFTER: usize = 5;

struct Tile {
    hwnd: HWND,
    /// Kept above everything (catchers, the old barrier); false for the
    /// blur of the `below` shape, which sits under the locked window.
    topmost: bool,
    /// The blur; None for a catcher (clear, only takes clicks).
    _target: Option<DesktopWindowTarget>,
}

#[derive(Default)]
struct Stats {
    clicks: u32,
    intruders: u32,
    rebuilt: u32,
    reasserted: u32,
    /// `below`: times the blur was put back under the locked window.
    reordered: u32,
}

struct Lock {
    main: HWND,
    instance: HINSTANCE,
    compositor: Compositor,
    tiles: Vec<Tile>,
    locked: HWND,
    locked_pid: u32,
    layout: Vec<RECT>,
    /// A blur window and a taskbar catcher per display (true), or four tiles.
    region: bool,
    /// The blur sits directly under the locked window, as Focal's blur sits
    /// under the window in front, with no hole (`GL_SHAPE=below`, the
    /// default); otherwise it is above everything with the hole cut out.
    below: bool,
    /// The blur couldn't go under the locked window (it is elevated).
    below_refused: bool,
    asking: Option<Instant>,
    hello: String,
    stats: Stats,
    /// What was seen above the barrier, over the hole, in front: logged once each.
    seen: HashSet<String>,
    desktops: Option<IVirtualDesktopManager>,
    taskbar: Option<ITaskbarList2>,
    follow: bool,
    hook_thread: Option<u32>,
    helper: Option<Helper>,
    event_hook: Option<HWINEVENTHOOK>,
    front: HWND,
    tries: u32,
    /// Checks in a row the locked window wasn't on the current desktop.
    away: u32,
    /// Windows' own lock is up (Win+L, or the fail-closed lock): its
    /// windows are not intruders, so stand back until sign-in.
    session_locked: bool,
    /// Hello places its prompt over the window that asks: this one, 1×1
    /// and invisible, at the centre of the locked window's display.
    owner: HWND,
}

thread_local! {
    static LOCK: RefCell<Option<Lock>> = const { RefCell::new(None) };
    static MAIN: Cell<isize> = const { Cell::new(0) };
}

/// Run `f` on the lock, unless it is already in use further up the stack
/// (a message sent to us while we work), which is then logged.
fn with(what: &str, f: impl FnOnce(&mut Lock)) {
    LOCK.with(|l| match l.try_borrow_mut() {
        Ok(mut l) => {
            if let Some(l) = l.as_mut() {
                f(l)
            }
        }
        Err(_) => log!("(re-entered while busy: {what})"),
    });
}

fn env_on(name: &str, default: bool) -> bool {
    std::env::var(name).map(|v| v != "0").unwrap_or(default)
}

pub fn run(seconds: u64) -> windows::core::Result<()> {
    let delay: u32 = std::env::var("GL_DELAY").ok().and_then(|v| v.parse().ok()).unwrap_or(15);
    hook::strategy_from_env();
    let options = DispatcherQueueOptions { dwSize: size_of::<DispatcherQueueOptions>() as u32, threadType: DQTYPE_THREAD_CURRENT, apartmentType: DQTAT_COM_STA };
    let _queue: DispatcherQueueController = unsafe { CreateDispatcherQueueController(options)? };
    let compositor = Compositor::new()?;
    let instance: HINSTANCE = unsafe { GetModuleHandleW(None)? }.into();

    let main_class = w!("S12Main");
    let tile_class = w!("S12Tile");
    unsafe {
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(main_proc), hInstance: instance, lpszClassName: main_class, ..Default::default() });
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(tile_proc),
            hInstance: instance,
            lpszClassName: tile_class,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        });
    }
    let main = unsafe { CreateWindowExW(WINDOW_EX_STYLE(0), main_class, w!("S12 main"), WS_POPUP, 0, 0, 0, 0, None, None, Some(instance), None)? };
    MAIN.set(main.0 as isize);
    match unsafe { WTSRegisterSessionNotification(main, NOTIFY_FOR_THIS_SESSION) } {
        Ok(()) => log!("session notices: on"),
        Err(e) => log!("session notices: FAILED {e}"),
    }
    let owner = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TOPMOST,
            main_class,
            w!("S12 Hello owner"),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(instance),
            None,
        )?
    };
    unsafe {
        SetLayeredWindowAttributes(owner, COLORREF(0), 0, LWA_ALPHA)?;
    }
    let hello = hello::availability();
    log!("Windows Hello: {hello}");
    let desktops: Option<IVirtualDesktopManager> = unsafe { CoCreateInstance(&VirtualDesktopManager, None, CLSCTX_ALL) }.ok();
    let taskbar = if env_on("GL_FULLSCREEN", false) {
        let t: Option<ITaskbarList2> = unsafe { CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER) }.ok();
        if let Some(t) = &t {
            log!("taskbar list: {:?}", unsafe { t.HrInit() });
        }
        t
    } else {
        None
    };
    LOCK.with(|l| {
        *l.borrow_mut() = Some(Lock {
            main,
            instance,
            compositor,
            tiles: Vec::new(),
            locked: HWND::default(),
            locked_pid: 0,
            layout: Vec::new(),
            region: std::env::var("GL_SHAPE").map(|v| v != "tiles").unwrap_or(true),
            below: std::env::var("GL_SHAPE").map(|v| v == "below").unwrap_or(true),
            below_refused: false,
            asking: None,
            hello,
            stats: Stats::default(),
            seen: HashSet::new(),
            desktops,
            taskbar,
            follow: env_on("GL_FOLLOW", true),
            hook_thread: None,
            helper: None,
            event_hook: None,
            front: HWND::default(),
            tries: 0,
            away: 0,
            session_locked: false,
            owner,
        })
    });
    unsafe {
        SetTimer(Some(main), T_START, delay * 1000, None);
        SetTimer(Some(main), T_END, (delay + seconds as u32) * 1000, None);
    }
    log!("locking to the window in front in {delay} s; the lock ends by itself {seconds} s after that");
    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            DispatchMessageW(&msg);
        }
    }
    log!("message loop ended; exiting");
    // Leave now: dropping the compositor after its dispatcher queue hung
    // the process in run A5 (it outlived the lock until killed).
    LOCK.with(|l| std::mem::forget(l.borrow_mut().take()));
    std::mem::forget(_queue);
    use std::io::Write;
    let _ = std::io::stdout().flush();
    std::process::exit(0)
}

impl Lock {
    fn start(&mut self) {
        let front = unsafe { GetForegroundWindow() };
        let class = class_name(front);
        if front.is_invalid() || shell(&class) || class == "S12Tile" {
            self.tries += 1;
            log!("nothing to lock in front ({}); trying again in 2 s", describe(front));
            unsafe { SetTimer(Some(self.main), T_START, 2000, None) };
            return;
        }
        unsafe {
            let _ = KillTimer(Some(self.main), T_START);
        }
        self.locked = front;
        self.locked_pid = pid_of(front);
        self.front = front;
        log!("LOCKED to {} {}", describe(front), rect(frame(front)));
        self.build();
        if env_on("GL_HOOK", true) {
            match hook::start() {
                Ok(id) => self.hook_thread = Some(id),
                Err(e) => log!("filter: FAILED {e}"),
            }
        } else {
            log!("filter off (Basic)");
        }
        let mode = std::env::var("GL_FAILCLOSED").unwrap_or_else(|_| "lock".into());
        if mode != "off" {
            match Helper::spawn(&mode) {
                Ok(h) => self.helper = Some(h),
                Err(e) => log!("helper: FAILED {e}"),
            }
        }
        let hook = unsafe { SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, None, Some(on_front), 0, 0, WINEVENT_OUTOFCONTEXT) };
        self.event_hook = (!hook.is_invalid()).then_some(hook);
        unsafe {
            SetTimer(Some(self.main), T_FRAME, 15, None);
            SetTimer(Some(self.main), T_CHECK, 100, None);
        }
    }

    /// Four tiles per display, made now (so on the current desktop).
    fn build(&mut self) {
        for t in self.tiles.drain(..) {
            unsafe {
                let _ = DestroyWindow(t.hwnd);
            }
        }
        self.layout.clear();
        log!(
            "barrier: {}",
            if self.below {
                "one blur window per display directly under the locked window (no hole); taskbar clear but caught"
            } else if self.region {
                "one window per display, hole cut out; taskbar clear but caught"
            } else {
                "four tiles per display"
            }
        );
        for _ in 0..monitors().len() {
            let made = if self.region { vec![self.tile(!self.below), self.catcher()] } else { (0..4).map(|_| self.tile(true)).collect() };
            for t in made {
                match t {
                    Ok(t) => self.tiles.push(t),
                    Err(e) => log!("tile: FAILED {e}"),
                }
            }
        }
        self.place();
    }

    fn tile(&self, topmost: bool) -> windows::core::Result<Tile> {
        let mut ex = WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP;
        if topmost {
            ex |= WS_EX_TOPMOST;
        }
        let hwnd = unsafe { CreateWindowExW(ex, w!("S12Tile"), w!("S12 barrier"), WS_POPUP, 0, 0, 1, 1, None, None, Some(self.instance), None)? };
        let on: i32 = 1;
        unsafe {
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_HOSTBACKDROPBRUSH, &on as *const i32 as *const _, 4);
        }
        let c = &self.compositor;
        let interop: ICompositorDesktopInterop = c.cast()?;
        let target = unsafe { interop.CreateDesktopWindowTarget(hwnd, false)? };
        let root = c.CreateSpriteVisual()?;
        root.SetRelativeSizeAdjustment(Vector2 { X: 1.0, Y: 1.0 })?;
        root.SetBrush(&c.CreateHostBackdropBrush()?)?;
        let tint = c.CreateSpriteVisual()?;
        tint.SetRelativeSizeAdjustment(Vector2 { X: 1.0, Y: 1.0 })?;
        tint.SetBrush(&c.CreateColorBrushWithColor(Color { A: 150, R: 28, G: 28, B: 32 })?)?;
        root.Children()?.InsertAtTop(&tint)?;
        target.SetRoot(&root)?;
        if let Some(t) = &self.taskbar {
            log!("mark full-screen: {:?}", unsafe { t.MarkFullscreenWindow(hwnd, true) });
        }
        Ok(Tile { hwnd, topmost, _target: Some(target) })
    }

    /// A clear window that only catches clicks: over the taskbar, so it
    /// shows but can't be used. Alpha 1 keeps it hit-testable.
    fn catcher(&self) -> windows::core::Result<Tile> {
        let ex = WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_LAYERED;
        let hwnd = unsafe { CreateWindowExW(ex, w!("S12Tile"), w!("S12 taskbar catcher"), WS_POPUP, 0, 0, 1, 1, None, None, Some(self.instance), None)? };
        unsafe { SetLayeredWindowAttributes(hwnd, COLORREF(0), 1, LWA_ALPHA)? };
        Ok(Tile { hwnd, topmost: true, _target: None })
    }

    /// The hole on `display`: the locked window's part of its work area
    /// (so never over the taskbar). None when the window doesn't show there.
    fn hole(&self, work: RECT) -> Option<RECT> {
        if !showing(self.locked) {
            return None;
        }
        intersect(frame(self.locked), work)
    }

    /// Put the barrier around the hole, if it moved.
    fn place(&mut self) {
        let mut layout = Vec::new();
        let shown = displays();
        for &(m, work) in &shown {
            let hole = self.hole(work);
            if self.region {
                // Under the locked window the blur needs no hole.
                let hole = if self.below { None } else { hole };
                layout.extend([m, work, hole.unwrap_or_default()]);
                continue;
            }
            match hole {
                None => layout.extend([m, RECT::default(), RECT::default(), RECT::default()]),
                Some(h) => layout.extend([
                    RECT { left: m.left, top: m.top, right: m.right, bottom: h.top },
                    RECT { left: m.left, top: h.bottom, right: m.right, bottom: m.bottom },
                    RECT { left: m.left, top: h.top, right: h.left, bottom: h.bottom },
                    RECT { left: h.right, top: h.top, right: m.right, bottom: h.bottom },
                ]),
            }
        }
        let want = shown.len() * if self.region { 2 } else { 4 };
        if want != self.tiles.len() {
            log!("displays changed: rebuilding");
            self.build();
            return;
        }
        if layout == self.layout {
            return;
        }
        if self.region {
            for i in 0..shown.len() {
                let (m, work, h) = (layout[3 * i], layout[3 * i + 1], layout[3 * i + 2]);
                if self.layout.len() == layout.len() && self.layout[3 * i..3 * i + 3] == layout[3 * i..3 * i + 3] {
                    continue;
                }
                let (w, ht) = (m.right - m.left, m.bottom - m.top);
                let at = |r: RECT| unsafe { CreateRectRgn(r.left - m.left, r.top - m.top, r.right - m.left, r.bottom - m.top) };
                unsafe {
                    if self.below {
                        // The whole display; its place in the order is
                        // `order`'s job, so leave the z-order alone here.
                        SetWindowRgn(self.tiles[2 * i].hwnd, None, true);
                        let _ = SetWindowPos(self.tiles[2 * i].hwnd, None, m.left, m.top, w, ht, SWP_NOACTIVATE | SWP_NOZORDER | SWP_SHOWWINDOW);
                    }
                }
                unsafe {
                    // The blur: the work area less the hole.
                    let blur = at(work);
                    if h.right > h.left {
                        let cut = at(h);
                        CombineRgn(Some(blur), Some(blur), Some(cut), RGN_DIFF);
                        let _ = DeleteObject(cut.into());
                    }
                    // The windows own the regions from here on.
                    if self.below {
                        let _ = DeleteObject(blur.into());
                    } else {
                        SetWindowRgn(self.tiles[2 * i].hwnd, Some(blur), true);
                        let _ = SetWindowPos(self.tiles[2 * i].hwnd, Some(HWND_TOPMOST), m.left, m.top, w, ht, SWP_NOACTIVATE | SWP_SHOWWINDOW);
                    }
                    // The catcher: the display less the work area (the taskbar).
                    let bar = at(m);
                    let inner = at(work);
                    CombineRgn(Some(bar), Some(bar), Some(inner), RGN_DIFF);
                    let _ = DeleteObject(inner.into());
                    let has_bar = work != m;
                    SetWindowRgn(self.tiles[2 * i + 1].hwnd, Some(bar), true);
                    let flags = SWP_NOACTIVATE | if has_bar { SWP_SHOWWINDOW } else { SWP_HIDEWINDOW };
                    let _ = SetWindowPos(self.tiles[2 * i + 1].hwnd, Some(HWND_TOPMOST), m.left, m.top, w, ht, flags);
                }
            }
            self.layout = layout;
            return;
        }
        unsafe {
            let Ok(mut dwp) = BeginDeferWindowPos(self.tiles.len() as i32) else { return };
            for (t, r) in self.tiles.iter().zip(&layout) {
                let empty = r.right <= r.left || r.bottom <= r.top;
                let flags = SWP_NOACTIVATE | if empty { SWP_HIDEWINDOW } else { SWP_SHOWWINDOW };
                match DeferWindowPos(dwp, t.hwnd, Some(HWND_TOPMOST), r.left, r.top, (r.right - r.left).max(1), (r.bottom - r.top).max(1), flags) {
                    Ok(next) => dwp = next,
                    Err(e) => {
                        log!("DeferWindowPos: {e}");
                        return;
                    }
                }
            }
            let _ = EndDeferWindowPos(dwp);
        }
        self.layout = layout;
    }

    /// `below`: keep the blur windows directly under the locked window,
    /// chained one under another, as Focal keeps its blur under the window
    /// in front. A window above the locked one is then whole and sharp (as
    /// it would be unlocked), and goes wholly under the blur when the
    /// locked window comes forward again. Costs one `GetWindow` per display
    /// when nothing moved.
    fn order(&mut self) {
        if !self.below || self.session_locked || self.below_refused {
            return;
        }
        let locked_shows = showing(self.locked);
        let mut after = self.locked;
        let blurs: Vec<HWND> = self.tiles.iter().filter(|t| !t.topmost).map(|t| t.hwnd).collect();
        for (i, b) in blurs.into_iter().enumerate() {
            let prev = shown_above(b);
            let target = if locked_shows || i > 0 {
                (prev != Some(after)).then_some(after)
            } else {
                // Nothing to sit under: on top of the ordinary windows.
                prev.filter(|&p| !topmost(p)).map(|_| HWND_TOP)
            };
            if let Some(t) = target {
                match unsafe { SetWindowPos(b, Some(t), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) } {
                    Ok(()) => self.stats.reordered += 1,
                    Err(e) if e.code() == E_ACCESSDENIED => {
                        // An elevated locked window: fall back to the hole.
                        log!("blur under the locked window refused (it runs as administrator): the hole shape is used instead");
                        self.below_refused = true;
                        self.below = false;
                        self.layout.clear();
                        self.build();
                        return;
                    }
                    Err(e) => log!("ordering the blur: {e}"),
                }
            }
            after = b;
        }
    }

    /// Bring the locked window forward (and so its desktop back). Windows
    /// refuses a background app unless it was sent the last input, so send
    /// a key that means nothing (0xE8, marked so the filter lets it pass).
    fn bring_back(&self) -> bool {
        hook::send(&[(VIRTUAL_KEY(0xE8), true), (VIRTUAL_KEY(0xE8), false)]);
        unsafe { SetForegroundWindow(self.locked) }.as_bool()
    }

    fn once(&mut self, key: String) -> bool {
        self.seen.insert(key)
    }

    fn ours(&self, w: HWND) -> bool {
        self.tiles.iter().any(|t| t.hwnd == w)
    }

    /// Every 100 ms: the desktop, what is above the barrier, what is over
    /// the hole, whether the locked window is still there.
    fn check(&mut self) {
        if self.session_locked {
            return;
        }
        // Moved to another desktop (a swipe, Win+Ctrl+arrows): bringing the
        // locked window forward makes Windows switch back to its desktop.
        if self.asking.is_none()
            && let Some(d) = &self.desktops
            && unsafe { IsWindow(Some(self.locked)) }.as_bool()
            && unsafe { d.IsWindowOnCurrentVirtualDesktop(self.locked) }.is_ok_and(|on| !on.as_bool())
        {
            self.away += 1;
            let back = self.bring_back();
            if self.away == 1 || self.away.is_multiple_of(10) {
                log!("DESKTOP LEFT ({} checks so far): the locked window isn't on this desktop; sent back: {}", self.away, ok(back));
            }
            return;
        }
        if self.away > 0 {
            log!("  back on the locked window's desktop after {} checks (~{} ms)", self.away, self.away * 100);
            self.away = 0;
        }
        let first = self.tiles.iter().find(|t| unsafe { IsWindowVisible(t.hwnd) }.as_bool()).map(|t| t.hwnd);
        if let (Some(d), Some(first)) = (&self.desktops, first)
            && unsafe { d.IsWindowOnCurrentVirtualDesktop(first) }.is_ok_and(|on| !on.as_bool())
        {
            let locked_here = unsafe { d.IsWindowOnCurrentVirtualDesktop(self.locked) }.is_ok_and(|on| on.as_bool());
            log!("VIRTUAL DESKTOP changed: the barrier isn't on this one (locked window here: {locked_here})");
            if self.follow {
                self.build();
                self.stats.rebuilt += 1;
                log!("  barrier rebuilt here");
            }
            return;
        }
        if !unsafe { IsWindow(Some(self.locked)) }.as_bool() && self.once("closed".into()) {
            log!("the locked window closed: everything is covered now");
        }

        // Above the barrier: everything in front of our first tile.
        let order = z_order();
        let mut above = Vec::new();
        for &w in &order {
            if self.ours(w) {
                break;
            }
            let f = frame(w);
            // Windows under 8 px (a 1×1 helper window) cover nothing.
            let tiny = f.right - f.left < 8 || f.bottom - f.top < 8;
            if showing(w) && !tiny && pid_of(w) != self.locked_pid && pid_of(w) != std::process::id() {
                above.push(w);
            }
        }
        for &w in &above {
            let what = format!("{} / {}", class_name(w), exe_of(pid_of(w)));
            if self.once(format!("above {what}")) {
                log!("above the barrier: {} {}{}", describe(w), rect(frame(w)), if self.asking.is_some() { " (while asking Hello)" } else { "" });
            }
        }
        // An elevated window can't be got above (UIPI): run C1 tried 685
        // times in vain against Task Manager set Always on top. Only try
        // when something above can be beaten.
        let beatable = above.iter().any(|&w| elevated(pid_of(w)) != Some(true));
        if beatable && self.asking.is_none() {
            for t in self.tiles.iter().filter(|t| t.topmost) {
                unsafe {
                    let _ = SetWindowPos(t.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                }
            }
            self.stats.reasserted += 1;
            let still: Vec<String> = z_order()
                .into_iter()
                .take_while(|w| !self.ours(*w))
                .filter(|&w| above.contains(&w) && showing(w))
                .map(|w| format!("{} / {}", class_name(w), exe_of(pid_of(w))))
                .collect();
            for s in still {
                if self.once(format!("still {s}")) {
                    log!("  STILL above after putting the barrier back on top: {s}");
                }
            }
        }

        // Over the hole: windows in front of the locked one that overlap it.
        if showing(self.locked) {
            let hole = frame(self.locked);
            let locked = self.locked;
            for &w in order.iter().take_while(|&&w| w != locked) {
                if self.ours(w) || !showing(w) || pid_of(w) == std::process::id() {
                    continue;
                }
                if intersect(frame(w), hole).is_some() {
                    let mine = if pid_of(w) == self.locked_pid { "the locked app's own" } else { "another app's" };
                    let what = format!("over {} / {}", class_name(w), exe_of(pid_of(w)));
                    if self.once(what) {
                        log!("over the hole ({mine}): {}", describe(w));
                    }
                }
            }
        }
    }

    fn front_changed(&mut self, w: HWND) {
        if w == self.front {
            return;
        }
        self.front = w;
        if self.session_locked {
            return;
        }
        let class = class_name(w);
        if let Some(asked) = self.asking {
            log!("front while asking Hello ({:.1} s in): {}", asked.elapsed().as_secs_f64(), describe(w));
            return;
        }
        if self.ours(w) {
            log!("front: a barrier tile (should never happen)");
        } else if pid_of(w) == self.locked_pid {
            log!("front: the locked app {}", if w == self.locked { "(its window)" } else { "(another of its windows)" });
        } else if matches!(class.as_str(), "Progman" | "WorkerW" | "VirtualDesktopGestureSwitcher" | "VirtualDesktopHotkeySwitcher" | "MultitaskingViewFrame") {
            let back = self.bring_back();
            log!("front: {} (desktop or switcher); locked window sent back: {}", describe(w), ok(back));
        } else if task_view(w, &class) {
            // The shell won't hand the foreground back while Task View is
            // open (run C3: refused, both times), so close it as a person
            // would: Esc goes to the window in front, Task View itself.
            hook::send(&[(VIRTUAL_KEY(0x1B), true), (VIRTUAL_KEY(0x1B), false)]);
            log!("front: Task View {}; Esc sent to close it", describe(w));
            unsafe { SetTimer(Some(self.main), T_AFTER, 300, None) };
        } else if shell(&class) {
            log!("front: shell {}", describe(w));
        } else {
            self.stats.intruders += 1;
            let min = unsafe { ShowWindowAsync(w, SW_MINIMIZE) }.as_bool();
            let back = unsafe { SetForegroundWindow(self.locked) }.as_bool();
            log!("INTRUDER {}: minimise {}, locked window asked forward {}", describe(w), ok(min), ok(back));
            unsafe { SetTimer(Some(self.main), T_AFTER, 300, None) };
        }
    }

    fn clicked(&mut self, tile: HWND) {
        self.stats.clicks += 1;
        let mut at = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut at);
        }
        log!("click caught by the barrier at ({}, {})", at.x, at.y);
        if self.asking.is_some() {
            return;
        }
        if self.hello != "available" {
            log!("  Hello is {}: Win+L and sign in to end the lock", self.hello);
            return;
        }
        // Centre the owner on the display of the click.
        let m = unsafe { MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST) };
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        unsafe {
            let _ = GetMonitorInfoW(m, &mut info);
            let r = info.rcWork;
            let _ = SetWindowPos(self.owner, Some(HWND_TOPMOST), (r.left + r.right) / 2, (r.top + r.bottom) / 2, 1, 1, SWP_SHOWWINDOW);
            // The prompt takes focus from its owner; face and fingerprint
            // only listen for the window in front.
            let front = SetForegroundWindow(self.owner).as_bool();
            log!("  Hello owner brought forward: {}", ok(front));
        }
        let _ = tile;
        match hello::ask(self.owner, self.main, WM_HELLO) {
            Ok(()) => {
                self.asking = Some(Instant::now());
                log!("  asking Windows Hello");
            }
            Err(e) => log!("  Hello: FAILED {e}"),
        }
    }

    fn answered(&mut self, code: i32) {
        let took = self.asking.take().map(|t| t.elapsed().as_secs_f64()).unwrap_or(0.0);
        log!("Hello answered {} after {took:.1} s", hello::result_name(code));
        unsafe {
            let _ = ShowWindow(self.owner, SW_HIDE);
        }
        if hello::result_name(code) == "Verified" {
            self.end("the owner verified with Windows Hello");
            return;
        }
        // Not verified: back to the locked window (we are in front now, so
        // Windows lets us choose).
        let back = unsafe { SetForegroundWindow(self.locked) }.as_bool();
        log!("  locked window brought back: {}", ok(back));
    }

    fn end(&mut self, why: &str) {
        let s = &self.stats;
        log!(
            "END: {why}. clicks caught {}, intruders {}, barrier rebuilt {}, put back on top {}, blur put back under the locked window {}",
            s.clicks,
            s.intruders,
            s.rebuilt,
            s.reasserted,
            s.reordered
        );
        if let Some(h) = &self.helper {
            h.clean();
        }
        if let Some(id) = self.hook_thread.take() {
            hook::stop(id);
            hook::report();
        }
        if let Some(h) = self.event_hook.take() {
            unsafe {
                let _ = UnhookWinEvent(h);
            }
        }
        for t in self.tiles.drain(..) {
            unsafe {
                let _ = DestroyWindow(t.hwnd);
            }
        }
        unsafe { PostQuitMessage(0) };
    }
}

fn ok(b: bool) -> &'static str {
    if b { "ok" } else { "refused" }
}

/// The nearest window above `w` that shows: hidden windows, and windows
/// of other desktops (cloaked), are passed over. Run C2 compared with the
/// raw `GW_HWNDPREV` while on another desktop, found a cloaked window
/// there each time, and moved the blur 523 times.
fn shown_above(w: HWND) -> Option<HWND> {
    let mut p = w;
    for _ in 0..256 {
        p = unsafe { GetWindow(p, GW_HWNDPREV) }.ok().filter(|p| !p.is_invalid())?;
        if unsafe { IsWindowVisible(p) }.as_bool() && !cloaked(p) {
            return Some(p);
        }
    }
    None
}

/// Task View: the shell's Xaml host over (nearly) the whole work area.
/// Start, search and the notification centre use the same class, smaller.
fn task_view(w: HWND, class: &str) -> bool {
    if !class.starts_with("XamlExplorerHostIslandWindow") {
        return false;
    }
    let f = frame(w);
    let m = unsafe { MonitorFromWindow(w, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    if !unsafe { GetMonitorInfoW(m, &mut info) }.as_bool() {
        return false;
    }
    let work = info.rcWork;
    let area = |r: RECT| i64::from(r.right - r.left) * i64::from(r.bottom - r.top);
    area(f) * 10 >= area(work) * 9
}

unsafe extern "system" fn on_front(_: HWINEVENTHOOK, _: u32, hwnd: HWND, id_object: i32, _: i32, _: u32, _: u32) {
    if id_object == OBJID_WINDOW.0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(MAIN.get() as *mut _)), WM_FRONT, WPARAM(hwnd.0 as usize), LPARAM(0));
        }
    }
}

unsafe extern "system" fn main_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER => {
            match wp.0 {
                T_START => with("start", |l| l.start()),
                T_FRAME => with("frame", |l| {
                    l.place();
                    l.order();
                }),
                T_CHECK => with("check", |l| l.check()),
                T_END => with("end", |l| l.end("time is up")),
                T_AFTER => {
                    unsafe {
                        let _ = KillTimer(Some(hwnd), T_AFTER);
                    }
                    log!("  0.3 s later, front: {}", describe(unsafe { GetForegroundWindow() }));
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_FRONT => {
            with("front", |l| {
                l.front_changed(HWND(wp.0 as *mut _));
                l.order();
            });
            LRESULT(0)
        }
        WM_HELLO => {
            with("hello", |l| l.answered(wp.0 as u32 as i32));
            LRESULT(0)
        }
        WM_WTSSESSION_CHANGE => {
            match wp.0 as u32 {
                WTS_SESSION_LOCK => {
                    log!("session: LOCKED (Win+L or the system); standing back until sign-in");
                    with("session lock", |l| l.session_locked = true);
                }
                WTS_SESSION_UNLOCK => with("unlock", |l| l.end("the owner signed back in")),
                other => log!("session change {other}"),
            }
            LRESULT(0)
        }
        WM_DISPLAYCHANGE => {
            log!("display change");
            with("display", |l| l.place());
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

unsafe extern "system" fn tile_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTCLIENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN => {
            with("click", |l| l.clicked(hwnd));
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

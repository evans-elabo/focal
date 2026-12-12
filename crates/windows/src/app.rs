//! The controller: owns the engine and the overlays, turns window events,
//! hotkeys, timers and system messages into observations and commands, and
//! draws the plan. Everything runs on one thread, in its message loop.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::mpsc::Receiver;
use std::time::Instant;

use focal_core::color::Rgb;
use focal_core::controller::{self, FRAME, Memory, NoWindowGrace, REBUILD_DELAY, REVEAL_TIME, SAVE_DELAY, SaveEcho, TICK};
use focal_core::corner::{self, CornerPeek};
use focal_core::remote::Request;
use focal_core::settings::{Reveal, ScreenCorner};
use focal_core::shake::{Gestures, Sample};
use focal_core::settings::{self, SettingsFile};
use focal_core::{Action, Bypass, Command, Engine, Snapshot, Source, Suspension, Target};
use windows::System::DispatcherQueueController;
use windows::UI::Composition::Compositor;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::WinRT::{CreateDispatcherQueueController, DQTAT_COM_STA, DQTYPE_THREAD_CURRENT, DispatcherQueueOptions};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
use windows::Win32::UI::Shell::{NIN_SELECT, ShellExecuteW};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, Result, w};

use crate::displays::{self, Screen};
use crate::env::Preferences;
use crate::overlay::{self, DisplayOverlays, Sweep};
use crate::tray::{self, Item, Tray};
use crate::windowlist::{self, Kind};
use crate::remote::{WM_REMOTE, WM_REMOTE_QUIT};
use crate::strip::{self, Strip};
use crate::{hotkeys, login, phone, pointer, remote};

const MAIN_CLASS: PCWSTR = w!("FocalMain");

/// Timers on the main window.
const TIMER_TICK: usize = 1;
const TIMER_FRAME: usize = 2;
const TIMER_FOLLOW_UP: usize = 3;
const TIMER_GRACE: usize = 4;
const TIMER_REBUILD: usize = 5;
const TIMER_OBSERVE: usize = 6;
/// Save settings changed by a command, once they stop changing.
const TIMER_SAVE: usize = 7;
/// End a peek asked for by a command.
const TIMER_PEEK: usize = 8;
/// Pointer sampling for the gestures (fast while it moves, slow when still).
const TIMER_SAMPLE: usize = 9;
/// Hide the app strip once there has been nothing to list for a moment.
/// (`strip::TIMER`, 10, ends its motions.)
const TIMER_STRIP_GRACE: usize = 11;
/// Look again when a clicked chip's lit time is over.
const TIMER_STRIP_LIT: usize = 12;
/// How long the strip waits, with nothing to list, before it goes (ms):
/// switching apps passes through a moment with nothing to list.
const STRIP_GRACE_MS: u32 = 300;

/// Windows often reports a new foreground window before raising it (spike
/// S5): look again this long after each foreground change (ms).
const FOLLOW_UP_MS: u32 = 50;
/// Window events come in bursts: observe once, this long after the first.
const OBSERVE_SOON_MS: u32 = 16;

/// The smallest window (each side, in pixels) a phone is offered to pin:
/// smaller ones are toolbars and pop-ups.
const PICK_MIN: f64 = 120.0;

const PBT_APMSUSPEND: usize = 0x4;
const PBT_APMRESUMESUSPEND: usize = 0x7;
const PBT_APMRESUMEAUTOMATIC: usize = 0x12;

struct Controller {
    main: HWND,
    instance: HINSTANCE,
    compositor: Compositor,
    engine: Engine,
    file: SettingsFile,
    settings_rx: Receiver<String>,
    screens: Vec<Screen>,
    overlays: Vec<DisplayOverlays>,
    clock: Instant,
    no_window: NoWindowGrace,
    grace_pending: bool,
    animating: bool,
    prefs: Preferences,
    accent: Rgb,
    /// Program file names by process, for the windows on screen.
    app_ids: HashMap<i32, Option<String>>,
    /// The last status line, to log changes.
    described: String,
    tray: Tray,
    own_pid: i32,
    /// What commands turn back on (gradient edge, monochrome level).
    memory: Memory,
    written: SaveEcho,
    /// Who asked for the running peek.
    peek_source: Source,
    /// Shake to toggle and Shift-shake to peek (ADR-010, ADR-022).
    gestures: Gestures,
    /// Corner Peek's state.
    corner: CornerPeek,
    /// Pointer sampling: `Some(fast)` while on.
    sampling: Option<bool>,
    /// The pointer's last position (physical pixels), and when it moved (ms).
    pointer: (i32, i32),
    pointer_moved_ms: f64,
    /// Where the last show or hide that grows from the pointer started.
    reveal_from: Option<Sweep>,
    /// A drag is on and the blur is hidden for it.
    file_drag: bool,
    /// The strip of apps behind the blur (ADR-035), what it was last laid
    /// out for, and the window it sits below while it shows.
    strip: Option<Strip>,
    strip_shown: Option<focal_core::strip::Strip>,
    strip_below: Option<u64>,
    /// The strip is along the bottom (it stays there while it can).
    strip_bottom: bool,
    strip_grace: bool,
    /// Apps' names for the strip, by process.
    app_names: HashMap<i32, String>,
    /// Whether a process runs Focal's own program: the settings window,
    /// which the strip leaves out.
    focal_processes: HashMap<i32, bool>,
    /// The phone remote (ADR-037): paired phones, the listener while it is
    /// on, and why it couldn't start.
    phone: focal_core::phone::Phone,
    phone_server: Option<focal_core::phone::http::Server>,
    phone_error: Option<String>,
    phone_wanted: bool,
}

/// The time in Unix seconds.
fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Whether the blur shows and hides by growing from the pointer: chosen,
/// and Windows' animation effects are on (otherwise it fades, as on macOS
/// with Reduce Motion).
fn sweeps(settings: &focal_core::Settings) -> bool {
    if settings.general.reveal != Reveal::Cursor {
        return false;
    }
    let mut animate = windows::core::BOOL(1);
    let read = unsafe {
        SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some((&raw mut animate).cast()), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0))
    };
    read.is_err() || animate.as_bool()
}

thread_local! {
    static APP: RefCell<Option<Controller>> = const { RefCell::new(None) };
    static MAIN: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) };
    /// Explorer broadcasts this when the taskbar is (re)created.
    static TASKBAR_CREATED: Cell<u32> = const { Cell::new(0) };
}

/// Open a page in the default browser.
pub(crate) fn open_link(link: &str) {
    let shown = unsafe { ShellExecuteW(None, w!("open"), &HSTRING::from(link), None, None, SW_SHOWNORMAL) };
    if shown.0 as isize <= 32 {
        log::error!("could not open {link}");
    }
}

/// Run `f` on the controller, or `None` if it is busy (a re-entrant call).
fn with<R>(f: impl FnOnce(&mut Controller) -> R) -> Option<R> {
    APP.with(|a| a.try_borrow_mut().ok()?.as_mut().map(f))
}

/// Observe shortly, coalescing a burst of events.
fn observe_soon() {
    unsafe {
        SetTimer(Some(MAIN.get()), TIMER_OBSERVE, OBSERVE_SOON_MS, None);
    }
}

impl Controller {
    fn now(&self) -> f64 {
        self.clock.elapsed().as_secs_f64()
    }

    fn handle(&mut self, command: Command, source: Source) {
        for action in self.engine.handle(command, source) {
            self.run_action(action);
        }
        crate::updater::follow(self.engine.settings().general.check_for_updates);
        self.follow_phone(false);
        // The gesture settings may have changed.
        self.gestures.configure(&self.engine.settings().gestures);
        self.render();
        self.update_sampler();
    }

    /// One pointer sample for the gestures.
    fn sample(&mut self) {
        let Some(p) = pointer::read() else { return };
        let t = self.now() * 1000.0;
        if (p.x, p.y) != self.pointer {
            self.pointer = (p.x, p.y);
            self.pointer_moved_ms = t;
        }
        self.watch_drag(&p);
        let sample = Sample { t, x: p.dip.0, y: p.dip.1, buttons: p.buttons, shift: p.shift };
        if let Some(command) = self.gestures.push(sample) {
            log::info!("shake: {command:?}");
            self.handle(command, Source::Gesture);
        }
        let corner = self.engine.settings().gestures.corner_peek;
        let command = if corner == ScreenCorner::Off || !self.engine.enabled() {
            self.corner.stop()
        } else {
            let displays: Vec<focal_core::Rect> = displays::as_displays(&self.screens).into_iter().map(|d| d.frame).collect();
            let in_zone = corner::in_corner((f64::from(p.x), f64::from(p.y)), &displays, corner);
            self.corner.push(t, p.dip.0, p.dip.1, in_zone, p.buttons)
        };
        if let Some(command) = command {
            log::info!("corner peek: {command:?}");
            self.handle(command, Source::Gesture);
        }
        self.update_sampler();
    }

    /// Hide the blur while something is dragged, so you can see where to
    /// drop it, until the button comes up or the drag is cancelled.
    fn watch_drag(&mut self, p: &pointer::Pointer) {
        if !self.file_drag {
            if p.buttons && self.watches_drags() && pointer::drag_image_shown() {
                self.file_drag = true;
                log::info!("drag started: blur hidden");
                self.handle(Command::Suspend(Suspension::FileDrag), Source::System);
            }
        } else if !p.buttons || !pointer::drag_image_shown() {
            self.file_drag = false;
            log::info!("drag ended");
            self.handle(Command::Resume(Suspension::FileDrag), Source::System);
        }
    }

    fn watches_drags(&self) -> bool {
        self.engine.settings().gestures.hide_on_file_drag && self.engine.enabled()
    }

    /// Start, stop or change the rate of pointer sampling.
    fn update_sampler(&mut self) {
        let t = self.now() * 1000.0;
        let want = (self.gestures.enabled() || self.watches_drags() || self.file_drag).then_some(t - self.pointer_moved_ms < pointer::IDLE_MS);
        if self.sampling == want {
            return;
        }
        self.sampling = want;
        unsafe {
            match want {
                Some(fast) => {
                    let ms = if fast { pointer::SAMPLE_FAST_MS } else { pointer::SAMPLE_SLOW_MS };
                    SetTimer(Some(self.main), TIMER_SAMPLE, ms, None);
                }
                None => {
                    let _ = KillTimer(Some(self.main), TIMER_SAMPLE);
                }
            }
        }
    }

    fn run_action(&mut self, action: Action) {
        match action {
            Action::PersistIgnoredApps(apps) => {
                if let Err(e) = self.file.write_ignored_apps(&apps) {
                    log::error!("could not save the ignore list: {e}");
                }
            }
            Action::RegisterHotkeys(h) => hotkeys::register(self.main, &h),
            Action::SetLaunchAtLogin(on) => login::set(on),
            // The window runs in a process of its own (settings_window.rs);
            // a second one only brings the first to the front.
            Action::OpenSettings => {
                // Let it come in front of whatever is in front now.
                unsafe {
                    let _ = AllowSetForegroundWindow(ASFW_ANY);
                }
                let opened = std::env::current_exe().and_then(|exe| std::process::Command::new(exe).arg("--settings").spawn());
                if let Err(e) = opened {
                    log::error!("could not open the settings window: {e}");
                }
            }
            Action::CheckForUpdates => crate::updater::check_now(),
            // Guest Lock (ADR-038) is not built on Windows yet. The engine
            // starts no lock here (`allow_guest_lock` is never called), so
            // these never arrive.
            Action::LockStarted(_) | Action::VerifyOwner | Action::LockEnded(_) => {}
            Action::Quit => {
                self.tray.remove();
                for d in &self.overlays {
                    d.close();
                }
                if let Some(s) = &mut self.strip {
                    s.close();
                }
                log::info!("quit");
                crate::updater::stop();
                self.phone.flush();
                unsafe { PostQuitMessage(0) };
            }
        }
    }

    fn ours(&self) -> Vec<HWND> {
        self.overlays.iter().flat_map(DisplayOverlays::hwnds).chain(self.strip.as_ref().map(|s| s.hwnd)).collect()
    }

    /// Read the screen into the engine and draw the plan.
    fn observe(&mut self) {
        let ours = self.ours();
        let mut windows = windowlist::app_windows(&ours);
        let fg = unsafe { GetForegroundWindow() };
        let monitors: Vec<_> = self.screens.iter().map(|s| s.rect).collect();
        if let Some(full) = windowlist::full_screen_topmost(fg, &monitors) {
            windows.insert(0, full);
        }
        let previous = self.engine.snapshot().frontmost.clone();
        let frontmost = if fg.is_invalid() || windowlist::pid_of(fg) == self.own_pid || windowlist::kind(fg) == Kind::Shell {
            // The shell in front (Start, Alt-Tab, the taskbar), or our own
            // tray menu: keep what was there. Ordering below the shell
            // would cover every app.
            previous
        } else {
            Some(windowlist::app(windowlist::pid_of(fg)))
        };
        self.app_ids.retain(|pid, _| windows.iter().any(|w| w.pid == *pid));
        self.app_names.retain(|pid, _| windows.iter().any(|w| w.pid == *pid));
        self.focal_processes.retain(|pid, _| windows.iter().any(|w| w.pid == *pid));
        let mut app_ids = std::collections::BTreeMap::new();
        for w in &windows {
            if let Some(id) = self.app_ids.entry(w.pid).or_insert_with(|| windowlist::exe_name(w.pid)) {
                app_ids.insert(w.pid, id.clone());
            }
        }
        let snapshot = Snapshot { displays: displays::as_displays(&self.screens), windows, frontmost, desktop_focus: None, app_ids };
        self.engine.observe(snapshot);
        self.render();
    }

    fn render(&mut self) {
        let plan = self.engine.plan();
        let now = self.now();
        if let Some(left) = self.no_window.wait(plan.bypass == Some(Bypass::NoFocusedWindow), now) {
            // Keep what is on screen; look again when the grace is over.
            if !self.grace_pending {
                self.grace_pending = true;
                unsafe { SetTimer(Some(self.main), TIMER_GRACE, (left * 1000.0).ceil() as u32, None) };
            }
            return;
        }
        let duration = f64::from(plan.effect.fade_ms) / 1000.0;
        let cursor = sweeps(self.engine.settings());
        let mut sweep_started = false;
        for op in &plan.overlays {
            let Some(d) = self.overlays.iter_mut().find(|d| d.display == op.display) else { continue };
            let target = if op.visible { Target::Below(op.below) } else { Target::Hidden };
            // Showing or hiding (not moving between windows): with the
            // reveal from the pointer, it grows from there, and takes a
            // moment longer than a fade so it can be seen.
            let shows_or_hides = (d.fader.target() == Target::Hidden) != (target == Target::Hidden);
            let duration = if cursor && shows_or_hides {
                sweep_started = true;
                duration.max(REVEAL_TIME)
            } else {
                duration
            };
            if d.fader.target() != target {
                log::debug!("display {}: {:?} → {target:?}", d.display, d.fader.target());
            }
            d.fader.set(target, now, duration);
        }
        if sweep_started && let Some(p) = pointer::read() {
            self.reveal_from = Some(Sweep::new((f64::from(p.x), f64::from(p.y)), p.scale, &self.screens));
        }
        self.update_strip(&plan);
        self.draw(true);
        self.update_status();
    }

    /// Show the apps behind the blur, or hide the strip: it is off, there
    /// is no blur, or nothing is behind it.
    fn update_strip(&mut self, plan: &focal_core::Plan) {
        if self.strip.is_none() {
            return;
        }
        let wanted = self.engine.settings().general.app_strip;
        let mut model = wanted.then(|| focal_core::strip::behind(self.engine.snapshot(), plan)).flatten();
        // The settings window runs in a process of its own, so it is an app
        // like any other to the blur (it stays sharp while in use). The
        // strip leaves it out: it lists the apps to switch to, and on macOS,
        // where the panel is part of Focal, it is never listed either.
        if let Some(m) = &mut model {
            m.apps.retain(|a| !self.runs_focal(a.pid));
            if m.apps.is_empty() {
                model = None;
            }
        }
        let look = model.as_ref().and_then(|m| self.strip_look(m.display));
        let (relook, stale) =
            self.strip.as_ref().map_or((false, false), |s| (look.is_some_and(|l| s.look_changed(l)), s.stale() || s.lost()));
        if model.is_none() || model != self.strip_shown || relook || stale {
            self.strip_below = match (&model, look) {
                (Some(m), Some(l)) => self.lay_out_strip(m, l),
                _ => None,
            };
            self.strip_shown = model;
        }
        if self.strip_below.is_some() {
            if std::mem::take(&mut self.strip_grace) {
                unsafe {
                    let _ = KillTimer(Some(self.main), TIMER_STRIP_GRACE);
                }
            }
            return;
        }
        // Turned off, or the blur is going: the strip goes with it.
        if !wanted || !self.engine.active() {
            if std::mem::take(&mut self.strip_grace) {
                unsafe {
                    let _ = KillTimer(Some(self.main), TIMER_STRIP_GRACE);
                }
            }
            self.hide_strip();
            return;
        }
        // Wait out a moment with nothing to list instead of blinking.
        if !self.strip_grace && self.strip.as_ref().is_some_and(Strip::is_showing) {
            self.strip_grace = true;
            unsafe { SetTimer(Some(self.main), TIMER_STRIP_GRACE, STRIP_GRACE_MS, None) };
        }
    }

    /// Whether process `pid` runs the same program as this one.
    fn runs_focal(&mut self, pid: i32) -> bool {
        *self.focal_processes.entry(pid).or_insert_with(|| {
            let own = std::env::current_exe().ok();
            windowlist::exe_path(pid).is_some_and(|p| own.is_some_and(|o| o.as_os_str().eq_ignore_ascii_case(p.as_str())))
        })
    }

    fn hide_strip(&mut self) {
        if let Some(s) = &mut self.strip {
            s.hide();
        }
        // Shown again later, it starts along the top.
        self.strip_bottom = false;
    }

    /// How the strip is drawn on display `display`.
    fn strip_look(&self, display: u32) -> Option<strip::Look> {
        let screen = self.screens.iter().find(|s| s.id == display)?;
        let env = self.engine.environment();
        Some(strip::Look { dark: env.dark, contrast: env.increase_contrast, solid: env.reduce_transparency, scale: screen.scale })
    }

    /// Draw `model`'s apps and put the strip where it fits. Returns the
    /// window to order it below, or `None` if there is no room for it.
    fn lay_out_strip(&mut self, model: &focal_core::strip::Strip, look: strip::Look) -> Option<u64> {
        let entries: Vec<strip::Entry> = model
            .apps
            .iter()
            .map(|a| {
                let window = HWND(a.window as *mut _);
                // Store apps share one host process: name them from their
                // front window each time rather than once for the process.
                let name = if windowlist::hosts_store_apps(a.pid) {
                    windowlist::display_name(a.pid, window)
                } else {
                    self.app_names.entry(a.pid).or_insert_with(|| windowlist::display_name(a.pid, window)).clone()
                };
                strip::Entry { pid: a.pid, window: a.window, name, windows: a.windows }
            })
            .collect();
        // Windows won't order the strip below a window that runs as
        // administrator (as with the overlay): leave it out.
        if windowlist::elevated(HWND(model.below as *mut _)) {
            return None;
        }
        let screen = *self.screens.iter().find(|s| s.id == model.display)?;
        let area = displays::to_rect(screen.work);
        let strip = self.strip.as_mut()?;
        let (w, h) = strip.prepare(&entries, look);
        let Some(frame) = focal_core::strip::place(area, w, h, &model.clear, self.strip_bottom) else {
            log::debug!("app strip: no room on display {} beside the window in use", model.display);
            strip.discard();
            return None;
        };
        self.strip_bottom = frame.y + frame.h / 2.0 > area.y + area.h / 2.0;
        let (left, top) = (frame.x.round() as i32, frame.y.round() as i32);
        strip.show(RECT { left, top, right: left + w as i32, bottom: top + h as i32 });
        log::debug!(
            "app strip: {:?} on display {} at {frame:?}",
            entries.iter().map(|e| (e.name.as_str(), e.windows)).collect::<Vec<_>>(),
            model.display
        );
        Some(model.below)
    }

    /// A mouse message on the strip: a click on a chip raises its app's
    /// front window behind the blur. Our process just took the click, so
    /// Windows lets it bring a window to the front.
    fn strip_mouse(&mut self, msg: u32, x: i32, y: i32) {
        let Some(strip) = &mut self.strip else { return };
        let Some((pid, window)) = strip.mouse(msg, x, y) else { return };
        strip.chosen(pid);
        // Look again once the chip's lit time is over, so it dims even if
        // nothing else changes (the window didn't come forward).
        unsafe { SetTimer(Some(self.main), TIMER_STRIP_LIT, (strip::CHOSEN_TIME * 1000.0) as u32 + 50, None) };
        let hwnd = HWND(window as *mut _);
        let name = self.app_names.get(&pid).cloned().unwrap_or_default();
        unsafe {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            let raised = SetForegroundWindow(hwnd).as_bool();
            log::info!("app strip: switching to {name} (window {window:#x}, raised: {raised})");
            if !raised {
                // What Alt-Tab uses; it gets through where the foreground
                // rules turn a plain request down.
                SwitchToThisWindow(hwnd, true);
            }
        }
        observe_soon();
    }

    fn toggle_hint(&self) -> Option<String> {
        self.engine.resolved().hotkeys.toggle.map(|h| h.to_string())
    }

    /// Log a new state, and show it on the tray icon.
    fn update_status(&mut self) {
        let status = self.engine.status();
        let text = focal_core::status::describe(&status);
        if text != self.described {
            log::info!("{text}");
            self.described = text;
        }
        let mut tip = focal_core::status::tooltip(&status, self.toggle_hint().as_deref());
        let waiting = crate::updater::waiting();
        if let Some(v) = &waiting {
            tip.push_str(&format!("\nFocal {v} is available: it's in the menu"));
        }
        self.tray.update(tray::glyph(&status), waiting.is_some(), &tip);
    }

    /// The tray menu for the state now.
    fn menu(&self) -> Vec<Item> {
        let status = self.engine.status();
        let m = focal_core::status::menu_text(&status);
        let toggle = match self.toggle_hint() {
            // A tab puts the hotkey on the right, as menus show shortcuts.
            Some(hk) => format!("{}\t{hk}", m.toggle),
            None => m.toggle,
        };
        let action = |id, label: String, enabled| Item::Action { id, label, enabled, checked: false };
        vec![
            Item::Text(focal_core::status::describe(&status)),
            Item::Separator,
            action(tray::ID_TOGGLE, toggle, true),
            Item::Separator,
            action(tray::ID_IGNORE, m.ignore, m.ignore_enabled),
            action(tray::ID_PIN, m.pin, m.pin_enabled),
            action(tray::ID_UNPIN_ALL, m.unpin_all, m.unpin_all_enabled),
            Item::Separator,
            Item::Action {
                id: tray::ID_LOGIN,
                label: "Launch at Login".into(),
                enabled: true,
                checked: self.engine.settings().general.launch_at_login,
            },
            action(tray::ID_SETTINGS, "Settings…".into(), true),
            Item::Separator,
            Item::Text(format!("Focal {}", env!("CARGO_PKG_VERSION"))),
            action(
                tray::ID_UPDATES,
                match crate::updater::waiting() {
                    Some(v) => format!("Update to Focal {v}…"),
                    None => "Check for Updates…".into(),
                },
                true,
            ),
            action(tray::ID_QUIT, "Quit Focal".into(), true),
        ]
    }

    fn menu_chosen(&mut self, id: u32) {
        match id {
            tray::ID_TOGGLE => self.handle(Command::Toggle, Source::Menu),
            tray::ID_IGNORE => self.handle(Command::ToggleIgnoreFrontmost, Source::Menu),
            tray::ID_PIN => self.handle(Command::TogglePinFocused, Source::Menu),
            tray::ID_UNPIN_ALL => self.handle(Command::UnpinAll, Source::Menu),
            tray::ID_LOGIN => {
                let next = !self.engine.settings().general.launch_at_login;
                if let Err(e) = self.file.write_bool("general", "launch_at_login", next) {
                    log::error!("could not save launch_at_login: {e}");
                    return;
                }
                // Apply now rather than on the watcher's next poll.
                if let Ok(text) = std::fs::read_to_string(&self.file.path)
                    && let Some((s, r)) = controller::reload(&self.engine, &text)
                {
                    self.handle(Command::ApplySettings(Box::new((s, r))), Source::Menu);
                }
            }
            tray::ID_SETTINGS => self.handle(Command::OpenSettings, Source::Menu),
            tray::ID_UPDATES => crate::updater::check_now(),
            tray::ID_QUIT => self.handle(Command::Quit, Source::Menu),
            _ => {}
        }
    }

    /// A click on the tray icon: toggle, or `true` to show the menu.
    fn tray_clicked(&mut self, secondary: bool) -> bool {
        let wants_menu = secondary || self.engine.settings().general.menu_bar_click == focal_core::settings::ClickAction::Menu;
        if !wants_menu {
            self.handle(Command::Toggle, Source::Menu);
        }
        wants_menu
    }

    /// Draw every display now; keep frames coming while a fade runs.
    fn draw(&mut self, reorder: bool) {
        let now = self.now();
        let plan = self.engine.plan();
        let reveal = self.reveal_from.filter(|_| sweeps(self.engine.settings()));
        // The strip sits between an overlay and its window. In Global mode
        // every display's overlay goes below the same window, so they sit
        // between each other too: all of ours are passed over.
        let between = self.ours();
        for d in &self.overlays {
            let mask = plan.overlays.iter().find(|o| o.display == d.display).map_or(&[][..], |o| o.mask.as_slice());
            d.draw(now, &plan.effect, self.accent, mask, reveal, reorder, &between);
        }
        if let (Some(below), Some(strip)) = (self.strip_below, &mut self.strip)
            && !strip.place(below)
        {
            // The window in use runs as administrator: no strip below it.
            self.strip_below = None;
            self.strip_shown = None;
        }
        let animating = self.overlays.iter().any(|d| d.fader.animating(now));
        if animating != self.animating {
            self.animating = animating;
            unsafe {
                if animating {
                    SetTimer(Some(self.main), TIMER_FRAME, (FRAME * 1000.0).max(1.0) as u32, None);
                } else {
                    let _ = KillTimer(Some(self.main), TIMER_FRAME);
                }
            }
        }
    }

    /// The display preferences or the accent colour may have changed.
    fn check_environment(&mut self) {
        let env = self.prefs.environment();
        let accent = self.prefs.accent();
        if env != self.engine.environment() || accent != self.accent {
            self.engine.set_environment(env);
            self.accent = accent;
            self.render();
        }
    }

    fn tick(&mut self) {
        if let Some(text) = self.settings_rx.try_iter().last()
            && !self.written.is_echo(&text)
            && let Some((s, r)) = controller::reload(&self.engine, &text)
        {
            self.handle(Command::ApplySettings(Box::new((s, r))), Source::SettingsFile);
        }
        self.check_environment();
        // The safety poll: windows can move without an event we listen to.
        self.observe();
    }

    /// Displays changed: hide now, rebuild once things settle (ADR-021).
    fn schedule_rebuild(&mut self, why: &str) {
        log::info!("{why}: rebuilding overlays");
        self.handle(Command::Suspend(Suspension::DisplayRebuild), Source::System);
        unsafe { SetTimer(Some(self.main), TIMER_REBUILD, (REBUILD_DELAY * 1000.0) as u32, None) };
    }

    fn rebuild(&mut self) {
        for d in self.overlays.drain(..) {
            d.close();
        }
        // Laid out again for the new displays at the next observation.
        if let Some(s) = &mut self.strip {
            s.hide_now();
        }
        self.strip_shown = None;
        self.strip_below = None;
        self.screens = displays::screens();
        self.overlays = build_overlays(&self.compositor, self.instance, &self.screens);
        log::info!("overlays rebuilt for {} display(s)", self.screens.len());
        self.handle(Command::Resume(Suspension::DisplayRebuild), Source::System);
        self.observe();
    }

    /// The settings as the user edits them: the dark look's when in use.
    fn editable(&self) -> settings::Settings {
        self.engine.settings().editing_view(self.engine.environment().dark)
    }

    /// Apply edited settings now; save them once they stop changing.
    fn change_settings(&mut self, view: settings::Settings) {
        let (s, r) = controller::from_view(&self.engine, view);
        self.handle(Command::ApplySettings(Box::new((s, r))), Source::Menu);
        unsafe { SetTimer(Some(self.main), TIMER_SAVE, (SAVE_DELAY * 1000.0) as u32, None) };
    }

    /// A request from a URL or the command line (ADR-016). Replies with
    /// the state afterwards.
    fn remote(&mut self, request: Request, source: Source) -> std::result::Result<serde_json::Value, String> {
        match request {
            Request::Status => {}
            // Reply first: quitting ends the process.
            Request::Command(Command::Quit) => unsafe {
                let _ = PostMessageW(Some(self.main), WM_REMOTE_QUIT, WPARAM((source == Source::Url) as usize), LPARAM(0));
            },
            Request::Command(command) => self.handle(command, source),
            Request::IgnoreFrontmost(switch) => {
                if let Some(command) = controller::ignore_frontmost(&self.engine.status(), self.engine.settings(), switch)? {
                    self.handle(command, source);
                }
            }
            Request::Edit(edit) => {
                if let Some(s) = self.memory.apply_edit(&edit, &self.editable()) {
                    self.change_settings(s);
                }
            }
            Request::Peek(seconds) => {
                let command = controller::start_peek(&self.engine)?;
                self.handle(command, source);
                self.peek_source = source;
                unsafe { SetTimer(Some(self.main), TIMER_PEEK, (seconds * 1000.0).round() as u32, None) };
            }
        }
        self.update_status();
        Ok(focal_core::status::json(&self.engine.status(), &self.editable()))
    }

    /// Start or stop listening for phones as the setting changes. Focal
    /// listens only once Windows Firewall lets it (`phone::may_listen`);
    /// `recheck` looks again, as the Phone page does while it is open.
    fn follow_phone(&mut self, recheck: bool) {
        let wanted = self.engine.settings().general.phone_remote;
        let waiting = wanted && self.phone_server.is_none() && self.phone_error.is_none();
        if wanted == self.phone_wanted && !(recheck && waiting) {
            return;
        }
        let turned = wanted != self.phone_wanted;
        self.phone_wanted = wanted;
        if wanted {
            if self.phone_server.is_some() {
                return;
            }
            if !phone::may_listen() {
                // The Phone page offers to add the rule.
                if turned {
                    log::info!("phone: on, waiting for the firewall rule");
                }
                return;
            }
            let port = focal_core::phone::port();
            match phone::start(self.main) {
                Ok(server) => {
                    log::info!("phone: listening on port {port}");
                    self.phone_server = Some(server);
                    self.phone_error = None;
                }
                Err(e) => {
                    log::error!("phone: could not listen on port {port}: {e}");
                    self.phone_error = Some(if e.kind() == std::io::ErrorKind::AddrInUse {
                        format!("Another app is using port {port}, so your phone can't reach Focal. Quit that app, then turn this off and on again.")
                    } else {
                        format!("Focal couldn't listen on port {port}: {e}")
                    });
                }
            }
        } else {
            self.phone.cancel_pairing();
            self.phone.flush();
            self.phone_error = None;
            // On another thread: the listener may be waiting for this one
            // to answer a phone, and stopping waits for the listener.
            if let Some(server) = self.phone_server.take() {
                log::info!("phone: stopped listening");
                std::thread::spawn(move || server.stop());
            }
        }
    }

    /// Answer a phone's API call (`focal_core::phone::api`).
    fn phone_call(&mut self, path: &str, body: &[u8], peer: std::net::IpAddr) -> (u16, String) {
        use focal_core::phone::{self as core_phone, Step};
        if self.phone_server.is_none() {
            return (503, r#"{"ok":false,"error":"off","message":"Control from your phone is off in Focal's settings."}"#.into());
        }
        let (code, reply) = match core_phone::api(&mut self.phone, path, body, peer, Instant::now(), unix_now()) {
            Step::Reply(code, reply) => (code, reply),
            Step::Paired(code, reply) => {
                log::info!("phone: a phone asks to pair; allow or deny it in Settings › Phone");
                (code, reply)
            }
            Step::Run(a) => {
                if a.op != core_phone::Op::Status {
                    log::info!("phone \"{}\": {:?}", self.phone.name(&a.device).unwrap_or("?"), a.op);
                }
                let outcome = self.phone_op(&a);
                let state = self.phone_state(&a.device);
                let body = match outcome {
                    Ok(result) => serde_json::json!({ "ok": true, "result": result, "state": state }),
                    Err(message) => serde_json::json!({ "ok": false, "message": message, "state": state }),
                };
                let reply = a.reply(&body);
                if a.op == core_phone::Op::Forget {
                    self.phone.remove_id(&a.device);
                }
                reply
            }
        };
        (code, reply.to_string())
    }

    /// Do what a paired phone asked. The answer is what it asked for, if
    /// that is more than the state (the windows that can be pinned).
    fn phone_op(&mut self, a: &focal_core::phone::Authorised) -> std::result::Result<serde_json::Value, String> {
        use focal_core::phone::Op;
        use serde_json::{Value, json};
        match &a.op {
            Op::Status | Op::Forget => {}
            Op::Cmd { .. } => {
                let request = a.op.request().ok_or("unknown command")?;
                self.remote(request, Source::Phone)?;
            }
            Op::Set { path, value } => {
                let current = self.editable();
                let view = focal_core::phone::apply_set(&current, path, value)?;
                if view != current {
                    self.change_settings(view);
                }
            }
            Op::Reset { card } => {
                let mut view = self.editable();
                view.reset_card(*card);
                self.change_settings(view);
            }
            Op::Windows => {
                let windows: Vec<Value> = self.window_choices().iter().map(|(id, pid, label)| json!({ "id": id, "pid": pid, "label": label })).collect();
                return Ok(json!({ "windows": windows }));
            }
            Op::Pin { id, pid } => {
                // Only a window that is on offer, so a phone can't pin
                // something Focal wouldn't list.
                if !self.window_choices().iter().any(|(w, p, _)| w == id && p == pid) {
                    return Err("That window isn't on screen any more".into());
                }
                self.handle(Command::Pin(*id, *pid), Source::Phone);
                self.observe();
            }
            Op::Unpin { id } => {
                if self.engine.pinned().iter().any(|(w, _)| w == id) {
                    self.handle(Command::Unpin(*id), Source::Phone);
                }
            }
            Op::CheckUpdates => crate::updater::check_for_phone(unix_now())?,
            Op::Invite => {
                let secret = self.phone.invite(&a.device, unix_now())?;
                return Ok(json!({ "secret": secret }));
            }
            // Guest Lock isn't on Windows yet (ADR-038); the page shows it
            // only when the state has a "lock".
            Op::LockWindows | Op::LockAdd { .. } | Op::LockRemove { .. } | Op::LockGuest { .. } | Op::LockNow => {
                return Err("Guest Lock isn't on Windows yet".into());
            }
        }
        self.update_status();
        Ok(Value::Null)
    }

    /// The windows a phone may pin, as (id, pid, "App · W×H"): app
    /// windows on screen, not pinned yet, not Focal's, not tiny. Labelled
    /// by app and size: window titles aren't read.
    fn window_choices(&mut self) -> Vec<(u64, i32, String)> {
        let pinned: Vec<u64> = self.engine.pinned().iter().map(|(id, _)| *id).collect();
        let windows = self.engine.snapshot().windows.clone();
        let mut out = Vec::new();
        for w in windows {
            if pinned.contains(&w.id) || w.pid == self.own_pid || w.frame.w < PICK_MIN || w.frame.h < PICK_MIN {
                continue;
            }
            if windowlist::exe_name(w.pid).is_some_and(|n| n.eq_ignore_ascii_case("focal.exe")) {
                continue;
            }
            let name = self.app_name(w.pid, w.id);
            out.push((w.id, w.pid, format!("{name} · {}×{}", w.frame.w.round(), w.frame.h.round())));
        }
        out.sort_by_key(|(_, _, label)| label.to_lowercase());
        out
    }

    /// What to call the app of `pid`, whose window `window` is.
    fn app_name(&mut self, pid: i32, window: u64) -> String {
        let hwnd = HWND(window as *mut _);
        if windowlist::hosts_store_apps(pid) {
            return windowlist::display_name(pid, hwnd);
        }
        self.app_names.entry(pid).or_insert_with(|| windowlist::display_name(pid, hwnd)).clone()
    }

    /// What a phone is shown (`focal_core::phone::state`): the state, the
    /// settings as the Settings window edits them, and what only this PC
    /// knows.
    fn phone_state(&mut self, device: &str) -> serde_json::Value {
        use crate::updater::Quiet;
        use serde_json::{Value, json};
        let view = self.editable();
        let status = focal_core::status::json(&self.engine.status(), &view);
        // The running apps, by program (the app ID on Windows), once each.
        let mut apps: Vec<(String, String)> = Vec::new();
        for w in self.engine.snapshot().windows.clone() {
            let Some(id) = windowlist::exe_name(w.pid) else { continue };
            if w.pid == self.own_pid || id.eq_ignore_ascii_case("focal.exe") || apps.iter().any(|(a, _)| a.eq_ignore_ascii_case(&id)) {
                continue;
            }
            let name = self.app_name(w.pid, w.id);
            apps.push((id, name));
        }
        apps.sort_by_key(|(_, name)| name.to_lowercase());
        // Names for the apps in the lists: a running app's, else the
        // program's name without `.exe`.
        let mut names = serde_json::Map::new();
        let listed = view.rules.ignored_apps.iter().chain(view.rules.groups.iter().flat_map(|g| g.apps.iter()));
        for id in listed {
            let name = match apps.iter().find(|(a, _)| a.eq_ignore_ascii_case(id)) {
                Some((_, name)) => name.clone(),
                None => id.strip_suffix(".exe").or_else(|| id.strip_suffix(".EXE")).unwrap_or(id).to_string(),
            };
            names.insert(id.clone(), Value::String(name));
        }
        let pinned: Vec<(u64, i32)> = self.engine.pinned().iter().map(|&(id, pid)| (id, pid)).collect();
        let pinned: Vec<Value> = pinned
            .into_iter()
            .map(|(id, pid)| {
                let name = self.app_name(pid, id);
                json!({ "id": id, "name": name })
            })
            .collect();
        let hex = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        let checked = crate::updater::quiet().map(|(at, how)| {
            let (result, message) = match how {
                Quiet::Checking => ("checking", None),
                Quiet::Done => ("done", None),
                Quiet::Failed(m) => ("failed", Some(m)),
            };
            json!({ "at": at, "result": result, "message": message })
        });
        let pc = json!({
            "name": phone::computer_name(),
            "device": self.phone.name(device),
            "now": unix_now(),
            "dark": self.engine.settings().dark_look_in_use(self.engine.environment().dark),
            "accent": format!("#{:02x}{:02x}{:02x}", hex(self.accent.r), hex(self.accent.g), hex(self.accent.b)),
            "apps": apps.iter().map(|(id, name)| json!({ "id": id, "name": name })).collect::<Vec<_>>(),
            "names": names,
            "pinned": pinned,
            "hot_corner_taken": false,
            "update": {
                "can_check": crate::updater::available(),
                "waiting": crate::updater::waiting(),
                "checked": checked,
                "changelog": controller::updates_url(),
            },
        });
        focal_core::phone::state(&status, &view, pc)
    }

    /// A request from the Settings window's Phone page: carry out `op`
    /// (`panel` only looks), then say what the page shows.
    fn phone_page(&mut self, op: &str, index: Option<usize>) -> std::result::Result<serde_json::Value, String> {
        match op {
            "panel" => {}
            "pair" => self.phone.start_pairing(Instant::now()).map(|_| ())?,
            "allow" => {
                if let Some(name) = self.phone.allow(unix_now()) {
                    log::info!("phone: {name} can now control Focal");
                }
            }
            "deny" => self.phone.deny(),
            "cancel" => self.phone.cancel_pairing(),
            "remove" => self.phone.remove(index.ok_or("which phone?")?),
            _ => return Err(format!("unknown phone request: {op}")),
        }
        // The firewall rule may have just been added.
        self.follow_phone(true);
        Ok(self.phone_panel())
    }

    /// What the Phone page shows.
    fn phone_panel(&self) -> serde_json::Value {
        use focal_core::phone::PairingView;
        use serde_json::json;
        let on = self.engine.settings().general.phone_remote;
        let listening = self.phone_server.is_some();
        let host = if listening { phone::host_name() } else { None };
        let address = if listening { phone::address() } else { None };
        let view = self.phone.view(Instant::now(), unix_now());
        let pairing = match &view.pairing {
            // The `.local` name first: it survives a new address. Some
            // browsers can't look it up, so the page can offer the address.
            Some(PairingView::Code(secret)) => match (&host, &address) {
                (Some(h), a) => json!({
                    "url": focal_core::phone::pairing_url(h, secret),
                    "address_url": a.as_ref().map(|a| focal_core::phone::pairing_url(a, secret)),
                }),
                (None, Some(a)) => json!({ "url": focal_core::phone::pairing_url(a, secret) }),
                (None, None) => serde_json::Value::Null,
            },
            Some(PairingView::Asking { name, code }) => json!({ "name": name, "code": code }),
            None => serde_json::Value::Null,
        };
        // What stands in the way, while it is on.
        let reach = if on && self.phone_error.is_none() {
            match phone::reach() {
                phone::Reach::Open => json!(null),
                phone::Reach::NeedsRule => json!({ "kind": "rule" }),
                phone::Reach::Public(name) => json!({ "kind": "public", "network": name }),
                phone::Reach::Domain(name) => json!({ "kind": "domain", "network": name }),
                phone::Reach::Policy => json!({ "kind": "policy" }),
            }
        } else {
            json!(null)
        };
        json!({
            "on": on,
            "listening": listening,
            "error": self.phone_error,
            "problem": reach,
            "host": host,
            "address": address,
            "port": focal_core::phone::port(),
            "pairing": pairing,
            "devices": view.devices.iter().map(|(name, used)| json!({ "name": name, "used": used })).collect::<Vec<_>>(),
            "rule": !on && phone::rule_exists(),
        })
    }

    fn timer(&mut self, id: usize) {
        match id {
            TIMER_TICK => self.tick(),
            TIMER_FRAME => self.draw(false),
            TIMER_GRACE => {
                self.grace_pending = false;
                self.observe();
            }
            TIMER_REBUILD => self.rebuild(),
            TIMER_SAVE => match self.file.write_all(self.engine.settings()) {
                Ok(text) => self.written.saved(text),
                Err(e) => log::error!("could not save settings: {e}"),
            },
            TIMER_PEEK => self.handle(Command::Resume(Suspension::Peek), self.peek_source),
            TIMER_SAMPLE => self.sample(),
            TIMER_STRIP_GRACE => {
                self.strip_grace = false;
                if self.strip_below.is_none() {
                    self.hide_strip();
                }
            }
            strip::TIMER => {
                if let Some(s) = &mut self.strip {
                    s.motion_done();
                }
            }
            // One-shot timers: observe once more.
            TIMER_FOLLOW_UP | TIMER_OBSERVE | TIMER_STRIP_LIT => self.observe(),
            _ => {}
        }
    }
}

fn build_overlays(c: &Compositor, instance: HINSTANCE, screens: &[Screen]) -> Vec<DisplayOverlays> {
    screens
        .iter()
        .filter_map(|s| DisplayOverlays::new(c, instance, s).inspect_err(|e| log::error!("display {}: no overlay: {e}", s.id)).ok())
        .collect()
}

/// A foreground change: look now, and again once the window is raised.
/// Other window events: look shortly.
unsafe extern "system" fn on_event(_: HWINEVENTHOOK, event: u32, hwnd: HWND, id_object: i32, id_child: i32, _: u32, _: u32) {
    if id_object != OBJID_WINDOW.0 || id_child != CHILDID_SELF as i32 || hwnd.is_invalid() {
        return;
    }
    if event == EVENT_SYSTEM_FOREGROUND {
        if with(Controller::observe).is_none() {
            observe_soon();
        }
        unsafe { SetTimer(Some(MAIN.get()), TIMER_FOLLOW_UP, FOLLOW_UP_MS, None) };
    } else if unsafe { GetAncestor(hwnd, GA_ROOT) } == hwnd {
        observe_soon();
    }
}

unsafe extern "system" fn main_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER => {
            let id = wparam.0;
            if matches!(id, TIMER_FOLLOW_UP | TIMER_OBSERVE | TIMER_GRACE | TIMER_REBUILD | TIMER_SAVE | TIMER_PEEK | TIMER_STRIP_GRACE | TIMER_STRIP_LIT | strip::TIMER) {
                unsafe {
                    let _ = KillTimer(Some(hwnd), id);
                }
            }
            if with(|c| c.timer(id)).is_none() && !matches!(id, TIMER_FRAME | TIMER_TICK | TIMER_SAMPLE | TIMER_STRIP_GRACE | strip::TIMER) {
                observe_soon();
            }
            LRESULT(0)
        }
        tray::WM_TRAY => {
            // Version 4: the event is in the low word.
            let event = (lparam.0 & 0xffff) as u32;
            let secondary = match event {
                // NIN_KEYSELECT (NIN_SELECT | NINF_KEY) is missing from the bindings.
                NIN_SELECT | 0x401 => false,
                WM_CONTEXTMENU => true,
                _ => return LRESULT(0),
            };
            if with(|c| c.tray_clicked(secondary)) == Some(true) {
                // Shown outside the controller: the menu runs a message loop.
                let items = with(|c| c.menu()).unwrap_or_default();
                if let Some(id) = tray::pop_menu(hwnd, &items) {
                    with(|c| c.menu_chosen(id));
                }
            }
            LRESULT(0)
        }
        WM_REMOTE => {
            let job = unsafe { remote::take(lparam) };
            let answer = with(|c| match &job.ask {
                remote::Ask::Request(request) => c.remote(request.clone(), job.source),
                remote::Ask::Phone { op, index } => c.phone_page(op, *index),
            });
            match answer {
                Some(answer) => {
                    let _ = job.reply.send(answer);
                }
                // Busy (a menu is open, say): try again on a later turn.
                None => remote::retry(hwnd, job),
            }
            LRESULT(0)
        }
        phone::WM_PHONE => {
            let call = unsafe { phone::take(lparam) };
            match with(|c| c.phone_call(&call.path, &call.body, call.peer)) {
                Some(answer) => {
                    let _ = call.reply.send(answer);
                }
                None => phone::retry(hwnd, call),
            }
            LRESULT(0)
        }
        crate::updater::WM_UPDATE_FOUND => {
            with(|c| c.update_status());
            LRESULT(0)
        }
        // Not inside the controller: WinSparkle's window may run a message loop.
        crate::updater::WM_CHECK_UPDATES => {
            crate::updater::check_now();
            LRESULT(0)
        }
        WM_REMOTE_QUIT => {
            let source = if wparam.0 == 1 { Source::Url } else { Source::Cli };
            with(|c| c.handle(Command::Quit, source));
            LRESULT(0)
        }
        m if m != 0 && m == TASKBAR_CREATED.get() => {
            with(|c| c.tray.recreate());
            LRESULT(0)
        }
        WM_HOTKEY => {
            if let Some(command) = hotkeys::command(wparam.0 as i32) {
                with(|c| c.handle(command, Source::Hotkey));
            }
            LRESULT(0)
        }
        WM_DISPLAYCHANGE => {
            with(|c| c.schedule_rebuild("displays changed"));
            LRESULT(0)
        }
        WM_SETTINGCHANGE | WM_THEMECHANGED | WM_SYSCOLORCHANGE | WM_DWMCOLORIZATIONCOLORCHANGED => {
            with(|c| {
                c.check_environment();
                // A light or dark taskbar: glyphs to match.
                c.tray.refresh();
            });
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_POWERBROADCAST => {
            match wparam.0 {
                PBT_APMSUSPEND => {
                    with(|c| c.handle(Command::Suspend(Suspension::Sleep), Source::System));
                }
                PBT_APMRESUMESUSPEND | PBT_APMRESUMEAUTOMATIC => {
                    with(|c| {
                        c.handle(Command::Resume(Suspension::Sleep), Source::System);
                        c.schedule_rebuild("woke from sleep");
                    });
                }
                _ => {}
            }
            LRESULT(1)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Overlays never take clicks or focus.
unsafe extern "system" fn overlay_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// The app strip takes clicks, but never focus.
unsafe extern "system" fn strip_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_MOUSEMOVE | strip::WM_MOUSELEAVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_CAPTURECHANGED => {
            // Signed: with the mouse captured, a point can be left of or
            // above the window.
            let (x, y) = (i32::from((lparam.0 & 0xffff) as u16 as i16), i32::from(((lparam.0 >> 16) & 0xffff) as u16 as i16));
            with(|c| c.strip_mouse(msg, x, y));
            LRESULT(0)
        }
        // Positions are set by Focal for each display's scale.
        WM_DPICHANGED => LRESULT(0),
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn register_class(instance: HINSTANCE, name: PCWSTR, proc: WNDPROC) -> Result<()> {
    let wc = WNDCLASSW { lpfnWndProc: proc, hInstance: instance, lpszClassName: name, ..Default::default() };
    if unsafe { RegisterClassW(&wc) } == 0 {
        return Err(windows::core::Error::from_thread());
    }
    Ok(())
}

/// Window events worth a fresh look, beyond foreground changes.
const EVENTS: [(u32, u32); 5] = [
    (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
    (EVENT_SYSTEM_MOVESIZEEND, EVENT_SYSTEM_MOVESIZEEND),
    (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
    (EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE),
    (EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED),
];

fn start(url: Option<String>) -> Result<DispatcherQueueController> {
    unsafe {
        if let Err(e) = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) {
            log::warn!("per-monitor DPI awareness: {e}");
        }
    }
    // Windows.UI.Composition needs a dispatcher queue on this thread.
    let options = DispatcherQueueOptions {
        dwSize: size_of::<DispatcherQueueOptions>() as u32,
        threadType: DQTYPE_THREAD_CURRENT,
        apartmentType: DQTAT_COM_STA,
    };
    let queue = unsafe { CreateDispatcherQueueController(options)? };
    let compositor = Compositor::new()?;
    let instance: HINSTANCE = unsafe { GetModuleHandleW(None)? }.into();
    register_class(instance, MAIN_CLASS, Some(main_proc))?;
    register_class(instance, overlay::CLASS, Some(overlay_proc))?;
    strip::register(instance, Some(strip_proc))?;
    // Hidden, top-level (not message-only) so it gets broadcasts such as
    // WM_DISPLAYCHANGE and WM_SETTINGCHANGE.
    let main = unsafe {
        CreateWindowExW(WS_EX_TOOLWINDOW, MAIN_CLASS, w!("Focal"), WS_POPUP, 0, 0, 0, 0, None, None, Some(instance), None)?
    };
    MAIN.set(main);
    TASKBAR_CREATED.set(unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) });

    let file = SettingsFile::new(settings::default_path());
    let (settings, resolved) = controller::load(&file);
    log::info!("Focal {} starting; settings: {}", env!("CARGO_PKG_VERSION"), file.path.display());
    let settings_rx = file.watch();
    let screens = displays::screens();
    let overlays = build_overlays(&compositor, instance, &screens);
    let strip = Strip::new(&compositor, instance, main).inspect_err(|e| log::warn!("app strip unavailable: {e}")).ok();
    let prefs = Preferences::new();
    let mut engine = Engine::new(settings, resolved);
    engine.set_environment(prefs.environment());
    let accent = prefs.accent();
    let startup = engine.startup_actions();
    let memory = Memory::new(engine.settings());
    let gestures = Gestures::new(&engine.settings().gestures);
    let check_updates = engine.settings().general.check_for_updates;
    let controller = Controller {
        main,
        instance,
        compositor,
        engine,
        file,
        settings_rx,
        screens,
        overlays,
        clock: Instant::now(),
        no_window: NoWindowGrace::default(),
        grace_pending: false,
        animating: false,
        prefs,
        accent,
        app_ids: HashMap::new(),
        described: String::new(),
        tray: Tray::new(main),
        own_pid: std::process::id() as i32,
        memory,
        written: SaveEcho::default(),
        peek_source: Source::Cli,
        gestures,
        corner: CornerPeek::default(),
        sampling: None,
        pointer: (0, 0),
        pointer_moved_ms: 0.0,
        reveal_from: None,
        file_drag: false,
        strip,
        strip_shown: None,
        strip_below: None,
        strip_bottom: false,
        strip_grace: false,
        app_names: HashMap::new(),
        focal_processes: HashMap::new(),
        phone: focal_core::phone::Phone::load(focal_core::phone::devices_path()),
        phone_server: None,
        phone_error: None,
        phone_wanted: false,
    };
    APP.with(|a| *a.borrow_mut() = Some(controller));

    for (min, max) in EVENTS {
        let hook = unsafe { SetWinEventHook(min, max, None, Some(on_event), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS) };
        if hook.is_invalid() {
            log::warn!("window events {min:#x}–{max:#x} unavailable");
        }
    }
    unsafe { SetTimer(Some(main), TIMER_TICK, (TICK * 1000.0) as u32, None) };
    remote::register_urls();
    remote::listen(main);
    crate::updater::start(main, check_updates);
    with(|c| {
        for action in startup {
            c.run_action(action);
        }
        c.observe();
        c.update_sampler();
        c.follow_phone(false);
        // The `focal://` URL that started Focal.
        if let Some(url) = url {
            log::info!("url: {url}");
            match focal_core::remote::parse(&url).and_then(|r| c.remote(r, Source::Url)) {
                Ok(_) => {}
                Err(e) => log::warn!("url {url}: {e}"),
            }
        }
    });
    Ok(queue)
}

/// Run Focal until it quits. `url`: a `focal://` URL that started it, to
/// carry out once it is up.
pub fn run(url: Option<String>) {
    let _queue = match start(url) {
        Ok(q) => q,
        Err(e) => {
            log::error!("Focal could not start: {e}");
            std::process::exit(1);
        }
    };
    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

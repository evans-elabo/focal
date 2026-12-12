//! Wires the core engine to macOS: observations in, overlays and the
//! menu-bar item out. Everything here runs on the main thread except the
//! window-list read, which runs on a background queue (ADR-005).

use std::cell::RefCell;
use std::path::PathBuf;
use std::process::Command as Process;
use std::ptr::NonNull;
use std::sync::mpsc::Receiver;

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSApplicationDidChangeScreenParametersNotification, NSColor,
    NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSApplicationActivationOptions, NSColorSpace, NSEvent, NSEventMask, NSEventModifierFlags, NSPasteboard, NSPasteboardNameDrag, NSRunningApplication, NSSystemColorsDidChangeNotification, NSWorkspace, NSWorkspaceActiveSpaceDidChangeNotification,
    NSWorkspaceDidActivateApplicationNotification, NSWorkspaceDidWakeNotification,
    NSWorkspaceScreensDidSleepNotification, NSWorkspaceScreensDidWakeNotification,
    NSWorkspaceSessionDidBecomeActiveNotification, NSWorkspaceSessionDidResignActiveNotification,
    NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification, NSWorkspaceWillSleepNotification,
};
use objc2_foundation::{
    NSArray, NSDistributedNotificationCenter, NSNotification, NSNotificationCenter, NSNotificationName, NSObjectProtocol, NSTimer,
    ns_string,
};

use focal_core::color::Rgb;
use focal_core::corner::{self, CornerPeek};
use focal_core::desktop::DesktopFocus;
use focal_core::plan::Environment;
use focal_core::controller::{self, FRAME, Memory, NoWindowGrace, REBUILD_DELAY, REVEAL_TIME, SAVE_DELAY, SaveEcho, TICK};
use focal_core::remote::Request;
use focal_core::settings::{self, Edge, Reveal, ScreenCorner, SettingsFile, Texture};
use focal_core::shake::{Gestures, Sample};
use focal_core::{Action, App, Bypass, Command, EffectParams, Engine, Snapshot, Source, Suspension, Target};

use crate::barrier::Barrier;
use crate::displays::{self, Screen};
use crate::guard::{self, Guard};
use crate::hotkeys::{HotkeyAction, Hotkeys};
use crate::overlay::{self, DisplaySpaces};
use crate::panel::{self, AppStrip, Panel, PanelAction, PanelState, StripEntry};
use crate::windowlist::Hit;
use crate::remote;
use crate::phone;
use crate::statusbar::{self, StatusBar};
use crate::{keyfilter, login, owner, windowlist};


/// Whether the blur shows and hides by sweeping from the pointer: chosen,
/// and the user has not asked for less motion (then it fades, ADR-023).
fn sweeps(settings: &focal_core::Settings) -> bool {
    settings.general.reveal == Reveal::Cursor && !NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
}
/// Pointer sampling for shake gestures (S8): fast while the pointer moves,
/// slow while it is still. NSEvent's pointer position needs no permission.
const SAMPLE_FAST: f64 = 1.0 / 120.0;
const SAMPLE_SLOW: f64 = 1.0 / 15.0;
/// Still for this long (ms): drop to the slow rate.
const POINTER_IDLE_MS: f64 = 500.0;

pub fn settings_path() -> PathBuf {
    settings::default_path()
}

/// Windows smaller than this either way aren't offered by "Pin a window…".
const PICK_MIN: f64 = 120.0;

/// A window offered by "Pin a window…".
#[derive(Clone, Debug)]
struct WindowChoice {
    id: u64,
    pid: i32,
    label: String,
    /// The owning app's bundle ID, for its icon.
    app: Option<String>,
}

struct Controller {
    /// What the items of the last "Pin a window…" menu were.
    picker: Vec<WindowChoice>,
    /// Bundle IDs by process, for app groups (`None`: the process has none).
    bundle_ids: std::collections::HashMap<i32, Option<String>>,
    mtm: MainThreadMarker,
    engine: Engine,
    file: SettingsFile,
    settings_rx: Receiver<String>,
    screens: Vec<Screen>,
    overlays: Vec<DisplaySpaces>,
    /// The active Space changed: pick each display's overlay pair again
    /// at the next observation.
    space_changed: bool,
    /// Mission Control is open: the blur is paused.
    mission_control: bool,
    /// When Mission Control last closed (the adapter's clock).
    mission_control_closed: f64,
    /// A Space is sliding: observations change nothing until it ends.
    sliding: bool,
    /// Effect and accent from the last render, for fade frames.
    drawn: Option<(EffectParams, Rgb)>,
    /// Runs only while a fade is in progress.
    frame_timer: Option<Retained<NSTimer>>,
    clock: std::time::Instant,
    /// When the front app was first seen without a window, and the timer
    /// that looks again once the grace period is over.
    no_window: NoWindowGrace,
    grace_timer: Option<Retained<NSTimer>>,
    gestures: Gestures,
    /// The pointer-sampling timer and whether it runs at the fast rate.
    sampler: Option<(Retained<NSTimer>, bool)>,
    pointer: (f64, f64),
    pointer_moved_ms: f64,
    status: StatusBar,
    panel: Panel,
    /// The gradient edge and monochrome amount to restore when the panel
    /// turns them back on.
    memory: Memory,
    save_timer: Option<Retained<NSTimer>>,
    /// Our last save, which the watcher reads back.
    written: SaveEcho,
    status_cache: Option<(String, bool, Option<String>, String)>,
    hotkeys: Hotkeys,
    queue: DispatchRetained<DispatchQueue>,
    query_in_flight: bool,
    query_again: bool,
    stack: Vec<u64>,
    own_pid: i32,
    rebuild_timer: Option<Retained<NSTimer>>,
    /// Ends a peek asked for by URL or command line.
    peek_timer: Option<Retained<NSTimer>>,
    /// The desktop was clicked and may still have focus (F24).
    desktop_focus: Option<DesktopFocus>,
    /// Where the blur last started to show or hide from, and how far it
    /// has to go to reach every display's corners (the cursor reveal).
    reveal_from: Option<((f64, f64), f64)>,
    /// Corner Peek's state (ADR-022).
    corner: CornerPeek,
    /// Each display's app-wide holes, from the last plan.
    masks: Vec<(u32, Vec<focal_core::plan::MaskStep>)>,
    /// While the left button is down: the drag pasteboard's count at the
    /// press, and whether a file drag has begun since.
    drag_watch: Option<DragWatch>,
    /// The strip of apps behind the blur (ADR-035), what it was last laid
    /// out for, and the window it sits below while it shows.
    strip: AppStrip,
    strip_shown: Option<focal_core::strip::Strip>,
    strip_below: Option<u64>,
    /// The strip is along the bottom (it stays there while it can).
    strip_bottom: bool,
    /// Hides the strip once there has been nothing to list for a moment.
    strip_hide_timer: Option<Retained<NSTimer>>,
    /// The phone remote (ADR-037): paired phones, the listener while it is
    /// on, why it couldn't start, and the setting it last followed.
    phone: focal_core::phone::Phone,
    phone_server: Option<focal_core::phone::http::Server>,
    phone_error: Option<String>,
    /// The pairing code opens this Mac's IP address, not its `.local` name.
    phone_by_address: bool,
    phone_wanted: bool,
    /// Redraws the panel when a pairing code runs out.
    phone_timer: Option<Retained<NSTimer>>,
    /// Display names of apps in the ignore list and groups, for phones.
    phone_names: std::collections::HashMap<String, String>,
    /// Guest Lock's barrier (ADR-038), and while a lock is on: the timer
    /// that keeps its holes on the locked windows, and the settings file's
    /// newest text, held until the lock ends.
    barrier: Barrier,
    /// While a lock is on and a mouse button is down: keeps the holes on
    /// the locked windows as they are dragged or resized.
    follow_timer: Option<Retained<NSTimer>>,
    held_settings: Option<String>,
    /// The windows chosen in the Guest Lock card, for this session.
    lock_choice: Vec<(u64, i32)>,
    /// What the items of the last "Add a window…" menu were.
    lock_picker: Vec<WindowChoice>,
    /// A browser's Guest window asked for from the Guest Lock card: it
    /// takes the place of that browser's chosen windows when it shows.
    pending_guest: Option<PendingGuest>,
    /// Apps hidden because they came forward during a lock, each with when
    /// it was last told to hide, to show again when the lock ends; and the
    /// one in front now, if any.
    hidden_apps: Vec<(i32, f64)>,
    /// The app whose coming forward raised the unlock prompt that is up:
    /// if the owner unlocks, it comes forward.
    reached_for: Option<i32>,
    /// During a lock without the keyboard filter: looks at the windows ten
    /// times a second.
    watch_timer: Option<Retained<NSTimer>>,
    /// When the lock started (the adapter's clock).
    lock_started_at: f64,
    /// After the owner wasn't verified on another desktop: how often the
    /// locked app has been asked forward, and when last.
    bringing_back: Option<(u32, f64)>,
    intruder: Option<Intruder>,
    /// The helper that locks the Mac if Focal stops during a lock.
    guard: Option<Guard>,
    /// During a lock: the window server last said the lock screen was up.
    screen_was_locked: bool,
    /// During a lock: "time is up" has been said.
    expiry_announced: bool,
    /// During a lock: none of the locked windows was on screen at the last
    /// look (the guest went to another desktop).
    lock_away: bool,
    /// When the owner was last not verified (the adapter's clock).
    returned_at: f64,
    /// When closed windows were last looked for (the adapter's clock).
    closed_checked: f64,
}

/// A browser's Guest window on its way (see `open_guest_window`).
struct PendingGuest {
    pid: i32,
    /// The browser's windows when it was asked; the new one is not here.
    known: Vec<u64>,
    /// Given up on after this (the adapter's clock, s).
    until: f64,
}

/// How long a browser gets to show the Guest window asked for (s).
const GUEST_WAIT: f64 = 15.0;

/// An app that came forward during a guest lock.
struct Intruder {
    pid: i32,
    name: String,
    /// When it was first seen in front, and how often and when it was
    /// last sent away.
    since: f64,
    tries: u32,
    tried_at: f64,
    /// The owner has been asked for since it came forward.
    asked: bool,
}

struct DragWatch {
    timer: Retained<NSTimer>,
    start: isize,
    dragging: bool,
}

thread_local! {
    static APP: RefCell<Option<Controller>> = const { RefCell::new(None) };
}

/// Run `f` on the controller, or `None` if it is busy (re-entrant call).
fn with<R>(f: impl FnOnce(&mut Controller) -> R) -> Option<R> {
    APP.with(|a| a.try_borrow_mut().ok()?.as_mut().map(f))
}

/// Handle a command now, or on the next main-queue turn if the controller
/// is busy (e.g. a menu action while the menu is being shown).
fn send(command: Command, source: Source) {
    let busy = APP.with(|a| match a.try_borrow_mut() {
        Ok(mut guard) => {
            if let Some(c) = guard.as_mut() {
                c.handle(command.clone(), source);
            }
            false
        }
        Err(_) => true,
    });
    if busy {
        DispatchQueue::main().exec_async(move || send(command, source));
    }
}

/// Carry out a URL or command-line request; `None` if the controller is
/// busy. Replies with the state afterwards.
fn run_remote(request: Request, source: Source) -> Option<Result<serde_json::Value, String>> {
    with(|c| c.remote(request, source))
}

/// A call from a phone, on the main thread (ADR-037).
fn phone_api(path: &str, body: &[u8], peer: std::net::IpAddr) -> Option<(u16, String)> {
    with(|c| c.phone_call(path, body, peer))
}

/// The time now, in Unix seconds, for "last used".
fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// A scheduled check found an update, or it was seen: refresh the
/// menu-bar item, on the next main-queue turn (Sparkle may call in while
/// the controller is busy).
pub fn update_reminder_changed() {
    DispatchQueue::main().exec_async(|| {
        with(|c| c.update_status(true));
    });
}

/// Open a web page in the default browser. Focal itself never goes online
/// (ADR-026): the browser does.
pub fn open_link(link: &str) {
    if let Some(url) = objc2_foundation::NSURL::URLWithString(&objc2_foundation::NSString::from_str(link)) {
        NSWorkspace::sharedWorkspace().openURL(&url);
    }
}

pub fn dispatch(command: Command) {
    send(command, Source::Menu);
}

pub fn hotkey_pressed(action: HotkeyAction) {
    let command = match action {
        HotkeyAction::Toggle => Command::Toggle,
        HotkeyAction::IgnoreApp => Command::ToggleIgnoreFrontmost,
        HotkeyAction::Settings => Command::OpenSettings,
        HotkeyAction::Pin => Command::TogglePinFocused,
        // One key for both: the owner's way in and out. Busy: try again
        // on the next turn, so the press is never lost.
        HotkeyAction::Lock => match with(|c| c.engine.lock().locked()) {
            Some(true) => Command::Unlock,
            Some(false) => Command::Lock,
            None => {
                DispatchQueue::main().exec_async(move || hotkey_pressed(action));
                return;
            }
        },
    };
    send(command, Source::Hotkey);
}

/// The system's unlock prompt answered. Not verified, and still locked:
/// back to the locked windows (queued after the answer, which `send` may
/// queue too).
fn owner_answered(proof: focal_core::lock::Proof) {
    // Noted before anything else: the app that was in front before the
    // prompt is coming back this instant, and must not raise another one.
    if proof != focal_core::lock::Proof::Verified {
        with(|c| c.returned_at = c.now());
    }
    send(Command::OwnerAnswered(proof), Source::System);
    return_to_lock_soon();
}

/// Queue `return_to_lock`, again if the controller is busy: it must not be
/// lost, or a guest could be left outside the locked windows.
fn return_to_lock_soon() {
    DispatchQueue::main().exec_async(|| {
        if with(Controller::return_to_lock).is_none() {
            return_to_lock_soon();
        }
    });
}

/// A click during a guest lock, on one of Focal's windows. On a click
/// catcher (anywhere but the locked windows) it asks for the owner.
fn lock_click(window: isize) {
    DispatchQueue::main().exec_async(move || {
        with(|c| {
            if c.engine.lock().locked() && c.barrier.owns(window) {
                log::debug!("guest lock: a click outside the locked windows; asking for the owner");
                c.handle(Command::Unlock, Source::Menu);
            }
        });
    });
}

/// Who macOS lists under Accessibility for this Focal: "Focal" when it runs
/// as Focal.app, else the terminal it was started from (macOS asks the app
/// that started a bare program, not the program).
fn accessibility_holder() -> String {
    let bundled = objc2_foundation::NSBundle::mainBundle().bundlePath().to_string().ends_with(".app");
    if bundled { "Focal".into() } else { "the terminal app you started Focal from".into() }
}

/// How the lock hotkey reads in the menu ("⌃⌥⌘L").
pub fn lock_hint() -> String {
    focal_core::hotkey::parse_hotkey(focal_core::platform::LOCK_HOTKEY).ok().flatten().map(|h| h.to_string()).unwrap_or_default()
}

/// How often the barrier's holes follow the locked windows while a mouse
/// button is down: display rate (S2). Otherwise the regular `TICK` does.
const LOCK_FOLLOW: f64 = 1.0 / 60.0;
/// An app that came forward during a lock is sent away again this long
/// (s) after the last try, if it is still in front: hiding and switching
/// take up to 50 ms to show in the app in front (S11).
const HIDE_EVERY: f64 = 0.3;
/// How often the watchdog tries to send one app away before it leaves it
/// under the blur.
const HIDE_TRIES: u32 = 5;
/// How often the windows are looked at during a lock without the keyboard
/// filter (s). Each look is a round trip to the window server off the main
/// thread, 1 to 2 ms (S2).
const LOCK_WATCH: f64 = 0.1;
/// When to look again after an app was told to hide or a slide ended (s).
const SETTLE: [f64; 2] = [0.08, 0.3];
/// How long an app told to hide may still have windows on screen (s):
/// for that long they aren't painted over the locked windows. Hiding took
/// up to 50 ms in S11.
const HIDE_SETTLE: f64 = 0.4;
/// As a lock starts, apps that come forward this long (s) just go: hiding
/// the app that was in front can bring another forward before the locked
/// one arrives.
const START_GRACE: f64 = 1.0;
/// How often, and how far apart (s), the locked app is asked forward after
/// a Cancel on another desktop, before giving up.
const BRING_BACK_TRIES: u32 = 4;
const BRING_BACK_EVERY: f64 = 0.5;
/// After the owner wasn't verified, apps that come forward this long (s)
/// are sent away without asking again: the app that was in front before
/// the prompt comes back by itself as the prompt closes.
const RETURN_GRACE: f64 = 1.5;
/// How often closed windows are looked for (s): each look at a window not
/// on screen is a round trip to the window server.
const CLOSED_EVERY: f64 = 1.0;
/// How long windows take to grow back from Mission Control's thumbnails
/// after it closes (s); during a lock their frames are ignored meanwhile.
/// The logs showed thumbnail frames 2 ms after it closed.
const MC_SETTLE: f64 = 0.6;

pub fn status_item_clicked(secondary: bool) {
    let mtm = MainThreadMarker::new().expect("main thread");
    // During a guest lock the menu-bar item is under the barrier. If it is
    // reached anyway, it only asks to unlock: the panel and the menu
    // would offer what the lock refuses.
    match with(|c| c.engine.lock().locked()) {
        Some(true) => {
            send(Command::Unlock, Source::Menu);
            return;
        }
        Some(false) => {}
        // Busy: decide on the next turn, never as if unlocked.
        None => {
            DispatchQueue::main().exec_async(move || status_item_clicked(secondary));
            return;
        }
    }
    let menu = with(|c| {
        if !statusbar::wants_menu(c.engine.settings().general.menu_bar_click, secondary) {
            let state = c.panel_state();
            if let Some(anchor) = c.status.anchor(c.mtm) {
                c.panel.toggle(anchor, &state);
            }
            return None;
        }
        c.panel.close();
        c.update_status(true);
        Some(c.status.handles())
    });
    // Shown outside the borrow: menu actions run while it tracks.
    if let Some(Some((item, menu))) = menu {
        statusbar::pop_menu(mtm, &item, &menu);
    }
}

/// Something was clicked or dragged in the panel.
pub fn panel_action(action: PanelAction) {
    // The panel closes when a lock starts; nothing in it acts during one.
    match with(|c| c.engine.lock().locked()) {
        Some(true) => return,
        Some(false) => {}
        // Busy: decide on the next turn, never as if unlocked.
        None => {
            DispatchQueue::main().exec_async(move || panel_action(action));
            return;
        }
    }
    // The window menus track the mouse, and picking runs while they do:
    // build them with the app's state, show them without.
    if action == PanelAction::PinPicker || action == PanelAction::LockPicker {
        let for_lock = action == PanelAction::LockPicker;
        if let Some(Some((menu, view))) = with(|c| c.window_menu(for_lock)) {
            panel::pop_window_menu(&menu, &view);
        }
        return;
    }
    let again = action.clone();
    if with(move |c| c.panel_action(action)).is_none() {
        DispatchQueue::main().exec_async(move || panel_action(again));
    }
}

/// How long an app gets to come forward before it is asked again.
const ACTIVATE_WAIT: f64 = 0.35;
/// How long the strip waits, with nothing to list, before it goes.
const STRIP_GRACE: f64 = 0.3;
/// After a click in the strip, look at the windows again this soon: the
/// app's windows come up a moment after it activates, and the strip
/// settles sooner than the next regular look (`TICK`).
const STRIP_SETTLE: f64 = 0.12;

/// An app of the strip was clicked: bring it forward, every window, as
/// the Dock and the app switcher do. (One window of it can't be picked:
/// that needs Accessibility access, ADR-009.)
pub fn strip_clicked(pid: i32) {
    let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) else { return };
    let name = app.localizedName().map(|n| n.to_string()).unwrap_or_default();
    // Lit at once, after this click is handled: the chip is still tracking
    // the mouse now.
    DispatchQueue::main().exec_async(move || {
        with(|c| c.strip.chosen(pid));
    });
    let sent = app.activateWithOptions(NSApplicationActivationOptions::ActivateAllWindows);
    log::info!("app strip: switching to {name} (pid {pid}, request sent: {sent})");
    let settle = RcBlock::new(|_t: NonNull<NSTimer>| {
        with(Controller::request_observation);
    });
    unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(STRIP_SETTLE, false, &settle) };
    // macOS may turn down a request from an app that is not in front
    // (cooperative activation, macOS 14 and later; S9). Opening the app
    // again, as a click on its Dock icon does, always brings it forward.
    let block = RcBlock::new(move |_t: NonNull<NSTimer>| {
        let front = NSWorkspace::sharedWorkspace().frontmostApplication().map(|a| a.processIdentifier());
        if front == Some(pid) {
            return;
        }
        let Some(url) = app.bundleURL() else { return };
        log::info!("app strip: {name} did not come forward; opening it instead");
        let configuration = objc2_app_kit::NSWorkspaceOpenConfiguration::configuration();
        NSWorkspace::sharedWorkspace().openApplicationAtURL_configuration_completionHandler(&url, &configuration, None);
    });
    unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(ACTIVATE_WAIT, false, &block) };
}

pub fn close_panel() {
    with(|c| c.panel.close());
}

/// A click outside the panel. On the menu-bar icon it is left to the
/// icon's own action, which closes the panel: closing here too would
/// have that action open it again.
pub fn panel_outside_click() {
    with(|c| {
        if !c.panel.on_anchor(NSEvent::mouseLocation()) {
            c.panel.close();
        }
    });
}

pub fn toggle_launch_at_login() {
    with(|c| {
        // It writes the settings file, which waits during a lock.
        if c.engine.lock().locked() {
            return;
        }
        let next = !c.engine.settings().general.launch_at_login;
        if let Err(e) = c.file.write_bool("general", "launch_at_login", next) {
            log::error!("could not save launch_at_login: {e}");
            return;
        }
        // Apply now rather than on the watcher's next poll.
        c.reload_settings_file();
    });
}

/// The process that owns the desktop: Finder.
fn desktop_owner() -> Option<i32> {
    let apps = NSRunningApplication::runningApplicationsWithBundleIdentifier(ns_string!("com.apple.finder"));
    apps.firstObject().map(|a| a.processIdentifier())
}

/// A mouse click anywhere (a global monitor: no permission needed).
fn mouse_down(left: bool) {
    with(|c| {
        if c.engine.lock().locked() {
            // Most likely a drag or resize of a locked window: its hole
            // follows it while the button is down.
            c.follow_drag();
            return;
        }
        c.check_desktop_click();
        if left {
            c.watch_for_drag();
        }
    });
}

/// How often to look for a file drag while the left button is down.
const DRAG_POLL: f64 = 0.05;

/// Pasteboard types that mean files: real ones and promised ones (dragged
/// out of Photos, Mail and the like).
const FILE_TYPES: [&str; 3] = ["public.file-url", "com.apple.pasteboard.promised-file-url", "com.apple.NSFilePromiseItemMetaData"];

fn drag_pasteboard() -> Retained<NSPasteboard> {
    NSPasteboard::pasteboardWithName(unsafe { NSPasteboardNameDrag })
}

/// Whether the drag pasteboard holds files.
fn dragging_files(pb: &NSPasteboard) -> bool {
    pb.types().is_some_and(|types| types.iter().any(|t| FILE_TYPES.contains(&t.to_string().as_str())))
}

/// Where the Dock is, as far as can be told: on each display, the strip
/// along the bottom, left or right edge that the screen's usable area
/// leaves out (CoreGraphics coordinates). Nothing when the Dock hides
/// itself: then it only shows when the pointer is pushed against the edge.
/// (The Dock's own window is display-sized, so the window list can't say.)
fn dock_strips(mtm: MainThreadMarker, screens: &[Screen]) -> Vec<focal_core::Rect> {
    /// Thinner than this is the gap macOS leaves for a hidden Dock.
    const MIN: f64 = 8.0;
    let mut strips = Vec::new();
    for s in screens {
        let (Some(v), f) = (displays::usable(mtm, s), s.cg_frame) else { continue };
        let bottom = (f.y + f.h) - (v.y + v.h);
        let left = v.x - f.x;
        let right = (f.x + f.w) - (v.x + v.w);
        if bottom > MIN {
            strips.push(focal_core::Rect::new(f.x, v.y + v.h, f.w, bottom));
        }
        if left > MIN {
            strips.push(focal_core::Rect::new(f.x, f.y, left, f.h));
        }
        if right > MIN {
            strips.push(focal_core::Rect::new(v.x + v.w, f.y, right, f.h));
        }
    }
    strips
}

fn frontmost_app() -> Option<App> {
    let a = NSWorkspace::sharedWorkspace().frontmostApplication()?;
    Some(App {
        pid: a.processIdentifier(),
        id: a.bundleIdentifier().map(|s| s.to_string()),
        name: a.localizedName().map(|s| s.to_string()),
    })
}

fn accent() -> Rgb {
    let c = NSColor::controlAccentColor();
    match c.colorUsingColorSpace(&NSColorSpace::sRGBColorSpace()) {
        Some(c) => Rgb { r: c.redComponent(), g: c.greenComponent(), b: c.blueComponent() },
        None => Rgb::hex(0x0A84FF),
    }
}

impl Controller {
    fn handle(&mut self, command: Command, source: Source) {
        self.engine.tick(self.now());
        if matches!(command, Command::Lock | Command::LockWindows(_)) && !self.engine.lock().locked() {
            // A lock nobody could end must not start: on a Mac with no
            // login password the system can't verify anyone.
            if !owner::can_verify() {
                log::warn!("guest lock: this Mac can't verify its owner (no login password?), so there is nothing to unlock with");
                return;
            }
            // Accessibility can be granted or taken away at any time.
            self.engine.set_strict_available(keyfilter::trusted());
        }
        for action in self.engine.handle(command, source) {
            self.run_action(action);
        }
        crate::updater::follow(self.engine.settings().general.check_for_updates);
        self.follow_phone();
        self.render();
    }

    /// Start or stop listening for phones as the setting changes.
    fn follow_phone(&mut self) {
        let wanted = self.engine.settings().general.phone_remote;
        if wanted == self.phone_wanted {
            return;
        }
        self.phone_wanted = wanted;
        if wanted {
            match phone::start(phone_api) {
                Ok(server) => {
                    self.phone_server = Some(server);
                    self.phone_error = None;
                }
                Err(e) => {
                    log::error!("phone: could not listen on port {}: {e}", focal_core::phone::port());
                    let port = focal_core::phone::port();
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
                std::thread::spawn(move || server.stop());
            }
        }
    }

    /// Answer a phone's API call (`focal_core::phone::api`).
    fn phone_call(&mut self, path: &str, body: &[u8], peer: std::net::IpAddr) -> (u16, String) {
        use focal_core::phone::{self as core_phone, Step};
        // A phone can't prove it is in the owner's hand (ADR-038).
        if self.engine.lock().pauses_phone() {
            return (503, r#"{"ok":false,"error":"locked","message":"Focal is locked to a window. Unlock it on the Mac first."}"#.into());
        }
        if self.phone_server.is_none() {
            return (503, r#"{"ok":false,"error":"off","message":"Control from your phone is off in Focal's settings."}"#.into());
        }
        let (code, reply) = match core_phone::api(&mut self.phone, path, body, peer, std::time::Instant::now(), unix_now()) {
            Step::Reply(code, reply) => (code, reply),
            Step::Paired(code, reply) => {
                self.schedule_phone_expiry();
                // Bring the question to the person's attention.
                panel::announce(self.mtm, "A phone asks to control Focal. Allow or deny it in More settings.");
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
        if self.panel.is_open() {
            let state = self.panel_state();
            self.panel.update(&state);
        }
        (code, reply.to_string())
    }

    /// Do what a paired phone asked. The answer is what it asked for, if
    /// that is more than the state (the windows that can be pinned).
    fn phone_op(&mut self, a: &focal_core::phone::Authorised) -> Result<serde_json::Value, String> {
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
                let windows: Vec<Value> = self.pin_choices().iter().map(|w| json!({ "id": w.id, "pid": w.pid, "label": w.label })).collect();
                return Ok(json!({ "windows": windows }));
            }
            Op::Pin { id, pid } => {
                // Only a window that is on offer, so a phone can't pin
                // something Focal wouldn't list.
                if !self.pin_choices().iter().any(|w| w.id == *id && w.pid == *pid) {
                    return Err("That window isn't on screen any more".into());
                }
                self.handle(Command::Pin(*id, *pid), Source::Phone);
                self.request_observation();
            }
            Op::Unpin { id } => {
                if self.engine.pinned().iter().any(|(w, _)| w == id) {
                    self.handle(Command::Unpin(*id), Source::Phone);
                }
            }
            Op::CheckUpdates => crate::updater::check_quietly(unix_now())?,
            Op::Invite => {
                let secret = self.phone.invite(&a.device, unix_now())?;
                return Ok(json!({ "secret": secret }));
            }
            // Guest Lock (ADR-038): the panel's card, from the phone.
            Op::LockWindows => {
                let chosen: Vec<u64> = self.lock_choice.iter().map(|(id, _)| *id).collect();
                let windows: Vec<Value> = self.window_choices(&chosen).iter().map(|w| json!({ "id": w.id, "pid": w.pid, "label": w.label })).collect();
                return Ok(json!({ "windows": windows }));
            }
            Op::LockAdd { id, pid } => {
                let chosen: Vec<u64> = self.lock_choice.iter().map(|(id, _)| *id).collect();
                if !self.window_choices(&chosen).iter().any(|w| w.id == *id && w.pid == *pid) {
                    return Err("That window isn't on screen any more".into());
                }
                self.lock_choice.push((*id, *pid));
            }
            Op::LockRemove { id } => self.lock_choice.retain(|(w, _)| w != id),
            Op::LockGuest { id } => {
                let pid = self.lock_choice.iter().find(|(w, _)| w == id).map(|(_, pid)| *pid).ok_or("That window isn't in Guest Lock any more")?;
                self.open_guest_window(pid);
                if self.pending_guest.is_none() {
                    return Err("Focal couldn't open a Guest window of that browser".into());
                }
            }
            Op::LockNow => {
                if self.lock_choice.is_empty() {
                    return Err("Add a window for your guest first".into());
                }
                self.handle(Command::LockWindows(self.lock_choice.clone()), Source::Phone);
                if !self.engine.lock().locked() {
                    let why = if !owner::can_verify() {
                        "This Mac has no login password, so nothing could unlock it."
                    } else {
                        "None of the chosen windows is on the Mac's screen now."
                    };
                    log::info!("guest lock: not started from a phone: {why}");
                    return Err(why.into());
                }
                return Ok(json!({ "locked": true }));
            }
        }
        self.update_status(false);
        Ok(Value::Null)
    }

    /// The Guest Lock card as a phone shows it: the chosen windows, a word
    /// on any browser among them, and how it will lock. By window, never
    /// by process (`focal_core::phone::state`).
    fn phone_lock(&self) -> serde_json::Value {
        use serde_json::json;
        let card = self.lock_panel();
        let browsers: Vec<serde_json::Value> = card
            .browsers
            .iter()
            .filter_map(|b| {
                let id = self.lock_choice.iter().find(|(_, pid)| *pid == b.pid)?.0;
                Some(json!({ "id": id, "name": b.name, "guest": b.guest }))
            })
            .collect();
        json!({
            "windows": card.windows.iter().map(|w| json!({ "id": w.id, "name": w.name })).collect::<Vec<_>>(),
            "browsers": browsers,
            "strict": card.strict,
            "strict_allowed": card.strict_allowed,
            "time_limit": card.time_limit,
            "hotkey": card.hotkey,
            "waiting_for_guest": card.waiting_for_guest,
            "can_verify": owner::can_verify(),
            "accessibility_holder": card.accessibility_holder,
        })
    }

    /// What a phone is shown (`focal_core::phone::state`): the state, the
    /// settings as the panel edits them, and what only the Mac knows.
    fn phone_state(&mut self, device: &str) -> serde_json::Value {
        use crate::updater::Quiet;
        use serde_json::{Value, json};
        let view = self.editable();
        let status = focal_core::status::json(&self.engine.status(), &view);
        let apps = panel::running_apps();
        // Names for the apps in the lists, running or not. Looking one up
        // reads its bundle, so each is looked up once.
        let mut names = serde_json::Map::new();
        let listed = view.rules.ignored_apps.iter().chain(view.rules.groups.iter().flat_map(|g| g.apps.iter()));
        for id in listed {
            let name = match apps.iter().find(|(a, _)| a.eq_ignore_ascii_case(id)) {
                Some((_, name)) => name.clone(),
                None => self.phone_names.entry(id.clone()).or_insert_with(|| panel::app_name(id)).clone(),
            };
            names.insert(id.clone(), Value::String(name));
        }
        let accent = accent();
        let hex = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        let checked = crate::updater::quiet().map(|(at, how)| {
            let (result, message) = match how {
                Quiet::Checking => ("checking", None),
                Quiet::Done => ("done", None),
                Quiet::Failed(m) => ("failed", Some(m)),
            };
            json!({ "at": at, "result": result, "message": message })
        });
        let mac = json!({
            "name": phone::computer_name(),
            "device": self.phone.name(device),
            "now": unix_now(),
            "dark": self.engine.settings().dark_look_in_use(self.engine.environment().dark),
            "accent": format!("#{:02x}{:02x}{:02x}", hex(accent.r), hex(accent.g), hex(accent.b)),
            "apps": apps.iter().map(|(id, name)| json!({ "id": id, "name": name })).collect::<Vec<_>>(),
            "names": names,
            "pinned": self.pinned().iter().map(|p| json!({ "id": p.id, "name": p.name })).collect::<Vec<_>>(),
            "hot_corner_taken": displays::hot_corner_taken(view.gestures.corner_peek),
            "update": {
                "can_check": crate::updater::available(),
                "waiting": crate::updater::waiting(),
                "checked": checked,
                "changelog": controller::updates_url(),
            },
            "lock": self.phone_lock(),
        });
        focal_core::phone::state(&status, &view, mac)
    }

    /// Redraw the panel when the pairing code on show runs out.
    fn schedule_phone_expiry(&mut self) {
        if let Some(t) = self.phone_timer.take() {
            t.invalidate();
        }
        let Some(ends) = self.phone.pairing_ends() else { return };
        let wait = ends.saturating_duration_since(std::time::Instant::now()).as_secs_f64() + 0.05;
        let block = RcBlock::new(|_t: NonNull<NSTimer>| {
            with(|c| {
                c.phone_timer = None;
                let state = c.panel_state();
                c.panel.update(&state);
            });
        });
        self.phone_timer = Some(unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(wait, false, &block) });
    }

    /// What the panel shows of the phone remote.
    fn phone_panel(&self) -> panel::PhonePanel {
        let on = self.engine.settings().general.phone_remote;
        let listening = self.phone_server.is_some();
        panel::PhonePanel {
            on,
            listening,
            error: self.phone_error.clone(),
            host: if listening { phone::host_name() } else { None },
            address: if listening { phone::address() } else { None },
            by_address: self.phone_by_address,
            view: self.phone.view(std::time::Instant::now(), unix_now()),
        }
    }

    fn run_action(&mut self, action: Action) {
        match action {
            Action::PersistIgnoredApps(apps) => {
                if let Err(e) = self.file.write_ignored_apps(&apps) {
                    log::error!("could not save the ignore list: {e}");
                }
            }
            Action::RegisterHotkeys(h) => {
                self.hotkeys.register(&[
                    (HotkeyAction::Toggle, h.toggle),
                    (HotkeyAction::IgnoreApp, h.ignore_app),
                    (HotkeyAction::Settings, h.settings),
                    (HotkeyAction::Pin, h.pin),
                    (HotkeyAction::Lock, self.lock_hotkey(&h)),
                ]);
            }
            Action::SetLaunchAtLogin(on) => login::set(on),
            Action::OpenSettings => {
                let state = self.panel_state();
                match self.status.anchor(self.mtm) {
                    Some(anchor) => self.panel.open_more(anchor, &state),
                    // No menu-bar item to drop the panel from (hidden by the
                    // system, say): the settings file is the fallback.
                    None => {
                        log::warn!("no menu-bar item for the panel; opening the settings file instead");
                        self.reveal(&self.file.path.clone(), true);
                    }
                }
            }
            Action::CheckForUpdates => crate::updater::check_now(self.mtm),
            Action::LockStarted(strength) => self.lock_started(strength),
            Action::VerifyOwner => owner::verify(owner_answered),
            Action::LockEnded(summary) => self.lock_ended(summary),
            Action::Quit => {
                self.barrier.take_down();
                for d in &self.overlays {
                    d.close();
                }
                self.strip.close();
                log::info!("quit");
                std::process::exit(0);
            }
        }
    }

    fn now(&self) -> f64 {
        self.clock.elapsed().as_secs_f64()
    }

    /// The lock hotkey, unless one of the person's own hotkeys is the same.
    fn lock_hotkey(&self, taken: &settings::ResolvedHotkeys) -> Option<focal_core::hotkey::Hotkey> {
        let lock = focal_core::hotkey::parse_hotkey(focal_core::platform::LOCK_HOTKEY).ok().flatten()?;
        let free = ![taken.toggle, taken.ignore_app, taken.settings, taken.pin].contains(&Some(lock));
        if !free {
            log::warn!("hotkey: {lock} is in use by another Focal action, so it won't lock");
        }
        free.then_some(lock)
    }

    fn lock_started(&mut self, strength: focal_core::lock::Strength) {
        // Focal's own panel offers what a lock refuses.
        self.panel.close();
        // The blur goes in front of every other window for the lock. The
        // pairs left on other desktops go: with the lock's settings a blur
        // window may show on every desktop, and one of those over this
        // desktop would blur the locked windows too. Each desktop gets its
        // pair again when it is visited.
        let now = self.now();
        for d in &mut self.overlays {
            d.hide_others(now);
        }
        overlay::set_locked(&self.overlays, true);
        self.reached_for = None;
        self.pending_guest = None;
        self.expiry_announced = false;
        self.lock_away = false;
        self.returned_at = f64::NEG_INFINITY;
        self.lock_started_at = now;
        self.bringing_back = None;
        self.intruder = None;
        // An app that is in front as the lock starts, and isn't one of the
        // locked ones, just goes: that is the lock starting, not someone
        // trying to leave it, so nobody is asked for a password.
        let front = frontmost_app();
        if let Some(app) = self.intruding_app(front.as_ref().map(|a| a.pid)) {
            let name = front.and_then(|a| a.name.or(a.id)).unwrap_or_default();
            self.intruder = Some(Intruder { pid: app.processIdentifier(), name, since: now, tries: 0, tried_at: f64::NEG_INFINITY, asked: true });
            self.send_back(&app, now);
        }
        // A lock starts at an unlocked screen; only a change counts.
        self.screen_was_locked = owner::screen_locked() == Some(true);
        self.start_guard();
        let strict = strength == focal_core::lock::Strength::Strict && keyfilter::start();
        // Without the keyboard filter a guest can swipe to another desktop
        // or open a new window: look ten times a second, so the holes close
        // as a slide starts and the blur is back in front of anything new.
        // (Strict stops the swipes and shortcuts themselves.)
        if !strict {
            let block = RcBlock::new(|_t: NonNull<NSTimer>| {
                with(Controller::request_observation);
            });
            self.watch_timer = Some(unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(LOCK_WATCH, true, &block) });
        }
        let unlock = "To unlock, press Control Option Command L, or click Focal in the menu bar.";
        let text = if strict {
            format!("Locked to the chosen windows, with keyboard shortcuts blocked. {unlock}")
        } else if self.engine.settings().guest_lock.strict {
            // Asked for Strict, got Basic: say so, it isn't obvious.
            log::warn!("guest lock: Strict was chosen, but {} doesn't have Accessibility: this lock is Basic", accessibility_holder());
            format!("Locked to the chosen windows, without Strict: it needs Accessibility. {unlock}")
        } else {
            format!("Locked to the chosen windows. {unlock}")
        };
        panel::announce(self.mtm, &text);
    }

    /// While a lock is on and a mouse button is down, look at the windows
    /// at display rate, so the holes follow a dragged or resized locked
    /// window (S2). It stops when the button comes up. Otherwise the
    /// regular `TICK` and the system's notifications are enough.
    fn follow_drag(&mut self) {
        if self.follow_timer.is_some() {
            return;
        }
        let block = RcBlock::new(|_t: NonNull<NSTimer>| {
            with(|c| {
                if (NSEvent::pressedMouseButtons() == 0 || !c.engine.lock().locked())
                    && let Some(t) = c.follow_timer.take()
                {
                    t.invalidate();
                }
                c.request_observation();
            });
        });
        self.follow_timer = Some(unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(LOCK_FOLLOW, true, &block) });
    }

    /// Each `TICK` of a lock: the time limit, the watchdog's second chance
    /// (the system's notification comes first), and the helper.
    fn lock_tick(&mut self) {
        if self.engine.tick(self.now()) {
            self.render();
        }
        self.check_screen_lock();
        self.watch_front();
        self.keep_bringing_back();
        self.check_guard();
    }

    /// The watchdog: during a lock, an ordinary app that came forward by
    /// the keyboard, the menu bar or Mission Control (the blur stops none
    /// of them) means someone is trying to leave the locked windows. It is
    /// sent away and the owner is asked for (Touch ID or the password). If
    /// the owner is verified the lock ends and that app comes forward; if
    /// not, the guest is where they were. Driven by the system's "an app came forward" notification
    /// and by `TICK`, not by the window list: that one waits out Space
    /// slides and its own queue.
    fn watch_front(&mut self) {
        if !self.engine.lock().locked() {
            return;
        }
        let now = self.now();
        let front = frontmost_app();
        let Some(app) = self.intruding_app(front.as_ref().map(|a| a.pid)) else {
            // Names are logged at debug level only (ADR-038).
            if let Some(i) = self.intruder.take() {
                log::debug!("guest lock: {} left the front {:.2}s after it came forward", i.name, now - i.since);
            }
            return;
        };
        let pid = app.processIdentifier();
        if self.intruder.as_ref().map(|i| i.pid) != Some(pid) {
            let name = front.and_then(|a| a.name.or(a.id)).unwrap_or_else(|| format!("pid {pid}"));
            log::debug!("guest lock: {name} came forward");
            self.intruder = Some(Intruder { pid, name, since: now, tries: 0, tried_at: f64::NEG_INFINITY, asked: false });
        }
        // On the locked windows' own desktop it goes at once, so those
        // windows stay as they are behind the prompt (its window would
        // otherwise sit over them, blurred, for as long as the prompt is
        // up). On the way to another desktop, or on one, it stays until
        // the owner isn't verified: sending it away would slide straight
        // back, twice for an owner who then unlocks.
        // Just after the owner wasn't verified, the app that was in front
        // before the prompt comes back by itself as the prompt closes: it
        // goes too, and nobody is asked a second time.
        // The same as a lock starts (see `START_GRACE`).
        let returning = now < self.returned_at + RETURN_GRACE || now < self.lock_started_at + START_GRACE;
        if returning || !(self.sliding || self.lock_away) {
            self.send_back(&app, now);
        }
        let Some(i) = self.intruder.as_mut() else { return };
        if returning {
            i.asked = true;
            return;
        }
        if !i.asked {
            i.asked = true;
            self.reached_for = Some(pid);
            log::info!("guest lock: another app came forward; asking for the owner");
            // Nothing if the prompt is up already: its answer decides.
            self.handle(Command::Unlock, Source::System);
        }
    }

    /// The app in front, if it is one a lock sends away: an ordinary app
    /// that owns none of the locked windows. Never the system's own (its
    /// unlock prompt, the login window), and never Focal (a regular app
    /// while Sparkle's window is up; hiding it would hide the lock).
    fn intruding_app(&self, front: Option<i32>) -> Option<Retained<NSRunningApplication>> {
        self.engine
            .lock()
            .intruder(front)
            .filter(|pid| *pid != self.own_pid)
            .and_then(NSRunningApplication::runningApplicationWithProcessIdentifier)
            .filter(|a| a.activationPolicy() == NSApplicationActivationPolicy::Regular)
    }

    /// Hide `app` and bring the locked app forward: the guest is back in
    /// the locked windows. Hidden apps are shown again when the lock ends.
    /// Tried every `HIDE_EVERY`, at most `HIDE_TRIES` times per app.
    fn send_back(&mut self, app: &NSRunningApplication, now: f64) {
        let Some(i) = self.intruder.as_mut() else { return };
        if now - i.tried_at < HIDE_EVERY || i.tries >= HIDE_TRIES {
            return;
        }
        i.tried_at = now;
        i.tries += 1;
        let (tries, name, since) = (i.tries, i.name.clone(), i.since);
        if tries == HIDE_TRIES {
            // It won't go. The blur still covers it and its clicks are
            // caught; trying forever would only cost power.
            log::debug!("guest lock: {name} won't leave the front; leaving it under the blur");
        }
        let pid = app.processIdentifier();
        // What it returns can't be trusted: false, and the app hid (S11).
        app.hide();
        match self.hidden_apps.iter_mut().find(|(p, _)| *p == pid) {
            // Only the first try starts the moment its windows are left
            // unpainted: an app that doesn't go is blurred again after it.
            Some(entry) if tries == 1 => entry.1 = now,
            Some(_) => {}
            None => {
                self.hidden_apps.push((pid, now));
                if let Some(guard) = &mut self.guard {
                    guard.hid(pid);
                }
            }
        }
        // Its windows take a moment to leave the screen: look again soon,
        // so nothing of it stays painted over the locked windows.
        self.observe_soon();
        let how = self.bring_back_locked_app(tries);
        log::debug!("guest lock: try {tries} on {name}, {:.2}s after it came forward: hid it and {how}", now - since);
    }

    /// Ask the locked app forward; from the second try, open it again, as a
    /// click on its Dock icon does (macOS may turn down a request from an
    /// app that is not in front, S9). Activating it also brings the desktop
    /// its windows are on back, when the guest went to another one.
    fn bring_back_locked_app(&self, tries: u32) -> &'static str {
        let locked = self.engine.lock().windows().first().map(|(_, pid)| *pid);
        let back = locked.and_then(NSRunningApplication::runningApplicationWithProcessIdentifier);
        // Hidden by Cmd-H before the lock, or by a guest in Basic.
        if let Some(back) = back.as_ref().filter(|b| b.isHidden()) {
            back.unhide();
        }
        match back {
            None => "the locked app is gone",
            Some(back) if tries <= 1 => {
                back.activateWithOptions(NSApplicationActivationOptions::empty());
                "asked the locked app forward"
            }
            Some(back) => match back.bundleURL() {
                Some(url) => {
                    let configuration = objc2_app_kit::NSWorkspaceOpenConfiguration::configuration();
                    NSWorkspace::sharedWorkspace().openApplicationAtURL_configuration_completionHandler(&url, &configuration, None);
                    "opened the locked app again"
                }
                None => "the locked app has no bundle to open",
            },
        }
    }

    /// The owner wasn't verified (Cancel, a failed try, or no prompt could
    /// be shown): back to the locked windows. The app that tried to come
    /// forward is sent away; on another desktop, the locked app is brought
    /// forward, which goes back to its desktop.
    fn return_to_lock(&mut self) {
        if !self.engine.lock().locked() {
            return;
        }
        let now = self.now();
        self.returned_at = now;
        self.reached_for = None;
        log::info!("guest lock: the owner wasn't verified; back to the locked windows");
        if let Some(i) = self.intruder.as_mut() {
            i.tries = 0;
            i.tried_at = f64::NEG_INFINITY;
        }
        match self.intruding_app(frontmost_app().map(|a| a.pid)) {
            Some(app) => {
                if self.intruder.as_ref().map(|i| i.pid) != Some(app.processIdentifier()) {
                    // Came forward while the prompt was up; not seen yet.
                    self.watch_front();
                }
                self.send_back(&app, now);
            }
            None if self.lock_away => {
                let how = self.bring_back_locked_app(1);
                self.bringing_back = Some((1, now));
                log::debug!("guest lock: on another desktop: {how}");
            }
            None => {}
        }
    }

    /// After a Cancel on another desktop: if the locked windows aren't back
    /// (the request was turned down, or the window is minimised), ask
    /// again, opening the locked app as a Dock click does, a few times.
    fn keep_bringing_back(&mut self) {
        let Some((tries, at)) = self.bringing_back else { return };
        let now = self.now();
        if !self.lock_away || tries >= BRING_BACK_TRIES {
            self.bringing_back = None;
        } else if now - at >= BRING_BACK_EVERY {
            let how = self.bring_back_locked_app(tries + 1);
            self.bringing_back = Some((tries + 1, now));
            log::debug!("guest lock: still on another desktop: {how}");
        }
    }

    /// Look at the windows again shortly, twice: after something that takes
    /// the window server a moment (an app hiding, a slide ending).
    fn observe_soon(&self) {
        for delay in SETTLE {
            let block = RcBlock::new(|_t: NonNull<NSTimer>| {
                with(Controller::request_observation);
            });
            unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(delay, false, &block) };
        }
    }

    /// During a lock: when the guest goes to a desktop with none of the
    /// locked windows on it (a swipe, Ctrl-arrow), ask for the owner; if
    /// the owner isn't verified, `return_to_lock` brings the locked app,
    /// and with it its desktop, back. Asked once per time away.
    fn watch_desktop(&mut self) {
        let away = self.engine.lock().away(self.engine.snapshot());
        if away && !self.lock_away {
            log::info!("guest lock: went to another desktop; asking for the owner");
            self.lock_away = true;
            self.handle(Command::Unlock, Source::System);
        }
        self.lock_away = away;
    }

    /// During a lock: has the system's lock screen come up, or been
    /// passed, since the last look? Read from the window server's record,
    /// never from the notifications alone (any process can post those).
    fn check_screen_lock(&mut self) {
        if !self.engine.lock().locked() {
            return;
        }
        match owner::screen_locked() {
            Some(true) if !self.screen_was_locked => {
                self.screen_was_locked = true;
                self.handle(Command::SystemLocked, Source::System);
            }
            Some(false) if self.screen_was_locked => {
                self.screen_was_locked = false;
                self.handle(Command::OwnerSignedIn, Source::System);
            }
            _ => {}
        }
    }

    /// The helper that locks the Mac if Focal stops (see `guard`). A new
    /// one is told which apps are hidden already. If it can't start,
    /// nothing tries again until the next lock.
    fn start_guard(&mut self) {
        match Guard::start() {
            Ok(mut guard) => {
                for (pid, _) in &self.hidden_apps {
                    guard.hid(*pid);
                }
                self.guard = Some(guard);
            }
            Err(e) => {
                self.guard = None;
                log::warn!("guest lock: the helper that locks the Mac if Focal stops did not start ({e}); the lock will end if Focal stops");
            }
        }
    }

    /// While locked: the helper should be there. If it was killed, start
    /// another; if this macOS can't lock the screen, say so once.
    fn check_guard(&mut self) {
        match self.guard.as_mut().map(Guard::state) {
            None | Some(guard::State::Watching) => {}
            Some(guard::State::Unavailable) => {
                self.guard = None;
                log::warn!("guest lock: this macOS has no call to lock the screen; the lock will end if Focal stops");
            }
            Some(guard::State::Gone) => {
                log::warn!("guest lock: the helper that locks the Mac if Focal stops is gone; starting another");
                self.guard = None;
                self.start_guard();
            }
        }
    }

    fn lock_ended(&mut self, summary: focal_core::lock::Summary) {
        // Back below the window in use. The pairs on other desktops blurred
        // everything there: they go, and are made again on the next visit.
        overlay::set_locked(&self.overlays, false);
        let now = self.now();
        for d in &mut self.overlays {
            d.hide_others(now);
        }
        keyfilter::stop();
        for t in [self.follow_timer.take(), self.watch_timer.take()].into_iter().flatten() {
            t.invalidate();
        }
        // A normal end: the helper stands down.
        if let Some(guard) = self.guard.take() {
            guard.end();
        }
        self.intruder = None;
        for (pid, _) in self.hidden_apps.drain(..) {
            if let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) {
                app.unhide();
            }
        }
        self.engine.set_lock_leaving(Vec::new());
        self.bringing_back = None;
        // The owner unlocked on the way to another app: go there.
        if let Some(app) = self.reached_for.take().and_then(NSRunningApplication::runningApplicationWithProcessIdentifier) {
            app.activateWithOptions(NSApplicationActivationOptions::empty());
        }
        // The only thing a lock leaves behind, and only in the log.
        if summary.failed_attempts > 0 {
            log::info!("guest lock: {} failed attempts to unlock", summary.failed_attempts);
        }
        if let Some(text) = self.held_settings.take() {
            self.apply_settings_text(&text);
        }
        panel::announce(self.mtm, "Unlocked.");
    }

    /// During a lock: catch clicks everywhere but the locked windows, or
    /// stop. (Mission Control hides them by itself: see `barrier`.)
    fn follow_lock(&mut self) {
        let covers = self.engine.lock_cover();
        self.barrier.cover(self.mtm, &self.screens, &covers, &self.engine.lock_dock_strips());
        // Said once, wherever the clock noticed (a command or `TICK`).
        if self.engine.lock().expired() && !self.expiry_announced {
            self.expiry_announced = true;
            log::info!("guest lock: the time limit ran out; everything is blurred until the owner unlocks");
            panel::announce(self.mtm, "Time is up. Everything is blurred until you unlock.");
        }
    }

    fn render(&mut self) {
        let plan = self.engine.plan();
        self.follow_lock();
        let now = self.now();
        let duration = f64::from(plan.effect.fade_ms) / 1000.0;
        if let Some(left) = self.no_window.wait(plan.bypass == Some(Bypass::NoFocusedWindow), now) {
            // Keep what is on screen; look again when the grace is over.
            if self.grace_timer.is_none() {
                let block = RcBlock::new(|_t: NonNull<NSTimer>| {
                    with(|c| {
                        c.grace_timer = None;
                        c.request_observation();
                    });
                });
                self.grace_timer = Some(unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(left, false, &block) });
            }
            return;
        }
        let cursor = sweeps(self.engine.settings());
        let mut sweep_started = false;
        for op in &plan.overlays {
            let Some(d) = self.overlays.iter_mut().find(|d| d.display == op.display) else { continue };
            let d = d.current_mut();
            let target = if op.visible { Target::Below(op.below) } else { Target::Hidden };
            // Showing or hiding (not moving between windows): with the
            // cursor reveal, it sweeps from the pointer, and takes a moment
            // longer than a fade so the sweep can be seen.
            let shows_or_hides = (d.fader.target() == Target::Hidden) != (target == Target::Hidden);
            let duration = if cursor && shows_or_hides {
                sweep_started = true;
                duration.max(REVEAL_TIME)
            } else {
                duration
            };
            if d.fader.target() != target {
                let window = op.below.and_then(|id| self.engine.snapshot().windows.iter().find(|w| w.id == id).cloned());
                log::debug!(
                    "display {}: {:?} → {target:?} over {duration:.2}s (window {window:?})",
                    d.display,
                    d.fader.target()
                );
            }
            d.fader.set(target, now, duration);
        }
        if sweep_started {
            let p = NSEvent::mouseLocation();
            let reach = self
                .screens
                .iter()
                .flat_map(|s| {
                    let f = s.frame;
                    [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)]
                        .map(|(u, v)| (f.origin.x + u * f.size.width - p.x).hypot(f.origin.y + v * f.size.height - p.y))
                })
                .fold(0.0, f64::max);
            self.reveal_from = Some(((p.x, p.y), reach));
        }
        let accent = accent();
        // During a lock the blur shows whether it was on or not, on the
        // other desktops too.
        let active = if self.engine.lock().locked() { plan.overlays.iter().any(|o| o.visible) } else { self.engine.active() };
        for d in &mut self.overlays {
            if !active {
                d.hide_others(now);
            }
            d.restyle_others(now, &plan.effect, accent);
        }
        self.masks = plan.overlays.iter().map(|o| (o.display, o.mask.clone())).collect();
        self.drawn = Some((plan.effect, accent));
        self.update_strip(&plan);
        if self.draw(now, true) {
            log::debug!("overlays re-ordered: {:?}", plan.overlays);
        }
        self.update_status(false);
    }

    /// Draw every display at `now`, and keep frames coming while a fade runs.
    fn draw(&mut self, now: f64, reorder: bool) -> bool {
        let Some((effect, accent)) = self.drawn else { return false };
        // The strip sits between an overlay and its window: one of ours.
        let ours: Vec<u64> = self.overlays.iter().flat_map(DisplaySpaces::numbers).chain([self.strip.number()]).collect();
        let mut moved = false;
        for d in &self.overlays {
            let mask = self.masks.iter().find(|(id, _)| *id == d.display).map_or(&[][..], |(_, m)| m.as_slice());
            let reveal = self.reveal_from.filter(|_| sweeps(self.engine.settings()));
            // In a lock the blur stays in front of this display's front window.
            let snapshot = self.engine.snapshot();
            let front = snapshot.windows.iter().find(|w| snapshot.display_of(w) == Some(d.display)).map(|w| w.id);
            moved |= d.current().draw(now, &effect, accent, mask, reveal, &self.stack, &ours, reorder, front);
        }
        if let Some(below) = self.strip_below {
            // An overlay that moved went directly below the window, above
            // the strip, and the list does not show that yet. Between
            // observations the list is old, so only that case is acted on.
            let stack = (reorder && !moved).then_some(self.stack.as_slice());
            if reorder || moved || !self.strip.is_visible() {
                self.strip.place(below, stack);
            }
        }
        let animating = self.overlays.iter().any(|d| d.current().fader.animating(now));
        match (&self.frame_timer, animating) {
            (None, true) => {
                let block = RcBlock::new(|_t: NonNull<NSTimer>| {
                    with(|c| c.draw(c.now(), false));
                });
                self.frame_timer = Some(unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(FRAME, true, &block) });
            }
            (Some(t), false) => {
                t.invalidate();
                self.frame_timer = None;
            }
            _ => {}
        }
        moved
    }

    /// Show the apps behind the blur on the display in use, or hide the
    /// strip: it is off, there is no blur, or nothing is behind it.
    fn update_strip(&mut self, plan: &focal_core::Plan) {
        // Not during a guest lock: it would sit under the barrier, and
        // switching apps is what the lock is there to stop (ADR-038).
        let wanted = self.engine.settings().general.app_strip && !self.engine.lock().locked();
        let model = wanted.then(|| focal_core::strip::behind(self.engine.snapshot(), plan)).flatten();
        if model.is_none() || model != self.strip_shown || self.strip.look_changed() || self.strip.stale() {
            self.strip_below = model.as_ref().and_then(|m| self.lay_out_strip(m));
            self.strip_shown = model;
        }
        if self.strip_below.is_some() {
            if let Some(t) = self.strip_hide_timer.take() {
                t.invalidate();
            }
            return;
        }
        // Turned off, or the blur is going: the strip goes with it.
        if !wanted || !self.engine.active() {
            if let Some(t) = self.strip_hide_timer.take() {
                t.invalidate();
            }
            self.hide_strip();
            return;
        }
        // Switching apps passes through a moment with nothing to list (the
        // new app is in front, its windows not yet), for an observation or
        // two. The strip waits that out instead of blinking.
        if self.strip_hide_timer.is_none() && self.strip.is_showing() {
            let block = RcBlock::new(|_t: NonNull<NSTimer>| {
                with(|c| {
                    c.strip_hide_timer = None;
                    if c.strip_below.is_none() {
                        c.hide_strip();
                    }
                });
            });
            self.strip_hide_timer = Some(unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(STRIP_GRACE, false, &block) });
        }
    }

    fn hide_strip(&mut self) {
        self.strip.hide();
        // Shown again later, it starts along the top.
        self.strip_bottom = false;
    }

    /// Draw `model`'s apps and put the strip where it fits. Returns the
    /// window to order it below, or `None` if there is nothing to show or
    /// no room for it.
    fn lay_out_strip(&mut self, model: &focal_core::strip::Strip) -> Option<u64> {
        // Apps as the Dock and the app switcher list them: background
        // helpers have windows too, but are not apps to switch to.
        let apps: Vec<StripEntry> = model
            .apps
            .iter()
            .filter_map(|a| {
                let app = NSRunningApplication::runningApplicationWithProcessIdentifier(a.pid)?;
                if app.activationPolicy() != NSApplicationActivationPolicy::Regular {
                    return None;
                }
                let name = app.localizedName().or_else(|| app.bundleIdentifier())?.to_string();
                Some(StripEntry { pid: a.pid, name, windows: a.windows })
            })
            .collect();
        if apps.is_empty() {
            return None;
        }
        let screen = self.screens.iter().find(|s| s.id == model.display)?;
        let area = displays::usable(self.mtm, screen)?;
        let (w, h) = self.strip.prepare(&apps);
        let Some(frame) = focal_core::strip::place(area, w, h, &model.clear, self.strip_bottom) else {
            log::debug!("app strip: no room on display {} beside the window in use", model.display);
            return None;
        };
        self.strip_bottom = frame.y + frame.h / 2.0 > area.y + area.h / 2.0;
        self.strip.show(displays::to_cocoa(screen, frame));
        log::debug!("app strip: {:?} on display {} at {frame:?}", apps.iter().map(|a| (a.name.as_str(), a.windows)).collect::<Vec<_>>(), model.display);
        Some(model.below)
    }

    /// The settings as the panel, URLs and the command line edit them:
    /// the look is the one in use (the dark look in dark mode, if there is
    /// one). `change_settings` takes the edited view back.
    fn editable(&self) -> settings::Settings {
        self.engine.settings().editing_view(self.engine.environment().dark)
    }

    fn panel_state(&self) -> PanelState {
        let s = &self.editable();
        let status = self.engine.status();
        let front = status.frontmost.as_ref().filter(|a| a.id.is_some());
        PanelState {
            enabled: status.enabled,
            front: front.map(|a| (a.name.clone().or_else(|| a.id.clone()).unwrap_or_default(), a.pid)),
            front_ignored: front.and_then(|a| a.id.as_deref()).is_some_and(|id| s.is_ignored(id)),
            shake: s.gestures.shake_toggle,
            peek: s.gestures.shake_peek,
            pinned: self.pinned(),
            blur: s.effect.blur,
            tint: s.effect.tint_opacity,
            texture: s.effect.texture,
            texture_strength: s.effect.texture_strength,
            mono: s.effect.monochrome > 0,
            gradient: (s.gradient.edge != Edge::None).then_some(s.gradient.edge),
            toggle_hint: self.engine.resolved().hotkeys.toggle.map(|h| h.to_string()),
            blur_unavailable: status.blur_unavailable,
            settings: s.clone(),
            phone: self.phone_panel(),
            lock: self.lock_panel(),
        }
    }

    /// The display preferences or light/dark mode changed.
    fn environment_changed(&mut self) {
        self.engine.set_environment(display_environment());
        self.render();
        self.update_status(true);
    }

    /// A request from a URL or the command line (ADR-016).
    fn remote(&mut self, request: Request, source: Source) -> Result<serde_json::Value, String> {
        // `focal://quit` typed in a locked browser must do nothing (ADR-038).
        self.engine.lock().check_request(&request)?;
        match request {
            Request::Status => {}
            Request::Command(Command::Lock) => {
                self.handle(Command::Lock, source);
                if !self.engine.lock().locked() {
                    let why = if owner::can_verify() { "there is no window in front" } else { "this Mac has no login password to unlock it with" };
                    return Err(format!("could not lock: {why}"));
                }
            }
            // Reply first: quitting ends the process.
            Request::Command(Command::Quit) => DispatchQueue::main().exec_async(move || send(Command::Quit, source)),
            Request::Command(command) => self.handle(command, source),
            Request::IgnoreFrontmost(switch) => {
                if let Some(command) = controller::ignore_frontmost(&self.engine.status(), self.engine.settings(), switch)? {
                    self.handle(command, source);
                }
            }
            Request::Edit(edit) => {
                // Remembers what to turn back on, as the panel does.
                if let Some(s) = self.memory.apply_edit(&edit, &self.editable()) {
                    self.change_settings(s);
                }
            }
            Request::Peek(seconds) => {
                let command = controller::start_peek(&self.engine)?;
                self.handle(command, source);
                if let Some(t) = self.peek_timer.take() {
                    t.invalidate();
                }
                let block = RcBlock::new(move |_t: NonNull<NSTimer>| {
                    with(|c| c.peek_timer = None);
                    send(Command::Resume(Suspension::Peek), source);
                });
                self.peek_timer = Some(unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(seconds, false, &block) });
            }
        }
        self.update_status(false);
        let status = self.engine.status();
        // The look in use, as the commands that change it see it.
        Ok(focal_core::status::json(&status, &self.editable()))
    }

    fn reveal(&self, path: &std::path::Path, edit: bool) {
        let flag = if edit { "-t" } else { "-R" };
        if let Err(e) = Process::new("/usr/bin/open").arg(flag).arg(path).spawn() {
            log::error!("could not open {}: {e}", path.display());
        }
    }

    fn panel_action(&mut self, action: PanelAction) {
        match action {
            PanelAction::Power => self.handle(Command::Toggle, Source::Menu),
            PanelAction::IgnoreFront => self.handle(Command::ToggleIgnoreFrontmost, Source::Menu),
            PanelAction::ShowPins | PanelAction::ShowGroups => {
                let section = if action == PanelAction::ShowPins { panel::Section::Pins } else { panel::Section::Groups };
                let state = self.panel_state();
                self.panel.show_section(&state, section);
                return;
            }
            PanelAction::UnpinWindow(i) => {
                if let Some((id, _)) = self.engine.pinned().get(i).copied() {
                    self.handle(Command::Unpin(id), Source::Menu);
                }
            }
            PanelAction::PickWindow(i) => {
                let Some(w) = self.picker.get(i).cloned() else { return };
                self.handle(Command::Pin(w.id, w.pid), Source::Menu);
                self.request_observation();
            }
            // Shown outside the app's state: see `panel_action`.
            PanelAction::PinPicker => return,
            PanelAction::UnpinAll => self.handle(Command::UnpinAll, Source::Menu),
            PanelAction::ShowLock => {
                let state = self.panel_state();
                self.panel.show_section(&state, panel::Section::Lock);
                return;
            }
            // Shown outside the app's state: see `panel_action`.
            PanelAction::LockPicker => return,
            PanelAction::PickLockWindow(i) => {
                let Some(w) = self.lock_picker.get(i).cloned() else { return };
                if !self.lock_choice.iter().any(|(id, _)| *id == w.id) {
                    self.lock_choice.push((w.id, w.pid));
                }
            }
            PanelAction::RemoveLockWindow(i) => {
                if i < self.lock_choice.len() {
                    self.lock_choice.remove(i);
                }
            }
            PanelAction::LockStrict(strict) => {
                // Asked where it is turned on (ADR-009): the system's own
                // prompt, which opens System Settings.
                if strict && !keyfilter::trusted() {
                    keyfilter::ask();
                }
                let mut view = self.editable();
                view.guest_lock.strict = strict;
                self.change_settings(view);
            }
            PanelAction::LockTimeLimit(minutes) => {
                let mut view = self.editable();
                view.guest_lock.time_limit = minutes.clamp(0, settings::MAX_TIME_LIMIT);
                self.change_settings(view);
            }
            PanelAction::OpenAccessibility => {
                open_link("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility");
                return;
            }
            PanelAction::OpenGuestWindow(pid) => self.open_guest_window(pid),
            PanelAction::LockNow => {
                if self.lock_choice.is_empty() {
                    return;
                }
                self.handle(Command::LockWindows(self.lock_choice.clone()), Source::Menu);
                if !self.engine.lock().locked() {
                    let why = if !owner::can_verify() {
                        "This Mac has no login password, so nothing could unlock it."
                    } else {
                        "None of the chosen windows is on this screen now."
                    };
                    panel::announce(self.mtm, why);
                    log::info!("guest lock: not started: {why}");
                }
                return;
            }
            PanelAction::More => {
                let state = self.panel_state();
                self.panel.show_more(&state);
                return;
            }
            PanelAction::Back => {
                let state = self.panel_state();
                self.panel.show_quick(&state);
                return;
            }
            PanelAction::Unignore(i) => {
                if let Some(id) = self.engine.settings().rules.ignored_apps.get(i).cloned() {
                    self.handle(Command::UnignoreApp(id), Source::Menu);
                }
            }
            PanelAction::AddIgnored(i) => {
                if let Some(id) = self.panel.running_app(i) {
                    self.handle(Command::IgnoreApp(id), Source::Menu);
                }
            }
            PanelAction::ToggleGroup(g) => {
                self.panel.toggle_group(g);
                let state = self.panel_state();
                self.panel.refresh(&state);
                return;
            }
            PanelAction::Record(i) => {
                let state = self.panel_state();
                self.panel.start_recording(i, &state);
                return;
            }
            PanelAction::EditFile => {
                self.panel.close();
                self.reveal(&self.file.path.clone(), true);
                return;
            }
            PanelAction::PhonePair => {
                // Each code starts with the name, which survives a new address.
                self.phone_by_address = false;
                if let Err(e) = self.phone.start_pairing(std::time::Instant::now()) {
                    log::error!("phone: {e}");
                }
                self.schedule_phone_expiry();
            }
            PanelAction::PhoneAllow => {
                if let Some(name) = self.phone.allow(unix_now()) {
                    panel::announce(self.mtm, &format!("{name} can now control Focal"));
                }
            }
            PanelAction::PhoneDeny => self.phone.deny(),
            PanelAction::PhoneCancel => self.phone.cancel_pairing(),
            PanelAction::PhoneUseAddress(on) => self.phone_by_address = on,
            PanelAction::PhoneRemove(i) => self.phone.remove(i),
            PanelAction::FollowCreator => {
                self.panel.close();
                open_link(panel::CREATOR_URL);
                return;
            }
            PanelAction::CheckUpdates => {
                self.panel.close();
                crate::updater::check_now(self.mtm);
                return;
            }
            PanelAction::ShowLog => {
                self.panel.close();
                let log = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default().join("Library/Logs/Focal/focal.log");
                self.reveal(&log, false);
                return;
            }
            change => {
                let mut s = self.editable();
                match change.clone() {
                    PanelAction::Edit(field, v) => panel::apply_field(&mut s, field, v),
                    PanelAction::Reset(i) => {
                        if !self.panel.confirm_reset(i) {
                            return;
                        }
                        panel::reset_card(&mut s, i);
                    }
                    PanelAction::NewGroup(i) => {
                        let Some(id) = self.panel.new_group_app(i) else { return };
                        s.rules.groups.push(settings::Group { name: String::new(), apps: vec![id] });
                        // Open it, ready for the next app.
                        self.panel.open_group(Some(s.rules.groups.len() - 1));
                    }
                    PanelAction::AddToGroup(g, i) => {
                        let Some(id) = self.panel.group_app(g, i) else { return };
                        match s.rules.groups.get_mut(g) {
                            Some(group) if !group.contains(&id) => group.apps.push(id),
                            _ => return,
                        }
                    }
                    PanelAction::RemoveFromGroup(g, j) => {
                        // A group left empty is dropped as the settings are checked.
                        match s.rules.groups.get_mut(g) {
                            Some(group) if j < group.apps.len() => {
                                group.apps.remove(j);
                                if group.apps.is_empty() {
                                    self.panel.open_group(None);
                                }
                            }
                            _ => return,
                        }
                    }
                    PanelAction::DeleteGroup(g) => {
                        if g >= s.rules.groups.len() {
                            return;
                        }
                        s.rules.groups.remove(g);
                        self.panel.open_group(None);
                    }
                    PanelAction::RenameGroup(g, name) => {
                        let name = name.trim().to_string();
                        match s.rules.groups.get_mut(g) {
                            Some(group) if group.name != name => group.name = name,
                            _ => return,
                        }
                    }
                    PanelAction::TintPreset(i) => {
                        if let Some(name) = panel::swatch_name(i) {
                            s.effect.tint = name;
                        }
                    }
                    PanelAction::TintHex(text) => {
                        let text = text.trim().to_lowercase();
                        if focal_core::color::parse_tint(&text).is_err() {
                            objc2_app_kit::NSBeep();
                            return;
                        }
                        s.effect.tint = text;
                    }
                    PanelAction::Recorded(i, spec) => {
                        self.panel.stop_recording();
                        match spec {
                            Some(spec) => panel::set_shortcut(&mut s, i, spec),
                            None => {
                                let state = self.panel_state();
                                self.panel.refresh(&state);
                                return;
                            }
                        }
                    }
                    _ => {}
                }
                let e = &mut s.effect;
                match change {
                    PanelAction::Shake => s.gestures.shake_toggle = !s.gestures.shake_toggle,
                    PanelAction::Blur(v) => e.blur = v,
                    PanelAction::Tint(v) => e.tint_opacity = v,
                    PanelAction::TextureStrength(v) => {
                        e.texture_strength = v;
                        // Raising the strength with no texture picks one.
                        if v > 0 && e.texture == Texture::None {
                            e.texture = Texture::Grain;
                        }
                    }
                    PanelAction::Texture(t) => e.texture = t,
                    // Off remembers a partial value for the next on.
                    PanelAction::Mono => self.memory.toggle_mono(e),
                    PanelAction::Gradient => self.memory.toggle_gradient(&mut s),
                    PanelAction::PhoneRemote(on) => s.general.phone_remote = on,
                    _ => {}
                }
                self.change_settings(s);
            }
        }
        let state = self.panel_state();
        self.panel.update(&state);
    }

    /// Apply `view` (from `editable`, edited) now and save it to the file
    /// shortly.
    fn change_settings(&mut self, view: settings::Settings) {
        let (s, r) = controller::from_view(&self.engine, view);
        self.gestures.configure(&s.gestures);
        self.handle(Command::ApplySettings(Box::new((s, r))), Source::Menu);
        self.update_sampler();
        if let Some(t) = self.save_timer.take() {
            t.invalidate();
        }
        let block = RcBlock::new(|_t: NonNull<NSTimer>| {
            with(|c| {
                c.save_timer = None;
                match c.file.write_all(c.engine.settings()) {
                    Ok(text) => c.written.saved(text),
                    Err(e) => log::error!("could not save settings: {e}"),
                }
            });
        });
        self.save_timer = Some(unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(SAVE_DELAY, false, &block) });
    }

    fn update_status(&mut self, force: bool) {
        if self.panel.is_open() {
            let state = self.panel_state();
            self.panel.update(&state);
        }
        let status = self.engine.status();
        let login = self.engine.settings().general.launch_at_login;
        let hint = self.engine.resolved().hotkeys.toggle.map(|h| h.to_string());
        let front = status.frontmost.as_ref().and_then(|a| a.name.clone()).unwrap_or_default();
        let key = (focal_core::status::describe(&status), login, hint.clone(), front);
        if self.status_cache.as_ref().map(|k| &k.0) != Some(&key.0) {
            log::info!("{}", key.0);
        }
        if force || self.status_cache.as_ref() != Some(&key) {
            self.status.update(self.mtm, &status, login, hint);
            self.status_cache = Some(key);
        }
    }

    fn request_observation(&mut self) {
        if self.query_in_flight {
            self.query_again = true;
            return;
        }
        self.query_in_flight = true;
        let front = frontmost_app();
        let pid = self.own_pid;
        let pins: Vec<u64> = self.engine.pinned().iter().map(|(id, _)| *id).collect();
        let locked: Vec<u64> = self.engine.lock().windows().iter().map(|(id, _)| *id).collect();
        let chosen: Vec<u64> = self.lock_choice.iter().map(|(id, _)| *id).collect();
        // In a lock, not on every look: there are ten a second, sixty while
        // a locked window is dragged.
        let now = self.now();
        let check_closed = !self.engine.lock().locked() || now - self.closed_checked >= CLOSED_EVERY;
        if check_closed {
            self.closed_checked = now;
        }
        self.queue.exec_async(move || {
            let obs = windowlist::observe(pid);
            // Windows that have closed: pinned ones are forgotten, locked
            // ones leave a covered place, chosen ones leave the card. One
            // on screen exists; only the others need asking about (each
            // asking is a round trip to the window server, S2).
            let gone = |ids: Vec<u64>| -> Vec<u64> {
                if !check_closed {
                    return Vec::new();
                }
                ids.into_iter().filter(|id| !obs.stack.contains(id) && !windowlist::window_exists(*id)).collect()
            };
            let closed = gone(pins);
            let closed_locked = gone(locked);
            let closed_chosen = gone(chosen);
            DispatchQueue::main().exec_async(move || {
                let again = with(|c| {
                    c.query_in_flight = false;
                    c.follow_mission_control(obs.mission_control);
                    let was_sliding = c.sliding;
                    if c.wait_for_slide(&obs.desktop) {
                        // During a lock, close the holes while a desktop
                        // slides: on a display where the blur stays put they
                        // would show the incoming desktop unblurred.
                        if c.engine.lock().locked() && !c.engine.snapshot().windows.is_empty() {
                            let mut closed = c.engine.snapshot().clone();
                            closed.windows.clear();
                            c.engine.observe(closed);
                            c.render();
                        }
                        return false;
                    }
                    // During a lock, while Mission Control is open and just
                    // after, windows are listed at their thumbnail sizes:
                    // the holes keep the last real frames (Mission Control
                    // doesn't move windows), and the blur stays hidden by
                    // the system meanwhile.
                    if c.engine.lock().locked() && (c.mission_control || c.now() < c.mission_control_closed + MC_SETTLE) {
                        return false;
                    }
                    let locked = c.engine.lock().locked();
                    if std::mem::take(&mut c.space_changed) {
                        let now = c.now();
                        for d in &mut c.overlays {
                            if let Some(note) = d.follow_space(c.mtm, now, &obs.stack) {
                                log::debug!("display {}: new Space, overlay {note}", d.display);
                            }
                            if locked {
                                d.blur_others();
                            }
                        }
                    }
                    if locked && was_sliding {
                        // Windows are still landing: look again shortly.
                        c.observe_soon();
                    }
                    c.stack = obs.stack;
                    for id in closed {
                        log::debug!("pinned window {id} closed; unpinning it");
                        c.engine.handle(Command::Unpin(id), Source::System);
                    }
                    let app_ids = c.app_ids(&obs.windows);
                    let mut snapshot = Snapshot {
                        displays: displays::as_displays(&c.screens),
                        windows: obs.windows,
                        frontmost: front,
                        desktop_focus: None,
                        app_ids,
                    };
                    let now = c.now();
                    if c.desktop_focus.as_mut().is_some_and(|f| !f.keep(&snapshot, now)) {
                        c.desktop_focus = None;
                    }
                    snapshot.desktop_focus = c.desktop_focus.clone();
                    for id in closed_locked {
                        log::debug!("a locked window closed; its place is covered");
                        c.engine.locked_window_closed(id);
                    }
                    let chosen_before = c.lock_choice.len();
                    c.lock_choice.retain(|(id, _)| !closed_chosen.contains(id));
                    c.engine.observe(snapshot);
                    if locked {
                        c.engine.set_lock_obstacles(dock_strips(c.mtm, &c.screens));
                        // Apps the watchdog just told to hide are on their
                        // way out: nothing of them is painted meanwhile.
                        let now = c.now();
                        c.engine.set_lock_leaving(c.hidden_apps.iter().filter(|(_, at)| now - at < HIDE_SETTLE).map(|(pid, _)| *pid).collect());
                        c.watch_desktop();
                    }
                    let guest_shown = c.adopt_guest_window();
                    if (c.lock_choice.len() != chosen_before || guest_shown) && c.panel.is_open() {
                        let state = c.panel_state();
                        c.panel.update(&state);
                    }
                    c.render();
                    std::mem::take(&mut c.query_again)
                });
                if again == Some(true) {
                    with(Controller::request_observation);
                }
            });
        });
    }

    /// Build the menu of windows to pin, remembering what each item is.
    /// `for_lock`: the Guest Lock card's "Add a window…", else "Pin a window…".
    fn window_menu(&mut self, for_lock: bool) -> Option<(Retained<objc2_app_kit::NSMenu>, Retained<objc2_app_kit::NSView>)> {
        let items = if for_lock {
            let chosen: Vec<u64> = self.lock_choice.iter().map(|(id, _)| *id).collect();
            self.lock_picker = self.window_choices(&chosen);
            &self.lock_picker
        } else {
            let pinned: Vec<u64> = self.engine.pinned().iter().map(|(id, _)| *id).collect();
            self.picker = self.window_choices(&pinned);
            &self.picker
        };
        let items: Vec<(String, Option<String>)> = items.iter().map(|w| (w.label.clone(), w.app.clone())).collect();
        self.panel.window_menu(&items, for_lock)
    }

    /// Windows that can be pinned, not pinned yet: the windows on screen,
    /// by app and size. (Titles and minimised windows would need
    /// Accessibility or Screen Recording access; Focal asks for neither.)
    fn window_choices(&self, exclude: &[u64]) -> Vec<WindowChoice> {
        let apps: Vec<(i32, String, Option<String>)> = NSWorkspace::sharedWorkspace()
            .runningApplications()
            .iter()
            .filter(|a| a.activationPolicy() == NSApplicationActivationPolicy::Regular && a.processIdentifier() != self.own_pid)
            .map(|a| {
                let bundle = a.bundleIdentifier().map(|s| s.to_string());
                let name = a.localizedName().map(|s| s.to_string()).or_else(|| bundle.clone()).unwrap_or_default();
                (a.processIdentifier(), name, bundle)
            })
            .collect();
        let mut out = Vec::new();
        for w in &self.engine.snapshot().windows {
            // Slivers are parts of a window, not windows: a full-screen
            // browser lists its toolbar as separate 41 and 81 pt high strips.
            if exclude.contains(&w.id) || w.frame.w < PICK_MIN || w.frame.h < PICK_MIN {
                continue;
            }
            let Some((pid, name, bundle)) = apps.iter().find(|(pid, _, _)| *pid == w.pid) else { continue };
            let label = format!("{name} · {}×{}", w.frame.w.round(), w.frame.h.round());
            out.push(WindowChoice { id: w.id, pid: *pid, label, app: bundle.clone() });
        }
        out.sort_by_key(|w| w.label.to_lowercase());
        out
    }

    /// Windows that can be pinned: on screen, not pinned yet.
    fn pin_choices(&self) -> Vec<WindowChoice> {
        let pinned: Vec<u64> = self.engine.pinned().iter().map(|(id, _)| *id).collect();
        self.window_choices(&pinned)
    }

    /// The Guest Lock card: the windows chosen, how it will lock, and a
    /// word on any browser among them (ADR-038).
    fn lock_panel(&self) -> panel::LockPanel {
        let windows = self.describe_windows(&self.lock_choice);
        let mut browsers = Vec::new();
        for &(_, pid) in &self.lock_choice {
            if browsers.iter().any(|b: &panel::BrowserNote| b.pid == pid) {
                continue;
            }
            let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) else { continue };
            let Some(browser) = app.bundleIdentifier().and_then(|id| focal_core::lock::browser(&id.to_string())) else { continue };
            browsers.push(panel::BrowserNote { pid, name: browser.name.to_string(), guest: browser.guest });
        }
        let lock = &self.engine.settings().guest_lock;
        panel::LockPanel {
            windows,
            browsers,
            strict: lock.strict,
            // Asked only when it matters: a cheap check, but every redraw.
            strict_allowed: !lock.strict || keyfilter::trusted(),
            accessibility_holder: accessibility_holder(),
            time_limit: lock.time_limit,
            hotkey: lock_hint(),
            waiting_for_guest: self.pending_guest.is_some(),
        }
    }

    /// Open a Guest window of the browser `pid` belongs to (Chrome, Edge,
    /// Brave): a blank profile, deleted when closed, so a guest can't
    /// reach the owner's accounts through it. When it shows, it takes
    /// that browser's place in the Guest Lock card.
    fn open_guest_window(&mut self, pid: i32) {
        let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) else { return };
        let Some(bundle) = app.bundleIdentifier().map(|b| b.to_string()) else { return };
        if !focal_core::lock::browser(&bundle).is_some_and(|b| b.guest) {
            return;
        }
        let known = self.engine.snapshot().windows.iter().filter(|w| w.pid == pid).map(|w| w.id).collect();
        // A new instance hands `--guest` to the running browser and quits
        // (as `open -n`); the window belongs to the running one.
        match Process::new("/usr/bin/open").args(["-n", "-b", &bundle, "--args", "--guest"]).spawn() {
            Ok(_) => {
                log::info!("guest lock: asked {bundle} for a Guest window");
                self.pending_guest = Some(PendingGuest { pid, known, until: self.now() + GUEST_WAIT });
            }
            Err(e) => log::error!("guest lock: could not ask {bundle} for a Guest window: {e}"),
        }
    }

    /// After an observation: if the Guest window asked for has shown, it
    /// takes the place of its browser's chosen windows. `true`: the
    /// choice changed.
    fn adopt_guest_window(&mut self) -> bool {
        let Some(pending) = &self.pending_guest else { return false };
        if self.now() > pending.until {
            log::info!("guest lock: no Guest window showed within {GUEST_WAIT} s");
            self.pending_guest = None;
            return true;
        }
        let (pid, known) = (pending.pid, pending.known.clone());
        let Some(new) = self
            .engine
            .snapshot()
            .windows
            .iter()
            .find(|w| w.pid == pid && !known.contains(&w.id) && w.frame.w >= PICK_MIN && w.frame.h >= PICK_MIN)
            .map(|w| w.id)
        else {
            return false;
        };
        self.pending_guest = None;
        let at = self.lock_choice.iter().position(|(_, p)| *p == pid).unwrap_or(self.lock_choice.len());
        self.lock_choice.retain(|(_, p)| *p != pid);
        self.lock_choice.insert(at.min(self.lock_choice.len()), (new, pid));
        log::info!("guest lock: the Guest window took its browser's place in the card");
        panel::announce(self.mtm, "Guest window added to Guest Lock in place of the browser's other windows.");
        true
    }

    /// The pinned windows, with their apps' names and bundle IDs.
    fn pinned(&self) -> Vec<panel::Pinned> {
        self.describe_windows(self.engine.pinned())
    }

    /// Windows as the panel lists them: their apps' names (numbered where
    /// they read the same) and bundle IDs.
    fn describe_windows(&self, windows: &[(u64, i32)]) -> Vec<panel::Pinned> {
        let mut list: Vec<panel::Pinned> = windows
            .iter()
            .map(|&(id, pid)| {
                let app = NSRunningApplication::runningApplicationWithProcessIdentifier(pid);
                let bundle = app.as_ref().and_then(|a| a.bundleIdentifier()).map(|s| s.to_string());
                let name = app.as_ref().and_then(|a| a.localizedName()).map(|s| s.to_string());
                let name = name.or_else(|| bundle.clone()).unwrap_or_else(|| "A window".into());
                panel::Pinned { id, name, app: bundle }
            })
            .collect();
        // Windows that read the same (an app's, without titles): number them.
        let mut names: Vec<String> = list.iter().map(|p| p.name.clone()).collect();
        controller::number_duplicates(&mut names);
        for (p, name) in list.iter_mut().zip(names) {
            p.name = name;
        }
        list
    }

    /// The bundle IDs of the apps owning `windows`, for app groups. Each
    /// process is looked up once, while it has windows on screen.
    fn app_ids(&mut self, windows: &[focal_core::Window]) -> std::collections::BTreeMap<i32, String> {
        self.bundle_ids.retain(|pid, _| windows.iter().any(|w| w.pid == *pid));
        let mut ids = std::collections::BTreeMap::new();
        for w in windows {
            let id = self.bundle_ids.entry(w.pid).or_insert_with(|| {
                NSRunningApplication::runningApplicationWithProcessIdentifier(w.pid)
                    .and_then(|a| a.bundleIdentifier())
                    .map(|s| s.to_string())
            });
            if let Some(id) = id {
                ids.insert(w.pid, id.clone());
            }
        }
        ids
    }

    /// A click: if it is on bare desktop, the desktop takes focus and the
    /// blur clears (F24); a click on a window gives focus back to windows.
    /// The hit test reads the window list, so it runs off the main thread.
    fn check_desktop_click(&mut self) {
        if !self.engine.settings().gestures.reveal_desktop || !self.engine.enabled() {
            return;
        }
        let p = NSEvent::mouseLocation();
        let (Some(point), Some(owner)) = (displays::to_cg(&self.screens, p.x, p.y), desktop_owner()) else {
            return;
        };
        let own = self.own_pid;
        self.queue.exec_async(move || {
            let hit = windowlist::hit_test(own, owner, point);
            DispatchQueue::main().exec_async(move || {
                with(|c| c.desktop_clicked(hit, owner));
            });
        });
    }

    /// The left button went down somewhere. A drag that starts now writes
    /// to the drag pasteboard (any app, no permission needed), so look at
    /// its count until the button comes up. Global monitors don't see the
    /// events of a drag in progress, so this polls rather than listens.
    fn watch_for_drag(&mut self) {
        if !self.engine.settings().gestures.hide_on_file_drag || !self.engine.enabled() {
            return;
        }
        if let Some(w) = self.drag_watch.take() {
            w.timer.invalidate();
            if w.dragging {
                self.handle(Command::Resume(Suspension::FileDrag), Source::System);
            }
        }
        let block = RcBlock::new(|_t: NonNull<NSTimer>| {
            with(Controller::drag_tick);
        });
        let timer = unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(DRAG_POLL, true, &block) };
        self.drag_watch = Some(DragWatch { timer, start: drag_pasteboard().changeCount(), dragging: false });
    }

    fn drag_tick(&mut self) {
        let Some(w) = &mut self.drag_watch else { return };
        let held = NSEvent::pressedMouseButtons() & 1 != 0;
        if !w.dragging && held {
            let pb = drag_pasteboard();
            if pb.changeCount() != w.start && dragging_files(&pb) {
                w.dragging = true;
                log::debug!("file drag started");
                self.handle(Command::Suspend(Suspension::FileDrag), Source::System);
                self.update_status(false);
            }
            return;
        }
        if !held {
            let was_dragging = w.dragging;
            w.timer.invalidate();
            self.drag_watch = None;
            if was_dragging {
                log::debug!("file drag ended");
                self.handle(Command::Resume(Suspension::FileDrag), Source::System);
                self.update_status(false);
            }
        }
    }

    fn desktop_clicked(&mut self, hit: Hit, owner: i32) {
        match hit {
            Hit::Desktop { owner_front } => {
                log::debug!("desktop clicked");
                self.desktop_focus = Some(DesktopFocus::new(owner, owner_front, self.now()));
            }
            Hit::Window if self.desktop_focus.is_some() => self.desktop_focus = None,
            Hit::Window | Hit::Chrome => return,
        }
        self.request_observation();
    }

    /// Pause the blur while Mission Control is open (`Suspension::MissionControl`).
    fn follow_mission_control(&mut self, open: bool) {
        if std::mem::replace(&mut self.mission_control, open) == open {
            return;
        }
        if !open {
            self.mission_control_closed = self.now();
        }
        log::debug!("Mission Control {}", if open { "opened: pausing the blur" } else { "closed" });
        let command = if open { Command::Suspend(Suspension::MissionControl) } else { Command::Resume(Suspension::MissionControl) };
        self.handle(command, Source::System);
        self.update_status(false);
    }

    /// Whether a Space is sliding (`desktop` from the window list). If so,
    /// change nothing until it ends: mid-slide the list mixes both Spaces'
    /// windows, so a plan would place overlays against windows that are
    /// arriving. Each Space's overlays slide with it, so there is nothing
    /// to do meanwhile. The Space-change notification right after the
    /// slide (or the regular tick, if a swipe is cancelled) looks again.
    fn wait_for_slide(&mut self, desktop: &[focal_core::Rect]) -> bool {
        let displays: Vec<focal_core::Rect> = self.screens.iter().map(|s| s.cg_frame).collect();
        if !focal_core::space_sliding(desktop, &displays) {
            if std::mem::take(&mut self.sliding) {
                log::debug!("the Space slide ended");
            }
            return false;
        }
        if !std::mem::replace(&mut self.sliding, true) {
            log::debug!("a Space is sliding: waiting for it to end");
        }
        true
    }

    fn reload_settings_file(&mut self) {
        let Ok(text) = std::fs::read_to_string(&self.file.path) else { return };
        self.apply_settings_text(&text);
    }

    fn apply_settings_text(&mut self, text: &str) {
        // A guest may reach the settings file through the locked window;
        // what it says waits for the owner (ADR-038).
        if self.engine.lock().defers_settings() {
            self.held_settings = Some(text.to_string());
            return;
        }
        if let Some((s, r)) = controller::reload(&self.engine, text) {
            self.gestures.configure(&s.gestures);
            self.handle(Command::ApplySettings(Box::new((s, r))), Source::SettingsFile);
            self.update_sampler();
        }
    }

    /// One pointer sample for the shake detector.
    fn sample(&mut self) {
        let t = self.now() * 1000.0;
        let p = NSEvent::mouseLocation();
        if (p.x, p.y) != self.pointer {
            self.pointer = (p.x, p.y);
            self.pointer_moved_ms = t;
        }
        let sample = Sample {
            t,
            x: p.x,
            y: p.y,
            buttons: NSEvent::pressedMouseButtons() != 0,
            shift: NSEvent::modifierFlags_class().contains(NSEventModifierFlags::Shift),
        };
        if let Some(command) = self.gestures.push(sample) {
            log::info!("shake: {command:?}");
            self.handle(command, Source::Gesture);
        }
        let corner = self.engine.settings().gestures.corner_peek;
        let command = if corner == ScreenCorner::Off || !self.engine.enabled() {
            self.corner.stop()
        } else {
            let displays: Vec<focal_core::Rect> = self.screens.iter().map(|s| s.cg_frame).collect();
            let in_zone = displays::to_cg(&self.screens, p.x, p.y).is_some_and(|q| corner::in_corner(q, &displays, corner));
            self.corner.push(t, p.x, p.y, in_zone, sample.buttons)
        };
        if let Some(command) = command {
            log::info!("corner peek: {command:?}");
            self.handle(command, Source::Gesture);
        }
        self.update_sampler();
    }

    /// Start, stop or change the rate of pointer sampling.
    fn update_sampler(&mut self) {
        let t = self.now() * 1000.0;
        let want = self.gestures.enabled().then_some(t - self.pointer_moved_ms < POINTER_IDLE_MS);
        if self.sampler.as_ref().map(|(_, fast)| *fast) == want {
            return;
        }
        if let Some((timer, _)) = self.sampler.take() {
            timer.invalidate();
        }
        if let Some(fast) = want {
            let block = RcBlock::new(|_t: NonNull<NSTimer>| {
                with(Controller::sample);
            });
            let interval = if fast { SAMPLE_FAST } else { SAMPLE_SLOW };
            let timer = unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(interval, true, &block) };
            self.sampler = Some((timer, fast));
        }
    }

    fn tick(&mut self) {
        if let Some(text) = self.settings_rx.try_iter().last()
            && !self.written.is_echo(&text)
        {
            self.apply_settings_text(&text);
        }
        for d in &self.overlays {
            d.ensure_effect();
        }
        if self.engine.lock().locked() {
            self.lock_tick();
        }
        self.request_observation();
    }

    /// Any environment change: hide now, rebuild once things settle (ADR-021).
    fn schedule_rebuild(&mut self, why: &str) {
        log::info!("{why}: rebuilding overlays");
        self.handle(Command::Suspend(Suspension::DisplayRebuild), Source::System);
        // The barrier can't wait for the displays to settle: a display
        // plugged in during a lock would be open until then.
        if self.engine.lock().locked() {
            self.screens = displays::screens(self.mtm);
            self.request_observation();
        }
        if let Some(t) = self.rebuild_timer.take() {
            t.invalidate();
        }
        let block = RcBlock::new(|_t: NonNull<NSTimer>| {
            with(Controller::rebuild);
        });
        self.rebuild_timer = Some(unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(REBUILD_DELAY, false, &block) });
    }

    fn rebuild(&mut self) {
        self.rebuild_timer = None;
        for d in self.overlays.drain(..) {
            d.close();
        }
        // Laid out again for the new displays at the next observation.
        self.strip.hide_now();
        if let Some(t) = self.strip_hide_timer.take() {
            t.invalidate();
        }
        self.strip_shown = None;
        self.strip_below = None;
        self.screens = displays::screens(self.mtm);
        self.overlays = self.screens.iter().map(|s| DisplaySpaces::new(self.mtm, s)).collect();
        self.stack.clear();
        log::info!("overlays rebuilt for displays {:?}", self.screens.iter().map(|s| s.id).collect::<Vec<_>>());
        self.handle(Command::Resume(Suspension::DisplayRebuild), Source::System);
        self.request_observation();
    }
}

fn observe(center: &NSNotificationCenter, name: &NSNotificationName, f: impl Fn() + 'static) -> Retained<ProtocolObject<dyn NSObjectProtocol>> {
    let block = RcBlock::new(move |_n: NonNull<NSNotification>| f());
    unsafe { center.addObserverForName_object_queue_usingBlock(Some(name), None, None, &block) }
}

pub fn run() {
    let mtm = MainThreadMarker::new().expect("Focal must start on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    // Never take focus from the user's app (ADR-033).
    app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);

    let file = SettingsFile::new(settings_path());
    let (settings, resolved) = controller::load(&file);
    let settings_gestures = settings.gestures.clone();
    let memory = Memory::new(&settings);
    log::info!("Focal {} starting; settings: {}", env!("CARGO_PKG_VERSION"), file.path.display());
    crate::updater::start(mtm, settings.general.check_for_updates);
    let settings_rx = file.watch();
    let screens = displays::screens(mtm);
    let overlays = screens.iter().map(|s| DisplaySpaces::new(mtm, s)).collect();
    let mut controller = Controller {
        picker: Vec::new(),
        bundle_ids: std::collections::HashMap::new(),
        mtm,
        engine: Engine::new(settings, resolved),
        file,
        settings_rx,
        screens,
        overlays,
        space_changed: false,
        mission_control: false,
        mission_control_closed: f64::NEG_INFINITY,
        sliding: false,
        drawn: None,
        frame_timer: None,
        clock: std::time::Instant::now(),
        no_window: NoWindowGrace::default(),
        grace_timer: None,
        gestures: Gestures::new(&settings_gestures),
        sampler: None,
        pointer: (f64::NAN, f64::NAN),
        pointer_moved_ms: 0.0,
        status: StatusBar::new(mtm),
        panel: Panel::new(mtm),
        memory,
        save_timer: None,
        written: SaveEcho::default(),
        status_cache: None,
        hotkeys: Hotkeys::new(),
        queue: DispatchQueue::new("focal.windowlist", None),
        query_in_flight: false,
        query_again: false,
        stack: Vec::new(),
        own_pid: std::process::id() as i32,
        rebuild_timer: None,
        peek_timer: None,
        desktop_focus: None,
        masks: Vec::new(),
        corner: CornerPeek::default(),
        reveal_from: None,
        drag_watch: None,
        strip: AppStrip::new(mtm),
        strip_shown: None,
        strip_below: None,
        strip_bottom: false,
        strip_hide_timer: None,
        phone: focal_core::phone::Phone::load(focal_core::phone::devices_path()),
        phone_server: None,
        phone_error: None,
        phone_by_address: false,
        phone_wanted: false,
        phone_timer: None,
        phone_names: std::collections::HashMap::new(),
        barrier: Barrier::new(),
        follow_timer: None,
        held_settings: None,
        lock_choice: Vec::new(),
        lock_picker: Vec::new(),
        pending_guest: None,
        hidden_apps: Vec::new(),
        reached_for: None,
        watch_timer: None,
        lock_started_at: f64::NEG_INFINITY,
        bringing_back: None,
        intruder: None,
        guard: None,
        screen_was_locked: false,
        expiry_announced: false,
        lock_away: false,
        returned_at: f64::NEG_INFINITY,
        closed_checked: f64::NEG_INFINITY,
    };
    // The Mac adapter has a barrier and the system's unlock prompt.
    controller.engine.allow_guest_lock();
    controller.update_sampler();
    controller.follow_phone();
    controller.engine.set_environment(display_environment());
    for action in controller.engine.startup_actions() {
        controller.run_action(action);
    }
    controller.render();
    APP.with(|a| *a.borrow_mut() = Some(controller));

    let ws = NSWorkspace::sharedWorkspace().notificationCenter();
    let default = NSNotificationCenter::defaultCenter();
    let refresh = || {
        with(|c| {
            // First, and at once: a guest lock's watchdog (ADR-038).
            c.watch_front();
            c.request_observation();
        });
    };
    let _observers = unsafe {
        [
            observe(&ws, NSWorkspaceDidActivateApplicationNotification, refresh),
            observe(&ws, NSWorkspaceActiveSpaceDidChangeNotification, || {
                with(|c| {
                    c.space_changed = true;
                    c.request_observation();
                });
            }),
            observe(&ws, NSWorkspaceWillSleepNotification, || send(Command::Suspend(Suspension::Sleep), Source::System)),
            observe(&ws, NSWorkspaceScreensDidSleepNotification, || send(Command::Suspend(Suspension::Sleep), Source::System)),
            observe(&ws, NSWorkspaceDidWakeNotification, || {
                send(Command::Resume(Suspension::Sleep), Source::System);
                with(|c| c.schedule_rebuild("woke up"));
            }),
            observe(&ws, NSWorkspaceScreensDidWakeNotification, || {
                send(Command::Resume(Suspension::Sleep), Source::System);
                with(|c| c.schedule_rebuild("displays woke up"));
            }),
            observe(&ws, NSWorkspaceSessionDidResignActiveNotification, || {
                send(Command::Suspend(Suspension::SessionInactive), Source::System)
            }),
            observe(&ws, NSWorkspaceSessionDidBecomeActiveNotification, || {
                send(Command::Resume(Suspension::SessionInactive), Source::System);
                with(|c| c.schedule_rebuild("session active again"));
            }),
            observe(&default, NSApplicationDidChangeScreenParametersNotification, || {
                with(|c| c.schedule_rebuild("displays changed"));
            }),
            observe(&ws, NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification, || {
                with(Controller::environment_changed);
            }),
            observe(&default, NSSystemColorsDidChangeNotification, || {
                with(Controller::render);
            }),
            // Light or dark mode changed (by hand or on a schedule). The
            // app's appearance follows on the next turn, so read it then.
            // The system's lock screen coming up and being passed: the
            // fallback way to end a guest lock (ADR-038). Any process can
            // post these names, so they only prompt a look at the window
            // server's own record (`check_screen_lock`), which a guest
            // can't write; `TICK` looks too.
            observe(&NSDistributedNotificationCenter::defaultCenter(), ns_string!("com.apple.screenIsLocked"), || {
                with(Controller::check_screen_lock);
            }),
            observe(&NSDistributedNotificationCenter::defaultCenter(), ns_string!("com.apple.screenIsUnlocked"), || {
                with(Controller::check_screen_lock);
            }),
            observe(&NSDistributedNotificationCenter::defaultCenter(), ns_string!("AppleInterfaceThemeChangedNotification"), || {
                DispatchQueue::main().exec_async(|| {
                    with(Controller::environment_changed);
                });
            }),
        ]
    };
    let _url_handler = remote::handle_urls(mtm, run_remote);
    let left_clicks = RcBlock::new(|_e: NonNull<NSEvent>| mouse_down(true));
    let right_clicks = RcBlock::new(|_e: NonNull<NSEvent>| mouse_down(false));
    let _click_monitors = [
        NSEvent::addGlobalMonitorForEventsMatchingMask_handler(NSEventMask::LeftMouseDown, &left_clicks),
        NSEvent::addGlobalMonitorForEventsMatchingMask_handler(NSEventMask::RightMouseDown, &right_clicks),
    ];
    // Clicks on Focal's own windows: during a guest lock, a click catcher
    // asks for the owner. Passed on unchanged.
    let own_clicks = RcBlock::new(|e: NonNull<NSEvent>| -> *mut NSEvent {
        lock_click(unsafe { e.as_ref() }.windowNumber());
        e.as_ptr()
    });
    let _own_click_monitor = unsafe {
        NSEvent::addLocalMonitorForEventsMatchingMask_handler(
            NSEventMask::LeftMouseDown | NSEventMask::RightMouseDown | NSEventMask::OtherMouseDown,
            &own_clicks,
        )
    };
    remote::listen(focal_core::remote::socket_path(), run_remote);
    let tick = RcBlock::new(|_t: NonNull<NSTimer>| {
        with(Controller::tick);
    });
    let _timer = unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(TICK, true, &tick) };
    with(Controller::request_observation);
    app.run();
}

/// The display preferences that change what Focal can draw (ADR-032):
/// Reduce Transparency and Increase Contrast in System Settings ›
/// Accessibility › Display.
fn display_environment() -> Environment {
    let ws = NSWorkspace::sharedWorkspace();
    Environment {
        dark: MainThreadMarker::new().is_some_and(|mtm| {
            let appearance = NSApplication::sharedApplication(mtm).effectiveAppearance();
            let names = NSArray::from_slice(&[unsafe { NSAppearanceNameAqua }, unsafe { NSAppearanceNameDarkAqua }]);
            appearance.bestMatchFromAppearancesWithNames(&names).is_some_and(|n| &*n == unsafe { NSAppearanceNameDarkAqua })
        }),
        reduce_transparency: ws.accessibilityDisplayShouldReduceTransparency(),
        increase_contrast: ws.accessibilityDisplayShouldIncreaseContrast(),
    }
}

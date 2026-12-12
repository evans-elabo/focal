//! The state machine (docs/08 §8.5): Off, On, Suspended (peeking is a
//! suspension). No modes yet. The adapter feeds it commands and screen
//! observations, carries out the actions it returns, and renders `plan()`.

use std::collections::BTreeSet;

use crate::command::{Command, Source, Suspension};
use crate::geometry::{App, Snapshot, WindowId};
use crate::lock::{GuestLock, Strength, Summary};
use crate::plan::{Bypass, Environment, Plan, plan_locked, plan_locked_under, plan_with_pins};
use crate::settings::{Resolved, ResolvedHotkeys, Settings};

/// Side effects the adapter must carry out.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// Write the ignore list back to the settings file.
    PersistIgnoredApps(Vec<String>),
    /// (Re-)register the global hotkeys.
    RegisterHotkeys(ResolvedHotkeys),
    SetLaunchAtLogin(bool),
    OpenSettings,
    CheckForUpdates,
    Quit,
    /// Show the system's own unlock prompt (Touch ID, the login password,
    /// Windows Hello) and send back `Command::OwnerAnswered`.
    VerifyOwner,
    /// A guest lock started: put the barrier up, and with `Strict` the
    /// keyboard filter.
    LockStarted(Strength),
    /// The guest lock ended: take the barrier down.
    LockEnded(Summary),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Status {
    pub enabled: bool,
    pub suspended: Vec<Suspension>,
    pub bypass: Option<Bypass>,
    pub frontmost: Option<App>,
    /// The blur can't be drawn now (Reduce Transparency is on), so the
    /// overlay is blur-free with a tint.
    pub blur_unavailable: bool,
    /// The focused window is pinned.
    pub focused_pinned: bool,
    /// How many windows are pinned.
    pub pins: usize,
    /// Locked to chosen windows (Guest Lock, ADR-038).
    pub locked: bool,
}

pub struct Engine {
    settings: Settings,
    resolved: Resolved,
    enabled: bool,
    suspensions: BTreeSet<Suspension>,
    snapshot: Snapshot,
    environment: Environment,
    /// Windows the user pinned, in the order pinned, with their process:
    /// they stay sharp whatever is in front. Kept for this session only;
    /// window IDs don't outlive it.
    pins: Vec<(WindowId, i32)>,
    /// Guest Lock (ADR-038). Never saved.
    lock: GuestLock,
    /// The adapter can put up a barrier and verify the owner. Without
    /// both, a lock would refuse every command and stop nothing.
    can_lock: bool,
    /// The adapter keeps the lock's blur under the locked windows
    /// (`plan_locked_under`, Windows) instead of in front of every window
    /// with holes cut for them (`plan_locked`, macOS).
    lock_under: bool,
    /// The adapter can filter the keyboard now (on macOS: Accessibility is
    /// granted), so a lock may be Strict.
    strict_available: bool,
    /// The adapter's clock at the last `tick` (seconds).
    now: f64,
    /// During a lock: what stays locked even inside a locked window's hole
    /// (the Dock's strip). From the adapter.
    lock_obstacles: Vec<crate::geometry::Rect>,
    /// During a lock: processes the adapter has just told to hide. Their
    /// windows are on their way off the screen, so the blur isn't painted
    /// over the locked windows for them. They still can't be clicked.
    lock_leaving: Vec<i32>,
}

impl Engine {
    pub fn new(settings: Settings, resolved: Resolved) -> Self {
        let enabled = settings.general.start_enabled;
        Self {
            settings,
            resolved,
            enabled,
            suspensions: BTreeSet::new(),
            snapshot: Snapshot::default(),
            environment: Environment::default(),
            pins: Vec::new(),
            lock: GuestLock::default(),
            can_lock: false,
            lock_under: false,
            strict_available: false,
            now: 0.0,
            lock_obstacles: Vec::new(),
            lock_leaving: Vec::new(),
        }
    }

    /// The adapter has a barrier and a way to verify the owner, so
    /// `Command::Lock` may start a guest lock.
    pub fn allow_guest_lock(&mut self) {
        self.can_lock = true;
    }

    /// During a lock, plan the blur under the locked windows (see
    /// `plan_locked_under`).
    pub fn plan_lock_under(&mut self) {
        self.lock_under = true;
    }

    /// Whether the keyboard filter can run now. The permission can come
    /// and go at any time, so the adapter says so before each lock.
    pub fn set_strict_available(&mut self, available: bool) {
        self.strict_available = available;
    }

    /// Where the Dock is, as far as the adapter can tell (see
    /// `lock::obstacles_on`).
    pub fn set_lock_obstacles(&mut self, obstacles: Vec<crate::geometry::Rect>) {
        self.lock_obstacles = obstacles;
    }

    /// The processes whose windows are leaving the screen (just told to
    /// hide): see `lock_leaving`.
    pub fn set_lock_leaving(&mut self, pids: Vec<i32>) {
        self.lock_leaving = pids;
    }

    /// What catches clicks during a lock, display by display. Every window
    /// counts, leaving or not: a click never reaches one that isn't locked.
    pub fn lock_cover(&self) -> Vec<crate::lock::Cover> {
        self.lock.cover(&self.snapshot, &self.lock_obstacles)
    }

    /// Where the Dock is dimmed during a lock: its strip on each display,
    /// but not where a locked window is full screen (`lock::obstacles_on`).
    pub fn lock_dock_strips(&self) -> Vec<crate::geometry::Rect> {
        if !self.lock.locked() {
            return Vec::new();
        }
        let locked: Vec<WindowId> = self.lock.windows().iter().map(|(id, _)| *id).collect();
        self.snapshot.displays.iter().flat_map(|d| crate::lock::obstacles_on(&self.snapshot, d.frame, &locked, &self.lock_obstacles)).collect()
    }

    pub fn lock(&self) -> &GuestLock {
        &self.lock
    }

    /// A locked window closed: its hole goes, and the lock stays on.
    pub fn locked_window_closed(&mut self, id: WindowId) {
        self.lock.window_closed(id);
    }

    /// The adapter's clock. `true`: a lock's time limit just ran out, so
    /// draw again.
    pub fn tick(&mut self, now: f64) -> bool {
        self.now = now;
        self.lock.tick(now)
    }

    /// Actions to run once at start-up.
    pub fn startup_actions(&self) -> Vec<Action> {
        vec![
            Action::RegisterHotkeys(self.resolved.hotkeys.clone()),
            Action::SetLaunchAtLogin(self.settings.general.launch_at_login),
        ]
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn resolved(&self) -> &Resolved {
        &self.resolved
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn active(&self) -> bool {
        self.enabled && self.suspensions.is_empty()
    }

    pub fn observe(&mut self, snapshot: Snapshot) {
        self.snapshot = snapshot;
    }

    pub fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    /// The system display preferences, as the adapter last read them.
    pub fn set_environment(&mut self, environment: Environment) {
        if environment != self.environment {
            log::info!("display preferences: {environment:?}");
        }
        self.environment = environment;
    }

    pub fn environment(&self) -> Environment {
        self.environment
    }

    /// The pinned windows and their processes, in the order pinned.
    pub fn pinned(&self) -> &[(WindowId, i32)] {
        &self.pins
    }

    fn is_pinned(&self, id: WindowId) -> bool {
        self.pins.iter().any(|(p, _)| *p == id)
    }

    pub fn plan(&self) -> Plan {
        let dark = self.settings.dark_look_in_use(self.environment.dark);
        let view = dark.then(|| self.settings.editing_view(true));
        let dark_resolved = dark.then(|| Resolved { tint: self.resolved.dark_tint, ..self.resolved.clone() });
        let (settings, resolved) = match (&view, &dark_resolved) {
            (Some(v), Some(r)) => (v, r),
            _ => (&self.settings, &self.resolved),
        };
        let mut p = if self.lock.locked() {
            // Guest Lock (ADR-038): the blur shows whether it was on or not,
            // whatever is in front, until the displays can't be drawn on.
            // Peeks and file drags don't show what is behind it, and
            // Mission Control hides the lock's blur by itself, in step with
            // its animation (the adapter makes it Transient).
            let paused = self
                .suspensions
                .iter()
                .any(|s| matches!(s, Suspension::DisplayRebuild | Suspension::Sleep | Suspension::SessionInactive));
            let locked: Vec<WindowId> = self.lock.windows().iter().map(|(id, _)| *id).collect();
            // What is painted leaves out windows on their way off screen.
            let staying = (!self.lock_leaving.is_empty()).then(|| {
                let mut s = self.snapshot.clone();
                s.windows.retain(|w| !self.lock_leaving.contains(&w.pid));
                s
            });
            let snapshot = staying.as_ref().unwrap_or(&self.snapshot);
            let mut p = if self.lock_under {
                plan_locked_under(settings, resolved, snapshot, &locked, !paused)
            } else {
                plan_locked(settings, resolved, snapshot, &locked, &self.lock_obstacles, !paused)
            };
            p.effect = crate::lock::effect(p.effect);
            p
        } else {
            let pins: Vec<WindowId> = self.pins.iter().map(|(id, _)| *id).collect();
            plan_with_pins(settings, resolved, &self.snapshot, &pins, self.active())
        };
        p.effect = self.environment.adapt(p.effect);
        p
    }

    pub fn status(&self) -> Status {
        Status {
            enabled: self.enabled,
            suspended: self.suspensions.iter().copied().collect(),
            bypass: self.plan().bypass,
            frontmost: self.snapshot.frontmost.clone(),
            blur_unavailable: self.environment.blur_unavailable() && !self.settings.effect.blur_free,
            focused_pinned: self.snapshot.focused_window().is_some_and(|w| self.is_pinned(w.id)),
            pins: self.pins.len(),
            locked: self.lock.locked(),
        }
    }

    pub fn handle(&mut self, command: Command, source: Source) -> Vec<Action> {
        match &command {
            Command::ApplySettings(_) => log::debug!("command ApplySettings from {source:?}"),
            other => log::debug!("command {other:?} from {source:?}"),
        }
        if let Err(why) = self.lock.check_command(&command, source) {
            log::info!("command from {source:?} refused: {why}");
            return Vec::new();
        }
        match command {
            Command::Lock => {
                // The window in front, then the pinned ones.
                let front = self.snapshot.focused_window().map(|w| (w.id, w.pid));
                let windows: Vec<(WindowId, i32)> = front.into_iter().chain(self.pins.iter().copied()).collect();
                return self.start_lock(&windows);
            }
            Command::LockWindows(chosen) => {
                // Only windows on screen now, with the process they had when
                // chosen: a window ID is never reused while its window
                // lives, but a closed one's could be by now.
                let windows: Vec<(WindowId, i32)> =
                    chosen.into_iter().filter(|(id, pid)| self.snapshot.windows.iter().any(|w| w.id == *id && w.pid == *pid)).collect();
                if windows.is_empty() {
                    log::info!("lock: none of the chosen windows is on screen");
                    return Vec::new();
                }
                return self.start_lock(&windows);
            }
            Command::Unlock => return if self.lock.ask() { vec![Action::VerifyOwner] } else { Vec::new() },
            Command::OwnerAnswered(proof) => return self.lock.answer(proof).map(Action::LockEnded).into_iter().collect(),
            Command::SystemLocked => self.lock.system_locked(),
            Command::OwnerSignedIn => return self.lock.owner_signed_in().map(Action::LockEnded).into_iter().collect(),
            // Turning the blur on or off ends a peek.
            Command::Toggle => {
                self.enabled = !self.enabled;
                self.suspensions.remove(&Suspension::Peek);
                self.suspensions.remove(&Suspension::CornerPeek);
            }
            Command::On | Command::Off => {
                self.enabled = command == Command::On;
                self.suspensions.remove(&Suspension::Peek);
                self.suspensions.remove(&Suspension::CornerPeek);
            }
            Command::ToggleIgnoreFrontmost => {
                let Some(id) = self.snapshot.frontmost.as_ref().and_then(|a| a.id.clone()) else {
                    log::info!("ignore: the frontmost app has no identifier");
                    return Vec::new();
                };
                return if self.settings.is_ignored(&id) { self.unignore(&id) } else { self.ignore(id) };
            }
            Command::IgnoreApp(id) => return self.ignore(id),
            Command::UnignoreApp(id) => return self.unignore(&id),
            Command::PinFocused(_) | Command::TogglePinFocused => {
                let Some((id, pid)) = self.snapshot.focused_window().map(|w| (w.id, w.pid)) else {
                    log::info!("pin: no window has focus");
                    return Vec::new();
                };
                let pin = match command {
                    Command::PinFocused(on) => on,
                    _ => !self.is_pinned(id),
                };
                if pin && !self.is_pinned(id) {
                    self.pins.push((id, pid));
                } else if !pin {
                    self.pins.retain(|(p, _)| *p != id);
                }
            }
            Command::Pin(id, pid) => {
                if !self.is_pinned(id) {
                    self.pins.push((id, pid));
                }
            }
            Command::Unpin(id) => self.pins.retain(|(p, _)| *p != id),
            Command::UnpinAll => self.pins.clear(),
            Command::ApplySettings(new) => {
                let (settings, resolved) = *new;
                let mut actions = Vec::new();
                if resolved.hotkeys != self.resolved.hotkeys {
                    actions.push(Action::RegisterHotkeys(resolved.hotkeys.clone()));
                }
                if settings.general.launch_at_login != self.settings.general.launch_at_login {
                    actions.push(Action::SetLaunchAtLogin(settings.general.launch_at_login));
                }
                self.settings = settings;
                self.resolved = resolved;
                return actions;
            }
            // Peeking only makes sense while the blur is on.
            Command::Suspend(Suspension::Peek | Suspension::CornerPeek) if !self.enabled => {}
            Command::Suspend(reason) => {
                self.suspensions.insert(reason);
            }
            Command::Resume(reason) => {
                self.suspensions.remove(&reason);
            }
            Command::OpenSettings => return vec![Action::OpenSettings],
            Command::CheckForUpdates => return vec![Action::CheckForUpdates],
            Command::Quit => return vec![Action::Quit],
        }
        Vec::new()
    }

    /// Start a guest lock to `windows`, as the settings say: Strict if
    /// asked for and the adapter can filter the keyboard, with the time
    /// limit if there is one.
    fn start_lock(&mut self, windows: &[(WindowId, i32)]) -> Vec<Action> {
        if !self.can_lock {
            log::info!("lock: not available on this platform yet");
            return Vec::new();
        }
        let wanted = &self.settings.guest_lock;
        let strength = if wanted.strict && self.strict_available { Strength::Strict } else { Strength::Basic };
        if wanted.strict && !self.strict_available {
            let why = if cfg!(target_os = "macos") { "needs Accessibility, which Focal doesn't have" } else { "can't filter the keyboard here" };
            log::warn!("lock: Strict {why}; locking without the keyboard filter");
        }
        let limit = (wanted.time_limit > 0).then_some(wanted.time_limit as f64 * 60.0);
        match self.lock.start(windows, strength, limit, self.now) {
            Ok(()) => vec![Action::LockStarted(strength)],
            Err(why) => {
                log::info!("lock: {why}");
                Vec::new()
            }
        }
    }

    fn ignore(&mut self, id: String) -> Vec<Action> {
        if self.settings.is_ignored(&id) {
            return Vec::new();
        }
        self.settings.rules.ignored_apps.push(id);
        vec![Action::PersistIgnoredApps(self.settings.rules.ignored_apps.clone())]
    }

    fn unignore(&mut self, id: &str) -> Vec<Action> {
        let before = self.settings.rules.ignored_apps.len();
        self.settings.rules.ignored_apps.retain(|a| !a.eq_ignore_ascii_case(id));
        if self.settings.rules.ignored_apps.len() == before {
            return Vec::new();
        }
        vec![Action::PersistIgnoredApps(self.settings.rules.ignored_apps.clone())]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::{Display, Rect, Window};
    use crate::settings::parse;

    #[test]
    fn peeking_hides_the_overlay_until_resumed_and_toggling_ends_it() {
        let mut e = engine();
        assert!(e.plan().overlays[0].visible);
        e.handle(Command::Suspend(Suspension::Peek), Source::Gesture);
        assert!(!e.plan().overlays[0].visible);
        assert!(e.enabled(), "peeking leaves Focal on");
        e.handle(Command::Resume(Suspension::Peek), Source::Gesture);
        assert!(e.plan().overlays[0].visible);
        // A plain shake during a peek turns the blur off and ends the peek;
        // the next one turns it back on, not into a peek.
        e.handle(Command::Suspend(Suspension::Peek), Source::Gesture);
        e.handle(Command::Toggle, Source::Gesture);
        e.handle(Command::Toggle, Source::Gesture);
        assert!(e.plan().overlays[0].visible);
    }

    #[test]
    fn reduce_transparency_draws_a_tint_and_says_so() {
        let mut e = engine();
        assert!(!e.plan().effect.blur_free);
        e.set_environment(Environment { reduce_transparency: true, ..Default::default() });
        assert!(e.plan().effect.blur_free);
        assert!(e.status().blur_unavailable);
        assert!(!e.settings().effect.blur_free, "the file is left alone");
        e.set_environment(Environment::default());
        assert!(!e.plan().effect.blur_free);
        assert!(!e.status().blur_unavailable);
    }

    #[test]
    fn dark_mode_draws_the_dark_look_when_there_is_one() {
        let mut e = engine();
        let mut s = e.settings().clone();
        s.effect.blur = 20;
        s.set_dark_look(true);
        s.dark.blur = 90;
        s.dark.tint = "red".into();
        let (r, _) = s.validate();
        e.handle(Command::ApplySettings(Box::new((s, r))), Source::Menu);
        let light = e.plan().effect;
        e.set_environment(Environment { dark: true, ..Default::default() });
        let dark = e.plan().effect;
        assert!(dark.blur_radius > light.blur_radius);
        assert_ne!(dark.tint, light.tint, "the dark look's own tint");
        // Without a dark look, dark mode looks the same as light.
        let mut s = e.settings().clone();
        s.set_dark_look(false);
        let (r, _) = s.validate();
        e.handle(Command::ApplySettings(Box::new((s, r))), Source::Menu);
        assert_eq!(e.plan().effect, light);
    }

    #[test]
    fn no_peek_while_the_blur_is_off() {
        let mut e = engine();
        e.handle(Command::Off, Source::Hotkey);
        e.handle(Command::Suspend(Suspension::Peek), Source::Gesture);
        e.handle(Command::On, Source::Hotkey);
        assert!(e.plan().overlays[0].visible, "no stale peek left behind");
    }

    fn engine() -> Engine {
        let mut s = Settings::default();
        let (r, _) = s.validate();
        let mut e = Engine::new(s, r);
        e.observe(Snapshot {
            displays: vec![Display { id: 1, frame: Rect::new(0.0, 0.0, 1000.0, 800.0) }],
            windows: vec![Window { id: 7, pid: 42, frame: Rect::new(10.0, 10.0, 300.0, 200.0) }],
            frontmost: Some(App { pid: 42, id: Some("com.example.editor".into()), name: Some("Editor".into()) }),
            desktop_focus: None,
            app_ids: Default::default(),
        });
        e
    }

    #[test]
    fn pinning_the_focused_window() {
        let mut e = engine();
        // A second app's window, under the editor's.
        let mut snap = e.snapshot().clone();
        snap.windows.push(Window { id: 8, pid: 43, frame: Rect::new(400.0, 300.0, 300.0, 200.0) });
        e.observe(snap.clone());
        assert!(e.plan().overlays[0].mask.is_empty());
        e.handle(Command::TogglePinFocused, Source::Hotkey);
        assert!(e.status().focused_pinned);
        // The other app comes to the front: the pinned editor window stays sharp.
        snap.windows.swap(0, 1);
        snap.frontmost = Some(App { pid: 43, id: Some("com.example.browser".into()), name: None });
        e.observe(snap.clone());
        assert!(!e.status().focused_pinned);
        assert_eq!(e.status().pins, 1);
        assert_eq!(e.plan().overlays[0].mask.len(), 1);
        assert_eq!(e.pinned(), &[(7, 42)]);
        e.handle(Command::Pin(8, 43), Source::Menu);
        e.handle(Command::Pin(8, 43), Source::Menu);
        assert_eq!(e.pinned(), &[(7, 42), (8, 43)], "a chosen window, once");
        e.handle(Command::Unpin(8), Source::Menu);
        e.handle(Command::Unpin(99), Source::Menu);
        assert_eq!(e.status().pins, 1, "unpinning another window changes nothing");
        e.handle(Command::Unpin(7), Source::Menu);
        assert!(e.plan().overlays[0].mask.is_empty());
        snap.windows.swap(0, 1);
        snap.frontmost = Some(App { pid: 42, id: Some("com.example.editor".into()), name: None });
        e.observe(snap);
        e.handle(Command::TogglePinFocused, Source::Hotkey);
        e.handle(Command::UnpinAll, Source::Menu);
        assert_eq!(e.status().pins, 0);
        // Pinning twice is still pinned; unpinning something unpinned is fine.
        e.handle(Command::PinFocused(true), Source::Url);
        e.handle(Command::PinFocused(true), Source::Url);
        assert_eq!(e.status().pins, 1);
        e.handle(Command::PinFocused(false), Source::Url);
        e.handle(Command::PinFocused(false), Source::Url);
        assert_eq!(e.status().pins, 0);
    }

    #[test]
    fn a_lock_under_the_locked_windows_keeps_windows_in_front_whole() {
        let mut e = engine();
        e.allow_guest_lock();
        e.plan_lock_under();
        // The editor (7) in front, a second app's window (8) behind it.
        let mut snap = e.snapshot().clone();
        snap.windows.push(Window { id: 8, pid: 43, frame: Rect::new(400.0, 300.0, 300.0, 200.0) });
        e.observe(snap.clone());
        e.handle(Command::Lock, Source::Hotkey);
        let p = e.plan();
        assert_eq!(p.overlays[0].below, Some(7), "directly under the locked window");
        assert!(p.overlays[0].visible);
        assert!(p.overlays[0].mask.is_empty(), "no hole: the locked window is above the blur");

        // Another app's window comes in front of it: the blur stays under
        // the locked window, so that window is whole and sharp (until the
        // watchdog sends it away), never cut by a hole.
        snap.windows.insert(0, Window { id: 9, pid: 50, frame: Rect::new(100.0, 100.0, 400.0, 300.0) });
        e.observe(snap.clone());
        let p = e.plan();
        assert_eq!(p.overlays[0].below, Some(7));
        assert!(p.overlays[0].mask.is_empty());

        // A pinned window behind the one in front is locked too: a hole for
        // it, the blur still under the front one.
        e.handle(Command::Unlock, Source::Hotkey);
        e.handle(Command::OwnerAnswered(crate::lock::Proof::Verified), Source::System);
        assert!(!e.status().locked);
        snap.windows.remove(0);
        e.observe(snap.clone());
        e.handle(Command::Pin(8, 43), Source::Menu);
        e.handle(Command::Lock, Source::Hotkey);
        let p = e.plan();
        assert_eq!(p.overlays[0].below, Some(7));
        assert_eq!(p.overlays[0].mask, vec![crate::plan::MaskStep { frame: Rect::new(400.0, 300.0, 300.0, 200.0), clear: true }]);

        // None of the locked windows on screen (minimised, another
        // desktop): nothing to sit under, so the adapter covers everything.
        snap.windows.clear();
        e.observe(snap);
        let p = e.plan();
        assert_eq!(p.overlays[0].below, None);
        assert!(p.overlays[0].visible);
    }

    #[test]
    fn locking_to_the_window_in_front() {
        use crate::lock::Proof;
        let mut e = engine();
        assert!(e.handle(Command::Lock, Source::Menu).is_empty(), "an adapter with no barrier can't lock");
        assert!(!e.status().locked);
        e.allow_guest_lock();
        // A second app's window, pinned from the menu, behind the editor's.
        let mut snap = e.snapshot().clone();
        snap.windows.push(Window { id: 8, pid: 43, frame: Rect::new(400.0, 300.0, 300.0, 200.0) });
        e.observe(snap.clone());
        e.handle(Command::Pin(8, 43), Source::Menu);
        assert_eq!(e.handle(Command::Lock, Source::Hotkey), vec![Action::LockStarted(Strength::Basic)]);
        assert!(e.status().locked);
        assert_eq!(e.lock().windows(), &[(7, 42), (8, 43)], "the window in front and the pinned one");
        assert!(e.handle(Command::Lock, Source::Hotkey).is_empty(), "already locked");

        // Nothing a guest can reach changes anything.
        assert!(e.handle(Command::Quit, Source::Url).is_empty());
        assert!(e.handle(Command::Quit, Source::Menu).is_empty());
        e.handle(Command::Off, Source::Hotkey);
        e.handle(Command::UnpinAll, Source::Phone);
        e.handle(Command::Suspend(Suspension::Peek), Source::Gesture);
        assert!(e.active() && e.status().pins == 1 && e.status().locked);
        assert!(e.handle(Command::OwnerAnswered(Proof::Verified), Source::Url).is_empty(), "a forged answer");
        assert!(e.handle(Command::OwnerAnswered(Proof::Verified), Source::System).is_empty(), "an answer nobody asked for");
        assert!(e.status().locked);

        // The blur shows over everything, with holes at the locked windows. Another app's window in front is
        // filled back in over the one it overlaps.
        snap.windows.insert(0, Window { id: 9, pid: 50, frame: Rect::new(250.0, 100.0, 300.0, 300.0) });
        snap.frontmost = Some(App { pid: 50, id: Some("com.example.mail".into()), name: None });
        e.observe(snap);
        let o = &e.plan().overlays[0];
        assert!(o.visible && o.below.is_none(), "above everything");
        let steps: Vec<(u64, bool)> = o.mask.iter().map(|m| (if m.frame.x == 10.0 { 7 } else if m.frame.x == 400.0 { 8 } else { 9 }, m.clear)).collect();
        assert_eq!(steps, [(8, true), (7, true), (9, false)], "bottom to top: both locked windows cut out, the one in front filled back in");
        assert!(!e.plan().effect.blur_free && e.plan().effect.gradient.is_none());
        // Mission Control hides it by itself; pausing would only add a
        // fade out and back in, late.
        e.handle(Command::Suspend(Suspension::MissionControl), Source::System);
        assert!(e.plan().overlays[0].visible);
        e.handle(Command::Resume(Suspension::MissionControl), Source::System);
        e.handle(Command::Suspend(Suspension::Peek), Source::System);
        assert!(e.plan().overlays[0].visible, "no peeking behind a lock");
        e.handle(Command::Resume(Suspension::Peek), Source::System);
        e.handle(Command::Suspend(Suspension::Sleep), Source::System);
        assert!(!e.plan().overlays[0].visible, "the displays are asleep");
        e.handle(Command::Resume(Suspension::Sleep), Source::System);

        // The owner: a failed try, then the system says yes.
        assert_eq!(e.handle(Command::Unlock, Source::Hotkey), vec![Action::VerifyOwner]);
        assert!(e.handle(Command::Unlock, Source::Menu).is_empty(), "one prompt at a time");
        assert!(e.handle(Command::OwnerAnswered(Proof::Failed), Source::System).is_empty());
        assert_eq!(e.handle(Command::Unlock, Source::Menu), vec![Action::VerifyOwner]);
        let ended = e.handle(Command::OwnerAnswered(Proof::Verified), Source::System);
        assert_eq!(ended, vec![Action::LockEnded(Summary { failed_attempts: 1 })]);
        assert!(!e.status().locked);
        assert!(e.plan().overlays[0].visible, "back as it was (the Off above was refused)");
        assert_eq!(e.handle(Command::Quit, Source::Menu), vec![Action::Quit], "commands work again");
    }

    #[test]
    fn locking_to_chosen_windows_as_the_settings_say() {
        let mut e = engine();
        e.allow_guest_lock();
        let mut snap = e.snapshot().clone();
        snap.windows.push(Window { id: 8, pid: 43, frame: Rect::new(400.0, 300.0, 300.0, 200.0) });
        e.observe(snap);
        // Gone, or a window ID now owned by another process: left out.
        let chosen = vec![(8, 43), (99, 42), (7, 50)];
        assert_eq!(e.handle(Command::LockWindows(chosen), Source::Menu), vec![Action::LockStarted(Strength::Basic)]);
        assert_eq!(e.lock().windows(), &[(8, 43)]);
        assert!(e.handle(Command::LockWindows(vec![(7, 42)]), Source::Menu).is_empty(), "already locked");
        e.handle(Command::SystemLocked, Source::System);
        e.handle(Command::OwnerSignedIn, Source::System);
        assert!(e.handle(Command::LockWindows(vec![(99, 42)]), Source::Menu).is_empty(), "nothing chosen is on screen");
        assert!(!e.status().locked);

        // A paired phone can start a lock (ADR-037), but never end one.
        assert_eq!(e.handle(Command::LockWindows(vec![(8, 43)]), Source::Phone), vec![Action::LockStarted(Strength::Basic)]);
        assert!(e.handle(Command::Unlock, Source::Phone).is_empty(), "a phone can't unlock");
        assert!(e.status().locked);
        e.handle(Command::SystemLocked, Source::System);
        e.handle(Command::OwnerSignedIn, Source::System);
        assert!(!e.status().locked);

        // Strict and a time limit, from the settings.
        let mut s = e.settings().clone();
        s.guest_lock.strict = true;
        s.guest_lock.time_limit = 30;
        let (r, _) = s.validate();
        e.handle(Command::ApplySettings(Box::new((s, r))), Source::Menu);
        e.tick(100.0);
        // Without Accessibility, Strict can't filter: the lock is Basic.
        assert_eq!(e.handle(Command::Lock, Source::Hotkey), vec![Action::LockStarted(Strength::Basic)]);
        e.handle(Command::SystemLocked, Source::System);
        e.handle(Command::OwnerSignedIn, Source::System);
        e.set_strict_available(true);
        assert_eq!(e.handle(Command::Lock, Source::Hotkey), vec![Action::LockStarted(Strength::Strict)]);
        assert_eq!(e.lock().strength(), Some(Strength::Strict));
        assert!(!e.tick(100.0 + 30.0 * 60.0 - 1.0));
        assert!(e.tick(100.0 + 30.0 * 60.0), "thirty minutes on: the time is up");
        assert!(e.lock().expired() && e.lock().windows().is_empty());
    }

    #[test]
    fn the_docks_strip_is_blurred_over_a_locked_window() {
        let mut e = engine();
        e.allow_guest_lock();
        e.handle(Command::Lock, Source::Hotkey);
        // The editor (10,10 300×200) reaches under a Dock along y 150–200.
        e.set_lock_obstacles(vec![Rect::new(0.0, 150.0, 1000.0, 50.0)]);
        let mask = e.plan().overlays[0].mask.clone();
        assert_eq!(mask.last().map(|m| (m.frame, m.clear)), Some((Rect::new(0.0, 150.0, 1000.0, 50.0), false)), "{mask:?}");
        assert!(e.lock_cover()[0].rects.iter().any(|r| r.y <= 160.0 && r.y + r.h >= 190.0 && r.x <= 50.0 && r.x + r.w >= 50.0));
    }

    #[test]
    fn a_window_on_its_way_out_isnt_painted_but_still_cant_be_clicked() {
        let mut e = engine();
        e.allow_guest_lock();
        e.handle(Command::Lock, Source::Hotkey);
        // Another app's window comes in front of the locked editor (10,10 300×200).
        let mut snap = e.snapshot().clone();
        snap.windows.insert(0, Window { id: 9, pid: 50, frame: Rect::new(100.0, 50.0, 300.0, 300.0) });
        e.observe(snap);
        let filled = |e: &Engine| e.plan().overlays[0].mask.iter().any(|m| !m.clear);
        let caught = |e: &Engine| e.lock_cover()[0].rects.iter().any(|r| r.x <= 150.0 && r.x + r.w > 150.0 && r.y <= 100.0 && r.y + r.h > 100.0);
        assert!(filled(&e) && caught(&e), "blurred over the editor, and caught");
        // Told to hide: not painted over the editor any more, still caught.
        e.set_lock_leaving(vec![50]);
        assert!(!filled(&e), "the editor shows whole");
        assert!(caught(&e), "a click there still doesn't reach the other app");
        e.set_lock_leaving(Vec::new());
        assert!(filled(&e), "it didn't go: blurred again");
    }

    #[test]
    fn the_dock_is_dimmed_except_under_a_full_screen_locked_window() {
        let mut e = engine();
        e.allow_guest_lock();
        assert!(e.lock_dock_strips().is_empty(), "no lock");
        e.handle(Command::Lock, Source::Hotkey);
        let dock = Rect::new(0.0, 730.0, 1000.0, 70.0);
        e.set_lock_obstacles(vec![dock]);
        assert_eq!(e.lock_dock_strips(), vec![dock]);
        let mut snap = e.snapshot().clone();
        snap.windows[0].frame = Rect::new(0.0, 0.0, 1000.0, 800.0);
        e.observe(snap);
        assert!(e.lock_dock_strips().is_empty(), "the film is full screen: nothing is dimmed over it");
    }

    #[test]
    fn a_lock_shows_the_blur_even_when_it_was_off() {
        let mut e = engine();
        e.allow_guest_lock();
        e.handle(Command::Off, Source::Menu);
        assert!(!e.plan().overlays[0].visible);
        e.handle(Command::Lock, Source::Hotkey);
        assert!(e.plan().overlays[0].visible);
        e.handle(Command::SystemLocked, Source::System);
        e.handle(Command::OwnerSignedIn, Source::System);
        assert!(!e.plan().overlays[0].visible, "off again once unlocked");
    }

    #[test]
    fn signing_back_in_ends_a_lock() {
        let mut e = engine();
        e.allow_guest_lock();
        e.handle(Command::Lock, Source::Menu);
        assert!(e.handle(Command::OwnerSignedIn, Source::System).is_empty(), "the lock screen was never up");
        e.handle(Command::SystemLocked, Source::System);
        assert!(e.handle(Command::OwnerSignedIn, Source::Cli).is_empty(), "only the system can say so");
        assert_eq!(e.handle(Command::OwnerSignedIn, Source::System), vec![Action::LockEnded(Summary { failed_attempts: 0 })]);
        // With no window in front there is nothing to lock to.
        let mut snap = e.snapshot().clone();
        snap.windows.clear();
        e.observe(snap);
        assert!(e.handle(Command::Lock, Source::Menu).is_empty());
        assert!(!e.status().locked);
    }

    #[test]
    fn toggle_and_suspend() {
        let mut e = engine();
        assert!(e.active() && e.plan().overlays[0].visible);
        e.handle(Command::Toggle, Source::Hotkey);
        assert!(!e.active() && !e.plan().overlays[0].visible);
        e.handle(Command::Toggle, Source::Menu);
        e.handle(Command::Suspend(Suspension::Sleep), Source::System);
        e.handle(Command::Suspend(Suspension::DisplayRebuild), Source::System);
        e.handle(Command::Resume(Suspension::Sleep), Source::System);
        assert!(!e.active(), "still rebuilding displays");
        e.handle(Command::Resume(Suspension::DisplayRebuild), Source::System);
        assert!(e.active());
    }

    #[test]
    fn ignore_frontmost_round_trip() {
        let mut e = engine();
        let defaults: Vec<String> = crate::platform::DEFAULT_IGNORED_APPS.iter().map(|a| a.to_string()).collect();
        let a = e.handle(Command::ToggleIgnoreFrontmost, Source::Hotkey);
        assert_eq!(a, vec![Action::PersistIgnoredApps([defaults.clone(), vec!["com.example.editor".into()]].concat())]);
        assert_eq!(e.status().bypass, Some(Bypass::IgnoredApp("com.example.editor".into())));
        let a = e.handle(Command::ToggleIgnoreFrontmost, Source::Hotkey);
        assert_eq!(a, vec![Action::PersistIgnoredApps(defaults)]);
        assert_eq!(e.status().bypass, None);
    }

    #[test]
    fn applying_settings_reports_what_changed() {
        let mut e = engine();
        let (s, r, _) = parse("[general]\nlaunch_at_login = true\n[hotkeys]\ntoggle = \"ctrl+alt+cmd+b\"\n").unwrap();
        let a = e.handle(Command::ApplySettings(Box::new((s, r.clone()))), Source::SettingsFile);
        assert_eq!(a, vec![Action::RegisterHotkeys(r.hotkeys), Action::SetLaunchAtLogin(true)]);
        let (s, r, _) = parse("[general]\nlaunch_at_login = true\n[hotkeys]\ntoggle = \"ctrl+alt+cmd+b\"\n[effect]\nblur = 5\n").unwrap();
        assert!(e.handle(Command::ApplySettings(Box::new((s, r))), Source::SettingsFile).is_empty());
        assert_eq!(e.settings().effect.blur, 5);
    }
}

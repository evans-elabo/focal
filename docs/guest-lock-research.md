# Guest Lock: locking the computer to chosen windows

Prepared 10 December 2026, against the code at `4103ef3` (v1.5.0 plus the phone remote).

Research only: no code was written or run for this study.
- **Platform facts** come from the sources in [Sources](#sources), gathered by three research passes (macOS, Windows, prior art and threat model).
- **Spot checks:** the claims the design leans on most were checked again by hand. They are marked "checked". Anything no source confirmed is marked **UNCONFIRMED** and becomes a spike in the plan.
- **Facts about Focal** are read from its code and ADRs.

**The feature studied.** The owner picks one or more windows and locks the computer to them, for example a browser window with a movie playing. A guest can use those windows and nothing else. Ending the lock needs the owner: the computer's own login password, Touch ID, Apple Watch or Windows Hello. Privacy first: Focal never sees a password, records nothing about the guest, and sends nothing anywhere.

---

## Summary

**Feasible, as a strong deterrent for people you trust. Not as a security boundary.** Every system vendor, every comparable product and the research literature draw the same line. Only a separate user account is a real boundary.

- **Comparable products say the same.**
  - **Lockpaw:** the closest existing Mac app, built the way this study proposes. Its README says it is "a visual privacy tool, not a security boundary" (checked).
  - **Safe Exam Browser:** says it cannot prevent a hard reset.
  - **Microsoft:** describes its own kiosk mode as reducing "inadvertent uses".
- **What the lock protects against.** A guest who is curious but uses the computer normally: clicking, switching apps, opening things. Researchers call this the "UI-bound adversary" (Freed et al., CHI 2018).
- **What it doesn't stop.** Someone determined who holds the power button, types blind into a hidden app, or comes in over SSH.
- **Focal is an unusually good fit.** It already draws an overlay on every display, keeps several chosen windows clear through it (pinned windows, the cut-out mask, ADR-003), and tracks the front app on both systems. A lock is mostly those parts turned into a barrier: the overlay goes opaque, sits above the Dock and taskbar, and stops letting clicks through.
- **The system's own kiosk tools can't be used.**
  - **macOS presentation options** (hide the Dock, disable Cmd-Tab and Force Quit) work only "when this app is active", and Focal is never active (ADR-033). No public API applies them on another app's behalf.
  - **Apple's Assessment Mode** does lock the Mac on another app's behalf. It needs a restricted entitlement Apple gives to exam apps (checked), and it allows apps, not windows.
  - **Windows Assigned Access** needs an administrator, a separate account and signing out.
- **The workable design, three layers on each system:**
  1. **The overlay is the barrier for sight and mouse.** Everything except the chosen windows is covered and cannot be clicked: the Dock, the menu bar, other windows, the taskbar. It needs no permission. This alone is a useful **Basic** lock.
  2. **A keyboard filter.** It stops Cmd-Tab, Mission Control, Spotlight, the locked app's own shortcuts (new window, open file, quit), and the matching keys on Windows.
     - **Permission:** on the Mac it needs **Accessibility**, so it's an opt-in **Strict** lock. On Windows it needs no rights.
     - **Weakness:** it is not watertight. On the Mac, any focused password field turns it off (Secure Input, checked). On Windows it can't block Ctrl+Alt+Del or see input to elevated windows.
  3. **A watchdog.** If anything gets past the first two (an app opened from a link, a new window, Focal itself being stopped), it covers the result, and if Focal is stopped it locks the computer with the system's own lock screen.
- **Unlocking always goes through the operating system:**
  - **macOS:** LocalAuthentication, which offers Touch ID, Apple Watch or the login password. "Your app never gains access to any of the underlying authentication data."
  - **Windows:** Windows Hello through `UserConsentVerifier`.
  - **Fallback on both:** lock the computer (Ctrl-Cmd-Q / Win+L) and sign back in, which ends the guest lock.
  - There is no separate Focal PIN, so there's nothing to forget. Guided Access has that problem; Android's screen pinning avoids it.
- **The browser problem is the biggest privacy gap, and Focal can't close it alone.** Locking the window doesn't lock what's inside it.
  - **What the guest can still reach:** a guest in the owner's normal browser window can open a new tab and reach every site the owner is signed in to (mail, banking), history, downloads and `file://` pages.
  - **What helps:** locking a **Guest or separate profile window** (Chrome or Edge Guest, a Safari profile with no saved logins). Focal should offer to open one and warn when the window being locked is in a signed-in profile. A private or Incognito window is not enough: it still sees bookmarks and saved passwords.
- **Focal has three ways out of a lock of its own,** which the lock must close:
  - **The URL scheme:** a guest could type `focal://quit` in the locked browser.
  - **The phone remote.**
  - **The settings file.**
- **Rules it changes:**
  - Strict mode adds an opt-in Accessibility permission (ADR-009).
  - The unlock prompt may need Focal to come forward briefly, as Sparkle's window already does (ADR-033/036).
  - The URL scheme and the phone remote stop accepting most commands during a lock (ADR-016, ADR-037).
- **Effort:**

  | Stage | Time |
  |---|---|
  | Mac spike | about 1 week |
  | Mac feature | about 3–5 weeks |
  | Windows | about 3–4 weeks more |

  Linux waits for its backends (`docs/linux-research/`).

---

## 1. What the feature has to do

| # | Need | Notes |
|---|---|---|
| N1 | Lock to one window, or several (the user decides) | Several windows, e.g. a movie and a chat. Focal already keeps pinned windows sharp; a lock is "pinned windows, and nothing else". |
| N2 | Nothing else can be seen or used | Other windows, other apps, the Dock or taskbar, the menu bar, app switching, Spotlight or Start, Mission Control or Task View, notifications. |
| N3 | Leaving needs the owner | The computer's login password, Touch ID or Apple Watch (Mac), or Windows Hello (Windows). Focal never sees a password. |
| N4 | Privacy first | Nothing about the guest is recorded or sent. The lock is honest about what it can't stop. |
| N5 | Never strands anyone | If Focal fails, the result must be the system lock screen, never a computer that can't be used. |

## 2. Who it protects against

| Person | Example | Can the lock stop them? |
|---|---|---|
| Curious, using the normal interface | Clicks the Dock, Cmd-Tab, opens Finder, tries other tabs | **Yes**, this is the target. The CHI 2018 "UI-bound adversary": a partner or family member who is authenticated by being at the computer and uses the normal interface, not exploits. |
| Knowledgeable | Knows Ctrl+Alt+Del → Task Manager, types blind into a hidden app, opens `file://` | **Mostly.** The watchdog covers or reacts. The keyboard filter has gaps (Section 4). |
| Determined, with physical access | Holds the power button, boots other media, connects over SSH | **No.** Nothing at app level can. A forced restart lands on the login screen, which needs the owner's password, so it gets them out, not in. |

The honest name is a **privacy lock for people you trust**. That's how Lockpaw, Safe Exam Browser and Microsoft describe theirs. Real isolation is a separate account: macOS Guest User (its files are deleted at log-out; with FileVault on it can only use Safari) or a standard account on Windows. Focal should say so where the feature is turned on.

---

## 3. macOS: what's possible

### What doesn't work

| Mechanism | Why not |
|---|---|
| **Kiosk presentation options** (`NSApplication.presentationOptions`: hide the Dock and menu bar, disable process switching, Force Quit, restart/log out) | Apple: options "in effect for the system **when this app is active**". Making another app active changes the active set. Focal is never active (ADR-033), and nothing applies them for another app. Lockpaw switches them on only while its own password field is up. Apple's support staff point real kiosks to MDM's Autonomous Single App Mode instead. |
| **Automatic Assessment Configuration** (`AEAssessmentSession`, the only API that locks the Mac for another app) | Restricted entitlement, requested from Apple, for assessment (exam) apps. The WWDC26 session on it says so (checked); a developer reports the request form redirecting to "unauthorized" and another waiting 75 days. It allows **apps**, not windows, so a browser would be allowed whole. Apple warns a Mac can get stuck "in assessment mode". |
| **Bringing the locked app back to the front** | Since macOS 14 activation is "a request instead of a command" and "only the active app can influence the activation context". A background app can't force another forward. |
| **Locking the screen through an API** | Only private ones (`SACLockScreenImmediate`). |

### What works

| Layer | How | Permission | Status |
|---|---|---|---|
| **Overlay barrier** | Focal's overlays, at a level above the Dock and menu bar (25 or higher), with holes cut for the locked windows (ADR-003's cut-out mask), capturing clicks outside the holes. | None | Works. Clicks on transparent pixels are fragile (regressions on Sonoma and 26.3), so capture with opaque hit areas around the holes rather than relying on transparency. **Must stay below the shielding level**, or it covers the system's own Touch ID and password prompt. |
| **Covering anything new** | New windows aren't in the holes, so they're covered automatically. This includes the locked app's new windows, Open/Save sheets, Finder windows opened from downloads, and apps opened by links. The hole should exclude any other window overlapping it, so a sheet over the locked window is covered too. | None | Follows from the cut-out design. |
| **Keyboard filter** | An active event tap swallows Cmd-Tab, Mission Control and Space keys, trackpad swipes (these arrive as private gesture events a tap can drop), Spotlight, the Globe key, screenshots, and the locked app's Cmd shortcuts (N, T, O, Q, comma, H, M). | **Accessibility** | Works with gaps. Spotlight, screenshots and Force Quit via the tap are **UNCONFIRMED**. **Secure Input turns every tap off silently** while any password field has focus, including the guest typing into a streaming site's login (checked). The overlay still holds the mouse and sight; what the guest gains is blind typing into a hidden app. |
| **Hiding intruders** | When another app comes forward (Cmd-Tab under Secure Input, a link opening Mail), hide it (`NSRunningApplication.hide()`), keep it covered, and offer "Back to the movie". | None | Whether `hide()` still works for a background caller under cooperative activation is **UNCONFIRMED** (spike). The cover holds either way. |
| **Unlock** | `LAContext.evaluatePolicy(.deviceOwnerAuthentication)`: Touch ID, Apple Watch or the login password. Focal gets only yes or no. | None found | Where the prompt appears for an app that's never active is **UNCONFIRMED** (spike). Precedent: Focal already becomes a normal app briefly for Sparkle's window (ADR-036). |
| **Unlock fallback** | The owner locks the Mac (Ctrl-Cmd-Q) and signs back in. Focal ends the guest lock when the session is unlocked. | None | Focal already observes session changes. The screen-unlocked notification Focal would rely on is undocumented (**UNCONFIRMED**). A guest who locks the Mac is simply locked out. |
| **Fail closed** | If Focal dies during a lock, a small helper locks the Mac. Either Focal or the helper puts the display to sleep (`pmset displaysleepnow`) when "require password immediately" is on, or the helper uses the private lock call. | None | Design, not yet tested (spike). |

**Things the guest can still reach on the Mac in Strict mode:**
- the power button (forced restart → login screen);
- context menus inside the locked window (they draw above the overlay, but what they open is covered);
- blind typing under Secure Input;
- whatever is inside the locked window itself.

## 4. Windows: what's possible

| Layer | How | Rights | Status |
|---|---|---|---|
| **Overlay barrier** | Drop `WS_EX_TRANSPARENT` (it lets every click through, so today's overlay blocks nothing), keep the overlay topmost, cut holes with a window region, and mark it full-screen (`ITaskbarList2::MarkFullscreenWindow`) so the taskbar steps aside. | None | Works. Start, Task View and notifications draw in shell bands above normal topmost windows (**UNCONFIRMED**, widely observed), so the keyboard filter must stop them from opening. |
| **Keyboard filter** | Low-level keyboard hook (`WH_KEYBOARD_LL`): Win key and Win+ combinations, Alt+Tab, Alt+Esc, Ctrl+Esc, Alt+F4, the app's own shortcuts. | None (works for standard users) | **Can't block:** Ctrl+Alt+Del (by design), Win+L (fine: it locks), Game Bar keys, Ctrl+Alt+Tab. **Sees nothing** while an elevated window is in front. The hook is removed silently if it ever takes over 1 s, so it must do no work inline and be checked regularly. |
| **Ctrl+Alt+Del** | Its screen offers Lock, Switch user and Sign out, which all lead to the sign-in screen (fine), plus Task Manager (an escape: it can end Focal). Per-user policy values could remove Task Manager, but whether a standard user can write them is **UNCONFIRMED**, and a crash would leave them set. | — | **Don't write policies.** Rely on the watchdog instead. |
| **Watchdog** | `SetWinEventHook(EVENT_SYSTEM_FOREGROUND)` (works across processes, including elevated ones). When something else comes forward, cover it and minimise it if Windows allows (not for elevated windows). If Focal dies, a helper calls **`LockWorkStation()`** (public), and Focal does the same if the helper dies. | None | Design (spike). Bringing the browser back with `SetForegroundWindow` is unreliable from the background, so cover rather than switch. |
| **Unlock** | `UserConsentVerifier` via `IUserConsentVerifierInterop::RequestVerificationForWindowAsync` (Windows 11), as Bitwarden does from Rust. It verifies the signed-in user; Focal sees no secret. | None | Needs Windows Hello set up. Without it, there's no password fallback in this API. |
| **Unlock fallback** | Win+L and sign back in. Focal ends the guest lock on `WTS_SESSION_UNLOCK`. | None | Avoids validating passwords with `LogonUser`, which would put the password in Focal's memory and risk account lockout. |
| **Not usable** | Assigned Access and Shell Launcher (administrator, separate account, sign out). A separate desktop (`CreateDesktop`, as Safe Exam Browser uses) can't take an existing window, and it breaks screen readers. Edge `--kiosk` opens a new window only. | Admin | — |

**Windows is weaker than the Mac** because Ctrl+Alt+Del can't be blocked. Task Manager can end Focal; the watchdog then locks the PC, so the guest still ends up at the sign-in screen.

**Spike S12 (2026-12-12, [RESULT](../spikes/guest-lock-windows/RESULT.md))** ran this design by hand on Windows 11 26H2. What it changed in the table above:
- **Barrier:** one host-backdrop window per display, kept directly under the locked window as Focal's blur is kept under the window in front, with no hole, and a clear click catcher over the taskbar; marking it full-screen wasn't needed. A topmost blur with a hole was tried first: separate tiles showed seams, and with one window and a region, a window in front of the locked one showed only inside the hole. Start and Task View opened from the keyboard are stopped by the filter.
- **Keyboard filter:** 19 shortcuts held, the Windows key masked rather than dropped (so Win+L still locks). Ctrl+Alt+Tab was seen and dropped.
- **Touchpad gestures get through, and are answered:** a four-finger swipe reaches the next desktop, blurred, for about a second before the locked window's desktop comes back; a swipe up opens Task View above the blur, which the watchdog closes with Esc in about 0.4 s.
- **Watchdog:** `SetForegroundWindow` works from the background after sending a key that does nothing; Task Manager stays under the blur unless set Always on top.
- **Unlock:** Hello's prompt shows above the barrier; its owner must have focus for the fingerprint to work.
- **Failing closed:** the helper must be started under Explorer, not as Focal's child, or Task Manager's End task ends both.

## 5. Inside the locked window: the browser

Locking a window doesn't change what that window can do. In the owner's normal browser window, a guest can:
- open new tabs and reach every site where the owner is signed in (mail, banking, social);
- see history, bookmarks and downloads, and use extensions and DevTools;
- browse `file://` pages.

**Saved passwords:**
- **Chrome and Safari** ask for the system password or Touch ID to *show* them.
- **Chrome** autofills without asking by default.
- **Edge** asks once per browsing session by default.
- **Firefox** asks only if "Require device sign in" is on.

| Window to lock | Isolated from the owner's accounts? |
|---|---|
| Normal window | No |
| Incognito / Private | **No**: still sees bookmarks and saved passwords |
| Chrome / Edge **Guest** | Yes: a blank profile, deleted on close (downloads stay) |
| A separate Safari **profile** with no logins | Yes: its own history, cookies, website data, favourites |

**So Focal should:**
1. Offer **"Open a guest window"** for Chrome, Edge and Brave. Launching with `--guest` needs no permission.
2. For Safari, explain how to make a profile.
3. Warn when the chosen window belongs to a normal profile.
4. List `file://` and in-window navigation as a known limit.

## 6. Focal's own escape routes

| Route | During a lock |
|---|---|
| `focal://` URLs, typed in the locked browser | Refuse everything except harmless reads. Nothing can end or change the lock. |
| The `focal` command line | Same. A guest can't reach a terminal, but it's the same channel. |
| The phone remote (ADR-037) | **Paused.** A paired phone can't end the lock. Unlocking from the phone would need Face ID through WebAuthn, which needs HTTPS the page doesn't have. |
| The settings file (hot reload) | Changes made during a lock are ignored until it ends. |
| Quitting Focal | Not reachable (Force Quit and Activity Monitor are covered, and the keyboard filter stops Cmd-Opt-Esc). If it happens anyway, the watchdog locks the computer. |

## 7. Privacy design

- **No password ever reaches Focal.** Unlocking goes through LocalAuthentication, Windows Hello, or the system lock screen. There's no Focal PIN to store or forget.
- **Nothing about the guest is recorded.** No screenshots, no keystrokes, no window titles. The log says only that a lock started and ended, and how many unlock attempts failed. After unlocking, the owner can optionally see "2 failed attempts".
- **No network.** The lock works offline and the phone remote is paused.
- **Nothing persists.** A restart ends the lock (onto the login screen). The lock isn't saved and restored.
- **The permission is explained where it's asked for** (ADR-009): "Strict lock blocks keyboard shortcuts. It needs Accessibility. Focal uses it only while a lock is on, to drop shortcut keys; it never reads what's typed." The tap drops events by key code. It doesn't record or log them.

---

## 8. Design

**Starting a lock:**
- **"Lock to This Window"** in the menu, the quick panel, or ⌃⌥⌘L locks to the window in front plus any pinned windows.
- **Choosing several windows** uses the existing "Pin a window…" picker first, then Lock. This reuses the pinning Focal already has (N1).
- **A sheet confirms what's locked:**
  - the windows, as thumbnails of the app icon and size (no titles, which would need Screen Recording);
  - **Basic or Strict** (Strict asks for Accessibility the first time);
  - an optional **time limit** ("Cover the screen after 2 hours");
  - the browser warning from Section 5 when it applies.
- **Starting needs no password.** Only ending does.

**While locked:**
- Everything but the locked windows is covered with Focal's blur, made opaque so nothing shows through.
- A small glass capsule in a corner says **"Locked · Unlock"**, so the state is always clear. Android and Guided Access both show the state.
- If something else comes forward, the screen stays covered and the capsule offers **"Back to <app>"**.
- When the time limit runs out, the locked windows are covered too, until the owner unlocks. This follows Guided Access: time running out locks more, never less.

**Ending a lock:**
- **"Unlock"** in the capsule, or ⌃⌥⌘L again. Focal's own hotkeys use Carbon's `RegisterEventHotKey`, which Secure Input doesn't stop and which needs no permission.
- That opens the system's Touch ID or password prompt (Windows Hello on Windows).
- The fallback is to lock the computer and sign back in.
- Failed attempts follow the system's own rate limits.

**Accessibility:**
- The capsule and the start sheet work with VoiceOver and Narrator.
- Reduce Transparency makes the cover solid.
- A screen reader can still move inside the locked windows. Unlike Safe Exam Browser's separate desktop, nothing here breaks it.

## 9. Plan

### Spike (about 1 week, Mac, in `spikes/guest-lock/`)

Questions to answer:
1. Does an overlay at level 25 to 100 with opaque hit areas around holes block the Dock, menu bar, Notification Center, Control Center and hot corners, while the locked window stays fully usable? Does it keep up as that window moves and resizes?
2. Where does `LAContext`'s prompt appear for an app that's never active, with the overlay up? Does it need a brief switch to Accessory, as Sparkle does?
3. With Accessibility granted, which keys and gestures does an active tap actually stop on macOS 27? This includes Cmd-Space, Cmd-Shift-3/4/5, Cmd-Opt-Esc and the Globe key. What happens under Secure Input?
4. Does `NSRunningApplication.hide()` work on another app from a never-active app?
5. Which session-unlock signal is reliable for the fallback?
6. Does the fail-closed helper (display sleep or private lock) work when Focal is killed?

### Mac feature (about 3–5 weeks, if the spike holds)

- **An ADR,** "Guest Lock: a privacy lock for trusted guests, not a security boundary". It amends ADR-009 (the new opt-in permission row), ADR-016 and ADR-037 (refusing commands during a lock) and ADR-003 (the barrier mode).
- **Core** (`focal_core`, shared and unit-tested):
  - the lock state machine (start, locked windows, time limit, unlocking, ended);
  - a planner mode where only locked windows are holes and other windows overlapping them are subtracted;
  - the allowlist for URLs, the CLI and the phone during a lock;
  - the key list for the filter.
- **Mac adapter:** barrier overlays, the event tap (Strict), the hide-and-cover watchdog, the LAContext unlock and its fallback, the fail-closed helper, the capsule, and the start sheet.
- **"Open a guest window"** for Chrome, Edge and Brave, plus the profile warning.
- **Tests:**
  - the state machine and the allowlists, as unit tests;
  - a manual escape checklist, run each release: Cmd-Tab, Mission Control gestures, hot corners, Spotlight, Force Quit, the app's own shortcuts, `focal://quit`, links to other apps, Secure Input, sleep and wake, lid close, plugging in a display, killing Focal.
- **Docs:** README, `SECURITY.md` (the lock is in scope as a privacy feature, with its stated limits), the site.

### Windows (about 3–4 weeks)

Barrier overlay, low-level hook, foreground watchdog, mutual watchdog with `LockWorkStation`, Hello unlock, the Win+L fallback, and the same core.

**Spike first:** done, S12 ([RESULT](../spikes/guest-lock-windows/RESULT.md)). Left open: whether to turn touchpad gestures off during a lock (they are otherwise a brief, blurred limit), face recognition in Hello's prompt, two displays.

### Linux

Later, after the desktop backends (`docs/linux-research/`). Wayland gives an ordinary app no control over other windows, so it would live in the GNOME extension or KWin script.

## 10. Decisions for you

1. **Build it as a privacy lock for trusted guests, saying plainly it's not a security boundary?** Recommended: yes. The alternative is to not build it and point people to the Guest User account.
2. **Strict mode with Accessibility?** It breaks the zero-permission promise, opt-in only. Recommended: yes, opt-in, with Basic (no permission) as the default.
3. **New windows of the locked app** (a second browser window, a new document)? Recommended: covered, so only the windows chosen at the start are usable. Pin more first to allow more.
4. **Unlock methods:** system authentication plus the lock-screen fallback, no Focal PIN. Recommended: yes.
5. **If Focal stops during a lock, lock the computer?** Recommended: yes (fail closed to the system lock screen).
6. **The phone remote during a lock:** fully paused. Recommended: yes.
7. **Time limit that covers the screen when it ends?** Recommended: yes, optional.
8. **Name:** "Guest Lock" (purpose) or "Window Lock" (mechanism)? Recommended: Guest Lock.

---

## Sources

**macOS**
- Apple, [Kiosk Mode technote](https://developer.apple.com/library/archive/technotes/KioskMode/Introduction/Introduction.html) and [`NSApplication.presentationOptions`](https://developer.apple.com/documentation/appkit/nsapplication/presentationoptions): options apply while the app is active.
- Apple Developer Forums: [thread 759341](https://developer.apple.com/forums/thread/759341) (DisableHideApplication) and [thread 707191](https://developer.apple.com/forums/thread/707191) (kiosks → MDM Autonomous Single App Mode).
- Apple, [Automatic Assessment Configuration](https://developer.apple.com/documentation/automaticassessmentconfiguration), [`AEAssessmentApplication`](https://developer.apple.com/documentation/automaticassessmentconfiguration/aeassessmentapplication), [Preparing an educational assessment app for distribution](https://developer.apple.com/documentation/automaticassessmentconfiguration/preparing-an-educational-assessment-app-for-distribution), [the entitlement](https://developer.apple.com/documentation/bundleresources/entitlements/com.apple.developer.automatic-assessment-configuration), [WWDC26 230, "What's new in assessment on macOS"](https://developer.apple.com/videos/play/wwdc2026/230/) (checked), [forum tag](https://developer.apple.com/forums/tags/assessment).
- Apple, [Passing control from one app to another with cooperative activation](https://developer.apple.com/documentation/appkit/passing-control-from-one-app-to-another-with-cooperative-activation) and [WWDC23 10054](https://developer.apple.com/videos/play/wwdc2023/10054/).
- Event taps and permissions: Quinn on the Apple Developer Forums, [thread 820594](https://developer.apple.com/forums/thread/820594) and [thread 735204](https://developer.apple.com/forums/thread/735204).
- Cmd-Tab and gestures: [alt-tab-macos commit 848ae5f](https://github.com/lwouis/alt-tab-macos/commit/848ae5f), [Lockpaw](https://github.com/sorkila/lockpaw) (checked), [iss](https://github.com/hamzaq2000/iss), [bonk issue 8](https://github.com/Captain-Sangam/bonk/issues/8), [sissy issue 40](https://github.com/xsmyile/sissy/issues/40).
- Secure Input stops taps (checked): [Zap PR 55](https://github.com/L-K-M/Zap/pull/55), [Ghostty discussion 14232](https://github.com/ghostty-org/ghostty/discussions/14232), [Mozilla bug 394106](https://bugzilla.mozilla.org/show_bug.cgi?id=394106).
- Click-through and levels: [Apple Developer Forums thread 737584](https://developer.apple.com/forums/thread/737584), [ElectronMacOSClickThrough](https://github.com/loomhq/ElectronMacOSClickThrough), [vorssaint-utils PR 1918](https://github.com/vorssaint/vorssaint-utils/pull/1918) (shielding level covers the auth prompt).
- Apple, [LocalAuthentication](https://developer.apple.com/documentation/localauthentication), [`.deviceOwnerAuthentication`](https://developer.apple.com/documentation/localauthentication/lapolicy/deviceownerauthentication), [forum thread 718474](https://developer.apple.com/forums/thread/718474).
- Lock screen API: [Hardlock](https://github.com/JCTec/Hardlock) (private `SACLockScreenImmediate`).

**Windows**
- Microsoft, [Disabling shortcut keys in games](https://learn.microsoft.com/en-us/windows/win32/dxtecharts/disabling-shortcut-keys-in-games), [LowLevelKeyboardProc](https://learn.microsoft.com/en-us/windows/win32/winmsg/lowlevelkeyboardproc), [MSDN Magazine, July 2000](https://learn.microsoft.com/en-us/archive/msdn-magazine/2000/july/win32-q-a-handy-features-in-windows-and-interlocked-functions), Raymond Chen [on blocking keys](https://devblogs.microsoft.com/oldnewthing/20131216-00/?p=2373).
- Keys that can't be blocked: Microsoft Q&A [1286619](https://learn.microsoft.com/en-us/answers/questions/1286619/blocking-windows-hotkeys-in-an-application) and [1552749](https://learn.microsoft.com/en-us/answers/questions/1552749/disable-hotkey-ctrl-alt-tab).
- UIAccess and integrity: [Only elevate UIAccess applications installed in secure locations](https://learn.microsoft.com/en-us/windows/security/threat-protection/security-policy-settings/user-account-control-only-elevate-uiaccess-applications-that-are-installed-in-secure-locations), [Raymond Chen](https://devblogs.microsoft.com/oldnewthing/20121213-00/?p=5843).
- Task Manager policy: [Task Manager disabled by administrator](https://learn.microsoft.com/en-us/troubleshoot/windows-server/system-management-components/task-manager-disabled-by-administrator), [registry-based policy](https://learn.microsoft.com/en-us/previous-versions/windows/desktop/policy/implementing-registry-based-policy).
- Windows and the taskbar: [Window features](https://learn.microsoft.com/en-us/windows/win32/winmsg/window-features), [SetWindowRgn](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-setwindowrgn), Raymond Chen on [the taskbar and full-screen windows](https://devblogs.microsoft.com/oldnewthing/20250522-00/?p=111211) and [topmost windows](https://devblogs.microsoft.com/oldnewthing/20050607-00/?p=35413).
- Foreground: [SetForegroundWindow](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-setforegroundwindow), [AllowSetForegroundWindow](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-allowsetforegroundwindow), Raymond Chen on [WinEvent hooks](https://devblogs.microsoft.com/oldnewthing/20130325-00/?p=4863).
- Kiosks: [Assigned Access single-app](https://learn.microsoft.com/en-us/windows/configuration/assigned-access/configure-single-app-kiosk), [configuration file](https://learn.microsoft.com/en-us/windows/configuration/assigned-access/configuration-file), [kiosk overview](https://learn.microsoft.com/en-us/windows/configuration/kiosk/), [SetThreadDesktop](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-setthreaddesktop).
- Authentication: Raymond Chen on [`UserConsentVerifier` from Win32](https://devblogs.microsoft.com/oldnewthing/20240925-00/?p=110312), [Bitwarden's Rust implementation](https://github.com/bitwarden/clients/blob/8b5a223ad4ca0f89b6c9bcdbddef464d1755d2c0/apps/desktop/desktop_native/src/biometric/windows.rs), [`UserConsentVerifierAvailability`](https://learn.microsoft.com/en-us/uwp/api/windows.security.credentials.ui.userconsentverifieravailability), Raymond Chen on [`LogonUser` and lockout](https://devblogs.microsoft.com/oldnewthing/20031121-00/?p=41743).
- Touchpad settings (community source): [Eleven Forum](https://www.elevenforum.com/t/change-touchpad-three-finger-swipe-gestures-in-windows-11.7514/).

**Prior art, threat model, browsers**
- Apple, [Guided Access](https://support.apple.com/en-us/111795); Google, [App pinning](https://support.google.com/googlepixeltablet/answer/13592197); forgotten Guided Access passcodes: [Apple Community](https://discussions.apple.com/thread/253687614).
- Safe Exam Browser: [macOS](https://github.com/SafeExamBrowser/seb-mac) and [Windows](https://github.com/SafeExamBrowser/seb-win-refactoring) source, [macOS manual](https://safeexambrowser.org/macosx/mac_usermanual_en.html) and [release notes](https://safeexambrowser.org/macosx/mac_release_notes_en.html), [Windows manual](https://safeexambrowser.org/windows/win_usermanual_en.html), [hard reset](https://sourceforge.net/p/seb/bugs/92/), [desktop-mode trade-offs](https://github.com/SafeExamBrowser/seb-win-refactoring/discussions/440).
- Proctoring tools' footprint: [DSU case study](https://scholar.dsu.edu/cgi/viewcontent.cgi?article=1002&context=honors), [Balash et al. 2021](https://seclab.cs.georgetown.edu/papers/balash2021.pdf).
- Mac Autonomous Single App Mode: [Hexnode](https://www.hexnode.com/mobile-device-management/help/configure-autonomous-single-app-mode-on-macos-devices/).
- Apple, [Guest User settings](https://support.apple.com/guide/mac-help/change-guest-user-settings-mh15600/mac); Microsoft, [Windows security servicing criteria](https://www.microsoft.com/en-us/msrc/windows-security-servicing-criteria).
- Freed et al., ["A Stalker's Paradise", CHI 2018](https://dl.acm.org/doi/10.1145/3173574.3174241) (UI-bound adversary); Tseng et al., [USENIX Security 2020](https://www.usenix.org/system/files/sec20-tseng.pdf).
- Browsers: [Chrome Guest mode](https://support.google.com/chrome/answer/6130773), [Edge profiles and guest](https://support.microsoft.com/en-us/edge/sign-in-and-create-multiple-profiles-in-microsoft-edge), [Safari profiles](https://support.apple.com/en-us/105100), [Firefox private browsing myths](https://support.mozilla.org/en-US/kb/common-myths-about-private-browsing), [Apple Passwords](https://support.apple.com/en-us/105115), [Edge primary password policy](https://learn.microsoft.com/deployedge/microsoft-edge-browser-policies/primarypasswordsetting), [Firefox device sign-in](https://support.mozilla.org/en-US/kb/firefox-password-authentification-prompt).

**Not verified, for the spike:**
- where the LAContext prompt appears for a never-active app;
- which keys an event tap can stop on macOS 27 (Spotlight, screenshots, Force Quit, Globe);
- `hide()` from a background app;
- the screen-unlocked signal;
- whether a standard Windows user can write the per-user policy values;
- Windows touchpad gestures (S12: they get through; see §4);
- whether shell surfaces draw above a topmost full-screen window (S12: Hello's prompt, Task View and an unidentified `explorer.exe` band do; Start and the taskbar's flyouts were stopped before they opened).

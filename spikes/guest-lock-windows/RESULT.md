# S12 result: Guest Lock on Windows

**Question:** can Focal lock a Windows PC to chosen windows the way ADR-038 locks the Mac, with what docs/guest-lock-research.md §4 proposes (a barrier, a low-level keyboard hook, a foreground watchdog, Windows Hello, `LockWorkStation` when Focal dies), and no administrator rights?

**Answer: yes, as the same kind of deterrent.** Touchpad swipes can't be stopped, but they are answered: another desktop shows blurred for about a second, Task View flashes for 0.4 s. The blur works best as Focal's own does on Windows: under the locked window, not above everything with a hole. Run on 2026-12-12 on Windows 11 26H2 (build 26300), one 2560×1600 display with a precision touchpad, release build, no administrator rights. One automated test (the keys), the rest by hand: the log of each run, and what the person running it reported seeing. Each finding says which.

| Question | Answer |
|---|---|
| Q1 Barrier | **Yes.** One blur window per display kept directly under the locked window, as Focal's blur sits under the window in front (no hole), and a clear click catcher over the taskbar. Every click outside the locked window was caught; windows in front stay whole and sharp. |
| Q2 Keyboard filter | **Yes, except Ctrl+Alt+Del** (as expected). 19 shortcuts held in the automated test, and by hand. Touchpad swipes are not keys and get through (finding 5). |
| Q3 Unlock | **Yes, with Windows Hello.** Its prompt shows above the barrier. Fingerprint and PIN work. Face didn't, for reasons not found. |
| Q4 Watchdog | **Partly.** Windows that come forward are seen at once. Elevated ones (Task Manager) can't be minimised or pushed down; they stay under the blur unless set Always on top. Another desktop can be left only after Windows finishes its animation (0.7–1 s). |
| Q5 Sign-in signal | **Yes.** `WTS_SESSION_UNLOCK` after Win+L or the fail-closed lock ends the lock. |
| Q6 Fail closed | **Yes.** A helper started under Explorer, watched both ways: killing either process locked the PC within 1–4 ms. |

## How it works
One binary, one mode per question (`src/main.rs` lists them). Nothing needs administrator rights. Every mode ends by itself after a set time, so a barrier can't strand the PC.

- **`lock [seconds]`** waits `GL_DELAY` seconds, then locks to the window in front:
  - **The barrier** (`GL_SHAPE=below`, the default): per display, a window over the whole display with the host backdrop (the blur Focal's Windows overlay uses, S6) and a dark tint, **not topmost, ordered directly under the locked window** (and each further display's under the one before). Every 15 ms, and on each change of the front window, one `GetWindow(GW_HWNDPREV)` checks it is still there; if not, one `SetWindowPos` puts it back. A second, clear window (alpha 1, so it is hit-tested), topmost, covers the rest of the display, that is the taskbar. Both answer `WM_NCHITTEST` with `HTCLIENT` and `WM_MOUSEACTIVATE` with `MA_NOACTIVATE`.
  - The two earlier shapes are kept for comparison: `GL_SHAPE=region`, the blur topmost with the hole cut out by a window region and moved every 15 ms; `GL_SHAPE=tiles`, four topmost blurred windows around the hole. If the locked window is elevated, the blur can't go under it and the lock falls back to `region`.
  - **Every 100 ms** it puts the barrier back on top if something is above it, and checks that the locked window is on the current virtual desktop (`IVirtualDesktopManager`).
  - **The filter:** a `WH_KEYBOARD_LL` hook on its own thread, dropping what `focal_core::lock::windows_drops` lists. It only looks at a key when Ctrl, Alt or Win is held. The Windows key is either dropped or masked (`GL_WIN=mask`: let through, and on its release a key that does nothing, 0xE8, is sent first so Start doesn't open).
  - **The watchdog:** `SetWinEventHook(EVENT_SYSTEM_FOREGROUND)`. Another app's window coming forward is minimised and the locked window asked forward. The desktop or the desktop-switch screen coming forward sends the locked window forward; Task View coming forward is sent Esc.
  - **Unlocking:** a caught click asks Windows Hello (`UserConsentVerifier` via `IUserConsentVerifierInterop::RequestVerificationForWindowAsync`) for an invisible 1×1 owner window at the centre of the click's display. `WTS_SESSION_UNLOCK` ends the lock too.
  - **The helper** (`GL_FAILCLOSED=lock`, the default) is described in finding 9.
- **`keys`** injects 19 shortcuts with `SendInput`: once with no filter (the control), then with the filter dropping the Windows key, then masking it. A leak is a change of the front window, a new visible window, or another desktop.
- **`hello`** asks Hello for an ordinary window, with no lock.
- **`failclosed dry|lock [--clean]`** starts the helper, then kills itself after 3 s or ends cleanly.
- **`layers`** lists the visible windows front to back.

## Findings

### 1. The blur belongs under the locked window, not above everything with a hole ✅ (Q1)
Three shapes were run, each fixing what the one before showed by eye:

| Shape | Runs | Seen |
|---|---|---|
| `tiles`: four topmost blurred windows around the hole | A, A2, A3 | Lines where the tiles met, moving with a dragged window: each window blurs its own backdrop, so the edges don't match. |
| `region`: one topmost blurred window per display, the hole cut by `SetWindowRgn` | A5 to B5 | No lines. But a window in front of the locked one (Task Manager) showed only inside the hole: dragged across, it seemed to sink into the blur at one edge and come out at another, and below the blur over the taskbar. The hole is redrawn every 15 ms while the window moves. |
| **`below`**: one blur window per display, **not topmost, directly under the locked window**, no hole | C1 | "Smooth and sharp, no hole effect anymore, no flicker." Task Manager, dragged over the locked window, the blur and the taskbar, was whole and sharp throughout. |

`below` is how Focal's own Windows blur works (S5, S6: kept directly under the window in front), so the lock looks like Focal unlocked: a window above the locked one is whole and sharp, a window below is wholly blurred, never cut. It also does less work: a dragged or resized locked window needs nothing from the lock (DWM composes it over the blur), where `region` built and set a new region every 15 ms. In C1 the blur had to be put back under the locked window **12 times** in 109 s, each one `SetWindowPos` call; the rest of the time the check is one `GetWindow`.

Clicks: the blur and the taskbar catcher took every click outside the locked window in every shape; with `below`, a window above the locked one takes its own clicks, as it would unlocked. An app's window that comes forward is minimised by the watchdog at once (finding 7), so what can stay above is what Windows won't let Focal move: elevated windows (finding 6), the shell's, Hello's prompt.

### 2. The taskbar's window is taller than the taskbar ✅ (Q1)
`Shell_TrayWnd` reaches above the bar that shows. Cutting the hole at the taskbar's window cut the bottom off a maximised window. The display's work area (`rcWork`) gives the right edge.

The taskbar is now **clear but locked**, the owner's call: a clear window (alpha 1) over it takes its clicks, and each click asks for the owner. Run A7: two clicks on the taskbar each opened Hello. Blurring the taskbar made a maximised window look cut off at the bottom (by eye).

The taskbar comes above the barrier now and then (run A5, during swipes); putting the barrier back on top works.

### 3. Windows Hello shows above the barrier ✅, and needs focus for biometrics ⚠️ (Q3)
- **The prompt** is `CredentialUIBroker.exe`'s "Credential Dialog Xaml Host": a topmost window over the whole work area, above the barrier. It is the front window while it is up. A watchdog must leave it alone.
- **It centres on its owner.** With the clicked window as the owner, it showed where the click was (by eye). An invisible 1×1 owner at the centre of the display fixed that.
- **Biometrics need the prompt to have focus.** With a never-activated owner, the fingerprint never worked and the PIN did (run A2, by eye). With an owner that can be activated and is brought forward first (`SetForegroundWindow` works: the click was input to our process), the fingerprint verified in 2.5–3.5 s (runs A7, B4, A9).
- **Face didn't work under the lock.** The camera light came on, the prompt then offered the password. Not found: whether face works at Windows sign-in on this PC. A plain `hello` prompt with no lock verified in 5.2 s, which method wasn't noted.
- **Cancel** answers `Canceled`. Asking the locked window forward afterwards works (we are in front at that moment).
- Without Hello set up there is no prompt at all. The fallback is Win+L.

### 4. The keyboard filter stops every shortcut tried, except Ctrl+Alt+Del ✅ (Q2)
`keys` (automated): with no filter, Win opened `SearchHost`, so injected keys reach the shell. With the filter, all 19 shortcuts held, dropping and masking the Windows key alike: Win, Win+Tab, Win+D, Win+R, Win+S, Win+A, Win+N, Win+X, Win+V, Win+E, Win+I, Win+Shift+S, Win+G, Win+Period, Win+Ctrl+Right, Alt+Tab, Alt+Esc, Ctrl+Esc, Ctrl+Shift+Esc. Slowest hook call: 2.6 ms.

By hand (runs A2, A5, A9, B4): Alt+Tab, Win+D, Win+Tab, Win+Ctrl+Right, Ctrl+Shift+Esc and Ctrl+Alt+Tab were dropped. (The research doc expected Ctrl+Alt+Tab to get through; the hook saw and dropped it, though whether Windows still acted wasn't checked.) The Windows key alone was masked and Start didn't open. Slowest hook call by hand: 3.7 ms.

Ctrl+Alt+Del passes: the hook sees it, Windows acts on it anyway.

**Masking is the better choice for the Windows key:** it lets Win+L through (it locks the PC, which ends the lock: the fallback). Win+L itself wasn't pressed in these runs.

### 5. Touchpad swipes get through, but are blurred or closed at once ⚠️ (Q2, Q4)
Gestures aren't keys, so the filter never sees them. The watchdog answers them instead.

**Four fingers sideways** goes to the next desktop.
- **It is blurred there.** The blur and the taskbar catcher are tool windows, which Windows shows on every desktop. With nothing of the locked window there to sit under, the blur goes on top of the ordinary windows, so everything is blurred and a click asks for the owner. By eye: run A7 (`region`) and C4 (`below`).
- **Then the locked window's desktop comes back by itself.** The watchdog asks the locked window forward, which makes Windows switch back to its desktop.
  - From the background, `SetForegroundWindow` returned true and nothing happened, 15 times (A7). Sending a key that does nothing (0xE8) first makes Windows allow it.
  - Windows switches back only once its slide has finished. Time on the other desktop for one swipe: 0.7 and 1.0 s (A9), 1.3 s (C3), 1.1 and 0.9 s (C4). Several swipes in a row keep the person away longer (4.1 s in C2): each new slide must finish first.
- With `below`, the blur on the other desktop must be ordered against the windows that show there, not against hidden windows from other desktops. C2 compared with the raw `GW_HWNDPREV`, found a cloaked window each time, and moved the blur 523 times; skipping hidden and cloaked windows brought that to 1 (C3, C4).

**Three or four fingers up** opens Task View (the shell's `XamlExplorerHostIslandWindow`, over the whole work area), above the blur, with every open window as a thumbnail.
- Picking a window in it (VS Code, C2) brought that app forward, and the watchdog minimised it at once: the person was back on the locked window (by eye).
- Asking the locked window forward doesn't close it: the shell refused, both times (C3). It stayed until the person closed it (4.6 and 2.3 s).
- **Sending Esc closes it**, as a person would. Task View is told apart from Start, search and the notification centre (the same window class) by its size: at least 90% of its display's work area. In C4 it closed **about 0.4 s** after it opened, four times out of four: 0.1 s to notice it, the rest Windows' own closing animation. By eye: "just a flash".

What is left: a flash of Task View (0.4 s), and about a second on another desktop, blurred. Turning the touchpad gestures off for the length of the lock (under `HKCU\Software\Microsoft\Windows\CurrentVersion\PrecisionTouchPad`) would stop both, but it changes the person's settings, a crash would leave them off, and it wasn't tried. The Mac states Mission Control in Basic as a known limit; this is milder.

### 6. Task Manager: reachable, and it can end Focal ⚠️ (Q4)
Ctrl+Alt+Del then Task Manager works (runs B to B5). Task Manager is elevated:
- the watchdog can't minimise it, and can't bring the locked window forward over it from the background (both refused);
- with the `region` shape it opened under the blur and was usable only through the hole (B4: its End task confirmation opened under the blur);
- with the `below` shape it is whole and sharp while it is in front, and goes wholly under the blur when the locked window comes forward (as it would unlocked); C1 had it set Always on top, so this second half wasn't seen;
- with **Options › Always on top** it is above everything, the blur included, and so are its dialogs. Nothing gets above an elevated window: C1 tried to put the taskbar catcher back on top **685 times**, in vain. The spike now doesn't try when only elevated windows are above (not run since).

Ending Focal from it locks the PC (finding 9).

### 7. The watchdog ✅, with the shell to tell apart (Q4)
- Windows the watchdog must leave alone, all seen in runs: Hello's prompt; `tposd.exe`'s 1×1 topmost window (counted as "above the barrier" 2,741 times in run A, until windows under 8 px were ignored); an `explorer.exe` `XamlExplorerHostIslandWindow` 2559×540 at the top of the screen, above the barrier in most runs, not identified; the lock screen.
- **While Windows is locked, stand back.** Run B2 minimised the lock screen's `LockScreenControllerProxyWindow` as an intruder. From B3 on, nothing is touched between `WTS_SESSION_LOCK` and `WTS_SESSION_UNLOCK`.

### 8. Signing back in ends the lock ✅ (Q5)
`WTSRegisterSessionNotification`: in B2, B3 and B5 the lock ended when `WTS_SESSION_UNLOCK` arrived as the person signed back in (3–4 s after the PC locked). Win+L by hand wasn't tried, but the fail-closed lock takes the same path.

### 9. Failing closed: the helper must not be Focal's child ✅ (Q6)
- **A plain child dies with Focal.** Run B: ending Focal in Task Manager's Processes tab ended the helper too (End task there ends a process and the ones it started), and the PC didn't lock.
- **Started under Explorer it survives.** `CreateProcessW` with `PROC_THREAD_ATTRIBUTE_PARENT_PROCESS` set to Explorer (found from `GetShellWindow`, opened with `PROCESS_CREATE_PROCESS`, no rights needed). It inherits Explorer's handles, so it can't write to Focal's console: it logs to its own file.
- **Each watches the other.** The helper waits on Focal's process handle and a named event (`Local\FocalS12Clean-<pid>`, set on a clean end). Focal waits on the helper's process handle. Either dying without the event set calls `LockWorkStation()`.

| Run | Ended | Result |
|---|---|---|
| `failclosed dry` | Focal killed itself | the helper noticed in 3–4 ms |
| B (helper as a child) | Focal, Processes tab | **the PC didn't lock** |
| B2, B3 | the helper, Processes tab | Focal noticed, PC locked within 1 ms |
| B5 | Focal, Processes tab (Task Manager Always on top) | the helper noticed, PC locked within 1 ms |

- **Give the helper its own name.** In B2 and B3 two identical entries showed, and the person meaning to end the lock ended the helper both times (by eye). With the helper as `s12-guard.exe` the right one was ended (B5). Either way the PC locks; the name matters for the person, not the lock.
- Killing both at the same moment (`taskkill /f` naming both, say) wasn't tried. One after the other by hand can't work: the second notices the first within milliseconds. Both at once would end the lock without locking the PC, as on the Mac.

## Spike flaws found and fixed
- `hello` ended itself after 0.1 s: it took any `WM_TIMER` (Hello's own) for its 2-minute time-out.
- The lock process outlived its lock until killed (A5): dropping the compositor after its dispatcher queue hung. It now exits at once.
- The exe of a process that had exited stayed locked on disk (run A2), so builds go to a second target folder and each run uses a copy of the exe.

## Not tried
- Win+L by hand, and Ctrl+Alt+Del's Lock, Switch user and Sign out (they all lead to the sign-in screen, so they should end the lock the same way).
- `GL_FULLSCREEN` (`ITaskbarList2::MarkFullscreenWindow`): the taskbar catcher made it unnecessary.
- Two displays, displays changing during a lock, a locked window going full screen, minimised or closing.
- With the `below` shape: an elevated locked window (the fallback to `region`). Swipes (C2 to C4), Hello's prompt (C1) and Task Manager dropping under the blur once Always on top is off (C2, by eye) were run.
- The locked app's own shortcuts (new window, Ctrl+N in a browser), and a focused elevated window (the hook sees nothing then).
- Clicking on the other desktop before the switch back.
- Notifications, the notification centre and quick settings opened with the mouse (the taskbar catcher takes those clicks).
- Battery saver, sleep, and a standard (non-administrator) account.

## What it means for the Windows feature
- **The same layers as the Mac work**, with no rights: the blur (one host-backdrop window per display, kept directly under the locked window, with no hole; a clear catcher over the taskbar), the hook (Windows key masked), the watchdog, Hello, `WTS_SESSION_UNLOCK`, and `LockWorkStation` from a helper started under Explorer.
- **The blur can be Focal's own overlay**, in the same place in the order it already keeps (under the window in front, here the locked one), with the same rules (place again after a front change, leave the shell alone, fall back when the window is elevated). The lock adds the taskbar catcher, the watchdog and the click-to-unlock.
- **Windows is weaker than the Mac in two places:** Ctrl+Alt+Del to Task Manager (it can end Focal, which locks the PC), and touchpad swipes (another desktop, blurred, for about a second; Task View for a 0.4 s flash). Both are known limits to state. Turning the gestures off during a lock is the one way left to stop swipes entirely; it would change the person's settings, so it is for the owner to decide.
- **Hello must have focus** for fingerprint (and presumably face): the prompt's owner is activated first.
- **No Hello, no unlock but Win+L.** The card should say so where Hello isn't set up.

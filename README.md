<p align="center">
  <img src="assets/icon/variants/1-iris.png" width="128" alt="Focal icon: a painted iris, sharp in a blurred world">
</p>

# Focal

Blur everything but the window in use, on your Mac or Windows PC. ("Focal" is a working name.)

**[Download Focal for Mac](https://github.com/ellaboevans/focal/releases/latest/download/Focal.dmg)** (macOS 14 or later, Apple silicon and Intel). Open Focal.dmg and drag Focal into Applications. It's signed and notarized, so it opens without a warning. To build it yourself instead, see [Run it on your Mac](#run-it-on-your-mac).

**[Download Focal for Windows](https://github.com/ellaboevans/focal/releases/latest/download/Focal-Setup.exe)** (beta, Windows 11 version 22H2 or later). Run Focal-Setup.exe: it installs for your account, with no administrator rights. The beta isn't code-signed yet, so your browser and Windows SmartScreen may warn you first: in SmartScreen's blue box, choose **More info**, then **Run anyway**. [The install guide](https://tryfocal.elabo.me/windows) shows each step with pictures. See [Windows](#windows) for how it differs from the Mac version.

![Focal: the glass quick panel under the menu-bar iris, with System Settings sharp in front and everything behind it under a graduated blur with film grain, deepening towards the bottom](assets/screenshot.png)

## What it does

- **Keeps your window sharp:** everything behind the window you're using is blurred, tinted or turned monochrome. Each display keeps its own front window sharp.
- **Graduated blur:** blur only part of the screen, deepest at one edge and fading out as far as you choose. The blur radius itself changes across the screen, with no double image.
- **A look for dark mode (optional):** give dark mode its own blur, tint and texture; Focal switches with the system appearance. Changes you make apply to the look in use.
- **Textures:** film grain, frosted glass, or mist (fogged glass with condensation droplets).
- **Smooth:** the blur fades in and out, and crossfades when you switch windows. Or have it sweep on and off from the pointer, as a soft circle that grows across every display (More settings › Turning on and off, or `focal reveal cursor`). With Reduce Motion on, it always fades.
- **Corner Peek (optional):** push the pointer into a screen corner you choose to see behind the blur; it comes back when you move away. The panel warns if macOS already has a Hot Corner there.
- **Shake to toggle:** shake the pointer to turn the blur on or off. Hold Shift and shake to peek behind it for two seconds, or for as long as you hold Shift.
- **App-wide focus (optional):** keep every window of the app you're using sharp, not just its front one. Other apps' windows on top of them stay blurred.
- **Click the desktop to see it:** a click on bare desktop clears the blur until you pick a window again. (Finder is ignored by default, which already leaves the desktop clear; remove it in More settings to keep Finder's windows focused too.)
- **Guest Lock:** hand your computer to someone for a film or a game and lock it to the windows you choose. Everything else stays under Focal's blur and can't be clicked, until you unlock with Touch ID or your password (Windows Hello on Windows). A privacy lock for guests you trust, not a security boundary.
- **Hides while you drag a file:** the blur fades out as soon as a drag with files starts (from Finder, Mail, Photos…), so you can see where to drop it, and comes back when you let go.
- **Stays out of the way:** it never takes focus and needs no permissions (Guest Lock's optional Strict mode asks for Accessibility). Ignored apps (Finder by default) turn the blur off while they're in front.
- **Scriptable:** a `focal://` URL scheme and a `focal` command that reports the state as JSON, for Raycast, Shortcuts, Keyboard Maestro or the shell.
- **Accessible:** VoiceOver reads every control. Focal follows Reduce Motion, and switches to a tint when Reduce Transparency is on.

## The icon

Every concept is "something sharp in a blurred world", drawn by `assets/icon/make_icons.py` (procedural, no source images). The iris is the app icon. Its simplified form is the menu-bar glyph (on, off, paused) and the Settings logo. The other concepts are kept in `assets/icon/variants/` (see `sheet.png`).

## Run it on your Mac

You need macOS 14 or later and Rust 1.95 or later (`rustup`), plus the Xcode Command Line Tools (`xcode-select --install`). The build scripts check for both: if either is missing or Rust is too old, they offer to install or update it (`--yes` to agree without being asked, for example in CI).

    git clone https://github.com/ellaboevans/focal.git && cd focal
    ./scripts/install-app.sh      # build, sign and copy Focal.app to /Applications (restarts it if running)
    open /Applications/Focal.app

Or, without installing: `./scripts/build-app.sh && open build/Focal.app`. For a build in the terminal, run `cargo run --release` (`FOCAL_LOG=debug` for detail).

Focal never takes focus and needs no permissions. It has no Dock icon; use the **iris in the menu bar**. Click it for the quick panel: glass tiles to turn the blur on or off, ignore the app in front, set the blur, tint and texture, and switch shake, monochrome and the gradient. The Pinned and Groups tiles show how many of each you have and open them in More settings. Changes apply as you make them; Escape or a click elsewhere closes it, and your app keeps focus throughout. Right-click (or Control-click) for the menu.

| Shortcut | Action |
|---|---|
| ⌃⌥⌘F | Turn the blur on or off |
| ⌃⌥⌘E | Ignore the app in front (or stop ignoring it) |
| ⌃⌥⌘, | Open Settings |
| ⌃⌥⌘P | Pin the window in front so it stays sharp (or unpin it) |

- **Settings:** More settings… in the panel (or ⌃⌥⌘,, or Settings… in the menu) shows every option in the same glass: look and tint colour, gradient, texture, displays, gestures, general, ignored apps (add any running app), app groups, shortcuts (click one and type the new keys; Delete clears, Escape cancels), and the settings file and log. Everything is saved to `~/Library/Application Support/Focal/settings.toml`, which you can still edit by hand (comments are kept); saved changes apply within a second.
- **Side by side:** to keep two windows sharp at once, put their apps in an **app group** (More settings › App groups): while one of them is in front, the others' front windows stay sharp too. Or **pin** one window (⌃⌥⌘P, or Pin This Window in the menu): it stays sharp whatever app you use, until you unpin it or quit Focal. More settings › Pinned windows lists them, each with Unpin, and **Pin a window…** picks any window on screen to pin.
- **Guest Lock:** press ⌃⌥⌘L (or **Lock to This Window** in the menu) to lock the Mac to the window in front and your pinned windows. To choose the windows, click **Guest Lock** in the panel: **Add a window…** for each window a guest may use, then **Lock Now**. Everything else stays under your blur, and the Dock is dimmed and locked. Clicking anywhere but the locked windows, or swiping to another desktop, asks for Touch ID or your password; Cancel goes straight back to the locked windows. Another app that comes forward (from the keyboard or the menu bar) is sent away at once and asks the same; unlock, and you land in that app. The menu bar and Control Center still work. Click Focal's icon in the menu bar, or press ⌃⌥⌘L again, to unlock; Focal never sees your password or fingerprint. You can also lock the Mac (⌃⌘Q) and sign back in. In the same card:
  - **Strict** also blocks the keyboard shortcuts that switch apps, open Mission Control or Spotlight, or open something new in the locked app, and the trackpad swipes for them. It needs Accessibility, which macOS asks for the first time; it's the only thing in Focal that does. When you run Focal from a terminal, macOS asks for the terminal instead; the card says which. A focused password field turns it off.
  - **Time limit:** when it runs out, the chosen windows are blurred too, until you unlock.
  - **Browsers:** in your own browser window a guest can open a new tab and reach every site you're signed in to. For Chrome, Edge and Brave, **Open a Guest Window** opens one with none of your accounts, and it takes the browser's place in the card.

  While locked, the URL scheme, the command line and paired phones can only read the state, and changes to the settings file wait. If Focal stops during a lock, the Mac goes to its lock screen. Guest Lock can't stop someone holding the power button, starting from another disk or coming in over SSH; for that, use a separate user account. Why and how: [ADR-038](docs/adr/ADR-038-guest-lock.md).
- **Apps behind the blur:** a small glass strip on the blur shows each app with a window behind it. It is on by default; turn it off with **List the apps behind the blur** (More settings › Displays) or `focal app-strip off`. Click one to bring that app forward. It lists apps rather than window previews because previews need Screen Recording access, and Focal asks for no permissions. The strip sits above or below the window in use and is left out when that window leaves no room.
- **Updates:** from version 1.5.0, Focal checks once a day for a new version, on the Mac and on Windows. When there is one, its menu-bar or tray icon gets a dot and the menu offers **Update to Focal x.y.z…**, which shows what's new and installs it with one click. Nothing installs on its own. The check fetches one small file from tryfocal.elabo.me and sends nothing about you; turn it off in Settings › General, or with `focal auto-updates off`. **Check for Updates…** checks straight away. In versions up to 1.4.0, **Check for Updates…** opens [the changelog](https://tryfocal.elabo.me/changelog) in your browser with your version, and the page says whether a newer one is out.
- **Log:** `~/Library/Logs/Focal/focal.log`.

### Automation

`install-app.sh` links the `focal` command into `~/.local/bin` if that folder is on your PATH; otherwise it prints the `ln` command to run. The command sends to the running Focal:

    focal status                  # the state, as JSON
    focal get effect.blur         # one value from it
    focal toggle                  # or on, off
    focal blur 40                 # blur strength, 0 to 100
    focal tint color red          # accent, a preset, or hex: ff8800
    focal texture frost 60        # none, grain, frost or mist, with a strength
    focal mode deep               # ambient (gradient) or deep (everywhere)
    focal peek 3                  # see behind the blur for 3 seconds
    focal app-wide on             # every window of the app in use stays sharp
    focal app-strip on            # list the apps behind the blur in a strip on it
    focal pin                     # keep the window in front sharp (unpin, pin toggle, unpin all)
    focal lock                    # Guest Lock to the window in front and the pinned windows
    focal check-updates           # look for a new version now (auto-updates off: no daily check)
    focal help                    # everything else

The same commands work as URLs, with `/` between words: `open focal://blur/40`, `open focal://tint/color/red`. A URL starts Focal if it isn't running. The paths match Monocle's, so launcher commands made for it work after you change the scheme.

### From your phone (beta)

Turn on **Control from your phone** in More settings › Phone (or `focal phone on`), choose **Pair a phone…**, and scan the code with your phone's camera. Check that both screens show the same four digits, then click **Allow**. If the page doesn't open (some browsers, such as Chrome on Android, can't find `.local` names), choose **Use Address** for a code that opens the computer's IP address instead.

The page that opens is a small app with everything the panel has, in four tabs, with the power button and the app in front (Pin and Ignore) always at the bottom:

- **Focus:** the blur's strength and state, Peek, the quick switches (monochrome, gradient, shake), and ways into texture, tint, pinned windows, app groups and **Guest Lock**.
- **Guest Lock** (Mac): choose the windows a guest can use, open a Guest window of Chrome, Edge or Brave, pick Basic or Strict and a time limit, and **Lock Now**. Your phone can lock your Mac but never unlock it: only you, at the Mac, can. While a lock is on, the phone shows that and waits.
- **Look:** a live picture of the blur, tint colour, monochrome, opacity, fade, blur-free, the dark-mode look, the gradient and the texture, each with Reset.
- **Apps:** what stays sharp, ignored apps, app groups and pinned windows (pin any window on screen).
- **Settings:** gestures, general, shortcuts, updates (**Check for Updates** checks from your phone; installing happens on the Mac), and **Add Focal to your Home Screen**, which gives it its own icon and a full-screen view.

Pair once. After that, opening Focal anywhere else on the phone (Safari from the camera's preview, the Home Screen icon) pairs itself with nothing to scan, as long as Focal was open on that phone in the last 10 minutes. It stays paired until you unpair the phone. If a new place shows the pairing steps, open Focal where it's working, come back and tap **Try again**.

It's dark, follows your phone's text size, and works with VoiceOver. It's off until you turn it on. Phone and Mac talk directly over your network, encrypted; nothing goes through the internet, and the phone needs to be on the same Wi-Fi. While it's on, Focal listens on port 7419 and answers only phones you allowed. A phone can't quit Focal or turn the remote off. Remove a phone in the same card on the Mac, or with **Forget this Mac** on the phone. How it works and why: [ADR-037](docs/adr/ADR-037-phone-remote-on-the-local-network.md).

**On Windows**, it's in Settings › Phone. The first time, click **Allow through firewall…** and approve Windows' administrator prompt: it adds one rule that lets phones reach Focal on its port, on private networks only. If Windows calls your home Wi-Fi a public network, the page links to network settings so you can make it private.

## Windows

Focal for Windows 11 (version 22H2 or later) is a beta. It has the same blur strength, tint, monochrome, gradient, textures and dark-mode look as the Mac version. It also has the same gestures (shake, Shift-shake, Corner Peek, the sweep from the pointer, clicking the desktop) and hides the blur while you drag. App-wide focus, app groups, pinned windows, ignored apps, the `focal` command and `focal://` links all work too.

How it differs from the Mac version:

- **Where it lives:** Focal's icon is in the taskbar's notification area (you may need to drag it out of the overflow ^). Click it to turn the blur on or off, or right-click it for the menu.
- **Settings** open in a window (Settings… in the menu, or the shortcut below) instead of the glass panel. They're saved to `%APPDATA%\Focal\settings.toml`, which you can edit by hand like the Mac's. The log is `%LOCALAPPDATA%\Focal\focal.log`.
- **File Explorer** is ignored by default, like Finder on the Mac.
- **Hiding while dragging** works for any drag that shows an image, not only files.
- Windows' own taskbar, Start, Alt-Tab and always-on-top windows stay above the blur.
- **Apps behind the blur** (Settings › Displays, on by default) works as on the Mac. A click raises that app's front window behind the blur, not all of its windows.
- **Guest Lock** locks the PC to the window in front and your pinned windows: press Ctrl+Alt+Shift+L, or choose **Lock to This Window** in the tray menu. The blur sits under the locked window, so it stays whole and sharp; everything else, the taskbar included, can't be clicked. A click elsewhere, an app that comes forward (it's minimised), or a swipe to another desktop asks for Windows Hello, and Cancel goes back. To unlock, press Ctrl+Alt+Shift+L again and confirm with Windows Hello; Win+L and signing back in also ends it. Focal won't lock until Windows Hello (a PIN, fingerprint or face) is set up, or when the window in front runs as administrator. Settings › Guest Lock has:
  - **Strict**, which also blocks Alt+Tab, the Windows key and its shortcuts, Ctrl+Shift+Esc, Alt+F4 and the app's new-window and close shortcuts. It needs no permission on Windows. Ctrl+Alt+Del still works, as Windows requires.
  - **Time limit:** when it runs out, the locked window is blurred too, until you unlock.

  If Focal is ended during a lock, its small helper, **Focal Guest Lock guard** in Task Manager, locks the PC; ending the helper does the same. One gap the Mac doesn't have: a four-finger swipe shows another desktop, or Task View, for about a second before Focal brings the lock back. Choosing several windows, a Guest window for browsers and locking from your phone are Mac-only for now.

| Shortcut | Action |
|---|---|
| Ctrl+Alt+Shift+F | Turn the blur on or off |
| Ctrl+Alt+Shift+E | Ignore the app in front (or stop ignoring it) |
| Ctrl+Alt+Shift+, | Open Settings |
| Ctrl+Alt+Shift+P | Pin the window in front so it stays sharp (or unpin it) |
| Ctrl+Alt+Shift+L | Guest Lock to the window in front (or unlock, with Windows Hello) |

The installer puts the `focal` command on your PATH, so the [automation](#automation) commands work in a new terminal. For links, run `start focal://blur/40` in a terminal, or type `focal://blur/40` in Win+R. To uninstall, use Settings › Apps › Installed apps. That removes Focal, the command and the links, and keeps your settings.

### Build it on Windows

You need Rust 1.95 or later with the `x86_64-pc-windows-msvc` toolchain ([rustup](https://rustup.rs)), and Visual Studio Build Tools with the C++ workload and the Windows SDK. Run these on Windows itself, not inside WSL:

    git clone https://github.com/ellaboevans/focal.git
    cd focal
    cargo run --release

The first build takes a while, mostly for the settings window's UI toolkit. To build the installer as well, see [docs/releasing.md](docs/releasing.md#windows).

## Project

- Contributions are welcome: see the [contributing guide](CONTRIBUTING.md) for
  setup, the fork and pull request flow, and project conventions.
- License: [MIT](LICENSE).
- Research, architecture and the plan: [docs/](docs/README.md)
- Decisions: [docs/adr/](docs/adr/README.md)
- Releases: [docs/releasing.md](docs/releasing.md) explains how `scripts/release.sh` builds the signed, notarized Focal.dmg, and how `scripts/release-windows.ps1` builds Focal-Setup.exe
- Phase 0 prototypes: [spikes/](spikes/README.md)
- Code: `crates/core` (platform-neutral: settings, engine, planner), `crates/macos` (the macOS adapter, including the glass panel), `crates/windows` (the Windows adapter, including the settings window), `src/` (the `focal` binary, which is also the command line on macOS; on Windows it's `focal-cli`)

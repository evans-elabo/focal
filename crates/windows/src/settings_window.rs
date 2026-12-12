//! The settings window (docs/windows-port-findings.md §7, option 2): every
//! option, in Slint's Fluent style, in a process of its own
//! (`focal.exe --settings`), so the always-running Focal stays small and a
//! problem here can never leave a stuck overlay (ADR-033 option b).
//!
//! It edits `settings.toml`, the source of truth (ADR-017); the running
//! Focal applies each change from its file watcher. Changes made elsewhere
//! (a text editor, a command) show up here the same way. The pages follow
//! the macOS "More settings" page, card by card.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use focal_core::color::{PRESETS, parse_tint};
use focal_core::hotkey::parse_hotkey;
use focal_core::settings::{self, ClickAction, DisplayMode, Edge, Reveal, ScreenCorner, Settings, SettingsFile, Texture};
use slint::platform::Key;
use slint::{Model, ModelRc, SharedString, VecModel};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, FindWindowW, GetWindowThreadProcessId, IsIconic, PostMessageW, SW_RESTORE, SW_SHOWNORMAL, SetForegroundWindow,
    ShowWindow,
};
use windows::core::{HSTRING, w};

use crate::env::Preferences;
use crate::windowlist;

mod phone;

slint::slint! {
    #[edition = "1.19"]
    import { Slider, Switch, ComboBox, Button, LineEdit, ScrollView, Palette } from "std-widgets.slint";

    // An app group as the window shows it.
    export struct GroupView {
        name: string,
        // What to call it: its name, or its apps.
        title: string,
        apps: [string],
        open: bool,
        // "Add an app…", then the running apps not in it.
        choices: [string],
    }

    // A paired phone as the Phone page lists it.
    export struct PhoneDevice {
        name: string,
        // When it was last used, as words.
        used: string,
    }

    // One setting: its name (and a line about it) on the left, its
    // control on the right. `ready: false` greys out what Windows can't
    // do yet.
    component Row inherits HorizontalLayout {
        in property <string> title;
        in property <string> detail;
        in property <bool> ready: true;
        spacing: 16px;
        padding-top: 6px;
        padding-bottom: 6px;
        VerticalLayout {
            alignment: center;
            horizontal-stretch: 1;
            spacing: 2px;
            Text {
                text: root.title;
                font-size: 14px;
                opacity: root.ready ? 1 : 0.45;
                wrap: word-wrap;
                accessible-role: none;
            }
            if root.detail != "": Text {
                text: root.detail;
                font-size: 12px;
                opacity: root.ready ? 0.7 : 0.4;
                wrap: word-wrap;
                accessible-role: none;
            }
        }
        @children
    }

    component SwitchRow inherits Row {
        in-out property <bool> checked;
        callback edited();
        Switch {
            checked <=> root.checked;
            enabled: root.ready;
            accessible-label: root.title;
            toggled => { root.edited(); }
        }
    }

    component SliderRow inherits Row {
        in-out property <float> value;
        in property <float> minimum: 0;
        in property <float> maximum: 100;
        // "%", "s" (from milliseconds) or "" (a plain number).
        in property <string> unit: "%";
        callback edited();
        Slider {
            width: 220px;
            minimum: root.minimum;
            maximum: root.maximum;
            step: 1;
            value <=> root.value;
            enabled: root.ready;
            accessible-label: root.title;
            changed => { root.edited(); }
        }
        Text {
            min-width: 52px;
            vertical-alignment: center;
            horizontal-alignment: right;
            opacity: root.ready ? 1 : 0.45;
            text: root.unit == "s" ? (Math.round(root.value / 10) / 100) + " s"
                : root.unit == "%" ? Math.round(root.value) + "%"
                : Math.round(root.value);
        }
    }

    component ChoiceRow inherits Row {
        in property <[string]> choices;
        in-out property <int> index;
        callback edited();
        ComboBox {
            width: 220px;
            model: root.choices;
            current-index <=> root.index;
            enabled: root.ready;
            accessible-label: root.title;
            selected => { root.edited(); }
        }
    }

    // A group of rows under a heading, with an optional Reset button that
    // asks once more before it resets.
    component Card inherits Rectangle {
        in property <string> title;
        in property <string> note;
        in property <bool> resettable;
        in property <bool> confirming;
        callback reset();
        background: Palette.alternate-background;
        border-radius: 8px;
        border-width: 1px;
        border-color: Palette.border;
        VerticalLayout {
            padding: 16px;
            padding-top: 12px;
            spacing: 2px;
            HorizontalLayout {
                spacing: 8px;
                Text {
                    text: root.title;
                    font-size: 12px;
                    font-weight: 600;
                    opacity: 0.75;
                    vertical-alignment: center;
                    horizontal-stretch: 1;
                }
                if root.resettable: Button {
                    text: root.confirming ? "Reset?" : "Reset";
                    accessible-label: root.confirming ? "Press again to reset " + root.title : "Reset " + root.title;
                    clicked => { root.reset(); }
                }
            }
            if root.note != "": Text {
                text: root.note;
                font-size: 12px;
                color: Palette.accent-background;
                wrap: word-wrap;
            }
            @children
        }
    }

    component Page inherits Rectangle {
        in property <string> heading;
        sv := ScrollView {
            content-width: self.visible-width;
            content-height: body.preferred-height;
            body := VerticalLayout {
                width: sv.visible-width;
                padding: 28px;
                padding-top: 20px;
                spacing: 16px;
                alignment: start;
                Text { text: root.heading; font-size: 26px; font-weight: 600; accessible-role: none; }
                @children
            }
        }
    }

    component ShortcutRow inherits Row {
        in property <string> shortcut;
        in property <bool> recording;
        callback record();
        callback clear();
        Button {
            min-width: 200px;
            text: root.recording ? "Press the keys…" : root.shortcut;
            accessible-label: root.title + ": " + (root.recording ? "press the new shortcut, or Escape to cancel" : root.shortcut);
            primary: root.recording;
            clicked => { root.record(); }
        }
        Button {
            text: "Clear";
            accessible-label: "Clear the shortcut to " + root.title;
            clicked => { root.clear(); }
        }
    }

    component NavItem inherits Rectangle {
        in property <string> text;
        in property <bool> selected;
        callback chosen();
        height: 38px;
        border-radius: 5px;
        background: root.selected ? Palette.alternate-background : touch.has-hover ? Palette.alternate-background.transparentize(0.5) : transparent;
        accessible-role: tab;
        accessible-label: root.text;
        accessible-item-selected: root.selected;
        accessible-action-default => { root.chosen(); }
        Rectangle {
            x: 0;
            width: 3px;
            height: root.selected ? 16px : 0;
            border-radius: 1.5px;
            background: Palette.accent-background;
        }
        Text { x: 14px; text: root.text; vertical-alignment: center; font-size: 14px; }
        touch := TouchArea { clicked => { root.chosen(); } }
    }

    export component SettingsWindow inherits Window {
        title: "Focal Settings";
        icon: @image-url("../../../assets/focal.png");
        preferred-width: 860px;
        preferred-height: 640px;
        min-width: 640px;
        min-height: 420px;

        in property <string> version;
        in-out property <int> page: 0;

        // LOOK
        in-out property <float> blur;
        in-out property <bool> blur-free;
        in property <[string]> tint-choices;
        in-out property <int> tint-index;
        in-out property <string> tint-custom;
        in property <bool> tint-custom-shown;
        in-out property <float> tint-opacity;
        in-out property <float> monochrome;
        in-out property <float> look-opacity;
        in-out property <float> fade;
        in-out property <bool> dark-look;
        in property <string> dark-look-detail;
        // GRADIENT and TEXTURE
        in-out property <int> edge;
        in-out property <float> reach;
        in-out property <float> softness;
        in-out property <int> texture;
        in-out property <float> texture-strength;
        // DISPLAYS
        in-out property <int> display-mode;
        in-out property <bool> app-wide;
        in-out property <bool> app-strip;
        // GESTURES
        in-out property <bool> shake;
        in-out property <bool> shake-peek;
        in-out property <float> sensitivity;
        in-out property <int> corner;
        in-out property <bool> reveal-desktop;
        in-out property <bool> file-drag;
        in-out property <int> reveal;
        // GENERAL
        in-out property <bool> start-enabled;
        in-out property <bool> launch-at-login;
        in-out property <bool> check-for-updates;
        in-out property <int> tray-click;
        // The Phone page (ADR-037), from the running Focal.
        in-out property <bool> phone-remote;
        in property <bool> phone-listening;
        // What stands in the way, and the button that helps: "rule" (add
        // the firewall rule), "network" (network settings) or "".
        in property <string> phone-problem;
        in property <string> phone-fix;
        // 0: nothing on show, 1: the QR code, 2: a phone asks.
        in property <int> phone-pairing;
        in property <image> phone-qr;
        in property <string> phone-qr-text;
        // "Use Address" or "Use Name" while both can be shown, else "".
        in property <string> phone-other;
        in property <string> phone-asking;
        in property <string> phone-code;
        in property <[PhoneDevice]> phone-devices;
        in property <bool> phone-rule-left;
        in property <bool> phone-busy;
        // SHORTCUTS: the four in order, and which one is listening (-1: none).
        in property <[string]> shortcuts;
        in-out property <int> recording: -1;
        in property <string> shortcut-error;
        // APPS: ignored, and groups.
        in property <[string]> ignored;
        in property <[string]> running;
        in property <[GroupView]> groups;
        // "New group with…", then the running apps.
        in property <[string]> group-starters;
        // GUEST LOCK (ADR-038)
        in-out property <bool> lock-strict;
        in property <[string]> lock-time-choices;
        in-out property <int> lock-time;
        in property <string> lock-hotkey;
        // Windows Hello: "yes", "no", or "" while Windows is asked.
        in property <string> lock-hello;
        // The card whose Reset waits for a second press ("" for none).
        in property <string> confirming;

        // Something on a page changed: read every value back.
        callback edited();
        callback reset(string);
        callback captured(int, string, bool, bool, bool, bool) -> bool;
        callback clear-shortcut(int);
        callback ignore-running(int);
        callback unignore(int);
        callback refresh-running();
        callback new-group(int);
        callback add-to-group(int, int);
        callback remove-from-group(int, int);
        callback delete-group(int);
        callback rename-group(int, string);
        callback toggle-group(int);
        callback edit-file();
        callback show-log();
        callback check-updates();
        callback phone-shown();
        callback phone(string, int);
        callback phone-firewall(string);
        callback phone-switch();
        callback open-network-settings();
        callback lock-shown();
        callback open-sign-in-options();

        property <[string]> pages: ["Look", "Gradient and texture", "Displays", "Gestures", "Shortcuts", "Apps", "General", "Phone", "Guest Lock", "About"];

        keys := FocusScope {
            key-pressed(event) => {
                if root.recording >= 0 {
                    if root.captured(root.recording, event.text, event.modifiers.control, event.modifiers.alt, event.modifiers.shift, event.modifiers.meta) {
                        root.recording = -1;
                    }
                    return accept;
                }
                return reject;
            }

            HorizontalLayout {
                // The page list.
                VerticalLayout {
                    width: 220px;
                    padding: 12px;
                    padding-top: 20px;
                    spacing: 2px;
                    accessible-role: tab-list;
                    accessible-label: "Settings pages";
                    HorizontalLayout { padding-left: 14px; height: 36px; Text { text: "Focal"; font-size: 15px; font-weight: 600; vertical-alignment: top; } }
                    for name[i] in root.pages: NavItem {
                        text: name;
                        selected: root.page == i;
                        chosen => {
                            root.page = i;
                            root.recording = -1;
                            if i == 5 { root.refresh-running(); }
                            if i == 7 { root.phone-shown(); }
                            if i == 8 { root.lock-shown(); }
                        }
                    }
                    Rectangle {}
                    HorizontalLayout { padding-left: 14px; Text { text: "Changes apply at once"; font-size: 12px; opacity: 0.6; } }
                }

                Rectangle {
                    horizontal-stretch: 1;
                    background: Palette.background;
                    border-top-left-radius: 8px;

                    if root.page == 0: Page {
                        heading: "Look";
                        Card {
                            title: "BLUR";
                            SliderRow { title: "Blur"; value <=> root.blur; edited => { root.edited(); } }
                            SwitchRow {
                                title: "Blur-free";
                                detail: "Tint and dim only, no blur";
                                checked <=> root.blur-free;
                                edited => { root.edited(); }
                            }
                        }
                        Card {
                            title: "LOOK";
                            resettable: true;
                            confirming: root.confirming == "look";
                            reset => { root.reset("look"); }
                            ChoiceRow { title: "Tint colour"; choices: root.tint-choices; index <=> root.tint-index; edited => { root.edited(); } }
                            if root.tint-custom-shown: Row {
                                title: "Custom colour";
                                detail: "As #rrggbb, then Enter";
                                LineEdit {
                                    width: 220px;
                                    text <=> root.tint-custom;
                                    placeholder-text: "#808080";
                                    accessible-label: "Custom tint colour";
                                    accepted => { root.edited(); }
                                }
                            }
                            SliderRow { title: "Tint"; value <=> root.tint-opacity; edited => { root.edited(); } }
                            SliderRow { title: "Monochrome"; value <=> root.monochrome; edited => { root.edited(); } }
                            SliderRow { title: "Opacity"; value <=> root.look-opacity; edited => { root.edited(); } }
                            SliderRow { title: "Fade"; maximum: 1000; unit: "s"; value <=> root.fade; edited => { root.edited(); } }
                            SwitchRow {
                                title: "A look for dark mode";
                                detail: root.dark-look-detail;
                                checked <=> root.dark-look;
                                edited => { root.edited(); }
                            }
                        }
                    }

                    if root.page == 1: Page {
                        heading: "Gradient and texture";
                        Card {
                            title: "GRADIENT";
                            resettable: true;
                            confirming: root.confirming == "gradient";
                            reset => { root.reset("gradient"); }
                            ChoiceRow { title: "Deepest at"; choices: ["Off", "Top", "Bottom", "Left", "Right"]; index <=> root.edge; edited => { root.edited(); } }
                            SliderRow { title: "Reach"; value <=> root.reach; edited => { root.edited(); } }
                            SliderRow { title: "Softness"; value <=> root.softness; edited => { root.edited(); } }
                        }
                        Card {
                            title: "TEXTURE";
                            resettable: true;
                            confirming: root.confirming == "texture";
                            reset => { root.reset("texture"); }
                            ChoiceRow { title: "Surface"; choices: ["None", "Grain", "Frost", "Mist"]; index <=> root.texture; edited => { root.edited(); } }
                            SliderRow { title: "Strength"; value <=> root.texture-strength; edited => { root.edited(); } }
                        }
                    }

                    if root.page == 2: Page {
                        heading: "Displays";
                        Card {
                            title: "WHAT STAYS SHARP";
                            ChoiceRow {
                                title: "With more than one display";
                                choices: ["The front window on each display", "Only the focused window"];
                                index <=> root.display-mode;
                                edited => { root.edited(); }
                            }
                            SwitchRow {
                                title: "Every window of the app in use";
                                detail: "Not just its front window";
                                checked <=> root.app-wide;
                                edited => { root.edited(); }
                            }
                        }
                        Card {
                            title: "APPS BEHIND THE BLUR";
                            SwitchRow {
                                title: "List the apps behind the blur";
                                detail: "Click one on the blur to switch to it";
                                checked <=> root.app-strip;
                                edited => { root.edited(); }
                            }
                        }
                    }

                    if root.page == 3: Page {
                        heading: "Gestures";
                        Card {
                            title: "THE DESKTOP";
                            SwitchRow {
                                title: "Click the desktop to see it";
                                detail: "Clears the blur until you pick a window";
                                checked <=> root.reveal-desktop;
                                edited => { root.edited(); }
                            }
                        }
                        Card {
                            title: "POINTER";
                            SwitchRow { title: "Shake to toggle"; detail: "Shake the pointer to turn it on or off"; checked <=> root.shake; edited => { root.edited(); } }
                            SwitchRow { title: "Hold Shift and shake to peek"; detail: "See behind the blur while Shift is down"; checked <=> root.shake-peek; edited => { root.edited(); } }
                            SliderRow {
                                title: "Sensitivity";
                                detail: root.sensitivity >= 8 ? "8 and above can trigger in normal use" : "";
                                minimum: 1;
                                maximum: 10;
                                unit: "";
                                value <=> root.sensitivity;
                                edited => { root.edited(); }
                            }
                            ChoiceRow { title: "Corner Peek"; detail: "Push the pointer into the corner to peek"; choices: ["Off", "Top left", "Top right", "Bottom left", "Bottom right"]; index <=> root.corner; edited => { root.edited(); } }
                            SwitchRow { title: "Hide while dragging a file"; detail: "So you can see where to drop it"; checked <=> root.file-drag; edited => { root.edited(); } }
                            ChoiceRow { title: "Turning on and off"; choices: ["Fade", "From the pointer"]; index <=> root.reveal; edited => { root.edited(); } }
                        }
                    }

                    if root.page == 4: Page {
                        heading: "Shortcuts";
                        Card {
                            title: "SHORTCUTS";
                            note: root.shortcut-error;
                            for name[i] in ["Turn the blur on or off", "Ignore the app in front", "Open settings", "Pin the window in front"]: ShortcutRow {
                                title: name;
                                shortcut: root.shortcuts[i];
                                recording: root.recording == i;
                                record => {
                                    root.recording = root.recording == i ? -1 : i;
                                    keys.focus();
                                }
                                clear => {
                                    root.recording = -1;
                                    root.clear-shortcut(i);
                                }
                            }
                            Text {
                                text: "Click a shortcut, then press the new keys with Ctrl, Alt, Shift or the Windows key. Escape cancels.";
                                font-size: 12px;
                                opacity: 0.7;
                                wrap: word-wrap;
                            }
                        }
                    }

                    if root.page == 5: Page {
                        heading: "Apps";
                        Card {
                            title: "IGNORED APPS";
                            if root.ignored.length == 0: Row { title: "No ignored apps"; detail: "While an ignored app is in front, Focal doesn't blur."; }
                            for app[i] in root.ignored: Row {
                                title: app;
                                Button {
                                    text: "Remove";
                                    accessible-label: "Stop ignoring " + app;
                                    clicked => { root.unignore(i); }
                                }
                            }
                            Row {
                                title: "Ignore a running app";
                                ComboBox {
                                    width: 220px;
                                    model: root.running;
                                    current-index: 0;
                                    enabled: root.running.length > 1;
                                    accessible-label: "Ignore a running app";
                                    selected => {
                                        if self.current-index > 0 { root.ignore-running(self.current-index); }
                                        self.current-index = 0;
                                    }
                                }
                            }
                        }
                        Card {
                            title: "APP GROUPS";
                            if root.groups.length == 0: Row {
                                title: "No app groups";
                                detail: "Apps in a group stay sharp together: use one and the others' front windows stay clear too.";
                            }
                            for group[g] in root.groups: VerticalLayout {
                                Row {
                                    LineEdit {
                                        width: 180px;
                                        text: group.name;
                                        placeholder-text: "Name this group";
                                        accessible-label: "Name of the group " + group.title;
                                        edited(text) => { root.rename-group(g, text); }
                                    }
                                    Text {
                                        text: group.apps.length + (group.apps.length == 1 ? " app" : " apps");
                                        vertical-alignment: center;
                                        opacity: 0.7;
                                        horizontal-stretch: 1;
                                    }
                                    Button {
                                        text: group.open ? "Close" : "Open";
                                        accessible-label: (group.open ? "Close" : "Open") + " the group " + group.title;
                                        clicked => { root.toggle-group(g); }
                                    }
                                }
                                if group.open: VerticalLayout {
                                    padding-left: 16px;
                                    for app[j] in group.apps: Row {
                                        title: app;
                                        Button {
                                            text: "Remove";
                                            accessible-label: "Remove " + app + " from " + group.title;
                                            clicked => { root.remove-from-group(g, j); }
                                        }
                                    }
                                    Row {
                                        ComboBox {
                                            width: 220px;
                                            model: group.choices;
                                            current-index: 0;
                                            enabled: group.choices.length > 1;
                                            accessible-label: "Add a running app to " + group.title;
                                            selected => {
                                                if self.current-index > 0 { root.add-to-group(g, self.current-index); }
                                                self.current-index = 0;
                                            }
                                        }
                                        Rectangle { horizontal-stretch: 1; }
                                        Button {
                                            text: "Delete group";
                                            accessible-label: "Delete the group " + group.title;
                                            clicked => { root.delete-group(g); }
                                        }
                                    }
                                }
                            }
                            Row {
                                title: "New group";
                                ComboBox {
                                    width: 220px;
                                    model: root.group-starters;
                                    current-index: 0;
                                    enabled: root.group-starters.length > 1;
                                    accessible-label: "Start a new app group with a running app";
                                    selected => {
                                        if self.current-index > 0 { root.new-group(self.current-index); }
                                        self.current-index = 0;
                                    }
                                }
                            }
                        }
                    }

                    if root.page == 6: Page {
                        heading: "General";
                        Card {
                            title: "GENERAL";
                            SwitchRow { title: "Blur when Focal starts"; checked <=> root.start-enabled; edited => { root.edited(); } }
                            SwitchRow { title: "Launch at login"; checked <=> root.launch-at-login; edited => { root.edited(); } }
                            SwitchRow {
                                title: "Check for updates automatically";
                                detail: "Once a day. Nothing installs until you click";
                                checked <=> root.check-for-updates;
                                edited => { root.edited(); }
                            }
                            ChoiceRow {
                                title: "Clicking the tray icon";
                                detail: "A right click always opens the menu";
                                choices: ["Turns the blur on or off", "Opens the menu"];
                                index <=> root.tray-click;
                                edited => { root.edited(); }
                            }
                        }
                    }

                    if root.page == 7: Page {
                        heading: "Phone";
                        Card {
                            title: "CONTROL FROM YOUR PHONE";
                            SwitchRow {
                                title: "Control from your phone";
                                detail: "Over this network only, never the internet";
                                checked <=> root.phone-remote;
                                edited => { root.edited(); root.phone-shown(); }
                            }
                            if root.phone-remote && root.phone-problem != "": VerticalLayout {
                                spacing: 8px;
                                padding-top: 4px;
                                padding-bottom: 6px;
                                Text {
                                    text: root.phone-problem;
                                    font-size: 13px;
                                    color: Palette.color-scheme == ColorScheme.dark ? #ffa36b : #b34700;
                                    wrap: word-wrap;
                                }
                                if root.phone-fix == "rule": HorizontalLayout {
                                    alignment: start;
                                    Button {
                                        text: "Allow through firewall…";
                                        primary: true;
                                        enabled: !root.phone-busy;
                                        accessible-description: "Windows asks for an administrator's permission";
                                        clicked => { root.phone-firewall("add"); }
                                    }
                                }
                                if root.phone-fix == "network": HorizontalLayout {
                                    alignment: start;
                                    Button { text: "Open network settings"; clicked => { root.open-network-settings(); } }
                                }
                            }
                            if root.phone-remote && root.phone-listening && root.phone-pairing == 0: Row {
                                title: "Pair a phone";
                                detail: "Then use the page it opens to turn the blur on and off and change the look. The phone needs to be on the same Wi-Fi as this PC.";
                                Button {
                                    text: "Pair a phone…";
                                    accessible-description: "Shows a code to scan with your phone";
                                    clicked => { root.phone("pair", 0); }
                                }
                            }
                            if root.phone-remote && root.phone-listening && root.phone-pairing == 1: VerticalLayout {
                                spacing: 10px;
                                padding-top: 8px;
                                padding-bottom: 6px;
                                HorizontalLayout {
                                    alignment: center;
                                    Rectangle {
                                        width: 232px;
                                        height: 232px;
                                        border-radius: 12px;
                                        clip: true;
                                        background: white;
                                        Image {
                                            source: root.phone-qr;
                                            width: 232px;
                                            height: 232px;
                                            image-fit: contain;
                                            accessible-role: image;
                                            accessible-label: "Pairing code. Scan it with your phone's camera";
                                        }
                                    }
                                }
                                Text {
                                    text: root.phone-qr-text;
                                    font-size: 12px;
                                    opacity: 0.7;
                                    wrap: word-wrap;
                                    horizontal-alignment: center;
                                }
                                HorizontalLayout {
                                    alignment: center;
                                    spacing: 8px;
                                    Button { text: "Cancel"; clicked => { root.phone("cancel", 0); } }
                                    if root.phone-other != "": Button { text: root.phone-other; clicked => { root.phone-switch(); } }
                                }
                            }
                            if root.phone-remote && root.phone-listening && root.phone-pairing == 2: VerticalLayout {
                                spacing: 6px;
                                padding-top: 8px;
                                padding-bottom: 6px;
                                Text { text: root.phone-asking; font-size: 14px; font-weight: 600; wrap: word-wrap; horizontal-alignment: center; }
                                Text {
                                    text: root.phone-code;
                                    font-size: 34px;
                                    font-weight: 600;
                                    horizontal-alignment: center;
                                    accessible-label: "Code " + root.phone-code;
                                }
                                Text { text: "Allow it only if your phone shows the same code."; font-size: 12px; opacity: 0.7; horizontal-alignment: center; }
                                HorizontalLayout {
                                    alignment: center;
                                    spacing: 8px;
                                    padding-top: 4px;
                                    Button { text: "Deny"; clicked => { root.phone("deny", 0); } }
                                    Button { text: "Allow"; primary: true; clicked => { root.phone("allow", 0); } }
                                }
                            }
                            if !root.phone-remote && root.phone-rule-left: Row {
                                title: "Firewall rule";
                                detail: "Focal's rule in Windows Firewall is still there, ready for when you turn this on again";
                                Button {
                                    text: "Remove the rule…";
                                    enabled: !root.phone-busy;
                                    accessible-description: "Windows asks for an administrator's permission";
                                    clicked => { root.phone-firewall("remove"); }
                                }
                            }
                        }
                        if root.phone-remote && root.phone-devices.length > 0: Card {
                            title: "PAIRED PHONES";
                            for device[i] in root.phone-devices: Row {
                                title: device.name;
                                detail: device.used;
                                Button {
                                    text: "Remove";
                                    accessible-label: "Remove " + device.name;
                                    clicked => { root.phone("remove", i); }
                                }
                            }
                        }
                    }

                    if root.page == 8: Page {
                        heading: "Guest Lock";
                        Card {
                            title: "GUEST LOCK";
                            Text {
                                text: "Lend your PC without lending everything on it. Everything but the window in front is blurred and can't be clicked, until you unlock with Windows Hello. To lock, press " + root.lock-hotkey + ", or choose Lock to This Window in the tray menu.";
                                font-size: 13px;
                                wrap: word-wrap;
                            }
                            if root.lock-hello == "no": VerticalLayout {
                                spacing: 8px;
                                padding-top: 8px;
                                padding-bottom: 6px;
                                Text {
                                    text: "Windows Hello isn't set up, so there would be no way to unlock: Focal won't lock until it is. Add a PIN, fingerprint or face in Sign-in options.";
                                    font-size: 13px;
                                    color: Palette.color-scheme == ColorScheme.dark ? #ffa36b : #b34700;
                                    wrap: word-wrap;
                                }
                                HorizontalLayout {
                                    alignment: start;
                                    Button { text: "Open Sign-in options"; clicked => { root.open-sign-in-options(); } }
                                }
                            }
                            SwitchRow {
                                title: "Block keyboard shortcuts (Strict)";
                                detail: root.lock-strict
                                    ? "Also blocks Alt+Tab, the Windows key, Task Manager's shortcut, and the app's own new window and close shortcuts. Win+L still locks the PC"
                                    : "Shortcuts work; an app they bring forward is sent away, and Windows Hello asks for you";
                                checked <=> root.lock-strict;
                                edited => { root.edited(); }
                            }
                            ChoiceRow {
                                title: "Time limit";
                                detail: "When it runs out, the locked window is blurred too, until you unlock";
                                choices: root.lock-time-choices;
                                index <=> root.lock-time;
                                edited => { root.edited(); }
                            }
                        }
                        Card {
                            title: "GOOD TO KNOW";
                            Text {
                                text: "A privacy lock for guests you trust, not a security boundary. Ctrl+Alt+Del still works; if Focal is ended from Task Manager, the PC locks. A touchpad swipe to another desktop or to Task View shows a blurred screen for a moment before the locked window comes back. Win+L, then signing in, also ends the lock.";
                                font-size: 13px;
                                opacity: 0.8;
                                wrap: word-wrap;
                            }
                        }
                    }

                    if root.page == 9: Page {
                        heading: "About";
                        Card {
                            title: "FOCAL";
                            Row {
                                title: "Focal " + root.version;
                                detail: "Made by Evans Elabo";
                                Button { text: "Check for Updates…"; clicked => { root.check-updates(); } }
                            }
                            Row {
                                title: "The settings file";
                                detail: "Every setting, with notes; changes apply when you save";
                                Button { text: "Edit as Text"; clicked => { root.edit-file(); } }
                            }
                            Row {
                                title: "The log";
                                detail: "What Focal did, for reporting a problem";
                                Button { text: "Show Log"; clicked => { root.show-log(); } }
                            }
                        }
                    }
                }
            }
        }
    }
}

const WINDOW_TITLE: windows::core::PCWSTR = w!("Focal Settings");
const DARK_LOOK_SHARED: &str = "Light and dark mode share this look";
const DARK_LOOK_DARK: &str = "Editing the dark mode look";
const DARK_LOOK_LIGHT: &str = "Editing the light mode look";
/// How long a Reset button waits for its second press.
const RESET_WAIT: Duration = Duration::from_secs(3);
/// Changes are written this long after the last one, so a slider drag
/// writes the file a few times a second rather than at every step.
const WRITE_DELAY: Duration = Duration::from_millis(120);
const POLL: Duration = Duration::from_millis(300);
const CARDS: [&str; 3] = ["look", "gradient", "texture"];

struct State {
    file: SettingsFile,
    /// The whole settings, both looks.
    current: Settings,
    prefs: Preferences,
    dark: bool,
    /// The text of our last write, to tell it from changes made elsewhere.
    written: focal_core::controller::SaveEcho,
    write_pending: bool,
    confirming: Option<&'static str>,
    reset_timer: slint::Timer,
    /// App IDs behind the "Ignore a running app" choices, after the first.
    running: Vec<String>,
    /// Every running app with a window (Focal left out), for groups.
    apps: Vec<String>,
    /// The open group, if any: one at a time.
    open_group: Option<usize>,
    /// App IDs behind each group's "Add an app…" choices, after the first.
    group_choices: Vec<Vec<String>>,
    /// The groups as shown, and what each row was made from. Only rows
    /// that changed are replaced, so a name being typed keeps its field.
    groups: Rc<VecModel<GroupView>>,
    shown_groups: Vec<GroupRow>,
}

/// What a group row shows.
#[derive(Clone, PartialEq)]
struct GroupRow {
    name: String,
    title: String,
    apps: Vec<String>,
    open: bool,
    choices: Vec<String>,
}

impl GroupRow {
    fn view(&self) -> GroupView {
        let strings = |v: &[String]| ModelRc::new(VecModel::from(v.iter().map(SharedString::from).collect::<Vec<_>>()));
        let mut choices = vec!["Add an app…".to_string()];
        choices.extend(self.choices.iter().cloned());
        GroupView {
            name: self.name.as_str().into(),
            title: self.title.as_str().into(),
            apps: strings(&self.apps),
            open: self.open,
            choices: strings(&choices),
        }
    }
}

/// Open the settings window, or bring the open one to the front.
pub fn run() {
    if let Ok(open) = unsafe { FindWindowW(None, WINDOW_TITLE) } {
        unsafe {
            if IsIconic(open).as_bool() {
                let _ = ShowWindow(open, SW_RESTORE);
            }
            let _ = SetForegroundWindow(open);
        }
        return;
    }
    if let Err(e) = show() {
        log::error!("the settings window could not open: {e}");
    }
}

fn show() -> Result<(), slint::PlatformError> {
    let file = SettingsFile::new(settings::default_path());
    let (current, _) = focal_core::controller::load(&file);
    let prefs = Preferences::new();
    let dark = prefs.environment().dark;
    let ui = SettingsWindow::new()?;
    ui.set_version(env!("CARGO_PKG_VERSION").into());
    let mut tints: Vec<SharedString> = vec!["Accent colour".into()];
    tints.extend(PRESETS.iter().map(|(name, _)| SharedString::from(capitalise(name))));
    tints.push("Custom".into());
    ui.set_tint_choices(ModelRc::new(VecModel::from(tints)));

    let rx = file.watch();
    let state = Rc::new(RefCell::new(State {
        file,
        current,
        prefs,
        dark,
        written: Default::default(),
        write_pending: false,
        confirming: None,
        reset_timer: slint::Timer::default(),
        running: Vec::new(),
        apps: Vec::new(),
        open_group: None,
        group_choices: Vec::new(),
        groups: Rc::new(VecModel::default()),
        shown_groups: Vec::new(),
    }));
    ui.set_groups(ModelRc::from(state.borrow().groups.clone()));
    push(&ui, &state.borrow());
    connect(&ui, &state);

    // Changes made elsewhere, and light or dark mode switching.
    let poll = slint::Timer::default();
    {
        let (ui, state) = (ui.as_weak(), state.clone());
        poll.start(slint::TimerMode::Repeated, POLL, move || {
            let Some(ui) = ui.upgrade() else { return };
            external_changes(&ui, &state, &rx);
        });
    }
    ui.run()
}

fn connect(ui: &SettingsWindow, state: &Rc<RefCell<State>>) {
    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_edited(move || {
        let Some(ui) = weak.upgrade() else { return };
        let s = st.borrow();
        let dark = s.dark;
        let mut view = s.current.editing_view(dark);
        read(&ui, &mut view);
        let mut next = s.current.from_view(view, dark);
        if ui.get_dark_look() != next.general.dark_look {
            next.set_dark_look(ui.get_dark_look());
        }
        drop(s);
        commit(&ui, &st, next);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_reset(move |card| {
        let Some(ui) = weak.upgrade() else { return };
        let Some(index) = CARDS.iter().position(|c| *c == card.as_str()) else { return };
        let mut s = st.borrow_mut();
        if s.confirming != Some(CARDS[index]) {
            // First press: ask again for a moment.
            s.confirming = Some(CARDS[index]);
            ui.set_confirming(card);
            let (weak, st2) = (ui.as_weak(), st.clone());
            s.reset_timer.start(slint::TimerMode::SingleShot, RESET_WAIT, move || {
                st2.borrow_mut().confirming = None;
                if let Some(ui) = weak.upgrade() {
                    ui.set_confirming("".into());
                }
            });
            return;
        }
        s.confirming = None;
        s.reset_timer.stop();
        ui.set_confirming("".into());
        let dark = s.dark;
        let mut view = s.current.editing_view(dark);
        view.reset_card(index);
        let next = s.current.from_view(view, dark);
        drop(s);
        commit(&ui, &st, next);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_captured(move |index: i32, text: SharedString, ctrl: bool, alt: bool, shift: bool, win: bool| {
        let Some(ui) = weak.upgrade() else { return true };
        match shortcut(&text, ctrl, alt, shift, win) {
            Captured::Waiting => false,
            Captured::Cancel => {
                ui.set_shortcut_error("".into());
                true
            }
            Captured::Invalid(why) => {
                ui.set_shortcut_error(why.into());
                false
            }
            Captured::Spec(spec) => {
                ui.set_shortcut_error("".into());
                let mut next = st.borrow().current.clone();
                set_shortcut(&mut next, index as usize, spec);
                commit(&ui, &st, next);
                true
            }
        }
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_clear_shortcut(move |index| {
        let Some(ui) = weak.upgrade() else { return };
        ui.set_shortcut_error("".into());
        let mut next = st.borrow().current.clone();
        set_shortcut(&mut next, index as usize, "none".into());
        commit(&ui, &st, next);
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_refresh_running(move || {
        if let Some(ui) = weak.upgrade() {
            refresh_running(&ui, &mut st.borrow_mut());
        }
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_ignore_running(move |choice| {
        let Some(ui) = weak.upgrade() else { return };
        let Some(id) = st.borrow().running.get(choice as usize - 1).cloned() else { return };
        let mut next = st.borrow().current.clone();
        if !next.is_ignored(&id) {
            next.rules.ignored_apps.push(id);
        }
        commit(&ui, &st, next);
        refresh_running(&ui, &mut st.borrow_mut());
    });

    let weak = ui.as_weak();
    let st = state.clone();
    ui.on_unignore(move |i| {
        let Some(ui) = weak.upgrade() else { return };
        let mut next = st.borrow().current.clone();
        if (i as usize) < next.rules.ignored_apps.len() {
            next.rules.ignored_apps.remove(i as usize);
        }
        commit(&ui, &st, next);
        refresh_running(&ui, &mut st.borrow_mut());
    });

    connect_groups(ui, state);

    let st = state.clone();
    ui.on_edit_file(move || open_in_notepad(&st.borrow().file.path));
    ui.on_show_log(|| {
        let local = std::env::var_os("LOCALAPPDATA").map(std::path::PathBuf::from).unwrap_or_default();
        open_in_notepad(&local.join("Focal").join("focal.log"));
    });
    ui.on_check_updates(check_updates);
    phone::connect(ui);
    connect_lock(ui);
}

/// Take `next` as the settings: validate, show, and write it shortly.
fn commit(ui: &SettingsWindow, state: &Rc<RefCell<State>>, mut next: Settings) {
    let (_, warnings) = next.validate();
    for w in warnings {
        log::warn!("settings: {w}");
    }
    let mut s = state.borrow_mut();
    if next == s.current {
        // Still show it: a control may hold a value the settings refused.
        push(ui, &s);
        return;
    }
    s.current = next;
    push(ui, &s);
    if !s.write_pending {
        s.write_pending = true;
        let st = state.clone();
        slint::Timer::single_shot(WRITE_DELAY, move || {
            let mut s = st.borrow_mut();
            s.write_pending = false;
            match s.file.write_all(&s.current) {
                Ok(text) => s.written.saved(text),
                Err(e) => log::error!("could not save settings: {e}"),
            }
        });
    }
}

fn external_changes(ui: &SettingsWindow, state: &Rc<RefCell<State>>, rx: &Receiver<String>) {
    let mut s = state.borrow_mut();
    let dark = s.prefs.environment().dark;
    let mut changed = dark != s.dark;
    s.dark = dark;
    if let Some(text) = rx.try_iter().last()
        && !s.written.is_echo(&text)
        && !s.write_pending
    {
        match settings::parse(&text) {
            Ok((next, _, _)) if next != s.current => {
                s.current = next;
                changed = true;
            }
            Ok(_) => {}
            Err(e) => log::warn!("settings file not read: {e}"),
        }
    }
    if changed {
        push(ui, &s);
        show_running(ui, &mut s);
    }
}

/// Show the settings in every control.
fn push(ui: &SettingsWindow, s: &State) {
    let view = s.current.editing_view(s.dark);
    let e = &view.effect;
    ui.set_blur(e.blur as f32);
    ui.set_blur_free(e.blur_free);
    let (index, custom) = tint_choice(&e.tint);
    ui.set_tint_index(index as i32);
    ui.set_tint_custom_shown(custom.is_some());
    if let Some(hex) = custom {
        ui.set_tint_custom(hex.into());
    }
    ui.set_tint_opacity(e.tint_opacity as f32);
    ui.set_monochrome(e.monochrome as f32);
    ui.set_look_opacity(e.opacity as f32);
    ui.set_fade(e.fade_ms as f32);
    ui.set_dark_look(view.general.dark_look);
    ui.set_dark_look_detail(
        match (view.general.dark_look, s.dark) {
            (false, _) => DARK_LOOK_SHARED,
            (true, true) => DARK_LOOK_DARK,
            (true, false) => DARK_LOOK_LIGHT,
        }
        .into(),
    );
    ui.set_edge(EDGES.iter().position(|x| *x == view.gradient.edge).unwrap_or(0) as i32);
    ui.set_reach(view.gradient.reach as f32);
    ui.set_softness(view.gradient.softness as f32);
    ui.set_texture(TEXTURES.iter().position(|x| *x == e.texture).unwrap_or(0) as i32);
    ui.set_texture_strength(e.texture_strength as f32);
    ui.set_display_mode((view.displays.mode == DisplayMode::Global) as i32);
    ui.set_app_wide(view.rules.app_wide);
    ui.set_app_strip(view.general.app_strip);
    let g = &view.gestures;
    ui.set_shake(g.shake_toggle);
    ui.set_shake_peek(g.shake_peek);
    ui.set_sensitivity(g.sensitivity as f32);
    ui.set_corner(CORNERS.iter().position(|x| *x == g.corner_peek).unwrap_or(0) as i32);
    ui.set_reveal_desktop(g.reveal_desktop);
    ui.set_file_drag(g.hide_on_file_drag);
    ui.set_reveal((view.general.reveal == Reveal::Cursor) as i32);
    ui.set_start_enabled(view.general.start_enabled);
    ui.set_launch_at_login(view.general.launch_at_login);
    ui.set_check_for_updates(view.general.check_for_updates);
    ui.set_tray_click((view.general.menu_bar_click == ClickAction::Menu) as i32);
    ui.set_phone_remote(view.general.phone_remote);
    let h = &view.hotkeys;
    let shortcuts: Vec<SharedString> = [&h.toggle, &h.ignore_app, &h.settings, &h.pin].iter().map(|t| shortcut_text(t).into()).collect();
    ui.set_shortcuts(ModelRc::new(VecModel::from(shortcuts)));
    let ignored: Vec<SharedString> = view.rules.ignored_apps.iter().map(SharedString::from).collect();
    ui.set_ignored(ModelRc::new(VecModel::from(ignored)));
    let lock = &view.guest_lock;
    ui.set_lock_strict(lock.strict);
    let (choices, index) = time_limit_choices(lock.time_limit);
    let choices: Vec<SharedString> = choices.into_iter().map(SharedString::from).collect();
    ui.set_lock_time_choices(ModelRc::new(VecModel::from(choices)));
    ui.set_lock_time(index as i32);
}

/// The Guest Lock card's time limits, in minutes (0: none), as on the Mac.
const TIME_LIMITS: [i64; 4] = [0, 30, 60, 120];
const TIME_LIMIT_NAMES: [&str; 4] = ["Off", "30 minutes", "1 hour", "2 hours"];

/// The time limit choices, and which is `minutes`. A limit set in the
/// file that isn't one of them is shown as one more choice.
fn time_limit_choices(minutes: i64) -> (Vec<String>, usize) {
    let mut names: Vec<String> = TIME_LIMIT_NAMES.iter().map(|n| (*n).to_string()).collect();
    match TIME_LIMITS.iter().position(|m| *m == minutes) {
        Some(i) => (names, i),
        None => {
            names.push(format!("{minutes} minutes"));
            (names, TIME_LIMITS.len())
        }
    }
}

/// Read every control into `view` (the look being edited).
fn read(ui: &SettingsWindow, view: &mut Settings) {
    let round = |v: f32| v.round() as i64;
    let e = &mut view.effect;
    e.blur = round(ui.get_blur());
    e.blur_free = ui.get_blur_free();
    let index = ui.get_tint_index().max(0) as usize;
    if index == 0 {
        e.tint = "accent".into();
    } else if let Some((name, _)) = PRESETS.get(index - 1) {
        e.tint = (*name).into();
    } else {
        // Custom: the text if it is a colour, else the colour in use.
        let text = ui.get_tint_custom().trim().to_string();
        if parse_tint(&text).is_ok() && text.starts_with('#') {
            e.tint = text.to_ascii_lowercase();
        } else if !e.tint.starts_with('#') {
            e.tint = tint_hex(&e.tint);
        }
    }
    e.tint_opacity = round(ui.get_tint_opacity());
    e.monochrome = round(ui.get_monochrome());
    e.opacity = round(ui.get_look_opacity());
    e.fade_ms = round(ui.get_fade());
    e.texture = TEXTURES.get(ui.get_texture().max(0) as usize).copied().unwrap_or(Texture::None);
    e.texture_strength = round(ui.get_texture_strength());
    view.gradient.edge = EDGES.get(ui.get_edge().max(0) as usize).copied().unwrap_or(Edge::None);
    view.gradient.reach = round(ui.get_reach());
    view.gradient.softness = round(ui.get_softness());
    view.displays.mode = if ui.get_display_mode() == 1 { DisplayMode::Global } else { DisplayMode::PerScreen };
    view.rules.app_wide = ui.get_app_wide();
    view.general.app_strip = ui.get_app_strip();
    let g = &mut view.gestures;
    g.shake_toggle = ui.get_shake();
    g.shake_peek = ui.get_shake_peek();
    g.sensitivity = round(ui.get_sensitivity());
    g.corner_peek = CORNERS.get(ui.get_corner().max(0) as usize).copied().unwrap_or(ScreenCorner::Off);
    g.reveal_desktop = ui.get_reveal_desktop();
    g.hide_on_file_drag = ui.get_file_drag();
    view.general.reveal = if ui.get_reveal() == 1 { Reveal::Cursor } else { Reveal::Fade };
    view.general.start_enabled = ui.get_start_enabled();
    view.general.launch_at_login = ui.get_launch_at_login();
    view.general.check_for_updates = ui.get_check_for_updates();
    view.general.menu_bar_click = if ui.get_tray_click() == 1 { ClickAction::Menu } else { ClickAction::Toggle };
    view.general.phone_remote = ui.get_phone_remote();
    view.guest_lock.strict = ui.get_lock_strict();
    // Past the list: the file's own limit, kept.
    if let Some(minutes) = TIME_LIMITS.get(ui.get_lock_time().max(0) as usize) {
        view.guest_lock.time_limit = *minutes;
    }
}

const EDGES: [Edge; 5] = [Edge::None, Edge::Top, Edge::Bottom, Edge::Left, Edge::Right];
const TEXTURES: [Texture; 4] = [Texture::None, Texture::Grain, Texture::Frost, Texture::Mist];
const CORNERS: [ScreenCorner; 5] = [ScreenCorner::Off, ScreenCorner::TopLeft, ScreenCorner::TopRight, ScreenCorner::BottomLeft, ScreenCorner::BottomRight];

/// The tint's choice: 0 accent, then the presets, then Custom (with its
/// `#rrggbb`).
fn tint_choice(tint: &str) -> (usize, Option<String>) {
    let t = tint.trim().to_ascii_lowercase();
    if t == "accent" {
        return (0, None);
    }
    if let Some(i) = PRESETS.iter().position(|(name, _)| *name == t) {
        return (i + 1, None);
    }
    (PRESETS.len() + 1, Some(t))
}

/// A tint as `#rrggbb`, for turning a preset into a custom colour.
fn tint_hex(tint: &str) -> String {
    match parse_tint(tint) {
        Ok(focal_core::color::TintColor::Rgb(c)) => {
            let byte = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
            format!("#{:02x}{:02x}{:02x}", byte(c.r), byte(c.g), byte(c.b))
        }
        _ => "#808080".into(),
    }
}

/// "graphite" as "Graphite".
fn capitalise(word: &str) -> String {
    let mut c = word.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

fn shortcut_text(spec: &str) -> String {
    match parse_hotkey(spec) {
        Ok(Some(h)) => h.to_string(),
        Ok(None) => "None".into(),
        Err(_) => "Invalid".into(),
    }
}

fn set_shortcut(s: &mut Settings, index: usize, spec: String) {
    let h = &mut s.hotkeys;
    match index {
        0 => h.toggle = spec,
        1 => h.ignore_app = spec,
        2 => h.settings = spec,
        3 => h.pin = spec,
        _ => {}
    }
}

#[derive(Debug, PartialEq)]
enum Captured {
    /// A modifier alone: keep listening.
    Waiting,
    Cancel,
    Invalid(String),
    Spec(String),
}

/// A key press while recording a shortcut.
fn shortcut(text: &str, ctrl: bool, alt: bool, shift: bool, win: bool) -> Captured {
    let is = |k: Key| SharedString::from(k).as_str() == text;
    let any_modifier = ctrl || alt || shift || win;
    if is(Key::Escape) && !any_modifier {
        return Captured::Cancel;
    }
    let modifiers = [Key::Control, Key::ControlR, Key::Alt, Key::AltGr, Key::Shift, Key::ShiftR, Key::Meta, Key::MetaR];
    if modifiers.into_iter().any(is) {
        return Captured::Waiting;
    }
    let f_keys = [
        Key::F1, Key::F2, Key::F3, Key::F4, Key::F5, Key::F6, Key::F7, Key::F8, Key::F9, Key::F10, Key::F11, Key::F12,
        Key::F13, Key::F14, Key::F15, Key::F16, Key::F17, Key::F18, Key::F19, Key::F20,
    ];
    let key = if let Some(n) = f_keys.iter().position(|k| is(*k)) {
        format!("f{}", n + 1)
    } else if is(Key::Space) {
        "space".into()
    } else if is(Key::Tab) {
        "tab".into()
    } else if is(Key::Return) {
        "return".into()
    } else if is(Key::Escape) {
        "escape".into()
    } else if is(Key::Delete) || is(Key::Backspace) {
        "delete".into()
    } else if is(Key::LeftArrow) {
        "left".into()
    } else if is(Key::RightArrow) {
        "right".into()
    } else if is(Key::UpArrow) {
        "up".into()
    } else if is(Key::DownArrow) {
        "down".into()
    } else {
        let mut chars = text.chars();
        match (chars.next(), chars.next()) {
            (Some(c), None) if c.is_ascii_graphic() => c.to_ascii_lowercase().to_string(),
            _ => return Captured::Waiting,
        }
    };
    if !any_modifier || (shift && !(ctrl || alt || win) && key.len() == 1) {
        return Captured::Invalid("Use Ctrl, Alt or the Windows key with it, so typing doesn't set it off".into());
    }
    let mut parts: Vec<&str> = Vec::new();
    for (on, name) in [(ctrl, "ctrl"), (alt, "alt"), (shift, "shift"), (win, "win")] {
        if on {
            parts.push(name);
        }
    }
    let spec = format!("{}+{key}", parts.join("+"));
    match parse_hotkey(&spec) {
        Ok(Some(_)) => Captured::Spec(spec),
        _ => Captured::Invalid(format!("{} can't be a shortcut", shortcut_text_raw(&spec))),
    }
}

fn shortcut_text_raw(spec: &str) -> String {
    spec.split('+').map(capitalise).collect::<Vec<_>>().join("+")
}

/// Look at the running apps again (when the Apps page opens, and after
/// an edit there), and fill the choices that list them.
fn refresh_running(ui: &SettingsWindow, s: &mut State) {
    let mut apps: Vec<String> = Vec::new();
    for w in windowlist::app_windows(&[]) {
        if let Some(id) = windowlist::exe_name(w.pid)
            && !apps.iter().any(|x| x.eq_ignore_ascii_case(&id))
            && !id.eq_ignore_ascii_case("focal.exe")
        {
            apps.push(id);
        }
    }
    apps.sort_by_key(|id| id.to_ascii_lowercase());
    s.apps = apps;
    show_running(ui, s);
}

/// "Ignore a running app": the running apps not yet ignored. "New group
/// with…": all of them.
fn show_running(ui: &SettingsWindow, s: &mut State) {
    let ids: Vec<String> = s.apps.iter().filter(|id| !s.current.is_ignored(id)).cloned().collect();
    let mut choices: Vec<SharedString> = vec!["Choose an app…".into()];
    choices.extend(ids.iter().map(SharedString::from));
    s.running = ids;
    ui.set_running(ModelRc::new(VecModel::from(choices)));
    let mut starters: Vec<SharedString> = vec!["New group with…".into()];
    starters.extend(s.apps.iter().map(SharedString::from));
    ui.set_group_starters(ModelRc::new(VecModel::from(starters)));
    show_groups(s);
}

/// What to call a group: its name, or its apps.
fn group_title(g: &settings::Group) -> String {
    if !g.name.trim().is_empty() {
        return g.name.trim().to_string();
    }
    g.apps.join(" + ")
}

/// The group rows, updated in place where they changed.
fn show_groups(s: &mut State) {
    let groups = &s.current.rules.groups;
    if s.open_group.is_some_and(|g| g >= groups.len()) {
        s.open_group = None;
    }
    s.group_choices = groups.iter().map(|g| s.apps.iter().filter(|id| !g.contains(id)).cloned().collect()).collect();
    let rows: Vec<GroupRow> = groups
        .iter()
        .zip(&s.group_choices)
        .enumerate()
        .map(|(i, (g, choices))| GroupRow {
            name: g.name.clone(),
            title: group_title(g),
            apps: g.apps.clone(),
            open: s.open_group == Some(i),
            choices: choices.clone(),
        })
        .collect();
    if rows.len() != s.shown_groups.len() {
        s.groups.set_vec(rows.iter().map(GroupRow::view).collect::<Vec<_>>());
    } else {
        for (i, (row, shown)) in rows.iter().zip(&s.shown_groups).enumerate() {
            if row != shown {
                s.groups.set_row_data(i, row.view());
            }
        }
    }
    s.shown_groups = rows;
}

fn connect_groups(ui: &SettingsWindow, state: &Rc<RefCell<State>>) {
    // Each edit: a copy of the settings with the groups changed, or
    // `None` to change nothing.
    fn edit(ui: &slint::Weak<SettingsWindow>, state: &Rc<RefCell<State>>, f: impl FnOnce(&mut State, &mut Settings) -> bool) {
        let Some(ui) = ui.upgrade() else { return };
        let mut next = state.borrow().current.clone();
        if !f(&mut state.borrow_mut(), &mut next) {
            return;
        }
        commit(&ui, state, next);
        show_running(&ui, &mut state.borrow_mut());
    }

    let (weak, st) = (ui.as_weak(), state.clone());
    ui.on_new_group(move |choice| {
        edit(&weak, &st, |s, next| {
            let Some(id) = s.apps.get(choice as usize - 1).cloned() else { return false };
            next.rules.groups.push(settings::Group { name: String::new(), apps: vec![id] });
            // Open it, ready for the next app.
            s.open_group = Some(next.rules.groups.len() - 1);
            true
        });
    });
    let (weak, st) = (ui.as_weak(), state.clone());
    ui.on_add_to_group(move |g, choice| {
        edit(&weak, &st, |s, next| {
            let Some(id) = s.group_choices.get(g as usize).and_then(|c| c.get(choice as usize - 1)).cloned() else { return false };
            match next.rules.groups.get_mut(g as usize) {
                Some(group) if !group.contains(&id) => {
                    group.apps.push(id);
                    true
                }
                _ => false,
            }
        });
    });
    let (weak, st) = (ui.as_weak(), state.clone());
    ui.on_remove_from_group(move |g, j| {
        // A group left empty is dropped as the settings are checked.
        edit(&weak, &st, |s, next| match next.rules.groups.get_mut(g as usize) {
            Some(group) if (j as usize) < group.apps.len() => {
                group.apps.remove(j as usize);
                if group.apps.is_empty() {
                    s.open_group = None;
                }
                true
            }
            _ => false,
        });
    });
    let (weak, st) = (ui.as_weak(), state.clone());
    ui.on_delete_group(move |g| {
        edit(&weak, &st, |s, next| {
            if g as usize >= next.rules.groups.len() {
                return false;
            }
            next.rules.groups.remove(g as usize);
            s.open_group = None;
            true
        });
    });
    let (weak, st) = (ui.as_weak(), state.clone());
    ui.on_rename_group(move |g, name| {
        edit(&weak, &st, |_, next| {
            let name = name.trim().to_string();
            match next.rules.groups.get_mut(g as usize) {
                Some(group) if group.name != name => {
                    group.name = name;
                    true
                }
                _ => false,
            }
        });
    });
    let (weak, st) = (ui.as_weak(), state.clone());
    ui.on_toggle_group(move |g| {
        let Some(ui) = weak.upgrade() else { return };
        let mut s = st.borrow_mut();
        s.open_group = if s.open_group == Some(g as usize) { None } else { Some(g as usize) };
        show_running(&ui, &mut s);
    });
}

fn open_in_notepad(path: &std::path::Path) {
    let file = HSTRING::from(path.as_os_str());
    let shown = unsafe { ShellExecuteW(None, w!("open"), w!("notepad.exe"), &file, None, SW_SHOWNORMAL) };
    if shown.0 as isize <= 32 {
        log::error!("could not open {}", path.display());
    }
}

/// "Check for Updates…": the running Focal checks (WinSparkle runs in its
/// process), and its window may come in front of this one. Without a
/// running Focal, the changelog.
fn check_updates() {
    let main = unsafe { FindWindowW(w!("FocalMain"), None) }.ok().filter(|h| !h.is_invalid());
    let Some(main) = main else {
        shell_open(&focal_core::controller::updates_url());
        return;
    };
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(main, Some(&mut pid));
        let _ = AllowSetForegroundWindow(pid);
        let _ = PostMessageW(Some(main), crate::updater::WM_CHECK_UPDATES, WPARAM(0), LPARAM(0));
    }
}

/// The Guest Lock page: whether Windows Hello is set up, asked each time
/// the page shows (in the background: Windows takes a moment).
fn connect_lock(ui: &SettingsWindow) {
    ui.set_lock_hotkey(shortcut_text(focal_core::platform::LOCK_HOTKEY).into());
    let weak = ui.as_weak();
    ui.on_lock_shown(move || {
        let weak = weak.clone();
        let _ = std::thread::Builder::new().name("focal-hello-check".into()).spawn(move || {
            let yes = crate::owner::hello_set_up();
            let _ = weak.upgrade_in_event_loop(move |ui| ui.set_lock_hello(if yes { "yes" } else { "no" }.into()));
        });
    });
    ui.on_open_sign_in_options(|| shell_open("ms-settings:signinoptions"));
}

fn shell_open(link: &str) {
    let shown = unsafe { ShellExecuteW(None, w!("open"), &HSTRING::from(link), None, None, SW_SHOWNORMAL) };
    if shown.0 as isize <= 32 {
        log::error!("could not open {link}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tints_round_trip_through_the_choices() {
        assert_eq!(tint_choice("accent"), (0, None));
        assert_eq!(tint_choice("Blue"), (1, None));
        assert_eq!(tint_choice("#12AB34"), (PRESETS.len() + 1, Some("#12ab34".into())));
        assert_eq!(tint_hex("black"), "#000000");
    }

    #[test]
    fn time_limits_from_the_file_are_shown() {
        assert_eq!(time_limit_choices(60).1, 2);
        let (names, index) = time_limit_choices(45);
        assert_eq!((names.len(), index, names[4].as_str()), (5, 4, "45 minutes"));
    }

    #[test]
    fn shortcuts_need_a_modifier() {
        assert_eq!(shortcut("f", true, true, false, false), Captured::Spec("ctrl+alt+f".into()));
        assert_eq!(shortcut("F", false, false, true, true), Captured::Spec("shift+win+f".into()));
        assert!(matches!(shortcut("f", false, false, false, false), Captured::Invalid(_)));
        assert!(matches!(shortcut("F", false, false, true, false), Captured::Invalid(_)));
        let esc = SharedString::from(Key::Escape);
        assert_eq!(shortcut(&esc, false, false, false, false), Captured::Cancel);
        let ctrl = SharedString::from(Key::Control);
        assert_eq!(shortcut(&ctrl, true, false, false, false), Captured::Waiting);
        let f5 = SharedString::from(Key::F5);
        assert_eq!(shortcut(&f5, true, false, true, false), Captured::Spec("ctrl+shift+f5".into()));
    }
}

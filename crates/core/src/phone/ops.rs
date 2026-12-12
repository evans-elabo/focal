//! What a paired phone may ask for (ADR-037), and the sealed envelope its
//! requests and replies travel in.
//!
//! The page is served over plain HTTP, where browsers offer no WebCrypto,
//! so the envelope is built from the one primitive both sides already
//! have, HMAC-SHA256: the keystream is HMAC in counter mode, and the box is
//! authenticated with a second HMAC (encrypt, then MAC). Each direction,
//! device and counter gives a different keystream, and a device's counter
//! never repeats, so no keystream is used twice.

use serde::Deserialize;
use serde_json::{Value, json};

use super::{from_hex, hmac, to_hex, verify};
use crate::color::parse_tint;
use crate::command::Command;
use crate::hotkey::parse_hotkey;
use crate::remote::{self, Edit, Request};
use crate::settings::Settings;

/// Phone to Mac, and Mac to phone.
pub(super) const TO_MAC: &str = "c";
pub(super) const TO_PHONE: &str = "r";

/// The MAC and encryption keys made from a device's key.
fn keys(key: &[u8]) -> ([u8; 32], [u8; 32]) {
    (hmac(key, "focal-mac-1"), hmac(key, "focal-enc-1"))
}

fn crypt(enc: &[u8], dir: &str, id: &str, n: u64, data: &mut [u8]) {
    for (i, chunk) in data.chunks_mut(32).enumerate() {
        let block = hmac(enc, &format!("{dir}\n{id}\n{n}\n{i}"));
        for (b, k) in chunk.iter_mut().zip(block) {
            *b ^= k;
        }
    }
}

/// Encrypt `plain` for device `id` and counter `n`; returns the box and
/// its MAC, both as hex.
pub(super) fn seal(key: &[u8], dir: &str, id: &str, n: u64, plain: &[u8]) -> (String, String) {
    let (mac_key, enc_key) = keys(key);
    let mut data = plain.to_vec();
    crypt(&enc_key, dir, id, n, &mut data);
    let sealed = to_hex(&data);
    let mac = to_hex(&hmac(&mac_key, &format!("{dir}\n{id}\n{n}\n{sealed}")));
    (sealed, mac)
}

/// Check the MAC of `sealed` and decrypt it; `None` if it doesn't check out.
pub(super) fn open(
    key: &[u8],
    dir: &str,
    id: &str,
    n: u64,
    sealed: &str,
    mac: &str,
) -> Option<Vec<u8>> {
    let (mac_key, enc_key) = keys(key);
    if !verify(&mac_key, &format!("{dir}\n{id}\n{n}\n{sealed}"), mac) {
        return None;
    }
    let mut data = from_hex(sealed)?;
    crypt(&enc_key, dir, id, n, &mut data);
    Some(data)
}

/// One thing a phone asks Focal to do. Every answer carries the state
/// afterwards (`state`), so the phone always shows what the Mac has.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Op {
    /// Report the state; changes nothing.
    Status,
    /// A command in the `focal://` grammar: `toggle`, `peek/5`, `mono/toggle`.
    Cmd {
        cmd: String,
    },
    /// Set one setting, e.g. `gestures.sensitivity` to 7.
    Set {
        path: String,
        value: Value,
    },
    /// Put one card back to its defaults (`Settings::reset_card`).
    Reset {
        card: usize,
    },
    /// List the windows that could be pinned.
    Windows,
    /// Pin a window from that list, or unpin a pinned one.
    Pin {
        id: u64,
        pid: i32,
    },
    Unpin {
        id: u64,
    },
    /// Look for a new version now, quietly: the answer shows in the state.
    CheckUpdates,
    /// Guest Lock (ADR-038), as the panel's card does it: list the windows
    /// that could be added to the lock, add or take one out, open a
    /// browser's Guest window in place of its others, and lock. A phone can
    /// start a lock but never end one (`GuestLock::pauses_phone`).
    LockWindows,
    LockAdd {
        id: u64,
        pid: i32,
    },
    LockRemove {
        id: u64,
    },
    /// Open a Guest window of the browser one of the chosen windows
    /// belongs to (by that window: the state carries no process IDs).
    LockGuest {
        id: u64,
    },
    LockNow,
    /// A secret that pairs another place on this phone: Safari, the Home
    /// Screen app (`Phone::invite`).
    Invite,
    /// Remove this phone from the paired phones.
    Forget,
}

impl Op {
    /// Whether a phone may ask for this: `Err` says why not.
    pub(super) fn check(&self) -> Result<(), String> {
        match self {
            Op::Cmd { cmd } => {
                let request = remote::parse(cmd)?;
                if allowed(&request) {
                    Ok(())
                } else {
                    Err(format!("\"{cmd}\" can't be sent from a phone"))
                }
            }
            Op::Set { path, .. } if !PATHS.contains(&path.as_str()) => {
                Err(format!("\"{path}\" can't be changed from a phone"))
            }
            Op::Reset { card } if *card > 2 => Err("no such card".into()),
            _ => Ok(()),
        }
    }

    /// The request of a `Cmd`.
    pub fn request(&self) -> Option<Request> {
        match self {
            Op::Cmd { cmd } => remote::parse(cmd).ok(),
            _ => None,
        }
    }
}

/// Whether a phone may send `request`. A paired phone does what the panel
/// does. It may not quit Focal (nobody could start it again from a phone),
/// open the settings panel on a screen nobody may be watching, or turn the
/// phone remote off (that is done on the Mac, or by removing the phone).
pub fn allowed(request: &Request) -> bool {
    match request {
        Request::Status | Request::Peek(_) | Request::IgnoreFrontmost(_) => true,
        Request::Command(c) => matches!(
            c,
            Command::Toggle
                | Command::On
                | Command::Off
                | Command::IgnoreApp(_)
                | Command::UnignoreApp(_)
                | Command::PinFocused(_)
                | Command::TogglePinFocused
                | Command::UnpinAll
                | Command::CheckForUpdates
        ),
        Request::Edit(e) => !matches!(e, Edit::PhoneRemote(_)),
    }
}

/// The settings a phone may set: everything the panel edits. Not
/// `general.phone_remote`, and not `dark` (the dark look is edited as
/// `effect` while it is in use, as in the panel).
const PATHS: &[&str] = &[
    "general.start_enabled",
    "general.launch_at_login",
    "general.menu_bar_click",
    "general.dark_look",
    "general.reveal",
    "general.app_strip",
    "general.check_for_updates",
    "effect.blur",
    "effect.blur_free",
    "effect.tint",
    "effect.tint_opacity",
    "effect.monochrome",
    "effect.opacity",
    "effect.fade_ms",
    "effect.texture",
    "effect.texture_strength",
    "gradient.edge",
    "gradient.reach",
    "gradient.softness",
    "displays.mode",
    "gestures.shake_toggle",
    "gestures.shake_peek",
    "gestures.sensitivity",
    "gestures.reveal_desktop",
    "gestures.hide_on_file_drag",
    "gestures.corner_peek",
    "rules.ignored_apps",
    "rules.app_wide",
    "rules.groups",
    "hotkeys.toggle",
    "hotkeys.ignore_app",
    "hotkeys.settings",
    "hotkeys.pin",
    "guest_lock.strict",
    "guest_lock.time_limit",
];

/// The most ignored apps, groups, or apps in a group a phone may set, and
/// the longest app ID or group name.
const MAX_LIST: usize = 100;
const MAX_TEXT: usize = 200;

/// `view` (the settings as the panel edits them) with `path` set to
/// `value`. Numbers out of range are clamped later, as for the settings
/// file; a value of the wrong kind, an unknown colour or a shortcut that
/// can't be typed is refused.
pub fn apply_set(view: &Settings, path: &str, value: &Value) -> Result<Settings, String> {
    if !PATHS.contains(&path) {
        return Err(format!("\"{path}\" can't be changed from a phone"));
    }
    let (table, key) = path
        .split_once('.')
        .expect("every path has a table and a key");
    // Turned on, the dark look starts as a copy of the look in use.
    if path == "general.dark_look" {
        let on = value.as_bool().ok_or("expected true or false")?;
        let mut s = view.clone();
        s.set_dark_look(on);
        return Ok(s);
    }
    let mut all = serde_json::to_value(view).map_err(|e| e.to_string())?;
    all[table][key] = value.clone();
    let s: Settings =
        serde_json::from_value(all).map_err(|e| format!("that doesn't fit {path}: {e}"))?;
    match table {
        "effect" if key == "tint" => {
            parse_tint(&s.effect.tint)?;
        }
        "hotkeys" => {
            parse_hotkey(value.as_str().unwrap_or_default())?;
        }
        "guest_lock" if key == "time_limit" => {
            if !(0..=crate::settings::MAX_TIME_LIMIT).contains(&s.guest_lock.time_limit) {
                return Err("that time limit is out of range".into());
            }
        }
        "rules" => {
            let r = &s.rules;
            let long = |t: &String| t.len() > MAX_TEXT;
            if r.ignored_apps.len() > MAX_LIST
                || r.groups.len() > MAX_LIST
                || r.ignored_apps.iter().any(long)
                || r.groups
                    .iter()
                    .any(|g| long(&g.name) || g.apps.len() > MAX_LIST || g.apps.iter().any(long))
            {
                return Err("that list is too long".into());
            }
        }
        _ => {}
    }
    Ok(s)
}

/// What a phone is shown: the state, every setting as the panel edits it,
/// and what the adapter adds in `mac` (running apps, pinned windows,
/// names, the update on offer). `status` is `status::json`'s; the app in
/// front goes without its process ID.
pub fn state(status: &Value, view: &Settings, mac: Value) -> Value {
    let front = &status["frontmost"];
    let frontmost = if front.is_null() {
        Value::Null
    } else {
        json!({ "name": front["name"], "id": front["id"], "ignored": front["ignored"] })
    };
    json!({
        "status": {
            "version": status["version"],
            "state": status["state"],
            "enabled": status["enabled"],
            "description": status["description"],
            "bypass": status["bypass"],
            "blur_unavailable": status["blur_unavailable"],
            "frontmost": frontmost,
            "focused_pinned": status["focused_pinned"],
        },
        "settings": view,
        "mac": mac,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{Edge, Group, ScreenCorner};

    /// The box and MAC the phone page's JavaScript must produce and read.
    /// They come from Node's own `crypto` module (HMAC-SHA256), so they
    /// check both implementations.
    #[test]
    fn envelope_vectors() {
        let key = from_hex(&"cd".repeat(32)).unwrap();
        let plain = r#"{"op":"set","path":"effect.blur","value":40} — ünïcödé, longer than one 32-byte block"#;
        let (sealed, mac) = seal(
            &key,
            TO_MAC,
            "0102030405060708",
            1765000000000,
            plain.as_bytes(),
        );
        assert_eq!(
            sealed,
            "b694d2bd6579845ea21b284c9ca97351e95310812ec2492cba75aa029652c8dc6c1d4345420c844e440ed016ae04566c07b2ae174cd1e1b69e1001d4cdab91dbfeb500a4e9c7d220fa6f1000cdc0ac577a8ccfc4ddcdc80a7a22c2"
        );
        assert_eq!(
            mac,
            "9c61db854d1e9248b86515bceebcac57be4a9fc2fcd33ca47b2e8700122f94e6"
        );
        let back = open(
            &key,
            TO_MAC,
            "0102030405060708",
            1765000000000,
            &sealed,
            &mac,
        )
        .unwrap();
        assert_eq!(back, plain.as_bytes());
    }

    #[test]
    fn envelope_refuses_changes() {
        let key = [3u8; 32];
        let (sealed, mac) = seal(&key, TO_MAC, "ab", 7, b"{\"op\":\"status\"}");
        assert!(open(&key, TO_MAC, "ab", 7, &sealed, &mac).is_some());
        // Another counter, device, direction or key; a changed box.
        assert!(open(&key, TO_MAC, "ab", 8, &sealed, &mac).is_none());
        assert!(open(&key, TO_MAC, "ac", 7, &sealed, &mac).is_none());
        assert!(open(&key, TO_PHONE, "ab", 7, &sealed, &mac).is_none());
        assert!(open(&[4u8; 32], TO_MAC, "ab", 7, &sealed, &mac).is_none());
        let mut changed = sealed.clone();
        changed.replace_range(0..2, if &sealed[0..2] == "00" { "01" } else { "00" });
        assert!(open(&key, TO_MAC, "ab", 7, &changed, &mac).is_none());
        // The two directions use different keystreams.
        let (reply, _) = seal(&key, TO_PHONE, "ab", 7, b"{\"op\":\"status\"}");
        assert_ne!(reply, sealed);
    }

    fn op(text: &str) -> Result<Op, String> {
        let op: Op = serde_json::from_str(text).map_err(|e| e.to_string())?;
        op.check().map(|()| op)
    }

    #[test]
    fn ops_a_phone_may_send() {
        assert_eq!(op(r#"{"op":"status"}"#), Ok(Op::Status));
        assert_eq!(op(r#"{"op":"check-updates"}"#), Ok(Op::CheckUpdates));
        assert_eq!(
            op(r#"{"op":"pin","id":41,"pid":7}"#),
            Ok(Op::Pin { id: 41, pid: 7 })
        );
        for cmd in [
            "toggle",
            "on",
            "off",
            "peek/5",
            "blur/40",
            "mono/toggle",
            "ignore/toggle",
            "ignore/com.apple.Safari",
            "pin/toggle",
            "unpin/all",
            "check-updates",
            "auto-updates/off",
        ] {
            assert!(
                op(&format!(r#"{{"op":"cmd","cmd":"{cmd}"}}"#)).is_ok(),
                "{cmd}"
            );
        }
        for cmd in ["quit", "settings", "phone/off", "nonsense"] {
            assert!(
                op(&format!(r#"{{"op":"cmd","cmd":"{cmd}"}}"#)).is_err(),
                "{cmd}"
            );
        }
        assert!(op(r#"{"op":"set","path":"general.phone_remote","value":false}"#).is_err());
        assert!(op(r#"{"op":"set","path":"version","value":9}"#).is_err());
        assert!(op(r#"{"op":"reset","card":3}"#).is_err());
        assert!(op(r#"{"op":"launch-missiles"}"#).is_err());
        // Guest Lock, as the panel's card does it. Nothing can unlock.
        assert_eq!(op(r#"{"op":"lock-windows"}"#), Ok(Op::LockWindows));
        assert_eq!(op(r#"{"op":"lock-add","id":41,"pid":7}"#), Ok(Op::LockAdd { id: 41, pid: 7 }));
        assert_eq!(op(r#"{"op":"lock-remove","id":41}"#), Ok(Op::LockRemove { id: 41 }));
        assert_eq!(op(r#"{"op":"lock-guest","id":41}"#), Ok(Op::LockGuest { id: 41 }));
        assert_eq!(op(r#"{"op":"lock-now"}"#), Ok(Op::LockNow));
        assert!(op(r#"{"op":"unlock"}"#).is_err());
        assert!(op(r#"{"op":"cmd","cmd":"unlock"}"#).is_err());
    }

    #[test]
    fn sets_every_kind_of_setting() {
        let d = Settings::default();
        let set = |path: &str, value: Value| apply_set(&d, path, &value);
        assert_eq!(set("effect.blur", json!(40)).unwrap().effect.blur, 40);
        assert_eq!(
            set("gradient.edge", json!("top")).unwrap().gradient.edge,
            Edge::Top
        );
        assert_eq!(
            set("gestures.corner_peek", json!("bottom-right"))
                .unwrap()
                .gestures
                .corner_peek,
            ScreenCorner::BottomRight
        );
        assert!(
            !set("gestures.shake_toggle", json!(false))
                .unwrap()
                .gestures
                .shake_toggle
        );
        assert_eq!(
            set("effect.tint", json!("#ff8800")).unwrap().effect.tint,
            "#ff8800"
        );
        assert_eq!(
            set("hotkeys.pin", json!("ctrl+alt+cmd+k"))
                .unwrap()
                .hotkeys
                .pin,
            "ctrl+alt+cmd+k"
        );
        assert_eq!(set("hotkeys.pin", json!("")).unwrap().hotkeys.pin, "");
        assert!(set("guest_lock.strict", json!(true)).unwrap().guest_lock.strict);
        assert_eq!(set("guest_lock.time_limit", json!(60)).unwrap().guest_lock.time_limit, 60);
        let groups =
            json!([{ "name": "Coding", "apps": ["com.microsoft.VSCode", "com.google.Chrome"] }]);
        assert_eq!(
            set("rules.groups", groups).unwrap().rules.groups,
            vec![Group {
                name: "Coding".into(),
                apps: vec!["com.microsoft.VSCode".into(), "com.google.Chrome".into()]
            }]
        );
        assert_eq!(
            set("rules.ignored_apps", json!(["a.b"]))
                .unwrap()
                .rules
                .ignored_apps,
            vec!["a.b".to_string()]
        );
        // The dark look starts as a copy of the look in use.
        let mut look = d.clone();
        look.effect.blur = 77;
        let dark = apply_set(&look, "general.dark_look", &json!(true)).unwrap();
        assert!(dark.general.dark_look);
        assert_eq!(dark.dark.blur, 77);
        // Refused: the wrong kind, an unknown choice, colour or key, a
        // huge list, and settings a phone may not touch.
        for (path, value) in [
            ("effect.blur", json!("lots")),
            ("gradient.edge", json!("sideways")),
            ("effect.tint", json!("mauve-ish")),
            ("hotkeys.toggle", json!("f")),
            ("hotkeys.toggle", json!("ctrl+alt+nope")),
            ("rules.ignored_apps", json!(vec!["x"; MAX_LIST + 1])),
            ("rules.ignored_apps", json!(["y".repeat(MAX_TEXT + 1)])),
            ("general.phone_remote", json!(false)),
            ("dark.blur", json!(1)),
            ("version", json!(2)),
            ("general.dark_look", json!("yes")),
            ("guest_lock.time_limit", json!(-5)),
            ("guest_lock.time_limit", json!(crate::settings::MAX_TIME_LIMIT + 1)),
            ("guest_lock.strict", json!("yes")),
        ] {
            assert!(set(path, value.clone()).is_err(), "{path} = {value}");
        }
        // Every path in the list names a real setting.
        let all = serde_json::to_value(&d).unwrap();
        for path in PATHS {
            let (table, key) = path.split_once('.').unwrap();
            assert!(!all[table][key].is_null(), "{path}");
        }
    }

    #[test]
    fn state_has_no_process_ids() {
        let status = json!({
            "version": "1", "state": "on", "enabled": true, "description": "On", "bypass": null, "blur_unavailable": false,
            "frontmost": { "name": "Mail", "id": "com.apple.mail", "pid": 4242, "ignored": false },
            "focused_pinned": false, "pinned_windows": [9],
        });
        let s = state(&status, &Settings::default(), json!({ "apps": [] }));
        assert_eq!(s["status"]["frontmost"]["name"], "Mail");
        assert!(!s.to_string().contains("4242"));
        assert_eq!(
            s["settings"]["effect"]["blur"],
            Settings::default().effect.blur
        );
        assert_eq!(
            state(
                &json!({ "frontmost": null }),
                &Settings::default(),
                json!({})
            )["status"]["frontmost"],
            Value::Null
        );
    }
}

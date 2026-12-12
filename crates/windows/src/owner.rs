//! Verifying the owner for Guest Lock (ADR-038) with Windows Hello: the
//! system's own prompt (fingerprint, face, PIN), through
//! `UserConsentVerifier`. Focal learns yes or no, never a secret.
//!
//! Spike S12 (`spikes/guest-lock-windows/RESULT.md`, finding 3):
//! - the prompt is a topmost CredentialUIBroker window, above the blur;
//! - it centres on the window it is asked for, so that is a 1×1 invisible
//!   window of ours at the centre of the display with the pointer;
//! - fingerprint (and face) only work when the prompt has focus, so that
//!   window must be able to take the foreground, and is given it first.
//!   Windows lets us: the click that asked was input to our process.

use std::cell::Cell;
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};

use focal_core::lock::Proof;
use windows::Security::Credentials::UI::{UserConsentVerificationResult, UserConsentVerifier, UserConsentVerifierAvailability};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint};
use windows::Win32::System::WinRT::{IUserConsentVerifierInterop, RO_INIT_MULTITHREADED, RoInitialize};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, Result, w};
use windows_future::IAsyncOperation;

const CLASS: PCWSTR = w!("FocalOwnerPrompt");

/// What the guest may see: it says who the prompt is for and what Cancel does.
const MESSAGE: &str = "Focal is locked to a window (Guest Lock). Only this PC's owner can unlock it; Cancel goes back to that window.";

thread_local! {
    static OWNER: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) };
}

unsafe extern "system" fn owner_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// Make the prompt's owner window (once, on the main thread).
pub fn init(instance: HINSTANCE) -> Result<()> {
    let wc = WNDCLASSW { lpfnWndProc: Some(owner_proc), hInstance: instance, lpszClassName: CLASS, ..Default::default() };
    if unsafe { RegisterClassW(&wc) } == 0 {
        return Err(windows::core::Error::from_thread());
    }
    // Activatable (no WS_EX_NOACTIVATE), but invisible: layered at alpha 0.
    let hwnd = unsafe {
        CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TOPMOST, CLASS, w!("Focal"), WS_POPUP, 0, 0, 1, 1, None, None, Some(instance), None)?
    };
    unsafe { SetLayeredWindowAttributes(hwnd, COLORREF(0), 0, LWA_ALPHA)? };
    OWNER.set(hwnd);
    Ok(())
}

/// The last answer to "is Windows Hello set up?": unknown, yes or no.
static HELLO: AtomicU8 = AtomicU8::new(UNKNOWN);
const UNKNOWN: u8 = 0;
const YES: u8 = 1;
const NO: u8 = 2;

/// Whether Windows Hello can verify the owner: it is set up, with a PIN at
/// least. Without it there is no prompt, so a lock would have only Win+L
/// and signing back in to end it.
///
/// Asking Windows takes a moment, so a yes is remembered and checked again
/// in the background for next time; a no or no answer yet is asked now, so
/// Hello set up since is seen at once.
pub fn can_verify() -> bool {
    if HELLO.load(Relaxed) == YES {
        check_soon();
        return true;
    }
    ask_windows()
}

/// Ask Windows in the background (at start, and after each yes).
pub fn check_soon() {
    let _ = std::thread::Builder::new().name("focal-hello-check".into()).spawn(|| {
        hello_set_up();
    });
}

/// Ask Windows whether Hello is set up, now (for the settings window,
/// off its UI thread).
pub fn hello_set_up() -> bool {
    let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
    ask_windows()
}

fn ask_windows() -> bool {
    let available = UserConsentVerifier::CheckAvailabilityAsync().and_then(|op| op.join());
    let yes = match available {
        Ok(a) if a == UserConsentVerifierAvailability::Available => true,
        Ok(a) => {
            log::info!("Windows Hello: not available ({})", availability_name(a));
            false
        }
        Err(e) => {
            log::warn!("Windows Hello: could not ask ({e})");
            false
        }
    };
    HELLO.store(if yes { YES } else { NO }, Relaxed);
    yes
}

fn availability_name(a: UserConsentVerifierAvailability) -> &'static str {
    match a {
        UserConsentVerifierAvailability::DeviceNotPresent => "no device",
        UserConsentVerifierAvailability::NotConfiguredForUser => "not set up for this user",
        UserConsentVerifierAvailability::DisabledByPolicy => "turned off by policy",
        UserConsentVerifierAvailability::DeviceBusy => "busy",
        _ => "unknown",
    }
}

/// What the prompt's answer means for the lock. Anything but a yes or a
/// no (busy, not set up, cancelled) is a Cancel: the lock stays.
fn proof(result: UserConsentVerificationResult) -> Proof {
    match result {
        UserConsentVerificationResult::Verified => Proof::Verified,
        UserConsentVerificationResult::RetriesExhausted => Proof::Failed,
        _ => Proof::Cancelled,
    }
}

/// Show Windows Hello's prompt, centred on the display with the pointer.
/// The answer is posted to `notify` as `message`, with the `Proof` in
/// `wParam` (0 verified, 1 failed, 2 cancelled; see `decode`).
pub fn verify(notify: HWND, message: u32) {
    let owner = OWNER.get();
    let asked = if owner.is_invalid() {
        Err(windows::core::Error::new(windows::core::HRESULT(-1), "no prompt window"))
    } else {
        centre_on_pointer(owner);
        request(owner)
    };
    let notify = notify.0 as isize;
    let post = move |p: Proof| unsafe {
        let _ = PostMessageW(Some(HWND(notify as *mut _)), message, WPARAM(encode(p)), LPARAM(0));
    };
    match asked {
        Ok(op) => {
            std::thread::spawn(move || {
                let answer = op.join().map(proof).unwrap_or_else(|e| {
                    log::warn!("Windows Hello: the prompt failed ({e})");
                    Proof::Cancelled
                });
                post(answer);
            });
        }
        Err(e) => {
            log::warn!("Windows Hello: could not show the prompt ({e})");
            post(Proof::Cancelled);
        }
    }
}

/// Hide the prompt's owner window again (after the answer).
pub fn done() {
    let owner = OWNER.get();
    if !owner.is_invalid() {
        unsafe {
            let _ = ShowWindow(owner, SW_HIDE);
        }
    }
}

fn centre_on_pointer(owner: HWND) {
    let mut at = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut at);
        let m = MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(m, &mut info);
        let r = info.rcWork;
        let _ = SetWindowPos(owner, Some(HWND_TOPMOST), (r.left + r.right) / 2, (r.top + r.bottom) / 2, 1, 1, SWP_SHOWWINDOW);
        // The prompt takes focus from its owner; fingerprint and face
        // only listen while it has it (S12).
        if !SetForegroundWindow(owner).as_bool() {
            log::debug!("Windows Hello: the prompt's window could not take the foreground; fingerprint may not work");
        }
    }
}

fn request(owner: HWND) -> Result<IAsyncOperation<UserConsentVerificationResult>> {
    let interop = windows::core::factory::<UserConsentVerifier, IUserConsentVerifierInterop>()?;
    unsafe { interop.RequestVerificationForWindowAsync(owner, &HSTRING::from(MESSAGE)) }
}

pub fn encode(p: Proof) -> usize {
    match p {
        Proof::Verified => 0,
        Proof::Failed => 1,
        Proof::Cancelled => 2,
    }
}

pub fn decode(w: usize) -> Proof {
    match w {
        0 => Proof::Verified,
        1 => Proof::Failed,
        _ => Proof::Cancelled,
    }
}

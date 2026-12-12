//! Q3: Windows Hello through `UserConsentVerifier`, for a window of ours
//! (`IUserConsentVerifierInterop`, as Bitwarden does). It verifies the
//! signed-in user by face, fingerprint or PIN; Focal sees no secret.

use std::time::Instant;

use windows::Security::Credentials::UI::{UserConsentVerificationResult, UserConsentVerifier, UserConsentVerifierAvailability};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::WinRT::IUserConsentVerifierInterop;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, w};
use windows_future::IAsyncOperation;

use crate::log;

/// Whether Hello can be asked, in words.
pub fn availability() -> String {
    std::thread::spawn(|| match UserConsentVerifier::CheckAvailabilityAsync().and_then(|op| op.join()) {
        Ok(UserConsentVerifierAvailability::Available) => "available".into(),
        Ok(UserConsentVerifierAvailability::DeviceNotPresent) => "no Hello device".into(),
        Ok(UserConsentVerifierAvailability::NotConfiguredForUser) => "not set up for this user".into(),
        Ok(UserConsentVerifierAvailability::DisabledByPolicy) => "disabled by policy".into(),
        Ok(UserConsentVerifierAvailability::DeviceBusy) => "device busy".into(),
        Ok(other) => format!("unknown ({})", other.0),
        Err(e) => format!("unknown ({e})"),
    })
    .join()
    .unwrap_or_else(|_| "unknown (panicked)".into())
}

pub fn result_name(code: i32) -> &'static str {
    match UserConsentVerificationResult(code) {
        UserConsentVerificationResult::Verified => "Verified",
        UserConsentVerificationResult::DeviceNotPresent => "DeviceNotPresent",
        UserConsentVerificationResult::NotConfiguredForUser => "NotConfiguredForUser",
        UserConsentVerificationResult::DisabledByPolicy => "DisabledByPolicy",
        UserConsentVerificationResult::DeviceBusy => "DeviceBusy",
        UserConsentVerificationResult::RetriesExhausted => "RetriesExhausted",
        UserConsentVerificationResult::Canceled => "Canceled",
        _ if code == -1 => "failed",
        _ => "unknown",
    }
}

/// Ask Hello for `owner`; post `message` to `notify` with the result
/// (`UserConsentVerificationResult`, or -1) in `wParam`.
pub fn ask(owner: HWND, notify: HWND, message: u32) -> windows::core::Result<()> {
    let interop = windows::core::factory::<UserConsentVerifier, IUserConsentVerifierInterop>()?;
    let op: IAsyncOperation<UserConsentVerificationResult> =
        unsafe { interop.RequestVerificationForWindowAsync(owner, &HSTRING::from("Unlock the guest lock (Focal spike S12)")) }?;
    let notify = notify.0 as isize;
    std::thread::spawn(move || {
        let code = op.join().map(|r| r.0).unwrap_or(-1);
        unsafe {
            let _ = PostMessageW(Some(HWND(notify as *mut _)), message, WPARAM(code as u32 as usize), LPARAM(0));
        }
    });
    Ok(())
}

const WM_RESULT: u32 = WM_APP + 1;

/// `hello`: availability, then the prompt for an ordinary window of ours.
pub fn standalone() -> windows::core::Result<()> {
    log!("Windows Hello: {}", availability());
    unsafe extern "system" fn proc_(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        if msg == WM_RESULT {
            log!("answer: {} ", result_name(w.0 as u32 as i32));
            unsafe { PostQuitMessage(0) };
            return LRESULT(0);
        }
        unsafe { DefWindowProcW(hwnd, msg, w, l) }
    }
    let instance = unsafe { GetModuleHandleW(None)? };
    let class = w!("S12Hello");
    let wc = WNDCLASSW { lpfnWndProc: Some(proc_), hInstance: instance.into(), lpszClassName: class, ..Default::default() };
    unsafe { RegisterClassW(&wc) };
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!("S12: Windows Hello test"),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            200,
            200,
            500,
            300,
            None,
            None,
            Some(instance.into()),
            None,
        )?
    };
    let asked = Instant::now();
    ask(hwnd, hwnd, WM_RESULT)?;
    log!("asked; answer the prompt (or cancel it)");
    unsafe {
        SetTimer(Some(hwnd), 1, 120_000, None);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            if msg.message == WM_TIMER && msg.hwnd == hwnd && msg.wParam.0 == 1 {
                log!("no answer in 2 minutes");
                break;
            }
            DispatchMessageW(&msg);
        }
    }
    log!("after {:.1} s", asked.elapsed().as_secs_f64());
    Ok(())
}

//! Failing closed (ADR-038): during a guest lock a small helper,
//! `focal-guard.exe`, watches Focal, and Focal watches it. If either ends
//! without the other saying goodbye, the PC is locked (`LockWorkStation`,
//! which needs no rights), so ending Focal from Task Manager doesn't end
//! the lock: it puts up Windows' sign-in screen instead.
//!
//! As spike S12 found (`spikes/guest-lock-windows/RESULT.md`, finding 9):
//! - the helper must be Explorer's child, not Focal's: Task Manager's End
//!   task ends a process with the ones it started;
//! - it needs a name of its own (its own exe and description), or the
//!   person ending the lock can't tell the two apart;
//! - either side noticed the other gone within 1–4 ms.
//!
//! Ending both at the same moment ends the lock without locking the PC, as
//! on the Mac: a privacy lock, not a security boundary.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Shutdown::LockWorkStation;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId};
use windows::core::{HSTRING, PWSTR, Result};

/// The helper's program, next to focal.exe.
const GUARD_EXE: &str = "focal-guard.exe";

/// Set by Focal when a lock ends normally: the helper ends without locking.
fn goodbye_name(pid: u32) -> HSTRING {
    HSTRING::from(format!("Local\\FocalLockGuard-{pid}"))
}

fn error(text: &str) -> windows::core::Error {
    windows::core::Error::new(windows::core::HRESULT(0x8000_4005_u32 as i32), text)
}

/// The helper, as Focal holds it during a lock.
pub struct Guard {
    goodbye: HANDLE,
    /// Set before the goodbye, so Focal's own watch doesn't lock the PC
    /// when the helper ends as asked.
    ending: Arc<AtomicBool>,
}

impl Guard {
    /// Start the helper under Explorer, and watch it: if it ends first,
    /// lock the PC.
    pub fn start() -> Result<Guard> {
        let me = std::process::id();
        let goodbye = unsafe { CreateEventW(None, true, false, &goodbye_name(me))? };
        let (helper, pid) = match spawn_under_explorer(me) {
            Ok(h) => h,
            Err(e) => {
                unsafe {
                    let _ = CloseHandle(goodbye);
                }
                return Err(e);
            }
        };
        log::info!("guest lock: {GUARD_EXE} started (pid {pid}): if Focal is ended, it locks the PC");
        let ending = Arc::new(AtomicBool::new(false));
        let watching = ending.clone();
        let helper = helper.0 as isize;
        std::thread::Builder::new()
            .name("focal-guard-watch".into())
            .spawn(move || {
                let helper = HANDLE(helper as *mut _);
                unsafe { WaitForSingleObject(helper, INFINITE) };
                if !watching.load(SeqCst) {
                    log::warn!("guest lock: {GUARD_EXE} was ended during the lock; locking the PC");
                    lock_pc();
                }
                unsafe {
                    let _ = CloseHandle(helper);
                }
            })
            .map_err(|e| error(&e.to_string()))?;
        Ok(Guard { goodbye, ending })
    }

    /// The lock ended normally: the helper ends without locking.
    pub fn end(self) {
        self.ending.store(true, SeqCst);
        unsafe {
            let _ = SetEvent(self.goodbye);
            let _ = CloseHandle(self.goodbye);
        }
    }
}

fn lock_pc() {
    if let Err(e) = unsafe { LockWorkStation() } {
        log::error!("guest lock: could not lock the PC ({e})");
    }
}

/// Start `focal-guard.exe <pid>` with Explorer as its parent.
fn spawn_under_explorer(me: u32) -> Result<(HANDLE, u32)> {
    let exe = std::env::current_exe().map_err(|e| error(&e.to_string()))?.with_file_name(GUARD_EXE);
    if !exe.exists() {
        return Err(error(&format!("{} is missing", exe.display())));
    }
    let mut explorer = 0u32;
    unsafe { GetWindowThreadProcessId(GetShellWindow(), Some(&mut explorer)) };
    if explorer == 0 {
        return Err(error("Explorer isn't running"));
    }
    let parent = unsafe { OpenProcess(PROCESS_CREATE_PROCESS, false, explorer)? };
    let mut command: Vec<u16> = format!("\"{}\" {me}", exe.display()).encode_utf16().chain([0]).collect();
    let mut size = 0usize;
    unsafe {
        let _ = InitializeProcThreadAttributeList(None, 1, None, &mut size);
    }
    let mut buffer = vec![0u8; size];
    let list = LPPROC_THREAD_ATTRIBUTE_LIST(buffer.as_mut_ptr().cast());
    let started = (|| unsafe {
        InitializeProcThreadAttributeList(Some(list), 1, None, &mut size)?;
        let made = (|| {
            UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_PARENT_PROCESS as usize,
                Some(std::ptr::from_ref(&parent).cast()),
                size_of::<HANDLE>(),
                None,
                None,
            )?;
            let mut si = STARTUPINFOEXW::default();
            si.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
            si.lpAttributeList = list;
            let mut pi = PROCESS_INFORMATION::default();
            CreateProcessW(
                None,
                Some(PWSTR(command.as_mut_ptr())),
                None,
                None,
                false,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW,
                None,
                None,
                &si.StartupInfo,
                &mut pi,
            )?;
            let _ = CloseHandle(pi.hThread);
            Ok((pi.hProcess, pi.dwProcessId))
        })();
        DeleteProcThreadAttributeList(list);
        made
    })();
    unsafe {
        let _ = CloseHandle(parent);
    }
    started
}

/// The helper itself (`focal-guard.exe <focal pid>`): wait for Focal to
/// say goodbye or to end. Ended without a goodbye: lock the PC. Returns
/// the exit code.
pub fn run(args: &[String]) -> i32 {
    let Some(pid) = args.first().and_then(|a| a.parse::<u32>().ok()) else {
        log::error!("{GUARD_EXE}: started without Focal's process id; it is started by Focal during a guest lock");
        return 2;
    };
    let focal = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) };
    let goodbye = unsafe { OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, false, &goodbye_name(pid)) };
    let (Ok(focal), Ok(goodbye)) = (focal, goodbye) else {
        // Focal is gone already, or it isn't Focal: nothing to guard.
        log::warn!("{GUARD_EXE}: Focal (pid {pid}) isn't there to watch");
        return 1;
    };
    let which = unsafe { WaitForMultipleObjects(&[focal, goodbye], false, INFINITE) };
    if which == WAIT_OBJECT_0 && unsafe { WaitForSingleObject(goodbye, 0) } != WAIT_OBJECT_0 {
        log::warn!("guest lock: Focal was ended during the lock; {GUARD_EXE} is locking the PC");
        lock_pc();
    }
    unsafe {
        let _ = CloseHandle(focal);
        let _ = CloseHandle(goodbye);
    }
    0
}

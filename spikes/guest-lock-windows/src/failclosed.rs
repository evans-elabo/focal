//! Q6: fail closed. A helper process watches Focal; if Focal dies without
//! saying goodbye (a named event), the helper locks the PC
//! (`LockWorkStation`, public, no rights). Focal watches the helper the
//! same way. Times are wall-clock milliseconds, so the two processes'
//! lines line up.
//!
//! The helper is started as Explorer's child, not ours: Task Manager's
//! End task (Processes tab) ends a process with the ones it started, which
//! took the helper down with us in run B. Inherited handles then come from
//! Explorer, so the helper writes its lines to `helper.log` by the exe.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use std::io::Write;

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::UI::WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId};
use windows::core::PWSTR;
use windows::Win32::System::Shutdown::LockWorkStation;
use windows::Win32::System::Threading::*;
use windows::core::HSTRING;

use crate::log;

pub fn now_ms() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
}

fn event_name(pid: u32) -> HSTRING {
    HSTRING::from(format!("Local\\FocalS12Clean-{pid}"))
}

fn lock_pc(who: &str, mode: &str, out: &mut dyn FnMut(String)) {
    if mode == "lock" {
        let r = unsafe { LockWorkStation() };
        out(format!("{who}: LockWorkStation at {} ms: {:?}", now_ms(), r));
    } else {
        out(format!("{who}: would lock the PC now ({} ms; dry run)", now_ms()));
    }
}

fn helper_log_path() -> std::path::PathBuf {
    std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("helper.log"))).unwrap_or_else(|| "helper.log".into())
}

/// Start `exe helper <pid> <mode>` with Explorer as its parent. Returns the
/// process handle and pid.
fn spawn_under_explorer(me: u32, mode: &str) -> windows::core::Result<(HANDLE, u32)> {
    let shell = unsafe { GetShellWindow() };
    let mut explorer = 0u32;
    unsafe { GetWindowThreadProcessId(shell, Some(&mut explorer)) };
    if explorer == 0 {
        return Err(windows::core::Error::new(windows::core::HRESULT(-1), "no shell window (Explorer not running?)"));
    }
    let parent = unsafe { OpenProcess(PROCESS_CREATE_PROCESS, false, explorer)? };
    let exe = std::env::current_exe().map_err(|e| windows::core::Error::new(windows::core::HRESULT(-1), e.to_string()))?;
    // A name of its own, so Task Manager tells the two apart.
    let guard = exe.with_file_name("s12-guard.exe");
    let exe = match std::fs::copy(&exe, &guard) {
        Ok(_) => guard,
        Err(_) => exe,
    };
    let mut cmd: Vec<u16> = format!("\"{}\" helper {me} {mode}", exe.display()).encode_utf16().chain([0]).collect();
    let mut size = 0usize;
    unsafe {
        let _ = InitializeProcThreadAttributeList(None, 1, None, &mut size);
    }
    let mut buf = vec![0u8; size];
    let list = LPPROC_THREAD_ATTRIBUTE_LIST(buf.as_mut_ptr() as *mut _);
    let result = (|| unsafe {
        InitializeProcThreadAttributeList(Some(list), 1, None, &mut size)?;
        UpdateProcThreadAttribute(
            list,
            0,
            PROC_THREAD_ATTRIBUTE_PARENT_PROCESS as usize,
            Some(&parent as *const HANDLE as *const _),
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
            Some(PWSTR(cmd.as_mut_ptr())),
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
    unsafe {
        DeleteProcThreadAttributeList(list);
        let _ = CloseHandle(parent);
    }
    result
}

pub struct Helper {
    event: HANDLE,
    clean: Arc<AtomicBool>,
}

impl Helper {
    /// Start the helper; lock the PC (per `mode`) if it dies first.
    pub fn spawn(mode: &str) -> windows::core::Result<Helper> {
        let me = std::process::id();
        let event = unsafe { CreateEventW(None, true, false, &event_name(me))? };
        let (child, pid) = spawn_under_explorer(me, mode)?;
        log!("fail-closed helper started under Explorer (pid {pid}, {mode}); its lines go to {}", helper_log_path().display());
        let clean = Arc::new(AtomicBool::new(false));
        let watching = clean.clone();
        let mode = mode.to_string();
        let child = child.0 as isize;
        std::thread::spawn(move || {
            let child = HANDLE(child as *mut _);
            unsafe { WaitForSingleObject(child, INFINITE) };
            if !watching.load(SeqCst) {
                log!("the helper died at {} ms", now_ms());
                lock_pc("focal", &mode, &mut |line| log!("{line}"));
            }
            unsafe {
                let _ = CloseHandle(child);
            }
        });
        Ok(Helper { event, clean })
    }

    /// Say goodbye: the helper ends without locking.
    pub fn clean(&self) {
        self.clean.store(true, SeqCst);
        unsafe {
            let _ = SetEvent(self.event);
        }
    }
}

/// The helper: `helper <focal pid> dry|lock`. Writes to `helper.log`.
pub fn helper(rest: &[String]) -> windows::core::Result<()> {
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(helper_log_path()).ok();
    let mut out = |line: String| {
        if let Some(f) = file.as_mut() {
            let _ = writeln!(f, "{} {line}", now_ms());
        }
    };
    let pid: u32 = rest.first().and_then(|s| s.parse().ok()).unwrap_or(0);
    let mode = rest.get(1).map(String::as_str).unwrap_or("dry");
    out(format!("helper: watching Focal pid {pid} ({mode})"));
    let parent = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid)? };
    let event = unsafe { OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, false, &event_name(pid))? };
    let which = unsafe { WaitForMultipleObjects(&[parent, event], false, INFINITE) };
    if which == WAIT_OBJECT_0 {
        // The parent ended. Did it say goodbye just before?
        if unsafe { WaitForSingleObject(event, 0) } == WAIT_OBJECT_0 {
            out("helper: Focal ended cleanly".into());
        } else {
            out(format!("helper: Focal died, noticed at {} ms", now_ms()));
            lock_pc("helper", mode, &mut out);
        }
    } else {
        out("helper: Focal said goodbye".into());
    }
    unsafe {
        let _ = CloseHandle(parent);
        let _ = CloseHandle(event);
    }
    Ok(())
}

/// `failclosed dry|lock [--clean]`: start the helper, wait 3 s, then end
/// cleanly or kill ourselves.
pub fn run(rest: &[String]) -> windows::core::Result<()> {
    let mode = rest.first().map(String::as_str).unwrap_or("dry");
    let clean = rest.iter().any(|a| a == "--clean");
    let helper = Helper::spawn(mode)?;
    std::thread::sleep(Duration::from_secs(3));
    if clean {
        helper.clean();
        log!("ending cleanly");
        std::thread::sleep(Duration::from_millis(500));
        return Ok(());
    }
    log!("killing myself at {} ms", now_ms());
    unsafe {
        let _ = TerminateProcess(GetCurrentProcess(), 9);
    }
    Ok(())
}

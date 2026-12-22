//! Small shared helpers (home directory, C-string decoding).

use std::ffi::{c_char, CStr};

/// The current user's home directory, resolved once and cached.
/// `$HOME` is not trustworthy in every process context, so ask the system
/// with the reentrant `getpwuid_r`.
pub(crate) fn home_dir() -> &'static str {
    static HOME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    HOME.get_or_init(|| {
        unsafe {
            let mut pwd: libc::passwd = std::mem::zeroed();
            let mut buf = [0u8; 4096];
            let mut result: *mut libc::passwd = std::ptr::null_mut();
            let rc = libc::getpwuid_r(
                libc::getuid(),
                &mut pwd,
                buf.as_mut_ptr() as *mut libc::c_char,
                buf.len(),
                &mut result,
            );
            if rc == 0 && !result.is_null() && !pwd.pw_dir.is_null() {
                if let Ok(s) = CStr::from_ptr(pwd.pw_dir).to_str() {
                    return s.to_string();
                }
            }
        }
        std::env::var("HOME").unwrap_or_default()
    })
}

pub(crate) unsafe fn cstr<'a>(p: *const c_char) -> Option<&'a str> {
    if p.is_null() {
        None
    } else {
        CStr::from_ptr(p).to_str().ok()
    }
}

pub(crate) fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(target_os = "macos")]
pub(crate) fn process_identity(pid: i32) -> Option<(i64, i64)> {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    let got = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr() as *mut libc::c_void,
            size,
        )
    };
    if got != size {
        return None;
    }
    let info = unsafe { info.assume_init() };
    if info.pbi_pid != pid as u32 {
        return None;
    }
    let started = (info.pbi_start_tvsec as i64) * 1_000_000 + info.pbi_start_tvusec as i64;
    Some((i64::from(pid), started))
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn process_identity(pid: i32) -> Option<(i64, i64)> {
    if unsafe { libc::kill(pid, 0) } == 0 {
        Some((i64::from(pid), 0))
    } else {
        None
    }
}

/// PID plus process start time (microseconds) for the current process.
pub(crate) fn current_process_identity() -> Option<(i64, i64)> {
    let pid = i32::try_from(std::process::id()).ok()?;
    process_identity(pid)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OwnerLiveness {
    Alive,
    Dead,
    /// Legacy/NULL owner, or the OS could not answer; never treat as dead
    /// without a grace check.
    Unknown,
}

/// Tri-state owner check: only `Dead` is certain (ESRCH or a reused PID with
/// a different start time). `Unknown` must not trigger immediate reclamation.
pub(crate) fn owner_liveness(pid: Option<i64>, started: Option<i64>) -> OwnerLiveness {
    let (Some(pid), Some(started)) = (pid, started) else {
        return OwnerLiveness::Unknown;
    };
    let Ok(pid) = i32::try_from(pid) else {
        return OwnerLiveness::Unknown;
    };
    let kill = unsafe { libc::kill(pid, 0) };
    if kill != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
        return OwnerLiveness::Dead;
    }
    match process_identity(pid) {
        Some((actual_pid, actual_start)) if actual_pid == i64::from(pid) => {
            if actual_start == started {
                OwnerLiveness::Alive
            } else {
                OwnerLiveness::Dead
            }
        }
        Some(_) => OwnerLiveness::Dead,
        None => OwnerLiveness::Unknown,
    }
}

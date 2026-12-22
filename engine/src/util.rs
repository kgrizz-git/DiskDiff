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

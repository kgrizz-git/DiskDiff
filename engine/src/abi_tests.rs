//! C ABI tests (kept out of lib.rs for the file-size policy).

use super::*;

use std::ffi::CString;

#[test]
fn bad_pointers_return_errors() {
    assert_eq!(
        unsafe {
            diskscan_scan_start(
                std::ptr::null(),
                Some(dummy_cb),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        },
        -1
    );
    assert_eq!(unsafe { diskscan_scan_cancel(std::ptr::null_mut()) }, -1);
    assert_eq!(
        unsafe { diskscan_recent_issues(std::ptr::null_mut(), std::ptr::null_mut(), 0) },
        -1
    );
    assert_eq!(
        unsafe { diskscan_run_issues(std::ptr::null_mut(), 1, std::ptr::null_mut(), 0) },
        -1
    );
    assert_eq!(
        unsafe { diskscan_scan_wait(std::ptr::null_mut(), std::ptr::null_mut()) },
        -1
    );
    unsafe { diskscan_scan_free(std::ptr::null_mut()) };
}

extern "C" fn dummy_cb(_: *const DiskEntry, _: usize, _: *mut c_void) -> c_int {
    0
}

#[test]
fn bad_roots_return_errors() {
    let mut out: *mut ScanHandle = std::ptr::null_mut();
    let opts = DiskOptions {
        root: std::ptr::null(),
        threads: 1,
        prune_mounts: 1,
        ..DiskOptions::default()
    };
    assert_eq!(
        unsafe { diskscan_scan_start(&opts, Some(dummy_cb), std::ptr::null_mut(), &mut out) },
        -1
    );
    // Invalid UTF-8 root (0xff is not a NUL, so the C string is valid).
    let bad = CString::new(vec![0x66u8, 0xff]).unwrap();
    let opts = DiskOptions {
        root: bad.as_ptr(),
        threads: 1,
        prune_mounts: 1,
        ..DiskOptions::default()
    };
    assert_eq!(
        unsafe { diskscan_scan_start(&opts, Some(dummy_cb), std::ptr::null_mut(), &mut out) },
        -2
    );
}

#[test]
fn wait_twice_is_an_error() {
    let dir = std::env::temp_dir().join(format!("diskscan-wait-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let root = CString::new(dir.to_str().unwrap()).unwrap();
    let opts = DiskOptions {
        root: root.as_ptr(),
        threads: 1,
        prune_mounts: 1,
        ..DiskOptions::default()
    };
    let mut handle: *mut ScanHandle = std::ptr::null_mut();
    assert_eq!(
        unsafe { diskscan_scan_start(&opts, Some(dummy_cb), std::ptr::null_mut(), &mut handle) },
        0
    );
    let mut stats = DiskStats::default();
    assert_eq!(unsafe { diskscan_scan_wait(handle, &mut stats) }, 0);
    assert_eq!(unsafe { diskscan_scan_wait(handle, &mut stats) }, -1);
    unsafe { diskscan_scan_free(handle) };
    let _ = std::fs::remove_dir_all(&dir);
}

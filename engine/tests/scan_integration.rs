//! Integration tests for the scan engine and its C ABI.

use std::ffi::{c_void, CString};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use diskscan::scan::{scan, ScanOptions};
use diskscan::{
    diskscan_scan_free, diskscan_scan_start, diskscan_scan_wait, DiskEntry, DiskOptions, DiskStats,
};

fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../tmp/engine-tests")
        .join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn counts_tree_and_dedupes_hardlinks() {
    let dir = scratch("tree");
    fs::write(dir.join("a.bin"), vec![0u8; 4096]).unwrap();
    fs::write(dir.join("b.bin"), vec![0u8; 8192]).unwrap();
    fs::create_dir(dir.join("sub")).unwrap();
    fs::write(dir.join("sub/c.bin"), vec![0u8; 1234]).unwrap();
    fs::hard_link(dir.join("a.bin"), dir.join("a-link.bin")).unwrap();
    std::os::unix::fs::symlink(dir.join("a.bin"), dir.join("a-sym")).unwrap();

    let opts = ScanOptions {
        root: dir.clone(),
        threads: 4,
        stay_on_device: true,
    };
    let stats = scan(&opts, Arc::new(AtomicBool::new(false)), |_e| {});
    assert_eq!(stats.entries, 6); // a, b, sub, sub/c, a-link, a-sym
    assert_eq!(stats.files, 4);
    assert_eq!(stats.dirs, 1);
    assert_eq!(stats.symlinks, 1);
    assert_eq!(stats.hardlinks_deduped, 1);
    assert!(stats.ondisk_deduped < stats.ondisk_bytes);
    assert!(stats.complete);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn cancels_from_callback() {
    let dir = scratch("cancel");
    for i in 0..200 {
        fs::write(dir.join(format!("f{i}")), b"x").unwrap();
    }
    let cancel = Arc::new(AtomicBool::new(false));
    let c = Arc::clone(&cancel);
    let seen = Arc::new(AtomicU64::new(0));
    let s = Arc::clone(&seen);
    let opts = ScanOptions {
        root: dir.clone(),
        threads: 2,
        stay_on_device: true,
    };
    let stats = scan(&opts, cancel, move |_e| {
        if s.fetch_add(1, Ordering::Relaxed) + 1 >= 10 {
            c.store(true, Ordering::Relaxed);
        }
    });
    assert!(stats.cancelled);
    assert!(!stats.complete);
    assert!(seen.load(Ordering::Relaxed) < 200);
    fs::remove_dir_all(&dir).unwrap();
}

struct Ctx {
    n: u64,
    bytes: u64,
}

extern "C" fn on_batch(entries: *const DiskEntry, n: usize, user: *mut c_void) -> i32 {
    let ctx = unsafe { &mut *(user as *mut Ctx) };
    for i in 0..n {
        let e = unsafe { &*entries.add(i) };
        assert!(!e.path.is_null());
        ctx.n += 1;
        ctx.bytes += e.size_ondisk;
    }
    0
}

#[test]
fn c_abi_streams_batches() {
    let dir = scratch("abi");
    fs::write(dir.join("x"), b"hello").unwrap();
    let root = CString::new(dir.to_str().unwrap()).unwrap();
    let opts = DiskOptions {
        root: root.as_ptr(),
        threads: 2,
        stay_on_device: 1,
    };
    let mut ctx = Ctx { n: 0, bytes: 0 };
    let mut handle = std::ptr::null_mut();
    let rc = unsafe {
        diskscan_scan_start(
            &opts,
            on_batch,
            &mut ctx as *mut Ctx as *mut c_void,
            &mut handle,
        )
    };
    assert_eq!(rc, 0);
    let mut stats = DiskStats::default();
    assert_eq!(unsafe { diskscan_scan_wait(handle, &mut stats) }, 0);
    unsafe { diskscan_scan_free(handle) };
    assert_eq!(stats.entries, 1);
    assert_eq!(ctx.n, 1);
    assert!(ctx.bytes > 0);
    fs::remove_dir_all(&dir).unwrap();
}

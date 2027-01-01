//! Detach only a disposable mounted fixture, tolerating an asynchronous eject.
//! Test assertions still require a real mount before scanning.

use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::Duration;

/// HFS+ test images are separate devices from the directory they mount on.
/// A missing mount point or a directory back on its parent's device is gone.
fn mounted_device(path: &Path) -> io::Result<Option<u64>> {
    let md = match fs::metadata(path) {
        Ok(md) => md,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("fixture mount has no parent"))?;
    let parent_dev = fs::metadata(parent)?.dev();
    Ok((md.dev() != parent_dev).then_some(md.dev()))
}

pub fn assert_mounted(path: &Path) {
    assert!(
        mounted_device(path)
            .expect("inspect fixture mount")
            .is_some(),
        "fixture is not mounted: {}",
        path.display()
    );
}

/// The first forced detach can report busy while the actual eject completes.
/// Retry with short delays, only while the original device is still mounted
/// at this exact fixture path; verify that it disappeared even on a successful
/// command. A genuinely stuck or replaced mount is an error.
pub fn detach_fixture(path: &Path) -> io::Result<()> {
    detach_with(
        || mounted_device(path),
        || {
            // A nonzero exit can precede an asynchronous successful eject.
            // The mount state, not the command's exit status, is the witness.
            Command::new("hdiutil")
                .args(["detach", "-force"])
                .arg(path)
                .status()?;
            Ok(())
        },
        || thread::sleep(Duration::from_millis(250)),
    )
    .map_err(|e| io::Error::other(format!("{}: {e}", path.display())))
}

fn detach_with(
    mut device: impl FnMut() -> io::Result<Option<u64>>,
    mut eject: impl FnMut() -> io::Result<()>,
    mut pause: impl FnMut(),
) -> io::Result<()> {
    let Some(original) = device()? else {
        return Ok(());
    };
    for _ in 0..12 {
        match device()? {
            None => return Ok(()),
            Some(dev) if dev == original => {}
            Some(_) => return Err(io::Error::other("fixture mount changed device")),
        }
        eject()?;
        pause();
    }
    if device()?.is_none() {
        Ok(())
    } else {
        Err(io::Error::other("fixture mount did not detach"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::collections::VecDeque;

    #[test]
    fn transient_busy_eject_retries_until_the_mount_is_gone() {
        let mut states = VecDeque::from([Some(7), Some(7), Some(7), None]);
        let attempts = Cell::new(0);
        detach_with(
            || Ok(states.pop_front().unwrap()),
            || {
                attempts.set(attempts.get() + 1);
                Ok(())
            },
            || {},
        )
        .unwrap();
        assert_eq!(attempts.get(), 2);
    }

    #[test]
    fn a_persistent_mount_is_not_treated_as_detached() {
        let attempts = Cell::new(0);
        assert!(detach_with(
            || Ok(Some(7)),
            || {
                attempts.set(attempts.get() + 1);
                Ok(())
            },
            || {},
        )
        .is_err());
        assert_eq!(attempts.get(), 12);
    }

    #[test]
    fn a_replacement_device_is_not_ejected() {
        let mut states = VecDeque::from([Some(7), Some(7), Some(8)]);
        let attempts = Cell::new(0);
        assert!(detach_with(
            || Ok(states.pop_front().unwrap()),
            || {
                attempts.set(attempts.get() + 1);
                Ok(())
            },
            || {},
        )
        .is_err());
        assert_eq!(attempts.get(), 1);
    }
}

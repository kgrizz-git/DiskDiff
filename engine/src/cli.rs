//! diskscan-cli: thin CLI head over the same engine the app links.

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use diskscan::scan::{scan, ScanOptions};

const USAGE: &str = "usage: diskscan-cli <root> [--threads N] [--cross-mounts] [--quiet]";

fn parse(args: &[String]) -> Result<(String, usize, bool, bool), String> {
    let mut root = None;
    let mut threads: usize = 8;
    let mut stay = true;
    let mut quiet = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--threads" => {
                threads = it
                    .next()
                    .and_then(|v| v.parse().ok())
                    .ok_or_else(|| format!("--threads needs a number\n{USAGE}"))?;
            }
            "--cross-mounts" => stay = false,
            "--quiet" => quiet = true,
            other => root = Some(other.to_string()),
        }
    }
    let root = root.ok_or_else(|| USAGE.to_string())?;
    Ok((root, threads, stay, quiet))
}

fn run(args: &[String]) -> i32 {
    let (root, threads, stay, quiet) = match parse(args) {
        Ok(v) => v,
        Err(msg) => {
            eprintln!("{msg}");
            return 2;
        }
    };
    let opts = ScanOptions {
        root: root.clone().into(),
        threads,
        prune_mounts: stay,
        slow_threshold_ms: 0,
    };
    let stats = scan(&opts, Arc::new(AtomicBool::new(false)), |_e| {});
    if quiet {
        println!("{}", stats.entries);
        if !stats.complete {
            eprintln!(
                "scan incomplete: {} unreadable paths, cancelled={}",
                stats.unreadable, stats.cancelled
            );
            return 1;
        }
        return 0;
    }
    println!("root={root} entries={} files={} dirs={} symlinks={} other={} logical={} ondisk={} ondisk_deduped={} hardlinks_deduped={} unreadable={} mount_boundaries={} cancelled={} complete={} duration_ms={} first_batch_ms={} entries_100k_ms={}",
        stats.entries, stats.files, stats.dirs, stats.symlinks, stats.other,
        stats.logical_bytes, stats.ondisk_bytes, stats.ondisk_deduped,
        stats.hardlinks_deduped, stats.unreadable, stats.mount_boundaries,
        stats.cancelled, stats.complete, stats.duration_ms,
        stats.first_batch_ms, stats.entries_100k_ms);
    if stats.complete {
        0
    } else {
        eprintln!(
            "scan incomplete: {} unreadable paths, cancelled={}",
            stats.unreadable, stats.cancelled
        );
        1
    }
}

fn main() {
    std::process::exit(run(&std::env::args().skip(1).collect::<Vec<_>>()));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parses_flags() {
        let (root, threads, stay, quiet) = parse(&args(&[
            "/tmp/x",
            "--threads",
            "3",
            "--cross-mounts",
            "--quiet",
        ]))
        .unwrap();
        assert_eq!(root, "/tmp/x");
        assert_eq!(threads, 3);
        assert!(!stay);
        assert!(quiet);
    }

    #[test]
    fn rejects_missing_root_and_threads() {
        assert!(parse(&args(&[])).is_err());
        assert!(parse(&args(&["/tmp/x", "--threads"])).is_err());
        assert!(parse(&args(&["/tmp/x", "--threads", "z"])).is_err());
    }

    #[test]
    fn runs_a_real_scan() {
        let dir = std::env::temp_dir().join(format!("diskscan-cli-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(dir.join("f"), b"hello").unwrap();
        assert_eq!(
            run(&args(&[dir.to_str().unwrap(), "--threads", "2", "--quiet"])),
            0
        );
        assert_eq!(run(&args(&[dir.to_str().unwrap()])), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

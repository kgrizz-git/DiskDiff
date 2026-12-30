//! diskscan-cli: thin CLI head over the same engine the app links.
//!
//! Without `--db`, the scan stays the previous in-memory walk. `--db` and
//! `--container` run the shared persist pipeline. `--resume` requires `--db`
//! and resumes the matching checkpoint. A running checkpoint is refused and
//! is not discarded.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use diskscan::resume::{resume_scan_retained, ResumeError};
use diskscan::scan::{scan, ScanOptions};

const USAGE: &str = "usage: diskscan-cli <root> [--threads N] [--cross-mounts] [--quiet] [--db PATH --container ID] [--resume]";

struct Args {
    root: String,
    threads: usize,
    prune: bool,
    quiet: bool,
    db: Option<String>,
    container: Option<String>,
    resume: bool,
}

fn parse(args: &[String]) -> Result<Args, String> {
    let mut root = None;
    let mut threads: usize = 8;
    let mut prune = true;
    let mut quiet = false;
    let mut db = None;
    let mut container = None;
    let mut resume = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--threads" => {
                threads = it
                    .next()
                    .and_then(|v| v.parse().ok())
                    .ok_or_else(|| format!("--threads needs a number\n{USAGE}"))?;
            }
            "--cross-mounts" => prune = false,
            "--quiet" => quiet = true,
            "--db" => {
                db = Some(
                    it.next()
                        .cloned()
                        .ok_or_else(|| format!("--db needs a path\n{USAGE}"))?,
                );
            }
            "--container" => {
                container = Some(
                    it.next()
                        .cloned()
                        .ok_or_else(|| format!("--container needs an id\n{USAGE}"))?,
                );
            }
            "--resume" => resume = true,
            other if other.starts_with('-') => {
                return Err(format!("unknown flag {other}\n{USAGE}"));
            }
            other => root = Some(other.to_string()),
        }
    }
    let root = root.ok_or_else(|| USAGE.to_string())?;
    if db.as_deref() == Some("") || container.as_deref() == Some("") {
        return Err(format!("--db and --container must not be empty\n{USAGE}"));
    }
    if db.is_some() != container.is_some() {
        return Err(format!("--db and --container are both required\n{USAGE}"));
    }
    if resume && db.is_none() {
        return Err(format!("--resume requires --db\n{USAGE}"));
    }
    Ok(Args {
        root,
        threads,
        prune,
        quiet,
        db,
        container,
        resume,
    })
}

fn run(args: &[String]) -> i32 {
    let parsed = match parse(args) {
        Ok(v) => v,
        Err(msg) => {
            eprintln!("{msg}");
            return 2;
        }
    };
    let opts = ScanOptions {
        root: parsed.root.clone().into(),
        threads: parsed.threads,
        prune_mounts: parsed.prune,
        slow_threshold_ms: 0,
    };
    if let (Some(db), Some(container)) = (parsed.db.clone(), parsed.container.clone()) {
        return run_persist(&parsed, &opts, &db, &container);
    }
    let stats = scan(&opts, Arc::new(AtomicBool::new(false)), |_e| {});
    report(&parsed, &stats, None)
}

/// Persist or resume through the shared store pipeline.
fn run_persist(parsed: &Args, opts: &ScanOptions, db: &str, container: &str) -> i32 {
    if diskscan::owner_identity_missing() {
        eprintln!("persist scan did not start: owner identity is unavailable");
        return 2;
    }
    if parsed.resume {
        return run_resume(parsed, opts, db, container);
    }
    let cancel = Arc::new(AtomicBool::new(false));
    let skip = Arc::new(Mutex::new(std::collections::HashSet::new()));
    match diskscan::cli_persist(opts, db, container, cancel, skip) {
        Ok(stats) => report(parsed, &stats, Some(db)),
        Err(msg) => {
            eprintln!("{msg}");
            2
        }
    }
}

fn run_resume(parsed: &Args, opts: &ScanOptions, db: &str, container: &str) -> i32 {
    let run_id = match diskscan::cli_resume_run(db, &parsed.root, container) {
        Ok(id) => id,
        Err(msg) => {
            eprintln!("{msg}");
            return 2;
        }
    };
    let cancel = Arc::new(AtomicBool::new(false));
    let skip = Arc::new(Mutex::new(std::collections::HashSet::new()));
    match resume_scan_retained(
        std::path::Path::new(db),
        run_id,
        opts,
        10 << 20,
        2,
        3,
        cancel,
        skip,
        |_| {},
    ) {
        Ok((stats, _)) => report(parsed, &stats, Some(db)),
        Err(ResumeError::StillRunning) => {
            eprintln!("resume refused: checkpoint is still running");
            2
        }
        Err(err) => {
            eprintln!("resume refused: {err:?}");
            2
        }
    }
}

fn report(parsed: &Args, stats: &diskscan::scan::ScanStats, db: Option<&str>) -> i32 {
    if parsed.quiet {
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
    println!("root={} entries={} files={} dirs={} symlinks={} other={} logical={} ondisk={} ondisk_deduped={} hardlinks_deduped={} unreadable={} mount_boundaries={} cancelled={} complete={} duration_ms={} first_batch_ms={} entries_100k_ms={}",
        parsed.root, stats.entries, stats.files, stats.dirs, stats.symlinks, stats.other,
        stats.logical_bytes, stats.ondisk_bytes, stats.ondisk_deduped,
        stats.hardlinks_deduped, stats.unreadable, stats.mount_boundaries,
        stats.cancelled, stats.complete, stats.duration_ms,
        stats.first_batch_ms, stats.entries_100k_ms);
    let _ = db;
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
        let parsed = parse(&args(&[
            "/tmp/x",
            "--threads",
            "3",
            "--cross-mounts",
            "--quiet",
        ]))
        .unwrap();
        assert_eq!(parsed.root, "/tmp/x");
        assert_eq!(parsed.threads, 3);
        assert!(!parsed.prune);
        assert!(parsed.quiet);
        assert!(parsed.db.is_none());
    }

    #[test]
    fn rejects_missing_root_and_threads() {
        assert!(parse(&args(&[])).is_err());
        assert!(parse(&args(&["/tmp/x", "--threads"])).is_err());
        assert!(parse(&args(&["/tmp/x", "--threads", "z"])).is_err());
        assert!(parse(&args(&["/tmp/x", "--resume"])).is_err());
        assert!(parse(&args(&["/tmp/x", "--db", "a.db"])).is_err());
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

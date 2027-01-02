//! Scan issue recording with per-category caps.

use std::os::unix::ffi::OsStrExt;
use std::sync::Mutex;

/// One capped scan-issue sample.
///
/// `path` is the lossy display string stored in `scan_issues.path`.
/// `raw` is the original path bytes stored in `scan_issues.raw_path`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScanIssue {
    pub path: String,
    pub detail: String,
    pub raw: Vec<u8>,
}

/// Issue category from its detail prefix (the UI splits on the same labels).
fn issue_kind(detail: &str) -> &'static str {
    if detail.starts_with("slow directory") {
        "slow"
    } else if detail.starts_with("skipped") {
        "skipped"
    } else {
        "unreadable"
    }
}

/// Record an issue with a per-category cap, so slow/skipped entries can
/// neither evict unreadable paths nor starve each other. The sample keeps
/// the original path bytes as well as the lossy display string.
pub(crate) fn record_issue(
    issues: &Mutex<Vec<ScanIssue>>,
    path: &std::path::Path,
    detail: String,
) -> Option<ScanIssue> {
    let kind = issue_kind(&detail);
    let cap = if kind == "unreadable" { 1000 } else { 100 };
    let mut v = issues.lock().unwrap_or_else(|p| p.into_inner());
    let same_kind = v
        .iter()
        .filter(|issue| issue_kind(&issue.detail) == kind)
        .count();
    if same_kind >= cap {
        return None;
    }
    let issue = ScanIssue {
        path: path.to_string_lossy().into_owned(),
        detail,
        raw: path.as_os_str().as_bytes().to_vec(),
    };
    v.push(issue.clone());
    Some(issue)
}

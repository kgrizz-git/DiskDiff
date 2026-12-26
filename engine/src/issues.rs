//! Scan issue recording with per-category caps.

use std::sync::Mutex;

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
/// neither evict unreadable paths nor starve each other.
pub(crate) fn record_issue(
    issues: &Mutex<Vec<(String, String)>>,
    path: &std::path::Path,
    detail: String,
) {
    let kind = issue_kind(&detail);
    let cap = if kind == "unreadable" { 1000 } else { 100 };
    let mut v = issues.lock().unwrap_or_else(|p| p.into_inner());
    let same_kind = v.iter().filter(|(_, d)| issue_kind(d) == kind).count();
    if same_kind < cap {
        v.push((path.to_string_lossy().into_owned(), detail));
    }
}

# Step 2 — Phase-1 MVP (scan-first foundation)

**Status:** not started — blocked on P0 GO + user go
**Spec refs:** §7 Phase 1; FR-001–FR-017 (P1), FR-023–FR-027, FR-029–FR-031, FR-036 (static), FR-040–FR-051 as tagged; Q11 cold start.
**Review input:** coverage floors + test-gate wiring assigned here by both hygiene reviews, 2026-12-08.

## Goal

Scan-first app with no growth UI: container picker, honest full scans, two-size list, created/modified/kind/depth/junk filters, bundle/noise rules, current-user permissions, Explain/provenance, Reveal/Copy/confirmed-Trash, audit log, local SQLite, explicit immutable baseline acknowledgement + export/import. Cold start is "what's new".

## Notes for the implementer

- Layout decision lives here: Rust engine crate + C ABI + CLI head from day one (spec §5.1, NFR-006); SwiftUI app contains presentation only. Decide crate/app names in this phase.
- Baseline acknowledgement UX is a headline feature, not a dialog afterthought (FR-015; cost/duration must be honest — "unknown" is allowed on first scan).
- FR-051 P1 portion: detect + label online-only placeholders, truthful on-disk totals.
- FR-052: TM destinations excluded by default with explained opt-in.
- No treemap, no watcher, no auto-delete (deferred per Q5/Q6/Q19).
- **Test tooling + coverage floors (hygiene review follow-up).** Define before the first feature lands: Rust via `cargo-llvm-cov --fail-under-lines <N>` (or tarpaulin — decide, record why), Swift via `xccov` report threshold; both gated in slow-lane CI (wired in Step 0 task 5). Lint/type matrix: `cargo clippy -- -D warnings`, `cargo fmt --check`, SwiftLint + SwiftFormat (install decision from Step 0 prereqs), Xcode warnings-as-errors, markdownlint. Hooks run the fast subset (fmt, markdownlint); CI runs the full matrix.
- Record the chosen coverage tools + thresholds in this plan before implementing; thresholds only ratchet upward afterward.

## Exit (spec §7, abbreviated)

All P1-tagged obligations pass; cold-start (<20 s), full-scan (<60 s excl. flagged slow dirs), and `du`-agreement (within 5%, 50 folders, non-negotiable) gates pass. Coverage floors met and gated in CI. Growth-card gate is N/A until Phase 2.

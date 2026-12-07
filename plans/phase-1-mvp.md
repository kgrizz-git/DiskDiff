# Step 2 — Phase-1 MVP (scan-first foundation)

**Status:** not started — blocked on P0 GO + user go
**Spec refs:** §7 Phase 1; FR-001–FR-017 (P1), FR-023–FR-027, FR-029–FR-031, FR-036 (static), FR-040–FR-051 as tagged; Q11 cold start.

## Goal

Scan-first app with no growth UI: container picker, honest full scans, two-size list, created/modified/kind/depth/junk filters, bundle/noise rules, current-user permissions, Explain/provenance, Reveal/Copy/confirmed-Trash, audit log, local SQLite, explicit immutable baseline acknowledgement + export/import. Cold start is "what's new".

## Notes for the implementer

- Layout decision lives here: Rust engine crate + C ABI + CLI head from day one (spec §5.1, NFR-006); SwiftUI app contains presentation only. Decide crate/app names in this phase.
- Baseline acknowledgement UX is a headline feature, not a dialog afterthought (FR-015; cost/duration must be honest — "unknown" is allowed on first scan).
- FR-051 P1 portion: detect + label online-only placeholders, truthful on-disk totals.
- FR-052: TM destinations excluded by default with explained opt-in.
- No treemap, no watcher, no auto-delete (deferred per Q5/Q6/Q19).

## Exit (spec §7, abbreviated)

All P1-tagged obligations pass; cold-start (<20 s), full-scan (<60 s excl. flagged slow dirs), and `du`-agreement (within 5%, 50 folders, non-negotiable) gates pass. Growth-card gate is N/A until Phase 2.

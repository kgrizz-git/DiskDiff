# Step 3 — Phase-1B Baselines + Trust Extras (releasable MVP)

Last reviewed: 2026-12-12

**Status:** not started — blocked on 1A exit + user go
**Spec refs:** §7 Phase 1 (1B slice); FR-015, FR-023 (seal half), FR-024, FR-045 (audit log + Restore), FR-046–FR-052 as tagged. (FR-036 has no 1B remainder — static portion is 1A, delta-header Explain is Phase 2.)
**Review input:** DeepSeek review 2026-12-08 (Phase-1 split).

## Goal

Turn honest scanning into a trustworthy instrument: explicit baselines, recovery, export, and the edge-case handling that makes numbers believable. Still no growth UI, no treemap, no watcher. 1B exit is the first state from which Phase 2 can start.

## Scope

- Explicit immutable baseline acknowledgement UX with honest cost/duration ("unknown" allowed on first scan; never silent) — FR-015, the headline interaction of this phase.
- Seal gate: only complete, fully acknowledged scans become baselines; partial/approximate results cannot seal (FR-023 seal half).
- DB loss/corruption recovery: reopen on "what's new," offer baseline import, preserve the damaged file (FR-024).
- Local SQLite lifecycle: per-machine DB, baseline export/import through explicit local files, no sync (FR-046–FR-048).
- Size-floor rollups implemented per the P0-exit Q4 decision (FR-049).
- Online-only P1 portion: detect + label dataless items, truthful on-disk totals (FR-051).
- TM destination exclusion with explained per-volume opt-in (FR-052).
- Trash audit log surfaced for the actions 1A started recording, with best-effort Restore and disclosed restore failures (FR-045).
- Quality gates inherited unchanged from 1A and enforced in slow-lane CI: repo-wide coverage floors under the 1A numeric thresholds and ratchet rule, clippy `-D warnings`, `cargo fmt --check`, SwiftLint, SwiftFormat, Xcode warnings-as-errors, markdownlint.

## Exit

All P1-tagged obligations in 1B scope, applicable NFRs, and safety tests pass; cold-start/full-scan/`du`+`df` gates still pass with baselines present; coverage floors met repo-wide (1A thresholds); the pre-exit D1 review covers the new baseline/trust surfaces (no growth surfaces ship). Growth-card gate remains N/A until Phase 2. This exit unblocks Phase 2.

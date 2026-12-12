# Step 5 — Phase-3 Speed & Reach (optional)

Last reviewed: 2026-12-12

**Status:** not started — blocked on P2 release + user go
**Spec refs:** §7 Phase 3; FR-035, FR-050; decisions Q6, Q13(c), Q21.

## Goal

Make the released app faster and more convenient — without weakening any trust guarantee.

## Scope (all optional, each independently shippable)

- Opt-in FSEvents launch-time/watcher hints (Q6). Events are hints, never truth; no resident process in v1 baseline; disable/removal leaves nothing running.
- CSV/JSON report exports; saved named views (FR-035, local only).
- Optionally folder-history sparklines.
- Baseline export/import already exists from P1 (Q13b); Q13(c) "baselines travel with the drive" stays maybe-later.

## Non-goals (reaffirmed)

No cloud sync or accounts (Q21), no NAS support (Q10 — semantic blocker), no all-users enumeration (Q18), Windows remains a separate later frontend decision (Q3), sunspot/sunburst stayed cut.

## Exit

Event-driven refresh never seals unverified history; exports reproduce visible filters/provenance; saved views are local; watcher disable/removal leaves no resident process. All prior gates still pass.

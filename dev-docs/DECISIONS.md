# Decision Log — Large File Finder

Last reviewed: 2026-12-12

**Date:** 2026-12-05
**Source:** user answers to §9 ("Open questions for the user") of `BRAINSTORM-2026-12-05T1400-step5.md` (batch 1: Q1–Q7, batch 2: Q8–Q21, both 2026-12-05). Recommendations are Step 5's unless noted.
**Status:** Q1–Q21 all decided 2026-12-05 — open-question phase complete. Next: design/spec (on the user's go).

| Q | Decision | Resolves to | Notes |
|---|---|---|---|
| Q1 Volume identity key | **Decided — per recommendation** | (b) Container/physical-store UUID as the key for "one disk"; volumes as children; volume-UUID fallback on non-APFS (exFAT/HFS+) | Verified motivation: one physical disk exposes 7 volume UUIDs (V5) |
| Q2 First filesystems | **Decided — per recommendation** | (b) APFS + exFAT/attached drives from day one, **with the Phase-0 deep-directory spike as a go/no-go gate** before writing the scan engine | The exFAT O(n²) directory cliff (V16/V23) must be spike-tested first |
| Q3 Platform & stack | **Decided — (a), condition met** | (a) Native macOS SwiftUI frontend + Rust scan engine as a C ABI static lib | User condition: "would the backend be reusable on Windows? if so, (a)." **Yes** — the Rust engine compiles cross-platform with a C ABI; only the SwiftUI frontend is Mac-only. Windows support later = new frontend, same engine |
| Q4 Stored-entry size floor | **Decided for now — user override** | (b) Aggregate files below a size floor (e.g. <1 MB) into per-folder rollup rows | Diverges from Step 5's rec (c). Trade-off accepted: loses the "recently created *small* file" signal. User said "for now" — **decided at P0 exit**; a recent-N carve-out can be adopted there (2026-12-08 rev). |
| Q5 Treemap in MVP? | **Decided for now — per recommendation** | (b) No treemap in MVP; launch with list + "what changed" card; treemap in Phase 2 | Time-first positioning over familiar space-map |
| Q6 Resident watcher | **Decided — per recommendation** | (c) Phase 3 optional watcher (FSEvents/USN), not in v1 | On-demand accuracy first; watcher added once trust is earned |
| Q7 Growth display granularity | **Decided — per recommendation** | (c) Both per-item deltas and folder roll-up ("includes children" label), **gated on move/rename detection being implemented first** | Folder roll-ups without correct rename handling produce ±artefacts that destroy trust |
| Q8 Creation-date fallback | **Decided — per recommendation** (corrected 2026-12-05: user's "c" meant "as suggested") | (a) Birthtime, else mtime; `ctime` shown only as a separate "metadata changed" column, never as "created" | Cheap, and the fallback rarely fires per V3/V4: birthtime is present and stable on APFS *and* exFAT on macOS |
| Q9 Deleted/reclaimed space | **Decided — per recommendation** | (c) Both net and gross Δ; net as headline, gross as expandable detail | |
| Q10 External-drive scope | **Decided — per recommendation** | (a) USB/Thunderbolt externals (exFAT/HFS+/APFS); NAS explicit non-goal; NTFS best-effort only if free | |
| Q11 Cold-start UX | **Decided — per recommendation** | (b) Open on the birthtime/mtime "what's new" screen; no growth UI until a user-acknowledged, costed baseline exists | |
| Q12 Rename/move detection | **Decided — per recommendation** | (b) (dev,ino) + size + mtime (±2 s); (dev,ino)-alone explicitly banned (inode reuse) | Prerequisite gate for the Q7 folder roll-up view |
| Q13 DB location & lifecycle | **Decided — per recommendation** | (b) `~/Library/Application Support` DB + baseline export/import **now**; (c) user-selectable location logged as **maybe later** | Schema stays container-keyed so (c) stays possible |
| Q14 License & distribution | **Decided — per recommendation** | (a) Free open-source for v1; monetization decided only after the differentiator is proven | Notarized; sandbox-relaxed as needed for FDA |
| Q15 Name & tagline | **Decided — user choice** | Name: **DiskDiff**; tagline: "Disk usage, with a history" | User picked DiskDiff over Step 5's rec (WhatGrew) |
| Q16 Bundle handling | **Decided — per recommendation** | (c) Collapse only top-level user-visible bundles (`.app`, `.photoslibrary`); sparsebundles/disk images: collapse by default, drill-in allowed with the deep-directory warning | |
| Q17 Deep-directory cliff | **Decided — per recommendation** | (c) Background/threaded sub-scan with progress, Skip, visible status — never a silent cap | |
| Q18 Multi-user machines | **Decided — per recommendation** | (a) Current user only; other users' aggregate shown as a single unlabeled number if readable | |
| Q19 Delete-suggestion aggressiveness | **Decided — per recommendation** | (a) Suggestion + user confirms, every time, in v1; VM images & media libraries never suggestible | Batch pre-checked classes (node_modules/caches/logs) is a later option |
| Q20 MVP success criteria | **Decided — user combination** | (a) + (b): subjective "it finds my junk" **and** the quantitative gates (cold-start-to-answer < 20 s on 1.5 TB; full internal scan < 60 s excluding flagged slow dirs; growth card < 10 s on second launch; agrees with `du` within 5% on a 50-folder sample) | The `du`-agreement check is the non-negotiable gate |
| Q21 Baseline sync | **Decided — per recommendation, simplified** | (a) Never sync; per-machine baselines ("for now") | Multi-machine case already covered by Q13(b) export/import; cloud sync stays a non-goal |

**Carry-forward flags for the spec:**

- Q4: re-examine the size floor vs Step 5's option (c) (floor + recent-N carve-out) at the P0 exit decision — the "what's new among small files" feature depends on it.
- Q7: the move/rename confidence bar (Q12) is now a **prerequisite** for shipping the folder roll-up view, not just a nice-to-have.
- Q8: the mtime fallback only fires on rare missing-birthtime cases (e.g. network mounts); the spec should mark those rows as "approximate" rather than presenting mtime as birthtime.
- Q13(c): user-selectable DB location ("baselines travel with the drive") is a maybe-later; keep the schema container-keyed so it stays possible.
- Q15: "DiskDiff" — run an App Store / trademark collision check before the spec freezes the name (Step 5 flagged generic "Disk" names as collision-prone).
- Q20: bake the four quantitative gates into the spec as testable acceptance criteria.

## Post-question adjudications (spec-phase user decisions)

| Date | Item | Decision | Note |
|---|---|---|---|
| 2026-12-05 | OI-14 — Time Machine destination drives | **Default-exclude** from the v1 target list; visible picker section + per-volume opt-in override | In spec as FR-052; per-backup folders are hardlink farms, so per-folder sizes read misleading even when totals are technically correct |
| 2026-12-05 | OI-06 — DiskDiff name collision | **Provisional clear — name stays DiskDiff** | No macOS disk-usage competitor found (App Store/GitHub/web). Prior art is unrelated: Apache AppleCommander internal Java class, generic code identifiers, dormant Windows sync tool. Final App Store Connect + USPTO TESS checks still required before freeze |
| 2026-12-08 | DeepSeek whole-repo review fold-in (spec rev) | **Spec draft revised; no Q-decisions changed** | (a) AC4 rewritten: exclusion-aware `du` procedure + `df` cross-check; exFAT empty-dir exclusion by rule. (b) Q4 floor decision moved to P0 exit (was spec-freeze). (c) NFR-003/FR-016 reconciled via P0.3 per-snapshot budget; cadence narrows by decision if it cannot fit. (d) FR-021 filesystem capability grading (full/restricted/disabled); P0.4 adds remount-stability test + IOKit container-UUID proof (diskutil parsing banned). (e) FR-052 dual TM detector (`tmutil` insufficient alone). (f) HFS+ provisional pending P0.4 fixtures or excluded by decision. (g) Bundle ID freezes at P0.5 (was Step 5). (h) Schema: `alias_of_path`, `cause_pack_version`, `(snapshot,birth)` index, versioned attribution packs, WAL single-writer. (i) P0.1 explicit fskit NO-GO criterion; P0.2 C-ABI linkage proof; P0.5 signed notarized test build. Coherence note: alleged FR-016/017 Phase-1 range does not exist in current text (exit already reads "all P1-tagged obligations"). Phase-plan mirroring done in 131baeb (P0 proofs, Q4 timing, 1A/1B split); residual cleanup (stale copies, step titles, schema columns, TM hard-exclusion in 1A) in the follow-up commit. |
| 2026-12-12 | D1 — Visual design direction | **Graphite Instrument** (of three options in `BRAINSTORM-2026-12-12T1330-design-options-kimi.md`) | Kimi K3.1 Pro brainstorm, 2026-12-12. Scored on the doc's 8-criterion rubric (friendly, modern, sleek, clean, not busy, dark, readable, trust/precision): Graphite 39/40, Midnight Briefing 36/40, Vector Console 34/40. The shared product contract and the three "regardless of direction" decisions are normative for the SwiftUI presentation layer. Plain-language copy reinforced (already specified in Graphite Option 1 §2); light theme deferred (dark-only v1). Deviation requires a new dated entry here. |
| 2026-12-12 | D2 — License (Q14 follow-through) | **MIT License** (`LICENSE` added at repo setup) | Q14 decided open-source v1 without naming a license. MIT chosen per the repo-setup criteria: App Store compatible, maximally auditable with least friction; patent grant unnecessary for a local-only utility (Apache-2.0's extra grant rejected as premature), GPLv3 conflicts with App Store distribution norms. Deviation requires a new dated entry here. |

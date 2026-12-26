# DiskDiff — Master Plan

Last reviewed: 2026-12-24

**Status:** active (repo seeded 2026-12-07; spec rev. 2026-12-08 signed off 2026-12-18; Phase 1A in progress, first implementation merged 2026-12-24 in PR #10)
**Sources:** `dev-docs/DECISIONS.md` (binding) → `dev-docs/SPEC-2026-12-05T2017-kimi-draft.md` (rev. 2026-12-08, signed off 2026-12-18) → `dev-docs/brainstorms/`.

## Where we are

Research, 21 decisions, a signed-off spec (2026-12-18), and two hygiene reviews are done (in `dev-docs/` and the plans). Phase 0 is reported in `dev-docs/spikes/`, and Phase 1A is being built on `main` through PRs. Each step below begins **only on explicit user go-ahead** — finishing a step never auto-starts the next.

## Steps

| # | Step | Detail plan | Gate to proceed |
|---|---|---|---|
| 0 | Repo setup: license, README, agent rules, hooks, CI skeleton | `plans/archive/repo-setup.md` (complete) | Done 2026-12-12 (PR #2) |
| 1 | Phase-0 spikes (+ exFAT GO/NO-GO, Q4 decision, P0 proofs) | `plans/phase-0-spikes.md` | Reports done 2026-12-19; HFS+ and bundle ID remain user decisions |
| 2 | Phase-1A scan foundation (no baselines UI; independently exitable) | `plans/phase-1a-scan-foundation.md` | P0 GO + user go |
| 3 | Phase-1B baselines + trust extras (releasable MVP) | `plans/phase-1b-baseline-release.md` | 1A exit + user go |
| 4 | Phase-2 growth release + attribution | `plans/phase-2-growth-attribution.md` | 1B exit + user go |
| 5 | Phase-3 speed & reach (optional) | `plans/phase-3-speed-reach.md` | P2 release + user go |
| 6 | Repo polish: badges, docs, release hygiene | `plans/repo-polish.md` | v1 release shipped (Phase-2 exit) + user go |

Steps 1–5 track spec §7; each detail plan quotes its exit criteria from the spec rather than restating them. (Phase 1 is split into independently-exitable 1A/1B per DeepSeek review 2026-12-08.)

## Rules for the whole build

1. **Decisions are binding.** `dev-docs/DECISIONS.md` Q1–Q21 + adjudications (FR-052 TM exclusion, DiskDiff name provisional, 2026-12-08 spec rev) — in that file, not scattered. Deviation requires a new dated decision entry, never a silent edit.
2. **Template seed is a menu, not a mandate.** Step 0 surveys `~/MyCode/project-seed-template` (private) and adopts single files with a written reason each — never bulk-copy directories. The template's own guidance says the same ("menu, not mandate"; "keep additions small").
3. **Spec §7 exit criteria are the gates.** A phase is done when its exit checklist passes, verified by running things (perf gates, `du`+`df` agreement) — not by code existing.
4. **Safety posture from day one of code:** local-only, Trash-only deletion, no auto-delete, current-user scope (spec §4/§6). No network code, no telemetry, no accounts — ever.
5. **Repo polish comes last.** No badges, no release docs, no marketing copy until the app does something (step 6). The README disclaimer stays until the first real release.
6. **Public repo, private development pace.** The GitHub repo is public from the start (user choice), but that changes nothing about review discipline: PRs, passing CI, and the `du`-agreement gate before merge.
7. **Design direction (D1) is binding.** DiskDiff's visual system is **Graphite Instrument** per `dev-docs/brainstorms/BRAINSTORM-2026-12-12T1330-design-options-kimi.md` and DECISIONS.md D1. The brainstorm's shared product contract and its three "regardless of direction" decisions (provenance with every number; list row perfected first; ≥90% neutral surfaces) are normative for the SwiftUI presentation layer. **Every phase that ships UI gets a pre-exit D1 conformance review against the design doc** (1A: scan-state surfaces; 1B: baseline/trust surfaces; Phase 2: the historical pill, delta columns, "what changed" card, and treemap/list parity). Deviation requires a new dated decision entry, never a silent edit.

## Plan repairs (Kimi plans review, 2026-12-12) — APPLIED

All nine items from the review landed in the follow-up commit; kept here as the audit trail with where each now lives:

1. FR-021 per-filesystem capability-grade matrix — **landed** as a P0.4 deliverable in `plans/phase-0-spikes.md` (full/restricted/matching-disabled; only full-confidence gets the move-match rule, now stated in `plans/phase-2-growth-attribution.md`).
2. Name clearance before bundle-ID freeze — **landed**: P0.5 in `plans/phase-0-spikes.md` runs the OI-06 final checks before freezing; repo polish reduces to distribution-asset verification (`plans/repo-polish.md` task 6).
3. Unowned obligations assigned — **landed**: FR-033 P1 portion + NFR-004 in `plans/phase-1a-scan-foundation.md`; FR-036 delta Explain in `plans/phase-2-growth-attribution.md`; FR-045 Restore in `plans/phase-1b-baseline-release.md`.
4. Pre-split quality gates restored — **landed**: numeric coverage floors + ratchet + SwiftFormat + Xcode warnings-as-errors as inherited gates in both Phase-1 plans.
5. Phase-1 exits reworded to spec §7 ("all P1-tagged obligations, applicable NFRs, and safety tests") — **landed** in both exits.
6. PR template owned by Step 0 only — **landed**: `plans/archive/repo-setup.md` owns it; polish refines only (`plans/repo-polish.md` task 5).
7. README-disclaimer timing unified to "first real release" — **landed**: `plans/archive/repo-setup.md` task 3 reworded to the canonical rule-5 timing.
8. OI-13 — **landed**: marked RESOLVED in the spec OI list.
9. Step 6 gate strengthened — **landed**: "v1 release shipped (Phase-2 exit) + user go" in the table above and `plans/repo-polish.md` status/title. Note: the dated DECISIONS.md 2026-12-08 entry (g) "Bundle ID freezes at P0.5 (was Step 5)" refers to repo polish under pre-split numbering — left as the historical record; repo polish is now Step 6.

## Deferred decisions (recorded per the deferred-items rule)

- **CodeQL (deep SAST):** not adopted at Step 0 — there is no code to analyze yet, and the repo-setup adoption list carried the security lane (gitleaks + TruffleHog + Semgrep + osv-scanner) without it. Decide at **Phase-1 start**: enable for the languages that exist then (Swift is supported; verify Rust support at that time), following the template's `ci/examples/codeql.yml` pattern (PR + weekly schedule, SARIF upload, advisory until promoted). Recorded here 2026-12-12 so it cannot be silently forgotten.
- **User-selectable Q4/storage values (follow-up, requested 2026-12-18 at spec sign-off 5/5):** the size floor (now 10 MiB), the ≤2 GiB/container history budget, and the retention cadence are fixed constants in v1. Tracked follow-up: let the user select these values (a settings surface over the same validated ranges), with defaults = the approved values and the 80%-warning/no-silent-pruning discipline unchanged. Owner: Phase-3 planning (accountable); revisit trigger: when the Phase-3 plan is written, after the P0-exit measurements — do not build the picker speculatively before then. If Phase-3 is descoped, ownership transfers explicitly to a post-v1 settings pass at Phase-2 exit.
- **User-selectable rollup granularity and retention (follow-up, requested 2026-12-19 with the Q4 P0-exit decision):** rollup history defaults to month buckets and the newest 2 full snapshots plus a rollup-only tail capped at 3. Tracked follow-up: let the user choose **daily, monthly, or no historical rollups** (turning history off keeps the exact current-scan folder totals), **how many full snapshots to retain**, **the tail's decimation cadence and cap**, and the overall budget, with the picker explaining the storage effect of each (measured at 5M discovered entries: month 247 MB, week 579 MB, day 929 MB per full snapshot with the 10 MiB floor; each rollup-only tail snapshot ≈230 MB including folder totals). Owner: Phase-3 planning, alongside the Q4/storage-values settings surface; do not build it speculatively before then. Recorded here so it cannot be silently forgotten.

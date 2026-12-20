# Step 1 — Phase-0 Spikes (throwaway)

Last reviewed: 2026-12-19

**Status:** in progress (2026-12-19) — five spike reports in `dev-docs/spikes/`; exFAT GO; Q4 decided 2026-12-19 (10 MiB floor, month rollups, 2 full + 3 tail); HFS+ inclusion and bundle-ID freeze remain user decisions
**Spec refs:** §7 Phase 0 (P0.1–P0.5), §5.2, NFR-003; decisions Q2, Q3, Q4 (decided here, not Phase 2).
**Review input:** DeepSeek review 2026-12-08 (P0 proof gaps, Q4 timing).

## Goal

Decide with measurements, not opinions, whether the architecture is viable — before writing production code. All spike code is disposable.

## Spikes (from spec §7)

1. **P0.1 exFAT deep-directory GO/NO-GO (Q2 gate):** reproduce a synthetic ~250k-entry exFAT directory; compare bulk metadata with `scandir`+`stat`; record duration, throughput, memory, cancel/resume behavior, and UI isolation. **GO requires** a complete-scan strategy without hours-long unbounded application behavior, bounded memory, unrelated subtrees completing independently, and honest background/Skip/partial semantics. **Explicit NO-GO criterion:** bulk metadata unavailable or ineffective on the reference fskit exFAT mount = NO-GO for claiming complete exFAT support (Skip controls do not rescue Q2's day-one-externals promise). Otherwise record NO-GO and return scope to the user before writing the production scan engine — exFAT is not silently dropped.
2. **P0.2 Rust scan/C ABI:** measure the real ~1.5–2 TB reference volumes, prove streaming callbacks and CLI parity, demonstrate Swift↔Rust C-ABI linkage from a test harness (headers alone do not prove it), and demonstrate a credible path to the two Phase-1 Q20 timing gates.
3. **P0.3 SQLite at 1M/5M rows:** measure insert, filter, top-40 folder delta, cache load, file/index sizes, and second-launch growth-card path. Publish per-snapshot bytes/row and index sizes (a per-container total alone does not exit this spike) so the FR-016 retention cadence can be fitted inside the NFR-003 ceiling. Exit with published results against <10 s and NFR-003, or a schema/budget decision before Phase 1.
4. **P0.4 Topology/identity:** prove container-UUID discovery via IOKit / Device-Arbitration (parsing `diskutil` output is banned), firmlink dedup, hardlink accounting, APFS clone detection/dedup via clone-ID APIs (clone-ID is not the inode), and exFAT inode remount-stability (record whether `st_ino` survives remount; on failure or doubt that filesystem is matching-disabled per FR-021). Add HFS+ birthtime/topology fixtures (source or synthesize a test medium; none exists in scope today). **Deliverable (FR-021):** the per-filesystem capability-grade matrix — every supported filesystem graded full-confidence / restricted / matching-disabled (matching-disabled is the default), with only full-confidence filesystems permitted the Phase-2 move-match rule. (V5/V6/V12/V21)
5. **P0.5 TCC/distribution:** verify per-directory FDA behavior, bulk metadata on APFS/exFAT, NTFS read-only driver behavior (scan/Trash truthfulness; only-if-free), and the intended signed/notarized entitlement profile. Before the freeze, run the OI-06 final checks — App Store Connect availability + USPTO TESS search; **the bundle ID freezes only after both clear**, here (never in Step 6), since TCC identity and entitlements depend on it. Produce a signed, notarized test build proving the entitlement profile end-to-end.

## Exit

All five reports exist; exFAT has an explicit GO; the Q4 floor decision (OI-01/OI-02: provisional ~1 MiB vs floor+recent-N, informed by P0 measurements; decided 2026-12-19 as a 10 MiB floor) is recorded here with the per-snapshot storage budget published; schema implications are reviewed; no unresolved correctness assumption is hidden behind “best effort.”

## P0-exit decisions pending user sign-off (2026-12-19)

Measured inputs are in `dev-docs/spikes/`; these are user decisions, not made here.

- **exFAT GO** (P0.1): GO measured; the user accepts or returns scope.
- **Q4 floor / NFR-003** (P0.3): **DECIDED 2026-12-19** (user): floor **10 MiB** (revised from ~1 MiB the same day); sub-floor files are stored only as `small_file_rollups` with month `created_bucket`s (247 MB at 5M discovered entries vs 2,441 MB all-individual; 464 MB was measured at the earlier 1 MiB floor). See `DECISIONS.md`. Follow-up: user-selectable granularity and retention, tracked in `plans/MASTER_PLAN.md`.
- **HFS+ v1 inclusion** (P0.4): graded *restricted* (stable inode + birthtime measured; no clone tracking; hardlinks unproven). FR-003 makes it provisional.
- **Bundle-ID freeze** (P0.5): blocked on OI-06 (App Store Connect availability + USPTO search) and notarization credentials.

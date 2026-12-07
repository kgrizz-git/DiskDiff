# Step 1 — Phase-0 Spikes (throwaway)

**Status:** not started — blocked on spec sign-off + user go
**Spec refs:** §7 Phase 0 (P0.1–P0.5), §5.2, NFR-003; decisions Q2, Q3.

## Goal

Decide with measurements, not opinions, whether the architecture is viable — before writing production code. All spike code is disposable.

## Spikes (from spec §7)

1. **P0.1 exFAT deep-directory GO/NO-GO (Q2 gate).** Synthetic ~250k-entry exFAT dir; compare bulk metadata (`getattrlistbulk`) vs `scandir`+`stat`. Record duration, throughput, memory, cancel/resume behavior, UI isolation. **GO** requires a complete-scan strategy with no hours-long unbounded behavior, bounded memory, independent subtrees, honest background/Skip/partial semantics. Otherwise **NO-GO**: stop, return scope to the user — exFAT is not silently dropped (Q2 decided externals day one).
2. **P0.2 Rust scan + C ABI proof.** Measure real ~1.5–2 TB reference volumes; prove streaming callbacks and CLI parity; credible path to the two Phase-1 Q20 timing gates.
3. **P0.3 SQLite at 1M/5M rows.** Insert, filter, top-40 folder delta, cache load, file/index sizes, second-launch growth-card path. Publish results vs <10 s and the provisional 2 GiB/container ceiling (NFR-003) — or revise schema/floor/retention before Phase 1.
4. **P0.4 Topology/identity.** Container-UUID discovery via supported APIs, firmlink dedup, hardlink accounting, APFS clone detection/dedup rule (V5/V6/V12/V21).
5. **P0.5 TCC/distribution.** Per-directory FDA behavior, bulk metadata on APFS/exFAT, intended signed/notarized entitlement profile. If a sandboxed build can't fulfill the scanning contract, the documented choice is notarized sandbox-relaxed — not escalation or silent omission.

## Exit

All five reports exist as dated notes; exFAT has an explicit GO; schema and ~1 MiB floor implications reviewed (OI-01/OI-02); no unresolved "best effort" hiding a correctness assumption. Results feed Phase-1 planning.

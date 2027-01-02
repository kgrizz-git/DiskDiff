# Step 4 — Phase-2 Growth Release + Attribution

Last reviewed: 2026-12-12

**Status:** not started — blocked on 1B exit + user go
**Spec refs:** §7 Phase 2; FR-016–FR-022, FR-028, FR-032–FR-034, FR-036 (delta Explain/provenance portion), FR-037–FR-040 (+ P2 portions of FR-051); decisions Q7, Q9, Q12, Q19.

## Goal

The differentiator ships: second baseline + comparison selector, move detection, per-item and (gated) folder deltas, net/gross/reclaimed/rate, top movers, "what changed" card, conservative attribution with safety rules, growth filters, Q5 treemap with list parity. This is the growth-enabled v1 release gate.

## Notes for the implementer

- **Move detection is load-bearing.** FR-021 (unique `(dev,ino)` + equal size + mtime ±2 s; inode-alone banned) — and only on filesystems the P0.4 capability-grade matrix rated full-confidence; restricted or matching-disabled (the default per FR-021) filesystems fall back to new+deleted accounting. Folder roll-ups (FR-020) ship only after move tests pass — per-item-only is an acceptable fallback, artefact-producing roll-ups are not.
- **Delta-header Explain/provenance (FR-036 delta portion):** owned here, not in 1B — every growth number carries its baseline, size basis, completeness, and exclusions.
- **Attribution safety is release-blocking:** no VM/media suggestions ever (FR-039), in-flight files protected from Trash (FR-040), suggestion + explicit confirm every time (Q19/FR-044).
- **Q4 floor outcome (OI-01/OI-02, decided at P0 exit).** Implement the recorded decision (10 MiB floor with month-bucketed rollups, per `DECISIONS.md` 2026-12-19); sub-floor rows stay aggregate-labeled and can't back exact per-file move/gross claims.
- **Design direction (D1) surfaces owned here** (deferred from 1A per its design note): the historical `Since … ▾` pill mode and its never-moving behavior (FR-032), the 120 pt Δ / 108 pt rate / 88 pt responsibility mono columns, the glyph+sign+text treatment for every delta, and the `What changed` card/copy — all per `BRAINSTORM-2026-12-12T1330-design-options-kimi.md` (Graphite Instrument). Deviation needs a new dated DECISIONS.md entry.
- **User request (2027-01-01):** a per-item size history view — show how a selected folder or file changed across the snapshots that already exist in the store, drawing on the same baseline/rollup data as the delta columns and `What changed` card. Candidate Phase-2 surface; not a spec obligation until designed, so a DECISIONS entry is only needed if it lands.
- Treemap (Q5) must have full accessible list parity (FR-034/NFR-004).

## Exit (spec §7, abbreviated)

Move/inode-reuse/hardlink tests pass; VM/media/in-flight safety fixtures pass; all FR/NFR obligations pass; **all four Q20 gates + subjective criterion** pass; the pre-exit D1 review covers the deferred historical pill/delta column treatments, the `What changed` card, and treemap/list parity. This is the v1 release gate.

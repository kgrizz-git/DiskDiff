# Step 3 — Phase-2 Growth Release + Attribution

**Status:** not started — blocked on P1 exit + user go
**Spec refs:** §7 Phase 2; FR-016–FR-022, FR-028, FR-032–FR-034, FR-037–FR-040 (+ P2 portions of FR-051); decisions Q7, Q9, Q12, Q19.

## Goal

The differentiator ships: second baseline + comparison selector, move detection, per-item and (gated) folder deltas, net/gross/reclaimed/rate, top movers, "what changed" card, conservative attribution with safety rules, growth filters, Q5 treemap with list parity. This is the growth-enabled v1 release gate.

## Notes for the implementer

- **Move detection is load-bearing.** FR-021 (unique `(dev,ino)` + equal size + mtime ±2 s; inode-alone banned). Folder roll-ups (FR-020) ship only after move tests pass — per-item-only is an acceptable fallback, artefact-producing roll-ups are not.
- **Attribution safety is release-blocking:** no VM/media suggestions ever (FR-039), in-flight files protected from Trash (FR-040), suggestion + explicit confirm every time (Q19/FR-044).
- **Q4 floor reckoning (OI-01/OI-02).** Before freezing: re-examine ~1 MiB aggregation vs floor+recent-N carve-out using P0 measurements; sub-floor rows stay aggregate-labeled and can't back exact per-file move/gross claims.
- Treemap (Q5) must have full accessible list parity (FR-034/NFR-004).

## Exit (spec §7, abbreviated)

Move/inode-reuse/hardlink tests pass; VM/media/in-flight safety fixtures pass; all FR/NFR obligations pass; **all four Q20 gates + subjective criterion** pass. This is the v1 release gate.

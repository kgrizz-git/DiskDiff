# Changelog

All notable changes to DiskDiff are documented in this file (Keep a Changelog format; convention adopted from the template seed per `plans/archive/repo-setup.md` task 2 — public entries here, harness/internal work under `### Internal`; SemVer bumps are release hygiene owned by plan step 6).

## [Unreleased]

### Added

- MIT `LICENSE` — open-source v1 decision (Q14) recorded as DECISIONS.md entry D2 (2026-12-12).
- Visual design direction **Graphite Instrument** (DECISIONS.md D1) — three-option brainstorm at `dev-docs/brainstorms/BRAINSTORM-2026-12-12T1330-design-options-kimi.md`; master plan rule 7 and Phase-1A design notes make the shared product contract normative.

### Internal

- Phase-0 spike reports (2026-12-19) in `dev-docs/spikes/`: P0.1 exFAT deep-directory **GO** (bulk metadata 2.05M entries/s vs 1,261/s for readdir+stat; O(n²) directory mutation confirmed), P0.2 Rust/C ABI + Swift linkage proven (full-volume walk 150k entries/s at 16 threads; <60 s gate not yet met), P0.3 SQLite (~488 B/row; one 5M snapshot ≈ 2.44 GB exceeds NFR-003; growth card 20 s naive vs 24 ms on a true second launch from seal-time rollups), P0.4 identity (APFS container UUID via IOKit; exFAT inodes not remount-stable → matching-disabled; clone-ID ≠ inode), P0.5 TCC/distribution (per-directory FDA confirmed; signing works; notarization blocked on credentials).
- Pre-commit harness (`.pre-commit-config.yaml`): gitleaks working-tree scan, 5 MB large-file gate, file-size caps, TODO-limit, doc-freshness, rustfmt (inert until Phase 1), markdownlint.
- CI: fast lane (policy hooks, strict) + Phase-1-activating slow lane on a macOS runner + `security.yml` (gitleaks, TruffleHog history, Semgrep OWASP, osv-scanner) and Dependabot for Actions (monthly, minor+patch grouped).
- Template survey recorded in AGENTS.md ("Adopted tooling"): `.pre-commit-config.yaml`, file-size/doc-freshness/TODO-limit hook scripts, security workflow, dependabot, PR template, changelog convention — single files with reasons, no bulk copies.
- AGENTS.md grown with build/test command placeholders (Phase-1-owned), plan lifecycle + archive convention, changelog habit, doc-freshness/ownership policy, concurrent-agents ownership rule.
- Kimi plans-review repairs applied: FR-021 capability-grade matrix (P0.4), name clearance before bundle-ID freeze (P0.5), unowned FR-033/036/045/NFR-004 assigned, quality gates restored across 1A/1B, §7 exit wording, PR-template ownership, disclaimer timing, OI-13 resolved, Step-6 gate.
- Phase-1A scan foundation implementation on `phase-1a-impl` (PR #10): Rust engine/C ABI, schema v4 raw paths + v5 exact entry timestamps + v6 retained-entry query guard, persisted filter query ABI with one-at-a-time coalesced background queries and single-snapshot read transaction, crash-safe pending-row Trash audit, private other-user aggregate hiding (including followed alias/symlink roots, fail-closed unresolvable roots), symlink-resolved/folder-destination Time Machine preflight distinguishing real mount-root destinations from folder/ancestor refusals, unsigned persisted-query timestamp/id decode, live/saved extension-filter parity, collision-free saved-query keys, stale-minute query reschedule and abandoned pending-key cleanup on cached active results, folder sizes labelled as not computed instead of 0 B in the results list and Trash confirmation, disposable Trash test stores, README prerequisite/lint-directory fixes, process-isolated scan fixtures and privacy fixture cleanup, pinned SwiftLint/SwiftFormat CI tools (public changelog entry at 1A completion).
- Clearer list controls: click any column header to sort either way (live and saved results; replaces the Sort menu), filter menus that show their name and value, a note when filters may be hiding items, and Clear filters that also hides metadata files again. The C ABI adds sort codes 3–7 and `sort_ascending` in the former `reserved` field.
- Static folder sizes: descendant totals computed during the walk (once per folder for hardlink/clone groups, `≥` for partial folders), schema v7 folder columns, size filters/sorting over folders in live and saved results, freshly measured Trash confirmations and audit bytes, and ancestor totals that shrink after a Trash move.

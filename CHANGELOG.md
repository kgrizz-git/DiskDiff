# Changelog

All notable changes to DiskDiff are documented in this file (Keep a Changelog format; convention adopted from the template seed per `plans/archive/repo-setup.md` task 2 — public entries here, harness/internal work under `### Internal`; SemVer bumps are release hygiene owned by plan step 6).

## [Unreleased]

### Added

- MIT `LICENSE` — open-source v1 decision (Q14) recorded as DECISIONS.md entry D2 (2026-12-12).
- Visual design direction **Graphite Instrument** (DECISIONS.md D1) — three-option brainstorm at `dev-docs/brainstorms/BRAINSTORM-2026-12-12T1330-design-options-kimi.md`; master plan rule 7 and Phase-1A design notes make the shared product contract normative.

### Internal

- Pre-commit harness (`.pre-commit-config.yaml`): gitleaks working-tree scan, 5 MB large-file gate, file-size caps, TODO-limit, doc-freshness, rustfmt (inert until Phase 1), markdownlint.
- CI: fast lane (policy hooks, strict) + Phase-1-activating slow lane on a macOS runner + `security.yml` (gitleaks, TruffleHog history, Semgrep OWASP, osv-scanner) and Dependabot for Actions (monthly, minor+patch grouped).
- Template survey recorded in AGENTS.md ("Adopted tooling"): `.pre-commit-config.yaml`, file-size/doc-freshness/TODO-limit hook scripts, security workflow, dependabot, PR template, changelog convention — single files with reasons, no bulk copies.
- AGENTS.md grown with build/test command placeholders (Phase-1-owned), plan lifecycle + archive convention, changelog habit, doc-freshness/ownership policy, concurrent-agents ownership rule.
- Kimi plans-review repairs applied: FR-021 capability-grade matrix (P0.4), name clearance before bundle-ID freeze (P0.5), unowned FR-033/036/045/NFR-004 assigned, quality gates restored across 1A/1B, §7 exit wording, PR-template ownership, disclaimer timing, OI-13 resolved, Step-6 gate.

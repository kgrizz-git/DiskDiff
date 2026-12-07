# AGENTS.md — DiskDiff

## Purpose

DiskDiff is a native macOS (SwiftUI) + Rust-scan-engine disk usage analyzer whose differentiator is trustworthy growth/delta tracking with attribution. This repo is days old: spec draft under review, no source code yet.

## Layout

- `dev-docs/` — spec, decision log, brainstorms (copied from the research repo; see `dev-docs/README.md`). Read-only reference; update only deliberately.
- `plans/` — `MASTER_PLAN.md` plus one detailed plan per phase. Plans move to `plans/archive/` when complete.
- `tmp/` — scratch work (gitignored).

## Working rules

1. **Source precedence:** `dev-docs/DECISIONS.md` (binding) → `dev-docs/SPEC-*.md` (draft) → `dev-docs/brainstorms/` (rationale/evidence).
2. **No phase starts without explicit user go-ahead.** The master plan gates every phase; do not start the next one unprompted.
3. **Spec changes need a decision record.** If implementation forces a spec deviation, record it in `dev-docs/DECISIONS.md` (new dated entry) and flag it — never silently diverge.
4. **Verify, don't guess.** Empirical checks on this Mac beat assumptions (the spec's V-table exists because of this).
5. **Keep it small.** Prefer minimal diffs; no bulk scaffolding. The template seed repo (`~/MyCode/project-seed-template`, private) is a menu, not a mandate — adopt single files with a reason, never copy whole directories.

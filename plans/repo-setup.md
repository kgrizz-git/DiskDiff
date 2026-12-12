# Step 0 — Repo Setup

Last reviewed: 2026-12-12

**Status:** not started (skeleton README/AGENTS/.gitignore exist; this plan finishes the job)
**Spec refs:** Q14 (open-source v1), Q18, Q21; spec NFR-001, NFR-008, §6.
**Review input:** Step 5 + Kilo hygiene reviews, 2026-12-08 (both: security lane, macOS CI, coverage, caps, harness gaps).

## Goal

A trustworthy, minimal repo: correct license, honest README, working hooks + CI skeleton (fast AND slow lanes), durable agent rules. No application code.

## Tasks

1. **License.** Q14 says open-source for v1 but names no license. Choose one (MIT / Apache-2.0 / GPLv3 — weigh App Store compatibility and patent grant), add `LICENSE`, and record the choice as a dated entry in `dev-docs/DECISIONS.md` (Q14 follow-through — written down, not just enacted).
2. **Template survey.** Read `~/MyCode/project-seed-template` (private): `AGENTS.md` nav, `hooks/README.md`, `ci/README.md`, `.github/` examples, `policies/`. Adopt per-file with a one-line reason each. Explicitly do NOT copy: inventories, prompts, scaffolds, editor rulesets, medical/PHI gates. Adopt (review-verified 2026-12-08):
   - `hooks/.pre-commit-config.yaml` + scripts — the wiring this task promises. Enumerate hook ids explicitly: gitleaks (working tree), `check-added-large-files` (5 MB), `check_file_size.py` caps, TODO-limit hook, doc-freshness hook, rustfmt, markdownlint.
   - `policies/file-size-and-counts.md` — the numeric caps (line/file/binary limits). Enforced in hooks AND CI (CI mirrors with strict mode), never prose-only.
   - `policies/plans-and-todos.md` + `policies/commits-and-branches.md` — plan lifecycle states, todo caps, commit/branch conventions, public-repo review discipline.
   - `policies/doc-freshness.md` + `check_doc_freshness.py` — staleness windows + ownership for `dev-docs/` and `plans/`; prevents hand-copied-doc rot.
   - `ci/examples/security.yml` — TruffleHog-history + Semgrep + grype jobs adopted as the slow-lane security workflow (osv-scanner or cargo-audit for Rust deps alongside).
   - `policies/security-baseline.md` — one-page security floor table.
   - `.github/dependabot.yml` — automated dep-update PRs.
   - `policies/changelog-conventions.md` — start `CHANGELOG.md` at Step 0, not at release.
   - PR template (`.github/pull_request_template.md`, per template `pull_request_template`) — required from the first non-seed PR; branch protection means every change arrives as a PR, so the template must exist before Step 0 exits.
   Record the adopted list + reasons in the exit note; anything not listed above stays out until a phase plan asks for it.
3. **README.** Expand the seed into: what/why (2 lines), status + screenshots-later note, dev prerequisites (Xcode, Rust toolchain; note SwiftLint/SwiftFormat are NOT on this machine — add an install decision), how to run tests (once they exist). Keep the not-for-public-use disclaimer until the first real release (master plan rule 5 — the canonical timing).
4. **AGENTS.md.** Grow the seed with: build commands, test commands, plan lifecycle (`plans/` → `plans/archive/`), changelog habit, a 3-line doc-freshness/ownership policy, and a concurrent-agents rule (one owner per path; no cross-agent edits; branch per agent; never merge without explicit instruction). Point, don't paste, where the template already says it well.
5. **CI skeleton.** Two lanes (see template `ci/README.md` lane table):
   - Fast lane (<5 min, ubuntu): checkout, gitleaks working-tree scan, markdown/file-size checks, fmt checks.
   - Slow lane (macos runner — xcodebuild requires it): `cargo test`, `xcodebuild test`, clippy with `-D warnings`, SwiftLint full run, `security.yml` (osv-scanner/cargo-audit + TruffleHog full-history + Semgrep). Coverage jobs wired here once Phase 1 defines floors.
   No dead config: every job either runs green on a test PR or is explicitly marked as activating in Phase 1 (decide here).
6. **Branch protection.** `main` requires PR + passing CI once the remote exists. No direct pushes after seed.

## Exit

- `LICENSE` present, choice recorded as dated DECISIONS.md entry.
- `pre-commit install` + `run --all-files` green with enumerated hook ids.
- Fast + slow CI green on a test PR (or slow-lane jobs explicitly marked Phase-1-activating).
- `CHANGELOG.md` started.
- A short "adopted from template" note (file list + reasons) committed — proves step 2 happened minimally.

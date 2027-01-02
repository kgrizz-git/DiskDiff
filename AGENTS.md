# AGENTS.md — DiskDiff

Last reviewed: 2026-12-23

## Purpose

DiskDiff is a native macOS (SwiftUI) + Rust-scan-engine disk usage analyzer whose differentiator is trustworthy growth/delta tracking with attribution. Spec signed off 2026-12-18; Phase-1A engine + macOS app implementation is in progress (first part merged in PR #10).

## Layout

- `engine/` — Rust scan engine (`diskscan-engine`; lib `diskscan`, CLI `diskscan-cli`) behind a C ABI (`engine/include/diskscan.h` + `module.modulemap`).
- `macos/` — SwiftUI app. `macos/project.yml` is the xcodegen source; `macos/DiskDiff.xcodeproj` is generated and committed. Bundle ID placeholder `io.github.kgrizz-git.DiskDiff.dev` is **not frozen** (OI-06 pending).
- `dev-docs/` — spec, decision log, brainstorms, Phase-0 spike reports (`dev-docs/spikes/`). Reference material; update only deliberately.
- `plans/` — `MASTER_PLAN.md` plus one detailed plan per phase (0, 1A, 1B, 2, 3, and repo-setup/polish). Completed plans move to `plans/archive/`; a plan's `Status:` header carries its lifecycle state (not started → in progress → complete/abandoned).
- `hooks/scripts/` — policy check scripts wired by `.pre-commit-config.yaml` (adopted from the template seed).
- `CHANGELOG.md` — public entries; harness/internal work under `### Internal` (see the changelog convention).
- `tmp/` — scratch work (gitignored).

## Working rules

1. **Source precedence:** `dev-docs/DECISIONS.md` (binding) → `dev-docs/SPEC-*.md` (signed off 2026-12-18) → `dev-docs/brainstorms/` (rationale/evidence).
2. **No phase starts without explicit user go-ahead.** The master plan gates every phase; do not start the next one unprompted.
3. **Spec changes need a decision record.** If implementation forces a spec deviation, record it in `dev-docs/DECISIONS.md` (new dated entry) and flag it — never silently diverge.
4. **Verify, don't guess.** Empirical checks on this Mac beat assumptions (the spec's V-table exists because of this).
5. **Keep it small.** Prefer minimal diffs; no bulk scaffolding. The template seed repo (`~/MyCode/project-seed-template`, private) is a menu, not a mandate — adopt single files with a reason, never copy whole directories.
6. **Doc freshness and ownership.** Durable docs (`README.md`, `AGENTS.md`, everything in `dev-docs/` except date-prefixed SPEC documents and `brainstorms/`, and every `plans/*.md`) carry a `Last reviewed: YYYY-MM-DD` marker near the top; the marker asserts re-read accuracy as of that date (180-day soft / 365-day hard staleness gates, enforced by `hooks/scripts/check_doc_freshness.py`). Re-read before bumping — bumping without reading defeats the policy.
7. **Concurrent agents: one owner per path.** Multiple agents never edit the same file in one working tree — branch per agent, keep file ownership disjoint, and never merge anything without an explicit user instruction (reviews are read-only and run against a committed tree).

## Build and test commands

Phase-1 code exists. Engine (repo root, Rust workspace; artifacts in `target/`):

```bash
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
cargo llvm-cov --workspace --fail-under-lines 85     # floor decided 2026-12-19
```

App (`macos/`; regenerate the project after editing `project.yml`):

```bash
cd macos && xcodegen generate
xcodebuild test -scheme DiskDiff -destination 'platform=macOS'
xcodebuild test -scheme DiskDiffUI -destination 'platform=macOS'   # GUI tests; need Automation Mode
swiftlint lint --strict
swiftformat --lint .
```

Harness commands:

```bash
pre-commit run --all-files                                  # all policy + secret hooks
pre-commit run gitleaks-tree --all-files                    # working-tree secret scan
python3 hooks/scripts/check_file_size.py <files>             # caps (soft-gated locally)
POLICY_WARN_AS_ERROR=1 python3 hooks/scripts/check_file_size.py <files>   # caps as CI runs them
```

## Adopted tooling (template survey, `plans/archive/repo-setup.md` task 2)

Single files adopted from `~/MyCode/project-seed-template`, each with its reason:

| File | Why |
|---|---|
| `.pre-commit-config.yaml` | The local gate the plan promised; enumerated hook ids, soft-gates locally, strict in CI |
| `hooks/scripts/check_file_size.py` | Numeric line/byte caps enforced in hooks AND CI, never prose-only |
| `hooks/scripts/check_doc_freshness.py` | Staleness gates for the doc tree (paths extended to `dev-docs/` + `plans/` for this repo; date-prefixed SPEC documents/brainstorms exempt — they carry their own dating/status) |
| `hooks/scripts/check_todo_limits.py` | Caps living backlog files before they become zombie checklists |
| `.github/workflows/ci.yml` + `.github/workflows/security.yml` | Two-lane CI per the template lane table + the security slow lane (TruffleHog history, Semgrep, osv-scanner) |
| `.github/workflows/codeql.yml` | CodeQL deep SAST for the Rust engine (build mode `none`, macOS runner) and Actions workflows (Linux runner); Swift lane deferred to 1B (Phase-1-start deferred decision, resolved 2027-01-01 — see DECISIONS.md) |
| `.github/dependabot.yml` | Automated Actions updates |
| `.github/pull_request_template.md` | Required from the first non-seed PR (branch protection makes every change a PR) |
| changelog convention (public + `### Internal` split) | Started at Step 0 so harness work is recorded from the first commit |

Not adopted, deliberately: medical/PHI strict gate family, structural sensitive-data gates (no config exists — inert), ruff (no Python app code), shellcheck (no shell yet), yamlfmt, Semgrep-as-hook (it lives in the security lane instead). The template's `policies/*.md` prose companions (file-size/counts, plans-and-todos, doc-freshness, security-baseline, changelog) are not copied either — their numeric rules live in the hook scripts and AGENTS.md rule 6, and duplicating prose would create two sources of truth.

# Step 0 — Repo Setup

**Status:** not started (skeleton README/AGENTS/.gitignore exist; this plan finishes the job)
**Spec refs:** Q14 (open-source v1), Q18, Q21; spec NFR-001, NFR-008, §6.

## Goal

A trustworthy, minimal repo: correct license, honest README, working hooks + CI skeleton, durable agent rules. No application code.

## Tasks

1. **License.** Q14 says open-source for v1 but names no license. Choose one (MIT / Apache-2.0 / GPLv3 — weigh App Store compatibility and patent grant), add `LICENSE`, record the choice in `dev-docs/DECISIONS.md`.
2. **Template survey.** Read `~/MyCode/project-seed-template` (private): `AGENTS.md` nav, `hooks/README.md`, `ci/README.md`, `.github/` examples, `policies/plans-and-todos.md`. Adopt per-file with a one-line reason each. Explicitly do NOT copy: inventories, prompts, scaffolds, editor rulesets, medical/PHI gates. Expected take: `.gitignore` hardening (already seeded — verify), one pre-commit config (secret scan + file-size + lint), one fast CI workflow (lint/fmt + placeholder test job), PR template.
3. **README.** Expand the seed into: what/why (2 lines), status + screenshots-later note, dev prerequisites (Xcode, Rust toolchain), how to run tests (once they exist). Keep the not-for-public-use disclaimer until step 5.
4. **AGENTS.md.** Grow the seed with: build commands, test commands, plan lifecycle (`plans/` → `plans/archive/`), changelog habit. Point, don't paste, where the template already says it well.
5. **CI skeleton.** One workflow, fast (<5 min): checkout, secret scan, markdown/file-size checks, plus stub jobs for `cargo test` / `xcodebuild test` that fail loudly-but-clearly until code exists (or are added when code lands — decide here, don't leave dead config).
6. **Branch protection.** `main` requires PR + passing CI once the remote exists. No direct pushes after seed.

## Exit

- `LICENSE` present, choice recorded.
- `pre-commit install` + `run --all-files` green.
- CI green on a test PR.
- A short "adopted from template" note (file list + reasons) committed — proves step 2 happened minimally.

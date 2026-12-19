# DiskDiff

Last reviewed: 2026-12-18

**Disk usage, with a history.** A native macOS GUI for finding large files and folders on the local Mac and attached drives — with filtering and sorting that surface what was *created recently or grew a lot recently*. Growth/delta tracking with attribution is the differentiator; see `dev-docs/` for the full story.

> **Status: very early — not for public use yet.** There is no code, no build, no release, and no binary. The design spec was signed off on 2026-12-18; no phase has started. If you found this repo, come back later. (This disclaimer stays until the first real release — master plan rule 5.)

## Where things stand

- `dev-docs/SPEC-2026-12-05T2017-kimi-draft.md` — design spec (signed off 2026-12-18)
- `dev-docs/DECISIONS.md` — the 21 decided product questions + later adjudications (incl. D1: Graphite Instrument design direction, D2: MIT license)
- `dev-docs/brainstorms/` — the research brainstorms + the visual design directions
- `plans/MASTER_PLAN.md` — the build plan; start there
- `CHANGELOG.md` — what has changed so far (unreleased)

## Developing

Prerequisites (macOS):

- **Xcode** (latest stable) and the Rust toolchain (`rustup`, cargo, rustfmt — verified on the maintainer's machine).
- **SwiftLint and SwiftFormat are NOT installed by default** — the install mechanism and version pinning are decided at repo setup / Phase 1 (tracked in `plans/phase-1a-scan-foundation.md`); CI enforces them from the slow lane once macOS source lands.
- **pre-commit** (`pip install pre-commit`) — the hooks are the local gate; CI mirrors them.
- **gitleaks** (`brew install gitleaks`) — the secret-scan hook runs it directly; CI installs a pinned copy on the fast lane.

```bash
pre-commit install          # one-time
pre-commit run --all-files  # run every hook against the tree
```

Build and test commands arrive with Phase-1 code — the crate/app names are decided in `plans/phase-1a-scan-foundation.md`, and AGENTS.md records them there. The CI slow lane activates automatically **for the layout Phase-1A defines**: a **root-level `Cargo.toml`** turns on the Rust jobs, and an **`.xcodeproj`/`.xcworkspace` bundle sitting at most three directory levels below the repo root** (i.e. `App.xcodeproj`, `macos/App.xcodeproj`, or `macos/ui/App.xcodeproj`) turns on the Xcode jobs — if that phase chooses a layout outside those bounds, it updates the guards there. No placeholder commands here.

## Working in this repo

See `AGENTS.md` for agent working rules. Each build phase begins only on explicit instruction — see the master plan. Contributions arrive as PRs only; `main` requires PR + passing CI.

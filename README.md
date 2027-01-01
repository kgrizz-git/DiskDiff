# DiskDiff

Last reviewed: 2027-01-01

**Disk usage, with a history.** A native macOS GUI for finding large files and folders on the local Mac and attached drives — with filtering and sorting that surface what was *created recently or grew a lot recently*. Growth/delta tracking with attribution is the differentiator; see `dev-docs/` for the full story.

> **Status: very early — not for public use yet.** Phase-1A engine + macOS app code exists, but there is no release or binary yet; remaining 1A work is tracked in `plans/phase-1a-scan-foundation.md`. If you found this repo, come back later. (This disclaimer stays until the first real release — master plan rule 5.)

## Interrupted scans

A scan that is cancelled, fails, or is interrupted keeps a partial result, labeled incomplete, once it has saved a checkpoint. After a relaunch the app shows the newest saved scan and offers Resume. To see an older one, enter its folder. A saved scan appears only when its folder is at the same path and the system reports the same volume and device for it. If another process may still own the scan, the app offers Check again and Discard checkpoint instead. A partial result can never become a baseline.

The command-line tool saves results only when given both `--db` and `--container`. Add `--resume` to continue an interrupted scan of the same folder:

```bash
cargo run --release --bin diskscan-cli -- <folder> --db <file> --container <id> [--resume]
```

## Where things stand

- `engine/` — Rust scan engine + C ABI (`cargo test --workspace`, `cargo llvm-cov --workspace --fail-under-lines 85`)
- `macos/` — SwiftUI app (`macos/project.yml`; generated `DiskDiff.xcodeproj`)
- `AGENTS.md` — working rules, build/test commands, and repo conventions
- `dev-docs/SPEC-2026-12-05T2017-kimi-draft.md` — design spec (signed off 2026-12-18)
- `dev-docs/DECISIONS.md` — the 21 decided product questions + later adjudications (incl. D1: Graphite Instrument design direction, D2: MIT license)
- `dev-docs/brainstorms/` — the research brainstorms + the visual design directions
- `plans/MASTER_PLAN.md` — the build plan; start there
- `CHANGELOG.md` — what has changed so far (unreleased)

## Developing

Prerequisites (macOS):

- **Xcode** (latest stable) and the Rust toolchain (`rustup`, cargo, rustfmt, clippy — verified on the maintainer's machine).
- **XcodeGen** (`brew install xcodegen`) — regenerate `macos/DiskDiff.xcodeproj` after editing `project.yml`.
- **cargo-llvm-cov** (`cargo install cargo-llvm-cov --locked`) — coverage gate command.
- **SwiftLint and SwiftFormat** — CI's slow lane pins versions and checksums; install matching versions locally for the lint gates.
- **pre-commit** (`pip install pre-commit`) — the hooks are the local gate; CI mirrors them.
- **gitleaks** (`brew install gitleaks`) — the secret-scan hook runs it directly; CI installs a pinned copy on the fast lane.

```bash
pre-commit install          # one-time
pre-commit run --all-files  # run every hook against the tree
```

```bash
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
cargo llvm-cov --workspace --fail-under-lines 85
```

```bash
(cd macos && xcodegen generate)   # after editing project.yml
(cd macos && xcodebuild test -scheme DiskDiff -destination 'platform=macOS')
(cd macos && xcodebuild test -scheme DiskDiffUI -destination 'platform=macOS')  # GUI tests; need Automation Mode
swiftlint lint --strict
swiftformat --lint .
```

The CI slow lane activates from the checked-in layout: a root-level `Cargo.toml` enables the Rust jobs and `macos/DiskDiff.xcodeproj` enables the Xcode jobs.

## Working in this repo

See `AGENTS.md` for agent working rules. Each build phase begins only on explicit instruction — see the master plan. Contributions arrive as PRs only; `main` requires PR + passing CI.

# Step 6 — Repo Polish (after the v1 release)

Last reviewed: 2026-12-12

**Status:** not started — blocked on the v1 release (Phase-2 exit) + user go
**Rule:** no badges, release docs, or marketing copy until the app does something (master plan rule 5).

## Goal

Make the public repo presentable without overstating maturity.

## Tasks

1. **Badges** (only what is true): CI status, license, platform (macOS), latest release — only after CI exists and a release exists. Never add a badge for a check that doesn't run.
2. **README for strangers:** screenshots/GIF of the "what changed" card, install options, 30-second tour, link to spec summary, honest limitations (exFAT caveats, TM opt-in, no Windows/NAS).
3. **Docs pass:** `dev-docs/` stays as history; add short `docs/` (usage, FAQ, troubleshooting TCC/FDA, uninstall). Archive completed `plans/*` → `plans/archive/`.
4. **Release hygiene:** versioning scheme, `CHANGELOG.md`, signed/notarized distribution story (spec NFR-008), GitHub release checklist.
5. **Issue templates**, contribution note (drive-by PRs welcome / not yet — decide here). The PR template was established in Step 0 (branch protection makes every change a PR) and is only refined here — not created.
6. **Name follow-through:** OI-06 final checks (App Store Connect + USPTO TESS) already ran in P0.5 before the bundle-ID freeze — this step only verifies distribution assets use the frozen identity.

## Exit

A stranger can install, run, and evaluate DiskDiff in under 10 minutes; every badge is backed by something real; the not-for-public-use disclaimer is gone because it is no longer true.

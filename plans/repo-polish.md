# Step 5 — Repo Polish (after something real works)

**Status:** not started — blocked on working app + user go
**Rule:** no badges, release docs, or marketing copy until the app does something (master plan rule 5).

## Goal

Make the public repo presentable without overstating maturity.

## Tasks

1. **Badges** (only what is true): CI status, license, platform (macOS), latest release — only after CI exists and a release exists. Never add a badge for a check that doesn't run.
2. **README for strangers:** screenshots/GIF of the "what changed" card, install options, 30-second tour, link to spec summary, honest limitations (exFAT caveats, TM opt-in, no Windows/NAS).
3. **Docs pass:** `dev-docs/` stays as history; add short `docs/` (usage, FAQ, troubleshooting TCC/FDA, uninstall). Archive completed `plans/*` → `plans/archive/`.
4. **Release hygiene:** versioning scheme, `CHANGELOG.md`, signed/notarized distribution story (spec NFR-008), GitHub release checklist.
5. **Issue/PR templates**, contribution note (drive-by PRs welcome / not yet — decide here).
6. **Final name check:** OI-06 follow-through — App Store Connect availability + USPTO TESS search before freezing bundle ID and distribution assets.

## Exit

A stranger can install, run, and evaluate DiskDiff in under 10 minutes; every badge is backed by something real; the not-for-public-use disclaimer is gone because it is no longer true.

# Step 2 — Phase-1A Scan Foundation (no baselines UI)

Last reviewed: 2026-12-24

**Status:** in progress (2026-12-24) — Phase-1A implementation on `phase-1a-impl` (PR #10): Rust engine/C ABI, schema v6, persisted filter-query ABI, crash-safe Trash audit + subtree protection, SwiftUI scan-state surfaces, and quality gates (Rust 85% / Swift 75% floors). Remaining blocking 1A scope is listed below.
**Spec refs:** §7 Phase 1 (1A slice); FR-001–FR-014, FR-023 (scan half), FR-025–FR-027, FR-029–FR-031, FR-033 (P1 portion: launch + virtualized workhorse list), FR-036 (static), FR-040, FR-041–FR-045 as tagged; NFR-004 (≥10,000-row virtualization + VoiceOver/keyboard parity); Q11 cold start.
**Review input:** DeepSeek review 2026-12-08 (Phase-1 split: this phase must be exitable on its own).

## Goal

Scan honestly and explore current state — no baseline acknowledgement UI, no history, no growth. The app answers "what is big" and "what's new" from a single complete scan. Persistence exists only as stored snapshots the UI does not yet compare.

## Scope

- Container selection: TM destination volumes are excluded from scans in 1A via fail-closed scan preflight (configured destinations are refused when scanned, inside a folder destination, or on the destination volume; a separately mounted real-volume destination is skipped by `prune_mounts` so ancestor scans remain allowed; backup markers and unknown status are refused; the picker itself is not filtered yet — DECISIONS.md 2026-12-22/2026-12-24); 1B adds the visible picker section and per-volume opt-in (FR-052). 1A otherwise scans internal + user-picked attached volumes.
- Bounded parallel full scans with progress/cancel/resume/partial results and slow-subtree controls (FR-004–FR-007). **P0 evidence (2026-12-19):** bulk metadata (`getattrlistbulk`) is the required primitive on APFS and exFAT (2.05M entries/s on fskit exFAT vs 1,261/s for per-entry `readdir`+`stat`); the walk must stop at `st_dev` mount boundaries (an unbounded walk crossed `/System/Volumes/Data/Volumes` into external drives); per-entry `symlink_metadata` measured 87 s at 16 threads on the 13M-entry internal volume, so the credible path to the <60 s gate is bulk metadata (projected — a full-volume APFS bulk run was not measured).
- Identity-based accounting before display totals: hardlinks dedupe by `(dev, ino)`, APFS clones by clone-ID (`ATTR_CMNEXT_CLONEID`/`CLONE_REFCNT`, requested in `forkattr` with `FSOPT_ATTR_CMN_EXTENDED`), and firmlink paths are one identity (P0.2: 3.13M entries with `nlink > 1` on the internal volume; P0.4: `du` double-counts a 100 MB clone as 200 MB). exFAT `st_blocks` is unreliable, so on-disk size there comes from bulk `ATTR_FILE_DATAALLOCSIZE` (P0.1).
  - **`du`-gate basis for clones (decision 2026-12-19):** the AC4 `du` comparison uses a per-path on-disk sum (each clone path counted, as `du` does), while the displayed default total dedupes clones by clone-ID (physical footprint). Both come from the same scan; the 5% tolerance is unchanged. Hardlinks are deduped in both bases (`du` counts a hardlinked inode once). The 50-folder acceptance sample explicitly includes a clone-bearing fixture folder. The report records both totals for it, and the **deduped total must equal the fixture's expected physical footprint (≈100 MB for the P0.4 fixture)** as a named pass/fail check. The whole-volume `df` reconciliation (2%) uses the deduped total (the basis `df` reports); the folder-level `du` gate (5%) uses the per-path sum.
- Two-size list, created/modified/kind/depth/junk filters, bundle/noise rules (FR-008–FR-012, FR-025–FR-027, FR-029–FR-031).
- Current-user permissions with per-directory remediation (FR-013); incomplete-scan banners, never silent omissions.
- Cold-start "what's new" as the launch experience (FR-014).
- Explain/provenance on every number (FR-036 static portion).
- Reveal in Finder, Copy Path, confirmed Trash-only deletion with denylist + in-flight protection (FR-040–FR-044); audit log entries written (surfaced in 1B).
- SQLite schema implemented as specified (incl. `alias_of_path`, birth index, WAL single-writer), with the P0-exit Q4 decisions (DECISIONS.md 2026-12-19): 10 MiB floor with month-bucketed `small_file_rollups`, per-folder totals in `rollup_cache` at seal, retention of the newest 2 full snapshots plus a rollup-only tail capped at 3.
- **Quality gates wired from the first commit (inherited unchanged by 1B).** Coverage floors (decided 2026-12-19): **Rust ≥85% lines** via `cargo-llvm-cov --fail-under-lines 85`, **Swift ≥75% line coverage** via the xccov report threshold; ratchet only upward afterward; floors enforced **repo-wide** and gated in slow-lane CI. Lint/type matrix: clippy `-D warnings`, `cargo fmt --check`, SwiftLint, SwiftFormat, Xcode warnings-as-errors, markdownlint. Hooks run the fast subset (fmt, markdownlint); CI runs the full matrix (slow lane, wired in Step 0 task 5). NFR-004's virtualization and full keyboard/VoiceOver list parity are 1A obligations.

## Notes for the implementer

- **Pending P0.5 items that gate app identity:** the bundle ID is not frozen (OI-06 App Store Connect + USPTO clearance pending the user), and notarization needs an App Store Connect issuer ID or a keychain profile. TCC identity and entitlements depend on the bundle ID, so resolve it before the first TCC-sensitive test.
- Layout decision lives here: Rust engine crate + C ABI + CLI head from day one (spec §5.1, NFR-006); SwiftUI app contains presentation only. Decide crate/app names in this phase.
- **On-disk layout (CI guards depend on it):** record where `Cargo.toml` and the Xcode project/workspace live. The slow-lane guards activate on a **root-level `Cargo.toml`** and on an **`.xcodeproj`/`.xcworkspace` bundle at most three directory levels below the repo root** (e.g. `App.xcodeproj`, `macos/App.xcodeproj`, `macos/ui/App.xcodeproj`) — if the chosen layout falls outside those bounds (e.g. `apps/macos/ui/App.xcodeproj`, a nested crate workspace), update `.github/workflows/ci.yml` guards accordingly before the first commit of that layout.
- No treemap, no watcher, no auto-delete (deferred per Q5/Q6/Q19). No growth UI of any kind (Q11) — not even disabled columns.
- Only complete scans back anything; partial/approximate results are labeled and cannot be sealed (FR-023 scan half).
- **Visual design (D1):** implement per `BRAINSTORM-2026-12-12T1330-design-options-kimi.md` — Graphite Instrument. The shared product contract and the three "regardless of direction" decisions (provenance with every number, list row perfected first, ≥90% neutral surfaces) are normative for the presentation layer. **1A renders only the scan-state surfaces:** the 112 pt mono size column (fixed-width, right-aligned), the created-window pill (`Created · Last 7 days ▾`), `What's new` cold-start copy, the provenance line above the list (scan dates, size basis, completeness, exclusions, Explain — created-window provenance only; no baseline concepts), honest top-N status (`Top 500 of 1,024,441 matching entries`), `On disk` default with logical inspectable (FR-011), Hide-junk always visible with per-view default (FR-031), ≥4.5:1 contrast (targets ≥15:1 primary text), Reduce Transparency/Motion and Increase Contrast respected, 120–180 ms crossfade-only motion. **Deferred to Phase 2 — not 1B, which is still growth-free:** the 120 pt Δ / 108 pt rate / 88 pt responsibility columns, the historical `Since 5 Dec 2026 ▾` pill mode and its never-moving behavior (FR-032), the glyph+sign+text treatment for every delta, and the `What changed` card/copy — all owned by `plans/phase-2-growth-attribution.md`. Deviation needs a new dated DECISIONS.md entry. Copy style: plain language (`Created approximately`, never `snapshot differential`), per Graphite Option 1 §2.
- **Design review checkpoint:** before 1A exit, the UI is re-reviewed against the design doc (tokens, type scale, density 30pt rows/52pt toolbar/34pt pill/220pt sidebar, motion 120–180ms crossfades, no count-ups) — the first of the per-phase D1 conformance reviews required by master plan rule 7. This is in addition to the spec gates, not a replacement for them.

## Remaining required work and recorded follow-ups

- **Required 1A work (blocking exit):** checkpoint/resume; scan-state D1 conformance (including NFR-004 ≥10,000-row virtualization + VoiceOver/keyboard parity — the current Top-500 display cap needs an explicit conformance decision); and the <60 s full-scan timing gate. Remaining 1A scope UI items: FR-014 cold-start snapshot reload/what's-new, FR-010 bundle collapse, and FR-029 content-kind/glob/custom-range UI filters.
- **Required 1A work (blocking exit) — static folder sizes (SPEC §3.1):** compute each folder's logical and on-disk totals from its included descendants as of the scan, and use the same totals everywhere a folder size appears. After a Trash move, ancestor totals must not stay stale. Uses:
  - the results list size columns (FR-011, FR-033), replacing the interim `—` / "not computed" label;
  - size filters and descending size sorting (FR-025), in both the live and saved-query paths. Both currently treat folders as 0 bytes, so Folders with "> 1 GB" returns an empty list and folders sort last;
  - every Trash confirmation (FR-042), replacing the interim "not computed" text;
  - the Trash audit log (FR-045), where `beginTrash` currently records 0 bytes for a folder.

  Prerequisites for all of the above:

  - **Partial scans:** cancelled scans and scans with unreadable paths are never sealed, so they have no `rollup_cache` row, and the app holds only capped rows. The engine must compute totals from the full entry stream for these scans too, labeled partial.
  - **Logical totals:** `rollup_cache` holds on-disk descendant totals only, so logical totals need new aggregation.
  - **Counting basis (DECISIONS.md 2026-12-24):** each hardlink or clone group counts once per folder, for both on-disk and logical totals. A multi-item Trash confirmation counts each group once across the whole selection. `rollup_cache` does not do this yet: it counts each group once per snapshot and, for groups spanning the 10 MiB floor, charges the sub-floor member's parent, so the large member's parent can undercount. The footer's logical total sums every path, so it can exceed the scan root's folder size; Explain must state both bases. The AC4 `du` gate keeps its per-path clone basis (DECISIONS.md 2026-12-19).

- **1B/master-plan follow-ups:** the IOKit volume picker, baseline export/import, and the explained TM per-volume opt-in.
- **Recorded non-blocking follow-ups:**
- Growth folder roll-ups (FR-020, P2) stay deferred to Phase 2 behind the FR-021 move tests. This covers folder deltas and deleted-child negatives only, not the static folder sizes required above.
- Shared-content indicator (requested 2026-12-24): mark files that are hardlinked or cloned, and mark a folder only when it holds shared content that also exists outside it, since those are the folders whose sizes overlap with others and whose removal may free less than shown. Show the same caveat in the Trash confirmation. Links or clones outside the scanned root count too: `nlink` is already in the ABI, but the clone reference count is read in `bulk.rs` and dropped, so it must be exposed first.
- Mount discovery still stats every mount path (can block on hung mounts); an empty `getmntinfo` backstop is mitigated by the `st_dev` check, and `ATTR_DIR_MOUNTSTATUS` could replace it.
- The readdir fallback still has a check/read race for discovered children; the symlinked-root exemption is intentional.
- Trash restore remains pending (no restore UI yet); the audit row is written before the move and finalized after it (a crash leaves the pending row as record).
- Mount-pruned scans record `mount-points-skipped:N` but not the individual mount paths.
- Non-UTF-8 raw issue rows are stored in `scan_issues` (`kind='non_utf8_path'`) but not exposed through the issue query ABI yet.
- Hidden other-user basis: persisted snapshot `total_ondisk` uses the scan physical total including hidden bytes, while `entry_count`/`total_logical`, folder rollups, and saved-query totals exclude hidden rows; align bases in 1B.
- `/Users/Shared` and other `/Users/<x>` homes are conservatively hidden as other-user details (safe direction; counts stay in aggregates); revisit documentation/exceptions in 1B.
- Pending `<60 s` timing-gate risks: the emitter thread builds hex ids byte-by-byte plus two C classifier calls per entry, and main re-sorts capped 20k `rows`/`recentRows` on each flush; measure and optimize (lazy fields/heap caps) under the gate.
- Schema v6 (`entries_retained`): complete rollup-only tail snapshots stay recorded as retained=0 after retention deletes their entry rows; persisted query ABI rejects them instead of returning false empty results.
- Pre-v4 snapshots decode valid UTF-8/U+200B encoded paths losslessly and skip unrecoverable non-UTF-8 old rows (new snapshots store raw_path); a historical backfill can be added if old snapshots are ever surfaced.
- Retention's container key includes the scanned root (Q1 fallback), so many scanned roots each keep 2 full + 3 tail snapshots and can exceed the 2 GiB budget; replace with volume/container identity when the IOKit picker lands.
- Trash protection refuses a folder whose subtree contains a protected descendant but reports only "protected", not which descendant blocked it.
- The tmutil preflight waits for process exit before draining stdout; output larger than the pipe buffer would hit the 3 s timeout and fail closed.
- Other-user unreadable paths count toward `unreadable`/incomplete without a visible `scan_issue` row (details remain private).
- Persisted-query scheduling is triggered from read getters (`filtered`/`knownRows`) as an idempotent side effect; move it to an explicit view task when filter state is refactored.
- Pre-epoch timestamps stay deferred: `entry.rs` already stores 0 when a time is unavailable or before the Unix epoch.
- Query ABI cutoffs stay `i64`; a cutoff greater than `i64::MAX` cannot be expressed and is deferred.
- 1B may allow whole-bundle `.app` root Trash with a context-aware subtree denylist that still blocks nested bundles, media libraries, and other protected descendants. 1A keeps the conservative whole-bundle refusal.

## Exit

All P1-tagged obligations in 1A scope, applicable NFRs, and safety tests pass; cold-start (<20 s), full-scan (<60 s excl. flagged slow dirs), and rewritten-AC4 `du`+`df` agreement gates pass (P0 evidence: cold-start is credible at 2–5 ms to first batch; bulk metadata is the credible path to the full-scan gate, see Scope); the clone-fixture deduplicated-total check passes; repo-wide coverage floors met and gated in CI; the pre-exit D1 design conformance review (rule 7) is done. Growth-card gate is N/A. This exit unblocks 1B — it is not a release.

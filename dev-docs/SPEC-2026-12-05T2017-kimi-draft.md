# DiskDiff — design specification

**Status:** SIGNED OFF 2026-12-18 — user sign-off complete (five points recorded in `DECISIONS.md`, 2026-12-18); build happens in this repo (`~/MyCode/DiskDiff`) only on explicit user go-ahead per phase. (Rev. history: 2026-12-08 DeepSeek review findings folded in.)
**Date:** 2026-12-05T2017
**Working name:** DiskDiff (collision check pending)
**Tagline:** Disk usage, with a history.

## 1. Product overview and positioning

DiskDiff is a native macOS GUI for finding large files and folders on the local Mac and attached USB/Thunderbolt drives, then answering **“what changed since when, and what’s responsible?”** It treats time—not the folder tree—as the primary axis. Every historical number carries a visible baseline/date stamp and an explanation of its scope and exclusions.

The product has three tiers:

| Tier | Question | Value |
|---|---|---|
| Size | What is big now? | Table stakes: large-item list, filters, and safe actions. |
| Delta | What appeared, grew, or was reclaimed since a chosen baseline? | The differentiator: per-item and folder deltas plus rate/day. |
| Attribution | What likely caused it? | Recognizable causes such as Docker, `node_modules`, caches, and downloads, paired with conservative safety guidance. |

The cold-start experience is useful without history: birthtime (with an explicitly approximate mtime fallback) powers “what’s new.” Once the user has explicitly created a baseline and a later comparison exists, launch instead presents the “what changed” card: net change, the few causes responsible for most of it, and the baseline date. A sortable list remains the workhorse; top movers answer the core job without requiring users to interpret a visualization.

The working competitor survey from the brainstorms is directional, not a fresh market audit: DaisyDisk/GrandPerspective/WizTree emphasize current size, `du`/ncdu provide lists without product-level history, and TreeSize is closest on run comparison. DiskDiff’s defensible whitespace is trustworthy growth plus attribution, not another space-only map.

**Source precedence:** `DECISIONS.md` Q1–Q21 is binding; the Step 5 brainstorm supplies verified evidence V1–V25; the original brainstorm supplies additional interaction detail. “V” claims below were verified on the reference Mac, not asserted as universal filesystem behavior.

## 2. Goals and explicit non-goals

### Goals

- Scan APFS and attached exFAT/HFS+ USB/Thunderbolt drives, with NTFS best-effort only if it adds no driver or support burden (Q2, Q10).
- Make created/modified time windows and minimum size useful on the first scan.
- Persist user-acknowledged baselines and calculate net/gross change, per-item deltas, folder roll-ups, and growth/day after move/rename handling is trustworthy (Q7–Q12).
- Attribute growth conservatively and distinguish “recognizable cause” from “safe to delete” (Q19).
- Provide Reveal in Finder, Copy Path, and confirmed Trash-only deletion with protected-path and in-flight-file guardrails.
- Stay local-only, free/open-source for v1, notarized, current-user scoped, and useful without accounts or background processes (Q14, Q18, Q21).
- Keep the Rust engine reusable by a future Windows frontend through a narrow C ABI (Q3).

### Explicit non-goals and deferrals

- **NAS/SMB:** excluded because the blocker is semantic, not merely slow `stat` calls. Other clients can mutate a share between scans, so a local baseline would attribute change to the wrong actor or to this Mac.
- **Cloud sync/accounts/telemetry:** none. Baselines never synchronize automatically (Q21). Explicit file export/import is not sync. Detecting an online-only placeholder does not imply downloading or managing cloud content.
- **Automatic cleaning:** no auto-delete, scheduled deletion, pre-checked deletion batches, or “one-click clean” promise (Q19).
- **Windows:** deferred. A later Windows product means a new frontend over the same Rust engine, not a cross-platform v1 UI (Q3). USN support is likewise later.
- **Treemap:** deferred to Phase 2, not MVP Phase 1 (Q5). It must never be the sole representation of information.
- **Resident watcher:** deferred to optional Phase 3 FSEvents/USN support (Q6); v1 scans on demand.
- **Other users’ file details:** current user only; only a single unlabeled aggregate for other users may be shown when readable (Q18).
- **Cross-device move fingerprinting, sunburst, folder-history sparklines, and filesystem-snapshot differencing:** not foundational v1 features. Sparklines and report exports are Phase 3 candidates; sunburst is cut.

## 3. Functional requirements

“Must” requirements are testable release obligations. Phase tags are P1, P2, or P3; unnumbered explanatory text does not relax them. Sources are repeated in §11.

### 3.1 Scanning and filesystem semantics

- **FR-001 (P1; Q1; V5, V18):** The volume picker and database must identify one disk by APFS container/physical-store UUID, with child volumes, and fall back to volume UUID on non-APFS. Mount paths are labels, never identity. A topology fixture with multiple APFS volumes must produce one selectable container.
- **FR-002 (P1; Q1, Q10; V5, V6, V19):** APFS scanning must present one logical tree, fold Data/system roles into the container, follow firmlinks only as that logical tree, and never separately count `/` and `/System/Volumes/Data` or the sealed root snapshot. Tests must show no double counting.
- **FR-003 (P1; Q2, Q10; V3, V4, V16, V23):** APFS and exFAT attached drives are release scope, HFS+ is provisional pending P0.4 fixtures (birthtime + topology; if unproven, HFS+ is excluded from v1 by recorded decision, never silently), and NTFS is best-effort only if free. SMB/NAS must not be offered as a supported scan target. exFAT support remains conditional on the Phase-0 GO gate.
- **FR-004 (P1; Q2, Q17; V14–V16, V25):** Traversal must use bounded parallel directory work and bulk metadata (`getattrlistbulk` where supported) rather than a GUI walk or unconditional `readdir`+`stat` per entry. A slow directory must not block unrelated workers; fast passes omit xattrs/ACLs/FinderInfo until needed.
- **FR-005 (P1; Q17; V15, V23):** Scans must show entries/bytes scanned, current subtree, unreadable/slow counts, and indeterminate progress when totals are unknown. Cancel must leave labeled partial results; persisted checkpoints must allow resume without presenting resumed/partial data as complete.
- **FR-006 (P1; Q17; V16, V23):** On a scale cliff, DiskDiff must start an isolated background sub-scan with visible entry/throughput status, Continue and Skip controls, and already-collected partial results. It must never silently cap, sample as if complete, or hide a skipped subtree; Skip must be reflected in totals/provenance.
- **FR-007 (P1; Q17; V7, V15):** Permission and I/O failures must be collected by path and summarized as an incomplete-scan banner with remediation. A scan containing unreadable or skipped paths must not silently become a complete baseline.
- **FR-008 (P1; Q4; V17, V19, V20):** AppleDouble `._*`, `.DS_Store`, `System Volume Information`, `$Recycle.Bin`, `.fseventsd`, `.Spotlight-V100`, `.Trashes`, and `.DocumentRevisions-V100` are default-hidden metadata/junk. AppleDouble is excluded from content file counts; a Show all control and provenance must reveal/explain every exclusion.
- **FR-009 (P1; Q1, Q12; V6, V13):** Symlinks are displayed but never followed; unselected mount points are not crossed. Hardlinked content is counted once per `(dev,ino)` with secondary paths listed as aliases. Clone behavior must follow the Phase-0 spike rather than an unverified assumption.
- **FR-010 (P1; Q16; V16, V22):** Only top-level user-visible bundles (initially `.app` and `.photoslibrary`) collapse as single items. Sparsebundles/disk images collapse by default; drill-in requires the slow-directory warning and FR-006 behavior. Other directories are not silently collapsed.
- **FR-011 (P1; Q20; V1, V9–V11, V22):** Files must retain logical `st_size` and on-disk `st_blocks × 512`. On-disk is the default total and logical is always available in detail. Sparse-looking items must show both (for example, “1.4 GiB used of 20 GiB”), never a misleading single logical total.
- **FR-012 (P1; Q8; V2–V4, V8):** Created means birthtime; if absent, mtime may be used only with an “approximate creation” badge. `ctime` is a separate “metadata changed” field and atime is not a signal. Tests must reject presenting `ctime` or unlabeled mtime as creation.
- **FR-013 (P1; Q18; V7):** Detailed results are limited to the current user. Other users’ content may contribute one unlabeled aggregate only when readable, without names or paths; there is no admin/all-users enumeration flow in v1.

Folder sizes are computed from included descendants, never copied from directory `st_size`/`st_blocks`: APFS reports zero directory blocks while exFAT can report cluster-sized directories (V9/V10). Atime is ignored because external mounts may be `noatime` (V8).

### 3.2 Baselines and growth

- **FR-014 (P1; Q11; V2–V4):** With no baseline, launch must show only the birthtime/mtime “what’s new” experience and largest-current-item tools. No growth numbers, zero placeholders, disabled growth columns, or growth wording may appear; a dismissible per-container baseline prompt is allowed.
- **FR-015 (P1; Q11; V14–V16):** Baseline creation requires an explicit user action and acknowledgement of scope, exclusions, estimated entries, and expected cost/duration. First-scan estimates may say “unknown,” never invent precision. A completed first scan does not become a baseline silently.
- **FR-016 (P2; Q13):** Baselines are dated and immutable; rescanning creates a new snapshot. Default retention is per container: newest five plus a decimated weekly/monthly tail, subject to fitting the NFR-003 ceiling as validated in P0.3 (see OI-10); the cadence narrows by recorded decision if it does not fit. Pruning requires warning when it removes a user’s only older comparison and must offer export first.
- **FR-017 (P2; Q9, Q11):** A persistent `since [baseline ▾]` control must support last scan, stored baselines/dates, 7d/30d, and all time where data permits. Every delta view must show both scan dates, size basis, completeness, and exclusions; a number without its baseline stamp is a defect.
- **FR-018 (P2; Q9):** Net Δ is the headline: current comparable on-disk bytes minus baseline bytes, with matched moves neutral. Expandable gross detail must separately show added/increased bytes and deleted/decreased (“reclaimed”) bytes; `net = gross added − gross reclaimed`.
- **FR-019 (P2; Q7):** Per-item Δ must classify new, deleted, increased, decreased, unchanged, and confidently moved entries and allow sorting by signed Δ. Unmatched or ambiguous candidates remain new+deleted, never guessed moves.
- **FR-020 (P2; Q7, Q12):** Folder roll-ups must include descendants, deleted-child negatives, and an “includes children” label. This view is release-blocked until FR-021 move/rename tests pass; a per-item-only build is acceptable, an artefact-producing roll-up is not.
- **FR-021 (P2; Q12):** A move/rename match requires a unique `(dev,ino)` candidate within the container plus equal size and mtime within ±2 seconds. `(dev,ino)` alone is banned because of inode reuse. Ambiguous/hardlink candidates and simultaneous move+size-change cases degrade to new+deleted. Capability grading: on filesystems with coarse mtime granularity (exFAT: 2 s) or driver-allocated inode numbers of unproven remount stability, this rule is insufficient — P0.4 must grade each supported filesystem as full-confidence, restricted, or matching-disabled (the default), and only full-confidence filesystems use this rule.
- **FR-022 (P2; Q7, Q9):** Growth/day must divide the selected signed Δ by the actual elapsed fractional days and display the exact window. Equal timestamps produce N/A, not infinity or zero; sorting treats N/A separately.
- **FR-023 (P1/P2; Q7, Q11, Q17; V7, V23):** Only complete, fully acknowledged scans can back authoritative baselines/growth. Partial, skipped, stale, or hint-pruned refreshes must be labeled approximate and cannot produce an authoritative growth card or deletion-space claim.
- **FR-024 (P1; Q11, Q13; V3, V4):** Missing/corrupt/unreadable databases must reopen on “what’s new,” offer baseline import, and preserve the existing file for diagnosis. DB loss must not appear as zero growth or block static scanning.

### 3.3 Filtering, sorting, and views

All filters combine on the loaded snapshot and must be cancelable/responsive. Filtered totals must state whether they represent matching items only or the full scan.

- **FR-025 (P1; Q20; V9–V11):** Size filters must support min/max logical or on-disk bytes and presets >100 MB, >1 GB, and >10 GB; size sorting defaults to descending in classic mode.
- **FR-026 (P1; Q8, Q11; V2–V4):** Created filters must support 24h/7d/30d/90d/custom ranges, created-descending sort, and visible exclusion/badge of approximate mtime-fallback rows.
- **FR-027 (P1; Q8; V3, V4):** Modified filters must independently support the same windows and modified-descending sort; modified time must never silently substitute for created time.
- **FR-028 (P2; Q7, Q9):** Growth filters must support Δ ≥ threshold, rate ≥ threshold/day, include-new, and include-deleted/reclaimed. Sorts include net Δ, gross added/reclaimed, rate/day, and responsibility percentage; all inherit FR-017’s baseline stamp.
- **FR-029 (P1; original §7):** Kind buckets (video, images, archives, code, VM images, logs, other), extension, name, and glob filters must compose. Extension and kind mismatches must not change stored bytes.
- **FR-030 (P1; original §7):** Location filters must include container, subtree, and a display-only depth limiter such as “top 2 levels.” Depth limiting must not silently stop scanning or make a partial scan appear complete.
- **FR-031 (P1; Q4; V17):** A visible Hide likely-junk toggle must cover caches, `node_modules`, `.venv`, `Pods`, `target`, and `.git/objects`; search can always find them. Aggregate/card views default it on, list/search default it off, and each view displays its state.
- **FR-032 (P2; Q9, Q11):** One global time-window pill must drive every historical view. Changing baselines reruns the same active filters rather than maintaining inconsistent per-view windows.
- **FR-033 (P1/P2; Q5, Q11):** Launch shows “what’s new” with no baseline and the “what changed” card with a valid comparison. The virtualized list (name/path, size, created, modified, kind, then Δ/rate/cause when available) is the workhorse; P2 adds top movers ranked by Δ/rate with “responsible for X%.”
- **FR-034 (P2; Q5):** Phase 2 may add size and growth-heat treemaps driven by the same query. Every treemap datum must have an equivalent accessible list representation and baseline/exclusion stamp.
- **FR-035 (P3; original §7):** Saved named views may persist filter/sort/window settings locally; no watcher or cloud synchronization is implied.
- **FR-036 (P1/P2; Q9, Q20; V9–V11):** Every size/delta header must offer Explain: formula, logical/on-disk basis, source snapshots, exclusions, hardlink/sparse/firmlink caveats, and any approximate/small-file rollup contribution.

### 3.4 Attribution and deletion safety

- **FR-037 (P2; Q19; V11):** Rules must identify likely causes for Docker/Colima, `node_modules`, `.venv`, `Pods`, `target`, caches, downloads/installers, Xcode DerivedData/build output, logs/crashes, VM images, and media/creative libraries. Each result includes cause, rule, confidence, evidence path, and safety class.
- **FR-038 (P2; Q19):** Only high-confidence, explicitly regenerable classes may receive a delete suggestion; unknown/low-confidence shapes receive facts only. Attribution never proves regenerability, and `.git/objects` is not labeled safe merely because it is recognizable.
- **FR-039 (P2; Q19; V11):** VM/raw disk images (`disk`, `*.qcow2`, `*.vmdk`) and media/creative libraries must never receive deletion suggestions, preselection, or “safe” labels. UI directs users to the owning VM/photo/media app; a separately initiated Trash action still requires FR-042’s class-specific high-regret warning.
- **FR-040 (P1/P2; Q19):** In-flight/transient files—including `*.crdownload`, `*.partial`, `*.download`, `.qb`, and `.~lock*`—must be protected from suggestions and in-app Trash actions. Reveal/Copy Path remain available, and the UI explains the protection.

### 3.5 Actions

- **FR-041 (P1; original §6/§9):** Reveal in Finder and Copy Path must operate on the selected real path without following symlinks or opening another user’s protected details.
- **FR-042 (P1; Q19):** Delete means macOS Trash only, never `rm`/unlink. Every action requires a fresh confirmation listing item count, paths, logical/on-disk bytes, volume, and relevant high-regret warning; no confirmation is remembered for later items.
- **FR-043 (P1; Q18, Q19; V7, V19):** An action-layer denylist must protect sealed/system paths (`/System`, `/usr`, `/bin`), other users’ data, in-flight files, unreadable/uncertain targets, and unsafe bundle internals. Scan-layer visibility alone never authorizes mutation.
- **FR-044 (P1; Q19):** There is no auto-delete or pre-checked batch. v1 suggestions require item-level confirmation every time; batch pre-checking even for caches/logs/`node_modules` is later-only.
- **FR-045 (P1; Q19):** A local Trash audit log records time, original path, Trash destination when available, bytes, and rule. Restore is best-effort with failures disclosed; it never promises recovery after Trash is emptied.

### 3.6 Local storage and lifecycle

- **FR-046 (P1; Q13, Q21; V5):** One per-machine SQLite database lives at `~/Library/Application Support/DiskDiff/index.db`; all history is container-keyed and machine-local, with schema/engine versions and no network dependency.
- **FR-047 (P1; Q13, Q21):** Users must be able to export/import a selected container baseline and required entries/metadata through an explicit local file. Import validates schema/container identity, never overwrites an existing baseline silently, and reports conflicts.
- **FR-048 (P1–P3; Q21):** The app must never synchronize baselines automatically or require an account. Manual export/import is the only multi-machine transfer mechanism.
- **FR-049 (P1; Q4, Q13; V17):** Files below the provisional ~1 MiB floor must contribute to per-folder rollup rows containing counts and logical/on-disk totals, while larger files and all directories retain individual entries. Rollups preserve exact scanned byte totals but are visibly labeled aggregate and cannot impersonate per-file results.
- **FR-050 (P3 maybe-later; Q13; V5, V18):** A user-selectable DB location is not v1 scope. Schema migration must nevertheless preserve stable container IDs and relative/container-owned paths so “baselines travel with the drive” remains implementable later.
- **FR-051 (P1/P2; added in review):** In P1, the Rust adapter must detect dataless/online-only files and folders using macOS URL/resource values or an equivalent API, label them “online-only” in every view, and contribute only truthful on-disk bytes (often ≈0) to on-disk totals—never logical `st_size`. In P2, dataless items must not receive delete suggestions or in-app Trash actions because accessing them can trigger download-on-demand, and Explain must note that Finder displays logical size while DiskDiff’s on-disk total reflects local occupancy.
- **FR-052 (P1; OI-14, user decision 2026-12-05):** Time Machine destination volumes—identified via `tmutil destinationinfo` or backup-volume attributes—must be excluded from the supported-target list by default (either detector firing suffices — `tmutil destinationinfo` alone is insufficient: it reports "No destinations" with a TM sparsebundle mounted). The picker must surface them in a visibly excluded section carrying the hardlink-semantics explanation (FR-009’s per-scan `(dev,ino)` dedupe assigns bytes to the first-seen link, so per-backup folders read hugely uneven) with a per-volume opt-in override; any opted-in scan must carry that caveat in its provenance.

## 4. Non-functional requirements

- **NFR-001 (Q14, Q21): Privacy.** No telemetry, analytics, crash-upload SDK, account, remote rules fetch, or automatic network traffic. Export and OS update mechanisms are explicit user actions; the v1 source is open for audit.
- **NFR-002 (Q20; V14–V16, V23): Performance.** The four Q20 gates in §9 are release acceptance criteria. UI interaction and cancellation must remain responsive during scans; a worker may be slow without freezing the app.
- **NFR-003 (Q4, Q13; V17): Storage budget.** Phase 0 must validate a provisional budget of **≤2 GiB per container at 5 million discovered entries with default retained baselines**, with 80% warning and no silent pruning. If exceeded, schema/floor/retention must be revisited before release; actual bytes/row and index sizes are published with spike results. P0.3 must publish per-snapshot bytes so the FR-016 retention cadence can be fitted inside this ceiling; if it cannot fit, the cadence narrows by recorded decision — never by silent pruning.
- **NFR-004 (Q5): Accessibility.** Lists with ≥10,000 rows are virtualized. VoiceOver exposes names, units, signs, baseline dates, approximate/aggregate states, and actions; keyboard navigation covers all controls. Color/treemap is never the only carrier of meaning.
- **NFR-005 (Q17; V23): Responsiveness.** Cancel/Skip acknowledgement must be prompt and partial state durable across relaunch. Large-directory work is bounded by memory and isolated from unrelated traversal; no unbounded in-memory directory sort is required before results stream.
- **NFR-006 (Q3): Portability.** Filesystem walking, diffing, and storage logic reside in the Rust engine behind a stable C ABI and CLI head. SwiftUI contains presentation/orchestration only, so a Windows frontend can reuse the engine.
- **NFR-007 (Q13): Integrity.** SQLite writes are transactional, snapshots immutable once sealed, migrations versioned/backed up, and baseline exports checksummed. Corruption or an unsupported future schema fails without destroying the source.
- **NFR-008 (Q14; V7): Distribution.** Release builds are signed/notarized and use the least entitlements needed. Any sandbox relaxation is documented alongside the exact FDA/external-volume reason; unreadable directories remain visible as incompleteness rather than bypassed through privilege escalation.

The DB budget is a provisional engineering ceiling, not a claim from V17: the brainstorm’s rough “~100 MB” full-baseline estimate must be measured at both 1M and 5M rows, including paths, rollups, indexes, and retained history.

## 5. Architecture and data model

### 5.1 Components and data flow

The SwiftUI app contains volume-picker/view models, virtualized lists/cards, permission guidance, query/filter controllers, and Finder/Trash action adapters. It never walks the filesystem. In process it calls a Rust static library through a narrow C ABI: start/pause/resume/cancel scan, stream progress and entry batches, seal snapshot, compare snapshots, and query rollups. The same engine has a CLI head for reproducible performance and correctness tests.

Inside Rust, platform volume discovery uses DiskArbitration/IOKit plus `getfsstat(3)`/`statfs` mount data—not `stat -f %T`, which was verified useless for filesystem identification (V21). A macOS traversal adapter uses `getattrlistbulk` where available, bounded work queues, and checkpoints. Normalization handles container topology, firmlinks, bundle boundaries, links, two size bases, timestamps, exclusions, and small-file rollups. A repository layer owns SQLite transactions; a diff layer matches moves and computes net/gross on demand; a versioned local attribution rule pack assigns cause/confidence/safety after scanning.

A normal scan writes a staging run, streams usable partial results, then seals an immutable snapshot with completeness metadata. Only explicit acknowledgement creates a baseline reference to a complete snapshot. A later complete snapshot plus selected baseline feeds move detection, then per-item deltas and recursive folder rollups. Rollups are computed for the selected pair and cached by `(baseline, current, engine/schema version, exclusions)` rather than precomputing every pair.

### 5.2 APFS and exFAT rules

- **Identity/free space:** APFS volumes are children of a container; free space is container-level, so volume-used values are not additive attribution totals (V5/V18). Non-APFS uses volume UUID fallback.
- **No duplicates:** firmlink aliases, sealed root snapshots, symlinks, and unselected mounts cannot create additional content totals (V6/V19). Local Time Machine snapshot handling remains tested conditionally; none existed on the reference machine (V20).
- **Sparse files:** on-disk blocks drive reclaimable-space headlines and logical size stays visible. V11 measured two 20 GiB logical VM files occupying 1.4 GiB each: reporting 40 GiB rather than 2.8 GiB is a roughly 14× trust failure.
- **Clones and dataless (review correction 2026-12-08):** clone accounting must use `ATTR_CMNEXT_CLONEID` / `CLONE_REFCNT` (clone-ID is not the inode — clones do not share inodes, so clone=hardlink accounting is banned); dataless detection uses `SF_DATALESS`, fully implementable in the Rust adapter (FR-051). Container-UUID discovery must come from IOKit / Device-Arbitration — parsing `diskutil` output is banned (same anti-pattern as `stat -f %T`, V21); P0.4 must prove the route exists.
- **Directories:** own sizes come from descendant sums, not filesystem directory metadata (V9/V10). Hardlinks dedupe by identity; APFS clone accounting awaits Phase 0 rather than assuming clone=hardlink (V12).
- **AppleDouble/noise:** the reference exFAT drive had 131,844 `._*` entries among 264,002 (49.9%, V17), so default noise suppression is also a performance requirement.
- **exFAT cliff:** linear, unindexed directory chains can make repeated lookup/stat work O(n²). The observed 249,222-entry sparsebundle `bands` directory enumerated names in 6.6 s but subsequent metadata throughput fell to ~275 files/s versus ~31,361/s elsewhere; full walks stalled for minutes (V16/V23).
- **Cliff mitigation:** bulk attrs, streaming batches, no per-entry shell/stat process, isolated worker, checkpoints, visible throughput, partial results, Continue/Skip, and no silent cap. Bulk APIs are hypotheses to measure, not proof that exFAT’s underlying cost disappears. A NO-GO stops engine implementation and returns scope to the user; exFAT is not silently dropped.

### 5.3 SQLite schema sketch

```sql
create table containers(
  id text primary key, kind text, device text,
  capacity_bytes integer, fs_uuid text, last_seen_at integer
);
create table volumes(
  id integer primary key, container_id text references containers(id),
  volume_uuid text, name text, mount_point text, role text, scanned integer
);
create table scan_runs(
  id integer primary key, container_id text, started_at integer,
  finished_at integer, status text, engine_version text,
  excludes_json text, unreadable_count integer, slow_dir_count integer,
  resume_json text
);
create table snapshots(
  id integer primary key, run_id integer unique references scan_runs(id),
  container_id text, taken_at integer, complete integer,
  entry_count integer, total_logical integer, total_ondisk integer,
  engine_version text, excludes_json text
);
create table baselines(
  id integer primary key, snapshot_id integer unique references snapshots(id),
  container_id text, acknowledged_at integer, notes text
);
create table entries(
  snapshot_id integer, container_id text, path text, parent_path text,
  name text, dev integer, ino integer, kind text,
  size_logical integer, size_ondisk integer,
  birth integer, mtime integer, ctime integer, birth_approx integer,
  is_bundle_root integer, apple_double integer, sparse integer, dataless integer,
  nlink integer, mime_bucket text, cause text, cause_pack_version integer,
  alias_of_path text,
  primary key(snapshot_id, path)
);
create table small_file_rollups(
  snapshot_id integer, parent_path text, created_bucket text,
  mime_bucket text, file_count integer, total_logical integer,
  total_ondisk integer, newest_birth integer, newest_mtime integer,
  primary key(snapshot_id, parent_path, created_bucket, mime_bucket)
);
create table moves(
  baseline_snapshot_id integer, current_snapshot_id integer,
  from_path text, to_path text, dev integer, ino integer,
  size_ondisk integer, mtime integer, confidence real,
  engine_version text, schema_version text,
  primary key(baseline_snapshot_id, current_snapshot_id, from_path)
);
create table rollup_cache(
  baseline_snapshot_id integer, current_snapshot_id integer,
  engine_version text, schema_version text, excludes_json text,
  computed_at integer, payload_json text,
  primary key(baseline_snapshot_id, current_snapshot_id, engine_version, schema_version, excludes_json)
);
create table scan_issues(
  run_id integer, path text, kind text, detail text, skipped integer
);
create table trash_log(
  id integer primary key, at integer, path text, trash_path text,
  bytes integer, rule text, restore_status text
);
create index entries_parent on entries(snapshot_id, parent_path);
create index entries_identity on entries(snapshot_id, container_id, dev, ino);
create index entries_filter on entries(snapshot_id, mime_bucket, size_ondisk);
create index entries_birth on entries(snapshot_id, birth);
```

Individual directories and ≥floor files live in `entries`; sub-floor files live only in `small_file_rollups` under the provisional Q4 policy. Byte totals include both. Rollup time/kind buckets support coarse aggregate display but cannot answer arbitrary per-file created/modified, move, or gross-delta queries; the UI must disclose this and §10 records the Phase-0-exit decision (moved from release-freeze per DeepSeek review 2026-12-08). Attribution rule packs are versioned (`attribution_packs(version, rules_json, installed_at)`); `entries.cause` is written once at snapshot seal and never mutated after (NFR-007). The repository opens SQLite in WAL mode with a single writer so streaming inserts coexist with UI reads.

Snapshots, not mutable baseline rows, own entry history. Non-baseline cached snapshots may be replaced after a newer complete scan; acknowledged baselines follow retention/export rules. Stable container IDs and relative paths preserve Q13(c). Provenance for every query is `{snapshot/baseline IDs, taken_at, engine_version, size_basis, complete, excludes, rollup_policy}`.

### 5.4 Refresh strategy

**Now (P1/P2):** full scans are authoritative. Directory mtimes may prioritize or propose subtrees for launch-time refresh, but are hints only: file-content growth need not change ancestor directory mtimes. Any hint-pruned result is labeled approximate, retains prior entries with stale markers, and cannot seal a baseline or authoritative growth card. Users can always force a full scan. Checkpoints provide resumability independent of mtime pruning.

**Later (P3, Q6):** optional FSEvents marks subtrees maybe-dirty for re-stat; rename events assist but do not replace FR-021’s confidence rule. Events are hints, never truth. USN is the analogous later Windows adapter. No resident watcher runs in v1, and no cloud/Spotlight/atime signal is treated as authoritative (V8).

## 6. Platform and permissions

The v1 frontend is native SwiftUI on macOS; the Rust engine is a C ABI static library (Q3). Distribution is free/open-source, signed and notarized, with sandbox relaxation only where required for complete scans/FDA (Q14).

TCC is **per directory, not a single volume-wide yes/no**. On the reference Mac, Desktop, `/System/Library/Extensions`, and `/private/var/log` were readable while `~/Library/Mail` was denied (V7). Therefore the app must not claim “Full Disk Access granted = every path readable” or infer denial from `/System` alone.

First-run flow:

1. Explain locally why DiskDiff reads names, sizes, and timestamps; no scan begins from a misleading permission prompt.
2. Let the user select a container and attempt a minimal access probe. Ask for Desktop/Documents/Downloads access only when those locations are selected.
3. Show a tailored Full Disk Access guide only when desired paths require it, with Open System Settings and Recheck actions. Never repeatedly nag after dismissal.
4. Scan readable areas immediately, stream partial results, and show an “incomplete: N paths unreadable” banner listing representative protected paths. Do not silently omit Mail or other denied subtrees.
5. Before sealing a baseline, require a complete scan or clearly exclude/acknowledge unreadable scopes; an incomplete scan cannot silently become authoritative (FR-023).
6. Trash uses the target volume’s macOS Trash behavior and reports failure/read-only media without falling back to permanent deletion. Sealed/SIP-protected paths remain denied at the action layer.

Phase 0 must verify `getattrlistbulk`, external-volume access, CLI/static-lib linkage, sandbox entitlements, and notarization together. If a sandboxed build cannot fulfill the scanning contract, the documented distribution choice is a notarized sandbox-relaxed build—not privilege escalation or concealed omissions.

## 7. Phases and milestones

No phase authorizes building now. Each begins only in this repo (`~/MyCode/DiskDiff`) after explicit user instruction.

### Phase 0 — throwaway spikes and architecture gates

- **P0.1 exFAT deep-directory GO/NO-GO (Q2; V16/V23):** reproduce a synthetic ~250k-entry exFAT directory; compare bulk metadata with `scandir`+`stat`; record duration, throughput, memory, cancel/resume behavior, and UI isolation. **GO requires** a complete-scan strategy without hours-long unbounded application behavior, bounded memory, unrelated subtrees completing independently, and honest background/Skip/partial semantics. Otherwise record NO-GO and return scope to the user before writing the production scan engine. Explicit NO-GO criterion: if bulk metadata is unavailable or ineffective on the reference fskit exFAT mount, that is NO-GO for claiming complete exFAT support — Skip controls do not rescue Q2's day-one-externals promise.
- **P0.2 Rust scan/C ABI:** measure the real ~1.5–2 TB reference volumes, prove streaming callbacks and CLI parity, demonstrate Swift↔Rust C-ABI linkage from a test harness (headers alone do not prove it), and demonstrate a credible path to the two Phase-1 Q20 timing gates.
- **P0.3 SQLite at 1M/5M rows:** measure insert, filter, top-40 folder delta, cache load, file/index sizes, and second-launch growth-card path. Exit with published results against <10 s and NFR-003 — including per-snapshot bytes/row and index sizes, so the FR-016 retention cadence can be fitted inside the ceiling — or a schema/budget decision before Phase 1. A per-container total alone does not exit this spike.
- **P0.4 Topology/identity:** prove container-UUID discovery via IOKit / Device-Arbitration (parsing `diskutil` output is banned), firmlink dedup, hardlink accounting, APFS clone detection/dedup via clone-ID APIs (V5/V6/V12/V21), and exFAT inode remount-stability (record whether `st_ino` survives remount; on failure or doubt that filesystem is matching-disabled per FR-021). Add HFS+ birthtime/topology fixtures (source or synthesize a test medium; none exists in scope today).
- **P0.5 TCC/distribution:** verify per-directory FDA behavior, bulk metadata on APFS/exFAT, NTFS read-only driver behavior (scan/Trash truthfulness; only-if-free), and the intended signed/notarized entitlement profile. Produce a signed, notarized test build proving the entitlement profile end-to-end; the bundle ID freezes here (not Step 6, repo polish), since TCC identity and entitlements depend on it.

**Phase 0 exit:** all five reports exist; exFAT has an explicit GO; schema and size-floor implications are reviewed; the Q4 floor decision (OI-01/OI-02: provisional ~1 MiB vs floor+recent-N, informed by P0 measurements) is recorded here, not deferred to Phase 2; the per-snapshot storage budget is published; no unresolved correctness assumption is hidden behind “best effort.”

### Phase 1 — scan-first MVP foundation

Deliver container selection, bounded parallel full scans, progress/cancel/resume/partial results, slow-subtree controls, two-size list, created/modified/kind/depth/junk filters, bundle/noise rules, current-user permissions, Explain/provenance, Reveal/Copy/confirmed Trash, audit log, local SQLite, explicit immutable baseline acknowledgement, and baseline export/import. Cold start is “what’s new”; there are no growth UI, treemap, watcher, or automatic deletion.

**Exit:** all P1-tagged obligations across FR-001-FR-052, applicable NFRs, and safety tests pass; cold-start/full-scan/`du` gates pass. The second-launch growth-card gate is not applicable until Phase 2.

### Phase 2 — growth-enabled release and attribution

Deliver additional baselines/comparison selector, move detection, per-item and gated folder deltas, net/gross/reclaimed/rate, top movers, “what changed” card, attribution and conservative suggestions, growth filters, and the Q5 treemap with accessible list parity.

**Exit:** move/inode-reuse/ambiguous-hardlink tests pass; no VM/media/in-flight suggestion fixtures fail; all FR/NFR obligations and **all four Q20 gates plus the subjective criterion** pass. This is the growth-enabled v1 release gate.

### Phase 3 — optional speed and reach

Add opt-in FSEvents launch-time/watcher hints, CSV/JSON report exports, saved views, and optionally folder-history sparklines. Baseline export/import already exists in Phase 1. Windows remains a separate later frontend decision; USN is considered only with that effort.

**Exit:** event-driven refresh never seals unverified history; exports reproduce visible filters/provenance; saved views are local; watcher disable/removal leaves no resident process.

## 8. Risks and mitigations

| Risk | Severity | Mitigation / gate |
|---|---|---|
| exFAT linear-directory O(n²) stall (V16/V23) | Critical | P0 GO/NO-GO; bulk-attr spike; isolated background work, progress, Skip, checkpoints; never a silent cap. |
| Container/firmlink confusion produces seven disks or double totals (V5/V6/V19) | High | Container key, logical Data tree, topology fixtures, sealed-root exclusion. |
| Sparse/logical/directory sizes disagree with Finder/`du` (V9–V11) | High | Two size fields, on-disk default, descendant sums, Explain panel, non-negotiable 50-folder `du` gate (AC4 as rewritten 2026-12-08: exclusion-aware procedure + `df` cross-check). Online-only placeholders share this logical-vs-on-disk failure mode. |
| TCC/FDA or entitlements block complete scans (V7) | High | P0 distribution spike; per-path remediation; incomplete banner; no silent omissions or escalation. |
| Inode reuse/move error creates ±18 GB artefacts | High | Q12 unique identity+size+mtime±2 s; ambiguity degrades to new+deleted; folder roll-up hard gate. |
| Wrong suggestion deletes VM/media/in-flight work | High | Q19 suggestion+confirm every time; VM/media never suggestible; transient files protected; Trash-only and denylist. |
| Sub-1 MiB floor loses new-file and move/gross fidelity | High | Provisional Q4 rollups labeled aggregate; exact total tests; P0-exit Q4 decision (OI-01/OI-02). |
| DB loss/corruption destroys history | Medium | Cold-start birthtime recovery, transactional immutable snapshots, explicit export/import, no silent overwrite. |
| SQLite history exceeds memory/disk/query budget | Medium | 1M/5M spike, floor, partial indexes, on-demand pair rollups, retention warnings, 2 GiB provisional ceiling. |
| Rust/Swift C ABI complexity slows delivery | Medium | Narrow ABI, streaming protocol, CLI parity and P0 proof; keep platform adapters isolated. |
| Directory-mtime or FSEvents hints miss changes | High | Hints never authoritative; approximate labels; full scan required for baselines/growth; later re-stat dirty subtrees. |
| Multi-user scan exposes private filenames | Medium | Current-user details only; unlabeled readable aggregate; no admin all-users flow. |
| Snapshot/sealed volume duplication | Medium | Scan logical Data tree only; test sealed root; conditionally test local TM snapshots (V20 unobserved). |
| Scope becomes a CleanMyMac clone | Medium | Advisor positioning; no auto-clean, accounts, resident v1 process, or space-only launch UX. |
| `stat` shell-format confusion (`%B` vs `%b`, V1) | Low | Authoritative metadata comes from Rust/POSIX APIs, never parsed shell format strings. |
| Removable-media ejection/remount mid-scan | Medium | Runs bind to container UUID plus mount identity; eject/remount invalidates the run (marked incomplete, resume re-validates) — never silently continue a scan across a remount (phantom deltas). |
| Case-insensitive APFS collisions | Medium | Case-only renames in the same directory (`Foo`→`foo`) must match by identity, not path string; fixtures cover create-then-rename and rename-swap. |
| Single-machine evidence | Low | All V-numbers come from one reference Mac; portable claims (exFAT cluster sizes, `getattrlistbulk` on fskit, TM attributes) must be re-verified on a second machine before release. |

## 9. Acceptance criteria

Q20 binds at the growth-enabled release (end of Phase 2); the cold-start and full-scan performance gates also apply at Phase 1 exit. Tests record hardware, macOS/filesystem versions, volume contents, cache state, exclusions, and whether a scan is complete. “Cold” means a fresh install/DB with no baseline; its first answer may use honestly labeled partial results, not an uncompleted scan presented as whole.

1. **Cold start:** “cold-start-to-answer < 20 s on 1.5 TB.” From launch with no DB to a usable “what’s new” answer on the reference 1.5 TB volume, with timing and completeness visible.
2. **Full scan:** “full internal scan < 60 s excluding flagged slow dirs.” The rest of the internal scan completes in under 60 s; every excluded slow directory is individually flagged with status and never silently omitted from completeness.
3. **Second launch:** “growth card < 10 s on second launch.” With an existing acknowledged baseline and later scan data, the baseline-stamped card is interactive in under 10 s.
4. **Correctness — NON-NEGOTIABLE:** “agrees with `du` within 5% on a 50-folder sample.” Every sampled folder is compared using the same on-disk basis, scope, links, bundle and exclusion rules. Zero-byte cases must match exactly on filesystems where directory entries carry no allocation (APFS); on exFAT an empty directory costs 1 MiB and is excluded from comparison by rule. Sparse/hardlink/firmlink explanations do not waive the gate; any excluded unreadable/slow subtree invalidates that sample rather than hiding the mismatch. Procedure (normative): build the 50-folder sample with fixed exclusions (FR-008), compare DiskDiff on-disk totals against `du -sk` on the same scope, allow ±5% per folder; separately reconcile whole-volume DiskDiff totals against `df` within 2% to catch systematic exclusion drift (AppleDouble accounting, directory blocks). If either check fails the release is blocked — but the fix is to correct exclusions or tolerances by recorded decision, never to hand-wave the sample.
5. **Subjective:** the user’s criterion is **“it finds my junk”**—on the user’s own drives, DiskDiff surfaces recently created/grown items that the user recognizes as useful cleanup or investigation targets without needing a treemap or manual `du` correlation.

Additional release-blocking safety checks: no growth UI before an acknowledged baseline; no folder roll-up before move tests pass; no deletion suggestion for VM/media; no Trash action for in-flight files; every partial/approximate total is labeled; and no automatic network or deletion behavior occurs in the acceptance run.

## 10. Open items

These are validation/follow-up items, not reopened Q1–Q21 decisions unless explicitly noted.

- **OI-01 — Q4 size-floor revisit (decided at Phase-0 exit per DeepSeek review 2026-12-08):** retain provisional ~1 MiB aggregation for now; at P0 exit, compare it with Step 5’s floor+recent-N carve-out using P0 measurements. Cold-start individual “what’s new among small files” is degraded under the current choice.
- **OI-02 — New Q4 consequence:** sub-floor aggregation also loses per-file identity for cross-folder move matching and exact gross added/reclaimed attribution. Until resolved, such rows are aggregate/approximate and cannot be presented as exact per-file history; test whether this is acceptable at the Phase-0-exit schema decision (with OI-01).
- **OI-03 — Q7 carry-forward:** move/rename confidence tests are a prerequisite to ship folder roll-ups. P2 may ship per-item deltas without roll-ups, but may not weaken Q12.
- **OI-04 — Q8 carry-forward:** verify rare missing-birthtime fixtures and the approximate badge on every created view/export. Network mounts remain out of scope even though they are a likely fallback source.
- **OI-05 — Q13(c) maybe-later:** choose whether baselines should travel on external drives only after v1; do not add a DB-location picker now. Container-keyed schema is the preserved hook.
- **OI-06 — Q15 naming (checked 2026-12-05, PROVISIONAL CLEAR):** App Store, GitHub, and general-web checks found no competing macOS disk-usage product named DiskDiff; prior art is unrelated (an Apache AppleCommander internal Java class, generic code identifiers, and a dormant Windows file-sync tool). Name proceeds as DiskDiff. A final App Store Connect availability check and a USPTO TESS common-law trademark search remain required; the bundle ID itself freezes at P0.5 (not Step 6, repo polish), since TCC identity and entitlements depend on it.
- **OI-07 — Q20 validation:** freeze the reference hardware/corpus/cache methodology and reproduce all four gates; the 50-folder `du` agreement remains non-negotiable. Growth-card timing applies at P2 as resolved above.
- **OI-08 — P0 exFAT gate:** record actual 250k-entry results and an explicit GO/NO-GO. `getattrlistbulk` availability was known (V25) but not exercised on the reference fskit exFAT mount. Explicit NO-GO criterion: bulk metadata unavailable or ineffective on fskit = NO-GO for complete exFAT support (P0.1).
- **OI-09 — APFS clones:** V12 confirmed independent sparse files, not clone behavior. P0.4 must establish clone identification/accounting via clone-ID APIs (clone-ID is not the inode) before claiming exact totals on clone-heavy volumes.
- **OI-10 — DB budget/retention:** validate or revise the provisional 2 GiB/container ceiling using real 1M/5M-row measurements; define decimation cadence fitted to the per-snapshot budget from P0.3, plus user warning/export flow, without silent pruning.
- **OI-11 — NTFS/HFS+ coverage:** NTFS remains only-if-free; test whether read-only driver behavior is truthful for scanning/Trash. HFS+ needs birthtime/topology fixtures rather than assuming APFS behavior (P0.4 owns these, incl. sourcing a test medium — none exists in scope today); NTFS read-only behavior stays in P0.5; filesystems P0 cannot cover truthfully are excluded from v1 by recorded decision (FR-003).
- **OI-12 — Permission/distribution:** P0 must choose the least-privilege entitlement/notarization profile and verify external-volume bulk calls under it. Developer ID already exists (verified 2026-12-08) — the notarization precondition is de-risked; remaining work is the entitlement profile plus hardened-runtime exceptions.
- **OI-13 — RESOLVED (2026-12-12):** documentation follow-up discharged — prose provenance and design/plan records are now maintained in-repo (dev-docs/README freshness, MASTER_PLAN rules, DECISIONS.md adjudications). Kept as the resolution record only; no open work.
- **OI-14 — RESOLVED (user decision 2026-12-05):** Time Machine destination volumes are **excluded from the supported-target list by default** (FR-052), surfaced in an “excluded” picker section with the hardlink-semantics explanation and a per-volume opt-in override. Original concern: per-backup folders are hardlink farms and FR-009’s per-scan `(dev,ino)` dedupe assigns bytes only to the first-seen link, so one backup can look huge and later backups nearly empty despite technically correct whole-volume accounting.

## 11. Requirements traceability

“—” means no directly applicable verified observation; original/Step 5 section references supply design rationale where no dedicated Q exists.

| Req | Decision(s) | Evidence / other source |
|---|---|---|
| FR-001 | Q1 | V5, V18 |
| FR-002 | Q1, Q10 | V5, V6, V19 |
| FR-003 | Q2, Q10 | V3, V4, V16, V23 |
| FR-004 | Q2, Q17 | V14–V16, V25 |
| FR-005 | Q17 | V15, V23 |
| FR-006 | Q17 | V16, V23 |
| FR-007 | Q17 | V7, V15 |
| FR-008 | Q4 | V17, V19, V20; Step 5 §4.5 |
| FR-009 | Q1, Q12 | V6, V13; original §5 |
| FR-010 | Q16 | V16, V22 |
| FR-011 | Q20 | V1, V9–V11, V22 |
| FR-012 | Q8 | V2–V4, V8 |
| FR-013 | Q18 | V7 |
| FR-014 | Q11 | V2–V4 |
| FR-015 | Q11 | V14–V16; Step 5 §4.2 |
| FR-016 | Q13 | —; Step 5 §4.2 |
| FR-017 | Q9, Q11 | —; Step 5 §3.3/§5.2 |
| FR-018 | Q9 | — |
| FR-019 | Q7 | — |
| FR-020 | Q7, Q12 | — |
| FR-021 | Q12 | —; Step 5 §4.4 inode-reuse rationale; DeepSeek review 2026-12-08 (exFAT capability grading) |
| FR-022 | Q7, Q9 | —; original §4 |
| FR-023 | Q7, Q11, Q17 | V7, V23 |
| FR-024 | Q11, Q13 | V3, V4; Step 5 G4 |
| FR-025 | Q20 | V9–V11; original §7 |
| FR-026 | Q8, Q11 | V2–V4 |
| FR-027 | Q8 | V3, V4; original §7 |
| FR-028 | Q7, Q9 | —; original §7 |
| FR-029 | No dedicated Q | Original §7 |
| FR-030 | No dedicated Q | Original §7; Q17 governs scan caps separately |
| FR-031 | Q4 | V17; original §7; Step 5 §4.5 |
| FR-032 | Q9, Q11 | —; Step 5 §3.3 |
| FR-033 | Q5, Q11 | —; Step 5 §3.2/§5.1 |
| FR-034 | Q5 | —; Step 5 §5.4 |
| FR-035 | No dedicated Q | Original §7; Step 5 Phase 3 |
| FR-036 | Q9, Q20 | V9–V11; Step 5 §6.3 |
| FR-037 | Q19 | V11; Step 5 §3.4 |
| FR-038 | Q19 | —; Step 5 §3.4 |
| FR-039 | Q19 | V11 |
| FR-040 | Q19 | —; Step 5 §3.4 |
| FR-041 | No dedicated Q | Original §6/§9 |
| FR-042 | Q19 | —; original §9 |
| FR-043 | Q18, Q19 | V7, V19 |
| FR-044 | Q19 | — |
| FR-045 | Q19 | —; Step 5 §5.2 |
| FR-046 | Q13, Q21 | V5 |
| FR-047 | Q13, Q21 | — |
| FR-048 | Q21 | — |
| FR-049 | Q4, Q13 | V17 |
| FR-050 | Q13 | V5, V18 |
| FR-051 | No dedicated Q; original brainstorm §5 cloud placeholders + V11 trust principle | — |
| FR-052 | OI-14; user decision 2026-12-05 | — (per-backup hardlink farms); DeepSeek review 2026-12-08 (`tmutil` insufficiency → dual detector) |
| NFR-001 | Q14, Q21 | — |
| NFR-002 | Q20 | V14–V16, V23 |
| NFR-003 | Q4, Q13 | V17; P0 measurement required |
| NFR-004 | Q5 | —; Step 5 §5.4 |
| NFR-005 | Q17 | V23 |
| NFR-006 | Q3 | — |
| NFR-007 | Q13 | — |
| NFR-008 | Q14 | V7 |

**Acceptance mapping:** AC1–AC5 → Q20; cold-start honesty → Q11; move-gated rollups → Q7/Q12; deletion safety → Q19; container correctness → Q1/V5/V6; two-size correctness → V9–V11; exFAT release feasibility → Q2/V16/V23.

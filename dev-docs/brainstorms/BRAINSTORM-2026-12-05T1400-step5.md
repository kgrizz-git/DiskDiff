# Large File Finder — Independent Brainstorm (peer review + fresh take)

**Author:** Step 5 (peer reviewer)
**Date:** 2026-12-05 14:00 (filename from `date +%Y-%m-%dT%H%M` → `2026-12-05T1400`)
**Reviews:** `BRAINSTORM-2026-12-05T1243.md` (the "existing" / T1243 doc)
**Status:** Brainstorming only. No repo, no code, no build.

---

## 1. Review of the existing brainstorm (T1243)

### Where I agree (carry these forward unchanged)

- **The wedge is real.** "What got big recently" is genuinely underserved. Confirmed in my read of the competitor table.
- **Hybrid growth model.** Day-one heuristics (birthtime/mtime) → snapshot diffing as the backbone → OS change-tracking for cheap refresh → FS snapshots as opportunistic. This layering is correct and should be the spec's spine.
- **Two size notions** (`st_size` vs `st_blocks`) must both exist and be explainable. §9's "trust dies fast if numbers don't match Finder/du" is the single best line in the doc.
- **Safety posture:** local-only, no telemetry, Trash-only deletion, protected paths, read-only by default. Keep verbatim.
- **SQLite per machine** with `volumes / snapshots / entries`, retention pruning. Right shape.
- **Library with a CLI head** so the scan engine is testable and scriptable.
- **Packages/bundles as single items** (`.app`, `.photoslibrary`) and **never follow symlinks**.
- The **"cold start" honesty problem** is correctly identified (§4b). I think the existing doc *under-weights* it — see disagreement D7.
- §10's MVP phasing (growth deferred to Phase 2) is the right instinct.

### Where I disagree (with reasons)

- **D1 — "birthtime missing on exFAT" is factually wrong on this Mac.** The doc says birthtime is "often missing on exFAT/network shares — fall back to mtime." I verified against the real 2 TB exFAT drive attached to this machine (`/Volumes/Extreme SSD`, `fskit`-mounted): macOS's exFAT driver **does** report `st_birthtime`, it is stable across `utime()`/touch, and it is distinct from mtime. Evidence in §2. This changes the fallback story materially — see §4 and Q8.
- **D2 — "Volume selection: per-volume snapshots keyed by volume UUID" (path-only keys break when mount points move) is the wrong key on macOS.** On this machine one physical disk (`disk3`, 2 TB) exposes **six** volume UUIDs (Macintosh HD sealed snapshot, Data, VM, Preboot, Update, Recovery) plus three more on the small ISC container (`disk1`: xarts, iSCPreboot, Hardware). Keying by volume UUID **fragments one physical disk into 7 databases and 7 rows in the volume picker**, which is exactly the confusion the doc is trying to avoid. The correct key is the **container / physical-store UUID**, with volumes as children. See §4 and Q1.
- **D3 — "full internal-SSD scan in well under a minute" is optimistic and under-specified as a *budget*.** My measurement: a Python `os.scandir` walk of the 2 TB exFAT drive (264,002 files, 131,844 of which are AppleDouble `._*` noise) **did not finish in 120 s**, and it stalled specifically on one directory. The doc treats external HDDs as "dominated by seek time" — true but incomplete: exFAT has no directory index and uses linear directory chains, so a single directory with 249,222 entries makes every lookup O(n). Details in §2. The spec needs a scan-time budget, progress, partial results and a "skip this subtree" escape hatch — none of which the doc has.
- **D4 — the scan-engine technology table (§8) is framed as a dilemma but never resolves the *deciding* question.** The real deciding question is not Rust-vs-Go vs Electron; it's **which OS is the user on when the disk is full** (always macOS, per the brief) and therefore whether the first build earns a native macOS app or a cross-platform app. See Q3. Also, the doc's dismissal of Electron as "ironic ~150 MB RAM" is a category error: this is a *diagnostic* app whose own footprint should be measurable to a skeptical user, and a 150 MB idle process is a legitimate trust cost — but that's a launch-time consideration, not a correctness one.
- **D5 — "Network shares: out of scope for v1 (SMB stat calls are brutally slow)" is right on the reason, wrong on the framing.** The kill-shot isn't stat latency, it's that **baselines become meaningless** — a NAS's contents change under other clients' actions, so "since last scan" attributes change to the wrong cause. Make that the stated rationale (it's a *semantic* blocker, not just a perf one).
- **D6 — §5's exclusion list omits the two biggest noise sources I actually measured.** See G2/G3. It also omits that on this machine `/System` and `/private` *are* readable without Full Disk Access (SIP is enabled and these are world-readable), while `~/Library/Mail` is **not** — so the permission model is per-directory, not per-volume. That inverts part of the doc's mental model.
- **D7 — the doc's "cold start" note is too soft.** I'd make it a hard product rule: **the app must not display a single growth number before a user-acknowledged baseline exists**, and baseline creation must be an explicit, costed act ("Scan 264k files ≈ 40 s — create baseline?"). Not a footnote. See Q11.
- **D8 — "churn: created + deleted + modified totals" (§4) is listed as a metric but has no home in the UI or the model.** I'd drop churn from v1 and add something better: **attribution** (§4, "what caused this"). Churn is a diagnostic the OS already gives you; "this looks like Docker" is not.
- **D9 — Treemap is ranked #2 in §6; I'd rank it #3 or drop it from MVP.** It is the most expensive to build, and its unique value ("instantly show where new GBs are") is served better by a growth-ranked list plus one aggregate bar. Reasoned in §5/Q5.
- **D10 — §12 is missing most of the questions that will actually decide the spec.** Ten questions, none of which touch: the macOS volume/container topology (D2), the scan budget (D3), noise filtering (G2/G3), the baseline UX (D7), what happens on *re-install/DB loss*, multi-machine or multi-user, and whether "growth" is per-folder or per-file attribution. My full list is §7.

### Gaps in the existing doc that I'll fill

- **G1 — macOS APFS container/firmlink topology** (D2). Major; affects the data model, the volume picker, and `df` accounting.
- **G2 — AppleDouble `._*` noise on non-Apple filesystems.** Empirically ~50% of entries. §3.
- **G3 — Sparse/on-demand files are not just an edge case; they are *the* trust-killer.** §2 + §4.
- **G4 — No discussion of the DB-loss / re-install / migration path** for baselines.
- **G5 — No discussion of attribution or the "why did this grow" step**, which I argue is the real differentiator.
- **G6 — No discussion of scan budget, cancellation, or partial-result semantics.**
- **G7 — No discussion of what "delete" means on a read-only/sip-protected volume or an external drive** (Trash still works, but to where?).
- **G8 — No mention of `noatime` on external mounts** (verified) — atime is unusable as a signal there.

---

## 2. What I verified empirically on this Mac (read-only commands)

Everything in this section was measured on this machine (macOS, SIP enabled, APFS internal, one 2 TB exFAT external). Commands were read-only. **V** = verified here today; **K** = asserted from knowledge (not testable here, flagged as such).

| # | Claim / question | Command(s) run | Result | Type |
|---|---|---|---|---|
| V1 | `stat -f %B` returns **birthtime**, not block size | `stat -f "%B %b %z %k %i" REPO_GUIDE.md` | `%B`=1791494981 (=`st_birthtime`), `%b`=24 (`st_blocks`), `%z`=8679, `%k`=4096 | **V — the T1243 doc's "block size" framing via `%B` is a trap; `%b` is blocks** |
| V2 | Does APFS report birthtime? | same | yes, `1791494981.0223806` (float, sub-second) | V |
| V3 | **Does exFAT report a genuine birthtime?** | `stat -s` on `/Volumes/Extreme SSD/Datasets`; create+append+`utime` probe | birthtime present, **stable across append and `utime`**, distinct from mtime | **V — refutes D1** |
| V4 | exFAT birthtime == mtime for most files | sampled 2,000 exFAT files | 1,968 equal / 32 differ (APFS sample: 1,967/33) | V |
| V5 | Volume topology | `diskutil list internal` / `external`, `diskutil info`, `diskutil apfs list` | internal `disk3` = 2.0 TB, 6 volume UUIDs; `disk1` = 3 more; external exFAT `disk4s1` separate | **V — refutes D2's volume-UUID key** |
| V6 | Firmlinks / double-counting | `stat -f "%d %i"` on `/`, `/Users`, `/Applications`, `/System/Volumes/Data/*` | `/Users` and `/System/Volumes/Data/Users` are the **same inode**; `/Applications` is firmlinked to the Data volume; `/etc`,`/tmp`,`/var`,`/home` are symlinks | **V** |
| V7 | Which paths need Full Disk Access? | `ls` probes | `/System/Library/Extensions`, `/private/var/log`, `~/Desktop` readable; `~/Library/Mail` **denied** | **V — permission model is per-directory, inverts part of D6** |
| V8 | `noatime` on external mounts | `mount | grep Extreme` | `..., noatime, fskit` | V — atime useless as a signal there |
| V9 | exFAT directory size semantics | `stat -f "%z %b %B"` on exFAT dirs | dir `st_size` = 1,048,576 (cluster), `%B` (=blksize) = 0 for dirs; `st_blocks`=2048 ⇒ 1 MB | V |
| V10 | APFS directory size semantics | python `os.stat` | dir `st_blocks` = **0**, `st_size` ≈ 35 B × entries (23→800 B, 96→3136 B, 144→4672 B) | **V — directory "on-disk size" is meaningless and differs by FS** |
| V11 | Sparse files — magnitude of the illusion | `stat -f "%z %b"` on colima disks | `disk` files: logical **20.0 GiB**, on-disk **1.4 GiB** (×2 files) → 40 GiB reported vs 2.8 GiB real | **V — 14× error, G3** |
| V12 | Are APFS clones detectable? | `os.stat` on the two colima disks | different inodes, `nlink`=1 → **not clones**; they are independent sparse copies. APFS clones share inodes (K), no CLI here to confirm (K) | V + K |
| V13 | Hardlinks frequency | walked repo tree | 1 hardlinked of 1,758 files | V — rare on APFS here |
| V14 | Scan throughput — names only (exFAT, 264,002 files) | `find "./Extreme SSD" \| wc -l` | **0.29 s** | V |
| V15 | Scan throughput — metadata via `find -exec stat` | timed, then killed | **did not finish in 120 s**; stalled on one dir | **V — D3** |
| V16 | Hot spot | `os.scandir` on `ResearchData.sparsebundle/bands` | 249,222 entries in **6.6 s**, but subsequent stat throughput collapsed to **275 files/s** vs ~31,361/s elsewhere on the same volume | **V — exFAT linear directory chains: O(n²) per directory** |
| V17 | AppleDouble noise | counted `._*` across the drive | **131,844 of 264,002 entries (49.9%)** | **V — G2** |
| V18 | Volume free-space semantics | `diskutil apfs list` | `disk3`: Capacity 1,995,165,736,960 B; **In Use By Volumes 1,498,274,971,648 B; Not Allocated 496.9 GB** — free space is **per-container**, and volume-used ≠ sum you can attribute | **V** |
| V19 | Read-only sealed root volume | `stat -f %d / /System/Volumes/Data` | both 16777229 (same container, two mounts); root is a sealed APFS snapshot per `diskutil list internal` | V |
| V20 | Local Time Machine snapshots | `tmutil listlocalsnapshots /` | **none** (so T1243's "Time Machine local snapshots need explicit handling" is a *hypothetical* on this box, not an observed pain; the sealed OS snapshot *is* real though) | V |
| V21 | fs-type detection API | `stat -f "%T"` | returns `/` for every filesystem — **useless**; must use `getfsstat(3)`/`statfs` or `getmntent` | V |
| V22 | `du` on the sparsebundle-backed mounted volume | `du -sh`, `df -h` | `du` 881 G / `df` 882 Gi used — consistent because exFAT can't be sparse-aware for the *image file* | V |
| V23 | The 120 s scan, annotated | `os.walk` with per-dir timing (backgrounded) | stalled >4 min at 0.3–0.6% CPU inside the 249 k-entry `bands` dir; I killed my own scratch process | V |
| V24 | Linux `statx` birthtime / Windows NTFS | *not testable here* | exFAT on Linux historically lacked birthtime; NTFS has it natively | K — flagged |
| V25 | `getattrlistbulk(2)` / FSEvents availability | *not exercised* | available on macOS 10.10+/10.5+; `getattrlistbulk` returns direntry+attr in one call and is the key to fast scans | K |

**Reading of V16/V23:** the pathology is not "seek time," it's algorithmic. exFAT stores each directory as a linear cluster chain with no index, so entry *N* costs O(N) cluster reads — a 249 k-entry directory costs ~31 billion cluster traversals when fully walked. Any tool that stat()s every entry in one directory on exFAT will take hours. **The spec must treat a huge directory as a scale cliff, not a slow directory.** This is the biggest concrete finding from my review.

---

## 3. My product concept (independent angle)

### 3.1 The one-line framing

> **"Disk usage has a `git log`."**

Existing tools answer *"what is big?"* — a static address book of your disk. I want the product to answer *"what changed, since when, and what's likely responsible?"* — an address book **with a revision history and a suspect list.**

That second half matters more than the first. Knowing that `~/Library/Containers/com.docker` grew 18 GB is only half an answer; the user still has to *recognise* what that path means. So my concept has three tiers, and the third is the one I'd actually lead with in the spec:

1. **Size** — what is big. (Table stakes; WizTree/DaisyDisk territory.)
2. **Delta** — what grew, over a chosen window, with a baseline. (T1243's differentiator; I agree it's the wedge.)
3. **Attribution** — *why* it grew: "this matches Docker image cache; here is the one-click action that reclaims ~14 GB." (**Not in the T1243 doc at all.** See §3.4.)

### 3.2 The core interaction I'd prototype first

Not a treemap. A **single card**:

```
┌───────────────────────────────────────────────┐
│ +48.2 GB since your Nov 12 baseline           │
│ ████████████████░░░░░░  ┊ 3 things did 80% of it│
│  1. Docker/colima VM disk       +18.1 GB        │
│  2. node_modules (43 projects) +14.7 GB        │
│  3. Downloads/*.dmg              +9.3 GB        │
│ [Create new baseline]   [Open oldest scan]      │
└───────────────────────────────────────────────┘
```

This is deliberately *not* the classic tree UI. It is the answer to the job ("my disk filled up"), rendered in one glance, with the size-explorer available behind it. T1243 ranks "Top-movers dashboard" as view #4; **I'd rank it #1 and make it the launch screen**, because it is the only view that a non-expert can act on without learning the app.

### 3.3 Time is the primary axis, not space

Product consequence: the app's default mental model is a **timeline**, not a tree. Every number carries a "since" stamp, and the baseline selector is a first-class, persistent control (T1243's "scrub the baseline" idea — I agree). Concretely:

- The window control is a **single always-visible pill**: `since [baseline ▾]` with options `last scan / 7d / 30d / a date / all time`.
- All views re-render from the same query, so "created within 30d" and "grew since baseline" are the same kind of thing, expressed once.

I like T1243's instinct here; I'd go further and make **the window the app's coordinate system**, with size as a secondary filter.

### 3.4 Attribution — my main contribution

A rules table mapping path/shape → cause → action:

| Pattern | Cause label | Suggested action | Removal safety |
|---|---|---|---|
| `**/node_modules`, `**/.venv`, `**/Pods`, `**/target` | Build deps | Safe delete (regenerable) | High |
| `**/.git/objects` | VCS objects | leave (or `git gc`) | High (but high regret if repo has no remote) |
| `~/Library/Caches/**`, `**/Cache` | App cache | Safe delete | High |
| `**/*.dmg`, `~/Downloads/**` | Installers / downloads | Usually safe | High |
| colima/Docker/VM raw disks (`disk`, `*.qcow2`, `*.vmdk`) | VM images | Delete **VM**, not file | Medium — data loss risk, warn loudly |
| `~/Library/Developer/Xcode/DerivedData`, `**/build` | Build output | Safe delete | High |
| `**/*.log`, `Crashes`, `**/DiagnosticReports` | Logs | Safe delete | High |
| `**/Library/Containers/**/Data/Library/Caches` | App container cache | Medium | Medium |
| `**/iPhoto/Movies`, `**/Photos Library` | Media library | **Never auto-label safe** | Low — do not suggest delete |
| `*.photoslibrary`, `**/GarageBand`, `**/Logic` | Creative projects | **Never suggest delete** | Low |

The "removal safety" column is as important as the cause. **A delete suggestion must never be emitted for anything the rules can't classify with high confidence.** And LibreOffice's `.~lock` style transient files, plus in-flight downloads (`*.download`, `*.partial`, `*.crdownload`, `.qb`), must be explicitly protected — deleting a partially-transferred 40 GB file is a data-loss event the user will blame on us.

This is also where **the product earns trust**: if the app can say "I will not suggest deleting this, because it looks like a photo library," it becomes an advisor rather than a janitor.

### 3.5 What I would *not* build

- **No cross-platform in v1.** The author is on macOS, the pain is on macOS, and the win is a fast, correct, *native* macOS app. (Counter-argument and trade-off in Q3.)
- **No background daemon in v1.** On-demand scans only; a resident watcher multiplies the trust/permission surface for a Phase-3 return. (Q6.)
- **No cloud/telemetry/account.** Agreeing with T1243 — local-only is a feature.
- **No sunburst.** T1243 lists it as optional; I'd cut it. It's expensive, it's decorative, and it answers the same question as the list with more pixels.

---

## 4. Growth detection — my approach

I agree with T1243's hybrid ladder. My differences are in **what the baseline means**, **how growth is aggregated**, and **what we store**.

### 4.1 Re-framing "growth" as three separate questions

T1243 conflates them. Keeping them apart is what makes the data model tractable:

- **Q-A "When did this exist?"** → *created* (birthtime, mtime fallback). Answers "what's new?" Works with **no baseline**. This is the day-one feature and it should be independently useful.
- **Q-B "Did this item's size change?"** → *changed* (needs a baseline; per-item size delta). Works on files.
- **Q-C "Did this folder's contents change?"** → *accumulated* (needs a baseline; per-folder aggregate delta). This is what users actually mean by "my Downloads got fat."

Q-A needs no history; Q-B and Q-C both do. **I'd ship Q-A in MVP and gate Q-B/Q-C behind an explicit baseline** (D7). Stating the three separately also kills an ambiguity in T1243 §4's "top movers: folders ranked by delta, any depth" — a folder's delta is the sum of its children's deltas, and computing that correctly under insert/delete/move is the hard part (§4.4).

### 4.2 Baseline semantics — the thing the T1243 doc under-specifies

A baseline is not "a snapshot." It is a **user-acknowledged, dated, immutable commitment**:

```
baseline := { id, container_id, taken_at, entry_count, total_bytes,
              scan_duration_ms, engine_version, notes }
```

Rules I'd insist on:

- **Creation is explicit and costed.** The user sees "Will read ~264,000 entries (≈40 s from cache, longer cold). Create baseline?" No silent baselines. This is the difference between a tool and a surveillance tool.
- **A baseline is immutable.** Never mutated in place. A re-scan produces a *new* baseline; the old one is retained per retention policy.
- **Retention is per-container and pruned by "keep the newest N plus a decimated tail"** — e.g. keep the last 5, then weekly/monthly forever. Rationale: growth questions are almost always "since recently"; the decimated tail catches "this grew over 8 months," which a pure last-N drops.
- **DB loss is a first-class event (G4).** If the DB is deleted, the app must open on the Q-A screen ("no baseline yet") and **not** on an error, and must offer "the filesystem still knows most of this — birthtime gives you a free synthetic baseline for anything created in the window." That is a genuinely useful recovery story and it flows from D1's correction: since exFAT *does* have birthtime, a lost DB is less catastrophic than T1243 assumes.

### 4.3 Windows/size: the two-numbers policy (G3, V11)

Given V11 (a 14× gap between logical and on-disk), the policy must be:

- **Display one number, chosen per volume, and always show the other on hover/detail.**
- Default = **on-disk (`st_blocks × 512`)** on APFS/exFAT/HFS+.
- **Exception:** in "sparse cowboy" contexts (VM images, some databases) show **both**, because the gap *is* the insight. A 20 GiB file that occupies 1.4 GiB is a finding, not an error — flag it as "sparse file: 1.4 GiB used of 20 GiB."
- **Directories:** `st_blocks` is 0 on APFS and 1 MB on exFAT (V9/V10). So a folder's "own size" must be **computed as the sum of its children**, never read from the dirent. State this in the spec as a hard rule — it's the most likely source of a "why doesn't this match Finder" bug.

### 4.4 The growth aggregation model (the real engineering problem)

To answer Q-C under insert/delete/rename, I'd store **one row per entry per baseline**, and compute folder deltas by **recursive roll-up over the current scan tree**, keyed by *(path) for display and *(inode, dev) for identity*:

- **Identity:** `(st_dev, st_ino)` within a container. Portable across rename/move on APFS/NTFS.
- **Disappearance:** in baseline, absent now → contributes a **negative** delta to every ancestor it used to live under, and its size is "reclaimed."
- **Appearance:** absent in baseline, present now → **positive** delta to current ancestors.
- **Rename/move:** same `(dev,ino)` at a different path → **move** it out of the old ancestor's delta and into the new one's. Otherwise "renamed Downloads → Downloads-old" would show as −18 GB / +18 GB and look like catastrophe.
- **Hardlinks (V13, rare but real):** counted once per `(dev,ino)`; secondary paths listed as "also appears at."
- **APFS clones:** share inodes in modern macOS. If confirmed, they behave like hardlinks and must be deduped the same way. Flagged K — needs a spike.

**Confidence bar for "moved vs new":** I'd require **inode equality plus mtime equality plus size equality** to call it a move. Inode alone is unsafe: `(dev,ino)` gets **reused** after deletion, so a deleted file and a new file can collide and we'd report "moved" for two unrelated files. This is a subtle, high-consequence rule and T1243 Q6 asks the right question but doesn't set the bar. Mine: **inode + size + mtime (±2 s)** to call "moved"; otherwise "new + deleted."

### 4.5 Noise policy (G2, V17)

**Default hide, with a one-click "show all":**

- **AppleDouble `._*`** — T1243's exclusion list misses these; V17 says they're ~50% of entries on non-Apple filesystems. Default-hidden, and never counted in "file count" metrics (they're metadata, not content).
- **`node_modules`, `.venv`, `Pods`, `target`, `.git/objects`** — default-hidden in *aggregate* views (they're regenerable), **visible in search** (a dev grepping for them must find them). T1243 has this right.
- **`System Volume Information`, `$Recycle.Bin`, `.fseventsd`, `.Spotlight-V100`, `.Trashes`, `.DocumentRevisions-V100`**.
- **Time Machine local snapshots** — none on this box (V20), but the sealed system snapshot *is* real (V19). On macOS, scan `/System/Volumes/Data` and **firmlinks are followed as one logical tree**, and never separately scan `/` or `/System` (D2, V6) or everything double-counts.

### 4.6 Incremental refresh

Agreeing with T1243: **FSEvents on macOS** (with `kFSEventStreamEventFlagItemRenamed` etc. for move detection — a genuinely underused signal), **USN journal on Windows**. Rules:

- Events are **hints**, never truth. A subtree is "maybe dirty" → re-stat it.
- **Never trust directory mtime alone** to prune (T1243 already says this; cloud sync and Spotlight indexing touch mtimes constantly, and on `noatime` mounts atime is useless — V8).
- In v1, incremental refresh is **launch-time only** ("scan changed folders since last scan — 12 s"), with full re-scan always available. No continuous daemon (Q6).

---

## 5. UI / UX

### 5.1 Views, my ranking

| Rank | View | Why | In MVP? |
|---|---|---|---|
| **1** | **"What changed" card** (§3.2) | The only view a non-expert can act on without learning the app | **Yes** |
| 2 | **Growth list** — sortable table: item, size, Δ, Δ/day, created, cause | The workhorse; every filter plugs in | **Yes** |
| 3 | **Treemap with growth heat** (T1243 #2) | Genuinely good for *locating* growth spatially; expensive | Phase 2 |
| 4 | Size treemap (classic) | Table stakes but crowded market | Phase 2 |
| 5 | Folder history sparkline | Lovely, low priority | Phase 3 |
| 6 | Sunburst | Decorative; cut | No |

My pushback on T1243's ranking is that **the app should open on the answer, not the explorer**. A tool that opens on a treemap asks the user to do the analysis; a tool that opens on "+48 GB since Nov 12, 3 causes" has already done it.

### 5.2 Interaction rules I'd hold to

- **One global window pill** (`since [baseline ▾]`) — persistent, always visible, drives every view (agrees with T1243 §6).
- **"Scrub the baseline"** — a timeline of stored baselines; select any as the comparison point. Agrees, and I'd add: the pill shows the *age and size* of both sides ("`since Nov 12` · `1.5 TB → 1.55 TB`") so the user can sanity-check.
- **Never render a growth number without its baseline stamp** visible on screen. This is the core anti-distrust rule.
- **Explain-the-number affordance:** every column header with a `?` that opens a plain-language panel ("Δ since baseline = current size − size at baseline; folders include deleted children as negative"). Directly targets T1243 §9's trust concern.
- **Search that behaves like Finder's** (name/glob) plus structured filters.
- **Actions:** Reveal in Finder; **Move to Trash** (never `rm`); Copy path; **"Move to…"** (same volume only — cross-volume moves are copies and must be labelled as such, or the user watches a 40 GB progress bar they didn't expect).
- **Undo log** with a "Trashed by this app" list and a Restore button — cheap, and the single best trust feature after trash-only.
- **Protected-path list**, enforced at the action layer, not the scan layer: `/System`, `/usr`, `/bin`, `C:\Windows`, and any path whose rule-confidence is low.

### 5.3 The cold-start / no-baseline screen (D7, Q11)

Since growth is the differentiator, this screen *is* the product's first impression. Rules:

1. If no baseline exists, the launch screen is **Q-A only**: "biggest things created in the last 7 / 30 / 90 days" — all derivable from birthtime/mtime with zero history, so the app is useful in 15 seconds on a cold install.
2. A prominent, **costed** prompt to create a baseline, shown once per container, dismissible, never nagging.
3. The word "growth" must **not appear** anywhere until a baseline exists. Showing "0 GB growth" or a disabled growth column on first launch teaches the user the app is broken.

### 5.4 Accessibility & scale realities

- Any list of ≥10,000 rows must be **virtualized** (otherwise the app dies exactly where it's most useful).
- Growth numbers must be readable by screen reader; treemap is inherently inaccessible so it must never be the *only* representation of anything (accessibility as a design constraint, not an afterthought).

### 5.5 Tech-stack / UI rendering choice (agrees with T1243's problem, different emphasis)

T1243's table weighs Rust/Tauri/Electron/Go on binary size and iteration speed. The weighing I'd add:

- **The scan engine is a separable library with a CLI head** — agreed, and I'd make it a **hard architectural rule**: the GUI never does filesystem walking; it talks to the engine over an in-process API and a small result-cache. That's what makes the perf spikes in §2 worth anything.
- **Performance ceiling:** use `getattrlistbulk(2)` on macOS (one syscall returns dirent + chosen attrs — incl. birthtime) rather than `readdir` + `stat` per entry; and **skip attributes the view doesn't need** in the fast pass (no `FinderInfo`, no xattrs, no ACLs until drill-in). This is the difference between minutes and seconds.
- **UI stack:** my recommendation is **native macOS (SwiftUI/AppKit) first** — but with the *scan engine in Rust as a static lib with a C ABI*, so the cross-platform story is "swap the frontend," not "rewrite the engine." That gets the best of both: native polish + portable engine + no Electron irony.

---

## 6. Data model

### 6.1 Schema (SQLite, per machine — with the container fix from D2)

```sql
-- Keyed by CONTAINER, not volume (V5/V18):
create table containers(
  id text primary key,           -- APFS container / physical-store UUID; else volume UUID
  kind text,                     -- 'apfs'|'exfat'|'hfs+'|'ntfs'|'smb'
  device text,                   -- 'disk3'
  capacity_bytes integer,
  fs_uuid text,                  -- for mount matching across reboots
  last_seen_at integer
);

create table volumes(            -- children of a container (APFS has many)
  id integer primary key,
  container_id text references containers(id),
  volume_uuid text,
  name text,                     -- 'Macintosh HD' | 'Data' | 'Extreme SSD'
  mount_point text,
  role text,                     -- 'system'|'data'|'preboot'|'vm'|'recovery'|'user'
  scanned integer default 0
);

create table baselines(
  id integer primary key,
  container_id text references containers(id),
  taken_at integer,
  engine_version text,
  entry_count integer,
  total_logical integer,
  total_ondisk integer,
  duration_ms integer,
  notes text
);

-- One row per entry per baseline. This is the growth backbone.
create table entries(
  baseline_id integer references baselines(id),
  container_id text,
  path text,                     -- display path
  parent_path text,
  name text,
  dev integer, ino integer,      -- identity key (dev,ino)
  kind integer,                  -- enum: file|dir|symlink|bundle
  size_logical integer,
  size_ondisk integer,
  birth integer, mtime integer,
  is_bundle_root integer default 0,
  apple_double integer default 0,   -- G2
  sparse integer default 0,          -- G3: ondisk < 0.5*logical
  nlink integer,
  mime_bucket text,                 -- extension-independent kind for filters
  cause text,                       -- §3.4 attribution, filled post-scan
  primary key (baseline_id, path)
);
create index entries_parent on entries(baseline_id, parent_path);
create index entries_ino    on entries(baseline_id, container_id, dev, ino);
create index entries_delta  on entries(baseline_id, mime_bucket, size_ondisk);

create table moves(             -- corrections so renames don't read as +/-
  baseline_id integer,
  from_path text, to_path text,
  dev integer, ino integer,
  confidence real,
  primary key (baseline_id, from_path)
);

create table trash_log(         -- undo + protected-path audit trail
  id integer primary key,
  at integer, path text, bytes integer, rule text
);
```

### 6.2 Sizing and the "aggregate small files" decision (Q4)

- **Measured reality (V14–V17):** 264,002 entries on one external volume; internal Data volume holds 1.5 TB. Realistic total: **1–5 M entries per container**, so a full baseline is roughly 100 MB of SQLite. That is fine for a local DB and is why "one row per entry" is affordable.
- **Decision I lean to:** store everything **except** configurable skips (`node_modules` children below a floor, AppleDouble metadata, and a user-set **size floor** like "<1 MB and not the newest 1000 in its folder"). The floor is the one that saves the most space with the least loss of meaning, because a 500 KB file's contribution to a growth question is noise — **but** its *existence* matters for "what's new," so the floor must not apply to the newest-N-in-folder set. That nuance is why the rule is "skip small files unless recently created."
- **Indexes:** `(baseline_id, parent_path)` for tree roll-up; `(baseline_id, container_id, dev, ino)` for identity; a partial index on `mime_bucket`/`size_ondisk` for filters.
- **Retention:** newest 5 + decimated weekly/monthly tail (per §4.2). Retention is *per container*, and the UI must warn before pruning ("this drops your only baseline older than 3 months").
- **Growth roll-up:** computed **on demand, in memory, over the current scan tree** rather than stored — because every baseline-pair combination is a different query, and pre-computing all pairs is O(n²) storage. Cache the last computed roll-up keyed by (baseline_id).

### 6.3 Provenance for trust (T1243 §9 — the best idea in that doc)

Every rendered number carries a machine-readable provenance record:
`{ baseline_id, taken_at, engine_version, size_basis: ondisk|logical, excludes: [..] }`.
Rendered as: "computed from scan of 2026-12-05 02:10 vs baseline 2026-11-12 — excludes `node_modules`, AppleDouble." When a number disagrees with Finder/`du`, the Explain panel names the reason (firmlinks, hardlinks, sparse, mounts).

---

## 7. MVP scoping

### Phase 0 — spikes (throwaway, ~1 week, decide with data not opinion)

1. **exFAT deep-directory spike** — reproduce V16 on a synthetic 250 k-entry dir; measure `getattrlistbulk` vs `scandir`+`stat`; determine whether a **depth/entry-count guard** ("this directory has 249 k entries; scan it in background / skip / sample top-N?") is mandatory. **This is the single highest-risk unknown.**
2. **APFS clone detection** — can we distinguish clones from independent sparse files (V12/K)? Decide the dedup rule.
3. **Container topology** — confirm `getfsstat(3)`/`statfs` returns container identity, not just volume UUIDs (V21 says `stat -f %T` can't).
4. **SQLite perf at 5 M rows** — the roll-up query for "top 40 folders by Δ since baseline" on 5 M rows.
5. **TCC/FDA spike** — which paths actually require Full Disk Access (V7), and whether a sandboxed build can ever do a complete scan; and notarization implications for using `getattrlistbulk` on external volumes.

### Phase 1 — MVP (my scoping, differs from T1243)

**Must have:**
- Volume picker **grouped by physical container**, with "Macintosh HD" as the friendly name and Data/VM/etc. folded in (D2). No volume-UUID rows.
- Full scan with **progress, cancellation, partial results, and per-subtree skip** (§2's scale cliff).
- `getattrlistbulk`-based engine, library + CLI head.
- **Q-A screen on cold start**: biggest files/folders **created** in last 7/30/90 days (birthtime + mtime fallback) — usable in 15 s, no baseline. *T1243 puts this in Phase 2 via "filters for min size + age windows" but never makes it the cold-start experience; I would.*
- List view with size / created / modified / kind / cause columns, sortable and filterable (min size, age window, kind/extension, search/glob).
- **Attribution rules table** with confidence + safety levels (§3.4). This is cheap to build and it's the feature that makes the app feel smart rather than mechanical.
- Noise policy (AppleDouble default-hidden, bundles as one item, symlinks not followed, `st_blocks` summed for folders).
- Reveal in Finder; Move to Trash; Copy path; Trashed-by-this-app undo list.
- **Costed baseline creation** (D7). Nothing else about growth yet.
- Explain-the-number panel with provenance.

**Explicitly not in MVP:** growth columns, treemap, snapshot diffing, FSEvents incremental, watchlists, exports, sunburst, cloud anything.

### Phase 2 — the differentiator
Second+ baselines; growth columns (Δ, Δ/day, % of growth); "what changed" card; growth heat on treemap; move detection with the §4.4 confidence bar; reclaimed-space (negative deltas).

### Phase 3 — speed & reach
FSEvents launch-time incremental scans; USN on Windows if a Windows frontend is ever built; exports (CSV/JSON report for the IT persona); saved filters; folder-history sparklines.

---

## 8. Risks

| # | Risk | Severity | Mitigation |
|---|---|---|---|
| R1 | **exFAT deep-directory O(n²) stall** (V16/V23) — a real user drive may take hours to scan | **Critical** | Phase-0 spike; hard budget + progress + partial results + skip; surface "this volume has a 250 k-entry directory" as a first-class status, never hang silently |
| R2 | **Volume/container topology confusion** (D2, V5/V6) — double-counting, "7 disks" in the picker | High | Key on container; fold system volumes; never scan both `/` and Data; test against this machine's real topology |
| R3 | **Numbers don't match Finder/`du`** → trust death | High | V9/V10/V11 rules; provenance + Explain panel; on-disk default with sparse override |
| R4 | **Permission wall** (V7) — FDA needed for a complete scan; sandbox fights `getattrlistbulk` on external volumes | High | Phase-0 spike; graceful "incomplete scan: N paths unreadable" banner; never silently omit |
| R5 | **Baseline loss / reinstall / DB corruption** (G4) | Medium | Birthtime fallback gives a synthetic baseline; open on Q-A screen, not an error; export/import baselines |
| R6 | **Destructive action + wrong attribution** (deleting a VM's 20 GiB raw disk kills the VM) | **High** | Attribution must express *safety*, not just cause; protect in-flight/pending files (`*.download`, `*.crdownload`, `.qb`, `*.partial`); trash-only; undo |
| R7 | **Scope creep into CleanMyMac territory** | Medium | Hard rule: never auto-delete, never "clean." Advisor only. |
| R8 | **Rust core + SwiftUI FFI complexity** in a one-person project | Medium | Keep the engine behind a narrow C ABI and a CLI; if FFI proves costly in Phase 0, fall back to a Swift engine and revisit cross-platform later |
| R9 | **Multi-user Macs** — scanning `/Users/*` requires admin/FDA and creates privacy exposure | Medium | Scope to the current user by default; explicit opt-in for all users |
| R10 | **No local Time Machine snapshots here (V20)** so that risk is unproven, but sealed-system-snapshot duplication (V19) is real | Low | Exclude the sealed root volume; never scan both snapshots |
| R11 | **Snapshot DB growth** (1–5 M entries/container × retained baselines) | Medium | Retention policy + size floor + partial indexes; decimated tail |
| R12 | **`stat -f %B` vs `%b` confusion (V1)** leaking into the engine | Low | Use the Rust/POSIX layer (`stat_birthtime` via `getattrlist`), not shell format strings, for anything authoritative |

---

## 9. Open questions for the user

> **This is the primary deliverable.** Each question has options with pros/cons and my recommendation. Settling these is what turns this brainstorm into a spec.

### Q1. How do we identify "one disk" — by volume UUID or by container?

- **Options:**
  - **(a) Volume UUID** (T1243's current proposal).
  - **(b) Container / physical-store UUID**, with volumes as children.
- **Pros/cons:** (a) is the obvious POSIX-ish answer and works on exFAT/HFS+ where it *is* the right key — but on APFS it fragments one 2 TB internal disk into 7 volumes (V5, D2), giving a confusing picker and 7 baselines for one physical drive; it also breaks `df` accounting, since free space is per-container and `capacity in use by volumes` ≠ what any one volume reports (V18). (b) is correct on macOS and slightly more work (read `diskutil apfs` / IOKit), and must degrade gracefully on non-APFS.
- **Recommendation: (b), with (a) as the fallback for non-APFS volumes.** One-line rationale: I verified seven volume UUIDs on one physical disk here — (a) would ship a disk analyzer that thinks you own seven disks.

### Q2. Which filesystem do we scan first — internal APFS only, or attached drives too?

- **Options:** (a) APFS-only, v1. (b) APFS + exFAT/attached from day one.
- **Pros/cons:** (a) avoids the V16 deep-directory cliff entirely and gets a correct MVP fast; but the pain ("my disk is full") frequently *is* the external drive, and my machine's exFAT drive is at 95% (V18/`df`), so the highest-value target might come second. (b) serves the real pain but front-loads R1, the biggest technical risk in the project.
- **Recommendation: (b) — but with the Phase-0 deep-directory spike as a go/no-go gate before writing the scan engine.** One-line rationale: scanning the volume that's actually full is the whole product, and R1 is unknown precisely because it's testable in a week.

### Q3. Platform and stack — native macOS, or cross-platform from day one?

- **Options:**
  - **(a) Native macOS SwiftUI frontend + Rust scan engine (C ABI static lib).**
  - (b) Tauri (Rust core + web UI) — single codebase, cross-platform.
  - (c) Go + Wails.
  - (d) Electron.
- **Pros/cons:** (a) best polish, best macOS API access (`getattrlistbulk`, FSEvents, birthtime as first-class), and the Rust engine is genuinely portable later; cost is that Windows users are unserved and you own two languages. (b) is the single-codebase answer and Rust is the right engine language, but webview UI quirks in a *precision* app (tiny numbers, big lists) plus testing two platforms; also Tauri's macOS packaging still has to solve FDA/TCC, same as (a). (c) smaller UI ecosystem, Go's ecosystem is good for scanning. (d) fastest to build, worst fit for a disk-space tool whose own footprint is a credibility question.
- **Recommendation: (a).** One-line rationale: the author is on macOS, the pain is on macOS, and "later port the frontend" is a much cheaper path than "later rewrite the UI" — with the engine-in-Rust rule preserving the option.

### Q4. What is the size floor for stored entries — store everything, or aggregate small files?

- **Options:** (a) store every entry. (b) aggregate files below a floor (e.g. <1 MB) into a per-folder rollup row. (c) store everything except a recent-N carve-out: skip small files *unless* they're among the newest in their folder.
- **Pros/cons:** (a) is exact and simplest, at ~100 MB/container per baseline (V17 sizes this at 264 k entries for one volume). (b) saves the most space but loses "what's new" for small files, which is a core MVP feature. (c) preserves the recently-created signal while shedding noise, at the cost of a more complex roll-up and a trickier "why is this folder's count odd" explanation.
- **Recommendation: (c).** One-line rationale: a 9 MB log and a 8 MB new cache file are the whole point of the app, while ten thousand 40 KB config files are not — so the floor should target staleness, not just size.

### Q5. Is the treemap in MVP?

- **Options:** (a) hit-the-ground treemap (classic disk-analyzer onboarding). (b) list + "what changed" card first, treemap in Phase 2 (my §5.1).
- **Pros/cons:** (a) is the shape users already know from DaisyDisk/WinDirStat, so no learning curve and a decent first screenshot; but it competes with a crowded market on their terms and it does not show time. (b) differentiates immediately and matches the "answer first" positioning, at the cost of a less familiar first screen and no spatial overview early on.
- **Recommendation: (b).** One-line rationale: the product's claim is that time, not space, is the missing axis — so leading with a space-only visualization argues against ourselves.

### Q6. Background / resident watcher — in v1, later, or never?

- **Options:** (a) never; on-demand scan only. (b) optional resident watcher (FSEvents/USN) with tray notifications in v1. (c) Phase 3 optional watcher.
- **Pros/cons:** (a) keeps the trust/permission surface minimal and avoids a permanent background process in a *diagnostic* tool. (b) delivers the "drive almost full + here's what grew" notification, which is a genuinely delightful moment — but multiplies permission prompts, needs FDA permanently, and raises "why is this app always running" suspicion. (c) gets the delight later without paying the trust cost now.
- **Recommendation: (c).** One-line rationale: a watcher's value depends on the app already being trusted, and trust has to be earned by on-demand accuracy first.

### Q7. Is growth shown as per-folder roll-up, per-item, or both?

- **Options:** (a) per-item deltas only. (b) folder roll-up only ("top movers"). (c) both, with the folder number clearly labelled as "includes children."
- **Pros/cons:** (a) is precise but makes the user do the mental aggregation. (b) directly answers "where did my space go" but hides a single enormous file. (c) is what users want, at the cost of requiring the §4.4 rename/move handling to be right, or the numbers double-count.
- **Recommendation: (c), but only after the move-detection confidence bar is implemented.** One-line rationale: folder roll-up without correct rename handling produces -18 GB/+18 GB artefacts that destroy trust in every other number.

### Q8. What is the creation-date fallback when birthtime is unavailable or unreliable?

- **Options:** (a) birthtime, else mtime (T1243's current proposal). (b) birthtime, else `ctime`, else mtime. (c) birthtime only; grey out "created" when missing.
- **Pros/cons:** (a) is simple and, per V3, works even on exFAT on macOS — so the fallback rarely fires on our target platforms, which is a point *in favour* of (a) being right and cheap. (b) adds a middle tier that is subtly wrong (`ctime` changes on chmod/chown/metadata writes, so it'd misreport "created" for old files that merely had permissions changed — actively misleading). (c) is the most honest but makes the feature look broken on platforms lacking birthtime.
- **Recommendation: (a), with `ctime` shown as a separate "metadata changed" column, never as "created."** One-line rationale: I verified birthtime survives touch and append on exFAT here, so fallbacks should stay simple and dishonest tiers must not masquerade as creation dates.

### Q9. How do we handle deleted and reclaimed space in growth reports?

- **Options:** (a) show only positive growth; deletions shown as a separate "reclaimed" line. (b) net Δ (positives minus deletions). (c) both net and gross, with gross as the default.
- **Pros/cons:** (a) is the most encouraging but can hide churn (a folder oscillating ±50 GB reads as flat). (b) can understate a real problem (a folder that grew 60 GB while losing 40 GB of junk is genuinely 20 GB bigger — correct, but hides the story). (c) is most informative but busiest.
- **Recommendation: (c), with net Δ as the headline and gross as a hover/expandable detail.** One-line rationale: the headline question is "is my disk filling up," and gross breakdown is what you check when the answer surprises you.

### Q10. External-drive scope for v1 — USB only, NTFS-on-Mac, SD cards, NAS?

- **Options:** (a) USB/Thunderbolt external only, read-only-ish (exFAT/HFS+/APFS). (b) add NTFS-on-Mac (read-only via the built-in driver, or requires a paid/OSS NTFS driver — a distribution complication). (c) add NAS/SMB.
- **Pros/cons:** (a) covers the vast majority and avoids driver politics. (b) hits a genuine wall: macOS's built-in NTFS support is read-only in practice for third-party tools and legally/financially awkward, so "surface what grew on my NTFS drive" would be a broken promise. (c) is attractive for the IT persona but, as D5 notes, is a *semantic* blocker — other clients mutate the NAS between scans so "since baseline" attributes change to the wrong actor.
- **Recommendation: (a) for v1; NAS explicitly a non-goal with the shared-state rationale; NTFS read-only best-effort only if it comes free.** One-line rationale: a growth feature that misattributes change is worse than one that's absent.

### Q11. Cold start / baseline UX — what exactly does the user see with no history?

- **Options:** (a) show growth columns disabled with an explanatory banner (T1243's approach, softened). (b) open on the birthtime/mtime "what's new" screen only, with no growth UI at all, plus a costed baseline prompt. (c) auto-create a baseline silently on first scan.
- **Pros/cons:** (a) teaches the user that the app is incomplete on first launch — a bad first impression, and it puts the burden on them to understand the model. (b) is immediately useful, honest, and sets up the "aha" on second launch, at the cost of showing nothing novel in the first 15 seconds. (c) is the smoothest flow but surreptitious — a background process quietly recording your filesystem is exactly the suspicion pattern the local-only promise is meant to dispel.
- **Recommendation: (b), with the word "growth" not appearing until a baseline exists.** One-line rationale: I'd rather explain "here's what's new" for 15 seconds than imply the app is broken for 15 seconds, and silent baselines undermine the privacy pitch.

### Q12. Rename/move detection — how confident must we be before calling something "moved"?

- **Options:** (a) `(dev,ino)` match alone. (b) `(dev,ino)` + size + mtime (±2 s). (c) fingerprint (size + mtime + partial hash) for cross-device moves only.
- **Pros/cons:** (a) is cheapest but unsafe, because inode numbers are **reused** after deletion — a deleted file and an unrelated new file can collide and we'd report a "move" that never happened. (b) is cheap and safe within a container. (c) is needed only when a volume is copied between devices, which is rare and can be deferred.
- **Recommendation: (b), with (a) explicitly banned.** One-line rationale: inode reuse makes (a) produce confidently wrong histories, and wrong history is unrecoverable.

### Q13. Storage location & DB lifecycle — what happens on reinstall, DB loss, or two Macs?

- **Options:** (a) `~/Library/Application Support/<app>/index.db`, opaque, no export. (b) same, plus export/import of baselines. (c) user-selectable location (so an external drive's baselines travel with the drive).
- **Pros/cons:** (a) is simplest and matches platform norms; but a reinstall or a `~/Library` cleanup silently destroys growth history (G4). (b) adds a "save my history" affordance and a migration path. (c) is genuinely nice for the "IT checks the drive monthly" persona — the baseline follows the drive — but requires container-keyed DBs, i.e. one DB per container, which changes the schema in §6 from per-machine to per-container.
- **Recommendation: (b) now, design the schema so (c) is possible later (container-keyed IDs already are).** One-line rationale: losing history should degrade to the birthtime fallback, not to zero, and exporting costs little.

### Q14. License, distribution, and notarization?

- **Options:** (a) free open-source. (b) paid. (c) free with paid extras. (d) free source, paid binary/support.
- **Pros/cons:** (a) builds trust fastest for a tool that asks for Full Disk Access — and FDA is a hard requirement, so an auditable codebase is a real advantage; cost is no revenue and no obligation to maintain. (b) fits a polished tool but requires a Demo/Trial story that a disk analyzer makes awkward ("buy it to learn what's using your disk"). (c)/(d) split the difference and let the trust-building artifact (source) coexist with a sustainable binary.
- **Recommendation: (a) for v1 — open-source, notarized, sandbox-relaxed as needed for FDA — and decide monetization only once the differentiator is proven.** One-line rationale: a local-only tool that wants Full Disk Access should be maximally auditable first and monetized second.

### Q15. Product name and tagline?

- **Options:** T1243's list (DiskBloom, WhatGrew, DiskLapse, DiskDiff, SizeTrail, Growler, Tallyho) plus my adds: **`DiskLog`**, **`GrewIt`**, **`SinceThen`**, **`Volime`** (volume + time), **`Filled`**.
- **Pros/cons:** names with "Disk" are descriptive but generic and collided in the App Store; verbs/statements (`WhatGrew`, `SinceThen`, `Filled`) are distinctive and immediately explain the differentiator but harder to type/remember; `DiskLog` is the clearest on the "git log for your disk" framing but also the most category-confusable with logging tools.
- **Recommendation: `WhatGrew` (title case: "What Grew?") as the working name, tagline "Disk usage, with a history."** One-line rationale: it names the product's actual question rather than its subject, which is the whole positioning.

### Q16. Bundle/package handling and the "one logical thing" question?

- **Options:** (a) `.app`, `.photoslibrary`, `.xcodeproj`, `.sparsebundle`, `.dmg` all treated as single items. (b) apps are items, libraries are expandable, bundles are items. (c) only top-level user-visible bundles (`.app`, `.photoslibrary`) are collapsed.
- **Pros/cons:** (a) is the most findable ("Chrome is 1.2 GB") but hides useful internals. (b)/(c) preserve drill-in where it matters. Critically, per V22/V16, `.sparsebundle` is a special case: it *contains* a 249,222-entry `bands/` directory that stalls a naive scan — so a bundle that looks like "one 881 GB file" actually hides a pathological subtree that must be scannable for growth questions, or excludable for speed.
- **Recommendation: (c) for display, plus an explicit sparsebundle/disk-image rule: collapse by default, allow drill-in with the R1 warning.** One-line rationale: bundles are the right unit for "what can I delete," but a disk image's contents are often the answer to "what grew."

### Q17. Scan budget and the deep-directory cliff — what does the app do when a directory is enormous?

- **Options:** (a) no special handling (scan until done). (b) hard per-directory entry budget (e.g. stat up to 50 k entries, then "sampled"). (c) background/threaded sub-scan with progress and a Skip button.
- **Pros/cons:** (a) risks an unbounded stall — the concrete failure I measured (V16/V23) where a 249 k-entry exFAT directory took >4 minutes and did not complete; an app that hangs on a normal user drive is dead on arrival. (b) bounds time but silently produces incomplete numbers, which is exactly the trust violation the app exists to avoid. (c) is honest, bounded by user attention rather than by a magic number, and lets a partial scan answer "the easy 95%" immediately.
- **Recommendation: (c), with an explicit, visible status: "1 directory is slow to enumerate (249,222 entries) — [Scan in background] [Skip] [Show top 100]]."** One-line rationale: partial results plus a visible escape hatch is trustworthy in a way that a silent cap never is.

### Q18. Do we support multi-user machines / scanning other users' data?

- **Options:** (a) current user only. (b) opt-in all-users scan with admin prompt.
- **Pros/cons:** (a) needs no escalation and sidesteps the privacy problem of enumerating someone else's files, but on a shared Mac the "disk is full" cause is often another user's account. (b) answers the real question but requires admin/FDA and creates a genuine privacy exposure — enumerating and reporting another person's filenames and sizes needs a clear, in-app consent story.
- **Recommendation: (a) for v1, with the other-users' aggregate size shown as a single unlabeled number if readable.** One-line rationale: a disk analyzer that needs admin rights and then reports on other people is a hard sell; give the total, not the details.

### Q19. Attribution rules — how aggressive should delete suggestions be?

- **Options:** (a) suggestion + user confirms every time. (b) "safe" classes (`node_modules`, caches, logs) pre-checked for batch actions. (c) no suggestions, only facts.
- **Pros/cons:** (a) is safest but tedious when 200 `node_modules` dirs are reclaimable. (b) is the genuinely useful version and is where the app earns "smart," but it's the feature most likely to delete something precious — and my §3.4 table deliberately marks VM images and media libraries as **not** suggestible. (c) is maximally safe and maximally dull; the product becomes a better `du`.
- **Recommendation: (a) for v1, with (b)'s batch affordance limited to the `node_modules`/cache/log classes and VM/media blocked outright.** One-line rationale: the first version of a delete suggestion should err toward boring, because one wrong 20 GiB suggestion ends the app's reputation.

### Q20. Success criteria for the MVP — how do we know it worked?

- **Options:** (a) subjective ("I use it and it finds my junk"). (b) quantitative: cold-start-to-answer under 20 s on a 1.5 TB volume; a full scan under 60 s on the internal disk (excluding a flagged slow directory); second-launch growth card under 10 s; and "numbers agree with `du` to within 5% on a sample of 50 folders."
- **Pros/cons:** (a) is honest for a personal tool but unverifiable in review and lets perf regressions slip. (b) is measurable and directly encodes the R1–R4 mitigations, at the cost of needing a reproducible test volume.
- **Recommendation: (b), with the "agrees with `du`" check as the non-negotiable gate.** One-line rationale: §2 gave me hard numbers that the T1243 doc's estimates don't match, so the spec should ship with numbers that can fail.

### Q21. Sync / multi-machine baselines — in scope at all?

- **Options:** (a) never, per machine. (b) export/import only. (c) cloud sync of baselines.
- **Pros/cons:** (a) matches the local-only promise and is the simplest; growth history stays with the machine. (b) supports the "IT audits the drive monthly" persona without any cloud. (c) contradicts the privacy pitch and adds account surface — a clear non-goal.
- **Recommendation: (a)+(b).** One-line rationale: local-only is a trust feature, not a limitation; export covers the multi-machine case without an account.

---

## 10. Next steps (my proposal)

1. Settle §9 (Q1, Q2, Q3, Q8, Q11, Q12, Q17 first — they gate the schema and the engine).
2. Run the Phase-0 spikes, starting with R1 (exFAT deep directory) — it is the only finding that can invalidate the architecture.
3. Write `SPEC-<date>.md` recording decisions with their verified-evidence citations from §2, so the "why" survives the brainstorming session.
4. Then, and only then, per `SPINNING-OFF-PROJECTS.md`, spin off a repo — on explicit instruction.

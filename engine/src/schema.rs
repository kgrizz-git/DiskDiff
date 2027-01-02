//! SQL schema for the local store (SPEC §5.3), created and versioned by
//! `db::Store`. One transaction per migration.

pub const SCHEMA_VERSION: i64 = 8;

pub const SCHEMA_V1: &str = r#"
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
create table attribution_packs(
  version integer primary key, rules_json text, installed_at integer
);
create index entries_parent on entries(snapshot_id, parent_path);
create index entries_identity on entries(snapshot_id, container_id, dev, ino);
create index entries_filter on entries(snapshot_id, mime_bucket, size_ondisk);
create index entries_birth on entries(snapshot_id, birth);
"#;

/// v2: non-reusable scan run ids and process ownership for abandoned-snapshot
/// recovery. Additive so existing v1 databases migrate in place.
pub const SCHEMA_V2: &str = r#"
alter table scan_runs add column owner_pid integer;
alter table scan_runs add column owner_started integer;
create table scan_run_seq(
  id integer primary key check(id = 1),
  next_id integer not null
);
insert into scan_run_seq(id, next_id)
  values(1, coalesce((select max(id) from scan_runs), 0) + 1);
"#;

/// v3: clone IDs on stored entry rows so the seal folder cache can dedupe
/// APFS clones the same way the scanner and snapshot totals do.
pub const SCHEMA_V3: &str = r#"
alter table entries add column clone_id integer;
"#;

/// v4: lossless raw path bytes for persisted filter queries and actions.
pub const SCHEMA_V4: &str = r#"
alter table entries add column raw_path blob;
"#;

/// v5: exact nanosecond birth/mtime for persisted filter cutoffs and sorts.
pub const SCHEMA_V5: &str = r#"
alter table entries add column birth_ns integer;
alter table entries add column mtime_ns integer;
"#;

/// v6: distinguish full snapshots (individual entry rows retained) from
/// rollup-only tail snapshots whose entries retention removed.
pub const SCHEMA_V6: &str = r#"
alter table snapshots add column entries_retained integer not null default 1;
update snapshots set entries_retained = 0
 where complete = 1 and entry_count > 0
   and not exists (select 1 from entries e where e.snapshot_id = snapshots.id);
"#;

/// v7: descendant totals on folder rows. NULL means not computed (older
/// snapshots); `size_logical`/`size_ondisk` stay zero for folders, so sums
/// over `entries` still count every file once. `folder_partial` holds
/// `FolderTotal::flags`: bit 0 = lower bound, bit 1 = shared content.
pub const SCHEMA_V7: &str = r#"
alter table entries add column folder_logical integer;
alter table entries add column folder_ondisk integer;
alter table entries add column folder_partial integer;
"#;

/// v8: checkpoint tables for an interrupted scan. Paths are raw bytes.
/// `cp_withheld.dir_path` is the visible directory that owns the digest.
/// The digest itself is not a path, and no checkpoint table stores a
/// withheld directory path or a withheld directory's `dev` or `ino`.
/// Hidden kind counts live on `cp_withheld_agg`, which is that directory's
/// own delta (decision 6). The store secret is created once, outside
/// `resume_json`.
pub const SCHEMA_V8: &str = r#"
alter table scan_issues add column raw_path blob;

-- Seal writes folder totals and skips stored issues by raw path, once per
-- folder. Without these both are quadratic.
create index entries_dir_raw on entries(snapshot_id, raw_path) where kind='dir';
create index scan_issues_raw on scan_issues(run_id, raw_path);

create table checkpoint_meta(
  run_id integer primary key,
  version integer not null,
  root_listed integer not null default 0
);
create table cp_dir(
  run_id integer not null,
  path blob not null,
  dev integer,
  ino integer,
  state text not null,
  primary key(run_id, path)
);
create table cp_identity(
  run_id integer not null,
  seq integer not null,
  dev integer not null,
  ino integer not null,
  nlink integer not null,
  clone_id integer not null,
  logical integer not null,
  ondisk integer not null,
  scan_first_inode integer not null,
  scan_first_clone integer not null,
  writer_first_inode integer not null,
  writer_first_clone integer not null,
  raw_path blob,
  ancestor_path blob,
  withheld integer not null,
  primary key(run_id, seq)
);
create table cp_withheld(
  run_id integer not null,
  dir_path blob not null,
  digest text not null,
  withheld_count integer not null,
  primary key(run_id, dir_path)
);
create table cp_withheld_agg(
  run_id integer not null,
  path blob not null,
  hidden_logical integer not null default 0,
  du_ondisk integer not null default 0,
  dedup_ondisk integer not null default 0,
  hidden_files integer not null default 0,
  hidden_dirs integer not null default 0,
  hidden_symlinks integer not null default 0,
  hidden_others integer not null default 0,
  mount_boundaries integer not null default 0,
  unreadable_count integer not null default 0,
  slow_count integer not null default 0,
  primary key(run_id, path)
);
create table cp_subfloor(
  run_id integer not null,
  path blob not null,
  logical integer not null default 0,
  ondisk integer not null default 0,
  primary key(run_id, path)
);
create table cp_mount(
  run_id integer not null,
  path blob not null,
  dev integer not null,
  ino integer not null,
  primary key(run_id, path)
);
create table cp_secret(
  id integer primary key check(id = 1),
  secret blob not null
);
"#;

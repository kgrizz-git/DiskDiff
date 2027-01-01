/* diskscan.h — C ABI for the DiskDiff scan engine.
 *
 * The SwiftUI app links libdiskscan.a and drives scans through this header.
 * A scan runs on its own thread behind an opaque handle: start, stream
 * batches via the callback, cancel from any thread, wait, free.
 *
 * Path pointers are valid only during the callback invocation.
 */
#ifndef DISKSCAN_H
#define DISKSCAN_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct {
    const char *path; /* NUL-terminated, valid only during the callback */
    uint32_t path_len; /* bytes, excluding the NUL */
    uint8_t kind;     /* 0=file 1=dir 2=symlink 3=other */
    uint8_t folder_size; /* folders: 0=size unknown, 1=descendant total,
                            2=total is a lower bound; +4 when a known total
                            includes hardlinked or cloned files;
                            0 for other kinds */
    uint64_t dev;
    uint64_t ino;
    uint64_t clone_id; /* APFS clone group, 0 = none/unknown */
    uint64_t nlink;
    uint64_t size_logical;
    uint64_t size_ondisk; /* st_blocks*512; exFAT uses bulk DATAALLOCSIZE */
    uint64_t birth_unix_ns;
    uint64_t mtime_unix_ns;
} DiskEntry;

typedef struct {
    uint64_t entries;
    uint64_t files;
    uint64_t dirs;
    uint64_t symlinks;
    uint64_t other;
    uint64_t logical_bytes;
    uint64_t ondisk_bytes;    /* per-path sum (du-comparable) */
    uint64_t ondisk_deduped;  /* physical footprint (hardlinks deduped) */
    uint64_t hardlinks_deduped;
    uint64_t unreadable;
    uint64_t mount_boundaries;
    int32_t cancelled;
    int32_t complete;
    uint64_t duration_ms;
    uint64_t first_batch_ms;
    uint64_t entries_100k_ms;
    int64_t persisted;   /* 1 sealed, 0 not persisted/discarded, -1 store error */
    uint64_t snapshot_id;
    uint64_t slow_dirs;    /* directories over the slow threshold */
    uint64_t skipped_dirs; /* subtrees skipped by the user (scan incomplete) */
    int64_t run_id;        /* scan run row (0 if none was created) */
} DiskStats;

typedef struct {
    const char *root; /* NUL-terminated UTF-8 path */
    uint32_t threads;
    int32_t prune_mounts;  /* non-zero: do not descend into mount points
                              (APFS firmlinks are still traversed) */
    const char *db_path;   /* NULL = no persistence */
    const char *container_id; /* required when db_path is set */
    uint64_t floor_bytes;  /* sub-floor threshold (0 = 10 MiB) */
    uint32_t full_keep;     /* full snapshots retained (0 = 2) */
    uint32_t tail_cap;      /* rollup-only tail retained (0 = 3) */
} DiskOptions;

/* Streamed batch callback. May be invoked from any scan worker thread
 * (calls are serialized). Return 0 to continue, non-zero to cancel.
 * Do NOT call diskscan_scan_wait/free from inside it. Must not be NULL. */
typedef int (*DiskBatchCb)(const DiskEntry *entries, size_t n, void *user);

/* Filtered query over a persisted snapshot's individual entries.
 * Strings are NUL-terminated UTF-8. Callback receives at most one sorted
 * batch of the top `limit` matches (0 = 20000); `out_total` gets all matches.
 * Return 0 on success, -1 bad args/callback abort, -2 non-UTF-8, -3 store error. */
typedef struct {
    const char *db_path;
    const char *root;
    const char *extension;  /* NULL/empty = any */
    const char *name;       /* NULL/empty = any; case-insensitive substring */
    uint64_t snapshot_id;
    uint64_t size_floor;    /* > floor (0 = none) */
    int64_t created_cutoff_ns;  /* 0 = any; createdStamp >= cutoff */
    int64_t modified_cutoff_ns; /* 0 = any; mtime >= cutoff */
    int32_t kind_filter;    /* 0 = all, 1 = files, 2 = folders */
    int32_t show_metadata;  /* non-zero = show metadata junk */
    int32_t show_likely_junk;
    int32_t size_basis;     /* for size_floor and sort 0: 0 = on disk,
                               1 = logical */
    int32_t sort_order;     /* 0 = size by size_basis, 1 = created,
                               2 = modified, 3 = on-disk size, 4 = logical
                               size, 5 = name (case-insensitive), 6 = path,
                               7 = kind. Descending unless sort_ascending.
                               Unknown dates and sizes come last. */
    int32_t max_depth;      /* 0 = any */
    uint32_t limit;         /* 0 = 20000 */
    uint32_t sort_ascending; /* non-zero = ascending */
    const char *exclude_hex; /* items moved since the scan, one per line:
                                "hexpath[ logical ondisk shared]". The subtree
                                is omitted and the sizes leave every folder
                                above it; shared != 0 makes those totals lower
                                bounds. */
} DiskQueryOptions;

int diskscan_query_entries(const DiskQueryOptions *opts, DiskBatchCb cb,
                           void *user, uint64_t *out_total);

/* Opaque scan handle. */
typedef struct ScanHandle ScanHandle;

/* Returns 0 on success, -1 on a null/invalid argument (incl. NULL cb and
 * empty db_path/container_id), -2 if root, db_path or container_id is not
 * valid UTF-8, -4 if a persist scan cannot record the owner identity, or -5 if
 * another scan of this container is still running. A trailing slash on root is
 * dropped. The callback streams until the scan ends; the scan runs on its own thread. */
int diskscan_scan_start(const DiskOptions *opts, DiskBatchCb cb, void *user,
                        ScanHandle **out_handle);
/* Ask the scan to skip a subtree (FR-006); takes effect for directories not
 * yet started. Returns 0, -1 on an invalid or missing path, -2 if the path is
 * not a directory, or -5 if the scan is not allowed to show that path.
 * A refused path is not recorded. */
int diskscan_scan_skip(ScanHandle *handle, const char *path);
/* Request cancellation; safe from another thread. Returns 0, -1 if NULL. */
int diskscan_scan_cancel(ScanHandle *handle);
/* Join the scan and copy its statistics. Returns 0, -1 on NULL/double wait,
 * -3 if the scan thread panicked. Call once per handle. */
int diskscan_scan_wait(ScanHandle *handle, DiskStats *out_stats);
/* Folder totals of a finished scan, complete or not: the `limit` largest and
 * the `limit` most recently created folders (0 = 20000), without duplicates.
 * Call between wait and free. Returns 0, -1 on bad args, an unfinished scan or
 * a callback abort. During the scan itself, streamed folders have no size. */
int diskscan_scan_folders(ScanHandle *handle, uint32_t limit, DiskBatchCb cb,
                          void *user);
/* Same rows as diskscan_scan_folders. If out_visible is non-NULL, it receives
 * how many folders the scan may list. That count can exceed the rows returned.
 * The four-argument entry point stays, so a caller built against it still
 * links. */
int diskscan_scan_folders_visible(ScanHandle *handle, uint32_t limit,
                                  DiskBatchCb cb, void *user,
                                  uint32_t *out_visible);
/* Release the handle (joins if wait was not called). */
void diskscan_scan_free(ScanHandle *handle);

/* One incomplete checkpoint. incomplete is 1. blocked is 1 while the run is
 * still running, including an unknown owner. status: 1 cancelled, 2 partial,
 * 3 failed, 4 interrupted, 5 running. */
typedef struct {
    int64_t run_id;
    uint64_t snapshot_id;
    int32_t blocked;
    int32_t incomplete;
    int32_t status;
    int32_t prune_mounts;
    uint64_t floor_bytes;
    uint64_t entries;
    uint64_t logical_bytes;
    uint64_t ondisk_bytes;
    uint64_t unreadable;
    uint64_t skipped_dirs;
} DiskCheckpoint;

/* Newest usable incomplete checkpoint. root NULL selects the newest match.
 * out_root receives the checkpoint root. 0 found, -1 bad args, -2 non-UTF-8,
 * -3 store error, -6 none. Does not start a scan or change the checkpoint. */
int diskscan_checkpoint_lookup(const char *db_path, const char *root,
                               DiskCheckpoint *out, char *out_root,
                               size_t root_cap);
/* Stored rows of an incomplete checkpoint. Other-user paths are omitted.
 * A limit of 0 streams every row, and out_total is that count. A positive
 * limit streams only the limit largest plus the limit newest rows that are
 * not directories, and out_total counts all stored rows that are not
 * directories. out_incomplete is set to 1. Does not make the snapshot queryable.
 * 0 ok, -1 bad args or callback abort, -2 non-UTF-8, -3 store error,
 * -4 not a usable incomplete checkpoint. */
int diskscan_checkpoint_entries(const char *db_path, int64_t run_id,
                                uint32_t limit, DiskBatchCb cb, void *user, uint64_t *out_total,
                                int32_t *out_incomplete);
/* Recomputed folder totals for an incomplete checkpoint. Other-user folders
 * are omitted. out_incomplete is set to 1. out_visible may be NULL.
 * Same return codes as diskscan_checkpoint_entries. */
int diskscan_checkpoint_folders(const char *db_path, int64_t run_id,
                                uint32_t limit, DiskBatchCb cb, void *user,
                                uint32_t *out_visible, int32_t *out_incomplete);
/* Resume a checkpoint on its own thread. The handle uses the same wait,
 * cancel, skip, and free calls as diskscan_scan_start. A running run,
 * including an unknown owner, is refused and is not discarded. opts must carry
 * the checkpoint's root, floor_bytes, and prune_mounts, and the container id of
 * the original scan. Stored rows are not sent to the callback again, although
 * the final statistics include them. A failed store write ends with
 * persisted = -1.
 * 0 started, -1 bad args, -2 non-UTF-8, -3 store error, -4 owner identity
 * unavailable, -5 refused. */
int diskscan_resume_start(const DiskOptions *opts, int64_t run_id,
                          DiskBatchCb cb, void *user, ScanHandle **out_handle);
/* Discard a running checkpoint whose owner is not alive. Refused while the
 * owner is alive, and refused after seal or finish. 0 discarded, -1 bad
 * args, -2 non-UTF-8, -3 store error, -4 refused. */
int diskscan_checkpoint_discard(const char *db_path, int64_t run_id);

const char *diskscan_version(void);

/* Junk classification: 0 none, 1 metadata junk (FR-008), 2 likely junk
 * (FR-031). kind is the DiskEntry kind. */
int diskscan_junk_class(const char *path, int32_t kind);
/* 1 if never trashable/delete-suggestible (FR-039/FR-040/FR-043), else 0.
 * Resolves the real path; use it in the action path before mutating. */
int diskscan_trash_denylisted(const char *path, int32_t kind);
/* Same classes but purely lexical (no filesystem access): cheap per entry,
 * for display. The action path must use diskscan_trash_denylisted. */
int diskscan_trash_denylisted_lexical(const char *path, int32_t kind);

/* Current size of Trash candidates, read from disk. */
typedef struct {
    uint64_t logical;
    uint64_t ondisk;
    uint64_t added_ondisk; /* on-disk bytes added beyond the items before it;
                              adds up to the selection total */
    int32_t partial; /* non-zero: unreadable or withheld contents; lower bounds */
    int32_t shared;  /* non-zero: contains hardlinked or cloned files */
} DiskMeasure;
/* `out_items` gets one result per path. `out_total` covers the selection,
 * counting repeated and nested paths and each hardlink/clone group once. Blocks while
 * walking folders: call it off the main thread. Returns 0, -1 on bad args. */
int diskscan_measure(const char *const *paths, size_t n, DiskMeasure *out_items,
                     DiskMeasure *out_total);

/* ---- Store handle (app-side actions) ---------------------------------- */

/* Opaque local-database handle. */
typedef struct StoreHandle StoreHandle;

/* Open (or create) the local database. 0 ok, -1 bad args, -2 non-UTF-8 path,
 * -3 store error. */
int diskscan_store_open(const char *db_path, StoreHandle **out_handle);
/* Release a store handle. */
void diskscan_store_close(StoreHandle *handle);
/* Legacy direct insert: append a Trash action to the audit log. 0 ok, -1 bad
 * args (including NULL or non-UTF-8 strings), -3 error. The app uses
 * begin/finish for crash-safe pending rows; retained for ABI compatibility. */
int diskscan_log_trash(StoreHandle *handle, const char *path,
                       const char *trash_path, uint64_t bytes,
                       const char *rule, const char *restore_status);
/* Write the audit row before moving (returns its id > 0) so a crash cannot
 * leave a Trash move unaudited. -1 bad args, -3 store error. */
int64_t diskscan_begin_trash(StoreHandle *handle, const char *path,
                             uint64_t bytes, const char *rule);
/* Finalize a pending audit row after the move. 0 ok, -1 bad args, -3 error,
 * -4 row missing. */
int diskscan_finish_trash(StoreHandle *handle, int64_t id,
                          const char *trash_path, const char *restore_status);
/* Acknowledge a complete snapshot as a baseline. `notes` may be NULL.
 * 0 ok, -1 bad args, -2 non-UTF-8 notes, -3 store error, -4 incomplete
 * snapshot, -5 not found. */
int diskscan_acknowledge_baseline(StoreHandle *handle, int64_t snapshot_id,
                                  const char *notes);
/* Copy the newest run's scan issues into buf as NUL-terminated
 * "path<TAB>detail" lines (only complete lines that fit). Returns the number
 * of lines written, or -1. */
int diskscan_recent_issues(StoreHandle *handle, char *buf, size_t cap);
/* Copy a specific scan run's issues (kind='scan') into buf in the same
 * format. Returns the number of lines written, or -1. */
int diskscan_run_issues(StoreHandle *handle, int64_t run_id, char *buf,
                        size_t cap);
/* Newest complete snapshot id. 0 ok, -1 bad args, -3 error, -6 none. */
int diskscan_latest_snapshot(StoreHandle *handle, int64_t *out_id);

/* Layout parity with the Rust #[repr(C)] structs (64-bit targets). */
#ifdef __cplusplus
#define DISKSCAN_STATIC_ASSERT static_assert
#else
#define DISKSCAN_STATIC_ASSERT _Static_assert
#endif
#if defined(__LP64__) || defined(_LP64)
DISKSCAN_STATIC_ASSERT(sizeof(DiskEntry) == 80, "DiskEntry layout drift");
DISKSCAN_STATIC_ASSERT(sizeof(DiskStats) == 160, "DiskStats layout drift");
DISKSCAN_STATIC_ASSERT(sizeof(DiskQueryOptions) == 104, "DiskQueryOptions layout drift");
DISKSCAN_STATIC_ASSERT(offsetof(DiskQueryOptions, snapshot_id) == 32, "DiskQueryOptions.snapshot_id offset drift");
DISKSCAN_STATIC_ASSERT(offsetof(DiskQueryOptions, size_floor) == 40, "DiskQueryOptions.size_floor offset drift");
DISKSCAN_STATIC_ASSERT(offsetof(DiskQueryOptions, created_cutoff_ns) == 48, "DiskQueryOptions.created offset drift");
DISKSCAN_STATIC_ASSERT(offsetof(DiskQueryOptions, kind_filter) == 64, "DiskQueryOptions.kind offset drift");
DISKSCAN_STATIC_ASSERT(offsetof(DiskQueryOptions, limit) == 88, "DiskQueryOptions.limit offset drift");
DISKSCAN_STATIC_ASSERT(offsetof(DiskQueryOptions, exclude_hex) == 96, "DiskQueryOptions.exclude offset drift");
DISKSCAN_STATIC_ASSERT(sizeof(DiskOptions) == 48, "DiskOptions layout drift");
DISKSCAN_STATIC_ASSERT(sizeof(DiskCheckpoint) == 80, "DiskCheckpoint layout drift");
DISKSCAN_STATIC_ASSERT(offsetof(DiskCheckpoint, snapshot_id) == 8, "DiskCheckpoint.snapshot offset drift");
DISKSCAN_STATIC_ASSERT(offsetof(DiskCheckpoint, floor_bytes) == 32, "DiskCheckpoint.floor offset drift");
DISKSCAN_STATIC_ASSERT(offsetof(DiskEntry, folder_size) == 13, "DiskEntry.folder_size offset drift");
DISKSCAN_STATIC_ASSERT(sizeof(DiskMeasure) == 32, "DiskMeasure layout drift");
DISKSCAN_STATIC_ASSERT(offsetof(DiskEntry, dev) == 16, "DiskEntry.dev offset drift");
DISKSCAN_STATIC_ASSERT(offsetof(DiskEntry, birth_unix_ns) == 64, "DiskEntry.birth offset drift");
DISKSCAN_STATIC_ASSERT(offsetof(DiskStats, cancelled) == 88, "DiskStats.cancelled offset drift");
DISKSCAN_STATIC_ASSERT(offsetof(DiskStats, duration_ms) == 96, "DiskStats.duration offset drift");
DISKSCAN_STATIC_ASSERT(offsetof(DiskStats, persisted) == 120, "DiskStats.persisted offset drift");
DISKSCAN_STATIC_ASSERT(offsetof(DiskStats, snapshot_id) == 128, "DiskStats.snapshot offset drift");
DISKSCAN_STATIC_ASSERT(offsetof(DiskStats, slow_dirs) == 136, "DiskStats.slow offset drift");
DISKSCAN_STATIC_ASSERT(offsetof(DiskStats, skipped_dirs) == 144, "DiskStats.skipped offset drift");
DISKSCAN_STATIC_ASSERT(offsetof(DiskStats, run_id) == 152, "DiskStats.run_id offset drift");
#endif

#ifdef __cplusplus
}
#endif

#endif /* DISKSCAN_H */

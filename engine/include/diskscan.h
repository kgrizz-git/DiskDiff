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
} DiskStats;

typedef struct {
    const char *root; /* NUL-terminated UTF-8 path */
    uint32_t threads;
    int32_t stay_on_device; /* non-zero: stop at mount points */
} DiskOptions;

/* Return 0 to continue, non-zero to cancel the scan. */
typedef int (*DiskBatchCb)(const DiskEntry *entries, size_t n, void *user);

/* Opaque scan handle. */
typedef struct ScanHandle ScanHandle;

/* Returns 0 on success, -1 bad pointer, -2 non-UTF-8 root. */
int diskscan_scan_start(const DiskOptions *opts, DiskBatchCb cb, void *user,
                        ScanHandle **out_handle);
/* Request cancellation; safe from another thread. */
int diskscan_scan_cancel(ScanHandle *handle);
/* Join the scan and copy its statistics. Call once per handle. */
int diskscan_scan_wait(ScanHandle *handle, DiskStats *out_stats);
/* Release the handle (joins if wait was not called). */
void diskscan_scan_free(ScanHandle *handle);

const char *diskscan_version(void);

#ifdef __cplusplus
}
#endif

#endif /* DISKSCAN_H */

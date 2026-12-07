use crate::PgMajorVersion;

pub const MY_PGVERSION: PgMajorVersion = PgMajorVersion::PG19;

/// `PG_CONTROL_VERSION` from `catalog/pg_control.h`.
pub const PG_CONTROL_VERSION: u32 = 1905;
/// `CATALOG_VERSION_NO` from `catalog/catversion.h`.
pub const CATALOG_VERSION_NO: u32 = 202610061;

pub const XACT_XINFO_HAS_DROPPED_STATS: u32 = 1u32 << 8;

pub const XLOG_DBASE_CREATE_FILE_COPY: u8 = 0x00;
pub const XLOG_DBASE_CREATE_WAL_LOG: u8 = 0x10;
pub const XLOG_DBASE_DROP: u8 = 0x20;

pub const BKPIMAGE_APPLY: u8 = 0x02; /* page image should be restored during replay */
pub const BKPIMAGE_COMPRESS_PGLZ: u8 = 0x04; /* page image is compressed */
pub const BKPIMAGE_COMPRESS_LZ4: u8 = 0x08; /* page image is compressed */
pub const BKPIMAGE_COMPRESS_ZSTD: u8 = 0x10; /* page image is compressed */

pub const SIZEOF_RELMAPFILE: usize = 524; /* sizeof(RelMapFile) in relmapper.c */

// List of subdirectories inside pgdata.
// Copied from src/bin/initdb/initdb.c (unchanged from v17 as of REL_19_0)
pub const PGDATA_SUBDIRS: [&str; 23] = [
    "global",
    "pg_wal/archive_status",
    "pg_wal/summaries",
    "pg_commit_ts",
    "pg_dynshmem",
    "pg_notify",
    "pg_serial",
    "pg_snapshots",
    "pg_subtrans",
    "pg_twophase",
    "pg_multixact",
    "pg_multixact/members",
    "pg_multixact/offsets",
    "base",
    "base/1",
    "pg_replslot",
    "pg_tblspc",
    "pg_stat",
    "pg_stat_tmp",
    "pg_xact",
    "pg_logical",
    "pg_logical/snapshots",
    "pg_logical/mappings",
];

pub fn bkpimg_is_compressed(bimg_info: u8) -> bool {
    const ANY_COMPRESS_FLAG: u8 = BKPIMAGE_COMPRESS_PGLZ | BKPIMAGE_COMPRESS_LZ4 | BKPIMAGE_COMPRESS_ZSTD;

    (bimg_info & ANY_COMPRESS_FLAG) != 0
}


pub const XLOG_HEAP2_PRUNE_ON_ACCESS: u8 = 0x10;
pub const XLOG_HEAP2_PRUNE_VACUUM_SCAN: u8 = 0x20;
pub const XLOG_HEAP2_PRUNE_VACUUM_CLEANUP: u8 = 0x30;


pub const XLOG_OVERWRITE_CONTRECORD: u8 = 0xD0;
pub const XLOG_CHECKPOINT_REDO: u8 = 0xE0;

// New in PG 19 (checked against REL_19_0).

/// `XLOG_ASSIGN_LSN`: a no-op record that only assigns an LSN (replaces
/// gist's retired `XLOG_GIST_ASSIGN_LSN`).
pub const XLOG_ASSIGN_LSN: u8 = 0xC0;
/// `XLOG_LOGICAL_DECODING_STATUS_CHANGE`: the payload is one `bool`, and redo
/// sets `CheckPoint.logicalDecodingEnabled`.
pub const XLOG_LOGICAL_DECODING_STATUS_CHANGE: u8 = 0xF0;

/// `xl_heap_prune.flags` bits that set the visibility map (`heapam_xlog.h`).
pub const XLHP_VM_ALL_VISIBLE: u16 = 1 << 8;
pub const XLHP_VM_ALL_FROZEN: u16 = 1 << 9;

/// `xl_heap_delete.flags`: logical decoding skips this delete.
pub const XLH_DELETE_NO_LOGICAL: u8 = 1 << 5;

/// `MultiXactOffset` is 64-bit in PG 19, so an offsets SLRU page holds
/// `BLCKSZ / 8` entries (`multixact_internal.h`).
pub const MULTIXACT_OFFSETS_PER_PAGE: u16 = crate::BLCKSZ / 8;

/// `MultiXactOffset` is 64-bit in PG 19 and does not wrap around
/// (`MultiXactAdvanceNextMXact`).
pub fn multixact_offset_follows(a: MultiXactOffset, b: MultiXactOffset) -> bool {
    a > b
}

/// `xlp_info` of the pages that `wal_generator` writes. PG 19 removed
/// `XLP_BKP_REMOVABLE`, and its old bit 0x0004 now means
/// `XLP_FIRST_IS_OVERWRITE_CONTRECORD`, so no flag is set.
pub const WAL_GENERATOR_XLP_INFO: u16 = 0;

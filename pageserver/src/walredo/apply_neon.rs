use anyhow::Context;
use byteorder::{ByteOrder, LittleEndian};
use bytes::BytesMut;
use pageserver_api::key::Key;
use pageserver_api::reltag::SlruKind;
use postgres_ffi::v17::nonrelfile_utils::{
    mx_offset_to_flags_bitshift, mx_offset_to_flags_offset, mx_offset_to_member_offset,
    transaction_id_set_status,
};
use postgres_ffi::{BLCKSZ, pg_constants};
use postgres_ffi_types::forknum::VISIBILITYMAP_FORKNUM;
use tracing::*;
use utils::lsn::Lsn;
use wal_decoder::models::record::NeonWalRecord;

/// Can this request be served by neon redo functions
/// or we need to pass it to wal-redo postgres process?
pub(crate) fn can_apply_in_neon(rec: &NeonWalRecord) -> bool {
    // Currently, we don't have bespoken Rust code to replay any
    // Postgres WAL records. But everything else is handled in neon.
    #[allow(clippy::match_like_matches_macro)]
    match rec {
        NeonWalRecord::Postgres {
            will_init: _,
            rec: _,
        } => false,
        _ => true,
    }
}

pub(crate) fn apply_in_neon(
    record: &NeonWalRecord,
    lsn: Lsn,
    key: Key,
    page: &mut BytesMut,
) -> Result<(), anyhow::Error> {
    match record {
        NeonWalRecord::Postgres {
            will_init: _,
            rec: _,
        } => {
            anyhow::bail!("tried to pass postgres wal record to neon WAL redo");
        }
        //
        // Code copied from PostgreSQL `visibilitymap_prepare_truncate` function in `visibilitymap.c`
        //
        NeonWalRecord::TruncateVisibilityMap {
            trunc_byte,
            trunc_offs,
        } => {
            // sanity check that this is modifying the correct relation
            let (rel, _) = key.to_rel_block().context("invalid record")?;
            assert!(
                rel.forknum == VISIBILITYMAP_FORKNUM,
                "TruncateVisibilityMap record on unexpected rel {rel}"
            );
            let map = &mut page[pg_constants::MAXALIGN_SIZE_OF_PAGE_HEADER_DATA..];
            map[*trunc_byte + 1..].fill(0u8);
            /*----
             * Mask out the unwanted bits of the last remaining byte.
             *
             * ((1 << 0) - 1) = 00000000
             * ((1 << 1) - 1) = 00000001
             * ...
             * ((1 << 6) - 1) = 00111111
             * ((1 << 7) - 1) = 01111111
             *----
             */
            map[*trunc_byte] &= (1 << *trunc_offs) - 1;
        }
        NeonWalRecord::ClearVisibilityMapFlags {
            new_heap_blkno,
            old_heap_blkno,
            flags,
        } => {
            // sanity check that this is modifying the correct relation
            let (rel, blknum) = key.to_rel_block().context("invalid record")?;
            assert!(
                rel.forknum == VISIBILITYMAP_FORKNUM,
                "ClearVisibilityMapFlags record on unexpected rel {rel}"
            );
            if let Some(heap_blkno) = *new_heap_blkno {
                // Calculate the VM block and offset that corresponds to the heap block.
                let map_block = pg_constants::HEAPBLK_TO_MAPBLOCK(heap_blkno);
                let map_byte = pg_constants::HEAPBLK_TO_MAPBYTE(heap_blkno);
                let map_offset = pg_constants::HEAPBLK_TO_OFFSET(heap_blkno);

                // Check that we're modifying the correct VM block.
                assert!(map_block == blknum);

                // equivalent to PageGetContents(page)
                let map = &mut page[pg_constants::MAXALIGN_SIZE_OF_PAGE_HEADER_DATA..];

                map[map_byte as usize] &= !(flags << map_offset);
                // The page should never be empty, but we're checking it anyway as a precaution, so that if it is empty for some reason anyway, we don't make matters worse by setting the LSN on it.
                if !postgres_ffi::page_is_new(page) {
                    postgres_ffi::page_set_lsn(page, lsn);
                }
            }

            // Repeat for 'old_heap_blkno', if any
            if let Some(heap_blkno) = *old_heap_blkno {
                let map_block = pg_constants::HEAPBLK_TO_MAPBLOCK(heap_blkno);
                let map_byte = pg_constants::HEAPBLK_TO_MAPBYTE(heap_blkno);
                let map_offset = pg_constants::HEAPBLK_TO_OFFSET(heap_blkno);

                assert!(map_block == blknum);

                let map = &mut page[pg_constants::MAXALIGN_SIZE_OF_PAGE_HEADER_DATA..];

                map[map_byte as usize] &= !(flags << map_offset);
                // The page should never be empty, but we're checking it anyway as a precaution, so that if it is empty for some reason anyway, we don't make matters worse by setting the LSN on it.
                if !postgres_ffi::page_is_new(page) {
                    postgres_ffi::page_set_lsn(page, lsn);
                }
            }
        }
        NeonWalRecord::ClearVisibilityMapFlagsV2 {
            new_heap_blkno,
            old_heap_blkno,
            flags,
        } => {
            let (rel, blknum) = key.to_rel_block().context("invalid record")?;
            assert!(
                rel.forknum == VISIBILITYMAP_FORKNUM,
                "ClearVisibilityMapFlagsV2 record on unexpected rel {rel}"
            );
            let mut changed = false;
            for heap_blkno in [*new_heap_blkno, *old_heap_blkno].into_iter().flatten() {
                let map_block = pg_constants::HEAPBLK_TO_MAPBLOCK(heap_blkno);
                let map_byte = pg_constants::HEAPBLK_TO_MAPBYTE(heap_blkno) as usize;
                let map_offset = pg_constants::HEAPBLK_TO_OFFSET(heap_blkno);
                anyhow::ensure!(
                    map_block == blknum,
                    "heap block {heap_blkno} is not on VM block {blknum}"
                );
                let map = &mut page[pg_constants::MAXALIGN_SIZE_OF_PAGE_HEADER_DATA..];
                let mask = flags << map_offset;
                if map[map_byte] & mask != 0 {
                    map[map_byte] &= !mask;
                    changed = true;
                }
            }
            // visibilitymap_clear() returns whether it cleared a bit, and
            // heap_xlog_vm_clear() sets the LSN only then.
            if changed && !postgres_ffi::page_is_new(page) {
                postgres_ffi::page_set_lsn(page, lsn);
            }
        }
        // Non-relational WAL records are handled here, with custom code that has the
        // same effects as the corresponding Postgres WAL redo function.
        NeonWalRecord::ClogSetCommitted { xids, timestamp } => {
            let (slru_kind, segno, blknum) = key.to_slru_block().context("invalid record")?;
            assert_eq!(
                slru_kind,
                SlruKind::Clog,
                "ClogSetCommitted record with unexpected key {key}"
            );
            for &xid in xids {
                let pageno = xid / pg_constants::CLOG_XACTS_PER_PAGE;
                let expected_segno = pageno / pg_constants::SLRU_PAGES_PER_SEGMENT;
                let expected_blknum = pageno % pg_constants::SLRU_PAGES_PER_SEGMENT;

                // Check that we're modifying the correct CLOG block.
                assert!(
                    segno == expected_segno,
                    "ClogSetCommitted record for XID {xid} with unexpected key {key}"
                );
                assert!(
                    blknum == expected_blknum,
                    "ClogSetCommitted record for XID {xid} with unexpected key {key}"
                );

                transaction_id_set_status(xid, pg_constants::TRANSACTION_STATUS_COMMITTED, page);
            }

            // Append the timestamp
            if page.len() == BLCKSZ as usize + 8 {
                page.truncate(BLCKSZ as usize);
            }
            if page.len() == BLCKSZ as usize {
                page.extend_from_slice(&timestamp.to_be_bytes());
            } else {
                warn!(
                    "CLOG blk {} in seg {} has invalid size {}",
                    blknum,
                    segno,
                    page.len()
                );
            }
        }
        NeonWalRecord::ClogSetAborted { xids } => {
            let (slru_kind, segno, blknum) = key.to_slru_block().context("invalid record")?;
            assert_eq!(
                slru_kind,
                SlruKind::Clog,
                "ClogSetAborted record with unexpected key {key}"
            );
            for &xid in xids {
                let pageno = xid / pg_constants::CLOG_XACTS_PER_PAGE;
                let expected_segno = pageno / pg_constants::SLRU_PAGES_PER_SEGMENT;
                let expected_blknum = pageno % pg_constants::SLRU_PAGES_PER_SEGMENT;

                // Check that we're modifying the correct CLOG block.
                assert!(
                    segno == expected_segno,
                    "ClogSetAborted record for XID {xid} with unexpected key {key}"
                );
                assert!(
                    blknum == expected_blknum,
                    "ClogSetAborted record for XID {xid} with unexpected key {key}"
                );

                transaction_id_set_status(xid, pg_constants::TRANSACTION_STATUS_ABORTED, page);
            }
        }
        NeonWalRecord::MultixactOffsetCreate { mid, moff } => {
            let (slru_kind, segno, blknum) = key.to_slru_block().context("invalid record")?;
            assert_eq!(
                slru_kind,
                SlruKind::MultiXactOffsets,
                "MultixactOffsetCreate record with unexpected key {key}"
            );
            // Compute the block and offset to modify.
            // See RecordNewMultiXact in PostgreSQL sources.
            let pageno = mid / pg_constants::MULTIXACT_OFFSETS_PER_PAGE as u32;
            let entryno = mid % pg_constants::MULTIXACT_OFFSETS_PER_PAGE as u32;
            let offset = (entryno * 4) as usize;

            // Check that we're modifying the correct multixact-offsets block.
            let expected_segno = pageno / pg_constants::SLRU_PAGES_PER_SEGMENT;
            let expected_blknum = pageno % pg_constants::SLRU_PAGES_PER_SEGMENT;
            assert!(
                segno == expected_segno,
                "MultiXactOffsetsCreate record for multi-xid {mid} with unexpected key {key}"
            );
            assert!(
                blknum == expected_blknum,
                "MultiXactOffsetsCreate record for multi-xid {mid} with unexpected key {key}"
            );

            LittleEndian::write_u32(&mut page[offset..offset + 4], *moff);
        }
        NeonWalRecord::MultixactMembersCreate { moff, members } => {
            let (slru_kind, segno, blknum) = key.to_slru_block().context("invalid record")?;
            assert_eq!(
                slru_kind,
                SlruKind::MultiXactMembers,
                "MultixactMembersCreate record with unexpected key {key}"
            );
            for (i, member) in members.iter().enumerate() {
                let offset = moff + i as u32;

                // Compute the block and offset to modify.
                // See RecordNewMultiXact in PostgreSQL sources.
                let pageno = offset / pg_constants::MULTIXACT_MEMBERS_PER_PAGE as u32;
                let memberoff = mx_offset_to_member_offset(offset);
                let flagsoff = mx_offset_to_flags_offset(offset);
                let bshift = mx_offset_to_flags_bitshift(offset);

                // Check that we're modifying the correct multixact-members block.
                let expected_segno = pageno / pg_constants::SLRU_PAGES_PER_SEGMENT;
                let expected_blknum = pageno % pg_constants::SLRU_PAGES_PER_SEGMENT;
                assert!(
                    segno == expected_segno,
                    "MultiXactMembersCreate record for offset {moff} with unexpected key {key}"
                );
                assert!(
                    blknum == expected_blknum,
                    "MultiXactMembersCreate record for offset {moff} with unexpected key {key}"
                );

                let mut flagsval = LittleEndian::read_u32(&page[flagsoff..flagsoff + 4]);
                flagsval &= !(((1 << pg_constants::MXACT_MEMBER_BITS_PER_XACT) - 1) << bshift);
                flagsval |= member.status << bshift;
                LittleEndian::write_u32(&mut page[flagsoff..flagsoff + 4], flagsval);
                LittleEndian::write_u32(&mut page[memberoff..memberoff + 4], member.xid);
            }
        }
        NeonWalRecord::MultixactOffsetCreateV2 { entries } => {
            // v19: MultiXactOffset is u64, so a page holds BLCKSZ / 8 entries.
            use postgres_ffi::v19::bindings::MULTIXACT_OFFSETS_PER_PAGE;
            let per_page = MULTIXACT_OFFSETS_PER_PAGE as u32;

            let (slru_kind, segno, blknum) = key.to_slru_block().context("invalid record")?;
            assert_eq!(
                slru_kind,
                SlruKind::MultiXactOffsets,
                "MultixactOffsetCreateV2 record with unexpected key {key}"
            );
            for (mid, moff) in entries {
                // See RecordNewMultiXact in PostgreSQL sources.
                let pageno = mid / per_page;
                let entryno = mid % per_page;
                let offset = (entryno * 8) as usize;

                let expected_segno = pageno / pg_constants::SLRU_PAGES_PER_SEGMENT;
                let expected_blknum = pageno % pg_constants::SLRU_PAGES_PER_SEGMENT;
                assert!(
                    segno == expected_segno && blknum == expected_blknum,
                    "MultixactOffsetCreateV2 record for multi-xid {mid} with unexpected key {key}"
                );

                LittleEndian::write_u64(&mut page[offset..offset + 8], *moff);
            }
        }
        NeonWalRecord::MultixactMembersCreateV2 { moff, members } => {
            let (slru_kind, segno, blknum) = key.to_slru_block().context("invalid record")?;
            assert_eq!(
                slru_kind,
                SlruKind::MultiXactMembers,
                "MultixactMembersCreateV2 record with unexpected key {key}"
            );
            // The members page layout is the same as before v19; only the
            // offsets are 64-bit (MXOffsetToFlagsOffset etc. in multixact_internal.h).
            let members_per_group = pg_constants::MULTIXACT_MEMBERS_PER_MEMBERGROUP as u64;
            let groups_per_page = pg_constants::MULTIXACT_MEMBERGROUPS_PER_PAGE as u64;
            let group_size = pg_constants::MULTIXACT_MEMBERGROUP_SIZE as u64;
            for (i, member) in members.iter().enumerate() {
                let offset = moff + i as u64;

                let pageno = offset / pg_constants::MULTIXACT_MEMBERS_PER_PAGE as u64;
                let flagsoff =
                    ((offset / members_per_group) % groups_per_page * group_size) as usize;
                let bshift = ((offset % members_per_group) as u32)
                    * pg_constants::MXACT_MEMBER_BITS_PER_XACT as u32;
                let memberoff = flagsoff
                    + pg_constants::MULTIXACT_FLAGBYTES_PER_GROUP as usize
                    + (offset % members_per_group) as usize * 4;

                let expected_segno = pageno / pg_constants::SLRU_PAGES_PER_SEGMENT as u64;
                let expected_blknum = pageno % pg_constants::SLRU_PAGES_PER_SEGMENT as u64;
                assert!(
                    segno as u64 == expected_segno && blknum as u64 == expected_blknum,
                    "MultixactMembersCreateV2 record for offset {moff} with unexpected key {key}"
                );

                let mut flagsval = LittleEndian::read_u32(&page[flagsoff..flagsoff + 4]);
                flagsval &= !(((1 << pg_constants::MXACT_MEMBER_BITS_PER_XACT) - 1) << bshift);
                flagsval |= member.status << bshift;
                LittleEndian::write_u32(&mut page[flagsoff..flagsoff + 4], flagsval);
                LittleEndian::write_u32(&mut page[memberoff..memberoff + 4], member.xid);
            }
        }
        NeonWalRecord::AuxFile { .. } => {
            // No-op: this record will never be created in aux v2.
            warn!("AuxFile record should not be created in aux v2");
        }
        #[cfg(feature = "testing")]
        NeonWalRecord::Test {
            append,
            clear,
            will_init,
            only_if,
        } => {
            use bytes::BufMut;
            if *will_init {
                assert!(*clear, "init record must be clear to ensure correctness");
                assert!(
                    page.is_empty(),
                    "init record must be the first entry to ensure correctness"
                );
            }
            if *clear {
                page.clear();
            }
            if let Some(only_if) = only_if {
                if page != only_if.as_bytes() {
                    return Err(anyhow::anyhow!(
                        "the current image does not match the expected image, cannot append"
                    ));
                }
            }
            page.put_slice(append.as_bytes());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use bytes::BytesMut;
    use pageserver_api::key::slru_block_to_key;
    use postgres_ffi::walrecord::MultiXactMember;

    use super::*;

    fn zero_page() -> BytesMut {
        BytesMut::from(&[0u8; BLCKSZ as usize][..])
    }

    #[test]
    fn multixact_offset_create_v2() {
        // v19: 1024 u64 entries per page
        let key = slru_block_to_key(SlruKind::MultiXactOffsets, 0, 1);
        let mut page = zero_page();

        // Two entries on the same page (page 1 holds multixids 1024..2047).
        let rec = NeonWalRecord::MultixactOffsetCreateV2 {
            entries: vec![(1030, 0x1_0000_0005), (1031, 0x1_0000_0007)],
        };
        apply_in_neon(&rec, Lsn(0x10), key, &mut page).unwrap();
        assert_eq!(LittleEndian::read_u64(&page[6 * 8..7 * 8]), 0x1_0000_0005);
        assert_eq!(LittleEndian::read_u64(&page[7 * 8..8 * 8]), 0x1_0000_0007);

        // A single entry leaves the others alone.
        let rec = NeonWalRecord::MultixactOffsetCreateV2 {
            entries: vec![(1032, 42)],
        };
        apply_in_neon(&rec, Lsn(0x20), key, &mut page).unwrap();
        assert_eq!(LittleEndian::read_u64(&page[7 * 8..8 * 8]), 0x1_0000_0007);
        assert_eq!(LittleEndian::read_u64(&page[8 * 8..9 * 8]), 42);
    }

    #[test]
    #[should_panic(expected = "unexpected key")]
    fn multixact_offset_create_v2_wrong_page() {
        let key = slru_block_to_key(SlruKind::MultiXactOffsets, 0, 1);
        let mut page = zero_page();
        let rec = NeonWalRecord::MultixactOffsetCreateV2 {
            entries: vec![(2048, 1)],
        };
        let _ = apply_in_neon(&rec, Lsn(0x10), key, &mut page);
    }

    /// Below u32::MAX the v19 members layout is the v17 one.
    #[test]
    fn multixact_members_create_v2_matches_v17() {
        let members: Vec<MultiXactMember> = (0..7)
            .map(|i| MultiXactMember {
                xid: 1000 + i,
                status: i % 6,
            })
            .collect();
        let moff = pg_constants::MULTIXACT_MEMBERS_PER_PAGE as u32 * 3 + 5;
        let pageno = moff / pg_constants::MULTIXACT_MEMBERS_PER_PAGE as u32;
        let key = slru_block_to_key(
            SlruKind::MultiXactMembers,
            pageno / pg_constants::SLRU_PAGES_PER_SEGMENT,
            pageno % pg_constants::SLRU_PAGES_PER_SEGMENT,
        );

        let mut v17 = zero_page();
        let rec = NeonWalRecord::MultixactMembersCreate {
            moff,
            members: members.clone(),
        };
        apply_in_neon(&rec, Lsn(0x10), key, &mut v17).unwrap();

        let mut v19 = zero_page();
        let rec = NeonWalRecord::MultixactMembersCreateV2 {
            moff: moff as u64,
            members,
        };
        apply_in_neon(&rec, Lsn(0x10), key, &mut v19).unwrap();

        assert_eq!(v17, v19);
        assert_ne!(v17, zero_page());
    }

    /// An offset above u32::MAX lands on the page and position that 64-bit
    /// arithmetic gives.
    #[test]
    fn multixact_members_create_v2_large_offset() {
        let per_page = pg_constants::MULTIXACT_MEMBERS_PER_PAGE as u64;
        let moff: u64 = (1u64 << 33) + 3;
        let pageno = moff / per_page;
        let key = slru_block_to_key(
            SlruKind::MultiXactMembers,
            (pageno / pg_constants::SLRU_PAGES_PER_SEGMENT as u64) as u32,
            (pageno % pg_constants::SLRU_PAGES_PER_SEGMENT as u64) as u32,
        );
        let mut page = zero_page();
        let rec = NeonWalRecord::MultixactMembersCreateV2 {
            moff,
            members: vec![MultiXactMember {
                xid: 0xABCD,
                status: 3,
            }],
        };
        apply_in_neon(&rec, Lsn(0x10), key, &mut page).unwrap();

        let in_page = moff % per_page;
        let group = (in_page / 4) as usize;
        let slot = (in_page % 4) as usize;
        let flagsoff = group * pg_constants::MULTIXACT_MEMBERGROUP_SIZE as usize;
        let memberoff = flagsoff + 4 + slot * 4;
        assert_eq!(
            LittleEndian::read_u32(&page[memberoff..memberoff + 4]),
            0xABCD
        );
        assert_eq!(page[flagsoff + slot], 3);
    }

    fn vm_key(blkno: u32) -> Key {
        pageserver_api::key::rel_block_to_key(
            pageserver_api::reltag::RelTag {
                spcnode: 1663,
                dbnode: 5,
                relnode: 16384,
                forknum: VISIBILITYMAP_FORKNUM,
            },
            blkno,
        )
    }

    /// An initialized VM page (non-zero pd_upper) with every bit set.
    fn full_vm_page() -> BytesMut {
        let mut page = zero_page();
        page[pg_constants::MAXALIGN_SIZE_OF_PAGE_HEADER_DATA..].fill(0xFF);
        // pd_lower / pd_upper, so that page_is_new() is false.
        LittleEndian::write_u16(&mut page[12..14], 24);
        LittleEndian::write_u16(&mut page[14..16], BLCKSZ);
        postgres_ffi::page_set_lsn(&mut page, Lsn(0x8));
        page
    }

    fn vm_bits(page: &[u8], heap_blkno: u32) -> u8 {
        let byte = pg_constants::HEAPBLK_TO_MAPBYTE(heap_blkno) as usize;
        let off = pg_constants::HEAPBLK_TO_OFFSET(heap_blkno);
        (page[pg_constants::MAXALIGN_SIZE_OF_PAGE_HEADER_DATA + byte] >> off) & 0x3
    }

    #[test]
    fn clear_vm_flags_v2_clears_and_sets_lsn() {
        let mut page = full_vm_page();
        let rec = NeonWalRecord::ClearVisibilityMapFlagsV2 {
            new_heap_blkno: Some(3),
            old_heap_blkno: Some(7),
            flags: pg_constants::VISIBILITYMAP_VALID_BITS,
        };
        apply_in_neon(&rec, Lsn(0x10), vm_key(0), &mut page).unwrap();
        assert_eq!(vm_bits(&page, 3), 0);
        assert_eq!(vm_bits(&page, 7), 0);
        assert_eq!(vm_bits(&page, 4), 0x3);
        assert_eq!(postgres_ffi::page_get_lsn(&page), Lsn(0x10));

        // LOCK clears only ALL_FROZEN.
        let rec = NeonWalRecord::ClearVisibilityMapFlagsV2 {
            new_heap_blkno: Some(4),
            old_heap_blkno: None,
            flags: pg_constants::VISIBILITYMAP_ALL_FROZEN,
        };
        apply_in_neon(&rec, Lsn(0x20), vm_key(0), &mut page).unwrap();
        assert_eq!(vm_bits(&page, 4), pg_constants::VISIBILITYMAP_ALL_VISIBLE);
        assert_eq!(postgres_ffi::page_get_lsn(&page), Lsn(0x20));
    }

    /// heap_xlog_vm_clear() leaves the LSN alone when no bit was set.
    #[test]
    fn clear_vm_flags_v2_noop_keeps_lsn() {
        let mut page = full_vm_page();
        let rec = NeonWalRecord::ClearVisibilityMapFlagsV2 {
            new_heap_blkno: Some(3),
            old_heap_blkno: None,
            flags: pg_constants::VISIBILITYMAP_VALID_BITS,
        };
        apply_in_neon(&rec, Lsn(0x10), vm_key(0), &mut page).unwrap();
        apply_in_neon(&rec, Lsn(0x20), vm_key(0), &mut page).unwrap();
        assert_eq!(postgres_ffi::page_get_lsn(&page), Lsn(0x10));
    }

    #[test]
    fn clear_vm_flags_v2_wrong_vm_block() {
        let mut page = full_vm_page();
        let heap_blkno = pg_constants::HEAPBLOCKS_PER_PAGE + 1;
        let rec = NeonWalRecord::ClearVisibilityMapFlagsV2 {
            new_heap_blkno: Some(heap_blkno),
            old_heap_blkno: None,
            flags: pg_constants::VISIBILITYMAP_VALID_BITS,
        };
        assert!(apply_in_neon(&rec, Lsn(0x10), vm_key(0), &mut page).is_err());
        apply_in_neon(&rec, Lsn(0x10), vm_key(1), &mut page).unwrap();
        assert_eq!(vm_bits(&page, heap_blkno), 0);
    }
}

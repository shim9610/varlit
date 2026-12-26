// Checkpoint coverage: a checkpoint whose entries skip records or stop short of
// its coverage is refused.

// Included by `tests.rs`, whose module it shares.

/// One index entry for a record of `payload_len` bytes at `record_offset`,
/// with no footer, as a checkpoint would hold it.
fn checkpoint_test_entry(record_offset: u64, payload_len: u64) -> RecordIndexEntry {
    RecordIndexEntry {
        block_id: 7,
        block_version: 1,
        flags: 0,
        sequence: record_offset,
        record_offset,
        payload_offset: record_offset + RECORD_HEADER_LEN,
        payload_len,
        checksum: 0,
        uncompressed_len_hint: 0,
        footer_offset: None,
        prev_same_block_offset: None,
        prev_same_key_offset: None,
        mutable_flags: 0,
        committed: true,
    }
}

fn checkpoint_record_at(record_offset: u64) -> RecordIndexEntry {
    let mut entry = checkpoint_test_entry(record_offset, 0);
    entry.block_id = INDEX_BLOCK_ID;
    entry
}

// The records a checkpoint covers are contiguous. A checkpoint that leaves a
// record out names a `covered_offset` past records that are on disk, absent
// from the checkpoint, and therefore absent from `index_entries()` and from
// every typed read. The hole can sit between two entries or after the last
// one, and a different check catches each.
#[test]
fn a_checkpoint_that_skips_records_or_stops_short_is_refused() {
    let header_len = 32;
    let first = checkpoint_test_entry(header_len, 8);
    let second = checkpoint_test_entry(first.physical_end(), 8);
    let third = checkpoint_test_entry(second.physical_end(), 8);
    let record = checkpoint_record_at(third.physical_end());
    let validate = |entries: Vec<RecordIndexEntry>| {
        let checkpoint = IndexCheckpoint {
            covered_offset: record.record_offset,
            entries,
        };
        // The observed prefix is what the scan saw, so it agrees with the
        // checkpoint: a hole is only visible as an offset gap.
        validate_index_checkpoint(
            header_len,
            record.physical_end(),
            &record,
            &checkpoint,
            checkpoint.entries.len(),
            checkpoint.entries.iter(),
        )
    };

    assert!(
        validate(vec![first.clone(), second.clone(), third.clone()]).is_ok(),
        "a checkpoint that tiles its coverage must still validate",
    );

    // The middle record left out: the third entry does not start where the
    // first one ends, which the per-entry `record_offset != previous_offset`
    // check refuses.
    assert!(matches!(
        validate(vec![first.clone(), third.clone()]),
        Err(Error::InvalidIndexCheckpoint),
    ));

    // The hole at the far end: every entry is contiguous and the checkpoint
    // stops before its own record. Only the terminal
    // `previous_offset == covered_offset` check catches this one.
    assert!(matches!(
        validate(vec![first.clone(), second.clone()]),
        Err(Error::InvalidIndexCheckpoint),
    ));
    assert!(matches!(
        validate(vec![first.clone()]),
        Err(Error::InvalidIndexCheckpoint),
    ));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ReplaceTestBlock {
    value: u64,
}

impl crate::VarlitEmpty for ReplaceTestBlock {
    fn empty() -> Self {
        Self { value: 0 }
    }
}

impl VarlitEncode for ReplaceTestBlock {
    const WIRE_TYPE: crate::WireType = crate::WireType::U64;

    fn encode_varlit(&self, encoder: &mut crate::Encoder) -> Result<()> {
        self.value.encode_varlit(encoder)
    }
}

impl VarlitDecode for ReplaceTestBlock {
    const WIRE_TYPE: crate::WireType = crate::WireType::U64;

    fn decode_varlit(decoder: &mut crate::Decoder<'_>) -> Result<Self> {
        Ok(Self {
            value: u64::decode_varlit(decoder)?,
        })
    }
}

impl VarlitBlock for ReplaceTestBlock {
    const ID: u32 = 42;
    const VERSION: u16 = 1;
    const KIND: BlockKind = BlockKind::Fixed;
    const ENDIAN: Option<Endian> = None;
    const IS_KEYED: bool = false;
    const SCHEMA_FINGERPRINT: u64 = 0x4649_4C45_0000_002A;
}

impl VarlitReplaceBlock for ReplaceTestBlock {
    fn validate_replacement(_old: &Self, _new: &Self) -> Result<()> {
        Ok(())
    }
}

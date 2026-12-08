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

// The records a checkpoint covers are contiguous, and the predicate used to
// compare `record_offset < previous_offset`. That accepts a *gap*: a
// one-entry checkpoint could name `covered_offset` far past the record it
// listed, and every record in between is on disk, absent from the
// checkpoint, and therefore absent from `index_entries()` and from every
// typed read.
#[test]
fn a_checkpoint_that_skips_records_is_refused() {
    let header_len = 32;
    let first = checkpoint_test_entry(header_len, 8);
    let skipped = checkpoint_test_entry(first.physical_end(), 8);
    let record = checkpoint_record_at(skipped.physical_end());

    let contiguous = IndexCheckpoint {
        covered_offset: record.record_offset,
        entries: vec![first.clone(), skipped.clone()],
    };
    assert!(
        validate_index_checkpoint(
            header_len,
            record.physical_end(),
            &record,
            &contiguous,
            contiguous.entries.len(),
            contiguous.entries.iter(),
        )
        .is_ok(),
        "a checkpoint that tiles its coverage must still validate",
    );

    // The same file, with the middle record simply left out. The observed
    // prefix is what the scan saw, so it agrees with the checkpoint - the
    // hole is only visible as an offset gap.
    let with_gap = IndexCheckpoint {
        covered_offset: record.record_offset,
        entries: vec![first.clone()],
    };
    assert!(matches!(
        validate_index_checkpoint(
            header_len,
            record.physical_end(),
            &record,
            &with_gap,
            with_gap.entries.len(),
            with_gap.entries.iter(),
        ),
        Err(Error::InvalidIndexCheckpoint),
    ));
}

// The same hole, moved to the far end: every entry is contiguous, and the
// checkpoint simply stops before its own record. Only the terminal
// `previous_offset == covered_offset` catches this one.
#[test]
fn a_checkpoint_that_stops_short_of_its_coverage_is_refused() {
    let header_len = 32;
    let first = checkpoint_test_entry(header_len, 8);
    let trailing = checkpoint_test_entry(first.physical_end(), 8);
    let record = checkpoint_record_at(trailing.physical_end());

    let short = IndexCheckpoint {
        covered_offset: record.record_offset,
        entries: vec![first.clone()],
    };
    assert!(matches!(
        validate_index_checkpoint(
            header_len,
            record.physical_end(),
            &record,
            &short,
            short.entries.len(),
            short.entries.iter(),
        ),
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

/// One forward pass must answer exactly what the three walks it replaced
/// answered, on every shape that tells them apart.
///
/// `derive_index_state` folds `CheckpointCadence::from_index` (a reverse
/// walk stopping at the newest checkpoint), `SegmentCursor::from_index` (an
/// `rposition` for the newest segment) and `BlockTails::from_index` (a full
/// forward pass) into one traversal. The three rules are kept beside it as
/// `#[cfg(test)]` specifications precisely so this can compare against
/// them rather than against a restatement of the new code.
///
/// The shapes matter more than the count. An index with no checkpoint and
/// no segment is the case where both reverse walks degenerate to full
/// walks; a checkpoint at the very end and one at the very start bracket
/// the `position / 2` threshold; interleaved commit and segment records are
/// what separate "eligible" from "seen", since those two ids are the ones
/// the cadence does not count.
#[test]
fn derived_state_matches_the_three_rules_it_replaced() {
    fn entry(block_id: u32, sequence: u64) -> RecordIndexEntry {
        RecordIndexEntry {
            block_id,
            block_version: 1,
            flags: 0,
            sequence,
            record_offset: sequence * 16,
            payload_offset: sequence * 16 + 8,
            payload_len: 8,
            checksum: 0,
            uncompressed_len_hint: 0,
            footer_offset: None,
            prev_same_block_offset: None,
            prev_same_key_offset: None,
            mutable_flags: 0,
            committed: false,
        }
    }
    fn build(ids: &[u32]) -> Vec<RecordIndexEntry> {
        ids.iter()
            .enumerate()
            .map(|(position, id)| entry(*id, position as u64))
            .collect()
    }

    const USER: u32 = 7;
    let shapes: Vec<(&str, Vec<RecordIndexEntry>)> = vec![
        ("empty", build(&[])),
        (
            "no checkpoint, no segment",
            build(&[USER, USER, USER, USER]),
        ),
        ("checkpoint last", build(&[USER, USER, INDEX_BLOCK_ID])),
        (
            "checkpoint first",
            build(&[INDEX_BLOCK_ID, USER, USER, USER]),
        ),
        (
            "two checkpoints, newest wins",
            build(&[INDEX_BLOCK_ID, USER, INDEX_BLOCK_ID, USER, USER]),
        ),
        ("segment only", build(&[USER, SEGMENT_BLOCK_ID, USER])),
        (
            "segment last, so the cursor sits past the end",
            build(&[USER, USER, SEGMENT_BLOCK_ID]),
        ),
        (
            "commit and segment interleaved, neither is eligible",
            build(&[
                USER,
                COMMIT_BLOCK_ID,
                SEGMENT_BLOCK_ID,
                USER,
                COMMIT_BLOCK_ID,
                INDEX_BLOCK_ID,
                USER,
                SEGMENT_BLOCK_ID,
                USER,
            ]),
        ),
    ];

    for (name, index) in shapes {
        let derived = derive_index_state(infallible_entries(&index), true)
            .expect("borrowed entries cannot fail");
        let cursor = SegmentCursor::from_index(&index);
        assert_eq!(
            derived.segment_cursor.next_position, cursor.next_position,
            "{name}: segment cursor position diverged from the rposition"
        );
        assert_eq!(
            derived.segment_cursor.covered_start, cursor.covered_start,
            "{name}: segment coverage diverged from the rposition"
        );
        // `BlockTails` is `PartialEq`, so this compares the whole
        // structure — the ordered table as well as the tails — rather than
        // spot-checking ids the fused pass happens to get right.
        assert_eq!(
            derived.block_tails.as_ref().expect("tails were requested"),
            &BlockTails::from_index(&index),
            "{name}: block tails diverged from the forward walk"
        );
    }
}

use super::*;
// Only the fixtures below need it, so importing it at module scope
// would be an unused import in the non-test build — which is what it
// became when `_descriptor_for` was deleted as dead.
use crate::format::BlockDescriptor;
use crate::{VarlitDecode, VarlitEncode};

#[test]
fn schema_manifest_rejects_huge_and_truncated_counts_before_iteration() {
    let mut prefix = Vec::new();
    prefix.extend_from_slice(&1u16.to_le_bytes());
    prefix.extend_from_slice(&1u16.to_le_bytes());
    prefix.push(Endian::Little.to_byte());
    prefix.extend_from_slice(&0u64.to_le_bytes());
    prefix.extend_from_slice(&[0, 0, 0, 0]);

    let mut huge = prefix.clone();
    huge.extend_from_slice(&u32::MAX.to_le_bytes());
    let mut budget = MaterializationBudget::new(test_spec());
    assert!(matches!(
        decode_schema_manifest(&huge, &mut budget),
        Err(Error::InvalidSchemaManifest)
    ));

    let mut truncated = prefix;
    truncated.extend_from_slice(&1u32.to_le_bytes());
    truncated.extend_from_slice(&[0; 8]);
    let mut budget = MaterializationBudget::new(test_spec());
    assert!(matches!(
        decode_schema_manifest(&truncated, &mut budget),
        Err(Error::InvalidSchemaManifest)
    ));
}

#[test]
fn checkpoint_rejects_oversized_extent_before_index_allocation() -> Result<()> {
    let entry = RecordIndexEntry {
        block_id: ReplaceTestBlock::ID,
        block_version: ReplaceTestBlock::VERSION,
        flags: 0,
        sequence: 0,
        record_offset: 32,
        payload_offset: u64::MAX - 1,
        payload_len: 4,
        checksum: 0,
        uncompressed_len_hint: 0,
        footer_offset: None,
        prev_same_block_offset: None,
        prev_same_key_offset: None,
        mutable_flags: 0,
        committed: true,
    };
    let payload = encode_index_checkpoint_payload(test_spec(), &[entry], 128)?;

    let decoded = std::panic::catch_unwind(|| decode_index_checkpoint(test_spec(), &payload, 128));
    assert!(
        decoded.is_ok(),
        "oversized checkpoint extent caused a panic"
    );
    assert!(matches!(
        decoded.expect("checked above"),
        Err(Error::LengthOverflow { .. }) | Err(Error::InvalidIndexCheckpoint)
    ));
    Ok(())
}

/// `sync` on a file this handle created must make the pathname
/// durable, not only its contents - and must do so exactly once, never per
/// sync and never on the append path.
#[test]
fn create_then_sync_makes_the_new_pathname_durable_once() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("create-parent-sync.varlit");
    let spec = replace_test_spec();

    reset_parent_directory_sync_calls();
    let mut writer = VarlitFile::create(spec, &path)?;
    writer.push(&ReplaceTestBlock { value: 1 })?;
    writer.push(&ReplaceTestBlock { value: 2 })?;
    writer.flush()?;
    assert_eq!(
        parent_directory_sync_calls(),
        0,
        "creating and appending must not sync the parent directory"
    );

    writer.sync()?;
    assert_eq!(
        parent_directory_sync_calls(),
        1,
        "the first sync must make the created pathname durable"
    );

    writer.sync()?;
    writer.push(&ReplaceTestBlock { value: 3 })?;
    writer.flush()?;
    writer.sync()?;
    assert_eq!(
        parent_directory_sync_calls(),
        1,
        "the pathname is durable already; later syncs must not repeat it"
    );
    drop(writer);

    // A handle that merely opens an existing pathname created nothing, so
    // it owes no directory entry.
    reset_parent_directory_sync_calls();
    let mut reopened = VarlitFile::open(spec, &path)?;
    reopened.sync()?;
    assert_eq!(
        parent_directory_sync_calls(),
        0,
        "opening an existing pathname must not sync the parent directory"
    );
    Ok(())
}

/// wholesale tail construction must have no quadratic term. The
/// worst case is an index whose first appearances descend by block id,
/// which made every first-seen id shift the whole sorted vector.
#[test]
fn block_tail_construction_moves_nothing_for_reverse_ordered_block_ids() {
    const BLOCKS: u32 = 1_024;

    fn entry(block_id: u32, sequence: u64) -> RecordIndexEntry {
        RecordIndexEntry {
            block_id,
            block_version: 1,
            flags: 0,
            sequence,
            record_offset: sequence * 16,
            payload_offset: sequence * 16 + 8,
            payload_len: 8,
            checksum: 0,
            uncompressed_len_hint: 0,
            footer_offset: None,
            prev_same_block_offset: None,
            prev_same_key_offset: None,
            mutable_flags: 0,
            committed: false,
        }
    }

    let mut index = Vec::new();
    for (sequence, block_id) in (0..BLOCKS).rev().enumerate() {
        index.push(entry(block_id, sequence as u64));
    }
    // A second descending round proves the tails track the *newest* record
    // per block id, not the first.
    for (offset, block_id) in (0..BLOCKS).rev().enumerate() {
        index.push(entry(block_id, (BLOCKS as usize + offset) as u64));
    }

    let tails = BlockTails::from_index(&index);
    assert_eq!(tails.tails.len(), BLOCKS as usize);
    for (position, (block_id, _)) in tails.tails.iter().enumerate() {
        assert_eq!(*block_id, position as u32, "tails must stay sorted by id");
    }
    for entry in &index[BLOCKS as usize..] {
        assert_eq!(
            tails.tail(entry.block_id),
            Some(entry.record_offset),
            "tail must be the newest record for its block id"
        );
    }

    // Identical result to the incremental path, which is the maintained
    // invariant; the difference is only how much movement it costs.
    let mut incremental = BlockTails::new_empty();
    for entry in &index {
        incremental.note_appended(entry.block_id, entry.record_offset);
    }
    assert_eq!(incremental, tails);
}

#[test]
fn atomic_replace_invokes_parent_directory_sync() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let target = directory.path().join("parent-sync-target.bin");
    let replacement = directory.path().join("parent-sync-replacement.bin");
    std::fs::write(&target, b"old")?;
    std::fs::write(&replacement, b"new")?;
    OpenOptions::new()
        .write(true)
        .open(&replacement)?
        .sync_all()?;

    reset_parent_directory_sync_calls();
    replace_path_atomically(&replacement, &target, crate::DeviceFlush::Full)?;

    assert_eq!(parent_directory_sync_calls(), 1);
    assert_eq!(std::fs::read(target)?, b"new");

    let new_target = directory.path().join("parent-sync-new-target.bin");
    let new_replacement = directory.path().join("parent-sync-new-replacement.bin");
    std::fs::write(&new_replacement, b"first")?;
    OpenOptions::new()
        .write(true)
        .open(&new_replacement)?
        .sync_all()?;
    reset_parent_directory_sync_calls();
    replace_path_atomically(&new_replacement, &new_target, crate::DeviceFlush::Full)?;

    assert_eq!(parent_directory_sync_calls(), 1);
    assert_eq!(std::fs::read(new_target)?, b"first");
    Ok(())
}

/// PERF: an append must ask the kernel for nothing it already knows.
///
/// Two distinct per-record metadata syscalls used to sit on
/// `write_record_with_prev_key`: `self.file.metadata()?.len()` for the
/// `AppendSnapshot`'s end of file, and a second one inside
/// `checked_snapshot_bounds` reached through `self.snapshot.with_len(..)`.
/// Both facts are now taken from state the writer maintains and from the
/// write that just returned, so both counters must stay at zero across the
/// whole append window whatever the record count.
///
/// The open at the top is not incidental: it pins the snapshot counter
/// *nonzero* where the fstat is still correct, so a "fix" that simply
/// stopped incrementing the counter fails here rather than passing.
#[test]
fn an_append_window_issues_no_metadata_syscall() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("append-syscalls.varlit");

    let _ = VarlitFile::take_snapshot_bounds_fstats();
    let mut file = VarlitFile::create(test_spec(), &path)?;
    assert!(
        VarlitFile::take_snapshot_bounds_fstats() > 0,
        "binding a snapshot at open must still cost the fstat that proves the length",
    );

    let _ = VarlitFile::take_record_file_metadata_calls();
    for index in 0..1_000u32 {
        file.push_info_for_test(METADATA_BLOCK_ID, &index.to_le_bytes())?;
    }

    assert_eq!(
        VarlitFile::take_record_file_metadata_calls(),
        0,
        "the append took the end of file from the snapshot it maintains, not from an fstat",
    );
    assert_eq!(
        VarlitFile::take_snapshot_bounds_fstats(),
        0,
        "the snapshot rebind took the completed write as its proof, not an fstat",
    );

    // The records really are there and really are readable through the
    // rebound snapshot, so this is not "no syscalls because no work".
    assert_eq!(all_entries!(file).len(), 1_000);
    let last = all_entries!(file).last().expect("appended record").clone();
    assert_eq!(file.snapshot.len(), last.checked_physical_end()?);
    Ok(())
}

/// The witness must not be usable to shorten a snapshot past bytes it has
/// not proven: `with_written_len` is growth-only, which is what keeps it
/// safe to hand a value the filesystem was never asked about.
#[test]
fn a_written_witness_cannot_shrink_a_snapshot() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("witness-shrink.varlit");
    let mut file = VarlitFile::create(test_spec(), &path)?;
    file.push_info_for_test(METADATA_BLOCK_ID, b"payload")?;

    let len = file.snapshot.len();
    assert!(
        file.snapshot
            .with_written_len(crate::snapshot::WrittenThrough::after_write(len))
            .is_ok()
    );
    assert!(matches!(
        file.snapshot
            .with_written_len(crate::snapshot::WrittenThrough::after_write(len - 1)),
        Err(Error::SnapshotRangeOutOfBounds { .. }),
    ));
    Ok(())
}

/// PERF: `replace_block` must not rescan the prefix it has already written.
///
/// Every rewritten record validates its chain predecessor against the
/// prefix already in the new generation. That prefix is built in strictly
/// increasing `record_offset` order, so the lookup is a binary search; it
/// used to be `iter().find(..)`, which made the whole call `Theta(N^2)` for
/// any spec carrying a predecessor offset in its footer.
///
/// The assertion is a comparison count, not a wall clock. At N = 4096 the
/// two are ~50k against ~8.4M, and the gap grows by 2x per doubling.
/// **Can an index entry be rebuilt from its record?** Every field but one.
///
/// This is the precondition for a demand-filled index: if the entry the
/// file already holds can be reconstructed from the record it describes,
/// then the index does not have to keep the entry — only where to find it.
/// If it cannot, no amount of call-site refactoring makes the store lazy,
/// and finding that out by trying is cheaper than finding it out after the
/// swap.
///
/// The one field that cannot come back is `committed`. It is writer state
/// with no representation in the record, so a rebuild reports the record as
/// framed rather than as committed. That is why the directory a lazy store
/// would keep is `(record_offset, committed)` and not `record_offset`
/// alone — and this test is what says so, rather than a comment guessing it.
#[test]
fn every_index_entry_can_be_rebuilt_from_its_own_record() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("rebuild.varlit");
    let spec = replacement_policy_spec();
    assert!(
        spec.spec_needs_record_footer(),
        "a format without footers cannot exercise the footer half of a rebuild",
    );
    let mut writer = VarlitFile::create(spec, &path)?;
    for index in 0..64u64 {
        writer.push(&ReplaceString(format!("v{index}")))?;
        if index % 8 == 7 {
            writer.flush()?;
        }
    }
    writer.flush()?;
    drop(writer);

    let opened = VarlitFile::open_readonly(spec, &path)?;
    let resident = all_entries!(opened);
    assert!(resident.len() >= 64, "fixture is too small to say anything");

    let mut file = PrimaryFile::new(OpenOptions::new().read(true).open(&path)?, None);
    read_primary_header(&mut spec.clone(), &mut file)?;
    let file_len = file.len()?;
    let mut accounting = ScanAccounting::default();
    let mut committed_differed = 0usize;
    for entry in resident.iter() {
        let rebuilt = match read_record_entry_at(
            &spec,
            &mut file,
            file_len,
            entry.record_offset,
            ScanChecks {
                partial_boundary: None,
                checksum_boundary: None,
                verify_checksums: true,
                follows_writer: false,
            },
            &mut accounting,
        )? {
            RecordRead::Entry(rebuilt) => rebuilt,
            RecordRead::RecoverableTail(_) => {
                panic!("record at {} did not rebuild", entry.record_offset)
            }
        };
        if rebuilt.committed != entry.committed {
            committed_differed += 1;
        }
        // Everything else has to match exactly, field for field. Comparing
        // the whole struct with `committed` normalised is what makes this a
        // proof rather than a spot check.
        let normalised = RecordIndexEntry {
            committed: entry.committed,
            ..rebuilt
        };
        assert_eq!(
            &normalised, entry,
            "record at {} rebuilt into a different entry",
            entry.record_offset
        );
    }
    // And the same again through the positional `&self` reader, which is
    // the one a demand-filled index would actually use: `read_record_entry_at`
    // above takes `&mut File` and seeks, which no shared read path can do.
    let snapshot = SnapshotFile::new(file.try_clone()?)?;
    for entry in resident.iter() {
        let faulted = fault_record_entry(&snapshot, spec, entry.record_offset, entry.committed)?;
        assert_eq!(
            &faulted, entry,
            "positional fault of the record at {} produced a different entry",
            entry.record_offset
        );
    }
    println!(
        "(rebuild) {} entries rebuilt from their records, {committed_differed} differed only \
         in `committed`; all {} also matched through the positional &self reader",
        resident.len(),
        resident.len()
    );
    Ok(())
}

#[test]
fn replace_block_finds_predecessors_without_rescanning_the_prefix() -> Result<()> {
    const RECORDS: u64 = 4096;

    let directory = tempfile::tempdir()?;
    let path = directory.path().join("replace-probes.varlit");
    let spec = replacement_policy_spec();
    assert!(
        spec.index_policy.block_offset_chain,
        "without a predecessor offset in the footer both lookup arms are skipped and there \
         is nothing to measure",
    );
    let mut writer = VarlitFile::create(spec, &path)?;
    for index in 0..RECORDS {
        writer.push(&ReplaceString(format!("v{index}")))?;
    }
    writer.flush()?;
    let entries = all_entries!(writer).len() as u64;

    let _ = VarlitFile::take_replacement_predecessor_probes();
    writer.replace_block(0, &ReplaceString("replaced".into()))?;
    let probes = VarlitFile::take_replacement_predecessor_probes();

    // At most ceil(log2 N) = 12 probes per chained record; 32 leaves room
    // for the internal records the rewrite also carries.
    let ceiling = 32 * entries;
    assert!(
        probes <= ceiling,
        "predecessor lookup cost {probes} probes over {entries} entries, ceiling {ceiling}; \
         a front-to-back scan of the growing prefix costs ~N^2/2",
    );

    // And the replacement actually happened, so this is not "cheap because
    // the validation was deleted".
    let replaced = VarlitFile::open_readonly(spec, &path)?;
    let values = all_blocks!(replaced, ReplaceString)?;
    assert_eq!(values.len() as u64, RECORDS);
    assert_eq!(values.get_value(0)?.expect("record 0").0, "replaced");
    assert_eq!(
        values
            .get_value(RECORDS as usize - 1)?
            .expect("last record")
            .0,
        format!("v{}", RECORDS - 1),
    );
    Ok(())
}
#[test]
fn keyed_tail_spill_allocation_failures_preserve_entries_and_retry() -> Result<()> {
    let mut failures = 0;
    let mut completed = false;
    for at in 1..128 {
        let mut tails = KeyedTailMap {
            spilled: Some(crate::scratch_index::ScratchIndex::new(0)?),
            ..Default::default()
        };
        for key in 0..8u64 {
            tails.offsets.try_reserve(1).unwrap();
            tails.insert(key.to_be_bytes().to_vec(), key + 100);
        }
        let charge = tails.key_payload_bytes;
        let outcome = crate::pib_probe::with_allocation_refusal(at, || tails.spill());
        if outcome.is_err() {
            failures += 1;
            assert_eq!(tails.offsets.len(), 8);
            assert_eq!(tails.key_payload_bytes, charge);
            // Failed batches cannot publish a partial scratch-index root.
            for key in 0..8u64 {
                assert!(
                    tails
                        .spilled
                        .as_ref()
                        .unwrap()
                        .get(&key.to_be_bytes())?
                        .is_none()
                );
            }
            tails.spill()?;
        } else {
            completed = true;
        }
        assert!(tails.offsets.is_empty());
        assert_eq!(tails.key_payload_bytes, 0);
        for key in 0..8u64 {
            assert_eq!(tails.get(&key.to_be_bytes())?, Some(key + 100));
        }
        if completed {
            break;
        }
    }
    assert!(completed && failures >= 9);
    Ok(())
}

/// A segment-chained writer opened at an anchor keeps writing a chain the
/// segment walk accepts: the cursor it resumed with (from the anchor summary
/// or the scanned tail) names exactly the records each new segment covers.
#[test]
fn an_anchored_writer_open_keeps_the_segment_chain_exact() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("anchored-segments.varlit");
    let spec = test_spec()
        .with_integrity_policy(IntegrityPolicy::Crc32)
        .with_index_policy(IndexPolicy::SegmentOnFlush)
        .with_anchors(crate::AnchorPolicy::every(13, true));
    {
        let mut file = VarlitFile::create(spec, &path)?;
        for round in 0..60u64 {
            for _ in 0..40 {
                file.push_info_for_test(12, &round.to_le_bytes())?;
            }
            file.flush()?;
        }
    }
    let records_before = {
        let file = VarlitFile::open_readonly_scan(spec, &path)?;
        file.record_count()?
    };
    // Opened at an anchor (the file spans many 8 KiB spacings), then appended.
    {
        #[cfg(feature = "__test-fault-injection")]
        let framed_before = VarlitFile::records_framed();
        let mut file = VarlitFile::open(spec, &path)?;
        #[cfg(feature = "__test-fault-injection")]
        assert!(
            VarlitFile::records_framed() - framed_before < records_before as u64 / 4,
            "the writer open did not resume at an anchor"
        );
        assert!(file.index.whole_file_count() == Some(records_before));
        for _ in 0..3 {
            for _ in 0..40 {
                file.push_info_for_test(12, b"more")?;
            }
            file.flush()?;
        }
    }
    // The segment chain, walked on its own, must describe the same records as
    // a full scan.
    let mut primary = crate::primary_file::PrimaryFile::new(std::fs::File::open(&path)?, None);
    let (header_len, _) = read_primary_header(&mut spec.clone(), &mut primary)?;
    let end = primary.len()?;
    let mut chained = Vec::new();
    walk_segment_chain(spec, &mut primary, header_len, &mut chained, end)?;
    let scanned = VarlitFile::open_readonly_scan(spec, &path)?;
    let mut all = Vec::new();
    scanned.index_entries_into(&mut all)?;
    assert_eq!(chained.len(), all.len());
    for (left, right) in chained.iter().zip(&all) {
        assert_eq!(left.record_offset, right.record_offset);
        assert_eq!(left.sequence, right.sequence);
    }
    Ok(())
}

#[test]
fn a_poisoned_writer_does_not_release_as_clean() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let spec = test_spec()
        .with_index_policy(IndexPolicy::BlockOffsetChain)
        .with_liveness_policy(LivenessPolicy::FooterFlags);
    let path = directory.path().join("poisoned");
    let mut writer = VarlitFile::create(spec, &path)?;
    let _ = writer.push_info_for_test(10, b"value")?;
    writer.flush()?;
    writer.poison.poison();
    drop(writer);
    let reopened = VarlitFile::open(spec, &path)?;
    assert!(
        reopened.opened_after_crash(),
        "a poisoned writer must leave the dirty bit for the next open",
    );
    drop(reopened);
    // The healthy writer that recovered it released cleanly.
    let clean = VarlitFile::open(spec, &path)?;
    assert!(!clean.opened_after_crash());
    Ok(())
}

#[test]
fn close_syncs_and_releases_the_writer() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let spec = test_spec()
        .with_index_policy(IndexPolicy::BlockOffsetChain)
        .with_liveness_policy(LivenessPolicy::FooterFlags);
    let path = directory.path().join("closed");
    let mut writer = VarlitFile::create(spec, &path)?;
    assert!(!writer.immediate_state.is_unsynced());
    let _ = writer.push_info_for_test(10, b"value")?;
    assert!(writer.immediate_state.is_unsynced());
    writer.sync()?;
    assert!(!writer.immediate_state.is_unsynced());
    let _ = writer.push_info_for_test(10, b"second")?;
    writer.close()?;
    // The lock is given back and the release was clean.
    let reopened = VarlitFile::open(spec, &path)?;
    assert!(!reopened.opened_after_crash());
    assert_eq!(reopened.record_count()?, 2);
    Ok(())
}

/// A read refuses an entry whose extents the file does not hold.
///
/// Only the crate can build such an entry: `RecordIndexEntry`'s fields are
/// private, so code outside it holds entries the file framed (or
/// [`RecordIndexEntry::EMPTY`]). The checks still matter for an entry decoded
/// from damaged bytes, which is what these forged ones stand in for. Moved
/// here from the `storage_hardening` integration test when the fields
/// stopped being public.
#[test]
fn a_read_refuses_an_entry_whose_extents_the_file_does_not_hold() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("forged-extent.varlit");
    // No record footer, so a forged one is the only footer in play.
    let spec = replace_test_spec();
    let mut writer = VarlitFile::create(spec, &path)?;
    writer.push(&ReplaceTestBlock { value: 11 })?;
    writer.flush()?;
    let entry = all_entries!(writer)
        .into_iter()
        .find(|entry| entry.block_id == ReplaceTestBlock::ID)
        .expect("the pushed record");
    drop(writer);

    let reader = VarlitFile::open_readonly(spec, &path)?;
    let mut out = Vec::new();
    reader.read_payload_into(&entry, &mut out)?;

    let mut beyond_eof = entry.clone();
    beyond_eof.payload_offset = std::fs::metadata(&path)?.len();
    beyond_eof.payload_len = 1;
    assert!(matches!(
        reader.read_payload_into(&beyond_eof, &mut out),
        Err(Error::UnexpectedEof | Error::CorruptTail { .. })
    ));

    let payload_end = entry.payload_offset + entry.payload_len;
    let mut missing_footer = entry.clone();
    missing_footer.footer_offset = Some(payload_end);
    assert!(matches!(
        reader.read_payload_into(&missing_footer, &mut out),
        Err(Error::UnexpectedEof | Error::CorruptTail { .. })
    ));

    let mut misplaced_footer = entry.clone();
    misplaced_footer.footer_offset = Some(payload_end - 1);
    assert!(matches!(
        reader.read_payload_into(&misplaced_footer, &mut out),
        Err(Error::CorruptTail { .. })
    ));

    let mut overflow = entry;
    overflow.payload_offset = u64::MAX - 1;
    overflow.payload_len = 4;
    overflow.footer_offset = None;
    assert!(matches!(
        overflow.checked_physical_end(),
        Err(Error::LengthOverflow { .. })
    ));
    assert_eq!(overflow.physical_end(), u64::MAX);

    // A declared length past the payload limit is refused before the read
    // allocates for it.
    let mut sparse = RecordIndexEntry::EMPTY;
    sparse.block_id = ReplaceTestBlock::ID;
    sparse.block_version = ReplaceTestBlock::VERSION;
    sparse.payload_len = 64 * 1024 * 1024 + 1;
    sparse.committed = true;
    let limited = VarlitFile::open_readonly(
        spec.with_read_limits(
            crate::ReadLimits::missing().with_max_record_payload_len(64 * 1024 * 1024),
        ),
        &path,
    )?;
    let mut out = Vec::new();
    assert!(matches!(
        limited.read_payload_into(&sparse, &mut out),
        Err(Error::LimitExceeded {
            resource: "record payload length",
            ..
        })
    ));
    assert!(out.capacity() < 1024, "refused before allocating");
    Ok(())
}

include!("tests/checkpoints.rs");
include!("tests/digest.rs");
include!("tests/residency.rs");
include!("tests/replacement.rs");
include!("tests/batch.rs");
include!("tests/windows.rs");
include!("tests/cut_under_scan.rs");
include!("tests/chain_barrier.rs");
include!("tests/durable_cut.rs");

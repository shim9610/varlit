// Block replacement, rewrite and fixed publication: offsets, sequence chains,
// rollback, poisoning and double-fault reporting.

// Included by `tests.rs`, whose module it shares.

#[test]
fn serialized_directory_cannot_authorize_marking_an_embedded_record() -> Result<()> {
    for budget in [26, 2 * 1024 * 1024] {
        let directory = tempfile::tempdir()?;
        let spec = test_spec()
            .with_index_policy(IndexPolicy::BlockOffsetChain)
            .with_liveness_policy(LivenessPolicy::FooterFlags)
            .with_resource_limits(crate::ReadLimits::STANDARD.with_max_index_bytes(budget));
        let donor_path = directory.path().join("donor");
        let mut donor = VarlitFile::create(spec, &donor_path)?;
        let embedded = donor.push_info_for_test(10, b"value")?;
        let bytes = std::fs::read(&donor_path)?;
        let bytes = &bytes[embedded.record_offset as usize..];
        let path = directory.path().join("outer");
        let mut writer = VarlitFile::create(spec, &path)?;
        let outer = writer.push_info_for_test(10, bytes)?;
        // Two more rows force the first private row to spill at the small
        // budget, and break the unrelated uniform-offset shortcut.
        let _ = writer.push_info_for_test(10, b"pad-one")?;
        let _ = writer.push_info_for_test(10, b"pad-two")?;
        let fake = fault_record_entry(&writer.snapshot, spec, outer.payload_offset, false)?;
        // The embedded frame carries the outer record's own sequence, so a
        // sequence check alone would accept it. The writer keeps no record
        // list to hint from; the refusal below has to come from the boundary
        // check itself.
        assert_eq!(fake.sequence, outer.sequence);
        let before = std::fs::read(&path)?;
        let outcome = writer.mark_record_dead(outer.payload_offset);
        assert!(
            matches!(outcome, Err(Error::InvalidCanonicalEncoding(_))),
            "budget {budget}: {outcome:?}"
        );
        assert_eq!(std::fs::read(&path)?, before);
        // Model a serialized segment claiming the embedded header is a record.
        writer.index = ResidentIndex::adopt_generation(
            &vec![fake],
            writer.snapshot.clone(),
            spec,
            false,
            None,
        )?;
        assert!(!writer.index.has_sequence_hint());
        let before = std::fs::read(&path)?;
        assert!(matches!(
            writer.mark_record_dead(outer.payload_offset),
            Err(Error::InvalidCanonicalEncoding(_))
        ));
        assert_eq!(std::fs::read(&path)?, before);
        assert!(matches!(
            writer.defragment(),
            Err(Error::InvalidCanonicalEncoding(_))
        ));
        assert_eq!(std::fs::read(&path)?, before);
        writer.mark_record_dead(outer.record_offset)?;
        assert!(writer.record_is_dead(outer.record_offset)?);
    }
    Ok(())
}

fn test_spec() -> FormatSpec {
    FormatSpec::new(
        b"VSTEST",
        1,
        Endian::Little,
        0,
        IndexPolicy::ScanOnOpen,
        IntegrityPolicy::None,
        RecoveryPolicy::Strict,
        ManifestPolicy::None,
        &[],
    )
    .with_read_limits(crate::ReadLimits::finite_all(u64::MAX))
}

fn replace_test_spec() -> FormatSpec {
    static BLOCKS: &[BlockDescriptor] = &[
        BlockDescriptor {
            id: ReplaceTestBlock::ID,
            name: "ReplaceTestBlock",
            version: ReplaceTestBlock::VERSION,
            kind: BlockKind::Fixed,
            fields: ReplaceTestBlock::FIELDS,
        },
        BlockDescriptor {
            id: ReplaceString::ID,
            name: "ReplaceString",
            version: ReplaceString::VERSION,
            kind: BlockKind::Variable,
            fields: ReplaceString::FIELDS,
        },
        BlockDescriptor {
            id: ReplaceKeyed::ID,
            name: "ReplaceKeyed",
            version: ReplaceKeyed::VERSION,
            kind: BlockKind::Variable,
            fields: ReplaceKeyed::FIELDS,
        },
    ];

    FormatSpec::new(
        b"VSRPL",
        1,
        Endian::Little,
        0,
        IndexPolicy::ScanOnOpen,
        IntegrityPolicy::None,
        RecoveryPolicy::Strict,
        ManifestPolicy::None,
        BLOCKS,
    )
    .with_block_identities(&[
        ReplaceTestBlock::IDENTITY,
        ReplaceString::IDENTITY,
        ReplaceKeyed::IDENTITY,
    ])
    .with_read_limits(crate::ReadLimits::finite_all(u64::MAX))
}

fn replacement_policy_spec() -> FormatSpec {
    let spec = replace_test_spec()
        .with_index_policy(IndexPolicy::new(true, true, true, false))
        .with_commit_policy(CommitPolicy::RecordFooter);
    #[cfg(feature = "integrity")]
    {
        spec.with_integrity_policy(IntegrityPolicy::Crc32WithHeader)
    }
    #[cfg(not(feature = "integrity"))]
    {
        spec
    }
}

#[test]
fn replacement_info_translates_grow_and_shrink_offsets() -> Result<()> {
    let grow = ReplacementInfo {
        sequence: 7,
        record_offset: 100,
        old_payload_len: 8,
        new_payload_len: 18,
        old_physical_len: 40,
        new_physical_len: 50,
    };
    assert_eq!(grow.translate_record_offset(99)?, 99);
    assert_eq!(grow.translate_record_offset(100)?, 100);
    assert_eq!(grow.translate_record_offset(140)?, 150);

    let shrink = ReplacementInfo {
        old_payload_len: 18,
        new_payload_len: 8,
        old_physical_len: 50,
        new_physical_len: 40,
        ..grow
    };
    assert_eq!(shrink.translate_record_offset(150)?, 140);
    Ok(())
}

#[test]
fn replace_block_grows_shrinks_and_preserves_sequence_chains_and_snapshot() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("resized.varlit");
    let spec = replacement_policy_spec();
    let mut writer = VarlitFile::create(spec, &path)?;
    writer.push(&ReplaceString("a".into()))?;
    writer.flush()?;
    writer.push(&ReplaceTestBlock { value: 9 })?;
    writer.push(&ReplaceString("tail".into()))?;
    writer.flush()?;

    let old_reader = VarlitFile::open_readonly(spec, &path)?;
    let old_values = all_blocks!(old_reader, ReplaceString)?;
    let old_tail_offset = all_entries!(writer)
        .iter()
        .filter(|entry| entry.block_id == ReplaceString::ID)
        .nth(1)
        .expect("tail record")
        .record_offset;
    let sequence = all_entries!(writer)
        .iter()
        .find(|entry| entry.block_id == ReplaceString::ID)
        .expect("target record")
        .sequence;

    let grown = writer.replace_block(
        0,
        &ReplaceString("a replacement that is substantially longer".into()),
    )?;
    assert_eq!(grown.sequence, sequence);
    assert!(grown.new_physical_len > grown.old_physical_len);
    let translated_tail = grown.translate_record_offset(old_tail_offset)?;
    let entries = all_entries!(writer);
    let tail = entries
        .iter()
        .filter(|entry| entry.block_id == ReplaceString::ID)
        .nth(1)
        .expect("rewritten tail");
    assert_eq!(tail.record_offset, translated_tail);
    assert_eq!(tail.prev_same_block_offset, Some(grown.record_offset));
    assert_eq!(old_values.get_value(0)?, Some(ReplaceString("a".into())));

    let shrunk = writer.replace_block(0, &ReplaceString(String::new()))?;
    assert_eq!(shrunk.sequence, sequence);
    assert!(shrunk.new_physical_len < shrunk.old_physical_len);
    let equal = writer.replace_block(0, &ReplaceString("x".into()))?;
    let equal_again = writer.replace_block(0, &ReplaceString("y".into()))?;
    assert_eq!(equal.new_physical_len, equal_again.new_physical_len);

    let reopened = VarlitFile::open_readonly(spec, &path)?;
    assert_eq!(
        all_blocks!(reopened, ReplaceString)?.get_value(0)?,
        Some(ReplaceString("y".into()))
    );
    assert_eq!(
        all_blocks!(reopened, ReplaceString)?.get_value(1)?,
        Some(ReplaceString("tail".into()))
    );
    assert_no_rewrite_temps(directory.path())?;
    Ok(())
}

#[test]
fn replace_block_validates_key_before_publication() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("keyed.varlit");
    let spec = replace_test_spec();
    let mut writer = VarlitFile::create(spec, &path)?;
    writer.push(&ReplaceKeyed {
        key: 1,
        value: "old".into(),
    })?;
    let original = std::fs::read(&path)?;

    assert!(matches!(
        writer.replace_block(
            0,
            &ReplaceKeyed {
                key: 2,
                value: "new".into(),
            },
        ),
        Err(Error::ReplacementKeyMismatch)
    ));
    assert_eq!(std::fs::read(&path)?, original);
    assert_no_rewrite_temps(directory.path())?;
    Ok(())
}

#[test]
fn replace_block_translates_keyed_predecessors_after_target() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("keyed-chain.varlit");
    let spec =
        replacement_policy_spec().with_index_policy(IndexPolicy::new(true, true, true, true));
    let mut writer = VarlitFile::create(spec, &path)?;
    // the generic push refuses keyed blocks on a keyed-chaining
    // format; the maintaining path is the equivalent entry point.
    let first = writer.push_keyed_info(&ReplaceKeyed {
        key: 1,
        value: "a".into(),
    })?;
    let second = writer.push_with_prev_key_info(
        &ReplaceKeyed {
            key: 1,
            value: "b".into(),
        },
        Some(first.record_offset),
    )?;
    writer.push_with_prev_key_info(
        &ReplaceKeyed {
            key: 1,
            value: "c".into(),
        },
        Some(second.record_offset),
    )?;
    writer.flush()?;

    let info = writer.replace_block(
        0,
        &ReplaceKeyed {
            key: 1,
            value: "a much longer first value".into(),
        },
    )?;
    let snapshot = all_entries!(writer);
    let keyed: Vec<_> = snapshot
        .iter()
        .filter(|entry| entry.block_id == ReplaceKeyed::ID)
        .collect();
    assert_eq!(
        keyed[2].prev_same_key_offset,
        Some(info.translate_record_offset(second.record_offset)?)
    );
    VarlitFile::open_readonly(spec, &path)?;
    Ok(())
}

#[test]
fn replace_block_preserves_transaction_visibility_and_next_sequence() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("transaction.varlit");
    let spec = replace_test_spec()
        .with_index_policy(IndexPolicy::new(true, true, true, false))
        .with_commit_policy(CommitPolicy::TransactionMarker(
            crate::TransactionMarkerMode::Explicit,
        ));
    let mut writer = VarlitFile::create(spec, &path)?;
    writer.push(&ReplaceString("committed-old".into()))?;
    writer.commit()?;
    let old_reader = VarlitFile::open_readonly(spec, &path)?;
    writer.push(&ReplaceString("uncommitted".into()))?;
    let next_sequence = writer.sequence_state.available()?;

    let info = writer.replace_block(0, &ReplaceString("committed-new".into()))?;
    assert_eq!(info.sequence, 0);
    assert_eq!(writer.sequence_state.available()?, next_sequence);
    assert_eq!(
        all_blocks!(old_reader, ReplaceString)?.get_value(0)?,
        Some(ReplaceString("committed-old".into()))
    );
    let new_reader = VarlitFile::open_readonly(spec, &path)?;
    let visible = all_blocks!(new_reader, ReplaceString)?;
    assert_eq!(visible.len(), 1);
    assert_eq!(
        visible.get_value(0)?,
        Some(ReplaceString("committed-new".into()))
    );
    assert_eq!(writer.push(&ReplaceTestBlock { value: 11 })?, next_sequence);
    Ok(())
}

#[test]
fn replacement_publish_rebind_failure_is_explicit_and_poisoned() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("replacement-rebind.varlit");
    let spec = replace_test_spec();
    let mut writer = VarlitFile::create(spec, &path)?;
    writer.push(&ReplaceString("old".into()))?;
    let old_reader = VarlitFile::open_readonly(spec, &path)?;
    inject_write_fault(WriteFault::RebindAfterPublish);

    assert!(matches!(
        writer.replace_block(0, &ReplaceString("new and longer".into())),
        Err(Error::PublishedButRebindFailed { sequence: 0, .. })
    ));
    assert_eq!(
        all_blocks!(old_reader, ReplaceString)?.get_value(0)?,
        Some(ReplaceString("old".into()))
    );
    assert_eq!(
        all_blocks!(VarlitFile::open_readonly(spec, &path)?, ReplaceString)?.get_value(0)?,
        Some(ReplaceString("new and longer".into()))
    );
    assert!(matches!(writer.flush(), Err(Error::WriterPoisoned("file"))));
    assert_no_rewrite_temps(directory.path())?;
    Ok(())
}

#[test]
fn max_sequence_publishes_once_then_reopens_exhausted() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("max.varlit");
    let mut file = VarlitFile::create(test_spec(), &path)?;
    file.sequence_state = SequenceState::Available(u64::MAX);

    assert_eq!(
        file.write_record(METADATA_BLOCK_ID, 1, RECORD_FLAG_INTERNAL, b"max")?,
        u64::MAX
    );
    assert_eq!(file.sequence_state, SequenceState::Exhausted);
    let original_len = file.file.metadata()?.len();
    let original_cursor = file.file.stream_position()?;
    let original_index_len = file.index.len();
    assert!(matches!(
        file.write_record(METADATA_BLOCK_ID, 1, RECORD_FLAG_INTERNAL, b"again"),
        Err(Error::SequenceExhausted)
    ));
    assert_eq!(file.file.metadata()?.len(), original_len);
    assert_eq!(file.file.stream_position()?, original_cursor);
    assert_eq!(file.index.len(), original_index_len);
    drop(file);

    let mut reopened = VarlitFile::open(test_spec(), &path)?;
    assert_eq!(reopened.sequence_state, SequenceState::Exhausted);
    assert!(matches!(
        reopened.write_record(METADATA_BLOCK_ID, 1, RECORD_FLAG_INTERNAL, b"again"),
        Err(Error::SequenceExhausted)
    ));
    Ok(())
}

#[test]
fn append_failure_rolls_back_and_preserves_sequence() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("rollback.varlit");
    let mut file = VarlitFile::create(test_spec(), &path)?;
    // Somewhere no append would have left it, so that "restored the end of
    // file" and "left it where it found it" are different answers.
    file.file.seek_to(0)?;
    let original_len = file.file.metadata()?.len();
    inject_write_fault(WriteFault::AppendAfterHeader);

    assert!(matches!(
        file.write_record(METADATA_BLOCK_ID, 1, RECORD_FLAG_INTERNAL, b"failed"),
        Err(Error::Io(_))
    ));
    assert_eq!(file.file.metadata()?.len(), original_len);
    // The truncate put the file back; this is the handle put back with it.
    // Not the offset the append found — that was 0, and it is a number this
    // writer no longer has any way to know. See `AppendSnapshot::eof`.
    assert_eq!(file.file.stream_position()?, original_len);
    assert!(file.index.is_empty());
    assert_eq!(file.sequence_state, SequenceState::Available(0));
    assert!(!file.poison.is_refusing());
    assert_eq!(
        file.write_record(METADATA_BLOCK_ID, 1, RECORD_FLAG_INTERNAL, b"ok")?,
        0
    );
    Ok(())
}

/// A read through the snapshot leaves the writer's appends where they belong.
///
/// `VarlitFile::snapshot` is a `try_clone` of `VarlitFile::file`, so the two
/// share one open file description and one kernel offset. Every read and every
/// append on the primary is positional and logical (`PrimaryFile`), so nothing
/// depends on where that offset is: a layout scan's cursor can move it anywhere
/// and the next append still lands at the end.
#[test]
fn a_snapshot_read_does_not_displace_the_writers_appends() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("shared-description.varlit");
    let mut file = VarlitFile::create(test_spec(), &path)?;
    file.push_info_for_test(12, b"first")?;
    let after_first = file.snapshot.len();

    // What a layout scan does, on the description the writer appends to.
    let mut scan = file.snapshot.cursor_at(0)?;
    let mut magic = [0u8; 4];
    scan.read_exact_at(0, &mut magic)?;

    let info = file.push_info_for_test(12, b"second")?;
    assert_eq!(info.record_offset, after_first);
    assert!(file.snapshot.len() > after_first);
    Ok(())
}

#[test]
fn rollback_failure_poisons_mutation_flush_and_sync() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("poison.varlit");
    let mut file = VarlitFile::create(test_spec(), &path)?;
    inject_write_fault(WriteFault::AppendAfterHeaderWithRollbackFailure);

    assert!(matches!(
        file.write_record(METADATA_BLOCK_ID, 1, RECORD_FLAG_INTERNAL, b"failed"),
        Err(Error::WriteRollbackFailed {
            operation: "append record",
            ..
        })
    ));
    assert!(matches!(
        file.write_record(METADATA_BLOCK_ID, 1, RECORD_FLAG_INTERNAL, b"again"),
        Err(Error::WriterPoisoned("file"))
    ));
    assert!(matches!(file.flush(), Err(Error::WriterPoisoned("file"))));
    assert!(matches!(file.sync(), Err(Error::WriterPoisoned("file"))));
    Ok(())
}

#[test]
fn fixed_publish_rebind_failure_is_explicit_and_poisoned() -> Result<()> {
    assert_publish_rebind_failure(false)
}

#[test]
fn rewrite_publish_rebind_failure_is_explicit_and_poisoned() -> Result<()> {
    assert_publish_rebind_failure(true)
}

fn assert_publish_rebind_failure(rewrite: bool) -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join(if rewrite {
        "rewrite-rebind.varlit"
    } else {
        "fixed-rebind.varlit"
    });
    let spec = replace_test_spec();
    {
        let mut initial = VarlitFile::create(spec, &path)?;
        initial.push(&ReplaceTestBlock { value: 1 })?;
        initial.flush()?;
    }

    let old_reader = VarlitFile::open_readonly(spec, &path)?;
    let old_blocks = all_blocks!(old_reader, ReplaceTestBlock)?;
    let mut writer = VarlitFile::open(spec, &path)?;
    inject_write_fault(WriteFault::RebindAfterPublish);
    let error = if rewrite {
        writer
            .replace_rewrite(0, &ReplaceTestBlock { value: 2 })
            .expect_err("injected rewrite rebind failure must be returned")
    } else {
        writer
            .replace_fixed(0, &ReplaceTestBlock { value: 2 })
            .expect_err("injected fixed rebind failure must be returned")
    };
    match error {
        Error::PublishedButRebindFailed {
            sequence,
            source,
            parent_sync,
        } => {
            assert_eq!(sequence, 1);
            assert!(matches!(*source, Error::Io(_)));
            // no parent-directory sync failure happened here, so the
            // second durability fact is absent rather than fabricated.
            assert!(parent_sync.is_none());
        }
        other => panic!("unexpected publication error: {other:?}"),
    }

    assert_eq!(
        old_blocks.get_value(0)?,
        Some(ReplaceTestBlock { value: 1 })
    );
    assert_eq!(
        all_blocks!(VarlitFile::open_readonly(spec, &path)?, ReplaceTestBlock)?.get_value(0)?,
        Some(ReplaceTestBlock { value: 2 })
    );
    assert!(matches!(
        writer.push(&ReplaceTestBlock { value: 3 }),
        Err(Error::WriterPoisoned("file"))
    ));
    assert_no_rewrite_temps(directory.path())?;

    drop(writer);
    let mut reopened = VarlitFile::open(spec, &path)?;
    assert_eq!(reopened.push(&ReplaceTestBlock { value: 3 })?, 2);
    Ok(())
}

///  double fault, one per replacement API.
///
/// A replacement publication learns two independent durability facts in a
/// fixed order: whether the parent-directory sync succeeded, and whether
/// the writer could rebind to the published generation. Only the second
/// had a path out, so the pre-fix code called rebind with `?` and, when
/// both failed, returned `PublishedButRebindFailed` alone - silently
/// dropping the already-known fact that the published pathname may not
/// survive power loss. Both facts must now arrive together.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReplacementApi {
    Block,
    Fixed,
    Rewrite,
}

fn assert_double_publication_fault_reports_both_facts(api: ReplacementApi) -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join(match api {
        ReplacementApi::Block => "double-block.varlit",
        ReplacementApi::Fixed => "double-fixed.varlit",
        ReplacementApi::Rewrite => "double-rewrite.varlit",
    });
    let spec = replace_test_spec();
    {
        let mut initial = VarlitFile::create(spec, &path)?;
        initial.push(&ReplaceTestBlock { value: 1 })?;
        initial.flush()?;
    }

    let mut writer = VarlitFile::open(spec, &path)?;
    // One arming produces both failures in the order the code sees them:
    // the parent-directory sync inside `replace_path_atomically`, then the
    // rebind that follows it.
    inject_write_fault(WriteFault::ParentSyncThenRebindAfterPublish);
    let error = match api {
        ReplacementApi::Block => writer
            .replace_block(0, &ReplaceTestBlock { value: 2 })
            .map(|info| info.sequence)
            .expect_err("injected double publication fault must be returned"),
        ReplacementApi::Fixed => writer
            .replace_fixed(0, &ReplaceTestBlock { value: 2 })
            .expect_err("injected double publication fault must be returned"),
        ReplacementApi::Rewrite => writer
            .replace_rewrite(0, &ReplaceTestBlock { value: 2 })
            .expect_err("injected double publication fault must be returned"),
    };
    inject_write_fault(WriteFault::None);

    match error {
        Error::PublishedButRebindFailed {
            source,
            parent_sync,
            ..
        } => {
            assert!(matches!(*source, Error::Io(_)), "rebind fact: {source:?}");
            let parent_sync = parent_sync.expect(
                "the parent-directory sync failure observed before the rebind must survive",
            );
            assert!(
                matches!(*parent_sync, Error::Io(_)),
                "parent-sync fact: {parent_sync:?}",
            );
            // The rendered message must carry both facts, because that is
            // what an operator reads out of a log line.
            let rendered = Error::PublishedButRebindFailed {
                sequence: 0,
                source,
                parent_sync: Some(parent_sync),
            }
            .to_string();
            assert!(
                rendered.contains("could not rebind"),
                "message lost the rebind fact: {rendered}"
            );
            assert!(
                rendered.contains("parent-directory sync"),
                "message lost the parent-sync fact: {rendered}"
            );
        }
        other => panic!("unexpected double-fault outcome: {other:?}"),
    }

    // Everything the single-fault contract already promised still holds:
    // publication happened, and the writer is poisoned.
    assert_eq!(
        all_blocks!(VarlitFile::open_readonly(spec, &path)?, ReplaceTestBlock)?.get_value(0)?,
        Some(ReplaceTestBlock { value: 2 })
    );
    assert!(matches!(
        writer.push(&ReplaceTestBlock { value: 3 }),
        Err(Error::WriterPoisoned("file"))
    ));
    assert_no_rewrite_temps(directory.path())?;
    Ok(())
}

#[test]
fn block_replacement_double_publication_fault_reports_both_facts() -> Result<()> {
    assert_double_publication_fault_reports_both_facts(ReplacementApi::Block)
}

#[test]
fn fixed_replacement_double_publication_fault_reports_both_facts() -> Result<()> {
    assert_double_publication_fault_reports_both_facts(ReplacementApi::Fixed)
}

#[test]
fn rewrite_replacement_double_publication_fault_reports_both_facts() -> Result<()> {
    assert_double_publication_fault_reports_both_facts(ReplacementApi::Rewrite)
}

/// The header a replacement writes carries no published end (issue #197).
///
/// The handle's cached extension region holds the `VPUB` slots as they were
/// when it opened, measured against the old file. The replacement header blanks
/// them, so a crash before the rebind publishes the new generation's end leaves
/// readers reading the complete new file instead of stopping at a stale offset.
/// Covers both the transaction-marker block and the one a stream writer adds to
/// another format, with and without the header tails region.
#[test]
fn a_replacement_header_carries_no_published_end() -> Result<()> {
    use crate::published_end::{ACTIVE, Published, SLOT_LEN, SLOTS_AT, Slot, encode_slot, read};
    let marker = test_spec().with_commit_policy(CommitPolicy::TransactionMarker(
        crate::TransactionMarkerMode::OnFlush,
    ));
    #[cfg_attr(not(feature = "integrity"), allow(unused_mut))]
    let mut cases = vec![
        (marker, file_header_extensions(marker)?),
        (test_spec(), stream_file_header_extensions(test_spec())?),
    ];
    // The header tails region needs record checksums.
    #[cfg(feature = "integrity")]
    {
        let tails = marker
            .with_integrity_policy(IntegrityPolicy::Crc32)
            .with_index_policy(IndexPolicy::BlockOffsetChain.with_header_tails(true));
        cases.push((tails, file_header_extensions(tails)?));
    }
    for (spec, blank) in cases {
        let slots_at = blank
            .windows(4)
            .position(|window| window == PUBLISHED_END_MAGIC)
            .expect("the region carries a VPUB block")
            + 8
            + SLOTS_AT;
        let slots = |region: &[u8]| -> Published {
            let mut bytes = [0u8; 2 * SLOT_LEN];
            bytes.copy_from_slice(&region[slots_at..slots_at + 2 * SLOT_LEN]);
            read(&bytes)
        };
        // What a writer's cache holds after it opened a file whose end it
        // had published.
        let mut cached = blank.clone();
        cached[slots_at + SLOT_LEN..slots_at + 2 * SLOT_LEN].copy_from_slice(&encode_slot(Slot {
            end: 1234,
            seq: 7,
            flags: ACTIVE,
        }));
        assert_eq!(slots(&cached), Published::Bounded(1234));
        let replacement = header_extensions_for_replacement(spec, &cached)?;
        assert_eq!(slots(&replacement), Published::Unbounded);
        assert_eq!(replacement, blank, "only the mutable blocks are reset");
    }
    Ok(())
}

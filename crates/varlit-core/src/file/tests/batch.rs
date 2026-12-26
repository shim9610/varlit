// Batch pushes: what a failed chunk write leaves behind, and the directory
// rows of a writer that keeps a directory.

fn batch_spec() -> FormatSpec {
    replacement_policy_spec().with_anchors(crate::AnchorPolicy::every(10, true))
}

fn batch_values(range: std::ops::Range<u64>) -> Vec<ReplaceTestBlock> {
    range.map(|value| ReplaceTestBlock { value }).collect()
}

/// The bytes of a file holding `values`, pushed one by one.
fn single_push_bytes(values: &[ReplaceTestBlock]) -> Result<Vec<u8>> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("reference.varlit");
    let mut file = VarlitFile::create(batch_spec(), &path)?;
    for value in values {
        file.push_info(value)?;
    }
    drop(file);
    Ok(std::fs::read(&path)?)
}

/// One fixed record of the batch spec: header, eight bytes, footer.
const BATCH_RECORD_LEN: usize = 32 + 8 + 32;

#[test]
fn a_failed_first_chunk_leaves_the_writer_as_a_failed_single_push_does() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("batch-rollback.varlit");
    let mut file = VarlitFile::create(batch_spec(), &path)?;
    for value in batch_values(0..3) {
        file.push_info(&value)?;
    }
    let len_before = file.file.metadata()?.len();
    let snapshot_before = file.snapshot.len();
    let sequence_before = file.sequence_state;
    let tail_before = file.block_tails.tail(ReplaceTestBlock::ID);
    let index_before = file.index.len();

    let mut buffer = vec![0u8; 4 * BATCH_RECORD_LEN];
    inject_write_fault(WriteFault::AppendAfterHeader);
    let error = file
        .push_batch::<ReplaceTestBlock, _>(batch_values(3..13), &mut buffer)
        .expect_err("the first chunk write fails");
    assert!(matches!(error.source, Error::Io(_)), "{error}");
    assert_eq!(error.written.records, 0);
    assert_eq!(error.written.end_offset, snapshot_before);
    assert_eq!(error.written.write_calls, 0);

    assert_eq!(file.file.metadata()?.len(), len_before);
    assert_eq!(file.file.stream_position()?, len_before);
    assert_eq!(file.snapshot.len(), snapshot_before);
    assert_eq!(file.sequence_state, sequence_before);
    assert_eq!(file.block_tails.tail(ReplaceTestBlock::ID), tail_before);
    assert_eq!(file.index.len(), index_before);
    assert!(!file.poison.is_refusing());

    // The writer goes on, and the file is the file single pushes write.
    file.push_batch::<ReplaceTestBlock, _>(batch_values(3..13), &mut buffer)
        .map_err(Error::from)?;
    file.push_info(&ReplaceTestBlock { value: 13 })?;
    drop(file);
    assert_eq!(
        std::fs::read(&path)?,
        single_push_bytes(&batch_values(0..14))?
    );
    Ok(())
}

#[test]
fn a_failed_later_chunk_keeps_the_chunks_before_it() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("batch-later.varlit");
    let mut file = VarlitFile::create(batch_spec(), &path)?;
    // Chunks of four records; the fault is armed while the third chunk is
    // being staged, so it is the third write that fails.
    let mut buffer = vec![0u8; 4 * BATCH_RECORD_LEN];
    let values = batch_values(0..40).into_iter().inspect(|block| {
        if block.value == 9 {
            inject_write_fault(WriteFault::AppendAfterHeader);
        }
    });
    let error = file
        .push_batch::<ReplaceTestBlock, _>(values, &mut buffer)
        .expect_err("the third chunk write fails");
    assert!(matches!(error.source, Error::Io(_)), "{error}");
    assert_eq!(error.written.records, 8);
    assert_eq!(error.written.first_sequence, Some(0));
    assert_eq!(error.written.last_sequence, Some(7));
    assert_eq!(error.written.write_calls, 2);
    assert_eq!(error.written.end_offset, file.snapshot.len());

    assert_eq!(file.sequence_state, SequenceState::Available(8));
    assert_eq!(file.index.len(), 8);
    assert!(!file.poison.is_refusing());
    assert_eq!(
        file.file.metadata()?.len(),
        single_push_bytes(&batch_values(0..8))?.len() as u64
    );

    // Continue with the values that were not appended.
    file.push_batch::<ReplaceTestBlock, _>(batch_values(8..40), &mut buffer)
        .map_err(Error::from)?;
    drop(file);
    assert_eq!(
        std::fs::read(&path)?,
        single_push_bytes(&batch_values(0..40))?
    );
    Ok(())
}

#[test]
fn a_failed_chunk_rollback_poisons_the_writer() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("batch-poison.varlit");
    let mut file = VarlitFile::create(batch_spec(), &path)?;
    let mut buffer = vec![0u8; 1024];
    inject_write_fault(WriteFault::AppendAfterHeaderWithRollbackFailure);
    let error = file
        .push_batch::<ReplaceTestBlock, _>(batch_values(0..5), &mut buffer)
        .expect_err("the write and its rollback fail");
    assert!(matches!(
        error.source,
        Error::WriteRollbackFailed {
            operation: "append record",
            ..
        }
    ));
    assert_eq!(error.written.records, 0);
    let refused = file
        .push_batch::<ReplaceTestBlock, _>(batch_values(0..5), &mut buffer)
        .expect_err("a poisoned writer");
    assert!(matches!(refused.source, Error::WriterPoisoned("file")));
    assert!(matches!(
        file.push_info(&ReplaceTestBlock { value: 1 }),
        Err(Error::WriterPoisoned("file"))
    ));
    Ok(())
}

#[test]
fn a_lent_buffer_is_back_after_a_failed_chunk_write() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("batch-lent.varlit");
    let mut file = VarlitFile::create(batch_spec(), &path)?;
    let lent = Vec::with_capacity(4 * BATCH_RECORD_LEN);
    let (pointer, capacity) = (lent.as_ptr(), lent.capacity());
    assert!(file.lend_batch_buffer(lent).is_none());

    inject_write_fault(WriteFault::AppendAfterHeader);
    let error = file
        .push_iter::<ReplaceTestBlock, _>(batch_values(0..10), crate::BatchOptions::default())
        .expect_err("the first chunk write fails");
    assert!(matches!(error.source, Error::Io(_)), "{error}");
    let held = file.batch_buffer.as_ref().expect("the buffer is back");
    assert_eq!((held.as_ptr(), held.capacity()), (pointer, capacity));

    // And after a failure whose rollback fails too.
    inject_write_fault(WriteFault::AppendAfterHeaderWithRollbackFailure);
    assert!(
        file.push_iter::<ReplaceTestBlock, _>(batch_values(0..10), crate::BatchOptions::default())
            .is_err()
    );
    let back = file.take_batch_buffer().expect("the buffer is back");
    assert_eq!((back.as_ptr(), back.capacity()), (pointer, capacity));
    Ok(())
}

/// A writer that keeps a directory. No open gives a writer one today (every
/// writable open keeps a count instead), so this installs one by hand: the
/// append core serves a kept directory, and the batch has to serve it the
/// same way. A batch reserves a row per record before its write and installs
/// them after it; a buffer of rows too small for a whole chunk cuts the chunk
/// instead of refusing it.
#[test]
fn a_batch_fills_a_kept_directory() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("batch-kept.varlit");
    let spec = batch_spec()
        .with_read_limits(crate::ReadLimits::finite_all(u64::MAX).with_max_index_bytes(1024));
    let mut file = VarlitFile::create(spec, &path)?;
    let mut entries = Vec::new();
    for value in batch_values(0..4) {
        let info = file.push_info(&value)?;
        entries.push(fault_record_entry(
            &file.snapshot,
            spec,
            info.record_offset,
            true,
        )?);
    }
    file.index =
        ResidentIndex::adopt_generation(&entries, file.snapshot.clone(), spec, true, None)?;
    assert!(file.index.is_retained());

    let mut buffer = vec![0u8; 1 << 20];
    let info = file
        .push_batch::<ReplaceTestBlock, _>(batch_values(4..3004), &mut buffer)
        .map_err(Error::from)?;
    assert_eq!(info.records, 3000);
    // One megabyte holds every record, so only the directory cut the batch.
    assert!(
        info.write_calls > 1 && info.write_calls < 3000 / 8,
        "{} writes",
        info.write_calls
    );
    assert_eq!(file.index.len(), 3004);
    let kept = file.index.kept().expect("a kept directory");
    for ordinal in [0usize, 4, 5, 1000, 3003] {
        let entry = kept.entry_at(ordinal)?;
        assert_eq!(entry.sequence, ordinal as u64, "row {ordinal}");
        assert_eq!(entry.block_id, ReplaceTestBlock::ID);
    }
    Ok(())
}

/// The summary stored with an anchor inside a chunk is the one a single
/// push stores: what an open resumes from is the state before the record
/// that spans the anchor.
#[test]
fn anchors_inside_a_chunk_carry_the_single_push_summary() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("batch-anchors.varlit");
    let values = batch_values(0..500);
    let mut file = VarlitFile::create(batch_spec(), &path)?;
    // One chunk for all of it: dozens of anchors inside one write.
    let mut buffer = vec![0u8; 500 * BATCH_RECORD_LEN];
    let info = file
        .push_batch::<ReplaceTestBlock, _>(&values, &mut buffer)
        .map_err(Error::from)?;
    assert_eq!((info.records, info.write_calls), (500, 1));
    drop(file);
    assert_eq!(std::fs::read(&path)?, single_push_bytes(&values)?);
    Ok(())
}

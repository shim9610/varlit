// Lazy writer opens, non-resident blocks and rolled-back appends that must
// leave block tails alone.

// Included by `tests.rs`, whose module it shares.

/// The append path issues no `lseek` per record either.
///
/// `an_append_window_issues_no_metadata_syscall` pins the `fstat` half and
/// counts `metadata` only, so the `stream_position` the `AppendSnapshot`
/// took for its rollback cursor — an `lseek`, once per record — was
/// invisible to it. Nothing takes it now: the rollback restores
/// `AppendSnapshot::eof`, which the append already holds.
///
/// Measured at 1,000 records: **2,000 seeks before, 1,000 after.** The one
/// that remains is `append_record_at_end`'s own `seek(SeekFrom::End(0))`,
/// which is the check that refuses an append at any offset but the end and
/// is deliberately kept — removing it is the positional-write redesign, as
/// the comment there says. What went is the second one.
///
/// It first went by being *cached* rather than dropped, and this doc
/// carried the reason: the cursor and `eof` are not always the same number,
/// because a reopen's scan leaves the handle where it stopped reading
/// (measured 5493) while `eof` is the committed end (9143). That reason was
/// sound and the cache was not — the offset belongs to a file description
/// `VarlitFile::snapshot` shares and seeks (see `RecordFile`). What the
/// difference actually costs is one cold-path behaviour: a rollback of the
/// *first* append after an open now leaves the handle at the end of file
/// instead of at 5493. Nothing reads this handle sequentially — every
/// append seeks `SEEK_END`, every rewrite seeks its own offset, every read
/// is positional — so the restored offset is a tidiness property, and the
/// end of file is the tidier of the two.
#[cfg(feature = "__test-fault-injection")]
#[test]
fn an_append_window_issues_no_seek_per_record() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("append-seeks.varlit");
    let mut file = VarlitFile::create(test_spec(), &path)?;

    file.push_info_for_test(12, b"warm")?;
    let _ = VarlitFile::take_record_file_seeks();

    const RECORDS: u64 = 1_000;
    for _ in 0..RECORDS {
        file.push_info_for_test(12, b"row")?;
    }
    let seeks = VarlitFile::take_record_file_seeks();
    assert!(
        seeks <= RECORDS,
        "the append window issued {seeks} seeks for {RECORDS} records; the per-record \
         `stream_position` is back",
    );
    Ok(())
}

/// The writer half of the lazy open: no scan, and it can still append.
///
/// Every other writer open calls `load_index` with `ScanIntent::Writer`, so
/// it frames every record in the file — at any size. The framing count is
/// the assertion because it is the cost: `records_framed` counts what the
/// scan does and the digest route does not.
#[cfg(feature = "__test-fault-injection")]
#[test]
fn a_lazy_writer_open_frames_no_record_and_still_appends() -> Result<()> {
    let spec = digest_test_spec();
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("lazy-writer.varlit");
    let mut file = VarlitFile::create(spec, &path)?;
    for _ in 0..200 {
        file.push_info_for_test(12, b"row")?;
    }
    file.flush()?;
    drop(file);

    let before = VarlitFile::records_framed();
    let scanned = VarlitFile::open(spec, &path)?;
    let scan_frames = VarlitFile::records_framed() - before;
    drop(scanned);
    assert!(
        scan_frames >= 200,
        "the scanning writer open framed {scan_frames} records, so this case measures nothing",
    );

    let before = VarlitFile::records_framed();
    let (mut lazy, source) = VarlitFile::open_lazy_with_report(spec, &path)?;
    let lazy_frames = VarlitFile::records_framed() - before;
    assert_eq!(source, LazyOpenSource::Digest);
    assert_eq!(
        lazy_frames, 1,
        "the lazy writer open frames the digest record and nothing else",
    );

    // And it is a writer: the append path takes the sequence and the tail
    // the digest supplied, so the record lands where the scan says it does.
    let info = lazy.push_info_for_test(12, b"appended")?;
    lazy.flush()?;
    drop(lazy);

    let after = VarlitFile::open_readonly(spec, &path)?;
    assert_eq!(
        after.block_tail_offset(12),
        Some(info.record_offset),
        "the record appended through the lazy writer is not the block's newest",
    );
    // 200 records took 0..=199 and the digest took 200 — counting its own
    // sequence is what F1 fixed. A lazy writer seeded from a digest that
    // still reported 199 would hand out 200 a second time, which is the
    // reuse that fix was latent for until this open existed.
    assert_eq!(
        info.sequence, 201,
        "the lazy writer did not continue the digest's sequence"
    );
    Ok(())
}

/// The two index policies a lazy writer cannot serve are refused at open.
///
/// Both records serialize the resident index this handle does not keep, so
/// writing nothing would leave a file that opens slower than its spec says.
#[test]
fn a_lazy_writer_refuses_the_policies_it_cannot_serve() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("lazy-writer-policy.varlit");
    let base = digest_test_spec();
    VarlitFile::create(base, &path)?.flush()?;

    let checkpointing = base.with_index_policy(base.index_policy.with_checkpoint_on_flush(true));
    assert!(matches!(
        VarlitFile::open_lazy(checkpointing, &path),
        Err(Error::LazyWriterIndexPolicy {
            policy: "checkpoint_on_flush"
        })
    ));

    // `segment_on_flush` needs crc32, and the base spec here declares no
    // integrity — without this the spec is refused by `validate` before the
    // check under test is reached, which is how the first version of this
    // case passed for the wrong reason.
    let segmenting = base
        .with_integrity_policy(IntegrityPolicy::Crc32)
        .with_index_policy(base.index_policy.with_segment_on_flush(true));
    assert!(matches!(
        VarlitFile::open_lazy(segmenting, &path),
        Err(Error::LazyWriterIndexPolicy {
            policy: "segment_on_flush"
        })
    ));
    Ok(())
}

/// A file whose every block is non-resident gets a digest at all.
///
/// The guard was `self.index.is_empty()` — "nothing written yet", measured
/// on the resident index. Declare every block non-resident and that index
/// is empty forever, so the file never got a *first* digest however much
/// was appended to it. The irony is exact: a non-resident block gives up
/// the resident directory and reaches its records through the block offset
/// chain instead, and the head of that chain is what the digest carries.
/// The option was inert for the one file it exists to serve.
///
/// Asserted through `_with_report` rather than by counting bytes, because
/// the symptom is silent — the fallback scan returns exactly the right
/// answer, just after framing every record in the file.
#[test]
fn an_all_non_resident_file_still_gets_a_digest() -> Result<()> {
    const RESIDENCY: &[crate::BlockResidencyDescriptor] = &[crate::BlockResidencyDescriptor {
        block_id: 12,
        resident: false,
    }];
    let spec = digest_test_spec().with_block_residency(RESIDENCY);

    let directory = tempfile::tempdir()?;
    let path = directory.path().join("digest-all-non-resident.varlit");
    let mut file = VarlitFile::create(spec, &path)?;
    for _ in 0..4 {
        file.push_info_for_test(12, b"row")?;
    }
    file.flush()?;
    drop(file);

    let (lazy, source) = VarlitFile::open_readonly_lazy_with_report(spec, &path)?;
    assert_eq!(
        source,
        LazyOpenSource::Digest,
        "a file with no resident block never wrote a digest",
    );
    // And the digest is worth having here: the tail is the only way in.
    assert!(
        lazy.block_tail_offset(12).is_some(),
        "the digest carried no tail for the only block in the file",
    );
    Ok(())
}

/// A non-resident append still earns a fresh digest.
///
/// `needs_open_digest` answered "is the last thing in this file already a
/// digest" with `last_resident_block_id`, which a non-resident append does
/// not move. So after one digest, appending only non-resident records wrote
/// no further digest — and those records put the old digest out of last
/// place, which is the one thing that makes it unusable. Every
/// `open_readonly_lazy` from then on silently took the full scan.
///
/// Silent is the operative word: the answer stays correct, the cost does
/// not, and the tail table the digest carries exists precisely to reach
/// non-resident blocks. `_with_report` is what makes it assertable.
///
/// The fixture is deliberately *mixed* — one resident block, one not —
/// because an all-non-resident file exposes a second, separate gap this
/// case is not about: `needs_open_digest` also returns early on
/// `self.index.is_empty()`, and a file whose every block is non-resident
/// has an empty resident index, so it never gets a first digest at all.
/// That one is recorded, not fixed here.
#[test]
fn a_non_resident_append_still_earns_a_new_digest() -> Result<()> {
    const BLOCKS: &[BlockDescriptor] = &[
        BlockDescriptor {
            id: 12,
            name: "line",
            version: 1,
            kind: BlockKind::Variable,
            fields: &[],
        },
        BlockDescriptor {
            id: 13,
            name: "mark",
            version: 1,
            kind: BlockKind::Variable,
            fields: &[],
        },
    ];
    const RESIDENCY: &[crate::BlockResidencyDescriptor] = &[crate::BlockResidencyDescriptor {
        block_id: 12,
        resident: false,
    }];
    let spec = FormatSpec::new(
        b"VSDGN",
        1,
        Endian::Little,
        0,
        IndexPolicy::BlockOffsetChain,
        IntegrityPolicy::None,
        RecoveryPolicy::Strict,
        ManifestPolicy::None,
        BLOCKS,
    )
    .with_read_limits(crate::ReadLimits::finite_all(u64::MAX))
    .with_block_residency(RESIDENCY);
    let spec = spec.with_index_policy(spec.index_policy.with_open_digest_on_flush(true));

    let directory = tempfile::tempdir()?;
    let path = directory.path().join("digest-non-resident.varlit");
    let mut file = VarlitFile::create(spec, &path)?;
    // A resident record first, so there is a digest for the non-resident
    // appends to leave behind.
    file.push_info_for_test(13, b"resident")?;
    file.flush()?;

    for _ in 0..3 {
        file.push_info_for_test(12, b"more")?;
    }
    file.flush()?;
    drop(file);

    let (_lazy, source) = VarlitFile::open_readonly_lazy_with_report(spec, &path)?;
    assert_eq!(
        source,
        LazyOpenSource::Digest,
        "the second flush wrote no digest, so the lazy open fell back to the scan",
    );
    Ok(())
}

fn residency_test_spec() -> FormatSpec {
    const BLOCKS: &[BlockDescriptor] = &[BlockDescriptor {
        id: 12,
        name: "line",
        version: 1,
        kind: BlockKind::Variable,
        fields: &[],
    }];
    const RESIDENCY: &[crate::BlockResidencyDescriptor] = &[crate::BlockResidencyDescriptor {
        block_id: 12,
        resident: false,
    }];
    FormatSpec::new(
        b"VSRES",
        1,
        Endian::Little,
        0,
        IndexPolicy::BlockOffsetChain,
        IntegrityPolicy::None,
        RecoveryPolicy::Strict,
        ManifestPolicy::None,
        BLOCKS,
    )
    .with_block_residency(RESIDENCY)
    .with_read_limits(crate::ReadLimits::finite_all(u64::MAX))
}

// §5.4. A rolled-back append of a non-resident record must leave nothing
// behind: the file length, the sequence and - the part residency makes
// load-bearing - the block tail, which is the only way back to that block's
// records.
//
// This does *not* exercise `BlockTails::restore`. Both rollback points sit
// above `block_tails.note_appended`, so a rollback always finds the tail
// where it started; the restore is unreachable and is kept for the ordering
// rather than for today. Reverting it to the old rebuild-from-index, or
// deleting it outright, leaves this test green, and that is recorded rather
// than papered over.
#[test]
fn a_rolled_back_non_resident_append_leaves_the_tail_alone() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("residency-rollback.varlit");
    let mut file = VarlitFile::create(residency_test_spec(), &path)?;

    file.write_record(12, 1, 0, b"first")?;
    let tail_before = file.block_tails.tail(12);
    assert!(
        tail_before.is_some(),
        "the tail is published for a non-resident block"
    );
    assert!(file.index.is_empty(), "and nothing is resident");
    let len_before = file.file.metadata()?.len();
    let sequence_before = file.sequence_state;

    inject_write_fault(WriteFault::AppendAfterHeader);
    assert!(matches!(
        file.write_record(12, 1, 0, b"rolled back"),
        Err(Error::Io(_))
    ));

    assert_eq!(
        file.block_tails.tail(12),
        tail_before,
        "the rolled-back record must not stay reachable through the tail",
    );
    assert_eq!(file.file.metadata()?.len(), len_before);
    assert_eq!(file.sequence_state, sequence_before);
    assert!(!file.poison.is_refusing());

    // The next append chains onto the surviving record, not the ghost.
    let info = file.push_info_for_test(12, b"second")?;
    assert_eq!(info.prev_same_block_offset, tail_before);
    Ok(())
}

// The first append of a block publishes no tail if it rolls back, so the
// next surviving record is still the head of the chain.
#[test]
fn a_rolled_back_first_append_leaves_no_tail() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("residency-first.varlit");
    let mut file = VarlitFile::create(residency_test_spec(), &path)?;
    assert_eq!(file.block_tails.tail(12), None);

    inject_write_fault(WriteFault::AppendAfterHeader);
    assert!(matches!(
        file.write_record(12, 1, 0, b"x"),
        Err(Error::Io(_))
    ));
    assert_eq!(
        file.block_tails.tail(12),
        None,
        "a rollback of the first append must leave no tail behind",
    );

    let info = file.push_info_for_test(12, b"real")?;
    assert_eq!(
        info.prev_same_block_offset, None,
        "the first surviving record names no predecessor",
    );
    Ok(())
}

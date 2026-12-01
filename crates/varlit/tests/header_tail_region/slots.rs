// Slot writes and decoding: one write per commit point, every field the decoder
// checks, overflow, lazily resumed writers and in-place replacement.

// Included by `header_tail_region.rs`, whose module it shares.

/// The region costs one write per commit point and nothing per record.
///
/// The append hot path is the thing this option must not touch. The write is a
/// positional overwrite of a fixed extent inside the header (which precedes
/// every anchor), so it moves no shared offset; the cost question is what is
/// left: the write must happen per *commit point*, never per record.
///
/// `take_header_region_writes` counts exactly the region writes `RecordFile`
/// performs, so the assertion is a difference between two runs that differ only
/// in record count — a per-record cost would show up as the difference, and a
/// constant one cancels.
#[cfg(feature = "__test-fault-injection")]
#[test]
fn the_region_write_is_one_write_per_commit_point() -> varlit::Result<()> {
    fn writes(
        path: &std::path::Path,
        spec: FormatSpec,
        records: u32,
        flushes: u32,
    ) -> varlit::Result<u64> {
        let mut writer = spec.create(path)?;
        let _ = varlit::VarlitFile::take_header_region_writes();
        for value in 0..records {
            writer.push(&Sample { value })?;
            if flushes > 0 && (value + 1) % (records / flushes) == 0 {
                writer.flush()?;
            }
        }
        writer.flush()?;
        drop(writer);
        Ok(varlit::VarlitFile::take_header_region_writes())
    }

    let directory = tempfile::tempdir()?;
    // Same number of commit points, ten times the records.
    let small_on = writes(&directory.path().join("s-on.varlit"), on_spec(), 100, 5)?;
    let large_on = writes(&directory.path().join("l-on.varlit"), on_spec(), 1_000, 5)?;
    let small_off = writes(&directory.path().join("s-off.varlit"), off_spec(), 100, 5)?;
    let large_off = writes(&directory.path().join("l-off.varlit"), off_spec(), 1_000, 5)?;

    // What the option adds, at each size. If the region write had migrated onto
    // the append path these two would differ by the record count.
    let added_small = small_on - small_off;
    let added_large = large_on - large_off;
    assert_eq!(
        added_small, added_large,
        "the region added {added_small} writes at 100 records and {added_large} at \
         1,000; it is being written per record",
    );
    // Six commit points — five flushes plus the trailing one — and one region
    // write each. Pinned, so a second write per commit point has to say so
    // here. (The write is positional now, so it is counted directly rather
    // than by the seek it used to need.)
    assert_eq!(added_small, 6, "one region write per commit point");
    Ok(())
}

/// Every field the slot decoder checks, checked.
///
/// `decode_header_tails_slots` refuses a slot on five grounds beyond its
/// checksum, and each one exists because a slot that got past it would be used
/// as a table. They had no test: the checksum is what a *torn* write breaks,
/// and the tests above break it, so every one of these branches was reachable
/// only by a byte-patch nothing was making. Each mutation here recomputes the
/// checksum, so the slot is well-formed in the one way the earlier tests
/// exercise and malformed only in the field named.
///
/// The mutation is applied to **every** warm slot, for the reason
/// `rewrite_warm_slots` documents: an idle commit leaves two slots naming the
/// same marker and either one alone would answer.
#[test]
fn each_field_the_slot_decoder_checks_takes_the_table_out_of_use() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("fields.varlit");
    write_samples(on_spec(), &path, 100)?;

    let scanned = varlit::VarlitFile::open_readonly(on_spec(), &path)?;
    let expected = scanned.block_tail_offset(Sample::ID);
    drop(scanned);

    let clean = std::fs::read(&path)?;
    let at = find_region(&clean).expect("the region is in the header");
    let capacity = (declared_blocks() + RESERVED_ENTRIES) as u32;

    // Each case names the field and what a reader would do with the slot if the
    // check were not there.
    /// One case: the field's name, and what makes the slot lie about it.
    type Case = (&'static str, Box<dyn Fn(&mut [u8])>);
    let cases: Vec<Case> = vec![
        (
            // A future version may lay the slot out differently; reading it
            // with this version's offsets would frame the wrong numbers.
            "version",
            Box::new(|body: &mut [u8]| body[0..2].copy_from_slice(&2u16.to_le_bytes())),
        ),
        (
            // An unknown flag is a claim this build cannot honour. `OVERFLOW`
            // is the one flag defined, and bit 1 is not it.
            "an unknown flag",
            Box::new(|body: &mut [u8]| body[2..4].copy_from_slice(&2u16.to_le_bytes())),
        ),
        (
            // The declared capacity has to be the geometry the region actually
            // has, or the entry stride is wrong and every offset is garbage.
            "capacity",
            Box::new(move |body: &mut [u8]| {
                body[4..8].copy_from_slice(&(capacity + 1).to_le_bytes())
            }),
        ),
        (
            // A count past the capacity walks the reader off the end of the
            // slot and into the next one.
            "count past capacity",
            Box::new(move |body: &mut [u8]| {
                body[8..12].copy_from_slice(&(capacity + 1).to_le_bytes())
            }),
        ),
        (
            // `BlockTails` binary-searches, so an unsorted table answers wrong
            // rather than slowly — the failure that does not announce itself.
            "block ids out of order",
            Box::new(|body: &mut [u8]| {
                let first = SLOT_HEADER_LEN;
                let second = SLOT_HEADER_LEN + ENTRY_LEN;
                let (head, tail) = body.split_at_mut(second);
                head[first..first + ENTRY_LEN].swap_with_slice(&mut tail[..ENTRY_LEN]);
            }),
        ),
    ];

    for (name, mutate) in cases {
        let mut bytes = clean.clone();
        rewrite_warm_slots(&mut bytes, at, |body| mutate(body));
        let one = directory
            .path()
            .join(format!("{}.varlit", name.replace(' ', "-")));
        std::fs::write(&one, &bytes)?;
        let (file, source) =
            varlit::VarlitFile::open_readonly_lazy_or_scan_with_report(on_spec(), &one)?;
        assert_eq!(
            source,
            varlit::LazyOpenSource::FullScan,
            "a slot with a bad {name} must not be adopted",
        );
        assert_eq!(
            file.block_tail_offset(Sample::ID),
            expected,
            "and the fallback answers what the file holds ({name})",
        );
    }
    Ok(())
}

/// A slot that says "I overflowed" is not read as "no block has a tail".
///
/// The overflow flag is the writer's escape hatch for a format with more block
/// ids than the region has entries: rather than publish a partial table, it
/// publishes `flags = OVERFLOW, count = 0`. The decoder keeps such a slot —
/// its generation is what the next write has to advance past — so the refusal
/// has to happen in the corroboration, and it is the same refusal a cold slot
/// gets. Adopting one would assert that every block's chain is empty, which is
/// the worst possible answer: a writer would then start a fresh chain and
/// orphan every record already in the file.
#[test]
fn an_overflow_slot_is_not_adopted() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("overflow.varlit");
    write_samples(on_spec(), &path, 100)?;

    let scanned = varlit::VarlitFile::open_readonly(on_spec(), &path)?;
    let expected = scanned.block_tail_offset(Sample::ID);
    drop(scanned);

    let mut bytes = std::fs::read(&path)?;
    let at = find_region(&bytes).expect("the region is in the header");
    rewrite_warm_slots(&mut bytes, at, |body| {
        body[2..4].copy_from_slice(&1u16.to_le_bytes());
        body[8..12].copy_from_slice(&0u32.to_le_bytes());
    });
    let overflowed = directory.path().join("overflowed.varlit");
    std::fs::write(&overflowed, &bytes)?;

    let (file, source) =
        varlit::VarlitFile::open_readonly_lazy_or_scan_with_report(on_spec(), &overflowed)?;
    assert_eq!(source, varlit::LazyOpenSource::FullScan);
    assert_eq!(file.block_tail_offset(Sample::ID), expected);
    Ok(())
}

/// A writer resumed through the header continues the sequence.
///
/// The region answers three facts and this is the one the tail offsets do not
/// cover. `corroborate_header_tails` builds its `sequence_high_water` from the
/// commit marker it framed and the records the forward walk stepped through —
/// not from the table, which carries no sequence at all. If that were wrong,
/// the resumed writer would issue a sequence a record in the file already has,
/// and nothing on the append path would notice.
#[test]
fn a_writer_resumed_from_the_header_continues_the_sequence() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("sequence.varlit");
    write_samples(on_spec(), &path, 100)?;

    let highest_before = {
        let scanned = varlit::VarlitFile::open_readonly(on_spec(), &path)?;
        // The commit marker is the last record a closed commit point wrote, so
        // it carries the highest sequence in the file.
        let mut buffer = Vec::new();
        let mut walk = scanned.record_map(&mut buffer)?;
        let mut highest = 0u64;
        while let Some(entry) = walk.advance()? {
            highest = highest.max(entry.sequence());
        }
        highest
    };

    let (mut writer, source) = varlit::VarlitFile::open_lazy_with_report(on_spec(), &path)?;
    assert_eq!(source, varlit::LazyOpenSource::HeaderTails);
    let appended = writer.push_info(&Sample { value: 1_000 })?;
    assert!(
        appended.sequence > highest_before,
        "the resumed writer issued sequence {} over a file whose highest was \
         {highest_before}",
        appended.sequence,
    );
    writer.flush()?;
    drop(writer);

    // And the file still reads as one strictly ascending sequence, which is the
    // property a repeat would break.
    let scanned = varlit::VarlitFile::open_readonly(on_spec(), &path)?;
    // Sequences start at zero, so the comparison has to be against "the one
    // before", not against a sentinel.
    let mut previous: Option<u64> = None;
    let mut records = 0usize;
    let mut buffer = Vec::new();
    let mut walk = scanned.record_map(&mut buffer)?;
    while let Some(entry) = walk.advance()? {
        if let Some(previous) = previous {
            assert!(
                entry.sequence() > previous,
                "sequence {} follows {previous}",
                entry.sequence(),
            );
        }
        previous = Some(entry.sequence());
        records += 1;
    }
    assert!(records > 100, "the walk saw {records} records");
    Ok(())
}

/// The region keeps being rewritten by a writer that never scanned the file.
///
/// A resume that adopted the table but then stopped maintaining it would work
/// once and degrade silently: the first reopen is fast, every reopen after it
/// falls back, and nothing says so. So this resumes lazily three times in a
/// row, each time appending and committing *twice*, and requires that the route
/// stays `HeaderTails` and the slot generation strictly advances.
///
/// Two commits per handle rather than one, and that is the load-bearing part.
/// A fresh open re-reads the header from disk, so the generation would keep
/// advancing across handles even if a handle never updated its own cached copy
/// of the region — the second commit on one handle is what catches that, and
/// measured by removing the write-back in `write_header_tails`, it is what
/// makes this test fail rather than pass.
#[test]
fn a_lazily_resumed_writer_keeps_warming_the_region() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("generations.varlit");
    write_samples(on_spec(), &path, 100)?;

    let slot_len =
        SLOT_HEADER_LEN + (declared_blocks() + RESERVED_ENTRIES) * ENTRY_LEN + SLOT_CRC_LEN;
    let newest_generation = |bytes: &[u8]| -> u64 {
        let at = find_region(bytes).expect("the region is in the header");
        (0..SLOTS)
            .map(|slot| slot_fields(bytes, at + BLOCK_FRAMING_LEN + slot * slot_len, slot_len))
            .filter(|fields| fields.checksum_matches && fields.count > 0)
            .map(|fields| fields.generation)
            .max()
            .unwrap_or(0)
    };

    let mut generation = newest_generation(&std::fs::read(&path)?);
    assert!(generation > 0, "the fixture must be warm to start with");

    for round in 0..3u32 {
        let (mut writer, source) = varlit::VarlitFile::open_lazy_with_report(on_spec(), &path)?;
        assert_eq!(
            source,
            varlit::LazyOpenSource::HeaderTails,
            "round {round} fell back, so the previous round stopped maintaining \
             the region",
        );
        // Twice on the *same* handle, which is the half a fresh open cannot
        // stand in for: the generation a write picks is one past the highest in
        // the region the handle has cached, so a handle that did not keep that
        // cache in step with the file would write the same generation twice and
        // the second commit would leave the region no newer than the first.
        for commit in 0..2u32 {
            writer.push(&Sample {
                value: 2_000 + round * 10 + commit,
            })?;
            writer.flush()?;
            let mid = newest_generation(&std::fs::read(&path)?);
            assert!(
                mid > generation,
                "round {round} commit {commit} left generation {mid} behind \
                 {generation}",
            );
            generation = mid;
        }
        drop(writer);
    }

    // And every record is still there, by the slow route that cannot be fooled.
    let scanned = varlit::VarlitFile::open_readonly(on_spec(), &path)?;
    let (lazy, source) = varlit::VarlitFile::open_readonly_lazy_with_report(on_spec(), &path)?;
    assert_eq!(source, varlit::LazyOpenSource::HeaderTails);
    assert_eq!(
        lazy.block_tail_offset(Sample::ID),
        scanned.block_tail_offset(Sample::ID),
    );
    Ok(())
}

/// An in-place fixed replacement retires the region, and must.
///
/// **This test asserted the opposite until 2026-08-16, and the reasoning it
/// carried was sound about the wrong fact.** It ran: `replace_block` resets the
/// region because it shifts every record offset by a uniform delta, while
/// `replace_fixed` patches one record of unchanged length, so nothing moves and
/// the table stays true. Every clause of that is still correct — and the table
/// still has to go, because the offsets were never the only thing it answers.
///
/// The region stores no high-water mark; `corroborate_header_tails` derives one
/// from the commit marker the slot names. That derivation holds only while a
/// record's sequence rises with its offset, and an in-place replacement is the
/// one operation that breaks it: it takes a *fresh* sequence and writes it
/// *before* the marker. Measured on this fixture's shape before the fix, the
/// replacement took sequence 65 while the marker still reported 64, a lazy
/// writer resumed at 65, and the next scan refused the file with
/// `InvalidCanonicalEncoding("duplicate native record sequence")` — the file
/// stopped opening.
///
/// So the capability is kept and the region is retired: the replacement still
/// happens, the next open scans once, and the next commit rewarms the region.
/// That is the whole cost, and the three assertions below are it.
///
/// Retired rather than refused — unlike the digest, which
/// `ensure_in_place_replacement_allowed` refuses outright — because a cold
/// region is a state this format already defines and every open already
/// handles, and a digest has no equivalent: it is a record, trusted or absent.
#[test]
fn an_in_place_replacement_retires_the_warm_region() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("in-place.varlit");
    write_samples(on_spec(), &path, 100)?;

    let slot_len =
        SLOT_HEADER_LEN + (declared_blocks() + RESERVED_ENTRIES) * ENTRY_LEN + SLOT_CRC_LEN;
    let warm = |bytes: &[u8]| -> Vec<u64> {
        let at = find_region(bytes).expect("the region is in the header");
        (0..SLOTS)
            .map(|slot| slot_fields(bytes, at + BLOCK_FRAMING_LEN + slot * slot_len, slot_len))
            .filter(|fields| fields.checksum_matches && fields.count > 0)
            .map(|fields| fields.commit_offset)
            .collect()
    };

    let before = warm(&std::fs::read(&path)?);
    assert!(!before.is_empty(), "the fixture must be warm to start with");
    let expected = {
        let scanned = varlit::VarlitFile::open_readonly(on_spec(), &path)?;
        scanned.block_tail_offset(Sample::ID)
    };

    let mut writer = varlit::VarlitWriter::open(on_spec(), &path)?;
    writer.replace_fixed(0, &Sample { value: 4_242 })?;
    drop(writer);

    assert!(
        warm(&std::fs::read(&path)?).is_empty(),
        "the replacement raised the file's true sequence maximum above the \
         marker the table names, so no slot may still claim to describe it",
    );

    // Retiring the table is not allowed to cost a fact: the open falls back to
    // the scan and answers exactly what it answered before.
    let (file, source) =
        varlit::VarlitFile::open_readonly_lazy_or_scan_with_report(on_spec(), &path)?;
    assert_eq!(source, varlit::LazyOpenSource::FullScan);
    assert_eq!(file.block_tail_offset(Sample::ID), expected);

    // The replacement really landed, so the test is about a file that changed.
    let scanned = varlit::VarlitFile::open_readonly(on_spec(), &path)?;
    let samples = crate::pages::all_blocks!(scanned, Sample)?;
    let mut sample = Sample::empty();
    assert!(samples.get(0, &mut sample)?, "a Sample");
    assert_eq!(sample.value, 4_242);

    // And the cost is one open: the next commit warms the region again, so the
    // retirement is a pause in the fast route rather than the end of it.
    let mut writer = varlit::VarlitWriter::open(on_spec(), &path)?;
    writer.push(&Sample { value: 7 })?;
    writer.flush()?;
    drop(writer);
    assert!(
        !warm(&std::fs::read(&path)?).is_empty(),
        "the next commit rewarms the region",
    );
    let (_, source) = varlit::VarlitFile::open_readonly_lazy_or_scan_with_report(on_spec(), &path)?;
    assert_eq!(source, varlit::LazyOpenSource::HeaderTails);
    Ok(())
}

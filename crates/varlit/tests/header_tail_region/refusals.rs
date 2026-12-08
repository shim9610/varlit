// Tables the open must refuse or skip: a byte past the commit point, an older
// marker, a commit_offset naming a data record, another block's tail and a torn
// slot.

// Included by `header_tail_region.rs`, whose module it shares.

/// The route exists and it is the one taken, and it does not buy speed by
/// being wrong.
#[test]
fn a_lazy_open_reads_its_tails_from_the_header() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("resume.varlit");
    write_samples(on_spec(), &path, 400)?;

    let (lazy, source) = varlit::VarlitFile::open_readonly_lazy_with_report(on_spec(), &path)?;
    assert_eq!(source, varlit::LazyOpenSource::HeaderTails);

    let scanned = varlit::VarlitFile::open_readonly(on_spec(), &path)?;
    for block in [Sample::ID, Note::ID] {
        assert_eq!(
            lazy.block_tail_offset(block),
            scanned.block_tail_offset(block),
            "block {block}'s tail must be the one the scan finds",
        );
        assert!(lazy.block_tail_offset(block).is_some());
    }
    Ok(())
}

/// One byte past the last commit point and the table is no longer adopted.
///
/// This is the check the whole design turns on. The table sits at a fixed
/// offset, so its position proves nothing about which state of the file it
/// describes; what proves it is walking forward from the commit marker the
/// table names and landing exactly on the end of the file. A byte past that end
/// means something happened after the commit the table describes, and the table
/// has to stop being believed.
#[test]
fn a_byte_past_the_commit_point_takes_the_table_out_of_use() -> varlit::Result<()> {
    use std::io::Write;

    let directory = tempfile::tempdir()?;
    let path = directory.path().join("appended.varlit");
    write_samples(on_spec(), &path, 200)?;

    let (before, source) =
        varlit::VarlitFile::open_readonly_lazy_or_scan_with_report(on_spec(), &path)?;
    assert_eq!(source, varlit::LazyOpenSource::HeaderTails);
    let expected = before.block_tail_offset(Sample::ID);
    drop(before);

    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)?
        .write_all(&[0u8])?;

    // A byte no writer published is not part of the file a reader sees, so
    // the table still describes all of it.
    let (unpublished, source) =
        varlit::VarlitFile::open_readonly_lazy_or_scan_with_report(on_spec(), &path)?;
    assert_eq!(source, varlit::LazyOpenSource::HeaderTails);
    drop(unpublished);

    // Published, as a writer's next publication would, it is past the commit
    // the table describes.
    published_end::publish_file_end(&path)?;
    let (after, source) =
        varlit::VarlitFile::open_readonly_lazy_or_scan_with_report(on_spec(), &path)?;
    assert_eq!(
        source,
        varlit::LazyOpenSource::FullScan,
        "the forward walk no longer reaches the end of the file",
    );
    // Falling back is not the same as being broken: the scan answers, and it
    // answers what the table would have.
    assert_eq!(after.block_tail_offset(Sample::ID), expected);
    Ok(())
}

/// A table naming an *older* commit marker is refused, and that marker is a
/// real one.
///
/// This is the case a signature check alone cannot catch. The offset the stale
/// table carries still points at a genuine commit marker with a valid checksum,
/// so "is there a commit marker here" passes. What fails is "and nothing was
/// committed after it". Without that second half the reader would resume at the
/// older boundary and the next append would write a `prev_same_block_offset`
/// that skips every record in between — a chain that is silently short, with
/// every link's checksum intact.
#[test]
fn a_table_naming_an_older_commit_marker_is_refused() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("stale.varlit");

    // Commit once, and keep the region exactly as that commit left it.
    let mut file = on_spec().create(&path)?;
    for value in 0..40 {
        file.push(&Sample { value })?;
    }
    file.flush()?;
    drop(file);
    let stale_region = {
        let bytes = std::fs::read(&path)?;
        let at = find_region(&bytes).expect("the region is in the header");
        bytes[at..at + expected_region_len()].to_vec()
    };

    // Commit again, several times, so the tails genuinely move.
    let mut file = varlit::VarlitWriter::open(on_spec(), &path)?;
    for value in 40..200 {
        file.push(&Sample { value })?;
        if value % 20 == 19 {
            file.flush()?;
        }
    }
    file.flush()?;
    drop(file);

    let current = varlit::VarlitFile::open_readonly(on_spec(), &path)?;
    let current_tail = current.block_tail_offset(Sample::ID).expect("a tail");
    drop(current);

    // Put the first commit's table back over the current file's region.
    let mut bytes = std::fs::read(&path)?;
    let at = find_region(&bytes).expect("the region is in the header");
    bytes[at..at + expected_region_len()].copy_from_slice(&stale_region);
    std::fs::write(&path, &bytes)?;

    // The premise: the offset it carries is a REAL commit marker, so a check
    // that only looked for a signature there would accept it.
    let slot_len =
        SLOT_HEADER_LEN + (declared_blocks() + RESERVED_ENTRIES) * ENTRY_LEN + SLOT_CRC_LEN;
    let stale = (0..SLOTS)
        .map(|slot| slot_fields(&bytes, at + BLOCK_FRAMING_LEN + slot * slot_len, slot_len))
        .filter(|fields| fields.checksum_matches && fields.count > 0)
        .max_by_key(|fields| fields.generation)
        .expect("the first commit left a warm slot");
    assert!(stale.commit_offset > 0);
    assert!(
        stale.commit_offset < current_tail,
        "the stale table names a marker from before the later commits",
    );

    let (file, source) =
        varlit::VarlitFile::open_readonly_lazy_or_scan_with_report(on_spec(), &path)?;
    assert_eq!(
        source,
        varlit::LazyOpenSource::FullScan,
        "a table naming an older commit marker must not be adopted",
    );
    assert_eq!(
        file.block_tail_offset(Sample::ID),
        Some(current_tail),
        "and the fallback answers with the file's real tail",
    );
    Ok(())
}

/// The two options answer the same question and are declared apart.
#[test]
fn the_region_and_the_open_digest_are_not_declared_together() {
    let spec =
        on_spec().with_index_policy(on_spec().index_policy().with_open_digest_on_flush(true));
    let error = spec.validate().expect_err("two answers, one question");
    assert!(
        matches!(
            error,
            varlit::Error::InvalidFormatSpec(
                "header_tails and open_digest_on_flush are two answers to the same question; declare one"
            )
        ),
        "{error:?}",
    );
}

/// Rewrites **every warm slot** in `bytes` through `mutate`, fixing checksums.
///
/// Every warm slot, not just the newest, and the reason is a real property of
/// the format rather than test convenience: a commit point that appends nothing
/// still closes, so two consecutive slots can name the *same* commit marker and
/// both corroborate. Mutating one leaves the other adoptable, and a test that
/// did so would pass while proving nothing. (That fallback is the one thing the
/// second slot actually buys.)
fn rewrite_warm_slots(bytes: &mut [u8], at: usize, mut mutate: impl FnMut(&mut [u8])) {
    let slot_len =
        SLOT_HEADER_LEN + (declared_blocks() + RESERVED_ENTRIES) * ENTRY_LEN + SLOT_CRC_LEN;
    let mut rewritten = 0;
    for slot in 0..SLOTS {
        let start = at + BLOCK_FRAMING_LEN + slot * slot_len;
        let fields = slot_fields(bytes, start, slot_len);
        if !fields.checksum_matches || fields.count == 0 {
            continue;
        }
        let body_end = start + slot_len - SLOT_CRC_LEN;
        mutate(&mut bytes[start..body_end]);
        // Recomputed so the mutation is not caught by the wrong check: these
        // tests are about what the *corroboration* rejects, and a slot that
        // fails its CRC never reaches it.
        let checksum = crc32(&bytes[start..body_end]).to_le_bytes();
        bytes[body_end..body_end + SLOT_CRC_LEN].copy_from_slice(&checksum);
        rewritten += 1;
    }
    assert!(rewritten > 0, "the file must carry a warm slot to rewrite");
}

/// `commit_offset` must name a *commit marker*, not merely a record that
/// happens to end where the file does.
///
/// The forward walk alone does not catch this. A file whose last record is an
/// uncommitted append ends exactly at that record, so a table pointing there
/// walks zero records and lands on the end of the file — the check that catches
/// a stale table passes. What would follow is a reader treating an uncommitted
/// record's end as the commit boundary.
#[test]
fn commit_offset_must_name_a_commit_marker() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("uncommitted.varlit");
    write_samples(on_spec(), &path, 100)?;

    // One append with no flush. `Drop` writes no commit marker, so the file now
    // ends with an uncommitted data record.
    let mut writer = varlit::VarlitWriter::open(on_spec(), &path)?;
    // `push_info`, not `push`: the offset has to come from the append itself.
    // A read-only scan reports the newest *committed* record of the block, so
    // it would name the record before the marker and the forward walk would
    // reject on the marker instead — which is the other check.
    let uncommitted = writer.push_info(&Sample { value: 4242 })?.record_offset;
    drop(writer);
    assert_eq!(
        uncommitted
            + crate::pages::all_entries!(varlit::VarlitFile::open_readonly(on_spec(), &path)?)
                .last()
                .map(|_| 0)
                .unwrap_or(0),
        uncommitted,
    );

    let mut bytes = std::fs::read(&path)?;
    let at = find_region(&bytes).expect("the region is in the header");
    rewrite_warm_slots(&mut bytes, at, |body| {
        body[20..28].copy_from_slice(&uncommitted.to_le_bytes());
    });
    std::fs::write(&path, &bytes)?;

    let (_, source) = varlit::VarlitFile::open_readonly_lazy_or_scan_with_report(on_spec(), &path)?;
    assert_eq!(
        source,
        varlit::LazyOpenSource::FullScan,
        "a data record is not a commit point, however conveniently it is placed",
    );
    Ok(())
}

/// Every offset the table hands out is re-framed against the file.
///
/// A table can name a real, well-framed record of the right file and still be
/// wrong about which block it belongs to. Both corroboration steps pass — the
/// commit marker is genuine and nothing was committed after it — so this is the
/// only check that separates a table that is merely *plausible* from one that
/// is *true*.
#[test]
fn a_tail_naming_another_blocks_record_is_refused() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("crossed.varlit");
    write_samples(on_spec(), &path, 100)?;

    let scanned = varlit::VarlitFile::open_readonly(on_spec(), &path)?;
    let note_tail = scanned.block_tail_offset(Note::ID).expect("a Note tail");
    let sample_tail = scanned
        .block_tail_offset(Sample::ID)
        .expect("a Sample tail");
    assert_ne!(note_tail, sample_tail);
    drop(scanned);

    let mut bytes = std::fs::read(&path)?;
    let at = find_region(&bytes).expect("the region is in the header");
    rewrite_warm_slots(&mut bytes, at, |body| {
        // Point `Sample`'s entry at `Note`'s newest record. Ids are ascending
        // and `Sample::ID` is the lower of the two, so it is the first entry
        // whose id matches.
        let count = u32::from_le_bytes(body[8..12].try_into().unwrap()) as usize;
        for entry in 0..count {
            let field = SLOT_HEADER_LEN + entry * ENTRY_LEN;
            if u32::from_le_bytes(body[field..field + 4].try_into().unwrap()) == Sample::ID {
                body[field + 4..field + 12].copy_from_slice(&note_tail.to_le_bytes());
                return;
            }
        }
        panic!("the table must carry a Sample tail");
    });
    std::fs::write(&path, &bytes)?;

    let (file, source) =
        varlit::VarlitFile::open_readonly_lazy_or_scan_with_report(on_spec(), &path)?;
    assert_eq!(
        source,
        varlit::LazyOpenSource::FullScan,
        "a tail naming another block's record must not be adopted",
    );
    assert_eq!(file.block_tail_offset(Sample::ID), Some(sample_tail));
    Ok(())
}

/// Flips a byte inside one slot's table and does **not** fix its checksum.
fn tear_slot(bytes: &mut [u8], at: usize, slot: usize) {
    let slot_len =
        SLOT_HEADER_LEN + (declared_blocks() + RESERVED_ENTRIES) * ENTRY_LEN + SLOT_CRC_LEN;
    let start = at + BLOCK_FRAMING_LEN + slot * slot_len;
    bytes[start + SLOT_HEADER_LEN + 4] ^= 0xFF;
}

/// The crash matrix, as far as this tree can express it.
///
/// The region is overwritten in place at a constant length, so its failure mode
/// is a slot that is half the previous generation and half the next — framed
/// perfectly, and naming records that are not there. Only the per-slot checksum
/// separates that from a good write, which is why a crc32 integrity policy is
/// mandatory for the option.
///
/// **The harness cannot produce a real torn write**: `fault_point` aborts the
/// child process and the page cache survives a process kill, so a `write()`
/// that returned is already visible to the next open. It can produce "the write
/// did not happen", never "the write half happened". A hand byte-patch is the
/// only instrument in the tree that expresses it, so that is what this is.
#[test]
fn a_torn_slot_is_skipped_and_the_other_one_answers() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("torn.varlit");
    write_samples(on_spec(), &path, 100)?;

    let scanned = varlit::VarlitFile::open_readonly(on_spec(), &path)?;
    let expected = scanned.block_tail_offset(Sample::ID);
    drop(scanned);

    let clean = std::fs::read(&path)?;
    let at = find_region(&clean).expect("the region is in the header");

    // One slot torn. The final `flush` closes a commit point that appends
    // nothing, so both slots name the same commit marker and the survivor is
    // still true of this file — the one thing the second slot buys.
    for torn in 0..SLOTS {
        let mut bytes = clean.clone();
        tear_slot(&mut bytes, at, torn);
        let one = directory.path().join(format!("torn-{torn}.varlit"));
        std::fs::write(&one, &bytes)?;
        let (file, source) =
            varlit::VarlitFile::open_readonly_lazy_or_scan_with_report(on_spec(), &one)?;
        assert_eq!(
            source,
            varlit::LazyOpenSource::HeaderTails,
            "slot {torn} torn, the other still describes this file",
        );
        assert_eq!(file.block_tail_offset(Sample::ID), expected);
    }

    // Both torn. There is nothing left to corroborate, and the answer is the
    // scan — slower, never wrong.
    let mut bytes = clean.clone();
    for torn in 0..SLOTS {
        tear_slot(&mut bytes, at, torn);
    }
    let both = directory.path().join("torn-both.varlit");
    std::fs::write(&both, &bytes)?;
    let (file, source) =
        varlit::VarlitFile::open_readonly_lazy_or_scan_with_report(on_spec(), &both)?;
    assert_eq!(source, varlit::LazyOpenSource::FullScan);
    assert_eq!(file.block_tail_offset(Sample::ID), expected);

    // A tear that lands in the slot's *unused* entries. Nothing else in the
    // corroboration would notice — the table is still true — so this is the
    // case that says the checksum covers the whole slot rather than only the
    // part a reader happens to look at. A torn write lands where it lands.
    let mut bytes = clean.clone();
    let slot_len =
        SLOT_HEADER_LEN + (declared_blocks() + RESERVED_ENTRIES) * ENTRY_LEN + SLOT_CRC_LEN;
    for slot in 0..SLOTS {
        let start = at + BLOCK_FRAMING_LEN + slot * slot_len;
        bytes[start + slot_len - SLOT_CRC_LEN - 1] ^= 0xFF;
    }
    let padded = directory.path().join("torn-padding.varlit");
    std::fs::write(&padded, &bytes)?;
    let (file, source) =
        varlit::VarlitFile::open_readonly_lazy_or_scan_with_report(on_spec(), &padded)?;
    assert_eq!(
        source,
        varlit::LazyOpenSource::FullScan,
        "the checksum covers every byte of the slot, not only the live entries",
    );
    assert_eq!(file.block_tail_offset(Sample::ID), expected);
    Ok(())
}

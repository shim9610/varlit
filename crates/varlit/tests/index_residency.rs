// H1 — per-block resident opt-out (index-residency spec §4.2, verified per §5).
//
// The resident index holds one 104-byte entry per record for the life of the
// handle: §1's law, resident cost proportional to record count rather than to
// bytes. A non-resident block breaks it for its own records. They are written,
// sequenced, chained and recoverable exactly as before; they are simply not
// mirrored in memory, at write *and* at open.

// The format these tests declare asks for `integrity: crc32`, which the
// `integrity` feature provides; without it every case here fails at create
// with `IntegrityFeatureDisabled`. The residency behaviour under test is
// independent of the checksum, but the fixture is not, so the file moves
// with the feature rather than the fixture being rewritten.
#![cfg(feature = "integrity")]
#[path = "support/pages.rs"]
mod pages;

use std::path::{Path, PathBuf};

use varlit::{BlockResidencyDescriptor, FormatSpec, VarlitBlock, varlit_format};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 70, version = 1, kind = "fixed")]
struct Line {
    value: u32,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 71, version = 1, kind = "variable")]
struct Summary {
    #[varlit(field_id = 1)]
    first_line: u64,
}

varlit_format! {
    pub struct ResidencyFormat {
        magic: b"RESIDENT";
        version: 1;
        limits {
            file_len: 8_589_934_592;
            records: 4_000_000;
            index_bytes: 536_870_912;
            scan_bytes: 8_589_934_592;
            record_payload: 67_108_864;
            logical_payload: 268_435_456;
            materialized_bytes: 1_073_741_824;
            segments: 4_000_000;
            matrix_dimension: 16_000_000;
            matrix_cells: 16_000_000;
            matrix_bitmap: 64_000_000;
            matrix_crc: 128_000_000;
            matrix_metadata: 268_435_456;
            matrix_slot_region: 8_589_934_592;
            mmap: 8_589_934_592;
        }
        endian: little;
        integrity: crc32;
        index: block_offset_chain;
        commit: transaction_marker(on_flush);
        blocks: [Line, Summary];
    }
}

const LINES_NON_RESIDENT: &[BlockResidencyDescriptor] = &[BlockResidencyDescriptor::new(70, false)];

fn lean_spec() -> FormatSpec {
    ResidencyFormat::spec().with_block_residency(LINES_NON_RESIDENT)
}

fn full_spec() -> FormatSpec {
    ResidencyFormat::spec()
}

fn write(spec: FormatSpec, path: &Path, lines: u32, per_summary: u32) -> varlit::Result<()> {
    let mut file = spec.create(path)?;
    for value in 0..lines {
        file.push(&Line { value })?;
        if (value + 1) % per_summary == 0 {
            file.push(&Summary {
                first_line: u64::from(value + 1 - per_summary),
            })?;
        }
    }
    file.flush()?;
    Ok(())
}

// §5.1 — inertness. Residency changes no byte of the file.
#[test]
fn residency_changes_no_byte_and_no_hash() -> varlit::Result<()> {
    assert_eq!(
        lean_spec().computed_schema_hash(),
        full_spec().computed_schema_hash(),
    );
    let lean = temp_path("inert_lean");
    let full = temp_path("inert_full");
    write(lean_spec(), &lean, 64, 8)?;
    write(full_spec(), &full, 64, 8)?;
    assert_eq!(std::fs::read(&*lean)?, std::fs::read(&*full)?);
    Ok(())
}

// §5.2 — the mechanism itself, and the half that was missing the first time.
// Skipping `index.install` keeps records out of the *writer's* index; if open
// rebuilds an entry for every record on disk, a reopened handle is fully
// resident again and nothing was achieved.
#[test]
fn residency_is_bounded_by_the_resident_blocks_alone() -> varlit::Result<()> {
    for (lines, per_summary) in [(64u32, 8u32), (512, 8), (4096, 8)] {
        let path = temp_path("bounded");
        write(lean_spec(), &path, lines, per_summary)?;
        let summaries = lines / per_summary;

        // A commit marker per flush is resident too, and there is one.
        let file = lean_spec().open_readonly(&path)?;
        let lines_resident = crate::pages::all_entries!(file)
            .iter()
            .filter(|entry| entry.block_id() == 70)
            .count();
        assert_eq!(lines_resident, 0, "no line record may be resident");
        assert_eq!(
            crate::pages::all_entries!(file)
                .iter()
                .filter(|entry| entry.block_id() == 71)
                .count() as u32,
            summaries,
        );
        assert!(
            (crate::pages::all_entries!(file).len() as u32) < summaries + 8,
            "resident entries must track summaries ({summaries}), not lines ({lines})",
        );

        // The same bytes through a retaining spec hold every record.
        let every = full_spec().open_readonly(&path)?;
        assert_eq!(
            crate::pages::all_entries!(every)
                .iter()
                .filter(|entry| entry.block_id() == 70)
                .count() as u32,
            lines,
        );
    }
    Ok(())
}

// §5.3 — sequences are file-global and gapless, so a non-resident append must
// still publish one, and a reopen must continue past it rather than re-issuing
// numbers already on disk. That is the hazard that stopped the first attempt:
// `SequenceState::from_index` took the maximum of the *resident* index.
#[test]
fn a_reopen_does_not_reissue_a_non_resident_sequence() -> varlit::Result<()> {
    let path = temp_path("no_reissue");
    write(lean_spec(), &path, 24, 8)?;
    {
        let mut file = lean_spec().open(&path)?;
        for value in 24..32u32 {
            file.push(&Line { value })?;
        }
        file.flush()?;
    }
    let every = full_spec().open_readonly(&path)?;
    // Not vacuous: if the appended region were unreachable the assertions below
    // would hold over the surviving prefix alone.
    assert_eq!(
        crate::pages::all_entries!(every)
            .iter()
            .filter(|entry| entry.block_id() == 70)
            .count(),
        32,
        "the appended non-resident records must be committed and visible",
    );
    let sequences: Vec<u64> = crate::pages::all_entries!(every)
        .iter()
        .map(|entry| entry.sequence())
        .collect();
    let mut sorted = sequences.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(
        sorted.len(),
        sequences.len(),
        "a reopen re-issued a sequence that was already on disk",
    );
    assert_eq!(sequences, (0..sequences.len() as u64).collect::<Vec<_>>());
    Ok(())
}

// H2. The capability H1 trades for: a non-resident block read through the
// public API alone, with no second handle and no retaining spec. `block_chain`
// walks the footer chain newest-first by positional reads, and `read_block_at`
// turns an offset into a value. Nothing enters the resident index.
#[test]
fn a_non_resident_block_is_readable_through_the_chain_alone() -> varlit::Result<()> {
    let lines = 40u32;
    let path = temp_path("chain_read");
    write(lean_spec(), &path, lines, 8)?;

    let file = lean_spec().open_readonly(&path)?;
    let resident_before = crate::pages::all_entries!(file).len();

    let mut read_back = Vec::new();
    for step in file.block_chain(70)? {
        let entry = step?;
        read_back.push(filled_out(|o| {
            file.read_block_at::<Line>(entry.record_offset(), &mut Vec::new(), o)
        })?);
    }
    read_back.reverse();
    assert_eq!(
        read_back,
        (0..lines).map(|value| Line { value }).collect::<Vec<_>>(),
        "the chain must yield every line, newest first",
    );
    // Walking must not grow the resident index — that is the whole point.
    assert_eq!(crate::pages::all_entries!(file).len(), resident_before);
    Ok(())
}

#[test]
fn the_chain_refuses_a_format_without_the_footer_chain() -> varlit::Result<()> {
    // Without `block_offset_chain` the footer carries no predecessor, so a walk
    // would stop after one record. It must say so instead.
    let no_chain = ResidencyFormat::spec().with_index_policy(varlit::IndexPolicy::ScanOnOpen);
    let path = temp_path("chain_refused");
    write(no_chain, &path, 8, 4)?;
    let file = no_chain.open_readonly(&path)?;
    assert!(matches!(
        file.block_chain(70).err(),
        Some(varlit::Error::InvalidFormatSpec(
            "block_chain requires block_offset_chain"
        )),
    ));
    Ok(())
}

// §5.3, second half. Every record exactly once, and no more.
#[test]
fn the_chain_reaches_every_non_resident_record_exactly_once() -> varlit::Result<()> {
    let lines = 40u32;
    let path = temp_path("chain_walk");
    write(lean_spec(), &path, lines, 8)?;

    let file = lean_spec().open_readonly(&path)?;
    let mut sequences = Vec::new();
    for step in file.block_chain(70)? {
        let entry = step?;
        assert_eq!(entry.block_id(), 70, "the chain must stay within its block");
        sequences.push(entry.sequence());
    }
    assert_eq!(sequences.len() as u32, lines, "all of them");
    let mut unique = sequences.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(unique.len() as u32, lines, "exactly once");
    Ok(())
}

// A chain is read from a file anyone can hand over, so it must be bounded by
// the file rather than by what the footers claim. A predecessor pointing at or
// past its own record is the natural loop, and it never reaches the walk:
// `decode_native_record_footer` refuses it, so the file is refused at open.
// The walk carries the same check anyway, because it frames records the scan
// never looked at — but no test can reach it through a whole file, and that is
// recorded here rather than claimed.
#[test]
fn a_self_referential_chain_link_is_refused_at_open() -> varlit::Result<()> {
    use std::io::{Seek, SeekFrom, Write};

    let path = temp_path("chain_loop");
    write(lean_spec(), &path, 16, 8)?;
    let (tail, footer) = {
        let file = lean_spec().open_readonly(&path)?;
        let entry = file.block_chain(70)?.next().expect("at least one link")?;
        (
            entry.record_offset(),
            entry.footer_offset().expect("a footer"),
        )
    };

    let mut raw = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&*path)?;
    raw.seek(SeekFrom::Start(footer + 8))?;
    raw.write_all(&tail.to_le_bytes())?;
    raw.sync_all()?;
    drop(raw);

    assert!(matches!(
        lean_spec().open_readonly(&path).err(),
        Some(varlit::Error::InvalidRecordFooter { .. }),
    ));
    Ok(())
}

// §5.6 — the lost capabilities fail loudly.
#[test]
fn a_non_resident_block_refuses_the_resident_readers() -> varlit::Result<()> {
    let path = temp_path("loud_refusal");
    write(lean_spec(), &path, 32, 8)?;
    let file = lean_spec().open_readonly(&path)?;
    assert!(matches!(
        crate::pages::all_blocks!(file, Line),
        Err(varlit::Error::BlockNotResident { block_id: 70 }),
    ));
    assert_eq!(crate::pages::all_blocks!(file, Summary)?.len(), 4);
    Ok(())
}

// A generation rewrite rebuilds the file from the resident index, which no
// longer mirrors every record - the non-resident records would be dropped from
// the published file. Refused at the format level, because the loss is of
// blocks the caller did not name.
#[test]
fn a_generation_rewrite_is_refused_for_a_non_resident_format() -> varlit::Result<()> {
    let path = temp_path("rewrite_refused");
    write(lean_spec(), &path, 16, 8)?;
    let mut file = lean_spec().open(&path)?;
    assert!(matches!(
        file.replace_block(0, &Summary { first_line: 99 }),
        Err(varlit::Error::InvalidFormatSpec(_)),
    ));
    // Every record is still there.
    drop(file);
    let every = full_spec().open_readonly(&path)?;
    assert_eq!(crate::pages::all_blocks!(every, Line)?.len(), 16);
    Ok(())
}

#[test]
fn a_non_resident_block_without_a_chain_is_refused() {
    let no_chain = ResidencyFormat::spec()
        .with_index_policy(varlit::IndexPolicy::ScanOnOpen)
        .with_block_residency(LINES_NON_RESIDENT);
    assert!(matches!(
        no_chain.validate(),
        Err(varlit::Error::InvalidFormatSpec(
            "a non-resident block requires block_offset_chain to stay reachable"
        )),
    ));
    assert!(lean_spec().validate().is_ok());
}

#[test]
fn residency_declared_for_an_undeclared_block_is_refused() {
    const STRAY: &[BlockResidencyDescriptor] = &[BlockResidencyDescriptor::new(999, false)];
    assert!(matches!(
        ResidencyFormat::spec()
            .with_block_residency(STRAY)
            .validate(),
        Err(varlit::Error::InvalidFormatSpec(
            "residency declared for a block the format does not declare"
        )),
    ));
}

// Appending to a non-resident block is the whole point, so the write path must
// not share the read path's refusal, and the records must survive a reopen.
#[test]
fn a_non_resident_block_still_appends_and_survives_a_reopen() -> varlit::Result<()> {
    let path = temp_path("append_and_reopen");
    write(lean_spec(), &path, 24, 8)?;
    {
        let mut file = lean_spec().open(&path)?;
        for value in 24..48u32 {
            file.push(&Line { value })?;
        }
        file.flush()?;
    }
    let every = full_spec().open_readonly(&path)?;
    let read = crate::pages::all_blocks!(every, Line)?;
    assert_eq!(read.len(), 48);
    for value in 0..48u32 {
        assert_eq!(
            filled(|o| read.get(value as usize, o))?,
            Some(Line { value })
        );
    }
    Ok(())
}

// Under a marker policy the marker is always the last record and always
// carries the highest sequence, so the resident maximum happens to bound the
// file. Without markers there is nothing resident behind the last line, and the
// high-water mark has to come from records the index cannot see. This is the
// hazard that stopped the first H1 attempt.
#[test]
fn a_markerless_reopen_does_not_reissue_a_non_resident_sequence() -> varlit::Result<()> {
    let markerless = ResidencyFormat::spec()
        .with_commit_policy(varlit::CommitPolicy::None)
        .with_block_residency(LINES_NON_RESIDENT);
    let full_markerless = ResidencyFormat::spec().with_commit_policy(varlit::CommitPolicy::None);

    let path = temp_path("markerless_reissue");
    {
        // Ends on a line: nothing resident sits behind it.
        let mut file = markerless.create(&path)?;
        for value in 0..12u32 {
            file.push(&Line { value })?;
        }
        file.flush()?;
    }
    {
        let mut file = markerless.open(&path)?;
        for value in 12..20u32 {
            file.push(&Line { value })?;
        }
        file.flush()?;
    }

    let every = full_markerless.open_readonly(&path)?;
    assert_eq!(
        crate::pages::all_entries!(every)
            .iter()
            .filter(|entry| entry.block_id() == 70)
            .count(),
        20,
    );
    let mut sequences: Vec<u64> = crate::pages::all_entries!(every)
        .iter()
        .map(|entry| entry.sequence())
        .collect();
    let total = sequences.len();
    sequences.sort_unstable();
    sequences.dedup();
    assert_eq!(
        sequences.len(),
        total,
        "the reopen re-issued a sequence already on disk",
    );
    Ok(())
}

// §5.7. Kill the writer at every offset in the file, reopen, and check the two
// things that must hold: no record the last commit marker covered is lost, and
// the tails a reopen publishes never point past the bytes that survived. The
// tail is the only way back to a non-resident block, so a tail ahead of durable
// bytes is that block becoming unreadable rather than merely short.
#[test]
fn a_kill_at_every_offset_loses_no_committed_non_resident_record() -> varlit::Result<()> {
    let source = temp_path("crash_source");
    {
        // Many commit points, not one. With a single marker at the end every
        // truncation destroys the only commit point, the index comes back
        // empty, and the sweep checks nothing.
        let mut file = lean_spec().create(&source)?;
        for value in 0..24u32 {
            file.push(&Line { value })?;
            if (value + 1) % 8 == 0 {
                file.push(&Summary {
                    first_line: u64::from(value + 1 - 8),
                })?;
                file.flush()?;
            }
        }
        file.flush()?;
    }
    let bytes = std::fs::read(&*source)?;

    // How many lines each truncation point should still be able to reach.
    let full = lean_spec().open_readonly(&source)?;
    let committed_lines = full.block_chain(70)?.count();
    drop(full);
    assert_eq!(committed_lines, 24);

    for cut in (1..bytes.len()).step_by(7) {
        let path = temp_path("crash_cut");
        std::fs::write(&*path, &bytes[..cut])?;

        // A reader either refuses the truncated file or reports a prefix; it
        // must never report more than the bytes can support.
        let Ok(file) = lean_spec().open_readonly(&path) else {
            continue;
        };
        let file_len = std::fs::metadata(&*path)?.len();
        if let Some(tail) = file.block_tail_offset(70) {
            assert!(
                tail < file_len,
                "tail {tail} is past the surviving bytes {file_len} at cut {cut}",
            );
        }
        let mut reached = 0usize;
        for step in file.block_chain(70)? {
            let entry = step?;
            assert!(
                entry.record_offset() < file_len,
                "the chain left the surviving bytes at cut {cut}",
            );
            reached += 1;
        }
        assert!(
            reached <= committed_lines,
            "cut {cut} reported {reached} lines, more than the file ever held",
        );
        drop(file);

        // The read-only open above cannot see the real hazard: it never
        // truncates, so a tail pointing past the commit boundary is still
        // inside the file. A writer open truncates and then appends onto what
        // is left, and a tail left pointing into the removed region makes that
        // append write a footer naming a record that is no longer there.
        let Ok(mut writer) = lean_spec().open(&path) else {
            continue;
        };
        writer.push(&Line {
            value: 900 + cut as u32,
        })?;
        writer.flush()?;
        drop(writer);

        let reopened = lean_spec()
            .open_readonly(&path)
            .unwrap_or_else(|error| panic!("cut {cut} left an unreadable file: {error:?}"));
        let after: Vec<u64> = reopened
            .block_chain(70)?
            .map(|step| step.map(|entry| entry.record_offset()))
            .collect::<varlit::Result<_>>()
            .unwrap_or_else(|error| panic!("cut {cut} broke the chain: {error:?}"));
        assert_eq!(
            after.len(),
            reached + 1,
            "cut {cut}: the appended record must extend the chain by exactly one",
        );
    }
    Ok(())
}

struct TempPath {
    path: PathBuf,
    _dir: tempfile::TempDir,
}

impl std::ops::Deref for TempPath {
    type Target = PathBuf;

    fn deref(&self) -> &PathBuf {
        &self.path
    }
}

impl AsRef<Path> for TempPath {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

fn temp_path(name: &str) -> TempPath {
    let dir = tempfile::tempdir().expect("create per-test temp directory");
    let path = dir.path().join(format!(
        "varlit_residency_{name}_{}.vrv",
        std::process::id()
    ));
    TempPath { path, _dir: dir }
}

#[test]
fn nonresident_records_still_count_toward_the_explicit_record_limit() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("limited.varlit");
    let spec = lean_spec();
    let mut writer = spec.create(&path)?;
    for value in 0..3 {
        writer.push(&Line { value })?;
    }
    writer.flush()?;
    drop(writer);
    let limited = spec.with_read_limits(spec.read_limits().with_max_records(2));
    assert!(matches!(
        varlit::VarlitFile::open_readonly(limited, &path),
        Err(varlit::Error::LimitExceeded { .. })
    ));
    assert!(varlit::VarlitFile::open_readonly(spec, &path).is_ok());
    Ok(())
}

#[test]
fn nonresident_sequence_checks_include_records_omitted_from_the_directory() -> varlit::Result<()> {
    use std::io::{Seek, SeekFrom, Write};
    for duplicate in [false, true] {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("sequences.varlit");
        let spec = lean_spec().with_commit_policy(varlit::CommitPolicy::None);
        let mut writer = spec.create(&path)?;
        let mut records = Vec::new();
        for value in 0..3 {
            records.push(writer.push_info(&Line { value })?);
        }
        writer.sync()?;
        drop(writer);
        let mut file = std::fs::OpenOptions::new().write(true).open(&path)?;
        // A reordered but unique sequence is a valid native layout. A repeat
        // of an earlier, non-adjacent sequence must be rejected instead.
        let sequences = if duplicate {
            [0u64, 2, 0]
        } else {
            [2u64, 1, 0]
        };
        for (record, sequence) in records.iter().zip(sequences) {
            file.seek(SeekFrom::Start(record.record_offset + 8))?;
            file.write_all(&sequence.to_le_bytes())?;
        }
        drop(file);
        let opened = varlit::VarlitFile::open_readonly(spec, &path);
        if duplicate {
            assert!(matches!(
                opened,
                Err(varlit::Error::InvalidCanonicalEncoding(_))
            ));
        } else {
            assert_eq!(opened?.block_chain(Line::ID)?.count(), 3);
        }
    }
    Ok(())
}

#[test]
fn follow_refuses_nonresident_sequences_older_than_its_snapshot() -> varlit::Result<()> {
    use std::io::{Seek, SeekFrom, Write};
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("follow-sequences.varlit");
    let spec = lean_spec().with_commit_policy(varlit::CommitPolicy::None);
    let mut writer = spec.create(&path)?;
    let first = writer.push_info(&Line { value: 1 })?;
    writer.sync()?;
    let mut reader = varlit::VarlitFile::open_readonly(spec, &path)?;
    let second = writer.push_info(&Line { value: 2 })?;
    writer.sync()?;
    let mut file = std::fs::OpenOptions::new().write(true).open(&path)?;
    file.seek(SeekFrom::Start(second.record_offset + 8))?;
    file.write_all(&first.sequence.to_le_bytes())?;
    drop(file);
    assert!(matches!(
        reader.follow(),
        Err(varlit::Error::InvalidCanonicalEncoding(_))
    ));
    assert_eq!(
        reader.block_tail_offset(Line::ID),
        Some(first.record_offset)
    );
    Ok(())
}

/// Runs a caller-owned-output read that always fills `out`, returning the value.
#[allow(dead_code)]
fn filled_out<T: varlit::VarlitEmpty, R>(
    read: impl FnOnce(&mut T) -> varlit::Result<R>,
) -> varlit::Result<T> {
    let mut out = T::empty();
    read(&mut out)?;
    Ok(out)
}

/// Runs a caller-owned-output read that reports presence; `None` when absent.
#[allow(dead_code)]
fn filled<T: varlit::VarlitEmpty>(
    read: impl FnOnce(&mut T) -> varlit::Result<bool>,
) -> varlit::Result<Option<T>> {
    let mut out = T::empty();
    Ok(read(&mut out)?.then_some(out))
}

/// A format with a non-resident block opens at its newest anchor like any
/// other: the anchor's summary names the non-resident block's tail, so the
/// chain still reaches every record, and a writer opened there continues the
/// sequence without re-issuing one written before the anchor.
#[cfg(feature = "__test-fault-injection")]
#[test]
fn a_non_resident_format_opens_at_its_newest_anchor() -> varlit::Result<()> {
    let anchored = lean_spec().with_anchors(varlit::AnchorPolicy::every(13, true));
    let path = temp_path("anchored_non_resident");
    write(anchored, &path, 20_000, 50)?;
    let framed_by = |open: &dyn Fn() -> varlit::Result<()>| -> varlit::Result<u64> {
        let before = varlit::VarlitFile::records_framed();
        open()?;
        Ok(varlit::VarlitFile::records_framed() - before)
    };
    let reader = framed_by(&|| anchored.open_readonly(&path).map(drop))?;
    let writer = framed_by(&|| anchored.open(&path).map(drop))?;
    // 20,400 records over dozens of 8 KiB spacings.
    assert!(
        reader < 2_000 && writer < 2_000,
        "an anchored open framed {reader} / {writer} records"
    );
    {
        let file = anchored.open_readonly(&path)?;
        assert_eq!(file.block_chain(Line::ID)?.count(), 20_000);
        assert_eq!(file.record_count()?, 400 + 1);
    }
    {
        let mut file = anchored.open(&path)?;
        for value in 20_000..20_100u32 {
            file.push(&Line { value })?;
        }
        file.flush()?;
    }
    let every = full_spec()
        .with_anchors(varlit::AnchorPolicy::every(13, true))
        .open_readonly(&path)?;
    let sequences: Vec<u64> = crate::pages::all_entries!(every)
        .iter()
        .map(|entry| entry.sequence())
        .collect();
    let mut sorted = sequences.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted.len(), sequences.len(), "a sequence was re-issued");
    assert_eq!(every.block_chain(Line::ID)?.count(), 20_100);
    // Every record, resident or not, is reached by offset from a handle
    // that opened at an anchor, and reads back what the full scan reads.
    let truth = crate::pages::all_entries!(every);
    let anchored_file = anchored.open_readonly(&path)?;
    let mut payload = Vec::new();
    let mut expected = Vec::new();
    for entry in &truth {
        assert_eq!(
            &anchored_file.record_entry_at(entry.record_offset())?,
            entry
        );
        anchored_file.read_payload_into(entry, &mut payload)?;
        every.read_payload_into(entry, &mut expected)?;
        assert_eq!(payload, expected);
    }
    Ok(())
}

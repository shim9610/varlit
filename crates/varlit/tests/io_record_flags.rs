//! Failed and half-written flag writes: the liveness mark in a record's
//! footer (four bytes) and the writer-open mark in the header (`VLIV`).
//!
//! Documented: the record's mark is advisory and outside its checksum, so a
//! record reads the same with or without it (`docs/api-reference.md`,
//! "Marking a record dead"); a torn or unreadable `VLIV` block reads as dirty
//! (`docs/spec.md`, "Header-Tail Table And Liveness Block").
#![cfg(target_os = "linux")]

#[path = "support/io_limit.rs"]
mod io_limit;

use std::path::Path;

use io_limit::{is_efbig, isolated, limited, torn};
use varlit::{FormatSpec, IntegrityVerification, VarlitBlock, VarlitFile, varlit_format};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "fixed")]
struct Reading {
    value: u64,
}

varlit_format! {
    struct Live {
        magic: b"IOLIVEFL";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        // The tails make the header long enough for a lock marker to stay
        // below the liveness block.
        index: [block_offset_chain, header_tails];
        commit: transaction_marker(on_flush);
        liveness: footer_flags;
        blocks: [Reading];
    }
}

/// Every open verifies every record's checksum.
fn spec() -> FormatSpec {
    Live::spec().with_read_limits(
        Live::spec()
            .read_limits()
            .with_integrity_verification(IntegrityVerification::AtOpen),
    )
}

fn build(path: &Path) -> varlit::Result<Vec<u64>> {
    let mut file = VarlitFile::create(spec(), path)?;
    let mut offsets = Vec::new();
    for value in 0..4 {
        offsets.push(file.push_info(&Reading { value })?.record_offset);
    }
    file.commit_durable()?;
    file.close()?;
    Ok(offsets)
}

fn values(file: &VarlitFile) -> varlit::Result<Vec<u64>> {
    let mut out: Vec<Reading> = Vec::new();
    file.decode_blocks_into(&mut out)?;
    Ok(out.iter().map(|reading| reading.value).collect())
}

/// All records read back, and only the target may be marked. Returns
/// whether it is.
fn check(file: &VarlitFile, offsets: &[u64], context: &str) -> varlit::Result<bool> {
    assert_eq!(values(file)?, [0, 1, 2, 3], "{context}");
    file.verify_all()?;
    for at in [0, 1, 3] {
        assert!(!file.record_is_dead(offsets[at])?, "{context}: record {at}");
    }
    file.record_is_dead(offsets[2])
}

/// The offset of record 2's footer word that holds the mark: the footer's
/// last four bytes, right before record 3.
fn word_at(offsets: &[u64]) -> u64 {
    offsets[3] - 4
}

#[test]
fn a_failed_mark_is_reported_and_the_record_stays_whole() {
    isolated(
        "a_failed_mark_is_reported_and_the_record_stays_whole",
        || failed_marks().expect("the trials"),
    );
}

fn failed_marks() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("mark.varlit");
    for cut in 0..4u64 {
        let context = format!("cut at {cut}");
        let offsets = build(&path)?;
        let word = word_at(&offsets);
        let mut file = VarlitFile::open(spec(), &path)?;
        let before = std::fs::read(&path)?;
        let failed = limited(word + cut, || file.mark_record_dead(offsets[2]));
        assert!(
            failed.as_ref().is_err_and(is_efbig),
            "{context}: {failed:?}"
        );
        // Only the word's first `cut` bytes were written: the flag is its
        // lowest bit, little-endian.
        let mut expected = before;
        expected[word as usize] |= u8::from(cut > 0);
        assert!(std::fs::read(&path)? == expected, "{context}");
        assert_eq!(check(&file, &offsets, &context)?, cut > 0, "{context}");
        let reader = VarlitFile::open_readonly(spec(), &path)?;
        check(&reader, &offsets, &context)?;
        drop(reader);

        // The same handle marks it and goes on.
        file.mark_record_dead(offsets[2])?;
        assert!(check(&file, &offsets, &context)?, "{context}: repeated");
        let report = file.defragment()?;
        assert_eq!(report.records_dropped, 1, "{context}");
        file.close()?;
        let file = VarlitFile::open_readonly(spec(), &path)?;
        assert_eq!(values(&file)?, [0, 1, 3], "{context}");
    }
    Ok(())
}

#[test]
fn a_half_written_mark_leaves_the_record_marked_or_not() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("torn-mark.varlit");
    let offsets = build(&path)?;
    let word = word_at(&offsets) as usize;
    let before = std::fs::read(&path)?;
    let mut after = before.clone();
    after[word] |= 1;
    let mut file = VarlitFile::open(spec(), &path)?;
    file.mark_record_dead(offsets[2])?;
    assert!(
        std::fs::read(&path)?[word..word + 4] == after[word..word + 4],
        "the mark is one bit of the word"
    );
    file.close()?;
    for cut in 0..=4 {
        std::fs::write(&path, torn(&before, &after, word + cut))?;
        let file = VarlitFile::open_readonly(spec(), &path)?;
        check(&file, &offsets, &format!("cut at {cut}"))?;
        drop(file);
        let mut file = VarlitFile::open(spec(), &path)?;
        file.mark_record_dead(offsets[2])?;
        assert!(check(&file, &offsets, &format!("cut at {cut}, marked"))?);
        file.close()?;
    }
    Ok(())
}

/// `VLIV`'s payload: `version u16 | flags u16 | checksum u32`.
const LIVENESS: usize = 8;

fn liveness_at(bytes: &[u8]) -> usize {
    bytes
        .windows(4)
        .position(|window| window == b"VLIV")
        .expect("the header holds the block")
        + 8
}

#[test]
fn a_failed_writer_open_mark_fails_the_open_and_a_later_open_succeeds() {
    isolated(
        "a_failed_writer_open_mark_fails_the_open_and_a_later_open_succeeds",
        || failed_open_marks().expect("the trials"),
    );
}

fn failed_open_marks() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("open.varlit");
    let offsets = build(&path)?;
    let clean = std::fs::read(&path)?;
    let at = liveness_at(&clean);
    // The lock marker is written under the same limit, before the block: it
    // must fit, or it is the write that fails.
    let file = VarlitFile::open(spec(), &path)?;
    let marker = std::fs::metadata(directory.path().join("open.varlit.lock"))?.len();
    assert!(marker > 0 && marker < at as u64, "{marker} and {at}");
    file.close()?;
    // With room for the block the open needs nothing more, so below that it
    // is the block's write that fails.
    limited((at + LIVENESS) as u64, || VarlitFile::open(spec(), &path))?.close()?;
    for cut in 0..LIVENESS {
        let context = format!("cut at {cut}");
        std::fs::write(&path, &clean)?;
        let opened = limited((at + cut) as u64, || VarlitFile::open(spec(), &path));
        let error = opened.err().unwrap_or_else(|| panic!("{context}: opened"));
        assert!(is_efbig(&error), "{context}: {error:?}");
        let left = std::fs::read(&path)?;
        // Nothing but the block changed, and no lock is left behind.
        assert!(left[..at] == clean[..at], "{context}");
        assert!(left[at + LIVENESS..] == clean[at + LIVENESS..], "{context}");
        let file = VarlitFile::open(spec(), &path)?;
        check(&file, &offsets, &context)?;
        // The block is either as the last clean release left it or torn,
        // and a torn one reads as dirty.
        assert_eq!(file.opened_after_crash(), left != clean, "{context}");
        file.close()?;
        let file = VarlitFile::open(spec(), &path)?;
        assert!(!file.opened_after_crash(), "{context}: released cleanly");

        // The write that clears the mark fails: `close` says so, and the
        // next writer finds the file as a crash leaves it.
        let closed = limited((at + cut) as u64, || file.close());
        assert!(
            closed.as_ref().is_err_and(is_efbig),
            "{context}: {closed:?}"
        );
        let file = VarlitFile::open(spec(), &path)?;
        check(&file, &offsets, &context)?;
        assert!(file.opened_after_crash(), "{context}: not released");
        file.close()?;
    }
    Ok(())
}

/// A writer killed inside either write of the block: the one that sets the
/// mark and the one that clears it.
#[test]
fn a_half_written_writer_open_mark_reads_as_dirty() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("torn-open.varlit");
    let offsets = build(&path)?;
    let clean = std::fs::read(&path)?;
    let at = liveness_at(&clean);
    let file = VarlitFile::open(spec(), &path)?;
    let dirty = std::fs::read(&path)?;
    file.close()?;
    assert!(clean[at..at + LIVENESS] != dirty[at..at + LIVENESS]);
    for (from, to) in [(&clean, &dirty), (&dirty, &clean)] {
        for cut in 0..=LIVENESS {
            let mut bytes = clean.clone();
            bytes[at..at + LIVENESS].copy_from_slice(&torn(
                &from[at..at + LIVENESS],
                &to[at..at + LIVENESS],
                cut,
            ));
            std::fs::write(&path, &bytes)?;
            let file = VarlitFile::open(spec(), &path)?;
            check(&file, &offsets, &format!("cut at {cut}"))?;
            assert_eq!(file.opened_after_crash(), bytes != clean, "cut at {cut}");
            file.close()?;
        }
    }
    Ok(())
}

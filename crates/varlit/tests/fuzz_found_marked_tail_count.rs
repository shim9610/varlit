//! A writer that keeps a crashed writer's tail (`recovery: mark_tail`) does
//! not count the records it kept. The handle's record count is short by them,
//! `defragment` fails, and a file with anchors stores the short count, so
//! opening it again does not help.

use varlit::{AnchorPolicy, FormatSpec, VarlitBlock, VarlitFile, varlit_format};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "fixed")]
struct Reading {
    value: u64,
}

varlit_format! {
    struct Marked {
        magic: b"FZFOUND1";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        log_storage: linear;
        index: [scan_on_open, block_offset_chain];
        commit: transaction_marker(explicit);
        liveness: footer_flags;
        recovery: mark_tail;
        blocks: [Reading];
    }
}

fn spec(anchors: AnchorPolicy) -> FormatSpec {
    Marked::spec()
        .with_anchors(anchors)
        .with_computed_schema_hash()
}

/// A file whose writer died with one record after its last commit, and the
/// writer opened after it, which keeps that record and marks it dead.
fn recovered(
    spec: FormatSpec,
    dir: &tempfile::TempDir,
) -> varlit::Result<(VarlitFile, std::path::PathBuf)> {
    let (path, copy) = (dir.path().join("live"), dir.path().join("crashed"));
    let mut file = VarlitFile::create(spec, &path)?;
    for value in 0..200 {
        file.push(&Reading { value })?;
    }
    file.commit_durable()?;
    file.push(&Reading { value: 200 })?;
    std::fs::copy(&path, &copy)?;
    let file = VarlitFile::open(spec, &copy)?;
    assert!(file.opened_after_crash());
    Ok((file, copy))
}

fn walked(file: &VarlitFile) -> varlit::Result<usize> {
    let mut buffer = Vec::new();
    let mut map = file.record_map(&mut buffer)?;
    let mut records = 0;
    while map.advance()?.is_some() {
        records += 1;
    }
    Ok(records)
}

#[test]
fn a_writer_counts_the_tail_it_kept() -> TestResult {
    let dir = tempfile::tempdir()?;
    let (file, _) = recovered(spec(AnchorPolicy::NONE), &dir)?;
    // 201 readings, the marker of the commit and the one that keeps the tail.
    assert_eq!(walked(&file)?, 203);
    assert_eq!(file.record_count()?, 203);
    Ok(())
}

#[test]
fn defragment_drops_the_tail_a_writer_kept() -> TestResult {
    let dir = tempfile::tempdir()?;
    let (mut file, _) = recovered(spec(AnchorPolicy::NONE), &dir)?;
    assert_eq!(file.defragment()?.records_dropped, 1);
    Ok(())
}

#[test]
fn a_file_with_anchors_counts_a_kept_tail_after_it_is_opened_again() -> TestResult {
    let dir = tempfile::tempdir()?;
    let spec = spec(AnchorPolicy::every(11, true));
    let (mut file, path) = recovered(spec, &dir)?;
    for value in 201..400 {
        file.push(&Reading { value })?;
    }
    file.commit_durable()?;
    file.close()?;
    let mut file = VarlitFile::open(spec, &path)?;
    let records = walked(&file)?;
    let counted = file.record_count()?;
    let defragmented = file.defragment().map(|report| report.records_dropped);
    assert!(
        counted == records && matches!(defragmented, Ok(1)),
        "{records} records, counted as {counted}; defragment: {defragmented:?}"
    );
    Ok(())
}

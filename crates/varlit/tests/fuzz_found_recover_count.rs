//! `open_recover` cuts the index segment behind the last commit with the tail
//! it cuts, and still counts it. The handle's record count is one too high,
//! and a file with anchors stores that count.

use varlit::{AnchorPolicy, FormatSpec, VarlitBlock, VarlitFile, varlit_format};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "fixed")]
struct Reading {
    value: u64,
}

varlit_format! {
    struct Segmented {
        magic: b"FZFOUND7";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        log_storage: linear;
        index: [scan_on_open, block_offset_chain];
        commit: transaction_marker(explicit);
        liveness: footer_flags;
        recovery: truncate_tail;
        blocks: [Reading];
    }
}

fn walked(file: &VarlitFile) -> varlit::Result<usize> {
    let mut buffer = Vec::new();
    let mut map = file.record_map(&mut buffer)?;
    map.fill()?;
    Ok(map.entries().len())
}

/// The file of a writer that died in the append after a commit, opened for
/// recovery.
fn recovered(
    anchors: AnchorPolicy,
    dir: &tempfile::TempDir,
) -> varlit::Result<(FormatSpec, std::path::PathBuf, VarlitFile)> {
    let spec = Segmented::spec();
    let spec = spec
        .with_index_policy(spec.index_policy().with_segment_on_flush(true))
        .with_anchors(anchors)
        .with_computed_schema_hash();
    let (live, path) = (dir.path().join("live"), dir.path().join("crashed"));
    let mut file = VarlitFile::create(spec, &live)?;
    for value in 0..100 {
        file.push(&Reading { value })?;
    }
    file.commit_durable()?;
    file.push(&Reading { value: 100 })?;
    let bytes = std::fs::read(&live)?;
    std::fs::write(&path, &bytes[..bytes.len() - 5])?;
    let file = VarlitFile::open_recover(spec, &path)?;
    Ok((spec, path, file))
}

#[test]
fn a_recovered_file_counts_the_records_it_holds() -> TestResult {
    let dir = tempfile::tempdir()?;
    let (_, _, file) = recovered(AnchorPolicy::NONE, &dir)?;
    assert_eq!(file.record_count()?, walked(&file)?);
    Ok(())
}

#[test]
fn a_recovered_file_with_anchors_can_be_defragmented_later() -> TestResult {
    let dir = tempfile::tempdir()?;
    let (spec, path, mut file) = recovered(AnchorPolicy::every(11, true), &dir)?;
    for value in 101..300 {
        file.push(&Reading { value })?;
    }
    file.commit_durable()?;
    file.close()?;
    let mut file = VarlitFile::open(spec, &path)?;
    let (counted, records) = (file.record_count()?, walked(&file)?);
    let defragmented = file.defragment();
    assert!(
        counted == records && defragmented.is_ok(),
        "{records} records, counted as {counted}; defragment: {defragmented:?}"
    );
    Ok(())
}

/// The same with a digest behind the marker, and with both.
#[test]
fn a_recovery_keeps_what_a_commit_wrote_behind_its_marker() -> TestResult {
    let base = Segmented::spec();
    for (segment, digest) in [(true, false), (false, true), (true, true)] {
        let spec = base
            .with_index_policy(
                base.index_policy()
                    .with_segment_on_flush(segment)
                    .with_open_digest_on_flush(digest),
            )
            .with_computed_schema_hash();
        let dir = tempfile::tempdir()?;
        let (live, path) = (dir.path().join("live"), dir.path().join("crashed"));
        let mut file = VarlitFile::create(spec, &live)?;
        for value in 0..100 {
            file.push(&Reading { value })?;
        }
        file.commit_durable()?;
        let committed = std::fs::metadata(&live)?.len();
        file.push(&Reading { value: 100 })?;
        let bytes = std::fs::read(&live)?;
        for cut in [1, 5, 20, 39] {
            std::fs::write(&path, &bytes[..bytes.len() - cut])?;
            let mut file = VarlitFile::open_recover(spec, &path)?;
            assert_eq!(std::fs::metadata(&path)?.len(), committed, "cut {cut}");
            assert_eq!(file.record_count()?, walked(&file)?, "cut {cut}");
            assert!(file.defragment().is_ok(), "cut {cut}");
        }
    }
    Ok(())
}

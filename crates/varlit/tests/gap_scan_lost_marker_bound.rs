//! How many torn commit markers in a row an open walks back over.
//!
//! A crash tears the markers of the transactions it interrupted, and an open
//! steps back over them one at a time to the newest marker that verifies.
//! That walk is bounded: a few torn markers are what a crash leaves, and a
//! long run of them is damage, which no open may answer by ending the file
//! ever earlier. The cases here tear a short run and a long one, and require
//! the short one recovered and the long one refused with the file as it was.

use std::path::Path;

use varlit::__private::COMMIT_BLOCK_ID;
use varlit::{Error, FormatSpec, RecoveryPolicy, VarlitBlock, VarlitFile, varlit_format};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "variable")]
struct Sample {
    #[varlit(field_id = 1)]
    tag: u64,
    #[varlit(field_id = 2)]
    body: Vec<u8>,
}

varlit_format! {
    struct Single {
        magic: b"GLOSTSB1";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        recovery: truncate_tail;
        index: [scan_on_open, block_offset_chain];
        commit: transaction_marker(explicit, single_barrier);
        blocks: [Sample];
    }
}

varlit_format! {
    struct Plain {
        magic: b"GLOSTPL1";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32;
        log_storage: linear;
        index: [scan_on_open, block_offset_chain];
        commit: transaction_marker(explicit);
        blocks: [Sample];
    }
}

fn mark_tail() -> FormatSpec {
    Plain::spec()
        .with_liveness_policy(varlit::LivenessPolicy::FooterFlags)
        .with_recovery_policy(RecoveryPolicy::MarkTail)
        .with_computed_schema_hash()
}

fn sample(tag: u64) -> Sample {
    Sample {
        tag,
        body: vec![tag as u8; 200],
    }
}

fn tags(file: &VarlitFile) -> varlit::Result<Vec<u64>> {
    let (mut scratch, mut out, mut tags) = (
        Vec::new(),
        Sample {
            tag: 0,
            body: Vec::new(),
        },
        Vec::new(),
    );
    for entry in file.block_chain(Sample::ID)? {
        file.decode_block_into(&entry?, &mut scratch, &mut out)?;
        tags.push(out.tag);
    }
    tags.reverse();
    Ok(tags)
}

struct Written {
    /// The file length after each transaction.
    ends: Vec<u64>,
    /// Where each transaction's marker payload starts.
    markers: Vec<u64>,
}

/// `count` transactions of one sample each, tags from 1. The first ends in
/// `commit_durable` when `durable_first`; every other ends in `commit`, a
/// marker with no barrier of its own.
fn write(
    spec: FormatSpec,
    path: &Path,
    durable_first: bool,
    count: u64,
) -> varlit::Result<Written> {
    let mut file = VarlitFile::create(spec, path)?;
    let mut ends = Vec::new();
    for tag in 1..=count {
        file.push(&sample(tag))?;
        if tag == 1 && durable_first {
            file.commit_durable()?;
        } else {
            file.commit()?;
        }
        ends.push(std::fs::metadata(path)?.len());
    }
    drop(file);
    let reader = VarlitFile::open_readonly(spec, path)?;
    let mut buffer = Vec::new();
    let mut map = reader.record_map(&mut buffer)?;
    map.fill()?;
    let markers: Vec<u64> = map
        .entries()
        .iter()
        .filter(|entry| entry.block_id() == COMMIT_BLOCK_ID)
        .map(|entry| entry.payload_offset())
        .collect();
    assert_eq!(markers.len() as u64, count, "one marker per transaction");
    Ok(Written { ends, markers })
}

/// Damages the payload of the newest `count` markers, as a page of each that
/// did not reach storage.
fn tear_newest_markers(path: &Path, written: &Written, count: usize) -> Vec<u8> {
    let mut bytes = std::fs::read(path).unwrap();
    for payload in written.markers.iter().rev().take(count) {
        bytes[*payload as usize + 5] ^= 0x40;
    }
    std::fs::write(path, &bytes).unwrap();
    bytes
}

type Open = fn(FormatSpec, &Path) -> varlit::Result<VarlitFile>;

const READERS: [(&str, Open); 3] = [
    ("open_readonly", |spec, path| {
        VarlitFile::open_readonly(spec, path)
    }),
    ("open_readonly_scan", |spec, path| {
        VarlitFile::open_readonly_scan(spec, path)
    }),
    ("open_readonly_lazy_or_scan", |spec, path| {
        VarlitFile::open_readonly_lazy_or_scan(spec, path)
    }),
];

const WRITERS: [(&str, Open); 2] = [
    ("open", |spec, path| VarlitFile::open(spec, path)),
    ("open_scan", |spec, path| VarlitFile::open_scan(spec, path)),
];

fn assert_refused_as_damage(name: &str, route: &str, result: varlit::Result<VarlitFile>) {
    match result {
        Err(Error::ChecksumMismatch { .. }) => {}
        Err(other) => panic!("{name}: {route}: {other:?}"),
        Ok(file) => panic!("{name}: {route}: opened with {:?}", tags(&file)),
    }
}

/// A writer open of a file whose newest `torn` markers are damaged leaves
/// the first `kept` transactions, cut exactly there, and keeps committing.
fn assert_writer_recovers(
    name: &str,
    spec: FormatSpec,
    path: &Path,
    written: &Written,
    kept: u64,
) -> varlit::Result<()> {
    let expected: Vec<u64> = (1..=kept).collect();
    let mut writer = VarlitFile::open(spec, path)?;
    assert_eq!(tags(&writer)?, expected, "{name}: writer open");
    let cut = if kept == 0 {
        None
    } else {
        Some(written.ends[kept as usize - 1])
    };
    if let Some(cut) = cut {
        assert_eq!(std::fs::metadata(path)?.len(), cut, "{name}: cut length");
    }
    writer.push(&sample(90))?;
    writer.commit_durable()?;
    drop(writer);
    let mut continued = expected;
    continued.push(90);
    for (route, open) in READERS {
        let file = open(spec, path)?;
        assert_eq!(tags(&file)?, continued, "{name}: {route} after a commit");
    }
    Ok(())
}

#[test]
fn a_short_run_of_torn_single_barrier_markers_is_walked_back() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    for torn in [1usize, 3, 15] {
        let name = format!("single-{torn}");
        let path = dir.path().join(&name);
        let written = write(Single::spec(), &path, true, 21)?;
        let bytes = tear_newest_markers(&path, &written, torn);
        let kept = 21 - torn as u64;
        let expected: Vec<u64> = (1..=kept).collect();
        for (route, open) in READERS {
            let file = open(Single::spec(), &path)?;
            assert_eq!(tags(&file)?, expected, "{name}: {route}");
            drop(file);
            assert!(std::fs::read(&path)? == bytes, "{name}: {route} wrote");
        }
        assert_writer_recovers(&name, Single::spec(), &path, &written, kept)?;
    }
    Ok(())
}

#[test]
fn a_long_run_of_torn_single_barrier_markers_is_refused_and_nothing_is_cut() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("single-long");
    let written = write(Single::spec(), &path, true, 21)?;
    let bytes = tear_newest_markers(&path, &written, 17);
    for (route, open) in READERS.iter().chain(WRITERS.iter()) {
        assert_refused_as_damage("single", route, open(Single::spec(), &path));
        assert!(
            std::fs::read(&path)? == bytes,
            "{route}: the refusal changed the file"
        );
    }
    // Asking again gives the same answer: the refusal did not move the file
    // closer to opening.
    for (route, open) in WRITERS {
        assert_refused_as_damage("single again", route, open(Single::spec(), &path));
    }
    assert!(std::fs::read(&path)? == bytes);
    Ok(())
}

#[test]
fn a_file_whose_every_single_barrier_marker_is_torn_commits_nothing() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("single-none");
    // No durable commit, so no marker is an anchor for another.
    let written = write(Single::spec(), &path, false, 3)?;
    let bytes = tear_newest_markers(&path, &written, 3);
    for (route, open) in READERS {
        let file = open(Single::spec(), &path)?;
        assert_eq!(tags(&file)?, Vec::<u64>::new(), "{route}");
        drop(file);
        assert!(std::fs::read(&path)? == bytes, "{route} wrote");
    }
    assert_writer_recovers("single-none", Single::spec(), &path, &written, 0)
}

#[test]
fn a_writer_walks_back_a_short_run_of_torn_markers() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    for (format, spec) in [("plain", Plain::spec()), ("mark-tail", mark_tail())] {
        for torn in [1usize, 3, 15] {
            let name = format!("{format}-{torn}");
            let path = dir.path().join(&name);
            let written = write(spec, &path, false, 21)?;
            tear_newest_markers(&path, &written, torn);
            assert_writer_recovers(&name, spec, &path, &written, 21 - torn as u64)?;
        }
    }
    Ok(())
}

#[test]
fn a_writer_refuses_a_long_run_of_torn_markers_and_cuts_nothing() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("plain-long");
    let written = write(Plain::spec(), &path, false, 21)?;
    let bytes = tear_newest_markers(&path, &written, 17);
    for (route, open) in WRITERS {
        assert_refused_as_damage("plain", route, open(Plain::spec(), &path));
        assert!(
            std::fs::read(&path)? == bytes,
            "{route}: the refusal changed the file"
        );
    }
    Ok(())
}

#[test]
fn a_mark_tail_writer_refuses_a_long_run_of_torn_markers_and_cuts_nothing() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mark-tail-long");
    let spec = mark_tail();
    let written = write(spec, &path, false, 21)?;
    let bytes = tear_newest_markers(&path, &written, 17);
    for (route, open) in WRITERS {
        assert_refused_as_damage("mark-tail", route, open(spec, &path));
        assert_eq!(
            std::fs::metadata(&path)?.len(),
            bytes.len() as u64,
            "{route}: the refusal cut the file"
        );
        assert!(
            std::fs::read(&path)? == bytes,
            "{route}: the refusal changed the file"
        );
    }
    Ok(())
}

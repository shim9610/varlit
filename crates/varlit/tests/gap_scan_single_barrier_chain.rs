//! A single-barrier marker summarises the records it commits.
//!
//! The marker carries a count and a checksum chain of every record since the
//! newest marker known durable. The other single-barrier tests damage a record
//! so that it no longer reads; here every record still frames and passes its
//! own checksum, but is not the record the marker summarised — what storage
//! leaves behind when it keeps the marker and returns an older page for a
//! record. Only the comparison against the marker can tell.
//!
//! The same cases run on a big-endian format and on formats that write a
//! segment or a digest behind each commit point, where the walk from the
//! durable anchor has to step over those records.

use std::path::Path;

use varlit::__private::COMMIT_BLOCK_ID;
use varlit::{FormatSpec, VarlitBlock, VarlitFile, varlit_format};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "variable")]
struct Sample {
    #[varlit(field_id = 1)]
    tag: u64,
    #[varlit(field_id = 2)]
    body: Vec<u8>,
}

varlit_format! {
    struct Little {
        magic: b"GSBARR01";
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
    struct Big {
        magic: b"GSBARR02";
        version: 1;
        endian: big;
        schema_hash: computed;
        integrity: crc32_with_header;
        recovery: truncate_tail;
        index: [scan_on_open, block_offset_chain];
        commit: transaction_marker(explicit, single_barrier);
        blocks: [Sample];
    }
}

fn with_segments() -> FormatSpec {
    Little::spec().with_index_policy(Little::spec().index_policy().with_segment_on_flush(true))
}

fn with_digest() -> FormatSpec {
    Little::spec().with_index_policy(
        Little::spec()
            .index_policy()
            .with_open_digest_on_flush(true),
    )
}

fn specs() -> [(&'static str, FormatSpec); 4] {
    [
        ("little", Little::spec()),
        ("big", Big::spec()),
        ("segments", with_segments()),
        ("digest", with_digest()),
    ]
}

fn sample(tag: u64) -> Sample {
    Sample {
        tag,
        // Every record has the same length, so one can stand in for another.
        body: vec![tag as u8; 700],
    }
}

/// Every sample's tag, oldest first, through the block chain, which every
/// open route serves.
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

#[derive(Clone, Copy)]
enum End {
    /// `commit_durable`: the marker follows a completed storage barrier.
    Durable,
    /// `commit`: a marker with no barrier of its own.
    Plain,
}

/// What a written file looks like, for the tests to aim at.
struct Written {
    /// `[start, end)` of each sample's whole record, by tag.
    samples: Vec<(u64, std::ops::Range<usize>)>,
    /// The file length after each transaction.
    ends: Vec<u64>,
    /// Where the first record starts; the header before it is the writer's
    /// to update.
    log_start: usize,
}

impl Written {
    fn record(&self, tag: u64) -> std::ops::Range<usize> {
        self.samples
            .iter()
            .find(|(sample, _)| *sample == tag)
            .map(|(_, range)| range.clone())
            .expect("a sample with that tag")
    }
}

/// Writes one transaction per element of `plan`: its samples, then its end.
fn write(spec: FormatSpec, path: &Path, plan: &[(&[u64], End)]) -> varlit::Result<Written> {
    let mut file = VarlitFile::create(spec, path)?;
    let mut starts = Vec::new();
    let mut ends = Vec::new();
    for (transaction, end) in plan {
        for &tag in *transaction {
            starts.push((tag, file.push_info(&sample(tag))?.record_offset));
        }
        match end {
            End::Durable => file.commit_durable().map(drop)?,
            End::Plain => file.commit().map(drop)?,
        }
        ends.push(std::fs::metadata(path)?.len());
    }
    drop(file);
    // Where each record ends is where the next record of any kind starts.
    let reader = VarlitFile::open_readonly(spec, path)?;
    let mut buffer = Vec::new();
    let mut map = reader.record_map(&mut buffer)?;
    map.fill()?;
    let offsets: Vec<u64> = map
        .entries()
        .iter()
        .map(|entry| entry.record_offset())
        .collect();
    let samples = starts
        .into_iter()
        .map(|(tag, start)| {
            let end = offsets
                .iter()
                .copied()
                .find(|offset| *offset > start)
                .expect("a marker follows every sample");
            (tag, start as usize..end as usize)
        })
        .collect();
    Ok(Written {
        samples,
        ends,
        log_start: offsets[0] as usize,
    })
}

/// Checks what every open route shows of the file, that no read-only open
/// writes, that a writer open leaves exactly `cut_len` bytes, and that the
/// file it leaves takes another commit.
fn every_route_reads(
    name: &str,
    spec: FormatSpec,
    path: &Path,
    expected: &[u64],
    written: &Written,
    cut_len: u64,
) -> varlit::Result<()> {
    let before = std::fs::read(path)?;
    type Open = fn(FormatSpec, &Path) -> varlit::Result<VarlitFile>;
    let readers: [(&str, Open); 3] = [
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
    for (route, open) in readers {
        let file = open(spec, path)?;
        assert_eq!(tags(&file)?, expected, "{name}: {route}");
        drop(file);
        assert!(std::fs::read(path)? == before, "{name}: {route} wrote");
    }

    let mut writer = VarlitFile::open(spec, path)?;
    assert_eq!(tags(&writer)?, expected, "{name}: writer open");
    assert_eq!(
        std::fs::metadata(path)?.len(),
        cut_len,
        "{name}: where the writer open ended the file"
    );
    assert!(
        std::fs::read(path)?[written.log_start..] == before[written.log_start..cut_len as usize],
        "{name}: the writer open changed a record it kept"
    );
    writer.push(&sample(40))?;
    writer.commit_durable()?;
    drop(writer);

    let mut continued = expected.to_vec();
    continued.push(40);
    for (route, open) in readers {
        let file = open(spec, path)?;
        assert_eq!(tags(&file)?, continued, "{name}: {route} after a commit");
        file.verify_all()?;
    }
    Ok(())
}

/// Once a barrier covered the marker, records it did not count are damage:
/// they would read as values, so every route refuses the file as it is.
fn every_route_refuses(name: &str, spec: FormatSpec, path: &Path) -> varlit::Result<()> {
    let before = std::fs::read(path)?;
    type Open = fn(FormatSpec, &Path) -> varlit::Result<VarlitFile>;
    let opens: [(&str, Open); 7] = [
        ("open_readonly", |spec, path| {
            VarlitFile::open_readonly(spec, path)
        }),
        ("open_readonly_scan", |spec, path| {
            VarlitFile::open_readonly_scan(spec, path)
        }),
        ("open_readonly_lazy", |spec, path| {
            VarlitFile::open_readonly_lazy(spec, path)
        }),
        ("open_readonly_lazy_or_scan", |spec, path| {
            VarlitFile::open_readonly_lazy_or_scan(spec, path)
        }),
        ("open", |spec, path| VarlitFile::open(spec, path)),
        ("open_lazy_or_scan", |spec, path| {
            VarlitFile::open_lazy_or_scan(spec, path)
        }),
        ("open_recover", |spec, path| {
            VarlitFile::open_recover(spec, path)
        }),
    ];
    for (route, open) in opens {
        assert!(open(spec, path).is_err(), "{name}: {route} opened it");
        assert!(std::fs::read(path)? == before, "{name}: {route} wrote");
    }
    Ok(())
}

/// Replaces the record of `tag` with the record another file holds at the
/// same offset, the way storage that keeps a marker can return what the page
/// held before: a record of an earlier writer's transaction that was cut and
/// written over. It frames, carries the same sequence and passes its own
/// checksum; it is only not the record the marker counted.
fn put_stale_record(
    path: &Path,
    written: &Written,
    tag: u64,
    other: &Path,
    other_written: &Written,
    other_tag: u64,
) {
    let target = written.record(tag);
    let source = other_written.record(other_tag);
    assert_eq!(source, target, "the two records must occupy the same bytes");
    let stale = std::fs::read(other).unwrap()[source].to_vec();
    let mut bytes = std::fs::read(path).unwrap();
    assert!(
        bytes[target.clone()] != stale[..],
        "the stale record must differ"
    );
    bytes[target].copy_from_slice(&stale);
    std::fs::write(path, bytes).unwrap();
}

/// A durable transaction of tags 1 and 2, then two transactions without a
/// barrier of their own, holding `first` and `second`.
fn write_three(
    spec: FormatSpec,
    path: &Path,
    first: &[u64],
    second: &[u64],
) -> varlit::Result<Written> {
    write(
        spec,
        path,
        &[
            (&[1, 2], End::Durable),
            (first, End::Plain),
            (second, End::Plain),
        ],
    )
}

#[test]
fn an_intact_file_keeps_every_commit_on_every_route() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    for (name, spec) in specs() {
        let path = dir.path().join(format!("intact-{name}"));
        // Two commits after the durable one: verifying the newest marker
        // walks from the durable anchor across the commit point between.
        let written = write_three(spec, &path, &[3, 4], &[5, 6])?;
        every_route_reads(
            name,
            spec,
            &path,
            &[1, 2, 3, 4, 5, 6],
            &written,
            written.ends[2],
        )?;
    }
    Ok(())
}

#[test]
fn a_stale_record_under_a_whole_marker_uncommits_the_transaction() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    for (name, spec) in specs() {
        let path = dir.path().join(format!("stale-{name}"));
        let other = dir.path().join(format!("stale-other-{name}"));
        for (end, durable) in [(End::Plain, false), (End::Durable, true)] {
            let plan = |tags: &'static [u64]| [(&[1u64, 2, 3][..], End::Durable), (tags, end)];
            let written = write(spec, &path, &plan(&[10, 11, 12]))?;
            let other_written = write(spec, &other, &plan(&[20, 21, 22]))?;
            put_stale_record(&path, &written, 11, &other, &other_written, 21);
            if durable {
                every_route_refuses(name, spec, &path)?;
            } else {
                every_route_reads(name, spec, &path, &[1, 2, 3], &written, written.ends[0])?;
            }
        }
    }
    Ok(())
}

#[test]
fn two_records_in_each_others_place_uncommit_the_transaction() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    for (name, spec) in specs() {
        let path = dir.path().join(format!("swapped-{name}"));
        for (end, durable) in [(End::Plain, false), (End::Durable, true)] {
            let written = write(
                spec,
                &path,
                &[(&[1, 2, 3], End::Durable), (&[10, 11, 12], end)],
            )?;
            // Same records, same count, the other order.
            let mut bytes = std::fs::read(&path).unwrap();
            let (first, second) = (written.record(10), written.record(11));
            let (a, b) = (
                bytes[first.clone()].to_vec(),
                bytes[second.clone()].to_vec(),
            );
            bytes[first].copy_from_slice(&b);
            bytes[second].copy_from_slice(&a);
            std::fs::write(&path, bytes).unwrap();
            if durable {
                every_route_refuses(name, spec, &path)?;
            } else {
                every_route_reads(name, spec, &path, &[1, 2, 3], &written, written.ends[0])?;
            }
        }
    }
    Ok(())
}

#[test]
fn a_stale_record_in_the_newest_transaction_keeps_the_commits_before_it() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    for (name, spec) in specs() {
        let path = dir.path().join(format!("stale-last-{name}"));
        let other = dir.path().join(format!("stale-last-other-{name}"));
        let written = write_three(spec, &path, &[3, 4], &[5, 6])?;
        let other_written = write_three(spec, &other, &[3, 4], &[25, 26])?;
        // The second transaction's marker names the same durable anchor and
        // its own records all arrived, so it stays a commit point; with a
        // segment or digest behind it, so does that record.
        put_stale_record(&path, &written, 6, &other, &other_written, 26);
        every_route_reads(name, spec, &path, &[1, 2, 3, 4], &written, written.ends[1])?;
    }
    Ok(())
}

#[test]
fn a_stale_record_in_an_earlier_transaction_takes_the_later_ones_with_it() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    for (name, spec) in specs() {
        let path = dir.path().join(format!("stale-middle-{name}"));
        let other = dir.path().join(format!("stale-middle-other-{name}"));
        let written = write_three(spec, &path, &[3, 4], &[5, 6])?;
        let other_written = write_three(spec, &other, &[23, 24], &[5, 6])?;
        // Nothing after the durable commit verifies once the first record
        // behind it is not the one written.
        put_stale_record(&path, &written, 3, &other, &other_written, 23);
        every_route_reads(name, spec, &path, &[1, 2], &written, written.ends[0])?;
    }
    Ok(())
}

/// The marker payload is the same bytes whatever the format's endianness:
/// the magic, then the anchor, which is all ones while no commit is durable.
#[test]
fn the_first_marker_names_no_anchor_in_either_endianness() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    for (name, spec) in [("little", Little::spec()), ("big", Big::spec())] {
        let path = dir.path().join(format!("anchor-{name}"));
        write(spec, &path, &[(&[1], End::Durable), (&[2], End::Durable)])?;
        let file = VarlitFile::open_readonly(spec, &path)?;
        let mut buffer = Vec::new();
        let mut map = file.record_map(&mut buffer)?;
        map.fill()?;
        let markers: Vec<_> = map
            .entries()
            .iter()
            .filter(|entry| entry.block_id() == COMMIT_BLOCK_ID)
            .cloned()
            .collect();
        assert_eq!(markers.len(), 2, "{name}");
        let mut payload = Vec::new();
        file.read_payload_into(&markers[0], &mut payload)?;
        assert_eq!(&payload[..4], b"VCM2", "{name}");
        assert_eq!(payload[4..12], [0xff; 8], "{name}: no anchor");
        file.read_payload_into(&markers[1], &mut payload)?;
        assert_eq!(&payload[..4], b"VCM2", "{name}");
        assert_eq!(
            u64::from_le_bytes(payload[4..12].try_into().unwrap()),
            markers[0].record_offset(),
            "{name}: the second marker's anchor is the first marker"
        );
    }
    Ok(())
}

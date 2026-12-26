//! `max_records` holds for an open that resumes at an anchor: the records the
//! anchor's summary counts are part of the file's count, although this open
//! did not frame them.

#![allow(deprecated)] // exercises the deprecated stream handles

use varlit::{
    AnchorPolicy, CommitPolicy, Error, FormatSpec, StreamOptions, VarlitBlock, VarlitFile,
    VarlitStreamWriter, varlit_format,
};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 20, version = 1, kind = "fixed")]
struct Tick {
    value: u64,
    other: u64,
}

varlit_format! {
    pub struct Anchored {
        magic: b"VANCLIM1";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        recovery: truncate_tail;
        index: [scan_on_open, block_offset_chain];
        commit: transaction_marker(on_flush);
        blocks: [Tick];
    }
}

varlit_format! {
    pub struct Streamed {
        magic: b"VANCLIM2";
        version: 1;
        endian: little;
        blocks: [Tick];
    }
}

const RECORDS: u64 = 6_000;
const LIMIT: u64 = 2_000;

fn spec() -> FormatSpec {
    Anchored::spec().with_anchors(AnchorPolicy::every(13, true))
}

fn limited(spec: FormatSpec) -> FormatSpec {
    spec.with_read_limits(spec.read_limits().with_max_records(LIMIT))
}

fn is_record_limit<T>(result: &varlit::Result<T>) -> bool {
    matches!(
        result,
        Err(Error::LimitExceeded {
            resource: "record count",
            ..
        })
    )
}

fn describe<T>(result: &varlit::Result<T>) -> String {
    match result {
        Ok(_) => "opened".to_owned(),
        Err(error) => format!("{error:?}"),
    }
}

#[test]
fn an_anchored_open_counts_the_records_before_its_anchor() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("limit.varlit");
    {
        let mut file = spec().create(&path)?;
        for i in 0..RECORDS {
            file.push(&Tick {
                value: i,
                other: !i,
            })?;
            if i % 97 == 0 {
                file.flush()?;
            }
        }
        file.flush()?;
    }
    // The file itself is sound and holds more than the limit.
    let whole = VarlitFile::open_readonly(spec(), &path)?;
    // Its count includes the commit markers between the ticks.
    let total = whole.record_count()?;
    assert!(total as u64 >= RECORDS);
    drop(whole);

    let tight = limited(spec());
    // A recovery open frames every record of the file: the reference.
    let scan = tight.open_recover(&path);
    assert!(is_record_limit(&scan), "{}", describe(&scan));
    drop(scan);
    // Every open that resumes at an anchor gives the same answer.
    let scanned = VarlitFile::open_readonly_scan(tight, &path);
    assert!(is_record_limit(&scanned), "count: {}", describe(&scanned));
    drop(scanned);
    let reader = VarlitFile::open_readonly(tight, &path);
    assert!(is_record_limit(&reader), "read-only: {}", describe(&reader));
    drop(reader);
    let writer = tight.open(&path);
    assert!(is_record_limit(&writer), "writer: {}", describe(&writer));
    drop(writer);
    // A limit the file fits is still met by every one of them.
    let roomy = spec().with_read_limits(spec().read_limits().with_max_records(4 * RECORDS));
    assert_eq!(
        VarlitFile::open_readonly(roomy, &path)?.record_count()?,
        total
    );
    drop(roomy.open(&path)?);
    Ok(())
}

/// A writer opened from its open digest frames no record but the ones after
/// the newest anchor, and learns the file's count from that anchor.
#[test]
fn a_lazy_writer_counts_the_records_before_its_anchor() -> varlit::Result<()> {
    let spec = spec().with_index_policy(spec().index_policy().with_open_digest_on_flush(true));
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("lazy.varlit");
    {
        let mut file = spec.create(&path)?;
        for i in 0..RECORDS {
            file.push(&Tick {
                value: i,
                other: !i,
            })?;
        }
        file.flush()?;
    }
    drop(VarlitFile::open_lazy(spec, &path)?);
    let lazy = VarlitFile::open_lazy(limited(spec), &path);
    assert!(is_record_limit(&lazy), "{}", describe(&lazy));
    Ok(())
}

#[test]
fn a_stream_writer_counts_the_records_before_its_anchor() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("limit.stream");
    let spec = Streamed::spec()
        .with_commit_policy(CommitPolicy::RecordFooter)
        .with_anchors(AnchorPolicy::every(13, true))
        .with_computed_schema_hash();
    {
        let mut writer = VarlitStreamWriter::create(spec, &path, StreamOptions::default())?;
        for i in 0..RECORDS {
            writer.push_info(&Tick {
                value: i,
                other: !i,
            })?;
        }
        writer.close()?;
    }
    let len = std::fs::metadata(&path)?.len();
    drop(VarlitStreamWriter::open(
        spec,
        &path,
        StreamOptions::default(),
    )?);

    let reopened = VarlitStreamWriter::open(limited(spec), &path, StreamOptions::default());
    assert!(is_record_limit(&reopened), "{}", describe(&reopened));
    drop(reopened);
    // A refused open leaves the file as it was.
    assert_eq!(std::fs::metadata(&path)?.len(), len);
    drop(VarlitStreamWriter::open(
        spec,
        &path,
        StreamOptions::default(),
    )?);
    Ok(())
}

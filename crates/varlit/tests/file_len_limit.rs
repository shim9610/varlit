//! `max_file_len` is the longest file a handle will open or write.
//!
//! The length is the logical one: the append log, without the anchors an
//! anchored file keeps between its records. Every open path refuses a longer
//! file, a writer refuses the append that would make the file longer, so it
//! never leaves a file it could not open again, and a follow refuses to adopt
//! a length past the limit.

#![allow(deprecated)] // exercises the deprecated stream handles

use varlit::{
    AnchorPolicy, CommitPolicy, Error, FormatSpec, StreamOptions, VarlitBlock, VarlitFile,
    VarlitStreamReader, VarlitStreamWriter, varlit_format,
};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 20, version = 1, kind = "fixed")]
struct Tick {
    value: u64,
    other: u64,
}

varlit_format! {
    pub struct Bounded {
        magic: b"VLENLIM1";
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
        magic: b"VLENLIM2";
        version: 1;
        endian: little;
        blocks: [Tick];
    }
}

fn spec() -> FormatSpec {
    // Unanchored, so the logical length is the length on disk.
    Bounded::spec().with_anchors(AnchorPolicy::NONE)
}

fn with_len(spec: FormatSpec, len: u64) -> FormatSpec {
    spec.with_read_limits(spec.read_limits().with_max_file_len(len))
}

fn tick(value: u64) -> Tick {
    Tick {
        value,
        other: !value,
    }
}

fn is_len_limit<T>(result: &varlit::Result<T>) -> bool {
    matches!(
        result,
        Err(Error::LimitExceeded {
            resource: "file length",
            ..
        })
    )
}

fn describe<T>(result: &varlit::Result<T>) -> String {
    match result {
        Ok(_) => "succeeded".to_owned(),
        Err(error) => format!("{error:?}"),
    }
}

macro_rules! assert_refused {
    ($what:literal, $result:expr) => {{
        let result = $result;
        assert!(is_len_limit(&result), "{}: {}", $what, describe(&result));
        drop(result);
    }};
}

fn write(spec: FormatSpec, path: &std::path::Path, records: u64) -> varlit::Result<u64> {
    let mut file = spec.create(path)?;
    for i in 0..records {
        file.push(&tick(i))?;
    }
    file.flush()?;
    drop(file);
    Ok(std::fs::metadata(path)?.len())
}

#[test]
fn every_open_refuses_a_file_longer_than_the_limit() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("long.varlit");
    let len = write(spec(), &path, 200)?;

    let short = with_len(spec(), len - 1);
    assert_refused!("writer", short.open(&path));
    assert_refused!("read-only", VarlitFile::open_readonly(short, &path));
    assert_refused!(
        "read-only scan",
        VarlitFile::open_readonly_scan(short, &path)
    );
    assert_refused!("recover", short.open_recover(&path));
    assert_refused!("reader", short.open_reader(&path));
    assert_eq!(std::fs::metadata(&path)?.len(), len);

    // A file exactly as long as the limit is inside it.
    let exact = with_len(spec(), len);
    drop(exact.open(&path)?);
    drop(VarlitFile::open_readonly(exact, &path)?);
    drop(exact.open_recover(&path)?);
    drop(exact.open_reader(&path)?);
    Ok(())
}

#[test]
fn lazy_opens_refuse_a_file_longer_than_the_limit() -> varlit::Result<()> {
    let spec = spec().with_index_policy(spec().index_policy().with_open_digest_on_flush(true));
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("lazy.varlit");
    let len = write(spec, &path, 200)?;
    drop(VarlitFile::open_lazy(with_len(spec, len), &path)?);
    drop(VarlitFile::open_readonly_lazy(with_len(spec, len), &path)?);

    let short = with_len(spec, len - 1);
    assert_refused!("lazy writer", VarlitFile::open_lazy(short, &path));
    assert_refused!("lazy reader", VarlitFile::open_readonly_lazy(short, &path));
    Ok(())
}

#[test]
fn a_writer_refuses_the_append_that_would_pass_the_limit() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("full.varlit");
    let len = write(spec(), &path, 10)?;
    // Room for a few records more, not for a hundred.
    let bounded = with_len(spec(), len + 1_000);
    let mut file = bounded.open(&path)?;
    let before = file.record_count()?;
    let mut pushed = 0usize;
    let refusal = loop {
        match file.push(&tick(1_000 + pushed as u64)) {
            Ok(_) => pushed += 1,
            Err(error) => break Err::<(), _>(error),
        }
        assert!(pushed < 100, "the limit never refused an append");
    };
    assert!(is_len_limit(&refusal), "{}", describe(&refusal));
    assert!(pushed > 0, "the fixture leaves room for one record");
    // What was admitted commits: the refusal came while the marker of this
    // flush still fitted.
    file.flush()?;
    drop(file);
    let after = std::fs::metadata(&path)?.len();
    assert!(after <= len + 1_000, "the file grew to {after}");

    // So the writer's own limit opens what it wrote, with every record.
    let file = bounded.open(&path)?;
    assert_eq!(
        file.record_count()?,
        before + pushed + 1,
        "every admitted record was committed, with the marker of its flush"
    );
    Ok(())
}

#[test]
fn a_follow_does_not_adopt_a_length_past_the_limit() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("grown.varlit");
    let mut writer = spec().create(&path)?;
    for i in 0..20 {
        writer.push(&tick(i))?;
    }
    writer.flush()?;
    let len = std::fs::metadata(&path)?.len();

    let tight = with_len(spec(), len + 100);
    let mut reader = VarlitFile::open_readonly(tight, &path)?;
    let held = reader.record_count()?;
    for i in 0..50 {
        writer.push(&tick(100 + i))?;
    }
    writer.flush()?;
    assert_refused!("a fresh open", VarlitFile::open_readonly(tight, &path));
    assert_refused!("follow", reader.follow());
    // The refused follow leaves the handle on the snapshot it had.
    assert_eq!(reader.record_count()?, held);
    Ok(())
}

#[test]
fn stream_handles_hold_the_limit() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("long.stream");
    let spec = Streamed::spec()
        .with_commit_policy(CommitPolicy::RecordFooter)
        .with_anchors(AnchorPolicy::NONE)
        .with_computed_schema_hash();
    {
        let mut writer = VarlitStreamWriter::create(spec, &path, StreamOptions::default())?;
        for i in 0..100 {
            writer.push_info(&tick(i))?;
        }
        writer.close()?;
    }
    let len = std::fs::metadata(&path)?.len();
    let short = with_len(spec, len - 1);
    assert_refused!(
        "stream writer",
        VarlitStreamWriter::open(short, &path, StreamOptions::default())
    );
    assert_refused!(
        "stream reader",
        VarlitStreamReader::open(short, &path, StreamOptions::default())
    );
    assert_eq!(std::fs::metadata(&path)?.len(), len);

    let bounded = with_len(spec, len + 100);
    drop(VarlitStreamReader::open(
        bounded,
        &path,
        StreamOptions::default(),
    )?);
    let mut writer = VarlitStreamWriter::open(bounded, &path, StreamOptions::default())?;
    let mut pushed = 0;
    let refusal = loop {
        match writer.push_info(&tick(pushed)) {
            Ok(_) => pushed += 1,
            Err(error) => break Err::<(), _>(error),
        }
        assert!(pushed < 100, "the limit never refused an append");
    };
    assert!(is_len_limit(&refusal), "{}", describe(&refusal));
    writer.close()?;
    assert!(std::fs::metadata(&path)?.len() <= len + 100);
    drop(VarlitStreamWriter::open(
        bounded,
        &path,
        StreamOptions::default(),
    )?);
    Ok(())
}

#[test]
fn a_create_refuses_a_file_that_could_not_hold_its_own_header() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("tiny.varlit");
    assert_refused!("create", with_len(spec(), 16).create(&path));
}

varlit_format! {
    pub format Ledger {
        magic: b"VLENLIM3";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        keyed_storage: in_place;
        blocks {
            variable Balance(id = 1, key = [account]) {
                account: u64,
                note: Vec<u8>,
            }
        }
    }
}

/// Keyed storage extends the file a block of pages at a time. The block that
/// does not fit is refused, the file stays within the limit, and what was
/// synced before is what a later open under the same limit reads.
#[test]
fn keyed_storage_stops_growing_at_the_limit() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("ledger.varlit");
    {
        let mut writer = Ledger::spec().create_writer(&path)?;
        writer.put_keyed(&Balance {
            account: 0,
            note: vec![1; 100],
        })?;
        writer.sync()?;
    }
    let len = std::fs::metadata(&path)?.len();
    // Room for a few more blocks of pages.
    let limit = len + 600_000;
    let bounded = with_len(Ledger::spec(), limit);
    let mut synced = 0u64;
    {
        let mut writer = bounded.open_writer(&path)?;
        let refusal = loop {
            let put = writer.put_keyed(&Balance {
                account: synced + 1,
                note: vec![7; 2_000],
            });
            match put.and_then(|_| writer.sync()) {
                Ok(_) => synced += 1,
                Err(error) => break Err::<(), _>(error),
            }
            assert!(synced < 10_000, "the limit never refused a put");
        };
        assert!(is_len_limit(&refusal), "{}", describe(&refusal));
        assert!(synced > 0);
    }
    assert!(std::fs::metadata(&path)?.len() <= limit);
    let reader = bounded.open_reader(&path)?;
    for account in [0, 1, synced] {
        let mut found = Balance {
            account: u64::MAX,
            note: Vec::new(),
        };
        assert!(
            reader.get_keyed(&account, &mut found)?,
            "account {account} was synced before the refusal"
        );
        assert_eq!(found.account, account);
    }
    Ok(())
}

//! `max_transaction_bytes`: a writer commits on its own once a transaction
//! holds the declared number of bytes, so a crash never leaves more than
//! about that much for the next open to cut, and the commit that closes the
//! transaction reports the pieces in its `CommitOutcome`.

use std::path::Path;

use varlit::{
    CommitOutcome, Error, FormatSpec, TransactionLimit, VarlitBlock, VarlitFile, varlit_format,
};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "variable")]
struct Sample {
    #[varlit(field_id = 1)]
    tag: u64,
    #[varlit(field_id = 2)]
    body: Vec<u8>,
}

/// About 1 KiB per record, so a 64 KiB limit commits every ~60 records.
const BODY: usize = 1000;
const LIMIT: u64 = 64 * 1024;

varlit_format! {
    struct Explicit {
        magic: b"TXLIMIT1"; version: 1; endian: little; schema_hash: computed;
        integrity: crc32; recovery: truncate_tail; index: [scan_on_open];
        commit: transaction_marker(explicit);
        max_transaction_bytes: 65536;
        blocks: [Sample];
    }
}

varlit_format! {
    struct SingleBarrier {
        magic: b"TXLIMIT2"; version: 1; endian: little; schema_hash: computed;
        integrity: crc32_with_header; recovery: truncate_tail; index: [scan_on_open];
        commit: transaction_marker(explicit, single_barrier);
        max_transaction_bytes: 65536;
        blocks: [Sample];
    }
}

varlit_format! {
    struct Linked {
        magic: b"TXLIMIT3"; version: 1; endian: little; schema_hash: computed;
        integrity: crc32; recovery: truncate_tail; index: [scan_on_open];
        commit: transaction_marker(explicit, linked);
        max_transaction_bytes: 65536;
        blocks: [Sample];
    }
}

varlit_format! {
    struct LinkedOnFlush {
        magic: b"TXLIMIT4"; version: 1; endian: little; schema_hash: computed;
        integrity: crc32; recovery: truncate_tail; index: [scan_on_open];
        commit: transaction_marker(on_flush, linked);
        max_transaction_bytes: 65536;
        blocks: [Sample];
    }
}

varlit_format! {
    struct Whole {
        magic: b"TXLIMIT5"; version: 1; endian: little; schema_hash: computed;
        integrity: crc32; recovery: truncate_tail; index: [scan_on_open];
        commit: transaction_marker(explicit, linked);
        max_transaction_bytes: inf;
        blocks: [Sample];
    }
}

varlit_format! {
    struct Default {
        magic: b"TXLIMIT6"; version: 1; endian: little; schema_hash: computed;
        integrity: crc32; recovery: truncate_tail; index: [scan_on_open];
        commit: transaction_marker(explicit);
        blocks: [Sample];
    }
}

fn sample(tag: u64) -> Sample {
    Sample {
        tag,
        body: vec![tag as u8; BODY],
    }
}

fn tags(spec: FormatSpec, path: &Path) -> varlit::Result<Vec<u64>> {
    let file = VarlitFile::open_readonly(spec, path)?;
    let mut out: Vec<Sample> = Vec::new();
    file.decode_blocks_into(&mut out)?;
    Ok(out.iter().map(|sample| sample.tag).collect())
}

fn len(path: &Path) -> u64 {
    std::fs::metadata(path).unwrap().len()
}

/// The formats whose explicit commits a dropped writer leaves uncommitted.
fn explicit_specs() -> [FormatSpec; 3] {
    [Explicit::spec(), SingleBarrier::spec(), Linked::spec()]
}

#[test]
fn the_declaration_reaches_the_spec() {
    assert_eq!(
        Explicit::spec().transaction_limit(),
        TransactionLimit::Bytes(LIMIT)
    );
    assert_eq!(
        Whole::spec().transaction_limit(),
        TransactionLimit::Unbounded
    );
    assert_eq!(
        Default::spec().transaction_limit(),
        TransactionLimit::DEFAULT
    );
    assert_eq!(
        TransactionLimit::DEFAULT.bytes(),
        Some(varlit::LINKED_COMMIT_BOUND)
    );
}

#[test]
fn a_limit_below_the_floor_is_refused() {
    let spec = Explicit::spec()
        .with_transaction_limit(TransactionLimit::Bytes(TransactionLimit::MIN_BYTES - 1));
    assert!(matches!(spec.validate(), Err(Error::InvalidFormatSpec(_))));
    let dir = tempfile::tempdir().unwrap();
    assert!(matches!(
        VarlitFile::create(spec, dir.path().join("a.vl")),
        Err(Error::InvalidFormatSpec(_))
    ));
}

#[test]
fn a_transaction_within_the_limit_is_committed_whole() -> varlit::Result<()> {
    for spec in explicit_specs() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.vl");
        let mut file = VarlitFile::create(spec, &path)?;
        for tag in 0..10 {
            file.push(&sample(tag))?;
        }
        let outcome = file.commit_durable()?;
        assert!(
            matches!(outcome, CommitOutcome::Committed(_)),
            "{outcome:?}"
        );
        assert_eq!(outcome.auto_commits(), 0);
        assert!(outcome.info().is_some_and(|info| info.committed));
    }
    Ok(())
}

#[test]
fn a_transaction_past_the_limit_is_committed_in_pieces_and_reported() -> varlit::Result<()> {
    for spec in explicit_specs() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.vl");
        let mut file = VarlitFile::create(spec, &path)?;
        // About 500 KiB: seven or eight pieces of 64 KiB.
        for tag in 0..500 {
            file.push(&sample(tag))?;
        }
        let outcome = file.commit_durable()?;
        let CommitOutcome::Split { last, auto_commits } = outcome else {
            panic!("expected a split transaction, got {outcome:?}");
        };
        assert!((6..=9).contains(&auto_commits), "{auto_commits}");
        assert!(last.committed);
        // The count belongs to that transaction: the next one starts at zero.
        file.push(&sample(500))?;
        assert!(matches!(
            file.commit_durable()?,
            CommitOutcome::Committed(_)
        ));
        drop(file);
        assert_eq!(tags(spec, &path)?, (0..=500).collect::<Vec<_>>());
    }
    Ok(())
}

#[test]
fn a_crash_leaves_at_most_about_the_limit_to_cut() -> varlit::Result<()> {
    for spec in explicit_specs() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.vl");
        let mut file = VarlitFile::create(spec, &path)?;
        file.push(&sample(0))?;
        file.commit_durable()?;
        for tag in 1..1000 {
            file.push(&sample(tag))?;
        }
        // No commit: the writer goes away as a crash would leave it.
        drop(file);
        let before = len(&path);
        drop(VarlitFile::open(spec, &path)?);
        let cut = before - len(&path);
        assert!(
            cut <= LIMIT + 2 * BODY as u64,
            "{spec:?} cut {cut} bytes, more than the limit"
        );
        // What the writer committed on its own survived; only the last piece
        // was cut.
        let kept = tags(spec, &path)?;
        assert!(kept.len() > 900, "{}", kept.len());
        assert_eq!(kept, (0..kept.len() as u64).collect::<Vec<_>>());
    }
    Ok(())
}

#[test]
fn an_unbounded_transaction_stays_whole() -> varlit::Result<()> {
    let spec = Whole::spec();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.vl");
    let mut file = VarlitFile::create(spec, &path)?;
    file.push(&sample(0))?;
    file.commit_durable()?;
    for tag in 1..1000 {
        file.push(&sample(tag))?;
    }
    drop(file);
    drop(VarlitFile::open(spec, &path)?);
    assert_eq!(tags(spec, &path)?, [0]);

    let mut file = VarlitFile::open(spec, &path)?;
    for tag in 1..1000 {
        file.push(&sample(tag))?;
    }
    assert!(matches!(
        file.commit_durable()?,
        CommitOutcome::Committed(_)
    ));
    Ok(())
}

#[test]
fn a_batch_is_committed_in_pieces_before_it_passes_the_limit() -> varlit::Result<()> {
    for spec in explicit_specs() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.vl");
        let mut file = VarlitFile::create(spec, &path)?;
        let values: Vec<Sample> = (0..500).map(sample).collect();
        // A 256 KiB staging buffer: larger than the limit, so the check
        // between staged records is what keeps the pieces small.
        let mut buffer = vec![0u8; 256 * 1024];
        file.push_batch::<Sample, _>(&values, &mut buffer)
            .map_err(|error| error.source)?;
        let outcome = file.commit_durable()?;
        assert!(outcome.auto_commits() >= 6, "{outcome:?}");
        drop(file);
        assert_eq!(tags(spec, &path)?, (0..500).collect::<Vec<_>>());
    }
    Ok(())
}

#[test]
fn an_explicit_sync_commits_nothing_and_the_next_commit_reports_the_pieces() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.vl");
    let mut file = VarlitFile::create(Linked::spec(), &path)?;
    for tag in 0..200 {
        file.push(&sample(tag))?;
    }
    assert_eq!(file.sync()?, CommitOutcome::NotCommitted);
    let outcome = file.commit()?;
    assert!(outcome.auto_commits() >= 2, "{outcome:?}");
    Ok(())
}

#[test]
fn an_on_flush_sync_reports_the_pieces_it_closes() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.vl");
    let mut file = VarlitFile::create(LinkedOnFlush::spec(), &path)?;
    for tag in 0..200 {
        file.push(&sample(tag))?;
    }
    let outcome = file.sync()?;
    assert!(outcome.auto_commits() >= 2, "{outcome:?}");
    assert!(outcome.info().is_some());
    // Nothing new: the sync commits nothing more.
    assert_eq!(file.sync()?, CommitOutcome::NotCommitted);
    Ok(())
}

/// A linked writer open checks only `LINKED_COMMIT_BOUND` past the published
/// end and cuts the rest, so a linked writer's own commits are durable: a
/// crash after a transaction three times the bound still cuts only the last
/// piece, and readers see the pieces before the transaction closes.
#[test]
fn a_linked_transaction_past_the_open_bound_is_committed_durably() -> varlit::Result<()> {
    for spec in [Linked::spec(), LinkedOnFlush::spec()] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.vl");
        let mut file = VarlitFile::create(spec, &path)?;
        file.push(&sample(0))?;
        file.commit_durable()?;
        let records = 3 * varlit::LINKED_COMMIT_BOUND / BODY as u64;
        for tag in 1..records {
            file.push(&sample(tag))?;
        }
        assert!(tags(spec, &path)?.len() as u64 > records - 2 * LIMIT / BODY as u64);
        drop(file);
        let before = len(&path);
        drop(VarlitFile::open(spec, &path)?);
        let cut = before - len(&path);
        assert!(
            cut <= LIMIT + 2 * BODY as u64,
            "{spec:?} cut {cut} bytes, more than the limit"
        );
        let kept = tags(spec, &path)?;
        assert!(kept.len() as u64 > records - 2 * LIMIT / BODY as u64);
        assert_eq!(kept, (0..kept.len() as u64).collect::<Vec<_>>());
    }
    Ok(())
}

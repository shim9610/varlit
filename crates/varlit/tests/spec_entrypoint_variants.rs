//! The `FormatSpec` entry points come in families: a base form and its
//! `_with_limits`, `_with_resource_limits` and `_trusted_unbounded` variants.
//! Each variant must do what the base form does on a valid file, and differ
//! only in how the limits it is given combine with the spec's:
//!
//! - `_with_limits` tightens: it can lower a declared ceiling, never raise it.
//! - `_with_resource_limits` overlays: the given ceilings replace the spec's.
//! - `_trusted_unbounded` is the only route that accepts an unbounded spec.
//!
//! The fixture is a file of three records, so a record-count ceiling of two
//! refuses it and a ceiling of ten does not.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;

use varlit::{
    Error, FormatSpec, MatrixDimensions, MatrixKey, ReadLimit, ReadLimits, RecoveryPolicy,
    VarlitBlock, VarlitEmpty, VarlitFile, varlit_format,
};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 5, version = 1, kind = "fixed")]
struct Reading {
    value: u64,
}

varlit_format! {
    pub struct Log {
        magic: b"SPECVAR1";
        version: 1;
        endian: little;
        blocks: [Reading];
    }
}

varlit_format! {
    pub format Grid {
        magic: b"SPECVMX1";
        version: 1;
        dims { row: u32, col: u32, }
        commit: cell_bitmap { keyspace = [row, col]; categories = [data]; };
        blocks {
            matrix Cell(id = 1, dims = [row, col], category = data) { value: u64, }
        }
    }
}

const RECORDS: u64 = 3;

fn two_records() -> ReadLimits {
    ReadLimits::missing().with_max_records(2)
}

fn ten_records() -> ReadLimits {
    ReadLimits::missing().with_max_records(10)
}

/// A spec whose declared ceiling refuses the fixture.
fn tight() -> FormatSpec {
    Log::spec().with_read_limits(two_records())
}

fn unbounded() -> FormatSpec {
    Log::spec().with_read_limits(ReadLimits::trusted_unbounded())
}

fn recovering(spec: FormatSpec) -> FormatSpec {
    spec.with_recovery_policy(RecoveryPolicy::TruncateTail)
}

fn write_fixture(path: &Path) -> varlit::Result<()> {
    let mut file = Log::spec().create(path)?;
    for value in 0..RECORDS {
        file.push(&Reading { value })?;
    }
    file.sync()?;
    Ok(())
}

fn values(file: &VarlitFile) -> varlit::Result<Vec<u64>> {
    let mut entries = Vec::new();
    file.block_entries_into::<Reading>(&mut entries)?;
    let mut scratch = Vec::new();
    let mut out = Vec::new();
    for entry in &entries {
        let mut reading = Reading::empty();
        file.decode_block_into(entry, &mut scratch, &mut reading)?;
        out.push(reading.value);
    }
    Ok(out)
}

fn assert_record_limit<T>(result: varlit::Result<T>, what: &str) {
    match result {
        Err(Error::LimitExceeded {
            resource: "record count",
            actual,
            limit: 2,
        }) => assert_eq!(actual, RECORDS, "{what}"),
        Err(other) => panic!("{what}: expected the record-count limit, got {other:?}"),
        Ok(_) => panic!("{what}: opened past a record-count ceiling of 2"),
    }
}

fn assert_needs_trusted_api<T>(result: varlit::Result<T>, what: &str) {
    assert!(
        matches!(
            result,
            Err(Error::TrustedUnboundedRequiresExplicitApi { .. })
        ),
        "{what}: an ordinary entry point accepted an unbounded spec"
    );
}

/// Appends four bytes that start a record header and stop: a torn tail.
fn tear_tail(path: &Path) -> varlit::Result<u64> {
    let committed = std::fs::metadata(path)?.len();
    OpenOptions::new()
        .append(true)
        .open(path)?
        .write_all(&[1, 2, 3, 4])?;
    Ok(committed)
}

#[test]
fn open_variants_read_the_same_records_and_combine_limits() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("open.varlit");
    write_fixture(&path)?;
    let expected: Vec<u64> = (0..RECORDS).collect();

    assert_record_limit(tight().open(&path), "open");
    assert_record_limit(
        Log::spec().open_with_limits(&path, two_records()),
        "open_with_limits",
    );
    // Tightening never raises the spec's own ceiling.
    assert_record_limit(
        tight().open_with_limits(&path, ten_records()),
        "open_with_limits(raise)",
    );
    assert_eq!(
        values(&Log::spec().open_with_limits(&path, ten_records())?)?,
        expected
    );
    // An overlay replaces it.
    assert_eq!(
        values(&tight().open_with_resource_limits(&path, ten_records())?)?,
        expected
    );
    assert_record_limit(
        Log::spec().open_with_resource_limits(&path, two_records()),
        "open_with_resource_limits",
    );
    assert_needs_trusted_api(unbounded().open(&path), "open");
    assert_eq!(
        values(&unbounded().open_trusted_unbounded(&path)?)?,
        expected
    );

    // The writer family.
    assert_record_limit(
        Log::spec().open_writer_with_limits(&path, two_records()),
        "open_writer_with_limits",
    );
    let writer = Log::spec().open_writer_with_limits(&path, ten_records())?;
    assert_eq!(values(writer.file())?, expected);
    drop(writer);
    assert_needs_trusted_api(unbounded().open_writer(&path), "open_writer");
    let mut writer = unbounded().open_writer_trusted_unbounded(&path)?;
    assert_eq!(values(writer.file())?, expected);
    // The trusted writer is a working writer.
    writer.push(&Reading { value: 99 })?;
    writer.sync()?;
    drop(writer);

    // The read-only family.
    assert_needs_trusted_api(unbounded().open_readonly(&path), "open_readonly");
    let readonly = unbounded().open_readonly_trusted_unbounded(&path)?;
    assert_eq!(values(&readonly)?, vec![0, 1, 2, 99]);
    Ok(())
}

#[test]
fn create_variants_make_working_files_that_carry_their_limits() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("create.varlit");

    // `_with_limits` and `_with_resource_limits` creates keep the limit they
    // were given on the handle's spec.
    let file = Log::spec().create_with_limits(&path, two_records())?;
    assert_eq!(file.spec().read_limits().max_records, ReadLimit::Finite(2));
    drop(file);
    let file = tight().create_with_limits(&path, ten_records())?;
    assert_eq!(
        file.spec().read_limits().max_records,
        ReadLimit::Finite(2),
        "tightening keeps the lower ceiling"
    );
    drop(file);
    let mut file = tight().create_with_resource_limits(&path, ten_records())?;
    assert_eq!(
        file.spec().read_limits().max_records,
        ReadLimit::Finite(10),
        "an overlay replaces the ceiling"
    );
    for value in 0..RECORDS {
        file.push(&Reading { value })?;
    }
    file.sync()?;
    drop(file);
    assert_eq!(values(&Log::spec().open(&path)?)?, vec![0, 1, 2]);

    let writer = tight().create_writer_with_resource_limits(&path, ten_records())?;
    assert_eq!(
        writer.spec().read_limits().max_records,
        ReadLimit::Finite(10)
    );
    drop(writer);

    assert_needs_trusted_api(unbounded().create(&path), "create");
    assert_needs_trusted_api(unbounded().create_writer(&path), "create_writer");
    let mut writer = unbounded().create_writer_trusted_unbounded(&path)?;
    writer.push(&Reading { value: 7 })?;
    writer.sync()?;
    drop(writer);
    assert_eq!(values(&Log::spec().open(&path)?)?, vec![7]);

    // create_new refuses an existing path instead of truncating it.
    match varlit::VarlitWriter::create_new(Log::spec(), &path) {
        Err(Error::Io(error)) => assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists),
        other => panic!("expected AlreadyExists, got {other:?}"),
    }
    assert_eq!(values(&Log::spec().open(&path)?)?, vec![7]);
    let fresh = dir.path().join("fresh.varlit");
    let mut writer = varlit::VarlitWriter::create_new(Log::spec(), &fresh)?;
    writer.push(&Reading { value: 8 })?;
    writer.sync()?;
    drop(writer);
    assert_eq!(values(&Log::spec().open(&fresh)?)?, vec![8]);
    Ok(())
}

#[test]
fn create_with_dims_variants_make_working_matrices() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let dims = || MatrixDimensions::from_pairs([("row", 2), ("col", 2)]);
    let limits = ReadLimits::missing().with_max_matrix_cells(100);
    let grid_unbounded = Grid::spec().with_read_limits(ReadLimits::trusted_unbounded());
    let key = MatrixKey::new(1, 1);

    type Create = fn(&Path, MatrixDimensions, ReadLimits) -> varlit::Result<VarlitFile>;
    let files: [(&str, Create); 3] = [
        ("create_with_dims_and_limits", |p, d, l| {
            Grid::spec().create_with_dims_and_limits(p, d, l)
        }),
        ("create_with_dims_and_resource_limits", |p, d, l| {
            Grid::spec().create_with_dims_and_resource_limits(p, d, l)
        }),
        ("create_with_dims_trusted_unbounded", |p, d, _| {
            Grid::spec()
                .with_read_limits(ReadLimits::trusted_unbounded())
                .create_with_dims_trusted_unbounded(p, d)
        }),
    ];
    for (name, create) in files {
        let path = dir.path().join(format!("{name}.varlit"));
        let mut file = create(&path, dims(), limits)?;
        file.write_matrix_cell(key, &Cell { value: 41 })?;
        file.commit_matrix_cell::<Cell>(key)?;
        file.sync()?;
        drop(file);
        let reader = Grid::spec().open_reader(&path)?;
        let mut cell = Cell::empty();
        reader.read_matrix_cell::<Cell>(key, &mut cell)?;
        assert_eq!(cell, Cell { value: 41 }, "{name}");
    }

    type CreateWriter =
        fn(&Path, MatrixDimensions, ReadLimits) -> varlit::Result<varlit::VarlitWriter>;
    let writers: [(&str, CreateWriter); 3] = [
        ("create_writer_with_dims_and_limits", |p, d, l| {
            Grid::spec().create_writer_with_dims_and_limits(p, d, l)
        }),
        ("create_writer_with_dims_and_resource_limits", |p, d, l| {
            Grid::spec().create_writer_with_dims_and_resource_limits(p, d, l)
        }),
        ("create_writer_with_dims_trusted_unbounded", |p, d, _| {
            Grid::spec()
                .with_read_limits(ReadLimits::trusted_unbounded())
                .create_writer_with_dims_trusted_unbounded(p, d)
        }),
    ];
    for (name, create) in writers {
        let path = dir.path().join(format!("{name}.varlit"));
        let mut writer = create(&path, dims(), limits)?;
        writer.write_matrix_cell(key, &Cell { value: 42 })?;
        writer.commit_matrix_cell::<Cell>(key)?;
        writer.sync()?;
        drop(writer);
        let reader = Grid::spec().open_reader(&path)?;
        let mut cell = Cell::empty();
        reader.read_matrix_cell::<Cell>(key, &mut cell)?;
        assert_eq!(cell, Cell { value: 42 }, "{name}");
    }

    // The limit given at create is the one the handle carries.
    let path = dir.path().join("limited.varlit");
    let file = Grid::spec().create_with_dims_and_limits(&path, dims(), limits)?;
    assert_eq!(
        file.spec().read_limits().max_matrix_cells,
        ReadLimit::Finite(100)
    );
    drop(file);
    let path = dir.path().join("refused.varlit");
    assert_needs_trusted_api(
        grid_unbounded.create_with_dims(&path, dims()),
        "create_with_dims",
    );
    assert_needs_trusted_api(
        grid_unbounded.create_writer_with_dims(&path, dims()),
        "create_writer_with_dims",
    );
    Ok(())
}

/// Every recover variant truncates a torn tail back to the committed end and
/// keeps every committed record; a limit the file exceeds is refused.
#[test]
fn recover_variants_truncate_a_torn_tail_and_keep_committed_records() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let expected: Vec<u64> = (0..RECORDS).collect();

    type Recover = fn(&Path) -> varlit::Result<(Vec<u64>, Option<varlit::RecoveryReport>)>;
    let recovers: [(&str, Recover); 14] = [
        ("open_recover_with_limits", |p| {
            let f = recovering(Log::spec()).open_recover_with_limits(p, ten_records())?;
            Ok((values(&f)?, None))
        }),
        ("open_recover_with_resource_limits", |p| {
            let f = recovering(tight()).open_recover_with_resource_limits(p, ten_records())?;
            Ok((values(&f)?, None))
        }),
        ("open_recover_trusted_unbounded", |p| {
            let f = recovering(unbounded()).open_recover_trusted_unbounded(p)?;
            Ok((values(&f)?, None))
        }),
        ("open_recover_writer", |p| {
            let w = recovering(Log::spec()).open_recover_writer(p)?;
            Ok((values(w.file())?, None))
        }),
        ("open_recover_writer_with_limits", |p| {
            let w = recovering(Log::spec()).open_recover_writer_with_limits(p, ten_records())?;
            Ok((values(w.file())?, None))
        }),
        ("open_recover_writer_with_resource_limits", |p| {
            let w =
                recovering(tight()).open_recover_writer_with_resource_limits(p, ten_records())?;
            Ok((values(w.file())?, None))
        }),
        ("open_recover_writer_trusted_unbounded", |p| {
            let w = recovering(unbounded()).open_recover_writer_trusted_unbounded(p)?;
            Ok((values(w.file())?, None))
        }),
        ("open_recover_with_report_and_limits", |p| {
            let (f, r) =
                recovering(Log::spec()).open_recover_with_report_and_limits(p, ten_records())?;
            Ok((values(&f)?, Some(r)))
        }),
        ("open_recover_with_report_and_resource_limits", |p| {
            let (f, r) = recovering(tight())
                .open_recover_with_report_and_resource_limits(p, ten_records())?;
            Ok((values(&f)?, Some(r)))
        }),
        ("open_recover_with_report_trusted_unbounded", |p| {
            let (f, r) = recovering(unbounded()).open_recover_with_report_trusted_unbounded(p)?;
            Ok((values(&f)?, Some(r)))
        }),
        ("open_recover_writer_with_report", |p| {
            let (w, r) = recovering(Log::spec()).open_recover_writer_with_report(p)?;
            Ok((values(w.file())?, Some(r)))
        }),
        ("open_recover_writer_with_report_and_limits", |p| {
            let (w, r) = recovering(Log::spec())
                .open_recover_writer_with_report_and_limits(p, ten_records())?;
            Ok((values(w.file())?, Some(r)))
        }),
        ("open_recover_writer_with_report_and_resource_limits", |p| {
            let (w, r) = recovering(tight())
                .open_recover_writer_with_report_and_resource_limits(p, ten_records())?;
            Ok((values(w.file())?, Some(r)))
        }),
        ("open_recover_writer_with_report_trusted_unbounded", |p| {
            let (w, r) =
                recovering(unbounded()).open_recover_writer_with_report_trusted_unbounded(p)?;
            Ok((values(w.file())?, Some(r)))
        }),
    ];
    for (name, recover) in recovers {
        let path = dir.path().join(format!("{name}.varlit"));
        write_fixture(&path)?;
        let committed = tear_tail(&path)?;
        assert!(
            matches!(Log::spec().open(&path), Err(Error::CorruptTail { .. })),
            "{name}: the fixture must have a torn tail"
        );
        let (read, report) = recover(&path)?;
        assert_eq!(read, expected, "{name}: committed records are kept");
        assert_eq!(
            std::fs::metadata(&path)?.len(),
            committed,
            "{name}: the torn bytes are cut off"
        );
        if let Some(report) = report {
            assert_eq!(report.original_len, committed + 4, "{name}");
            assert_eq!(report.recovered_len, committed, "{name}");
            assert_eq!(report.records_preserved, RECORDS as usize, "{name}");
        }
        // After recovery the file opens strictly.
        assert_eq!(values(&Log::spec().open(&path)?)?, expected, "{name}");
    }

    // A recover writer is a working writer: it appends after the cut.
    let path = dir.path().join("recover_then_append.varlit");
    write_fixture(&path)?;
    tear_tail(&path)?;
    let mut writer = recovering(Log::spec()).open_recover_writer(&path)?;
    writer.push(&Reading { value: 3 })?;
    writer.sync()?;
    drop(writer);
    assert_eq!(values(&Log::spec().open(&path)?)?, vec![0, 1, 2, 3]);

    // Limits and trust are checked on the recover routes as on the others.
    let path = dir.path().join("recover_refused.varlit");
    write_fixture(&path)?;
    let committed = tear_tail(&path)?;
    assert_record_limit(
        recovering(Log::spec()).open_recover_with_limits(&path, two_records()),
        "open_recover_with_limits",
    );
    assert_record_limit(
        recovering(Log::spec()).open_recover_writer_with_resource_limits(&path, two_records()),
        "open_recover_writer_with_resource_limits",
    );
    assert_record_limit(
        recovering(tight()).open_recover_with_report_and_limits(&path, ten_records()),
        "open_recover_with_report_and_limits",
    );
    assert_needs_trusted_api(recovering(unbounded()).open_recover(&path), "open_recover");
    assert_needs_trusted_api(
        recovering(unbounded()).open_recover_writer(&path),
        "open_recover_writer",
    );
    assert_eq!(
        std::fs::metadata(&path)?.len(),
        committed + 4,
        "a refused recovery leaves the file as it was"
    );
    Ok(())
}

/// A crash after the file grew but before the appended bytes reached the disk
/// leaves zeros where records should be - a whole header's worth or more,
/// unlike the four bytes above. They are a torn tail like any other: a strict
/// open refuses them as one, a reader stops before them, and recovery cuts
/// them and keeps every record.
#[test]
fn a_zero_filled_tail_is_a_torn_tail() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let expected: Vec<u64> = (0..RECORDS).collect();
    for zeros in [32usize, 40, 4096] {
        let path = dir.path().join(format!("zeros_{zeros}.varlit"));
        write_fixture(&path)?;
        let committed = std::fs::metadata(&path)?.len();
        OpenOptions::new()
            .append(true)
            .open(&path)?
            .write_all(&vec![0; zeros])?;

        assert!(
            matches!(
                Log::spec().open(&path),
                Err(Error::CorruptTail { offset }) if offset == committed
            ),
            "{zeros}: a strict open refuses the zeros as a torn tail"
        );
        assert_eq!(
            values(&Log::spec().open_readonly(&path)?)?,
            expected,
            "{zeros}"
        );

        let (writer, report) = recovering(Log::spec()).open_recover_writer_with_report(&path)?;
        assert_eq!(values(writer.file())?, expected, "{zeros}");
        assert_eq!(report.recovered_len, committed, "{zeros}");
        assert_eq!(report.records_preserved, RECORDS as usize, "{zeros}");
        drop(writer);
        assert_eq!(std::fs::metadata(&path)?.len(), committed, "{zeros}");
        assert_eq!(values(&Log::spec().open(&path)?)?, expected, "{zeros}");
    }
    Ok(())
}

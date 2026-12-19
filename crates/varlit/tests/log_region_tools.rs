//! What the checks around the library know of a file with a shared log
//! region (`log_storage: region`, experimental): `diagnose_file`,
//! `check_file`, the self-test, `verify_all` on damaged records, a reader's
//! `follow`, and the refusals a region file answers.
//!
//! Damage is made on real files. A region's tail entry and next sequence
//! are published through the matrix's ring and reach their place in the
//! metadata record only when the ring is checkpointed, so the files whose
//! tail entry is damaged are written until that has happened
//! ([`settled`]).

use varlit::{
    DiagnosticDomain, DiagnosticSeverity, Error, FileCheckStatus, FormatDiagnostics, MatrixKey,
    RecordIndexEntry, VarlitEmpty, diagnose_file,
};

#[path = "support/log_region_fixture.rs"]
mod fixture;
use fixture::{EVENTS, Event, Field, RegionFixture};

mod ledger {
    varlit::varlit_format! {
        pub format ToolsLedger {
            magic: b"LOGRGTLS";
            version: 1;
            endian: little;
            schema_hash: computed;
            integrity: crc32_with_header;
            keyed_storage: in_place;
            log_storage: region;
            dims { cell: u32, one: u32, }
            commit: cell_bitmap { keyspace = [cell, one]; categories = [field]; };
            blocks {
                matrix Field(id = 1, dims = [cell, one], category = field, tile = [64, 1]) {
                    rho: f64,
                }
                variable Balance(id = 2, key = [account]) {
                    account: u64,
                    note: String,
                }
                variable Audit(id = 5, key = [account], keyed_storage = log) {
                    account: u64,
                    change: String,
                }
                variable AuditOp(id = 6) {
                    change: String,
                }
                fixed Tick(id = 4) {
                    step: u64,
                    at: u64,
                }
            }
        }
    }

    impl varlit::VarlitMerge for Audit {
        type Op = AuditOp;

        fn apply_op(&mut self, op: Self::Op) -> varlit::Result<()> {
            self.change = op.change;
            Ok(())
        }
    }
}

/// CRC-32 (IEEE), as the log region area's fixed part is sealed with.
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (!(crc & 1)).wrapping_add(1));
        }
    }
    !crc
}

fn word(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().expect("eight bytes"))
}

/// Where the log region area starts in `bytes`.
fn area_at(bytes: &[u8]) -> usize {
    bytes
        .windows(4)
        .position(|window| window == b"VLGR")
        .expect("the log region area")
}

// Offsets inside the area, as `docs/design/log-as-matrix.md` lays it out.
const FLAGS: usize = 6;
const CRC: usize = 32;
const NEXT_SEQUENCE: usize = 40;
const TAIL: usize = 48;
const TAIL_RECORDS: usize = TAIL + 8;
const TAIL_NEWEST_START: usize = TAIL + 16;
const CHUNKS: usize = 80;
const CHAINED_CHUNKS: usize = 112;

/// Makes the fixed part's checksum match its bytes again.
fn reseal(bytes: &mut [u8], area: usize) {
    let crc = crc32(&bytes[area..area + CRC]);
    bytes[area + CRC..area + CRC + 4].copy_from_slice(&crc.to_le_bytes());
}

/// A fixture file: every cell and [`EVENTS`] events, published by one sync.
fn written(path: &std::path::Path) -> varlit::Result<varlit::VarlitWriter> {
    let mut writer = RegionFixture::spec().create_writer_with_dims(path, fixture::dims())?;
    for cell in 0..fixture::CELLS {
        writer.put_matrix_cell(MatrixKey::new(cell, 0), &Field { rho: cell as f64 })?;
    }
    for step in 0..EVENTS {
        writer.push(&fixture::event(step))?;
    }
    writer.sync()?;
    Ok(writer)
}

/// A fixture file whose tail entry is in its place in the metadata record:
/// publications of one cell follow the events until the ring has been
/// checkpointed. Returns the file's bytes.
fn settled(path: &std::path::Path) -> varlit::Result<Vec<u8>> {
    let mut writer = written(path)?;
    let area = area_at(&std::fs::read(path)?);
    for round in 0..20_000u64 {
        let bytes = std::fs::read(path)?;
        if word(&bytes, area + TAIL_RECORDS) == EVENTS {
            drop(writer);
            // What the file holds is what a reader shows.
            let reader = RegionFixture::spec().open_reader(path)?;
            assert_eq!(reader.verify_all()?, EVENTS as usize);
            return Ok(bytes);
        }
        writer.put_matrix_cell(
            MatrixKey::new(round % fixture::CELLS, 0),
            &Field { rho: round as f64 },
        )?;
        writer.sync()?;
    }
    panic!("the ring was never checkpointed");
}

/// The index entries of every record a handle shows.
fn entries(file: &varlit::VarlitFile) -> varlit::Result<Vec<RecordIndexEntry>> {
    let mut out = Vec::new();
    let mut page = vec![RecordIndexEntry::EMPTY; 4];
    let mut from = None;
    loop {
        let got = match from {
            None => file.index_entries(&mut page)?,
            Some(from) => file.index_entries_from(from, &mut page)?,
        };
        out.extend(page[..got.filled].iter().cloned());
        match got.next {
            Some(next) => from = Some(next),
            None => return Ok(out),
        }
    }
}

/// Every event a handle shows, in file order.
fn events(file: &varlit::VarlitFile) -> varlit::Result<Vec<Event>> {
    let mut out = Vec::new();
    let mut page = vec![Event::empty(); 3];
    let mut payload = Vec::new();
    let mut from = None;
    loop {
        let got = match from {
            None => file.blocks::<Event>(&mut payload, &mut page)?,
            Some(from) => file.blocks_from::<Event>(from, &mut payload, &mut page)?,
        };
        out.extend(page[..got.filled].iter().cloned());
        match got.next {
            Some(next) => from = Some(next),
            None => return Ok(out),
        }
    }
}

fn codes(report: &FormatDiagnostics) -> Vec<&'static str> {
    report.items.iter().map(|item| item.code).collect()
}

fn item<'a>(report: &'a FormatDiagnostics, code: &str) -> &'a varlit::Diagnostic {
    report
        .items
        .iter()
        .find(|item| item.code == code)
        .unwrap_or_else(|| panic!("no {code} in {report:#?}"))
}

/// No report of a region file may describe its log as the append log.
fn never_an_append_log(report: &FormatDiagnostics) {
    assert!(
        report
            .items
            .iter()
            .all(|item| !item.message.contains("append-log records")),
        "{report:#?}"
    );
}

fn errors(report: &FormatDiagnostics) -> Vec<&'static str> {
    report.errors().map(|item| item.code).collect()
}

/// The file offset of stream position `position` of a fixture file whose
/// bytes are `bytes`: the fixture's records all lie in chunk 0, which is one
/// region record.
fn chunk0_offset(bytes: &[u8], position: u64) -> usize {
    assert!(position < 64 * 1024);
    word(bytes, area_at(bytes) + CHUNKS) as usize + position as usize
}

#[test]
fn diagnose_file_reports_the_region_of_a_healthy_file() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("healthy");
    let spec = RegionFixture::spec();
    let mut writer = written(&path)?;
    // A record written and not published is not in the file for anyone.
    writer.push(&fixture::event(EVENTS))?;
    writer.flush()?;
    drop(writer);
    let before = std::fs::read(&path)?;
    let report = diagnose_file(spec, &path);
    assert!(report.passed(), "{report:#?}");
    never_an_append_log(&report);
    let last = entries(spec.open_reader(&path)?.file())?
        .last()
        .cloned()
        .expect("the newest record");
    let area = item(&report, "file.log_region.area");
    assert_eq!(area.severity, DiagnosticSeverity::Info);
    assert_eq!(area.domain, DiagnosticDomain::FileData);
    assert_eq!(
        area.message,
        format!(
            "shared log region: area version 1, chunk 0 holds 65536 stream bytes, 1 chunks present, published end {}, {EVENTS} records, newest sequence {}, hash chain no",
            last.payload_offset() + last.payload_len(),
            last.sequence(),
        )
    );
    assert_eq!(
        item(&report, "file.records.scanned").message,
        format!("{EVENTS} log region records validated")
    );
    assert!(codes(&report).contains(&"file.matrix.recovery_report"));
    assert_eq!(std::fs::read(&path)?, before, "a diagnosis changes nothing");

    // The committed fixture, and a file that has grown by chunks and holds
    // no record yet.
    let fixture_file = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/log-region/region.varlit");
    let report = diagnose_file(spec, &fixture_file);
    assert!(report.passed(), "{report:#?}");
    assert!(
        item(&report, "file.log_region.area")
            .message
            .contains(&format!("{EVENTS} records"))
    );
    let empty = dir.path().join("empty");
    drop(spec.create_writer_with_dims(&empty, fixture::dims())?);
    let report = diagnose_file(spec, &empty);
    assert!(report.passed(), "{report:#?}");
    never_an_append_log(&report);
    assert!(
        item(&report, "file.log_region.area")
            .message
            .ends_with("published end 0, 0 records, newest sequence none, hash chain no")
    );
    assert_eq!(
        item(&report, "file.records.scanned").message,
        "0 log region records validated"
    );
    let grown = dir.path().join("grown");
    let mut writer = spec.create_writer_with_dims(&grown, fixture::dims())?;
    for step in 0..4u64 {
        writer.push(&Event {
            step,
            what: vec![step as u8; 70_000],
        })?;
        writer.sync()?;
    }
    drop(writer);
    let report = diagnose_file(spec, &grown);
    assert!(report.passed(), "{report:#?}");
    // 280 KiB of records: chunks of 64, 64, 128 and 256 KiB.
    assert!(
        item(&report, "file.log_region.area")
            .message
            .contains("4 chunks present"),
        "{report:#?}"
    );
    Ok(())
}

/// A region file read with the format that does not declare the region, and
/// a file of the append log read with the format that does: each is named
/// for what it is, and neither is called damaged.
#[test]
fn diagnose_file_names_a_declaration_that_does_not_match_the_file() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let region = dir.path().join("region");
    let spec = RegionFixture::spec();
    drop(written(&region)?);
    let undeclared = spec
        .with_log_storage(varlit::LogStorage::Linear)
        .with_computed_schema_hash();
    // Pinned to the hash it computes, unpinned, and pinned to another
    // value: the file's hash is the one this format has with a region.
    for linear in [
        undeclared,
        undeclared.with_schema_hash(0),
        undeclared.with_schema_hash(7),
    ] {
        let report = diagnose_file(linear, &region);
        assert_eq!(
            errors(&report),
            ["file.open_readonly.failed", "file.log_region.undeclared"],
            "{report:#?}"
        );
        never_an_append_log(&report);
        let named = item(&report, "file.log_region.undeclared");
        assert_eq!(named.domain, DiagnosticDomain::FormatDefinition);
        assert!(named.hint.as_deref().unwrap().contains("not damaged"));
        // No finding of the file's data.
        assert!(
            report
                .errors()
                .all(|item| item.domain != DiagnosticDomain::FileData),
            "{report:#?}"
        );
    }
    let linear = dir.path().join("linear");
    let mut writer = undeclared.create_writer_with_dims(&linear, fixture::dims())?;
    writer.push(&fixture::event(1))?;
    writer.sync()?;
    drop(writer);
    assert!(diagnose_file(undeclared, &linear).passed());
    // A region needs a pinned hash; pinned to the file's, the layout version
    // is what answers.
    let report = diagnose_file(spec.with_schema_hash(undeclared.schema_hash()), &linear);
    assert_eq!(
        errors(&report),
        ["file.open_readonly.failed", "file.log_region.absent"],
        "{report:#?}"
    );
    assert_eq!(
        item(&report, "file.log_region.absent").domain,
        DiagnosticDomain::FormatDefinition
    );
    // Pinned to its own hash, the hash answers first; the file's is the
    // one this format has without the declaration.
    let report = diagnose_file(spec, &linear);
    assert_eq!(
        errors(&report),
        ["file.open_readonly.failed", "file.log_region.absent"],
        "{report:#?}"
    );
    // The file of another format is named as neither.
    let other = dir.path().join("other");
    drop(ledger::ToolsLedger::spec().create_writer_with_dims(
        &other,
        varlit::MatrixDimensions::from_pairs([("cell", 64), ("one", 1)]),
    )?);
    for mismatched in [spec, undeclared] {
        let report = diagnose_file(mismatched, &other);
        assert_eq!(
            errors(&report),
            ["file.open_readonly.failed"],
            "{report:#?}"
        );
    }
    Ok(())
}

/// Damage in the area's fixed part, in a chunk offset and in the tail entry
/// is named by its part, as file data.
#[test]
fn diagnose_file_names_the_damaged_part_of_the_area() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("damaged");
    let spec = RegionFixture::spec();
    let good = settled(&path)?;
    let area = area_at(&good);
    let len = good.len() as u64;
    type Change = Box<dyn Fn(&mut Vec<u8>)>;
    let put = |at: usize, value: u64| -> Change {
        Box::new(move |bytes: &mut Vec<u8>| {
            bytes[area + at..area + at + 8].copy_from_slice(&value.to_le_bytes())
        })
    };
    let resealed = |at: usize, value: u8| -> Change {
        Box::new(move |bytes: &mut Vec<u8>| {
            bytes[area + at] = value;
            reseal(bytes, area);
        })
    };
    let cases: Vec<(&str, Change, &str, &str)> = vec![
        (
            "the magic",
            Box::new(move |bytes: &mut Vec<u8>| bytes[area] ^= 1),
            "file.log_region.area_invalid",
            "log region area is damaged",
        ),
        (
            "a byte of the shape",
            Box::new(move |bytes: &mut Vec<u8>| bytes[area + 17] ^= 0x10),
            "file.log_region.area_invalid",
            "log region area is damaged",
        ),
        (
            "an unknown flag, sealed",
            resealed(FLAGS, 2),
            "file.log_region.area_invalid",
            "log region area has unknown flags",
        ),
        (
            "a chunk 0 size below the minimum, sealed",
            resealed(10, 0),
            "file.log_region.area_invalid",
            "log region shape is not one a file may declare",
        ),
        (
            "another area version, sealed",
            resealed(4, 3),
            "file.log_region.version_unsupported",
            "log region layout version mismatch",
        ),
        (
            "chunk 0 past the end of the file",
            put(CHUNKS, len),
            "file.log_region.chunks_invalid",
            "log region chunk is not inside the file",
        ),
        (
            "chunk 0 over the metadata record",
            put(CHUNKS, area as u64),
            "file.log_region.chunks_invalid",
            "log region chunk overlaps other storage",
        ),
        (
            "no chunk 0",
            put(CHUNKS, 0),
            "file.log_region.chunks_invalid",
            "log region end is past its chunks",
        ),
        (
            "a chunk 2 without chunk 1",
            put(CHUNKS + 16, 4096),
            "file.log_region.chunks_invalid",
            "log region has a chunk after a missing one",
        ),
        (
            "a next sequence of zero",
            put(NEXT_SEQUENCE, 0),
            "file.log_region.tail_invalid",
            "log region newest sequence is not below the file's next sequence",
        ),
        (
            "no records below a published end",
            put(TAIL_RECORDS, 0),
            "file.log_region.tail_invalid",
            "an empty log region names a record",
        ),
        (
            "an end below the newest record",
            put(TAIL, 1),
            "file.log_region.tail_invalid",
            "log region newest record does not end at the region's end",
        ),
        (
            "more records than fit",
            put(TAIL_RECORDS, u64::MAX),
            "file.log_region.tail_invalid",
            "log region record count does not fit below its newest record",
        ),
        (
            "an end past the chunks",
            put(TAIL, 1 << 40),
            "file.log_region.chunks_invalid",
            "log region end is past its chunks",
        ),
    ];
    for (what, change, code, message) in cases {
        let mut bytes = good.clone();
        change(&mut bytes);
        std::fs::write(&path, &bytes)?;
        let report = diagnose_file(spec, &path);
        assert_eq!(
            errors(&report),
            ["file.open_readonly.failed", code],
            "{what}: {report:#?}"
        );
        never_an_append_log(&report);
        let named = item(&report, code);
        assert!(named.message.contains(message), "{what}: {report:#?}");
        if code == "file.log_region.version_unsupported" {
            // An intact area of another version is not damage.
            assert_eq!(named.domain, DiagnosticDomain::CallerUsage, "{what}");
        } else {
            assert_eq!(named.domain, DiagnosticDomain::FileData, "{what}");
        }
        // The same refusal from both opens, and neither changes the file.
        assert!(spec.open_reader(&path).is_err(), "{what}");
        assert!(spec.open_writer(&path).is_err(), "{what}");
        assert_eq!(std::fs::read(&path)?, bytes, "{what}");
        let check = RegionFixture::check_file(&path)?;
        assert!(!check.passed(), "{what}");
        assert_eq!(check.checks()[1].code, "file.structure");
        assert!(check.checks()[1].error.is_some(), "{what}");
    }
    Ok(())
}

/// A tail entry that is consistent in itself and does not describe the
/// records below its end. An open frames the newest record the entry names
/// and refuses an entry whose end, newest start or newest sequence does not
/// match it, since a writer would otherwise append over that record; a
/// record count that does not match opens, `verify_all` refuses it, and the
/// diagnosis walks the records and holds the entry to them.
#[test]
fn diagnose_file_holds_the_tail_entry_to_the_records() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("tail");
    let spec = RegionFixture::spec();
    let good = settled(&path)?;
    let area = area_at(&good);
    assert!(diagnose_file(spec, &path).passed());
    for (what, at, delta, code, opens) in [
        (
            "one record more",
            TAIL_RECORDS,
            1i64,
            "file.log_region.tail_mismatch",
            true,
        ),
        (
            "one record fewer",
            TAIL_RECORDS,
            -1,
            "file.log_region.tail_mismatch",
            true,
        ),
        (
            "a newest record start moved",
            TAIL_NEWEST_START,
            8,
            "file.log_region.record_invalid",
            false,
        ),
        (
            "an end past the newest record",
            TAIL,
            40,
            "file.log_region.record_invalid",
            false,
        ),
        (
            "an end inside the newest record",
            TAIL,
            -40,
            "file.log_region.record_invalid",
            false,
        ),
    ] {
        let mut bytes = good.clone();
        let value = word(&bytes, area + at).wrapping_add_signed(delta);
        bytes[area + at..area + at + 8].copy_from_slice(&value.to_le_bytes());
        std::fs::write(&path, &bytes)?;
        match spec.open_reader(&path) {
            Ok(reader) => {
                assert!(opens, "{what}");
                assert!(reader.verify_all().is_err(), "{what}: verify_all");
            }
            Err(_) => {
                assert!(!opens, "{what}");
                assert!(spec.open_writer(&path).is_err(), "{what}: writer");
            }
        }
        let report = diagnose_file(spec, &path);
        assert!(!report.passed(), "{what}: {report:#?}");
        never_an_append_log(&report);
        let named = item(&report, code);
        assert_eq!(named.severity, DiagnosticSeverity::Error, "{what}");
        assert_eq!(named.domain, DiagnosticDomain::FileData, "{what}");
        assert_eq!(std::fs::read(&path)?, bytes, "{what}");
    }
    Ok(())
}

/// Damage inside a published record of the region: `verify_all` answers
/// with the checksum error at the record's stream position, from a reader
/// and from a writer that reopened the file, and the diagnosis and the file
/// check report the record.
#[test]
fn verify_all_reports_a_damaged_region_record() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("records");
    let spec = RegionFixture::spec();
    drop(written(&path)?);
    let good = std::fs::read(&path)?;
    let all = entries(spec.open_reader(&path)?.file())?;
    assert_eq!(all.len(), EVENTS as usize);
    assert_eq!(spec.open_reader(&path)?.verify_all()?, EVENTS as usize);
    // What a reader and a writer that opens the file answer for `bytes`.
    let verify =
        |path: &std::path::Path, bytes: &[u8]| -> varlit::Result<[varlit::Result<usize>; 2]> {
            std::fs::write(path, bytes)?;
            let reader = spec.open_reader(path)?.verify_all();
            let writer = spec.open_writer(path)?.verify_all();
            assert_eq!(std::fs::read(path)?, bytes, "an open repairs nothing");
            Ok([reader, writer])
        };

    // A payload byte of each record with a payload of its own bytes.
    for entry in &all[1..] {
        let mut bytes = good.clone();
        let at = chunk0_offset(&good, entry.payload_offset() + entry.payload_len() / 2);
        bytes[at] ^= 0x04;
        for result in verify(&path, &bytes)? {
            assert!(
                matches!(result, Err(Error::ChecksumMismatch { offset }) if offset == entry.record_offset()),
                "{result:?} for the record at {}",
                entry.record_offset()
            );
        }
        let report = diagnose_file(spec, &path);
        assert_eq!(
            errors(&report),
            ["file.record.payload_invalid"],
            "{report:#?}"
        );
        let named = item(&report, "file.record.payload_invalid");
        assert_eq!(named.domain, DiagnosticDomain::FileData);
        assert!(
            named.message.contains(&format!(
                "record block 3 at log region position {}",
                entry.record_offset()
            )),
            "{report:#?}"
        );
        // The walk went on: every record was looked at.
        assert_eq!(
            item(&report, "file.records.scanned").message,
            format!("{EVENTS} log region records validated")
        );
        let check = RegionFixture::check_file(&path)?;
        let integrity = &check.checks()[2];
        assert_eq!(integrity.code, "file.integrity");
        assert_eq!(integrity.status, FileCheckStatus::Violated);
        assert!(matches!(
            integrity.error,
            Some(Error::ChecksumMismatch { offset }) if offset == entry.record_offset()
        ));
    }

    // A torn header: its 32 bytes zeroed, set, and one bit of its length.
    let torn = &all[2];
    let at = chunk0_offset(&good, torn.record_offset());
    let position = torn.record_offset();
    type Tear = fn(&mut [u8]);
    let tears: [(&str, Tear); 4] = [
        ("zeroed", |header| header.fill(0)),
        ("set", |header| header.fill(0xFF)),
        ("a bit of the length", |header| header[16] ^= 0x40),
        ("a bit of the sequence", |header| header[8] ^= 0x01),
    ];
    for (what, tear) in tears {
        let mut bytes = good.clone();
        tear(&mut bytes[at..at + 32]);
        for result in verify(&path, &bytes)? {
            match result {
                Err(Error::ChecksumMismatch { offset }) => assert_eq!(offset, position, "{what}"),
                // A header of set bits names a record longer than any file.
                Err(Error::ResourceArithmeticOverflow { resource }) => {
                    assert_eq!((what, resource), ("set", "record extent"))
                }
                other => panic!("{what}: {other:?}"),
            }
        }
        let report = diagnose_file(spec, &path);
        assert!(!report.passed(), "{what}: {report:#?}");
        never_an_append_log(&report);
        assert!(
            report
                .errors()
                .all(|item| item.domain == DiagnosticDomain::FileData),
            "{what}: {report:#?}"
        );
        // The first finding is at the torn record, not before it.
        let first = report.errors().next().expect("a finding");
        assert!(
            first.message.contains(&format!("position {position}"))
                || report.errors().any(|item| {
                    item.code == "file.log_region.record_invalid"
                        && item.message.contains(&format!("at position {position},"))
                }),
            "{what}: {report:#?}"
        );
        let check = RegionFixture::check_file(&path)?;
        assert_eq!(
            check.checks()[2].status,
            FileCheckStatus::Violated,
            "{what}"
        );
    }

    // A record that crosses into a chunk appended later, damaged there.
    let path = dir.path().join("chunks");
    let mut writer = spec.create_writer_with_dims(&path, fixture::dims())?;
    let long = Event {
        step: 9,
        what: (0..200_000u32)
            .map(|at| (at % 241) as u8 ^ (at >> 9) as u8)
            .collect(),
    };
    writer.push(&fixture::event(1))?;
    let info = writer.push_info(&long)?;
    writer.sync()?;
    drop(writer);
    let good = std::fs::read(&path)?;
    let window = &long.what[long.what.len() - 64..];
    let at = good
        .windows(64)
        .rposition(|bytes| bytes == window)
        .expect("the end of the long record");
    // Past chunk 0 and its framing: the bytes are in a later chunk.
    assert!(at > chunk0_offset(&good, 0) + 64 * 1024);
    let mut bytes = good.clone();
    bytes[at + 10] ^= 0x80;
    for result in verify(&path, &bytes)? {
        assert!(
            matches!(result, Err(Error::ChecksumMismatch { offset }) if offset == info.record_offset),
            "{result:?}"
        );
    }
    let report = diagnose_file(spec, &path);
    assert_eq!(
        errors(&report),
        ["file.record.payload_invalid"],
        "{report:#?}"
    );
    for result in verify(&path, &good)? {
        assert_eq!(result?, 2);
    }
    Ok(())
}

/// `check_file` and the self-test on a region file.
#[test]
fn check_file_and_the_self_test_handle_a_region_file() -> varlit::Result<()> {
    use ledger::{Audit, Tick, ToolsLedger};
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("checked");
    drop(written(&path)?);
    let before = std::fs::read(&path)?;
    let report = RegionFixture::check_file(&path)?;
    for (at, code) in [
        (0, "spec.valid"),
        (1, "file.structure"),
        (2, "file.integrity"),
    ] {
        assert_eq!(report.checks()[at].code, code);
        assert_eq!(
            report.checks()[at].status,
            FileCheckStatus::Passed,
            "{report:#?}"
        );
    }
    let events = report
        .checks()
        .iter()
        .find(|check| check.block_id == Some(3))
        .expect("the log block");
    assert_eq!(events.status, FileCheckStatus::Passed);
    assert_eq!(events.records_checked, EVENTS);
    // The extent check claims nothing of a region file: a record's end is a
    // stream position, not a file offset.
    let extent = &report.checks()[7];
    assert_eq!(extent.code, "file.published_extent");
    assert_eq!(extent.status, FileCheckStatus::Unverified);
    assert_eq!(extent.offset, None);
    assert!(extent.message.contains("log region"));
    assert_eq!(std::fs::read(&path)?, before);

    let path = dir.path().join("self-test");
    let report = ToolsLedger::self_test(&path)
        .with_dims(varlit::MatrixDimensions::from_pairs([
            ("cell", 64),
            ("one", 1),
        ]))
        .with_block(Tick { step: 3, at: 4 })
        .with_keyed_block(Audit {
            account: 7,
            change: "seven".into(),
        })
        .with_matrix_cell(MatrixKey::new(2, 0), ledger::Field { rho: 2.5 })
        .cleanup(true)
        .run();
    assert!(report.passed(), "{report:#?}");
    assert!(!path.exists());
    Ok(())
}

/// A reader follows several publications, into chunks appended since it
/// opened, and across a writer that left unpublished records and was
/// replaced by another.
#[test]
fn a_reader_follows_publications_chunks_and_a_reopened_writer() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("follow");
    let spec = RegionFixture::spec();
    let event = |step: u64, len: usize| Event {
        step,
        what: (0..len).map(|at| (at as u64 * 13 + step) as u8).collect(),
    };
    let mut writer = spec.create_writer_with_dims(&path, fixture::dims())?;
    writer.push(&event(0, 10))?;
    writer.sync()?;
    let mut reader = spec.open_reader(&path)?;
    let mut expected = vec![event(0, 10)];
    let mut grown = 0u64;
    let mut step = 1u64;
    // What the reader shows is what a reader opened now shows.
    let same_as_fresh = |reader: &varlit::VarlitReader, expected: &[Event]| -> varlit::Result<()> {
        assert_eq!(events(reader.file())?, expected);
        assert_eq!(reader.record_count()?, expected.len());
        assert_eq!(reader.verify_all()?, expected.len());
        let fresh = spec.open_reader(&path)?;
        assert_eq!(entries(reader.file())?, entries(fresh.file())?);
        assert_eq!(events(fresh.file())?, expected);
        Ok(())
    };
    // Several small publications inside chunk 0.
    for _ in 0..5 {
        for _ in 0..3 {
            writer.push(&event(step, 100))?;
            expected.push(event(step, 100));
            step += 1;
        }
        assert_eq!(reader.follow()?, 0, "written, not published");
        writer.sync()?;
        let by = reader.follow()?;
        assert!(by >= 3 * 100, "{by}");
        grown += by;
        assert_eq!(reader.follow()?, 0);
        same_as_fresh(&reader, &expected)?;
    }
    // Publications that append chunks 1, 2 and 3, one of them a record
    // longer than every chunk before it.
    for len in [60_000usize, 70_000, 300_000] {
        writer.push(&event(step, len))?;
        expected.push(event(step, len));
        step += 1;
        writer.sync()?;
        let by = reader.follow()?;
        assert!(by >= len as u64, "{by}");
        grown += by;
        same_as_fresh(&reader, &expected)?;
    }
    // The writer leaves records it never published, one in a chunk of its
    // own, and goes away.
    writer.push(&event(900, 50))?;
    writer.push(&event(901, 600_000))?;
    writer.flush()?;
    assert_eq!(events(writer.file())?.len(), expected.len() + 2);
    drop(writer);
    assert_eq!(reader.follow()?, 0);
    same_as_fresh(&reader, &expected)?;

    // The next writer continues at the published end, over what was left.
    let mut writer = spec.open_writer(&path)?;
    assert_eq!(events(writer.file())?, expected);
    assert_eq!(reader.follow()?, 0, "a writer's open publishes no record");
    for len in [20usize, 500_000] {
        writer.push(&event(step, len))?;
        expected.push(event(step, len));
        step += 1;
        writer.sync()?;
        let by = reader.follow()?;
        assert!(by >= len as u64, "{by}");
        grown += by;
        same_as_fresh(&reader, &expected)?;
    }
    drop(writer);
    // A third writer, and a publication without log records.
    let mut writer = spec.open_writer(&path)?;
    writer.put_matrix_cell(MatrixKey::new(1, 0), &Field { rho: 42.0 })?;
    writer.sync()?;
    assert_eq!(reader.follow()?, 0);
    let mut field = Field::empty();
    reader.read_matrix_cell(MatrixKey::new(1, 0), &mut field)?;
    assert_eq!(field.rho, 42.0);
    writer.push(&event(step, 7))?;
    expected.push(event(step, 7));
    writer.sync()?;
    grown += reader.follow()?;
    same_as_fresh(&reader, &expected)?;
    // The reader grew by every stream byte published since it opened.
    let all = entries(reader.file())?;
    let end = all
        .last()
        .map(|entry| entry.payload_offset() + entry.payload_len());
    let opened_at = all[0].payload_offset() + all[0].payload_len();
    assert_eq!(Some(opened_at + grown), end);
    assert!(diagnose_file(spec, &path).passed());
    Ok(())
}

/// A reader opened while the writer holds records it has not published
/// sees none of them, whichever read it uses, and none of the matrix and
/// keyed changes that will be published with them.
#[test]
fn a_reader_opened_before_a_publication_sees_none_of_it() -> varlit::Result<()> {
    use ledger::{Audit, Balance, Tick, ToolsLedger};
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("unpublished");
    let spec = ToolsLedger::spec();
    let dims = varlit::MatrixDimensions::from_pairs([("cell", 64), ("one", 1)]);
    let mut writer = spec.create_writer_with_dims(&path, dims)?;
    writer.push(&Tick { step: 0, at: 0 })?;
    writer.push_keyed(&Audit {
        account: 1,
        change: "opened".into(),
    })?;
    writer.put_keyed(&Balance {
        account: 1,
        note: "first".into(),
    })?;
    writer.put_matrix_cell(MatrixKey::new(0, 0), &ledger::Field { rho: 1.0 })?;
    writer.sync()?;

    // Unpublished: single pushes, a keyed log record, a record that needs
    // a new chunk, and a matrix cell and a keyed value for the same sync.
    for step in 1..=40u64 {
        writer.push(&Tick { step, at: step })?;
    }
    writer.push_keyed(&Audit {
        account: 1,
        change: "x".repeat(150_000),
    })?;
    writer.put_keyed(&Balance {
        account: 1,
        note: "second".into(),
    })?;
    writer.put_matrix_cell(MatrixKey::new(0, 0), &ledger::Field { rho: 2.0 })?;
    writer.flush()?;
    assert_eq!(writer.file().record_count()?, 43);

    let published = |reader: &varlit::VarlitReader| -> varlit::Result<()> {
        assert_eq!(reader.record_count()?, 2);
        assert_eq!(reader.verify_all()?, 2);
        assert_eq!(entries(reader.file())?.len(), 2);
        let mut scanned = 0;
        for event in reader.scan() {
            event?;
            scanned += 1;
        }
        assert_eq!(scanned, 2);
        let mut ticks = vec![Tick::empty(); 8];
        let mut payload = Vec::new();
        assert_eq!(reader.blocks::<Tick>(&mut payload, &mut ticks)?.filled, 1);
        let audits = reader.file().keyed_blocks::<Audit>()?;
        assert_eq!(audits.len(), 1);
        let mut audit = Audit::empty();
        assert!(audits.get(&1, &mut audit)?);
        assert_eq!(audit.change, "opened");
        let mut balance = Balance::empty();
        assert!(reader.get_keyed(&1, &mut balance)?);
        assert_eq!(balance.note, "first");
        let mut field = ledger::Field::empty();
        reader.read_matrix_cell(MatrixKey::new(0, 0), &mut field)?;
        assert_eq!(field.rho, 1.0);
        Ok(())
    };
    let mut reader = spec.open_reader(&path)?;
    published(&reader)?;
    assert_eq!(reader.follow()?, 0);
    published(&reader)?;
    let report = diagnose_file(spec, &path);
    assert!(
        item(&report, "file.log_region.area")
            .message
            .contains(", 2 records,"),
        "{report:#?}"
    );
    assert_eq!(
        item(&report, "file.records.scanned").message,
        "2 log region records validated"
    );

    writer.sync()?;
    published(&reader)?;
    assert!(reader.follow()? > 150_000);
    assert_eq!(reader.record_count()?, 43);
    assert_eq!(reader.verify_all()?, 43);
    let mut balance = Balance::empty();
    assert!(reader.get_keyed(&1, &mut balance)?);
    assert_eq!(balance.note, "second");
    let mut field = ledger::Field::empty();
    reader.read_matrix_cell(MatrixKey::new(0, 0), &mut field)?;
    assert_eq!(field.rho, 2.0);
    Ok(())
}

fn refusal<T>(result: varlit::Result<T>) -> &'static str {
    match result {
        Err(Error::InvalidFormatSpec(message)) => message,
        Err(other) => panic!("expected a refusal by the format, got {other:?}"),
        Ok(_) => panic!("expected a refusal, and it was accepted"),
    }
}

/// `replace_block` on a region file is refused by name, with nothing
/// written; `push_op` appends its op to the region.
#[test]
fn replacement_is_refused_and_merge_ops_are_kept_on_a_region_file() -> varlit::Result<()> {
    use ledger::{Audit, AuditOp, Tick, ToolsLedger};
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("refused");
    let spec = ToolsLedger::spec();
    let dims = varlit::MatrixDimensions::from_pairs([("cell", 64), ("one", 1)]);
    let mut writer = spec.create_writer_with_dims(&path, dims)?;
    writer.push(&Tick { step: 1, at: 2 })?;
    writer.push_keyed(&Audit {
        account: 1,
        change: "opened".into(),
    })?;
    writer.sync()?;
    let before = std::fs::read(&path)?;
    let records = entries(writer.file())?;
    assert_eq!(
        refusal(writer.replace_block(0, &Tick { step: 1, at: 3 })),
        "replacement is not supported for matrix storage"
    );
    // Nothing was written, staged or counted, and the writer goes on.
    assert_eq!(entries(writer.file())?, records);
    writer.sync()?;
    assert_eq!(std::fs::read(&path)?, before);
    writer.push(&Tick { step: 2, at: 4 })?;
    // An op is a record of the history like a tombstone: it goes into the
    // region and is published with the `sync`.
    writer.push_op::<Audit>(
        &1,
        &AuditOp {
            change: "merged".into(),
        },
    )?;
    writer.sync()?;
    let ops = entries(writer.file())?
        .iter()
        .filter(|entry| entry.block_id() == 0xFFFF_FFFD)
        .count();
    assert_eq!(ops, 1);
    drop(writer);
    let reader = spec.open_reader(&path)?;
    assert_eq!(reader.record_count()?, 4);
    assert_eq!(reader.verify_all()?, 4);
    let audits = reader.file().keyed_blocks::<Audit>()?;
    assert_eq!(audits.len(), 1);
    let mut audit = Audit::empty();
    assert!(audits.get(&1, &mut audit)?);
    assert_eq!(audit.change, "opened");
    Ok(())
}

/// A file whose area declares a hash chain is refused by both opens of a
/// format without one. The file is made by setting the flag, sealing the
/// fixed part again and moving chunk 0's offset to where a chained area
/// keeps it.
#[test]
fn a_file_flagged_as_chained_is_refused_at_open() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("chained");
    let spec = RegionFixture::spec();
    // With records published (their tail entry is in the ring, whose bytes
    // for the entry are the same in both forms) and with none.
    for with_records in [true, false] {
        let _ = std::fs::remove_file(&path);
        if with_records {
            drop(written(&path)?);
        } else {
            drop(spec.create_writer_with_dims(&path, fixture::dims())?);
        }
        let mut bytes = std::fs::read(&path)?;
        let area = area_at(&bytes);
        bytes[area + FLAGS] |= 1;
        reseal(&mut bytes, area);
        let chunk0 = word(&bytes, area + CHUNKS);
        bytes[area + CHUNKS..area + CHUNKS + 8].fill(0);
        bytes[area + CHAINED_CHUNKS..area + CHAINED_CHUNKS + 8]
            .copy_from_slice(&chunk0.to_le_bytes());
        std::fs::write(&path, &bytes)?;
        assert_eq!(
            refusal(spec.open_reader(&path)),
            "the file's log region and the format disagree on a hash chain"
        );
        assert_eq!(
            refusal(spec.open_writer(&path)),
            "the file's log region and the format disagree on a hash chain"
        );
        assert_eq!(
            std::fs::read(&path)?,
            bytes,
            "a refused open changes nothing"
        );
        let report = diagnose_file(spec, &path);
        assert_eq!(
            errors(&report),
            [
                "file.open_readonly.failed",
                "file.log_region.chain_disagrees"
            ],
            "{report:#?}"
        );
        never_an_append_log(&report);
        // The file is not damaged, and is not reported as such.
        assert!(
            report
                .errors()
                .all(|item| item.domain != DiagnosticDomain::FileData),
            "{report:#?}"
        );
        let check = RegionFixture::check_file(&path)?;
        assert!(!check.passed());
        // The flag alone, with the area left in the other form, is damage
        // or the same refusal, never an open.
        let mut flag_only = std::fs::read(&path)?;
        flag_only[area + CHAINED_CHUNKS..area + CHAINED_CHUNKS + 8].fill(0);
        flag_only[area + CHUNKS..area + CHUNKS + 8].copy_from_slice(&chunk0.to_le_bytes());
        std::fs::write(&path, &flag_only)?;
        assert!(spec.open_reader(&path).is_err());
        assert!(spec.open_writer(&path).is_err());
    }
    Ok(())
}

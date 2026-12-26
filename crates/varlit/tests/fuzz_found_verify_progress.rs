//! `verify_all` on a log region whose first record ends before the file's
//! header does. A pass starts its progress at the header's end, as in a file
//! without a region, while the records of a region are counted from 0.

use varlit::{HeaderSlots, ScanOptions, VarlitBlock, VarlitFile, varlit_format};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "fixed")]
struct Reading {
    value: u64,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 2, version = 1, kind = "fixed")]
struct Setting {
    value: u64,
}

varlit_format! {
    struct Regioned {
        magic: b"FZFOUND2";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        blocks: [Reading, Setting];
    }
}

#[test]
fn a_verify_pass_over_a_log_region_reports_offsets_of_the_region() -> TestResult {
    // The header region of 256 bytes puts the header's end past the first
    // record, which ends 40 bytes into the log region.
    let mut slots = HeaderSlots::NONE;
    slots.capacity = 256;
    slots.blocks = &[Setting::ID];
    let spec = Regioned::spec()
        .with_header_slots(slots)
        .with_computed_schema_hash();
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("region.varlit");
    let mut file = VarlitFile::create(spec, &path)?;
    for value in 0..3 {
        file.push(&Reading { value })?;
    }
    file.sync()?;
    drop(file);

    let file = VarlitFile::open_readonly(spec, &path)?;
    let mut last = None;
    let verified = file.verify_all_with_progress(ScanOptions::default(), |progress| {
        last = Some(progress);
    })?;
    assert_eq!(verified, 3);
    let last = last.expect("a pass reports its end");
    assert_eq!(last.records, 3);
    assert_eq!(last.scanned_bytes, 3 * 40, "{last:?}");
    Ok(())
}

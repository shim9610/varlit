//! A file whose log is a region appends nothing but storage records, so
//! whatever a crash leaves at its end - zeros where the file grew and the
//! bytes did not arrive, or part of a header - is a storage append nothing
//! published names. A writer cuts it under every recovery policy, the way it
//! cuts a storage header whose extent was never made. Zeros with an intact
//! record after them are damage, and still refused.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;

use varlit::{Error, FormatSpec, VarlitWriter, varlit_format};

varlit_format! {
    pub format Log {
        magic: b"RGNTORN1";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        log_storage: region;
        blocks {
            fixed Tick(id = 4) {
                step: u64,
                at: u64,
            }
        }
    }
}

const STEPS: u64 = 5;

fn write_fixture(path: &Path) -> varlit::Result<()> {
    let mut writer = Log::spec().create_writer(path)?;
    for step in 0..STEPS {
        writer.push(&Tick {
            step,
            at: step * 10,
        })?;
        writer.sync()?;
    }
    Ok(())
}

fn ticks(file: &varlit::VarlitFile) -> varlit::Result<u64> {
    let count = file.record_count()? as u64;
    assert_eq!(file.verify_all()? as u64, count);
    Ok(count)
}

fn append(path: &Path, bytes: &[u8]) -> varlit::Result<()> {
    OpenOptions::new()
        .append(true)
        .open(path)?
        .write_all(bytes)?;
    Ok(())
}

fn tails() -> Vec<(&'static str, Vec<u8>)> {
    let mut prefix = vec![0u8; 32];
    // The block id and version of a storage header, the flags lost.
    prefix[..6].copy_from_slice(&[0xF3, 0xFF, 0xFF, 0xFF, 1, 0]);
    // Block id, version, flags and sequence of a storage header; its length,
    // checksum and size hint lost.
    let mut first_half = vec![0u8; 32];
    first_half[..16].copy_from_slice(&[
        0xF3, 0xFF, 0xFF, 0xFF, 1, 0, 0x00, 0xC0, 7, 0, 0, 0, 0, 0, 0, 0,
    ]);
    let mut suffix = vec![0u8; 32];
    suffix[16..].fill(0x11);
    vec![
        ("zero header", vec![0; 32]),
        ("zero header and part of its extent", vec![0; 40]),
        ("zero header and a whole extent", vec![0; 70_000]),
        ("three bytes", vec![0, 0, 0xAB]),
        ("leading part of a header", prefix),
        ("first half of a storage header", first_half),
        ("trailing part of a header", suffix),
        ("zero header and bytes of its extent", zeros_then_bytes()),
    ]
}

#[test]
fn a_torn_tail_of_a_region_file_is_cut_by_a_strict_writer() -> varlit::Result<()> {
    assert!(matches!(
        Log::spec().log_storage(),
        varlit::LogStorage::Region
    ));
    let dir = tempfile::tempdir()?;
    for (name, tail) in tails() {
        let path = dir.path().join(name.replace(' ', "_"));
        write_fixture(&path)?;
        let committed = std::fs::metadata(&path)?.len();
        append(&path, &tail)?;

        // A reader stops before it.
        assert_eq!(
            ticks(Log::spec().open_reader(&path)?.file())?,
            STEPS,
            "{name}"
        );
        // A writer cuts it and appends from where it began.
        let mut writer = Log::spec().open_writer(&path)?;
        assert_eq!(std::fs::metadata(&path)?.len(), committed, "{name}");
        assert_eq!(ticks(writer.file())?, STEPS, "{name}");
        writer.push(&Tick {
            step: STEPS,
            at: STEPS * 10,
        })?;
        writer.sync()?;
        drop(writer);
        assert_eq!(
            ticks(Log::spec().open_reader(&path)?.file())?,
            STEPS + 1,
            "{name}"
        );

        // So does `open_recover`, under the strict recovery policy.
        let path = dir
            .path()
            .join(format!("{}_recover", name.replace(' ', "_")));
        write_fixture(&path)?;
        append(&path, &tail)?;
        let writer = VarlitWriter::open_recover(Log::spec(), &path)?;
        assert_eq!(ticks(writer.file())?, STEPS, "{name}");
        drop(writer);
        assert_eq!(std::fs::metadata(&path)?.len(), committed, "{name}");
    }
    Ok(())
}

/// A lost header whose extent bytes reached the disk: zeros, then bytes that
/// are no record.
fn zeros_then_bytes() -> Vec<u8> {
    let mut tail = vec![0u8; 64];
    tail[48..].fill(0x5A);
    tail
}

#[test]
fn zeros_followed_by_an_intact_record_are_still_damage() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("zeros_then_record");
    write_fixture(&path)?;
    let bytes = std::fs::read(&path)?;
    let committed = bytes.len() as u64;
    // The file's last storage append: the storage header (block id
    // 0xFFFF_FFF3) whose record ends where the file does.
    let last = (0..bytes.len().saturating_sub(32))
        .rev()
        .find(|&at| {
            bytes[at..at + 4] == [0xF3, 0xFF, 0xFF, 0xFF]
                && u64::from_le_bytes(bytes[at + 16..at + 24].try_into().expect("8 bytes"))
                    .checked_add(32 + at as u64)
                    == Some(committed)
        })
        .expect("the fixture ends with a storage append");
    let next_append = bytes[last..].to_vec();
    let mut tail = vec![0u8; 32];
    tail.extend_from_slice(&next_append);
    append(&path, &tail)?;
    assert!(
        matches!(
            Log::spec().open_writer(&path),
            Err(Error::ChecksumMismatch { offset }) if offset == committed
        ),
        "an intact record after the zeros makes them damage, not a lost last append"
    );
    assert_eq!(
        std::fs::metadata(&path)?.len(),
        committed + tail.len() as u64,
        "nothing is cut"
    );
    Ok(())
}

#[test]
fn an_append_log_keeps_refusing_a_zero_tail() -> varlit::Result<()> {
    let spec: FormatSpec = Log::spec().with_log_storage(varlit::LogStorage::Linear);
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("linear");
    {
        let mut writer = spec.create_writer(&path)?;
        writer.push(&Tick { step: 0, at: 0 })?;
        writer.sync()?;
    }
    let committed = std::fs::metadata(&path)?.len();
    append(&path, &[0; 32])?;
    assert!(matches!(
        spec.open_writer(&path),
        Err(Error::CorruptTail { offset }) if offset == committed
    ));
    Ok(())
}

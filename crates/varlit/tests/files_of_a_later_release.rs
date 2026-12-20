//! A file that a later release created in a form this build does not read is
//! refused for what it is, and left as it is.
//!
//! 0.14 creates a new file of a format that declares no `log_storage` with its
//! log in a shared region, and folds the region into the schema hash it
//! stores; it creates keyed storage with metadata version 9 (10 with a log
//! region). This build refused both on every open, as documented, but with
//! answers that pointed elsewhere:
//!
//! * the region file with `SchemaHashMismatch`, as if the declaration had
//!   changed, though the file is of this very declaration;
//! * the keyed file with `InvalidCanonicalEncoding("keyed storage metadata is
//!   missing: the file's creation did not finish; create it again")`, which
//!   tells the caller to discard a complete file.
//!
//! Both are now `StorageVersionMismatch`. The tests build such files from ones
//! this build writes, changing only what 0.14 writes differently in the part
//! that decides the refusal: the stored schema hash, and the metadata
//! record's version (with its checksum). A real 0.14 file was checked by hand
//! to get the same answers on every open.

#![cfg(feature = "integrity")]

use std::path::Path;

use varlit::{Error, RecoveryPolicy, VarlitBlock, varlit_format};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 4, version = 1, kind = "fixed")]
struct Tick {
    #[varlit(field_id = 1)]
    step: u64,
}

varlit_format! {
    pub struct Logs {
        magic: b"VLTRLOG1";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        blocks: [Tick];
    }
}

/// The schema hash 0.14.0 stores in a new file of `Logs`, whose log it keeps
/// in a region (read from the header of a file it created).
const LOGS_HASH_IN_A_REGION_FILE: u64 = 0xc1b0_7eeb_fb2d_80df;

/// Where the native file header keeps the schema hash.
const SCHEMA_HASH_AT: usize = 18;

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 2, version = 1, kind = "variable", key = "cell")]
struct Particle {
    #[varlit(field_id = 1)]
    cell: u64,
    #[varlit(field_id = 2)]
    xs: Vec<u32>,
}

varlit_format! {
    pub struct Cells {
        magic: b"VLTRKEY1";
        version: 1;
        endian: little;
        schema_hash: computed;
        keyed_storage: in_place;
        blocks: [Particle];
    }
}

/// Every open a caller can make of a file, with the answer it gave.
fn every_open(spec: varlit::FormatSpec, path: &Path) -> Vec<(&'static str, varlit::Error)> {
    let refused = |result: varlit::Result<()>| result.expect_err("the file must be refused");
    vec![
        ("reader", refused(spec.open_reader(path).map(drop))),
        (
            "readonly",
            refused(varlit::VarlitFile::open_readonly(spec, path).map(drop)),
        ),
        ("writer", refused(spec.open_writer(path).map(drop))),
        (
            "open_recover strict",
            refused(
                spec.with_recovery_policy(RecoveryPolicy::Strict)
                    .open_recover(path)
                    .map(drop),
            ),
        ),
        (
            "open_recover truncate_tail",
            refused(
                spec.with_recovery_policy(RecoveryPolicy::TruncateTail)
                    .open_recover(path)
                    .map(drop),
            ),
        ),
        (
            "writer open_recover truncate_tail",
            refused(
                varlit::VarlitWriter::open_recover(
                    spec.with_recovery_policy(RecoveryPolicy::TruncateTail),
                    path,
                )
                .map(drop),
            ),
        ),
    ]
}

#[test]
fn a_log_region_file_is_refused_as_a_log_layout_this_build_does_not_read() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("logs.varlit");
    let mut writer = varlit::VarlitWriter::create(Logs::spec(), &path)?;
    for step in 0..3 {
        writer.push(&Tick { step })?;
    }
    writer.sync()?;
    drop(writer);

    let mut bytes = std::fs::read(&path)?;
    let stored = &mut bytes[SCHEMA_HASH_AT..SCHEMA_HASH_AT + 8];
    assert_eq!(
        u64::from_le_bytes(stored.try_into().expect("eight bytes")),
        Logs::spec().schema_hash(),
        "the header keeps the schema hash where this test changes it",
    );
    stored.copy_from_slice(&LOGS_HASH_IN_A_REGION_FILE.to_le_bytes());
    std::fs::write(&path, &bytes)?;

    for (open, error) in every_open(Logs::spec(), &path) {
        assert!(
            matches!(
                error,
                Error::StorageVersionMismatch {
                    storage: "log region",
                    expected: 0,
                    actual: 1,
                }
            ),
            "{open}: expected StorageVersionMismatch for a log region, got {error:?}",
        );
    }
    assert_eq!(
        std::fs::read(&path)?,
        bytes,
        "a refused open changed the file"
    );

    // Any other hash is still a declaration that does not match.
    bytes[SCHEMA_HASH_AT..SCHEMA_HASH_AT + 8]
        .copy_from_slice(&(LOGS_HASH_IN_A_REGION_FILE ^ 1).to_le_bytes());
    std::fs::write(&path, &bytes)?;
    for (open, error) in every_open(Logs::spec(), &path) {
        assert!(
            matches!(error, Error::SchemaHashMismatch { .. }),
            "{open}: expected SchemaHashMismatch, got {error:?}",
        );
    }
    Ok(())
}

/// The keyed storage metadata's fixed part: magic, layout version, and a
/// CRC32 of its first 56 bytes at 56.
const META_MAGIC: &[u8; 4] = b"VKMT";
const META_CRC_COVERS: usize = 56;

/// CRC-32 (IEEE), as the metadata record uses it.
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

#[test]
fn keyed_storage_of_a_later_layout_is_refused_as_such() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("cells.varlit");
    let mut writer = varlit::VarlitWriter::create(Cells::spec(), &path)?;
    for cell in 0..4 {
        writer.put_keyed(&Particle {
            cell,
            xs: vec![7; 3],
        })?;
    }
    writer.sync()?;
    drop(writer);

    let mut bytes = std::fs::read(&path)?;
    let at = bytes
        .windows(META_MAGIC.len())
        .position(|window| window == META_MAGIC)
        .expect("the file holds keyed storage metadata");
    let version = u16::from_le_bytes([bytes[at + 4], bytes[at + 5]]);
    assert!(version < 9, "this build writes an earlier layout than 0.14");
    bytes[at + 4..at + 6].copy_from_slice(&9u16.to_le_bytes());
    let crc = crc32(&bytes[at..at + META_CRC_COVERS]);
    bytes[at + META_CRC_COVERS..at + META_CRC_COVERS + 4].copy_from_slice(&crc.to_le_bytes());
    std::fs::write(&path, &bytes)?;

    for (open, error) in every_open(Cells::spec(), &path) {
        assert!(
            matches!(
                error,
                Error::StorageVersionMismatch {
                    storage: "keyed storage",
                    actual: 9,
                    ..
                }
            ),
            "{open}: expected StorageVersionMismatch for keyed storage, got {error:?}",
        );
    }
    assert_eq!(
        std::fs::read(&path)?,
        bytes,
        "a refused open changed the file"
    );

    // Metadata that is damaged, not of another version, is still reported as
    // a creation that did not finish.
    bytes[at + 4..at + 6].copy_from_slice(&8u16.to_le_bytes());
    std::fs::write(&path, &bytes)?;
    let error = Cells::spec()
        .open_reader(&path)
        .map(drop)
        .expect_err("damaged metadata is refused");
    assert!(
        matches!(error, Error::InvalidCanonicalEncoding(_)),
        "expected InvalidCanonicalEncoding, got {error:?}",
    );
    Ok(())
}

//! Matrix and keyed storage grows by appending a record of storage. A power
//! loss can keep the new length of the file, the first bytes of that record
//! and nothing after them.
//!
//! Nothing published refers to the new storage, so every open shows the last
//! published generation, wherever the record was cut off, and a writer goes
//! on from it.

use std::path::Path;

use varlit::{Error, FormatSpec, RecoveryPolicy, VarlitFile, varlit_format};

macro_rules! declare {
    ($name:ident, $magic:literal, { $($option:tt)* }, { $($log:tt)* }) => {
        #[allow(dead_code)]
        mod $name {
            super::varlit_format! {
                pub format Stored {
                    magic: $magic;
                    version: 1;
                    endian: little;
                    schema_hash: computed;
                    $($option)*
                    keyed_storage: in_place;
                    blocks {
                        $($log)*
                        variable Item(id = 2, key = [id]) {
                            id: u64,
                            body: Vec<u8>,
                        }
                    }
                }
            }
        }
    };
}
declare!(only, b"TORNGR00", { integrity: crc32_with_header; }, {});
declare!(header, b"TORNGR01", { integrity: crc32_with_header; log_storage: linear; },
    { variable Event(id = 1) { step: u64, } });
declare!(payload, b"TORNGR02", { integrity: crc32; log_storage: linear; },
    { variable Event(id = 1) { step: u64, } });
declare!(bare, b"TORNGR03", { integrity: none; log_storage: linear; },
    { variable Event(id = 1) { step: u64, } });
declare!(marker, b"TORNGR04",
    { integrity: crc32_with_header; log_storage: linear; commit: transaction_marker(explicit); recovery: truncate_tail; },
    { variable Event(id = 1) { step: u64, } });
declare!(region, b"TORNGR05", { integrity: crc32_with_header; log_storage: region; },
    { variable Event(id = 1) { step: u64, } });

fn item(id: u64) -> only::Item {
    only::Item {
        id,
        body: vec![id as u8 + 1; 40_000],
    }
}

fn settle(file: &mut VarlitFile) {
    if file.spec().commit_policy().is_transaction_marker() {
        file.commit_durable().expect("commit");
    }
    file.sync().expect("sync");
}

/// The published file before its storage grows, and after.
fn grown(spec: FormatSpec, path: &Path) -> (Vec<u8>, Vec<u8>) {
    let mut file = VarlitFile::create(spec, path).expect("create");
    file.put_keyed(&item(0)).expect("put");
    settle(&mut file);
    let mut before = std::fs::read(path).expect("read");
    for id in 1.. {
        file.put_keyed(&item(id)).expect("put");
        settle(&mut file);
        let after = std::fs::read(path).expect("read");
        if after.len() > before.len() {
            return (before, after);
        }
        before = after;
    }
    unreachable!()
}

type Open = fn(FormatSpec, &Path) -> varlit::Result<VarlitFile>;

const ROUTES: [(&str, Open); 3] = [
    ("open_readonly", |spec, path| {
        VarlitFile::open_readonly(spec, path)
    }),
    ("open", |spec, path| VarlitFile::open(spec, path)),
    ("open_recover", |spec, path| {
        VarlitFile::open_recover(spec, path)
    }),
];

fn formats() -> [(&'static str, FormatSpec); 6] {
    [
        (
            "only",
            only::Stored::spec().with_ring_bytes(FormatSpec::MIN_RING_BYTES),
        ),
        (
            "header",
            header::Stored::spec().with_ring_bytes(FormatSpec::MIN_RING_BYTES),
        ),
        (
            "payload",
            payload::Stored::spec().with_ring_bytes(FormatSpec::MIN_RING_BYTES),
        ),
        (
            "bare",
            bare::Stored::spec().with_ring_bytes(FormatSpec::MIN_RING_BYTES),
        ),
        (
            "marker",
            marker::Stored::spec().with_ring_bytes(FormatSpec::MIN_RING_BYTES),
        ),
        (
            "region",
            region::Stored::spec().with_ring_bytes(FormatSpec::MIN_RING_BYTES),
        ),
    ]
}

fn first_item(file: &VarlitFile) -> varlit::Result<only::Item> {
    let mut read = item(9);
    assert!(file.get_keyed::<only::Item>(&0, &mut read)?);
    Ok(read)
}

/// Whether a strict writer cannot tell the torn record from one of the
/// application: its block id did not arrive, or the format has no checksum
/// over a header and part of the length did.
fn ambiguous(name: &str, reached: usize) -> bool {
    match name {
        "header" => reached < 4,
        "payload" | "bare" => reached < 4 || (17..20).contains(&reached),
        _ => false,
    }
}

#[test]
fn a_growth_cut_off_anywhere_leaves_the_published_generation() {
    for (name, spec) in formats() {
        let dir = tempfile::tempdir().expect("a directory");
        let path = dir.path().join("file");
        let (before, after) = grown(spec, &path);
        for reached in 0..=40 {
            for len in [after.len(), before.len() + 100, before.len() + reached] {
                let mut torn = before.clone();
                torn.extend_from_slice(&after[before.len()..before.len() + reached]);
                torn.resize(len.max(torn.len()), 0);
                for (route, open) in ROUTES {
                    let context = format!(
                        "{name}, {route}, {reached} bytes of {}",
                        torn.len() - before.len()
                    );
                    std::fs::write(&path, &torn).expect("write");
                    let mut file = match open(spec, &path) {
                        Ok(file) => file,
                        Err(Error::CorruptTail { offset })
                            if route != "open_readonly" && ambiguous(name, reached) =>
                        {
                            assert!(offset >= before.len() as u64, "{context}");
                            assert_eq!(std::fs::read(&path).expect("read"), torn, "{context}");
                            // The policy that says a torn tail is one cuts it.
                            VarlitFile::open_recover(
                                spec.with_recovery_policy(RecoveryPolicy::TruncateTail),
                                &path,
                            )
                            .unwrap_or_else(|error| panic!("{context}: {error}"))
                        }
                        Err(error) => panic!("{context}: {error}"),
                    };
                    assert_eq!(first_item(&file).expect("read"), item(0), "{context}");
                    if ambiguous(name, reached) && reached >= 4 {
                        continue;
                    }
                    file.verify_all()
                        .unwrap_or_else(|error| panic!("{context}: {error}"));
                    if route != "open_readonly" {
                        file.put_keyed(&item(1)).expect("put");
                        settle(&mut file);
                        file.close().expect("close");
                        let file = VarlitFile::open_recover(spec, &path)
                            .unwrap_or_else(|error| panic!("{context}, reopened: {error}"));
                        assert_eq!(first_item(&file).expect("read"), item(0), "{context}");
                        file.verify_all()
                            .unwrap_or_else(|error| panic!("{context}, reopened: {error}"));
                    }
                }
            }
        }
    }
}

/// Damage to the header of storage a publication names is not a torn append:
/// no open cuts what the storage holds.
#[test]
fn damage_to_the_header_of_published_storage_cuts_nothing() {
    for (name, spec) in formats() {
        let dir = tempfile::tempdir().expect("a directory");
        let path = dir.path().join("file");
        let (_, bytes) = grown(spec, &path);
        let last = (0..bytes.len() - 32)
            .rev()
            .find(|&at| {
                bytes[at..].starts_with(&[0xF3, 0xFF, 0xFF, 0xFF])
                    && bytes[at + 5..at + 8] == [0, 0, 0xC0]
            })
            .expect("a storage record");
        for at in last..last + 32 {
            for value in [bytes[at] ^ 1, bytes[at] ^ 0x80, 0] {
                if value == bytes[at] {
                    continue;
                }
                let mut damaged = bytes.clone();
                damaged[at] = value;
                for (route, open) in ROUTES {
                    std::fs::write(&path, &damaged).expect("write");
                    let context = format!("{name}, {route}, byte {} = {value}", at - last);
                    if let Ok(file) = open(spec, &path) {
                        assert_eq!(first_item(&file).expect("read"), item(0), "{context}");
                    }
                    assert!(
                        std::fs::metadata(&path).expect("metadata").len() >= bytes.len() as u64,
                        "{context}: the open cut the file"
                    );
                }
            }
        }
    }
}

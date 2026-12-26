//! A compressed record that declares more than the format's ceiling is
//! refused before anything is decompressed.
//!
//! `max_len` in a compression policy is the reader's guard against a record
//! that expands without bound. The declared length lives in the record's
//! envelope (`record_explicit`) or in its header (`file_explicit`,
//! `format_contract`), so a hostile or damaged file can say anything there.
//! Each test writes a real record, changes only the declared length, and
//! requires every read route to refuse by name and leave the file alone.

#![cfg(feature = "compression-zstd")]

#[path = "support/pages.rs"]
mod pages;

use std::path::Path;

use varlit::{Error, FormatSpec, VarlitBlock, VarlitEmpty, VarlitFile, varlit_format};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 600, version = 1, kind = "variable")]
struct Compressible {
    #[varlit(field_id = 1)]
    id: u32,
    #[varlit(field_id = 2)]
    payload: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 601, version = 1, kind = "fixed")]
struct Fixed {
    value: u64,
}

const MAX_LEN: u64 = 65_536;

// No integrity policy on any of these: the declared length is then the only
// thing between a changed byte and the decompressor.
varlit_format! {
    pub struct RecordExplicit {
        magic: b"GCEILRE1";
        version: 1;
        endian: little;
        index: block_offset_chain;
        commit: transaction_marker(on_flush);
        compression: variable_blocks(
            zstd,
            level = fast,
            header = record_explicit,
            min_len = 32,
            only_if_smaller = true,
            max_len = 65536,
        );
        blocks: [Compressible, Fixed];
    }
}

varlit_format! {
    pub struct FileExplicit {
        magic: b"GCEILFE1";
        version: 1;
        endian: little;
        index: block_offset_chain;
        commit: transaction_marker(on_flush);
        compression: variable_blocks(
            zstd,
            level = fast,
            header = file_explicit,
            min_len = 32,
            only_if_smaller = true,
            max_len = 65536,
        );
        blocks: [Compressible, Fixed];
    }
}

varlit_format! {
    pub struct Contract {
        magic: b"GCEILFC1";
        version: 1;
        endian: little;
        schema_hash: computed;
        index: block_offset_chain;
        commit: transaction_marker(on_flush);
        compression: variable_blocks(
            zstd,
            level = fast,
            header = format_contract,
            min_len = 32,
            only_if_smaller = true,
            max_len = 65536,
        );
        blocks: [Compressible, Fixed];
    }
}

/// The declared format with an open digest, so that a lazy open reaches the
/// records without framing them first.
fn with_digest(spec: FormatSpec) -> FormatSpec {
    spec.with_index_policy(spec.index_policy().with_open_digest_on_flush(true))
}

fn value(id: u32) -> Compressible {
    Compressible {
        id,
        payload: vec![b'A' + id as u8; 16 * 1024],
    }
}

/// A fixed record, the compressed record under test, and one more of each
/// behind it. Returns the index entry of the first compressed record.
fn write(spec: FormatSpec, path: &Path) -> varlit::Result<varlit::RecordIndexEntry> {
    let mut file = spec.create(path)?;
    file.push(&Fixed { value: 1 })?;
    file.push(&value(1))?;
    file.push(&Fixed { value: 2 })?;
    file.push(&value(2))?;
    file.commit()?;
    drop(file);
    let file = spec.open_readonly(path)?;
    let entry = crate::pages::all_entries!(file)
        .into_iter()
        .find(|entry| entry.block_id() == Compressible::ID)
        .expect("a compressed record");
    assert!(entry.is_compressed(), "the fixture must compress");
    Ok(entry)
}

type Read = varlit::Result<Compressible>;

/// The first compressed record, through every read a handle without a
/// directory offers. The entry comes from the block chain, so it is rebuilt
/// from the record's own header on every call.
fn read_routes(file: &VarlitFile) -> Vec<(&'static str, Read)> {
    let oldest = || -> varlit::Result<varlit::RecordIndexEntry> {
        let mut oldest = None;
        for entry in file.block_chain(Compressible::ID)? {
            oldest = Some(entry?);
        }
        Ok(oldest.expect("the chain reaches the first record"))
    };
    let mut routes: Vec<(&'static str, Read)> = Vec::new();
    routes.push((
        "blocks",
        crate::pages::all_blocks!(file, Compressible).map(|blocks| blocks.0[0].clone()),
    ));
    routes.push(("read_block_at", {
        oldest().and_then(|entry| {
            let mut out = Compressible::empty();
            file.read_block_at::<Compressible>(entry.record_offset(), &mut Vec::new(), &mut out)?;
            Ok(out)
        })
    }));
    routes.push(("decode_block_into", {
        oldest().and_then(|entry| {
            let mut out = Compressible::empty();
            file.decode_block_into(&entry, &mut Vec::new(), &mut out)?;
            Ok(out)
        })
    }));
    routes.push(("read_logical_payload_into", {
        oldest().and_then(|entry| {
            let mut logical = Vec::new();
            file.read_logical_payload_into(&entry, &mut logical)?;
            varlit::decode_from_slice::<Compressible>(&logical, varlit::Endian::Little)
        })
    }));
    routes.push(("record_map walk", {
        (|| {
            let mut buffer = Vec::new();
            let mut map = file.record_map(&mut buffer)?;
            map.fill()?;
            let entry = map
                .entries()
                .iter()
                .find(|entry| entry.block_id() == Compressible::ID)
                .expect("a compressed record")
                .clone();
            let mut out = Compressible::empty();
            file.decode_block_into(&entry, &mut Vec::new(), &mut out)?;
            Ok(out)
        })()
    }));
    #[cfg(feature = "mmap")]
    routes.push(("mmap decode_block_into", {
        oldest().and_then(|entry| {
            // SAFETY: the file is not modified while the mapping is alive.
            let mmap = unsafe { file.mmap_payloads() }?;
            let mut out = Compressible::empty();
            mmap.decode_block_into(&entry, &mut Vec::new(), &mut out)?;
            Ok(out)
        })
    }));
    routes
}

type Open = fn(FormatSpec, &Path) -> varlit::Result<VarlitFile>;

/// The opens that frame every record.
fn scanning_opens() -> [(&'static str, Open); 4] {
    [
        ("open_readonly", |spec, path| {
            VarlitFile::open_readonly(spec, path)
        }),
        ("open_readonly_scan", |spec, path| {
            VarlitFile::open_readonly_scan(spec, path)
        }),
        ("open", |spec, path| VarlitFile::open(spec, path)),
        ("open_recover", |spec, path| {
            VarlitFile::open_recover(spec, path)
        }),
    ]
}

/// The baseline: on the untouched file every open succeeds and every route
/// returns the value. Without it a route that always failed would pass the
/// refusal checks below.
fn assert_everything_reads(spec: FormatSpec, path: &Path) {
    for (name, open) in scanning_opens() {
        let file = open(spec, path).unwrap_or_else(|error| panic!("{name}: {error:?}"));
        for (route, result) in read_routes(&file) {
            assert_eq!(result.unwrap(), value(1), "{name}: {route}");
        }
    }
    let file = VarlitFile::open_readonly_lazy(spec, path).unwrap();
    for (route, result) in read_routes(&file) {
        assert_eq!(result.unwrap(), value(1), "lazy: {route}");
    }
    let blocks = crate::pages::all_blocks!(file, Fixed).unwrap();
    assert_eq!(blocks.0, vec![Fixed { value: 1 }, Fixed { value: 2 }]);
}

/// Every open that frames the record refuses with `expected`; an open that
/// frames nothing succeeds and then every read of the record refuses. Nothing
/// changes the file, a writer open included.
fn assert_everything_refuses(spec: FormatSpec, path: &Path, expected: fn(&Error) -> bool) {
    let bytes = std::fs::read(path).unwrap();
    for (name, open) in scanning_opens() {
        match open(spec, path) {
            Err(error) if expected(&error) => {}
            Err(error) => panic!("{name}: {error:?}"),
            Ok(_) => panic!("{name}: opened a file it should have refused"),
        }
        assert!(
            std::fs::read(path).unwrap() == bytes,
            "{name}: a refused open changed the file"
        );
    }
    let file = VarlitFile::open_readonly_lazy(spec, path).unwrap();
    for (route, result) in read_routes(&file) {
        match result {
            Err(error) if expected(&error) => {}
            other => panic!("lazy: {route}: {other:?}"),
        }
    }
    drop(file);
    assert!(
        std::fs::read(path).unwrap() == bytes,
        "a refused read changed the file"
    );
}

fn over_the_ceiling(error: &Error) -> bool {
    matches!(
        error,
        Error::DecompressedLengthLimitExceeded { actual, limit }
            if *actual == MAX_LEN + 1 && *limit == MAX_LEN
    )
}

fn invalid_header(error: &Error) -> bool {
    matches!(error, Error::InvalidCompressionHeader)
}

fn patch(path: &Path, at: u64, bytes: &[u8]) {
    let mut file = std::fs::read(path).unwrap();
    file[at as usize..at as usize + bytes.len()].copy_from_slice(bytes);
    std::fs::write(path, file).unwrap();
}

/// Where a `record_explicit` envelope keeps the length it decompresses to:
/// after the magic, the version, the algorithm, the level kind, a reserved
/// byte and the exact level.
const ENVELOPE_LEN_AT: u64 = 12;

#[test]
fn an_envelope_declaring_more_than_the_ceiling_is_refused_on_every_route() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("envelope.varlit");
    let spec = with_digest(RecordExplicit::spec());
    let entry = write(spec, &path)?;
    assert_everything_reads(spec, &path);

    let at = entry.payload_offset() + ENVELOPE_LEN_AT;
    let declared = u64::from_le_bytes(
        std::fs::read(&path)?[at as usize..at as usize + 8]
            .try_into()
            .unwrap(),
    );
    assert!(
        (16 * 1024..MAX_LEN).contains(&declared),
        "the envelope length is where the test expects it: {declared}"
    );
    patch(&path, at, &(MAX_LEN + 1).to_le_bytes());
    assert_everything_refuses(spec, &path, over_the_ceiling);

    // Put back, the record reads again: nothing else was disturbed.
    patch(&path, at, &declared.to_le_bytes());
    assert_everything_reads(spec, &path);
    Ok(())
}

/// Finds the length hint in the record header: the one place in the header's
/// bytes that holds the value's encoded length.
fn hint_offset(path: &Path, entry: &varlit::RecordIndexEntry, logical_len: u32) -> u64 {
    let bytes = std::fs::read(path).unwrap();
    let header = &bytes[entry.record_offset() as usize..entry.payload_offset() as usize];
    let found: Vec<usize> = header
        .windows(4)
        .enumerate()
        .filter(|(_, window)| *window == logical_len.to_le_bytes())
        .map(|(at, _)| at)
        .collect();
    assert_eq!(found.len(), 1, "one length hint in the record header");
    entry.record_offset() + found[0] as u64
}

fn header_hint_cases(spec: FormatSpec, name: &str) -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join(format!("{name}.varlit"));
    let spec = with_digest(spec);
    let entry = write(spec, &path)?;
    assert_everything_reads(spec, &path);

    let logical_len = varlit::encode_to_vec(&value(1), varlit::Endian::Little)?.len() as u32;
    let at = hint_offset(&path, &entry, logical_len);

    patch(&path, at, &(MAX_LEN as u32 + 1).to_le_bytes());
    assert_everything_refuses(spec, &path, over_the_ceiling);

    // These two modes have no envelope, so a hint of zero leaves nothing to
    // size the output by.
    patch(&path, at, &0u32.to_le_bytes());
    assert_everything_refuses(spec, &path, invalid_header);

    patch(&path, at, &logical_len.to_le_bytes());
    assert_everything_reads(spec, &path);
    Ok(())
}

#[test]
fn a_file_explicit_hint_above_the_ceiling_or_absent_is_refused_on_every_route() -> varlit::Result<()>
{
    header_hint_cases(FileExplicit::spec(), "file-explicit")
}

#[test]
fn a_format_contract_hint_above_the_ceiling_or_absent_is_refused_on_every_route()
-> varlit::Result<()> {
    header_hint_cases(Contract::spec(), "format-contract")
}

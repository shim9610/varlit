//! The framed container markers. A format with a variable block in a
//! positional slot writes `VARVF1`, `VARVF2` (header extensions) or `VARVF3`
//! (record footers); each is written, reopened and appended to here, and a
//! marker that disagrees with the format about footers or extensions is
//! refused without touching the file.

use std::path::Path;

use varlit::{Error, FormatSpec, VarlitBlock, VarlitEmpty, VarlitFile, varlit_format};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 60, version = 1, kind = "variable")]
struct Item {
    #[varlit(field_id = 1)]
    a: u64,
    #[varlit(field_id = 2)]
    name: String,
}

/// A `Vec` of variable blocks: each element is a positional slot.
#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 61, version = 1, kind = "variable")]
struct Outer {
    #[varlit(field_id = 1)]
    items: Vec<Item>,
}

/// A fixed block with a variable block before its last field.
#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 62, version = 1, kind = "fixed")]
struct InnerTail {
    inner: Item,
    tail: u32,
}

// The three formats share a magic and a literal schema hash so that a file
// of one can be offered to another.
varlit_format! {
    struct Bare {
        magic: b"FRAMEGAP";
        version: 1;
        endian: little;
        schema_hash: 5;
        blocks: [Item, Outer, InnerTail];
    }
}

varlit_format! {
    struct Footed {
        magic: b"FRAMEGAP";
        version: 1;
        endian: little;
        schema_hash: 5;
        commit: record_footer;
        blocks: [Item, Outer, InnerTail];
    }
}

varlit_format! {
    struct Extended {
        magic: b"FRAMEGAP";
        version: 1;
        endian: little;
        schema_hash: 5;
        integrity: crc32;
        recovery: truncate_tail;
        index: [scan_on_open];
        commit: transaction_marker(explicit, linked);
        blocks: [Item, Outer, InnerTail];
    }
}

const MAGIC_LEN: usize = 8;

fn item(i: u64) -> Item {
    Item {
        a: i * 7 + 1,
        name: "x".repeat(i as usize % 5),
    }
}

fn items(n: u64) -> Vec<Item> {
    (0..n).map(item).collect()
}

fn marker(path: &Path) -> [u8; 6] {
    std::fs::read(path).unwrap()[MAGIC_LEN..MAGIC_LEN + 6]
        .try_into()
        .unwrap()
}

fn read_all<T: VarlitBlock + VarlitEmpty>(file: &VarlitFile) -> Vec<T> {
    let mut out = Vec::new();
    file.decode_blocks_into(&mut out).expect("read blocks");
    out
}

fn commit(file: &mut VarlitFile) -> varlit::Result<()> {
    if file.spec().commit_policy().linked() {
        file.commit_durable()?;
    } else {
        file.sync()?;
    }
    Ok(())
}

fn write(spec: FormatSpec, path: &Path) -> varlit::Result<()> {
    let mut file = VarlitFile::create(spec, path)?;
    for n in [0, 1, 4] {
        file.push(&Outer { items: items(n) })?;
    }
    file.push(&InnerTail {
        inner: item(3),
        tail: 9,
    })?;
    commit(&mut file)
}

fn check(file: &VarlitFile, appended: bool) {
    let mut expected = vec![items(0), items(1), items(4)];
    if appended {
        expected.push(items(2));
    }
    assert_eq!(
        read_all::<Outer>(file)
            .into_iter()
            .map(|outer| outer.items)
            .collect::<Vec<_>>(),
        expected
    );
    assert_eq!(
        read_all::<InnerTail>(file),
        [InnerTail {
            inner: item(3),
            tail: 9
        }]
    );
}

/// Writes, reopens read-only, appends through a reopened writer and reads
/// again; the marker stays what the format writes.
fn round_trip(spec: FormatSpec, path: &Path, expected: &[u8; 6]) -> varlit::Result<()> {
    write(spec, path)?;
    assert_eq!(&marker(path), expected);
    check(&VarlitFile::open_readonly(spec, path)?, false);
    {
        let mut file = VarlitFile::open(spec, path)?;
        check(&file, false);
        file.push(&Outer { items: items(2) })?;
        commit(&mut file)?;
    }
    assert_eq!(&marker(path), expected);
    check(&VarlitFile::open_readonly(spec, path)?, true);
    Ok(())
}

#[test]
fn a_record_footer_format_with_positional_variable_blocks_writes_and_reads_varvf3()
-> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    assert!(Footed::spec().commit_policy().requires_record_footer());
    round_trip(Footed::spec(), &dir.path().join("footed.vl"), b"VARVF3")
}

#[test]
fn a_header_extension_format_with_positional_variable_blocks_writes_and_reads_varvf2()
-> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    assert!(!Extended::spec().commit_policy().requires_record_footer());
    round_trip(Extended::spec(), &dir.path().join("extended.vl"), b"VARVF2")
}

#[test]
fn a_bare_format_with_positional_variable_blocks_writes_and_reads_varvf1() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    round_trip(Bare::spec(), &dir.path().join("bare.vl"), b"VARVF1")
}

/// Both open routes refuse with `expected` and leave the bytes alone.
fn assert_refused(spec: FormatSpec, path: &Path, expected: fn(&Error) -> bool) {
    let before = std::fs::read(path).unwrap();
    for error in [
        VarlitFile::open_readonly(spec, path).expect_err("refused"),
        VarlitFile::open(spec, path).expect_err("refused"),
    ] {
        assert!(expected(&error), "{error:?}");
    }
    assert_eq!(std::fs::read(path).unwrap(), before);
}

#[test]
fn a_marker_whose_footers_disagree_with_the_format_is_refused() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let unsupported = |error: &Error| matches!(error, Error::UnsupportedContainer);

    // Records with footers, offered to formats that frame none.
    let footed = dir.path().join("footed.vl");
    write(Footed::spec(), &footed)?;
    assert_refused(Bare::spec(), &footed, unsupported);
    assert_refused(Extended::spec(), &footed, unsupported);

    // Records without footers, offered to a format that frames them.
    let bare = dir.path().join("bare.vl");
    write(Bare::spec(), &bare)?;
    assert_refused(Footed::spec(), &bare, unsupported);
    let extended = dir.path().join("extended.vl");
    write(Extended::spec(), &extended)?;
    assert_refused(Footed::spec(), &extended, unsupported);
    Ok(())
}

#[test]
fn an_extension_marker_with_an_empty_extension_region_is_refused() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("empty-extension.vl");
    write(Bare::spec(), &path)?;
    // No writer emits a length field for an empty region. Give the file one:
    // the `VARVF2` marker and a zero `u32` after the fixed header fields
    // (marker, version, endian, flags, schema hash).
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[MAGIC_LEN..MAGIC_LEN + 6].copy_from_slice(b"VARVF2");
    let length_at = MAGIC_LEN + 6 + 2 + 1 + 1 + 8;
    bytes.splice(length_at..length_at, [0u8; 4]);
    std::fs::write(&path, &bytes).unwrap();

    assert_refused(Bare::spec(), &path, |error| {
        matches!(error, Error::InvalidCompressionHeader)
    });
    Ok(())
}

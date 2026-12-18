//! A `kind = "variable"` block in every nested position (#196).
//!
//! A variable block is its field records and nothing else: its decode reads
//! records until its input ends. As a whole record and as a field of a
//! variable block it has a bounded input already. In a positional slot (an
//! element of a `Vec`, array or tuple, a map key or value, an `Option`'s
//! value, a field of a fixed block) it is written behind a `u64` length, and
//! a file whose format has such a block says so with a `VARVF` container
//! marker. Files written before (`VARVE`) are read by the rule they were
//! written with, and a format without such a block writes the bytes it wrote
//! before.

#[path = "support/pages.rs"]
mod pages;

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use varlit::{
    Endian, Error, FormatSpec, VarlitBlock, VarlitEmpty, VarlitFile, decode_from_slice,
    encode_to_vec, varlit_format,
};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 60, version = 1, kind = "variable")]
struct Item {
    #[varlit(field_id = 1)]
    a: u64,
    #[varlit(field_id = 2)]
    name: String,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 61, version = 1, kind = "variable")]
struct Outer {
    #[varlit(field_id = 1)]
    items: Vec<Item>,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 62, version = 1, kind = "fixed")]
struct InnerTail {
    inner: Item,
    tail: u32,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 63, version = 1, kind = "fixed")]
struct Pair {
    a: Item,
    b: Item,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 64, version = 1, kind = "variable")]
struct Shapes {
    #[varlit(field_id = 1)]
    opt: Option<Item>,
    #[varlit(field_id = 2)]
    arr: [Item; 3],
    #[varlit(field_id = 3)]
    tup: (Item, u32),
    #[varlit(field_id = 4)]
    map: BTreeMap<u32, Item>,
    #[varlit(field_id = 5)]
    hash: HashMap<u32, Item>,
    #[varlit(field_id = 6)]
    none: Option<Item>,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 65, version = 1, kind = "variable")]
struct Group {
    #[varlit(field_id = 1)]
    label: String,
    #[varlit(field_id = 2)]
    items: Vec<Item>,
}

/// A variable block holding a `Vec` of variable blocks that each hold a
/// `Vec` of variable blocks, beside a `Vec` of fixed blocks that hold one.
#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 66, version = 1, kind = "variable")]
struct Tree {
    #[varlit(field_id = 1)]
    groups: Vec<Group>,
    #[varlit(field_id = 2)]
    tails: Vec<InnerTail>,
}

/// A fixed block that ends in a variable block: readable under the rule of
/// 0.13, so a file of that rule holds it.
#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 67, version = 1, kind = "fixed")]
struct TailItem {
    tail: u32,
    inner: Item,
}

/// A variable block holding a variable block as a field: no positional slot.
#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 68, version = 1, kind = "variable")]
struct Holder {
    #[varlit(field_id = 1)]
    item: Item,
    #[varlit(field_id = 2)]
    n: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 69, version = 1, kind = "fixed")]
struct Point {
    x: u32,
    y: i16,
}

varlit_format! {
    pub struct Nested {
        magic: b"NVB1";
        version: 1;
        endian: little;
        blocks: [Item, Outer, InnerTail, Pair, Shapes, Group, Tree, TailItem, Holder, Point];
    }
}

varlit_format! {
    pub struct NestedRegion {
        magic: b"NVB2";
        version: 1;
        endian: little;
        schema_hash: computed;
        blocks: [Item, Outer, InnerTail, Pair, Tree];
    }
}

// The declaration the legacy fixture below was written from: a `Vec` with
// one variable block and a fixed block that ends in one, the two shapes
// the rule of 0.13 reads back.
varlit_format! {
    pub struct Legacy {
        magic: b"NVB3";
        version: 1;
        endian: little;
        blocks: [Item, Outer, TailItem, Holder];
    }
}

// No block puts a variable block in a positional slot.
varlit_format! {
    pub struct Plain {
        magic: b"NVB4";
        version: 1;
        endian: little;
        blocks: [Item, Holder, Point];
    }
}

fn item(i: u64) -> Item {
    Item {
        a: i * 7 + 1,
        name: format!("item-{i}"),
    }
}

fn items(n: u64) -> Vec<Item> {
    (0..n).map(item).collect()
}

fn shapes() -> Shapes {
    Shapes {
        opt: Some(item(1)),
        arr: [item(2), item(3), item(4)],
        tup: (item(5), 0xdead_beef),
        map: (0..4).map(|k| (k, item(10 + u64::from(k)))).collect(),
        hash: (0..3).map(|k| (k, item(20 + u64::from(k)))).collect(),
        none: None,
    }
}

fn tree() -> Tree {
    Tree {
        groups: (0..3)
            .map(|g| Group {
                label: format!("group-{g}"),
                items: items(g + 1),
            })
            .collect(),
        tails: (0..2)
            .map(|i| InnerTail {
                inner: item(30 + i),
                tail: i as u32,
            })
            .collect(),
    }
}

fn round_trip<T>(value: &T)
where
    T: varlit::VarlitEncode + varlit::VarlitDecode + PartialEq + std::fmt::Debug,
{
    for endian in [Endian::Little, Endian::Big] {
        let bytes = encode_to_vec(value, endian).expect("encode");
        let decoded: T = decode_from_slice(&bytes, endian).expect("decode");
        assert_eq!(&decoded, value, "{endian:?}");
        let mut into = decode_from_slice::<T>(&bytes, endian).expect("decode");
        varlit::decode_from_slice_into(&bytes, endian, &mut into).expect("decode into");
        assert_eq!(&into, value, "{endian:?} into");
    }
}

#[test]
fn a_vec_of_variable_blocks_round_trips_through_the_codec() {
    for n in [0, 1, 2, 5] {
        round_trip(&Outer { items: items(n) });
        round_trip(&items(n));
    }
}

#[test]
fn a_fixed_block_with_variable_block_fields_round_trips() {
    round_trip(&InnerTail {
        inner: item(1),
        tail: 7,
    });
    round_trip(&Pair {
        a: item(1),
        b: item(2),
    });
    round_trip(&TailItem {
        tail: 3,
        inner: item(4),
    });
}

#[test]
fn every_container_of_variable_blocks_round_trips() {
    round_trip(&shapes());
    round_trip(&Some(item(1)));
    round_trip(&[item(1), item(2), item(3)]);
    round_trip(&(item(1), 9u32));
    round_trip(&(9u32, item(1), item(2)));
    round_trip(
        &(0..3)
            .map(|k| (k, item(k.into())))
            .collect::<BTreeMap<u32, Item>>(),
    );
    round_trip(&tree());
    round_trip(&vec![tree(), tree()]);
}

/// A decode into a value that already holds elements reuses them, and must
/// leave exactly what a fresh decode would.
#[test]
fn an_in_place_decode_over_longer_and_shorter_values_matches_a_fresh_one() {
    for (before, after) in [(5, 2), (2, 5), (3, 3)] {
        let bytes = encode_to_vec(
            &Outer {
                items: items(after),
            },
            Endian::Little,
        )
        .unwrap();
        let mut out = Outer {
            items: items(before + 100),
        };
        out.items.truncate(before as usize);
        varlit::decode_from_slice_into(&bytes, Endian::Little, &mut out).unwrap();
        assert_eq!(out.items, items(after));
    }
}

/// The positional framing is the `u64` length a variable block's field
/// already carries, in front of the block's own bytes.
#[test]
fn a_positional_variable_block_is_its_length_then_its_bytes() {
    let one = encode_to_vec(&item(1), Endian::Little).unwrap();
    let two = encode_to_vec(&item(2), Endian::Little).unwrap();

    let mut expected = 2u64.to_le_bytes().to_vec();
    for bytes in [&one, &two] {
        expected.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
        expected.extend_from_slice(bytes);
    }
    assert_eq!(
        encode_to_vec(&vec![item(1), item(2)], Endian::Little).unwrap(),
        expected
    );

    // A fixed block: each field in order, a variable one behind its length,
    // the last one included.
    let mut expected = (one.len() as u64).to_le_bytes().to_vec();
    expected.extend_from_slice(&one);
    expected.extend_from_slice(&7u32.to_le_bytes());
    let fixed = InnerTail {
        inner: item(1),
        tail: 7,
    };
    assert_eq!(encode_to_vec(&fixed, Endian::Little).unwrap(), expected);
    let mut expected = 3u32.to_le_bytes().to_vec();
    expected.extend_from_slice(&(one.len() as u64).to_le_bytes());
    expected.extend_from_slice(&one);
    let last = TailItem {
        tail: 3,
        inner: item(1),
    };
    assert_eq!(encode_to_vec(&last, Endian::Little).unwrap(), expected);

    // A length that runs past the slot is refused, not read past.
    let mut bytes = encode_to_vec(&vec![item(1)], Endian::Little).unwrap();
    bytes[8..16].copy_from_slice(&(u64::MAX / 2).to_le_bytes());
    assert!(matches!(
        decode_from_slice::<Vec<Item>>(&bytes, Endian::Little),
        Err(Error::UnexpectedEof | Error::LengthOverflow { .. })
    ));
    // A frame shorter than its block leaves the block incomplete.
    let mut bytes = encode_to_vec(&vec![item(1)], Endian::Little).unwrap();
    bytes[8..16].copy_from_slice(&((one.len() - 1) as u64).to_le_bytes());
    assert!(decode_from_slice::<Vec<Item>>(&bytes, Endian::Little).is_err());
}

/// The two places a variable block was always delimited keep their bytes: a
/// whole record is its field records, and a variable block's field is one
/// field record whose payload is the inner block's field records.
#[test]
fn top_level_and_variable_field_bytes_are_unchanged() {
    let value = item(1);
    let mut expected = Vec::new();
    expected.extend_from_slice(&1u32.to_le_bytes());
    expected.extend_from_slice(&(varlit::WireType::U64 as u16).to_le_bytes());
    expected.extend_from_slice(&0u16.to_le_bytes());
    expected.extend_from_slice(&8u64.to_le_bytes());
    expected.extend_from_slice(&value.a.to_le_bytes());
    expected.extend_from_slice(&2u32.to_le_bytes());
    expected.extend_from_slice(&(varlit::WireType::String as u16).to_le_bytes());
    expected.extend_from_slice(&0u16.to_le_bytes());
    expected.extend_from_slice(&(8 + value.name.len() as u64).to_le_bytes());
    expected.extend_from_slice(&(value.name.len() as u64).to_le_bytes());
    expected.extend_from_slice(value.name.as_bytes());
    assert_eq!(encode_to_vec(&value, Endian::Little).unwrap(), expected);

    let holder = Holder { item: value, n: 5 };
    let mut nested = Vec::new();
    nested.extend_from_slice(&1u32.to_le_bytes());
    nested.extend_from_slice(&(varlit::WireType::Nested as u16).to_le_bytes());
    nested.extend_from_slice(&0u16.to_le_bytes());
    nested.extend_from_slice(&(expected.len() as u64).to_le_bytes());
    nested.extend_from_slice(&expected);
    nested.extend_from_slice(&2u32.to_le_bytes());
    nested.extend_from_slice(&(varlit::WireType::U64 as u16).to_le_bytes());
    nested.extend_from_slice(&0u16.to_le_bytes());
    nested.extend_from_slice(&8u64.to_le_bytes());
    nested.extend_from_slice(&5u64.to_le_bytes());
    assert_eq!(encode_to_vec(&holder, Endian::Little).unwrap(), nested);
    round_trip(&holder);
}

fn read_all<T>(file: &VarlitFile) -> Vec<T>
where
    T: VarlitBlock + VarlitEmpty,
{
    pages::all_blocks!(file, T).expect("read blocks").0
}

fn marker(path: &Path, magic_len: usize) -> [u8; 6] {
    let bytes = std::fs::read(path).unwrap();
    bytes[magic_len..magic_len + 6].try_into().unwrap()
}

fn write_every_shape(spec: FormatSpec, path: &Path) -> varlit::Result<()> {
    let mut file = VarlitFile::create(spec, path)?;
    for n in [0, 1, 2, 5] {
        file.push(&Outer { items: items(n) })?;
    }
    file.push(&InnerTail {
        inner: item(1),
        tail: 7,
    })?;
    file.push(&Pair {
        a: item(2),
        b: item(3),
    })?;
    file.push(&tree())?;
    file.sync()?;
    Ok(())
}

fn check_every_shape(file: &VarlitFile) {
    let outers = read_all::<Outer>(file);
    assert_eq!(
        outers.iter().map(|o| o.items.clone()).collect::<Vec<_>>(),
        [items(0), items(1), items(2), items(5)]
    );
    assert_eq!(
        read_all::<InnerTail>(file),
        [InnerTail {
            inner: item(1),
            tail: 7
        }]
    );
    assert_eq!(
        read_all::<Pair>(file),
        [Pair {
            a: item(2),
            b: item(3)
        }]
    );
    assert_eq!(read_all::<Tree>(file), [tree()]);
}

#[test]
fn every_shape_survives_push_sync_reopen_and_read() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nested.varlit");
    {
        let mut file = VarlitFile::create(Nested::spec(), &path)?;
        for n in [0, 1, 2, 5] {
            file.push(&Outer { items: items(n) })?;
        }
        file.push(&InnerTail {
            inner: item(1),
            tail: 7,
        })?;
        file.push(&Pair {
            a: item(2),
            b: item(3),
        })?;
        file.push(&shapes())?;
        file.push(&tree())?;
        file.push(&TailItem {
            tail: 4,
            inner: item(5),
        })?;
        file.sync()?;
        // Read back through the writer before it is closed.
        check_every_shape(&file);
    }
    assert_eq!(&marker(&path, 4), b"VARVF1");
    let file = VarlitFile::open_readonly(Nested::spec(), &path)?;
    check_every_shape(&file);
    assert_eq!(read_all::<Shapes>(&file), [shapes()]);
    assert_eq!(
        read_all::<TailItem>(&file),
        [TailItem {
            tail: 4,
            inner: item(5)
        }]
    );
    drop(file);

    // A writer reopened on the file appends by the file's rule.
    {
        let mut file = VarlitFile::open(Nested::spec(), &path)?;
        file.push(&Outer { items: items(3) })?;
        file.sync()?;
    }
    let file = VarlitFile::open_readonly(Nested::spec(), &path)?;
    assert_eq!(read_all::<Outer>(&file).last().unwrap().items, items(3));
    Ok(())
}

#[test]
fn a_log_region_file_holds_every_shape() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("region.varlit");
    assert!(NestedRegion::spec().log_region_by_default());
    write_every_shape(NestedRegion::spec(), &path)?;
    let file = VarlitFile::open_readonly(NestedRegion::spec(), &path)?;
    assert_eq!(file.spec().log_storage(), varlit::LogStorage::Region);
    check_every_shape(&file);
    Ok(())
}

/// A file of the `Legacy` declaration written by the build before positional
/// framing (the base of this change, whose container markers and codec bytes
/// are those of 0.13.x): `Outer { items: [item(1)] }`, then
/// `TailItem { tail: 9, inner: item(2) }`, then `Holder { item: item(3), n: 4 }`.
const LEGACY_FILE: &[u8] = include_bytes!("fixtures/positional-unframed/legacy.varlit");

/// A file of the `Plain` declaration written by that same build: `item(1)`,
/// `Holder { item: item(2), n: 3 }` and `Point { x: 4, y: -5 }`.
const PLAIN_FILE: &[u8] = include_bytes!("fixtures/positional-unframed/plain.varlit");

fn write_plain(path: &Path) -> varlit::Result<()> {
    let mut file = VarlitFile::create(Plain::spec(), path)?;
    file.push(&item(1))?;
    file.push(&Holder {
        item: item(2),
        n: 3,
    })?;
    file.push(&Point { x: 4, y: -5 })?;
    file.sync()?;
    Ok(())
}

#[test]
fn a_file_written_by_the_unframed_rule_reads_the_same_values() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("legacy.varlit");
    std::fs::write(&path, LEGACY_FILE).unwrap();
    assert_eq!(&marker(&path, 4), b"VARVE1");
    // A new file of this declaration would be framed; the old one is read by
    // the rule its marker records.
    let fresh = dir.path().join("fresh.varlit");
    VarlitFile::create(Legacy::spec(), &fresh)?;
    assert_eq!(&marker(&fresh, 4), b"VARVF1");

    let check = |file: &VarlitFile| {
        assert_eq!(
            read_all::<Outer>(file),
            [Outer {
                items: items(2)[1..].to_vec()
            }]
        );
        assert_eq!(
            read_all::<TailItem>(file),
            [TailItem {
                tail: 9,
                inner: item(2)
            }]
        );
        assert_eq!(
            read_all::<Holder>(file),
            [Holder {
                item: item(3),
                n: 4
            }]
        );
    };
    check(&VarlitFile::open_readonly(Legacy::spec(), &path)?);
    {
        // Appended to by its own rule: a record that reads back under it
        // still does, and the file keeps its marker.
        let mut file = VarlitFile::open(Legacy::spec(), &path)?;
        check(&file);
        file.push(&TailItem {
            tail: 10,
            inner: item(6),
        })?;
        file.sync()?;
    }
    assert_eq!(&marker(&path, 4), b"VARVE1");
    let file = VarlitFile::open_readonly(Legacy::spec(), &path)?;
    assert_eq!(read_all::<TailItem>(&file).len(), 2);
    assert_eq!(
        read_all::<TailItem>(&file)[1],
        TailItem {
            tail: 10,
            inner: item(6)
        }
    );
    Ok(())
}

#[test]
fn a_format_without_positional_variable_blocks_writes_the_bytes_it_wrote_before()
-> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("plain.varlit");
    write_plain(&path)?;
    assert_eq!(&marker(&path, 4), b"VARVE1");
    assert_eq!(std::fs::read(&path).unwrap(), PLAIN_FILE);
    let file = VarlitFile::open_readonly(Plain::spec(), &path)?;
    assert_eq!(read_all::<Item>(&file), [item(1)]);
    assert_eq!(
        read_all::<Holder>(&file),
        [Holder {
            item: item(2),
            n: 3
        }]
    );
    assert_eq!(read_all::<Point>(&file), [Point { x: 4, y: -5 }]);
    Ok(())
}

/// A marker of neither family is refused, as a build that knows only
/// `VARVE` refuses `VARVF`.
#[test]
fn an_unknown_container_marker_is_refused() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("unknown.varlit");
    write_plain(&path)?;
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[4..10].copy_from_slice(b"VARVG1");
    std::fs::write(&path, &bytes).unwrap();
    assert!(matches!(
        VarlitFile::open_readonly(Plain::spec(), &path),
        Err(Error::UnsupportedContainer)
    ));
    Ok(())
}

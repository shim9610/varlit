//! Values that put a variable block in a positional slot, written where that
//! slot carries no length: a file of the `VARVE` family (0.13 and earlier, or
//! a format whose own blocks need no framing) and a merge op whose type the
//! format does not declare.
//!
//! A variable block reads to the end of its input. Under the unframed rule a
//! byte written after one in the same bounded region is read as part of it,
//! so such a value is refused before anything is written, as 0.13.3 and later
//! refuse it; the shapes that rule reads back are still written. A `KeyRef`
//! to a keyed block whose key is a variable block is framed like that key.

use std::collections::BTreeMap;
use std::path::Path;

use varlit::{
    Endian, Error, KeyRef, VarlitBlock, VarlitFile, VarlitMerge, decode_from_slice, encode_to_vec,
    varlit_format,
};

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, VarlitBlock)]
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
#[varlit(id = 67, version = 1, kind = "fixed")]
struct TailItem {
    tail: u32,
    inner: Item,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 68, version = 1, kind = "variable")]
struct Holder {
    #[varlit(field_id = 1)]
    item: Item,
    #[varlit(field_id = 2)]
    n: u64,
}

// The declaration of the legacy fixture (see codec_nested_variable_blocks.rs).
varlit_format! {
    pub struct Legacy {
        magic: b"NVB3";
        version: 1;
        endian: little;
        blocks: [Item, Outer, TailItem, Holder];
    }
}

const LEGACY_FILE: &[u8] = include_bytes!("fixtures/positional-unframed/legacy.varlit");

fn item(i: u64) -> Item {
    Item {
        a: i * 7 + 1,
        name: format!("item-{i}"),
    }
}

fn is_refused<T: std::fmt::Debug>(result: varlit::Result<T>) -> bool {
    matches!(result, Err(Error::InvalidCanonicalEncoding(message)) if message.contains("no length of its own"))
}

#[test]
fn a_legacy_file_refuses_what_its_rule_cannot_read_back() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("legacy.varlit");
    std::fs::write(&path, LEGACY_FILE).unwrap();
    {
        let mut file = VarlitFile::open(Legacy::spec(), &path)?;
        // Two variable blocks in one `Vec`: the first would read the second.
        assert!(is_refused(file.push(&Outer {
            items: vec![item(1), item(2)]
        })));
        // The shapes the rule reads back are still written.
        file.push(&Outer {
            items: vec![item(3)],
        })?;
        file.push(&TailItem {
            tail: 4,
            inner: item(5),
        })?;
        file.sync()?;
    }
    let file = VarlitFile::open_readonly(Legacy::spec(), &path)?;
    let mut outers = Vec::new();
    file.decode_blocks_into::<Outer>(&mut outers)?;
    assert_eq!(outers.len(), 2);
    assert_eq!(outers[1].items, [item(3)]);
    let mut tails = Vec::new();
    file.decode_blocks_into::<TailItem>(&mut tails)?;
    assert_eq!(
        tails[1],
        TailItem {
            tail: 4,
            inner: item(5)
        }
    );
    Ok(())
}

// A keyed block whose own fields need no framing, so a new file of a format
// of only it keeps the unframed rule; its merge op puts variable blocks in
// positional slots.
#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 71, version = 1, kind = "variable", key = "id")]
struct Acc {
    #[varlit(field_id = 1)]
    id: u64,
    #[varlit(field_id = 2)]
    names: Vec<String>,
}

impl VarlitMerge for Acc {
    type Op = Vec<Item>;
    fn apply_op(&mut self, op: Self::Op) -> varlit::Result<()> {
        self.names.extend(op.into_iter().map(|item| item.name));
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Default, VarlitBlock)]
#[varlit(id = 74, version = 1, kind = "variable")]
struct TagA {
    #[varlit(field_id = 1)]
    x: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Default, VarlitBlock)]
#[varlit(id = 75, version = 1, kind = "variable")]
struct TagD {
    #[varlit(field_id = 9, default)]
    y: Option<String>,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 76, version = 1, kind = "variable", key = "id")]
struct Doc {
    #[varlit(field_id = 1)]
    id: u64,
    #[varlit(field_id = 2)]
    a: Option<String>,
    #[varlit(field_id = 3)]
    b: Option<String>,
}

impl VarlitMerge for Doc {
    // Without the length, `TagA` would read `TagD`'s field 9 as an unknown
    // field of its own and `TagD` would decode as its default: the op would
    // lose `y` without an error.
    type Op = (TagA, TagD);
    fn apply_op(&mut self, op: Self::Op) -> varlit::Result<()> {
        self.a = op.0.x;
        self.b = op.1.y;
        Ok(())
    }
}

varlit_format! {
    pub struct OpFormat {
        magic: b"HOP1";
        version: 1;
        endian: little;
        blocks: [Acc, Doc];
    }
}

// The same blocks beside one that frames positional variable blocks.
varlit_format! {
    pub struct FramedOpFormat {
        magic: b"HOP2";
        version: 1;
        endian: little;
        blocks: [Acc, Doc, Outer];
    }
}

fn marker(path: &Path) -> [u8; 6] {
    std::fs::read(path).unwrap()[4..10].try_into().unwrap()
}

#[test]
fn a_merge_op_the_unframed_rule_cannot_read_back_is_refused() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ops.varlit");
    {
        let mut file = VarlitFile::create(OpFormat::spec(), &path)?;
        assert_eq!(&marker(&path), b"VARVE1");
        file.push(&Acc {
            id: 1,
            names: vec![],
        })?;
        file.push(&Doc {
            id: 1,
            a: None,
            b: None,
        })?;
        file.sync()?;
        let len = std::fs::metadata(&path)?.len();
        assert!(is_refused(file.push_op::<Acc>(&1, &vec![item(1), item(2)])));
        assert!(is_refused(file.push_op::<Doc>(
            &1,
            &(
                TagA {
                    x: Some("A".into())
                },
                TagD {
                    y: Some("B".into())
                },
            ),
        )));
        file.sync()?;
        assert_eq!(std::fs::metadata(&path)?.len(), len, "nothing was written");
        // One variable block, last in the op, reads back.
        file.push_op::<Acc>(&1, &vec![item(3)])?;
        file.sync()?;
    }
    let file = VarlitFile::open_readonly(OpFormat::spec(), &path)?;
    assert_eq!(
        file.materialized_keyed_blocks::<Acc>()?[&1].names,
        ["item-3"]
    );
    Ok(())
}

#[test]
fn a_framed_file_writes_and_reads_the_same_merge_ops() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("framed.varlit");
    {
        let mut file = VarlitFile::create(FramedOpFormat::spec(), &path)?;
        assert_eq!(&marker(&path), b"VARVF1");
        file.push(&Acc {
            id: 1,
            names: vec![],
        })?;
        file.push(&Doc {
            id: 1,
            a: None,
            b: None,
        })?;
        file.push_op::<Acc>(&1, &vec![item(1), item(2)])?;
        file.push_op::<Doc>(
            &1,
            &(
                TagA {
                    x: Some("A".into()),
                },
                TagD {
                    y: Some("B".into()),
                },
            ),
        )?;
        file.sync()?;
    }
    let file = VarlitFile::open_readonly(FramedOpFormat::spec(), &path)?;
    assert_eq!(
        file.materialized_keyed_blocks::<Acc>()?[&1].names,
        ["item-1", "item-2"]
    );
    let doc = &file.materialized_keyed_blocks::<Doc>()?[&1];
    assert_eq!((doc.a.as_deref(), doc.b.as_deref()), (Some("A"), Some("B")));
    Ok(())
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 72, version = 1, kind = "variable", key = "k")]
struct ByItem {
    #[varlit(field_id = 1)]
    k: Item,
    #[varlit(field_id = 2)]
    v: u32,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 77, version = 1, kind = "variable", key = "k")]
struct ByA {
    #[varlit(field_id = 1)]
    k: TagA,
    #[varlit(field_id = 2)]
    v: u32,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 78, version = 1, kind = "variable", key = "k")]
struct ByD {
    #[varlit(field_id = 1)]
    k: TagD,
    #[varlit(field_id = 2)]
    v: u32,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 73, version = 1, kind = "variable")]
struct Refs {
    #[varlit(field_id = 1)]
    pair: (KeyRef<ByItem>, u32),
    #[varlit(field_id = 2)]
    map: BTreeMap<u32, KeyRef<ByItem>>,
    #[varlit(field_id = 3)]
    arr: [KeyRef<ByItem>; 2],
    #[varlit(field_id = 4)]
    tags: (KeyRef<ByA>, KeyRef<ByD>),
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 79, version = 1, kind = "fixed")]
struct FixedRef {
    r: KeyRef<ByItem>,
    n: u32,
}

varlit_format! {
    pub struct RefFormat {
        magic: b"REF1";
        version: 1;
        endian: little;
        blocks: [ByItem, ByA, ByD, Refs, FixedRef];
    }
}

fn refs() -> Refs {
    Refs {
        pair: (KeyRef::new(item(1)), 9),
        map: BTreeMap::from([(1, KeyRef::new(item(2))), (2, KeyRef::new(item(3)))]),
        arr: [KeyRef::new(item(4)), KeyRef::new(item(5))],
        tags: (
            KeyRef::new(TagA {
                x: Some("A".into()),
            }),
            KeyRef::new(TagD {
                y: Some("B".into()),
            }),
        ),
    }
}

#[test]
fn a_key_ref_to_a_variable_key_is_framed_in_every_positional_slot() -> varlit::Result<()> {
    for endian in [Endian::Little, Endian::Big] {
        let value = refs();
        let bytes = encode_to_vec(&value, endian)?;
        assert_eq!(decode_from_slice::<Refs>(&bytes, endian)?, value);
        let fixed = FixedRef {
            r: KeyRef::new(item(6)),
            n: 7,
        };
        let bytes = encode_to_vec(&fixed, endian)?;
        assert_eq!(decode_from_slice::<FixedRef>(&bytes, endian)?, fixed);
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("refs.varlit");
    {
        let mut file = VarlitFile::create(RefFormat::spec(), &path)?;
        assert_eq!(&marker(&path), b"VARVF1");
        file.push(&refs())?;
        file.push(&FixedRef {
            r: KeyRef::new(item(6)),
            n: 7,
        })?;
        file.sync()?;
    }
    let file = VarlitFile::open_readonly(RefFormat::spec(), &path)?;
    let mut read = Vec::new();
    file.decode_blocks_into::<Refs>(&mut read)?;
    assert_eq!(read, [refs()]);
    let mut fixed = Vec::new();
    file.decode_blocks_into::<FixedRef>(&mut fixed)?;
    assert_eq!(
        fixed,
        [FixedRef {
            r: KeyRef::new(item(6)),
            n: 7
        }]
    );
    Ok(())
}

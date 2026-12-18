//! Where a variable-kind block may sit inside another value (#196).
//!
//! A derived `kind = "variable"` block is its field records and nothing else:
//! no length, no terminator. Its decode reads field records until its input
//! ends, so it reads back only where nothing follows it in a bounded region:
//! a whole record, a variable block's field, or the last value of a fixed
//! block, `Option`, `Vec`, array, map or tuple. A value that would put bytes
//! after one is refused at encode with `InvalidCanonicalEncoding`, and a fixed
//! block refuses such a field anywhere but last at compile time
//! (`tests/ui/fail_fixed_undelimited_field.rs`). Every value that read back
//! before keeps its exact bytes.

use std::collections::{BTreeMap, HashMap};

use varlit::{
    Endian, Error, VarlitBlock, VarlitEmpty, VarlitEncode, decode_from_slice, encode_to_vec,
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
#[varlit(id = 62, version = 1, kind = "fixed")]
struct FxTail {
    tail: u32,
    inner: Item,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 63, version = 1, kind = "variable")]
struct OptOuter {
    #[varlit(field_id = 1)]
    opt: Option<Item>,
    #[varlit(field_id = 2)]
    direct: Item,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 64, version = 1, kind = "variable")]
struct Misc {
    #[varlit(field_id = 1)]
    arr: [Item; 1],
    #[varlit(field_id = 2)]
    tup: (u32, Item),
    #[varlit(field_id = 3)]
    map: BTreeMap<u32, Item>,
    #[varlit(field_id = 4)]
    fx: Vec<FxTail>,
}

/// A fixed block that holds no undelimited field.
#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 65, version = 1, kind = "fixed")]
struct Plain {
    a: u32,
    b: String,
}

varlit::varlit_format! {
    struct PositionsFormat {
        magic: b"VB196POS";
        version: 1;
        endian: little;
        blocks: [Outer, FxTail, OptOuter, Plain];
    }
}

fn item(i: u64) -> Item {
    Item {
        a: i,
        name: format!("n{i}"),
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn refused<T>(result: Result<T, Error>) -> bool {
    matches!(result, Err(Error::InvalidCanonicalEncoding(message)) if message.contains("variable-kind block"))
}

#[test]
fn the_flag_follows_where_a_variable_block_reads_to_its_end() {
    const {
        assert!(<Item as VarlitEncode>::__VARLIT_UNDELIMITED);
        assert!(<FxTail as VarlitEncode>::__VARLIT_UNDELIMITED);
        assert!(!<Plain as VarlitEncode>::__VARLIT_UNDELIMITED);
        assert!(<Outer as VarlitEncode>::__VARLIT_UNDELIMITED);
        assert!(<Option<Item> as VarlitEncode>::__VARLIT_UNDELIMITED);
        assert!(<Vec<Item> as VarlitEncode>::__VARLIT_UNDELIMITED);
        assert!(<[Item; 2] as VarlitEncode>::__VARLIT_UNDELIMITED);
        assert!(!<[Item; 0] as VarlitEncode>::__VARLIT_UNDELIMITED);
        assert!(<(u32, Item) as VarlitEncode>::__VARLIT_UNDELIMITED);
        assert!(<BTreeMap<u32, Item> as VarlitEncode>::__VARLIT_UNDELIMITED);
        assert!(!<Vec<Plain> as VarlitEncode>::__VARLIT_UNDELIMITED);
        assert!(!<(u32, String) as VarlitEncode>::__VARLIT_UNDELIMITED);
    }
}

#[test]
fn a_sequence_of_two_variable_blocks_is_refused_at_encode() {
    for endian in [Endian::Little, Endian::Big] {
        let outer = Outer {
            items: vec![item(1), item(2)],
        };
        assert!(refused(encode_to_vec(&outer, endian)));
        assert!(refused(encode_to_vec(&outer.items, endian)));
        let many = Outer {
            items: (0..100).map(item).collect(),
        };
        assert!(refused(encode_to_vec(&many, endian)));
        // A fixed block whose last field is a variable block reads to its end
        // as well, so two of them cannot share a sequence either.
        let fixed = vec![
            FxTail {
                tail: 1,
                inner: item(1),
            },
            FxTail {
                tail: 2,
                inner: item(2),
            },
        ];
        assert!(refused(encode_to_vec(&fixed, endian)));
    }
}

#[test]
fn arrays_tuples_and_maps_refuse_bytes_after_a_variable_block() {
    let endian = Endian::Little;
    assert!(refused(encode_to_vec(&[item(1), item(2)], endian)));
    assert!(refused(encode_to_vec(&(item(1), 7u32), endian)));
    assert!(refused(encode_to_vec(&(item(1), item(2)), endian)));
    let two = BTreeMap::from([(1u32, item(1)), (2, item(2))]);
    assert!(refused(encode_to_vec(&two, endian)));
    let two = HashMap::from([(1u32, item(1)), (2, item(2))]);
    assert!(refused(encode_to_vec(&two, endian)));
    // A variable-block key is followed by its value.
    let keyed = BTreeMap::from([(item(1), 5u32)]);
    assert!(refused(encode_to_vec(&keyed, endian)));

    // The last slot still reads back.
    let one = BTreeMap::from([(1u32, item(1))]);
    let bytes = encode_to_vec(&one, endian).unwrap();
    assert_eq!(
        decode_from_slice::<BTreeMap<u32, Item>>(&bytes, endian).unwrap(),
        one
    );
    let one = HashMap::from([(1u32, item(1))]);
    let bytes = encode_to_vec(&one, endian).unwrap();
    assert_eq!(
        decode_from_slice::<HashMap<u32, Item>>(&bytes, endian).unwrap(),
        one
    );
    let tuple = (7u32, item(1));
    let bytes = encode_to_vec(&tuple, endian).unwrap();
    assert_eq!(
        decode_from_slice::<(u32, Item)>(&bytes, endian).unwrap(),
        tuple
    );
    let pair = [item(3)];
    let bytes = encode_to_vec(&pair, endian).unwrap();
    assert_eq!(
        decode_from_slice::<[Item; 1]>(&bytes, endian).unwrap(),
        pair
    );
}

#[test]
fn a_refused_push_writes_nothing_and_the_file_stays_readable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("positions.vlt");
    let before = Plain {
        a: 1,
        b: "before".into(),
    };
    let after = Plain {
        a: 2,
        b: "after".into(),
    };
    let one = Outer {
        items: vec![item(1)],
    };
    let two = Outer {
        items: vec![item(1), item(2)],
    };
    let (first, single, last) = {
        let mut file = varlit::VarlitFile::create(PositionsFormat::spec(), &path).unwrap();
        let first = file.push_info(&before).unwrap().record_offset;
        let single = file.push_info(&one).unwrap().record_offset;
        assert!(refused(file.push_info(&two).map(|info| info.record_offset)));
        assert!(refused(file.push(&two)));
        let last = file.push_info(&after).unwrap().record_offset;
        file.sync().unwrap();
        (first, single, last)
    };

    let file = varlit::VarlitFile::open_readonly(PositionsFormat::spec(), &path).unwrap();
    let mut plain = Plain::empty();
    file.read_block_at(first, &mut Vec::new(), &mut plain)
        .unwrap();
    assert_eq!(plain, before);
    let mut outer = Outer::empty();
    file.read_block_at(single, &mut Vec::new(), &mut outer)
        .unwrap();
    assert_eq!(outer, one);
    file.read_block_at(last, &mut Vec::new(), &mut plain)
        .unwrap();
    assert_eq!(plain, after);
    // Only the three accepted records are in the file.
    assert_eq!(file.record_count().unwrap(), 3);
}

/// The bytes these values encoded to before #196, captured from the base
/// commit: the refusal changes no value that read back.
#[test]
fn values_that_read_back_keep_their_bytes() {
    const VEC1_LE: &str = "01000000100000003a000000000000000100000000000000010000000800000008000000000000000100000000000000020000000f0000000a0000000000000002000000000000006e31";
    const FXTAIL_LE: &str = "07000000010000000800000008000000000000000300000000000000020000000f0000000a0000000000000002000000000000006e33";
    const OPT_LE: &str = "0100000011000000330000000000000001010000000800000008000000000000000400000000000000020000000f0000000a0000000000000002000000000000006e3402000000110000003200000000000000010000000800000008000000000000000500000000000000020000000f0000000a0000000000000002000000000000006e35";
    const MISC_LE: &str = "01000000100000003200000000000000010000000800000008000000000000000600000000000000020000000f0000000a0000000000000002000000000000006e360200000011000000360000000000000009000000010000000800000008000000000000000700000000000000020000000f0000000a0000000000000002000000000000006e3703000000110000003e00000000000000010000000000000001000000010000000800000008000000000000000800000000000000020000000f0000000a0000000000000002000000000000006e3804000000100000003e00000000000000010000000000000002000000010000000800000008000000000000000900000000000000020000000f0000000a0000000000000002000000000000006e39";
    const VEC1_BE: &str = "0000000100100000000000000000003a000000000000000100000001000800000000000000000008000000000000000100000002000f0000000000000000000a00000000000000026e31";
    const FXTAIL_BE: &str = "0000000700000001000800000000000000000008000000000000000300000002000f0000000000000000000a00000000000000026e33";
    const OPT_BE: &str = "000000010011000000000000000000330100000001000800000000000000000008000000000000000400000002000f0000000000000000000a00000000000000026e340000000200110000000000000000003200000001000800000000000000000008000000000000000500000002000f0000000000000000000a00000000000000026e35";
    const MISC_BE: &str = "0000000100100000000000000000003200000001000800000000000000000008000000000000000600000002000f0000000000000000000a00000000000000026e36000000020011000000000000000000360000000900000001000800000000000000000008000000000000000700000002000f0000000000000000000a00000000000000026e370000000300110000000000000000003e00000000000000010000000100000001000800000000000000000008000000000000000800000002000f0000000000000000000a00000000000000026e380000000400100000000000000000003e00000000000000010000000200000001000800000000000000000008000000000000000900000002000f0000000000000000000a00000000000000026e39";

    for (endian, vec1, fxtail, opt, misc) in [
        (Endian::Little, VEC1_LE, FXTAIL_LE, OPT_LE, MISC_LE),
        (Endian::Big, VEC1_BE, FXTAIL_BE, OPT_BE, MISC_BE),
    ] {
        let one = Outer {
            items: vec![item(1)],
        };
        let bytes = encode_to_vec(&one, endian).unwrap();
        assert_eq!(hex(&bytes), vec1);
        assert_eq!(decode_from_slice::<Outer>(&bytes, endian).unwrap(), one);

        let fixed = FxTail {
            tail: 7,
            inner: item(3),
        };
        let bytes = encode_to_vec(&fixed, endian).unwrap();
        assert_eq!(hex(&bytes), fxtail);
        assert_eq!(decode_from_slice::<FxTail>(&bytes, endian).unwrap(), fixed);

        let optional = OptOuter {
            opt: Some(item(4)),
            direct: item(5),
        };
        let bytes = encode_to_vec(&optional, endian).unwrap();
        assert_eq!(hex(&bytes), opt);
        assert_eq!(
            decode_from_slice::<OptOuter>(&bytes, endian).unwrap(),
            optional
        );

        let misc_value = Misc {
            arr: [item(6)],
            tup: (9, item(7)),
            map: BTreeMap::from([(1, item(8))]),
            fx: vec![FxTail {
                tail: 2,
                inner: item(9),
            }],
        };
        let bytes = encode_to_vec(&misc_value, endian).unwrap();
        assert_eq!(hex(&bytes), misc);
        assert_eq!(
            decode_from_slice::<Misc>(&bytes, endian).unwrap(),
            misc_value
        );
    }
}

#[test]
fn values_that_read_back_still_round_trip_through_a_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("readable.vlt");
    let one = Outer {
        items: vec![item(1)],
    };
    let empty = Outer { items: Vec::new() };
    let fixed = FxTail {
        tail: 7,
        inner: item(3),
    };
    let optional = OptOuter {
        opt: Some(item(4)),
        direct: item(5),
    };
    let (a, b, c, d) = {
        let mut file = varlit::VarlitFile::create(PositionsFormat::spec(), &path).unwrap();
        let a = file.push_info(&one).unwrap().record_offset;
        let b = file.push_info(&empty).unwrap().record_offset;
        let c = file.push_info(&fixed).unwrap().record_offset;
        let d = file.push_info(&optional).unwrap().record_offset;
        file.sync().unwrap();
        (a, b, c, d)
    };
    let file = varlit::VarlitFile::open_readonly(PositionsFormat::spec(), &path).unwrap();
    let mut outer = Outer::empty();
    file.read_block_at(a, &mut Vec::new(), &mut outer).unwrap();
    assert_eq!(outer, one);
    file.read_block_at(b, &mut Vec::new(), &mut outer).unwrap();
    assert_eq!(outer, empty);
    let mut fx = FxTail::empty();
    file.read_block_at(c, &mut Vec::new(), &mut fx).unwrap();
    assert_eq!(fx, fixed);
    let mut opt = OptOuter::empty();
    file.read_block_at(d, &mut Vec::new(), &mut opt).unwrap();
    assert_eq!(opt, optional);
}

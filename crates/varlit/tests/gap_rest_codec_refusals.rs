//! Payloads no writer makes, each refused with the error that names the
//! reason: a string longer than its input, a variable field given twice, a
//! record range whose ends are out of order, and a keyed record that holds
//! more bytes than its block decodes.

use varlit::{
    Endian, Error, KeyedStorage, RecordRange, RecordRef, VarlitBlock, VarlitEmpty, VarlitFile,
    WireType, decode_from_slice, decode_from_slice_into, encode_to_vec, varlit_format,
};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 900, version = 1, kind = "variable")]
struct Two {
    #[varlit(field_id = 1)]
    value: u8,
    #[varlit(field_id = 63)]
    last: u8,
}

fn append_field(output: &mut Vec<u8>, field_id: u32, wire_type: WireType, payload: &[u8]) {
    output.extend_from_slice(&field_id.to_le_bytes());
    output.extend_from_slice(&(wire_type as u16).to_le_bytes());
    output.extend_from_slice(&0u16.to_le_bytes());
    output.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    output.extend_from_slice(payload);
}

#[test]
fn a_string_longer_than_its_input_is_an_unexpected_end() -> varlit::Result<()> {
    let whole = encode_to_vec(&"hello".to_string(), Endian::Little)?;
    assert_eq!(
        decode_from_slice::<String>(&whole, Endian::Little)?,
        "hello"
    );
    // The length says five bytes; three follow.
    let short = &whole[..whole.len() - 2];
    assert!(matches!(
        decode_from_slice::<String>(short, Endian::Little),
        Err(Error::UnexpectedEof)
    ));
    let mut out = String::from("kept until a decode succeeds");
    assert!(matches!(
        decode_from_slice_into(short, Endian::Little, &mut out),
        Err(Error::UnexpectedEof)
    ));
    // A length far past the input is refused the same way, before any
    // allocation of that size.
    let mut huge = (u64::MAX / 2).to_le_bytes().to_vec();
    huge.extend_from_slice(b"abc");
    assert!(matches!(
        decode_from_slice::<String>(&huge, Endian::Little),
        Err(Error::UnexpectedEof | Error::LengthOverflow { .. })
    ));
    assert!(matches!(
        decode_from_slice_into(&huge, Endian::Little, &mut out),
        Err(Error::UnexpectedEof | Error::LengthOverflow { .. })
    ));
    decode_from_slice_into(&whole, Endian::Little, &mut out)?;
    assert_eq!(out, "hello");
    Ok(())
}

#[test]
fn a_variable_field_given_twice_is_refused_as_a_duplicate() -> varlit::Result<()> {
    let mut once = Vec::new();
    append_field(&mut once, 1, WireType::U8, &[7]);
    append_field(&mut once, 63, WireType::U8, &[9]);
    assert_eq!(
        decode_from_slice::<Two>(&once, Endian::Little)?,
        Two { value: 7, last: 9 }
    );

    for (first, second) in [(1, 1), (63, 63)] {
        let mut twice = Vec::new();
        append_field(&mut twice, first, WireType::U8, &[7]);
        append_field(&mut twice, second, WireType::U8, &[8]);
        let error = decode_from_slice::<Two>(&twice, Endian::Little).unwrap_err();
        assert!(
            matches!(
                error,
                Error::InvalidCanonicalEncoding("duplicate variable field")
            ),
            "field {first}: {error:?}"
        );
        let mut out = Two::empty();
        let error = decode_from_slice_into(&twice, Endian::Little, &mut out).unwrap_err();
        assert!(
            matches!(
                error,
                Error::InvalidCanonicalEncoding("duplicate variable field")
            ),
            "field {first}: {error:?}"
        );
    }

    let mut zero = Vec::new();
    append_field(&mut zero, 0, WireType::U8, &[7]);
    assert!(matches!(
        decode_from_slice::<Two>(&zero, Endian::Little),
        Err(Error::InvalidCanonicalEncoding(
            "variable field id must be nonzero"
        ))
    ));
    Ok(())
}

fn range_bytes(first: RecordRef<Two>, last: RecordRef<Two>) -> Vec<u8> {
    let mut bytes = encode_to_vec(&first, Endian::Little).unwrap();
    bytes.extend(encode_to_vec(&last, Endian::Little).unwrap());
    bytes
}

#[test]
fn a_record_range_whose_ends_are_out_of_order_is_refused() -> varlit::Result<()> {
    let early = RecordRef::<Two>::from_parts(4096, 3);
    let late = RecordRef::<Two>::from_parts(8192, 9);
    let null = RecordRef::<Two>::null();

    // What a writer makes decodes to the range it encoded.
    for (first, last) in [(early, late), (early, early), (null, null)] {
        let range = RecordRange::new(first, last)?;
        let bytes = encode_to_vec(&range, Endian::Little)?;
        assert_eq!(bytes, range_bytes(first, last));
        let decoded = decode_from_slice::<RecordRange<Two>>(&bytes, Endian::Little)?;
        assert_eq!((decoded.first(), decoded.last()), (first, last));
    }

    let same_offset_other_sequence = RecordRef::<Two>::from_parts(4096, 4);
    for (first, last) in [
        (late, early),
        (early, null),
        (null, late),
        (early, same_offset_other_sequence),
    ] {
        // The constructor refuses the pair, and so does the decoder.
        assert!(matches!(
            RecordRange::new(first, last),
            Err(Error::InvalidReference(_))
        ));
        let error =
            decode_from_slice::<RecordRange<Two>>(&range_bytes(first, last), Endian::Little)
                .unwrap_err();
        assert!(
            matches!(
                error,
                Error::InvalidCanonicalEncoding("a record range's ends are out of order")
            ),
            "{error:?}"
        );
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "fixed", key = "id")]
struct Wide {
    id: u32,
    value: u32,
    extra: u32,
}

/// The same block id and version with one field fewer.
#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "fixed", key = "id")]
struct Narrow {
    id: u32,
    value: u32,
}

varlit_format! {
    struct WideFormat {
        magic: b"KEYTRAIL";
        version: 1;
        endian: little;
        schema_hash: 9;
        blocks: [Wide];
    }
}

varlit_format! {
    struct NarrowFormat {
        magic: b"KEYTRAIL";
        version: 1;
        endian: little;
        schema_hash: 9;
        blocks: [Narrow];
    }
}

#[test]
fn a_keyed_record_longer_than_its_block_reports_the_trailing_bytes() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("keyed.vl");
    let wide = WideFormat::spec()
        .with_keyed_storage(KeyedStorage::IN_PLACE)
        .with_ring_bytes(1 << 20);
    let narrow = NarrowFormat::spec()
        .with_keyed_storage(KeyedStorage::IN_PLACE)
        .with_ring_bytes(1 << 20);
    {
        let mut file = VarlitFile::create(wide, &path)?;
        for id in 0..4 {
            file.put_keyed(&Wide {
                id,
                value: id * 10,
                extra: 0xAAAA_AAAA,
            })?;
        }
        file.sync()?;
    }

    let file = VarlitFile::open_readonly(narrow, &path)?;
    let untouched = Narrow { id: 77, value: 78 };
    let mut out = untouched.clone();
    let error = file.get_keyed::<Narrow>(&2, &mut out).unwrap_err();
    assert!(
        matches!(error, Error::TrailingBytes { remaining: 4 }),
        "{error:?}"
    );
    let error = file
        .range_keyed::<Narrow, _>(.., &mut out, &mut |_| Ok(true))
        .unwrap_err();
    assert!(
        matches!(error, Error::TrailingBytes { remaining: 4 }),
        "{error:?}"
    );
    // A key the file does not hold is still just absent.
    let mut absent = untouched.clone();
    assert!(!file.get_keyed::<Narrow>(&9, &mut absent)?);
    assert_eq!(absent, untouched);

    let file = VarlitFile::open_readonly(wide, &path)?;
    let mut out = Wide::empty();
    assert!(file.get_keyed::<Wide>(&2, &mut out)?);
    assert_eq!(
        out,
        Wide {
            id: 2,
            value: 20,
            extra: 0xAAAA_AAAA
        }
    );
    Ok(())
}

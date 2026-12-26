//! Field-by-field decode of a chunked (longer than 64 KiB) variable record.
//!
//! The walk over stored fields must accept and refuse exactly what a decode
//! of the whole payload does. These pin field ids of 64 and above, and the
//! refusals of malformed field framing inside a record whose checksums are
//! valid.

use varlit::__core::{Encoder, VarlitEncode};
use varlit::{
    BlockKind, Decoder, Endian, Error, FormatSpec, Result, VarlitBlock, VarlitDecode, VarlitEmpty,
    WireType, decode_from_slice, varlit_format,
};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 11, version = 1, kind = "variable")]
struct Wide {
    #[varlit(field_id = 1)]
    blob: Vec<u8>,
    #[varlit(field_id = 2)]
    count: u64,
    #[varlit(field_id = 63)]
    edge: u16,
    #[varlit(field_id = 64)]
    first_high: u32,
    #[varlit(field_id = 70)]
    samples: Vec<u32>,
    #[varlit(field_id = 4_000_000)]
    label: String,
}

/// Writes whatever bytes it holds as the payload of a `Wide` record.
#[derive(Clone, Debug, PartialEq)]
struct Raw(Vec<u8>);

impl VarlitEncode for Raw {
    const WIRE_TYPE: WireType = WireType::Bytes;

    fn encode_varlit(&self, encoder: &mut Encoder) -> Result<()> {
        encoder.write_all(&self.0);
        Ok(())
    }
}

impl VarlitDecode for Raw {
    const WIRE_TYPE: WireType = WireType::Bytes;

    fn decode_varlit(_decoder: &mut Decoder<'_>) -> Result<Self> {
        Ok(Self(Vec::new()))
    }
}

impl VarlitEmpty for Raw {
    fn empty() -> Self {
        Self(Vec::new())
    }
}

impl VarlitBlock for Raw {
    const ID: u32 = 11;
    const VERSION: u16 = 1;
    const KIND: BlockKind = BlockKind::Variable;
    const ENDIAN: Option<Endian> = None;
    const IS_KEYED: bool = false;
    const SCHEMA_FINGERPRINT: u64 = 0x4743_5246_0000_000B;
}

macro_rules! formats {
    ($typed:ident, $raw:ident, $endian:ident) => {
        varlit_format! {
            pub struct $typed {
                magic: b"GCFIELDS";
                version: 1;
                endian: $endian;
                schema_hash: 5;
                integrity: crc32_with_header;
                blocks: [Wide];
            }
        }
        varlit_format! {
            pub struct $raw {
                magic: b"GCFIELDS";
                version: 1;
                endian: $endian;
                schema_hash: 5;
                integrity: crc32_with_header;
                blocks: [Raw];
            }
        }
    };
}

formats!(TypedLittle, RawLittle, little);
formats!(TypedBig, RawBig, big);

fn specs(endian: Endian) -> (FormatSpec, FormatSpec) {
    match endian {
        Endian::Little => (TypedLittle::spec(), RawLittle::spec()),
        _ => (TypedBig::spec(), RawBig::spec()),
    }
}

fn wide(seed: u32, blob_len: usize) -> Wide {
    Wide {
        blob: (0..blob_len)
            .map(|i| (i as u32).wrapping_mul(2_654_435_761).wrapping_add(seed) as u8)
            .collect(),
        count: u64::from(seed) << 33 | 5,
        edge: 0xBEEF,
        first_high: seed ^ 0x1234_5678,
        samples: (0..30_000u32).map(|i| i.wrapping_mul(seed | 1)).collect(),
        label: format!("label-{seed}"),
    }
}

/// One field as the wire holds it: id, wire type, flags, length, value.
fn field(endian: Endian, id: u32, wire: u16, flags: u16, len: u64, value: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    match endian {
        Endian::Little => {
            out.extend_from_slice(&id.to_le_bytes());
            out.extend_from_slice(&wire.to_le_bytes());
            out.extend_from_slice(&flags.to_le_bytes());
            out.extend_from_slice(&len.to_le_bytes());
        }
        _ => {
            out.extend_from_slice(&id.to_be_bytes());
            out.extend_from_slice(&wire.to_be_bytes());
            out.extend_from_slice(&flags.to_be_bytes());
            out.extend_from_slice(&len.to_be_bytes());
        }
    }
    out.extend_from_slice(value);
    out
}

fn value_bytes<T: VarlitEncode>(endian: Endian, value: &T) -> Vec<u8> {
    Encoder::new(endian)
        .encode_nested_to_vec(value)
        .expect("encode value")
}

fn good_field<T: VarlitEncode>(endian: Endian, id: u32, value: &T) -> Vec<u8> {
    let bytes = value_bytes(endian, value);
    field(
        endian,
        id,
        T::WIRE_TYPE as u16,
        0,
        bytes.len() as u64,
        &bytes,
    )
}

/// The payload of a valid record, as a list of fields in wire order.
fn good_fields(endian: Endian, value: &Wide) -> Vec<Vec<u8>> {
    vec![
        good_field(endian, 1, &value.blob),
        good_field(endian, 2, &value.count),
        good_field(endian, 63, &value.edge),
        good_field(endian, 64, &value.first_high),
        good_field(endian, 70, &value.samples),
        good_field(endian, 4_000_000, &value.label),
    ]
}

/// Stores `payload` as one record and decodes it as `Wide` from the file
/// and from the whole payload.
fn decode_both(endian: Endian, payload: Vec<u8>) -> (Result<Wide>, Result<Wide>) {
    let (typed, raw) = specs(endian);
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("fields.varlit");
    {
        let mut writer = raw.create_writer(&path).expect("create");
        writer.push(&Raw(payload.clone())).expect("push");
        writer.sync().expect("sync");
    }
    let reader = typed.open_reader(&path).expect("open");
    let mut entries = Vec::new();
    reader
        .block_entries_into::<Wide>(&mut entries)
        .expect("entries");
    assert_eq!(entries.len(), 1);
    assert!(entries[0].is_chunked(), "the record must be a chunked one");

    let mut stored = Vec::new();
    reader
        .read_logical_payload_into(&entries[0], &mut stored)
        .expect("read payload");
    assert!(stored == payload, "the record holds the crafted bytes");

    let mut out = wide(999, 10);
    let from_file = reader
        .decode_block_into(&entries[0], &mut Vec::new(), &mut out)
        .map(|()| out);
    (from_file, decode_from_slice::<Wide>(&payload, endian))
}

fn same_refusal(endian: Endian, payload: Vec<u8>) -> Error {
    let (from_file, from_slice) = decode_both(endian, payload);
    let from_file = from_file.expect_err("the stored record must be refused");
    let from_slice = from_slice.expect_err("the payload must be refused");
    assert_eq!(
        format!("{from_file:?}"),
        format!("{from_slice:?}"),
        "{endian:?}: both decodes refuse alike"
    );
    from_file
}

#[test]
fn a_chunked_record_with_high_field_ids_round_trips() {
    for endian in [Endian::Little, Endian::Big] {
        let (typed, _) = specs(endian);
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("fields.varlit");
        let values = [wide(1, 100_000), wide(2, 3), wide(3, 300_000)];
        {
            let mut writer = typed.create_writer(&path).expect("create");
            for value in &values {
                writer.push(value).expect("push");
            }
            writer.sync().expect("sync");
        }
        let reader = typed.open_reader(&path).expect("open");
        let mut entries = Vec::new();
        reader
            .block_entries_into::<Wide>(&mut entries)
            .expect("entries");
        assert_eq!(entries.len(), 3);
        let mut out = Wide::empty();
        for (entry, value) in entries.iter().zip(&values) {
            assert!(entry.is_chunked());
            reader
                .decode_block_into(entry, &mut Vec::new(), &mut out)
                .expect("decode");
            assert!(out == *value, "{endian:?}: decoded value differs");
        }
    }
}

#[test]
fn a_hand_framed_chunked_record_decodes_like_its_payload() {
    for endian in [Endian::Little, Endian::Big] {
        let value = wide(7, 120_000);
        let payload = good_fields(endian, &value).concat();
        let (from_file, from_slice) = decode_both(endian, payload);
        assert!(from_file.expect("file decode") == value);
        assert!(from_slice.expect("slice decode") == value);

        // Field order is free; ids above 63 may come first.
        let mut fields = good_fields(endian, &value);
        fields.reverse();
        let (from_file, from_slice) = decode_both(endian, fields.concat());
        assert!(from_file.expect("file decode") == value);
        assert!(from_slice.expect("slice decode") == value);
    }
}

#[test]
fn a_repeated_field_id_in_a_chunked_record_is_refused() {
    for endian in [Endian::Little, Endian::Big] {
        let value = wide(8, 90_000);
        // Below 64, exactly 63 and 64, and far above: both id sets.
        for (repeat, id) in [(1usize, 2u32), (2, 63), (3, 64), (4, 70), (5, 4_000_000)] {
            let mut fields = good_fields(endian, &value);
            let again = fields[repeat].clone();
            fields.push(again);
            let err = same_refusal(endian, fields.concat());
            assert!(
                matches!(
                    err,
                    Error::InvalidCanonicalEncoding("duplicate variable field")
                ),
                "{endian:?} id {id}: {err:?}"
            );
        }
        // The repeat directly after the large first field.
        let mut fields = good_fields(endian, &value);
        fields.insert(1, good_field(endian, 1, &vec![1u8, 2, 3]));
        let err = same_refusal(endian, fields.concat());
        assert!(matches!(
            err,
            Error::InvalidCanonicalEncoding("duplicate variable field")
        ));
    }
}

#[test]
fn field_id_zero_in_a_chunked_record_is_refused() {
    for endian in [Endian::Little, Endian::Big] {
        let value = wide(9, 90_000);
        let mut fields = good_fields(endian, &value);
        let bytes = value_bytes(endian, &7u64);
        fields.push(field(
            endian,
            0,
            <u64 as VarlitEncode>::WIRE_TYPE as u16,
            0,
            8,
            &bytes,
        ));
        let err = same_refusal(endian, fields.concat());
        assert!(
            matches!(
                err,
                Error::InvalidCanonicalEncoding("variable field id must be nonzero")
            ),
            "{err:?}"
        );
    }
}

#[test]
fn nonzero_field_flags_in_a_chunked_record_are_refused() {
    for endian in [Endian::Little, Endian::Big] {
        let value = wide(10, 90_000);
        let mut fields = good_fields(endian, &value);
        let bytes = value_bytes(endian, &value.count);
        fields[1] = field(
            endian,
            2,
            <u64 as VarlitEncode>::WIRE_TYPE as u16,
            1,
            8,
            &bytes,
        );
        let err = same_refusal(endian, fields.concat());
        assert!(
            matches!(
                err,
                Error::InvalidCanonicalEncoding("variable field flags must be zero")
            ),
            "{err:?}"
        );
    }
}

#[test]
fn a_field_longer_than_the_rest_of_a_chunked_record_is_refused() {
    for endian in [Endian::Little, Endian::Big] {
        let value = wide(11, 90_000);
        let label = value_bytes(endian, &value.label);
        for claimed in [label.len() as u64 + 1, 1 << 40, u64::MAX] {
            let mut fields = good_fields(endian, &value);
            fields[5] = field(
                endian,
                4_000_000,
                <String as VarlitEncode>::WIRE_TYPE as u16,
                0,
                claimed,
                &label,
            );
            let err = same_refusal(endian, fields.concat());
            assert!(
                matches!(err, Error::UnexpectedEof | Error::LengthOverflow { .. }),
                "claimed {claimed}: {err:?}"
            );
        }
    }
}

#[test]
fn a_cut_field_header_or_unknown_wire_type_in_a_chunked_record_is_refused() {
    for endian in [Endian::Little, Endian::Big] {
        let value = wide(12, 90_000);

        let mut payload = good_fields(endian, &value).concat();
        payload.extend_from_slice(&[0, 0, 0, 9, 0]);
        let err = same_refusal(endian, payload);
        assert!(matches!(err, Error::UnexpectedEof), "{err:?}");

        let mut fields = good_fields(endian, &value);
        fields.push(field(endian, 5, 0x7FFF, 0, 0, &[]));
        let err = same_refusal(endian, fields.concat());
        assert!(matches!(err, Error::UnknownWireType(0x7FFF)), "{err:?}");
    }
}

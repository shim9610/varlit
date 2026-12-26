//! Field views (`view_block`, `FieldSpan::data`) in both byte orders, and
//! their refusals of malformed field framing inside an intact record.

use varlit::__core::{Encoder, VarlitEncode};
use varlit::{
    BlockKind, Decoder, Endian, Error, FieldSpan, FormatSpec, RecordIndexEntry, Result,
    VarlitBlock, VarlitDecode, VarlitEmpty, VarlitReader, WireType, varlit_format,
};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 11, version = 1, kind = "variable")]
struct Frame {
    #[varlit(field_id = 1)]
    seq: u64,
    #[varlit(field_id = 2)]
    pixels: Vec<u16>,
    #[varlit(field_id = 3)]
    raw: Vec<u8>,
    #[varlit(field_id = 4)]
    label: String,
    #[varlit(field_id = 5)]
    gain: u32,
}

/// Writes whatever bytes it holds as the payload of a `Frame` record.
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
    const SCHEMA_FINGERPRINT: u64 = 0x4743_5657_0000_000B;
}

macro_rules! formats {
    ($typed:ident, $raw:ident, $endian:ident) => {
        varlit_format! {
            pub struct $typed {
                magic: b"GCVIEWS1";
                version: 1;
                endian: $endian;
                schema_hash: 6;
                integrity: crc32_with_header;
                blocks: [Frame];
            }
        }
        varlit_format! {
            pub struct $raw {
                magic: b"GCVIEWS1";
                version: 1;
                endian: $endian;
                schema_hash: 6;
                integrity: crc32_with_header;
                blocks: [Raw];
            }
        }
    };
}

formats!(TypedLittle, RawLittle, little);
formats!(TypedBig, RawBig, big);

const ENDIANS: [Endian; 2] = [Endian::Little, Endian::Big];

fn is_big(endian: Endian) -> bool {
    matches!(endian, Endian::Big)
}

fn specs(endian: Endian) -> (FormatSpec, FormatSpec) {
    if is_big(endian) {
        (TypedBig::spec(), RawBig::spec())
    } else {
        (TypedLittle::spec(), RawLittle::spec())
    }
}

fn u16_bytes(endian: Endian, value: u16) -> [u8; 2] {
    if is_big(endian) {
        value.to_be_bytes()
    } else {
        value.to_le_bytes()
    }
}

fn frame(seed: u64, scale: usize) -> Frame {
    Frame {
        seq: 0x0102_0304_0506_0708 ^ seed,
        pixels: (0..scale).map(|i| (i as u64 * 7 + seed) as u16).collect(),
        raw: (0..scale / 2)
            .map(|i| (i as u64 * 31 + seed) as u8)
            .collect(),
        label: format!("cam-{seed}"),
        gain: 0xA1B2_C3D4,
    }
}

/// One field as the wire holds it: id, wire type, flags, length, value.
fn field(endian: Endian, id: u32, wire: u16, flags: u16, len: u64, value: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    if is_big(endian) {
        out.extend_from_slice(&id.to_be_bytes());
        out.extend_from_slice(&wire.to_be_bytes());
        out.extend_from_slice(&flags.to_be_bytes());
        out.extend_from_slice(&len.to_be_bytes());
    } else {
        out.extend_from_slice(&id.to_le_bytes());
        out.extend_from_slice(&wire.to_le_bytes());
        out.extend_from_slice(&flags.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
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

fn good_fields(endian: Endian, value: &Frame) -> Vec<Vec<u8>> {
    vec![
        good_field(endian, 1, &value.seq),
        good_field(endian, 2, &value.pixels),
        good_field(endian, 3, &value.raw),
        good_field(endian, 4, &value.label),
        good_field(endian, 5, &value.gain),
    ]
}

struct Stored {
    _dir: tempfile::TempDir,
    reader: VarlitReader,
    entry: RecordIndexEntry,
}

/// Stores `payload` as the only record of a file read as `Frame`.
fn store(endian: Endian, payload: Vec<u8>) -> Stored {
    let (typed, raw) = specs(endian);
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("view.varlit");
    {
        let mut writer = raw.create_writer(&path).expect("create");
        writer.push(&Raw(payload)).expect("push");
        writer.sync().expect("sync");
    }
    let reader = typed.open_reader(&path).expect("open");
    let mut entries = Vec::new();
    reader
        .block_entries_into::<Frame>(&mut entries)
        .expect("entries");
    assert_eq!(entries.len(), 1);
    Stored {
        _dir: dir,
        reader,
        entry: entries.remove(0),
    }
}

fn view_error(endian: Endian, payload: Vec<u8>) -> Error {
    let stored = store(endian, payload);
    match stored.reader.view_block::<Frame>(&stored.entry) {
        Ok(_) => panic!("{endian:?}: the view must be refused"),
        Err(error) => error,
    }
}

fn read_span(stored: &Stored, span: FieldSpan, buffer: usize) -> Vec<u8> {
    let mut out = vec![0u8; buffer];
    let mut all = Vec::new();
    let mut page = stored
        .reader
        .read_span_into(&stored.entry, span, &mut out)
        .expect("read span");
    loop {
        all.extend_from_slice(&out[..page.filled]);
        let Some(next) = page.next else { break };
        page = stored
            .reader
            .read_record_from(next, &mut out)
            .expect("continue span");
    }
    assert_eq!(all.len() as u64, span.len());
    all
}

#[test]
fn a_view_finds_the_same_fields_in_either_byte_order() {
    for endian in ENDIANS {
        // A short record and a chunked one.
        for scale in [40usize, 60_000] {
            let value = frame(scale as u64, scale);
            let (typed, _) = specs(endian);
            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join("view.varlit");
            {
                let mut writer = typed.create_writer(&path).expect("create");
                writer.push(&value).expect("push");
                writer.sync().expect("sync");
            }
            let reader = typed.open_reader(&path).expect("open");
            let mut entries = Vec::new();
            reader
                .block_entries_into::<Frame>(&mut entries)
                .expect("entries");
            let stored = Stored {
                _dir: dir,
                reader,
                entry: entries.remove(0),
            };
            assert_eq!(stored.entry.is_chunked(), scale > 40);
            let what = format!("{endian:?} scale {scale}");

            let view: FrameView = stored
                .reader
                .view_block::<Frame>(&stored.entry)
                .expect("view");
            let reader = &stored.reader;
            let entry = &stored.entry;
            assert_eq!(
                reader.decode_field::<u64>(entry, view.seq).expect("seq"),
                value.seq,
                "{what}"
            );
            assert_eq!(
                reader.decode_field::<u32>(entry, view.gain).expect("gain"),
                value.gain,
                "{what}"
            );
            assert_eq!(
                reader
                    .decode_field::<String>(entry, view.label)
                    .expect("label"),
                value.label,
                "{what}"
            );
            assert_eq!(view.seq.len(), 8);
            assert_eq!(
                view.seq.inline_bytes().expect("carried"),
                value_bytes(endian, &value.seq),
                "{what}"
            );

            let raw = view.raw.data().expect("raw data");
            assert_eq!(raw.len(), value.raw.len() as u64, "{what}");
            assert_eq!(raw.offset(), view.raw.offset() + 8);
            assert!(read_span(&stored, raw, 1_000) == value.raw, "{what}");

            let label = view.label.data().expect("label data");
            assert_eq!(read_span(&stored, label, 64), value.label.as_bytes());
            // Carried only when the whole value fits in the span.
            assert_eq!(
                label.inline_bytes(),
                (value.label.len() <= 8).then_some(value.label.as_bytes())
            );

            // A sequence's data is its elements back to back, in the
            // record's byte order.
            let pixels = view.pixels.data().expect("pixel data");
            assert_eq!(pixels.len(), value.pixels.len() as u64 * 2, "{what}");
            let expected: Vec<u8> = value
                .pixels
                .iter()
                .flat_map(|pixel| u16_bytes(endian, *pixel))
                .collect();
            assert!(read_span(&stored, pixels, 4_096) == expected, "{what}");
        }
    }
}

#[test]
fn a_view_refuses_malformed_field_framing() {
    for endian in ENDIANS {
        // Short and chunked records take the same walk.
        for scale in [40usize, 60_000] {
            let value = frame(3, scale);
            let what = format!("{endian:?} scale {scale}");

            let mut fields = good_fields(endian, &value);
            fields.push(field(endian, 0, WireType::U64 as u16, 0, 8, &[0; 8]));
            let error = view_error(endian, fields.concat());
            assert!(
                matches!(
                    error,
                    Error::InvalidCanonicalEncoding("variable field id must be nonzero")
                ),
                "{what}: {error:?}"
            );

            let mut fields = good_fields(endian, &value);
            let gain = value_bytes(endian, &value.gain);
            fields[4] = field(endian, 5, WireType::U32 as u16, 0x0100, 4, &gain);
            let error = view_error(endian, fields.concat());
            assert!(
                matches!(
                    error,
                    Error::InvalidCanonicalEncoding("variable field flags must be zero")
                ),
                "{what}: {error:?}"
            );

            let mut fields = good_fields(endian, &value);
            fields.push(field(endian, 9, 0x7FFE, 0, 0, &[]));
            let error = view_error(endian, fields.concat());
            assert!(
                matches!(error, Error::UnknownWireType(0x7FFE)),
                "{what}: {error:?}"
            );

            for claimed in [5u64, 1 << 40, u64::MAX, u64::MAX - 15] {
                let mut fields = good_fields(endian, &value);
                fields[4] = field(endian, 5, WireType::U32 as u16, 0, claimed, &gain);
                let error = view_error(endian, fields.concat());
                assert!(
                    matches!(error, Error::UnexpectedEof),
                    "{what} claimed {claimed}: {error:?}"
                );
            }

            let mut payload = good_fields(endian, &value).concat();
            payload.extend_from_slice(&[0, 0, 0, 7, 0, 0, 0]);
            let error = view_error(endian, payload);
            assert!(matches!(error, Error::UnexpectedEof), "{what}: {error:?}");

            let mut fields = good_fields(endian, &value);
            fields.push(good_field(endian, 1, &value.seq));
            let error = view_error(endian, fields.concat());
            assert!(
                matches!(
                    error,
                    Error::InvalidCanonicalEncoding("duplicate variable field")
                ),
                "{what}: {error:?}"
            );

            let mut fields = good_fields(endian, &value);
            let seq = value_bytes(endian, &value.seq);
            fields[0] = field(endian, 1, WireType::U32 as u16, 0, 8, &seq);
            let error = view_error(endian, fields.concat());
            assert!(
                matches!(error, Error::WireTypeMismatch { .. }),
                "{what}: {error:?}"
            );
        }
    }
}

#[test]
fn raw_data_is_refused_for_scalars_and_inconsistent_length_prefixes() {
    for endian in ENDIANS {
        let value = frame(4, 40);
        let prefix = |count: u64| value_bytes(endian, &count);

        let stored = store(endian, good_fields(endian, &value).concat());
        let view = stored
            .reader
            .view_block::<Frame>(&stored.entry)
            .expect("view");
        assert!(matches!(
            view.seq.data(),
            Err(Error::InvalidCanonicalEncoding(
                "only byte, string and sequence fields have raw data"
            ))
        ));
        assert!(matches!(
            view.gain.data(),
            Err(Error::InvalidCanonicalEncoding(_))
        ));

        // A byte field too short to hold its length prefix.
        let mut fields = good_fields(endian, &value);
        fields[2] = field(endian, 3, WireType::Bytes as u16, 0, 3, &[1, 2, 3]);
        let stored = store(endian, fields.concat());
        let view = stored
            .reader
            .view_block::<Frame>(&stored.entry)
            .expect("the framing itself is sound");
        assert!(matches!(view.raw.data(), Err(Error::UnexpectedEof)));
        assert_eq!(view.raw.inline_bytes(), Some(&[1u8, 2, 3][..]));

        // A byte prefix must name exactly the rest; a string one too.
        for (declared, held) in [(5u64, 4usize), (3, 4), (0, 1), (u64::MAX, 20)] {
            let mut bytes = prefix(declared);
            bytes.extend(std::iter::repeat_n(b'x', held));
            let mut fields = good_fields(endian, &value);
            fields[2] = field(
                endian,
                3,
                WireType::Bytes as u16,
                0,
                bytes.len() as u64,
                &bytes,
            );
            fields[3] = field(
                endian,
                4,
                WireType::String as u16,
                0,
                bytes.len() as u64,
                &bytes,
            );
            let stored = store(endian, fields.concat());
            let view = stored
                .reader
                .view_block::<Frame>(&stored.entry)
                .expect("view");
            for span in [view.raw, view.label] {
                assert!(
                    matches!(
                        span.data(),
                        Err(Error::InvalidCanonicalEncoding(
                            "field length prefix disagrees with its span"
                        ))
                    ),
                    "{endian:?} declared {declared} held {held}"
                );
            }
        }

        // A sequence prefix is a count: it may be smaller than the byte
        // length, never larger.
        for (count, held, accepted) in [(2u64, 4usize, true), (4, 4, true), (5, 4, false)] {
            let mut bytes = prefix(count);
            bytes.extend(std::iter::repeat_n(0xEE, held));
            let mut fields = good_fields(endian, &value);
            fields[1] = field(
                endian,
                2,
                WireType::Seq as u16,
                0,
                bytes.len() as u64,
                &bytes,
            );
            let stored = store(endian, fields.concat());
            let view = stored
                .reader
                .view_block::<Frame>(&stored.entry)
                .expect("view");
            match view.pixels.data() {
                Ok(data) => {
                    assert!(accepted, "{endian:?} count {count}");
                    assert_eq!(data.len(), held as u64);
                    assert_eq!(read_span(&stored, data, 16), vec![0xEE; held]);
                }
                Err(error) => {
                    assert!(!accepted, "{endian:?} count {count}: {error:?}");
                    assert!(matches!(error, Error::InvalidCanonicalEncoding(_)));
                }
            }
        }
    }
}

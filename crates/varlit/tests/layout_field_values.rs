//! Custom-layout field values: how each field type is written, read back and
//! checked, in the byte order its descriptor declares.

use std::path::{Path, PathBuf};

use varlit::{
    Endian, Error, FileHeaderDescriptor, FooterDescriptor, FormatSpec, IndexPolicy,
    IntegrityPolicy, LayoutAnchor, LayoutBytesSource, LayoutFieldDescriptor, LayoutFieldSource,
    LayoutFieldType, LayoutFieldValue, LayoutFinalize, LayoutPartDescriptor, LayoutPartKind,
    LayoutSegmentInfo, LayoutSpec, LayoutValue, LeadInDescriptor, ManifestPolicy,
    MetadataDescriptor, RawRegionDescriptor, ReadLimits, RecoveryPolicy, SegmentDescriptor,
    SegmentRepeat, SegmentWrite,
};

const BIG: Option<Endian> = Some(Endian::Big);

const fn finalize(target: LayoutAnchor, relative_to: LayoutAnchor) -> LayoutFieldSource {
    LayoutFieldSource::Finalize(LayoutFinalize::new(target, relative_to))
}

const fn field(
    name: &'static str,
    ty: LayoutFieldType,
    source: LayoutFieldSource,
    endian: Option<Endian>,
) -> LayoutFieldDescriptor {
    LayoutFieldDescriptor::new(name, ty, source, endian)
}

const fn bytes(len: u64) -> LayoutFieldType {
    LayoutFieldType::Bytes { len }
}

use LayoutAnchor::{
    AfterLeadIn, FooterEnd, FooterStart, MetadataStart, RawRegionStart, SegmentEnd, SegmentStart,
};
use LayoutFieldSource::{Caller, LiteralBytes, LiteralI64, LiteralU64};
use LayoutFieldType::{I64, U8, U16, U32, U64};

// The format is little-endian; `BIG` fields override it.
const HEADER_LEN: u64 = 19;
static HEADER: &[LayoutFieldDescriptor] = &[
    field("sig", bytes(4), LiteralBytes(b"WIDE"), None),
    field("kind", U8, LiteralU64(7), None),
    field("rev", U16, LiteralU64(0x0102), BIG),
    field("bias", I64, LiteralI64(-5), None),
    field("owner", U32, Caller, BIG),
];

const LEAD_IN_LEN: u64 = 59;
static LEAD_IN: &[LayoutFieldDescriptor] = &[
    field("tag", bytes(4), LiteralBytes(b"SEGM"), None), // 0
    field("version", U8, LiteralU64(3), None),           // 4
    field("flags", U16, Caller, BIG),                    // 5
    field("count", U32, Caller, BIG),                    // 7
    field("stamp", U64, Caller, BIG),                    // 11
    field("delta", I64, Caller, BIG),                    // 19
    field("level", U8, Caller, None),                    // 27
    field("zero", I64, LiteralI64(-9), None),            // 28
    field("end", U32, finalize(SegmentEnd, SegmentStart), BIG), // 36
    field("raw", U16, finalize(RawRegionStart, AfterLeadIn), None), // 40
    field("meta", U8, finalize(RawRegionStart, MetadataStart), None), // 42
    field("body", U64, finalize(FooterStart, RawRegionStart), BIG), // 43
    field("tail", I64, finalize(FooterEnd, FooterStart), None), // 51
];

const FOOTER_LEN: u64 = 46;
static FOOTER: &[LayoutFieldDescriptor] = &[
    field("seal", bytes(2), LiteralBytes(b"OK"), None), // 0
    field("mark", U16, LiteralU64(0xBEEF), None),       // 2
    field("sign", I64, LiteralI64(-2), BIG),            // 4
    field("note", bytes(3), Caller, None),              // 12
    field("total", I64, finalize(SegmentEnd, SegmentStart), BIG), // 15
    field("back", U16, finalize(FooterStart, MetadataStart), BIG), // 23
    field("span", U8, finalize(FooterEnd, FooterStart), None), // 25
    field("size", U32, finalize(SegmentEnd, AfterLeadIn), None), // 26
    field("full", U64, finalize(FooterEnd, SegmentStart), None), // 30
    field("gain", I64, LiteralU64(6), None),            // 38
];

static PARTS: &[LayoutPartDescriptor] = &[
    LayoutPartDescriptor::new(
        "Head",
        LayoutPartKind::FileHeader(FileHeaderDescriptor::new("Head", HEADER)),
    ),
    LayoutPartDescriptor::new(
        "Seg",
        LayoutPartKind::Segment(SegmentDescriptor::new(
            "Seg",
            SegmentRepeat::UntilEof,
            LeadInDescriptor::new("Lead", LEAD_IN),
            MetadataDescriptor::new("Meta", LayoutBytesSource::Caller),
            RawRegionDescriptor::new("Raw", LayoutBytesSource::Caller),
            Some(FooterDescriptor::new("Foot", FOOTER)),
        )),
    ),
];

fn spec_with(parts: &'static [LayoutPartDescriptor]) -> FormatSpec {
    FormatSpec::new(
        b"WIDE",
        1,
        Endian::Little,
        0,
        IndexPolicy::ScanOnOpen,
        IntegrityPolicy::None,
        RecoveryPolicy::Strict,
        ManifestPolicy::None,
        &[],
    )
    .with_layout(LayoutSpec::none_with_parts(parts))
    .with_read_limits(ReadLimits::finite_all(u64::MAX))
}

fn spec() -> FormatSpec {
    spec_with(PARTS)
}

fn value(name: &'static str, value: LayoutValue) -> LayoutFieldValue {
    LayoutFieldValue::new(name, value)
}

fn owner() -> Vec<LayoutFieldValue> {
    vec![value("owner", LayoutValue::U32(0xA1B2_C3D4))]
}

/// Caller values for the lead-in, each of its field's own type.
fn lead_in_values() -> Vec<LayoutFieldValue> {
    vec![
        value("flags", LayoutValue::U16(0x1234)),
        value("count", LayoutValue::U32(0x0102_0304)),
        value("stamp", LayoutValue::U64(0x1122_3344_5566_7788)),
        value("delta", LayoutValue::I64(-2)),
        value("level", LayoutValue::U8(9)),
    ]
}

fn footer_values() -> Vec<LayoutFieldValue> {
    vec![value("note", LayoutValue::Bytes(b"abc".to_vec()))]
}

/// `values` with the value of `name` replaced.
fn with_value(
    mut values: Vec<LayoutFieldValue>,
    name: &'static str,
    replacement: LayoutValue,
) -> Vec<LayoutFieldValue> {
    let slot = values
        .iter_mut()
        .find(|value| value.name == name)
        .expect("a declared caller field");
    slot.value = replacement;
    values
}

const METADATA: &[u8] = b"mm";
const RAW: &[u8] = b"rrrrr";

fn file_in(directory: &tempfile::TempDir) -> PathBuf {
    directory.path().join("wide.bin")
}

/// Creates the file and writes one segment; returns what the writer reported.
fn write_one(
    path: &Path,
    header: &[LayoutFieldValue],
    fields: &[LayoutFieldValue],
    footer: &[LayoutFieldValue],
) -> varlit::Result<LayoutSegmentInfo> {
    let mut writer = spec().create_layout_writer_with_header(path, header)?;
    let info = writer.write_segment(SegmentWrite::new("Seg", fields, footer, METADATA, RAW))?;
    writer.sync()?;
    Ok(info)
}

/// The bytes `write_one` produces for the values above, built by hand.
fn expected_bytes() -> Vec<u8> {
    let mut out = Vec::new();
    // File header.
    out.extend_from_slice(b"WIDE");
    out.push(7);
    out.extend_from_slice(&0x0102u16.to_be_bytes());
    out.extend_from_slice(&(-5i64).to_le_bytes());
    out.extend_from_slice(&0xA1B2_C3D4u32.to_be_bytes());
    assert_eq!(out.len() as u64, HEADER_LEN);
    // Lead-in. The segment is 59 + 2 + 5 + 46 = 112 bytes.
    out.extend_from_slice(b"SEGM");
    out.push(3);
    out.extend_from_slice(&0x1234u16.to_be_bytes());
    out.extend_from_slice(&0x0102_0304u32.to_be_bytes());
    out.extend_from_slice(&0x1122_3344_5566_7788u64.to_be_bytes());
    out.extend_from_slice(&(-2i64).to_be_bytes());
    out.push(9);
    out.extend_from_slice(&(-9i64).to_le_bytes());
    out.extend_from_slice(&112u32.to_be_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.push(2);
    out.extend_from_slice(&5u64.to_be_bytes());
    out.extend_from_slice(&46i64.to_le_bytes());
    assert_eq!(out.len() as u64, HEADER_LEN + LEAD_IN_LEN);
    out.extend_from_slice(METADATA);
    out.extend_from_slice(RAW);
    // Footer.
    out.extend_from_slice(b"OK");
    out.extend_from_slice(&0xBEEFu16.to_le_bytes());
    out.extend_from_slice(&(-2i64).to_be_bytes());
    out.extend_from_slice(b"abc");
    out.extend_from_slice(&112i64.to_be_bytes());
    out.extend_from_slice(&7u16.to_be_bytes());
    out.push(46);
    out.extend_from_slice(&53u32.to_le_bytes());
    out.extend_from_slice(&112u64.to_le_bytes());
    out.extend_from_slice(&6i64.to_le_bytes());
    assert_eq!(out.len() as u64, HEADER_LEN + 112);
    out
}

fn expected_lead_in() -> Vec<LayoutFieldValue> {
    vec![
        value("tag", LayoutValue::Bytes(b"SEGM".to_vec())),
        value("version", LayoutValue::U8(3)),
        value("flags", LayoutValue::U16(0x1234)),
        value("count", LayoutValue::U32(0x0102_0304)),
        value("stamp", LayoutValue::U64(0x1122_3344_5566_7788)),
        value("delta", LayoutValue::I64(-2)),
        value("level", LayoutValue::U8(9)),
        value("zero", LayoutValue::I64(-9)),
        value("end", LayoutValue::U32(112)),
        value("raw", LayoutValue::U16(2)),
        value("meta", LayoutValue::U8(2)),
        value("body", LayoutValue::U64(5)),
        value("tail", LayoutValue::I64(46)),
    ]
}

fn expected_footer() -> Vec<LayoutFieldValue> {
    vec![
        value("seal", LayoutValue::Bytes(b"OK".to_vec())),
        value("mark", LayoutValue::U16(0xBEEF)),
        value("sign", LayoutValue::I64(-2)),
        value("note", LayoutValue::Bytes(b"abc".to_vec())),
        value("total", LayoutValue::I64(112)),
        value("back", LayoutValue::U16(7)),
        value("span", LayoutValue::U8(46)),
        value("size", LayoutValue::U32(53)),
        value("full", LayoutValue::U64(112)),
        value("gain", LayoutValue::I64(6)),
    ]
}

#[test]
fn every_field_type_is_written_and_read_back_in_its_declared_byte_order() {
    let directory = tempfile::tempdir().unwrap();
    let path = file_in(&directory);
    let written = write_one(&path, &owner(), &lead_in_values(), &footer_values()).unwrap();

    assert_eq!(std::fs::read(&path).unwrap(), expected_bytes());
    assert_eq!(written.fields, expected_lead_in());
    assert_eq!(written.footer_fields, expected_footer());
    assert_eq!(
        (
            written.segment_start,
            written.lead_in_len,
            written.metadata_offset,
            written.metadata_len,
            written.raw_offset,
            written.raw_len,
            written.footer_offset,
            written.footer_len,
            written.segment_end,
        ),
        (19, LEAD_IN_LEN, 78, 2, 80, 5, 85, FOOTER_LEN, 131)
    );

    let reader = spec().open_layout_reader(&path).unwrap();
    assert_eq!(reader.file_header_len(), HEADER_LEN);
    assert_eq!(
        reader.file_header_fields(),
        [
            value("sig", LayoutValue::Bytes(b"WIDE".to_vec())),
            value("kind", LayoutValue::U8(7)),
            value("rev", LayoutValue::U16(0x0102)),
            value("bias", LayoutValue::I64(-5)),
            value("owner", LayoutValue::U32(0xA1B2_C3D4)),
        ]
    );
    assert_eq!(reader.segment_count(), 1);
    // The reader rebuilds from the file exactly what the writer reported.
    assert_eq!(reader.segment(0).unwrap(), Some(written));
    let mut raw = Vec::new();
    reader.read_raw_into(0, &mut raw).unwrap();
    assert_eq!(raw, RAW);
}

#[test]
fn a_narrower_or_u64_caller_value_is_stored_as_the_declared_field_type() {
    let directory = tempfile::tempdir().unwrap();
    let exact_path = directory.path().join("exact.bin");
    let other_path = directory.path().join("other.bin");

    // Each row: the value handed to the writer, and the value of the field's
    // own type that it must be stored as.
    let rows: Vec<(&'static str, LayoutValue, LayoutValue)> = vec![
        ("level", LayoutValue::U64(200), LayoutValue::U8(200)),
        ("flags", LayoutValue::U8(0x34), LayoutValue::U16(0x34)),
        ("flags", LayoutValue::U64(0xFFFF), LayoutValue::U16(0xFFFF)),
        ("count", LayoutValue::U8(7), LayoutValue::U32(7)),
        ("count", LayoutValue::U16(0x0102), LayoutValue::U32(0x0102)),
        (
            "count",
            LayoutValue::U64(0xFFFF_FFFF),
            LayoutValue::U32(0xFFFF_FFFF),
        ),
        ("stamp", LayoutValue::U8(9), LayoutValue::U64(9)),
        ("stamp", LayoutValue::U16(0x0A0B), LayoutValue::U64(0x0A0B)),
        (
            "stamp",
            LayoutValue::U32(0x0A0B_0C0D),
            LayoutValue::U64(0x0A0B_0C0D),
        ),
        ("delta", LayoutValue::U8(11), LayoutValue::I64(11)),
        ("delta", LayoutValue::U16(0x0A0B), LayoutValue::I64(0x0A0B)),
        (
            "delta",
            LayoutValue::U32(0x0A0B_0C0D),
            LayoutValue::I64(0x0A0B_0C0D),
        ),
        (
            "delta",
            LayoutValue::U64(i64::MAX as u64),
            LayoutValue::I64(i64::MAX),
        ),
    ];
    for (name, given, stored) in rows {
        let exact = write_one(
            &exact_path,
            &owner(),
            &with_value(lead_in_values(), name, stored.clone()),
            &footer_values(),
        )
        .unwrap();
        let other = write_one(
            &other_path,
            &owner(),
            &with_value(lead_in_values(), name, given.clone()),
            &footer_values(),
        )
        .unwrap();

        let case = format!("{name} given {given:?}");
        assert_eq!(other.fields, exact.fields, "{case}");
        assert_eq!(
            other
                .fields
                .iter()
                .find(|field| field.name == name)
                .map(|field| &field.value),
            Some(&stored),
            "{case}"
        );
        assert_eq!(
            std::fs::read(&other_path).unwrap(),
            std::fs::read(&exact_path).unwrap(),
            "{case}"
        );
        let reader = spec().open_layout_reader(&other_path).unwrap();
        assert_eq!(
            reader.segment(0).unwrap().unwrap().field(name),
            Some(&stored),
            "{case}"
        );
    }

    // The file header takes the same conversions.
    for given in [LayoutValue::U8(5), LayoutValue::U16(5), LayoutValue::U64(5)] {
        write_one(
            &other_path,
            &[value("owner", given.clone())],
            &lead_in_values(),
            &footer_values(),
        )
        .unwrap();
        let reader = spec().open_layout_reader(&other_path).unwrap();
        assert_eq!(
            reader.file_header_field("owner"),
            Some(&LayoutValue::U32(5)),
            "owner given {given:?}"
        );
        assert_eq!(
            std::fs::read(&other_path).unwrap()[15..19],
            5u32.to_be_bytes()
        );
    }
}

#[test]
fn a_caller_value_that_does_not_fit_its_field_is_refused_before_any_byte_is_written() {
    let directory = tempfile::tempdir().unwrap();
    let path = file_in(&directory);
    let mut writer = spec()
        .create_layout_writer_with_header(&path, &owner())
        .unwrap();
    writer
        .write_segment(SegmentWrite::new(
            "Seg",
            &lead_in_values(),
            &footer_values(),
            METADATA,
            RAW,
        ))
        .unwrap();
    writer.sync().unwrap();
    let before = std::fs::read(&path).unwrap();
    assert_eq!(before, expected_bytes());

    let refused_lead_in = [
        // Out of the field's range.
        ("level", LayoutValue::U64(256)),
        ("flags", LayoutValue::U64(0x1_0000)),
        ("count", LayoutValue::U64(0x1_0000_0000)),
        ("delta", LayoutValue::U64(i64::MAX as u64 + 1)),
        // A wider or signed type than the field's, whatever the value.
        ("level", LayoutValue::U16(9)),
        ("level", LayoutValue::U32(9)),
        ("level", LayoutValue::I64(9)),
        ("flags", LayoutValue::U32(9)),
        ("flags", LayoutValue::I64(9)),
        ("count", LayoutValue::I64(9)),
        ("stamp", LayoutValue::I64(9)),
        // Bytes are not a number.
        ("level", LayoutValue::Bytes(vec![9])),
        ("stamp", LayoutValue::Bytes(vec![0; 8])),
        ("delta", LayoutValue::Bytes(vec![0; 8])),
    ];
    for (name, given) in refused_lead_in {
        let fields = with_value(lead_in_values(), name, given.clone());
        let error = writer
            .write_segment(SegmentWrite::new(
                "Seg",
                &fields,
                &footer_values(),
                METADATA,
                RAW,
            ))
            .unwrap_err();
        assert!(
            matches!(error, Error::LayoutFieldTypeMismatch(field) if field == name),
            "{name} given {given:?}: {error:?}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), before, "{name} {given:?}");
    }

    let refused_footer = [
        LayoutValue::Bytes(b"ab".to_vec()),
        LayoutValue::Bytes(b"abcd".to_vec()),
        LayoutValue::U8(1),
        LayoutValue::U64(1),
    ];
    for given in refused_footer {
        let footer = [value("note", given.clone())];
        let error = writer
            .write_segment(SegmentWrite::new(
                "Seg",
                &lead_in_values(),
                &footer,
                METADATA,
                RAW,
            ))
            .unwrap_err();
        assert!(
            matches!(error, Error::LayoutFieldTypeMismatch("note")),
            "note given {given:?}: {error:?}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), before, "note {given:?}");
    }

    // The writer is still usable, and appends where the file ended.
    let second = writer
        .write_segment(SegmentWrite::new(
            "Seg",
            &lead_in_values(),
            &footer_values(),
            METADATA,
            RAW,
        ))
        .unwrap();
    assert_eq!(second.segment_start, before.len() as u64);
    drop(writer);
    assert_eq!(spec().open_layout_reader(&path).unwrap().segment_count(), 2);
}

#[test]
fn a_segment_too_long_for_a_narrow_finalized_field_is_refused_and_rolled_back() {
    let directory = tempfile::tempdir().unwrap();
    let path = file_in(&directory);
    let mut writer = spec()
        .create_layout_writer_with_header(&path, &owner())
        .unwrap();
    writer
        .write_segment(SegmentWrite::new(
            "Seg",
            &lead_in_values(),
            &footer_values(),
            METADATA,
            RAW,
        ))
        .unwrap();
    writer.sync().unwrap();
    let before = std::fs::read(&path).unwrap();
    let segment_start = before.len() as u64;

    // `meta` is a `u8` holding the metadata length, and `raw` a `u16` holding
    // the same distance: 255 and 65 535 bytes are the most they can describe.
    for metadata_len in [256usize, 65_536] {
        let metadata = vec![0x5A; metadata_len];
        let error = writer
            .write_segment(SegmentWrite::new(
                "Seg",
                &lead_in_values(),
                &footer_values(),
                &metadata,
                RAW,
            ))
            .unwrap_err();
        assert!(
            matches!(error, Error::LayoutInvalidSegmentBounds { offset } if offset == segment_start),
            "{metadata_len}: {error:?}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), before, "{metadata_len}");
    }

    // The longest metadata `meta` can describe is written, and read back.
    let metadata = vec![0x5A; 255];
    let info = writer
        .write_segment(SegmentWrite::new(
            "Seg",
            &lead_in_values(),
            &footer_values(),
            &metadata,
            RAW,
        ))
        .unwrap();
    assert_eq!(info.segment_start, segment_start);
    assert_eq!(info.field("meta"), Some(&LayoutValue::U8(255)));
    assert_eq!(info.field("raw"), Some(&LayoutValue::U16(255)));
    drop(writer);

    let reader = spec().open_layout_reader(&path).unwrap();
    assert_eq!(reader.segment_count(), 2);
    assert_eq!(reader.segment(1).unwrap(), Some(info));
    let mut read_back = Vec::new();
    reader.read_metadata_into(1, &mut read_back).unwrap();
    assert_eq!(read_back, metadata);
}

/// Writes the reference file, flips one bit of the byte at `offset`, and
/// returns what opening a reader says.
fn open_with_flipped_byte(offset: u64) -> Error {
    let directory = tempfile::tempdir().unwrap();
    let path = file_in(&directory);
    let mut bytes = expected_bytes();
    bytes[offset as usize] ^= 0x01;
    std::fs::write(&path, &bytes).unwrap();
    spec()
        .open_layout_reader(&path)
        .expect_err("a damaged field must refuse the open")
}

#[test]
fn the_reference_bytes_open_when_they_are_written_by_hand() {
    // The flipped-byte tests below start from these bytes, so a refusal there
    // is the flipped byte and nothing else.
    let directory = tempfile::tempdir().unwrap();
    let path = file_in(&directory);
    std::fs::write(&path, expected_bytes()).unwrap();
    let reader = spec().open_layout_reader(&path).unwrap();
    let segment = reader.segment(0).unwrap().unwrap();
    assert_eq!(segment.fields, expected_lead_in());
    assert_eq!(segment.footer_fields, expected_footer());
}

#[test]
fn a_damaged_literal_is_reported_with_its_field_and_offset() {
    let lead_in = HEADER_LEN;
    let footer = 85;
    let cases: [(&'static str, u64, u64); 7] = [
        // (field, the field's offset, the byte flipped)
        ("version", lead_in + 4, lead_in + 4),
        ("zero", lead_in + 28, lead_in + 28),
        ("zero", lead_in + 28, lead_in + 35),
        ("seal", footer, footer + 1),
        ("mark", footer + 2, footer + 3),
        ("sign", footer + 4, footer + 11),
        ("gain", footer + 38, footer + 38),
    ];
    for (name, field_offset, flipped) in cases {
        let error = open_with_flipped_byte(flipped);
        assert!(
            matches!(
                error,
                Error::LayoutLiteralMismatch { field, offset }
                    if field == name && offset == field_offset
            ),
            "{name} flipped at {flipped}: {error:?}"
        );
    }
}

#[test]
fn a_damaged_footer_offset_field_is_reported_with_its_field_and_offset() {
    let footer = 85;
    let cases: [(&'static str, u64, u64); 6] = [
        ("total", footer + 15, footer + 22),
        // The sign byte of a signed offset.
        ("total", footer + 15, footer + 15),
        ("back", footer + 23, footer + 24),
        ("span", footer + 25, footer + 25),
        ("size", footer + 26, footer + 26),
        ("full", footer + 30, footer + 30),
    ];
    for (name, field_offset, flipped) in cases {
        let error = open_with_flipped_byte(flipped);
        assert!(
            matches!(
                error,
                Error::LayoutLiteralMismatch { field, offset }
                    if field == name && offset == field_offset
            ),
            "{name} flipped at {flipped}: {error:?}"
        );
    }
}

#[test]
fn a_damaged_lead_in_offset_field_is_refused_and_named() {
    let lead_in = HEADER_LEN;
    // Fields a scan does not derive the segment from: each is checked against
    // the bounds the scan found. The offset reported is the segment's start.
    let cases: [(&'static str, u64); 3] = [
        ("meta", lead_in + 42),
        ("body", lead_in + 50),
        ("tail", lead_in + 51),
    ];
    for (name, flipped) in cases {
        let error = open_with_flipped_byte(flipped);
        assert!(
            matches!(
                error,
                Error::LayoutLiteralMismatch { field, offset }
                    if field == name && offset == lead_in
            ),
            "{name} flipped at {flipped}: {error:?}"
        );
    }
}

// A segment whose first finalized fields cannot be resolved by a scan: the
// scan must skip them and take the ones that can.
static SKIPPING_LEAD_IN: &[LayoutFieldDescriptor] = &[
    field("tag", bytes(2), LiteralBytes(b"SK"), None),
    field("foot", U16, finalize(SegmentEnd, FooterStart), None),
    field("self", U8, finalize(RawRegionStart, RawRegionStart), None),
    field("end", U16, finalize(SegmentEnd, RawRegionStart), BIG),
    field("raw", U8, finalize(RawRegionStart, SegmentStart), None),
];
static SKIPPING_FOOTER: &[LayoutFieldDescriptor] =
    &[field("seal", bytes(3), LiteralBytes(b"END"), None)];
static SKIPPING_PARTS: &[LayoutPartDescriptor] = &[LayoutPartDescriptor::new(
    "Skip",
    LayoutPartKind::Segment(SegmentDescriptor::new(
        "Skip",
        SegmentRepeat::UntilEof,
        LeadInDescriptor::new("Lead", SKIPPING_LEAD_IN),
        MetadataDescriptor::new("Meta", LayoutBytesSource::Caller),
        RawRegionDescriptor::new("Raw", LayoutBytesSource::Caller),
        Some(FooterDescriptor::new("Foot", SKIPPING_FOOTER)),
    )),
)];

#[test]
fn a_scan_skips_offset_fields_measured_from_anchors_it_does_not_know_yet() {
    let directory = tempfile::tempdir().unwrap();
    let path = file_in(&directory);
    let spec = spec_with(SKIPPING_PARTS);
    let mut writer = spec.create_layout_writer(&path).unwrap();
    let first = writer
        .write_segment(SegmentWrite::new("Skip", &[], &[], b"abc", b"0123456789"))
        .unwrap();
    let second = writer
        .write_segment(SegmentWrite::new("Skip", &[], &[], b"", b"xy"))
        .unwrap();
    writer.sync().unwrap();
    drop(writer);

    // Lead-in 8, metadata 3, raw 10, footer 3.
    assert_eq!(
        first.fields,
        [
            value("tag", LayoutValue::Bytes(b"SK".to_vec())),
            value("foot", LayoutValue::U16(3)),
            value("self", LayoutValue::U8(0)),
            value("end", LayoutValue::U16(13)),
            value("raw", LayoutValue::U8(11)),
        ]
    );
    let mut expected = Vec::new();
    expected.extend_from_slice(b"SK");
    expected.extend_from_slice(&3u16.to_le_bytes());
    expected.push(0);
    expected.extend_from_slice(&13u16.to_be_bytes());
    expected.push(11);
    expected.extend_from_slice(b"abc0123456789END");
    // The second segment starts at 24: lead-in 8, no metadata, raw 2, footer 3.
    expected.extend_from_slice(b"SK");
    expected.extend_from_slice(&3u16.to_le_bytes());
    expected.push(0);
    expected.extend_from_slice(&5u16.to_be_bytes());
    expected.push(8);
    expected.extend_from_slice(b"xyEND");
    assert_eq!(std::fs::read(&path).unwrap(), expected);

    let reader = spec.open_layout_reader(&path).unwrap();
    assert_eq!(reader.segment_count(), 2);
    assert_eq!(reader.segment(0).unwrap(), Some(first));
    assert_eq!(reader.segment(1).unwrap(), Some(second));
    let mut raw = Vec::new();
    reader.read_raw_into(1, &mut raw).unwrap();
    assert_eq!(raw, b"xy");

    // The skipped fields are still checked once the bounds are known.
    for (name, flipped) in [("foot", 2usize), ("self", 4)] {
        let mut damaged = expected.clone();
        damaged[flipped] ^= 0x01;
        std::fs::write(&path, &damaged).unwrap();
        let error = spec.open_layout_reader(&path).unwrap_err();
        assert!(
            matches!(
                error,
                Error::LayoutLiteralMismatch { field, offset: 0 } if field == name
            ),
            "{name}: {error:?}"
        );
    }
}

#[test]
fn a_refused_file_header_leaves_an_existing_file_as_it_was() {
    let directory = tempfile::tempdir().unwrap();
    let path = file_in(&directory);
    write_one(&path, &owner(), &lead_in_values(), &footer_values()).unwrap();
    let before = std::fs::read(&path).unwrap();

    // An undeclared field is refused before the file is touched.
    let unexpected = [
        value("owner", LayoutValue::U32(1)),
        value("stranger", LayoutValue::U32(1)),
    ];
    let error = spec()
        .create_layout_writer_with_header(&path, &unexpected)
        .unwrap_err();
    assert!(
        matches!(&error, Error::LayoutFieldUnexpected(name) if name == "stranger"),
        "{error:?}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);

    // So must a missing one and a mistyped one be.
    let error = spec()
        .create_layout_writer_with_header(&path, &[])
        .unwrap_err();
    assert!(
        matches!(error, Error::LayoutFieldMissing("owner")),
        "{error:?}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), before, "missing field");

    let mistyped = [value("owner", LayoutValue::I64(1))];
    let error = spec()
        .create_layout_writer_with_header(&path, &mistyped)
        .unwrap_err();
    assert!(
        matches!(error, Error::LayoutFieldTypeMismatch("owner")),
        "{error:?}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), before, "mistyped field");
}

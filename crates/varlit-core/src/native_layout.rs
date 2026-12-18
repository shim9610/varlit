use std::io::{Read, Write};

use crate::{
    CompressionHeaderMode, CompressionPolicy, Endian, Error, FormatSpec, LayoutAnchor,
    LayoutFinalize, LayoutPlanField, LayoutPlanFieldSource, LayoutPlanFieldType, LayoutPlanLen,
    Result,
    file::{RecordFooterFields, RecordHeaderFields},
    layout::LayoutValue,
};

const CONTAINER_MARKER_V1: &[u8; 6] = b"VARVE1";
const CONTAINER_MARKER_V2: &[u8; 6] = b"VARVE2";
const CONTAINER_MARKER_V3: &[u8; 6] = b"VARVE3";
/// The same three containers, in a file that writes a variable block in a
/// positional slot behind a `u64` length (`crate::format::PositionalRule`).
/// Releases before it refuse these markers with
/// [`Error::UnsupportedContainer`] rather than read such a file by the
/// unframed rule.
const CONTAINER_MARKER_FRAMED_V1: &[u8; 6] = b"VARVF1";
const CONTAINER_MARKER_FRAMED_V2: &[u8; 6] = b"VARVF2";
const CONTAINER_MARKER_FRAMED_V3: &[u8; 6] = b"VARVF3";
const FILE_HEADER_FIXED_LEN: u64 = 6 + 2 + 1 + 1 + 8;
/// The largest extension region a reader accepts when the format declares no
/// ceiling of its own.
///
/// The region's length field is a `u32`, so an unbounded reader could otherwise
/// be told to allocate 4 GiB before a single block is parsed. Header blocks are
/// tens of bytes, so 64 KiB is far above any undeclared use and keeps that
/// allocation bounded, which is what open being cheap depends on.
///
/// It is the default rather than the rule: a format that needs a larger region
/// declares `limits { header_extension: .. }`, and every site that used to read
/// this constant now reads
/// [`ReadLimits::effective_max_file_header_extension_len`], which returns this
/// value when nothing was declared.
pub(crate) const DEFAULT_MAX_FILE_HEADER_EXTENSION_LEN: u64 = 64 * 1024;
const FILE_EXPLICIT_COMPRESSION_HEADER_LEN: u64 = 28;
const INTERNAL_PREFIX_LEN: usize = 4 + 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NativeFieldSource {
    LiteralBytes(&'static [u8]),
    LiteralU64(u64),
    Caller,
    Native(&'static str),
    Finalize(LayoutFinalize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct NativeField {
    name: &'static str,
    ty: NativeFieldType,
    source: NativeFieldSource,
}

/// Which record field an entry of `RECORD_HEADER_FIELDS` /
/// `RECORD_FOOTER_FIELDS` *is*.
///
/// `NativeField::name` stays what it was — it is what
/// `native_field_source_to_plan` publishes into `LayoutPlanField` and what
/// `Error::LayoutFieldTypeMismatch` / `Error::LayoutFieldMissing` carry — but
/// it is no longer what encode and decode dispatch on. The four dispatch sites
/// match this enum exhaustively, so a table entry added without a role is a
/// compile error instead of an `Error::InvalidFormatSpec` raised once per
/// record framed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NativeRecordField {
    BlockId,
    BlockVersion,
    RecordFlags,
    Sequence,
    PayloadLen,
    Checksum,
    UncompressedLenHint,
    FooterMagic,
    FooterVersion,
    FooterFlags,
    PrevSameBlockOffset,
    PrevSameKeyOffset,
    FooterCrc32,
    FooterReserved,
}

/// A record header/footer table entry: the wire description plus the role that
/// selects the value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct NativeRecordFieldDef {
    role: NativeRecordField,
    field: NativeField,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NativeFieldType {
    Bytes { len: u64 },
    U8,
    U16,
    U32,
    U64,
}

impl NativeFieldType {
    const fn byte_len(self) -> u64 {
        match self {
            Self::Bytes { len } => len,
            Self::U8 => 1,
            Self::U16 => 2,
            Self::U32 => 4,
            Self::U64 => 8,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DecodedRecordHeader {
    pub(crate) fields: RecordHeaderFields,
    pub(crate) lead_in_len: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DecodedFileHeader {
    pub(crate) anchors: crate::anchor::AnchorPolicy,
    /// Whether the container marker records the unframed positional rule of
    /// 0.13 and earlier (`VARVE*`) rather than the framed one (`VARVF*`).
    pub(crate) legacy_positional: bool,
    pub(crate) schema_hash: u64,
    pub(crate) extensions: Vec<u8>,
    pub(crate) has_extension_len: bool,
    pub(crate) header_len: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NativeFileHeaderField {
    Magic,
    ContainerMarker,
    FormatVersion,
    Endian,
    Flags,
    SchemaHash,
    ExtensionLen,
    Extensions,
}

const RECORD_HEADER_FIELDS: &[NativeRecordFieldDef] = &[
    NativeRecordFieldDef {
        role: NativeRecordField::BlockId,
        field: NativeField {
            name: "block_id",
            ty: NativeFieldType::U32,
            source: NativeFieldSource::Caller,
        },
    },
    NativeRecordFieldDef {
        role: NativeRecordField::BlockVersion,
        field: NativeField {
            name: "block_version",
            ty: NativeFieldType::U16,
            source: NativeFieldSource::Caller,
        },
    },
    NativeRecordFieldDef {
        role: NativeRecordField::RecordFlags,
        field: NativeField {
            name: "flags",
            ty: NativeFieldType::U16,
            source: NativeFieldSource::Native("record_flags"),
        },
    },
    NativeRecordFieldDef {
        role: NativeRecordField::Sequence,
        field: NativeField {
            name: "sequence",
            ty: NativeFieldType::U64,
            source: NativeFieldSource::Native("sequence"),
        },
    },
    NativeRecordFieldDef {
        role: NativeRecordField::PayloadLen,
        field: NativeField {
            name: "payload_len",
            ty: NativeFieldType::U64,
            source: NativeFieldSource::Finalize(LayoutFinalize {
                target: LayoutAnchor::FooterStart,
                relative_to: LayoutAnchor::RawRegionStart,
            }),
        },
    },
    NativeRecordFieldDef {
        role: NativeRecordField::Checksum,
        field: NativeField {
            name: "checksum",
            ty: NativeFieldType::U32,
            source: NativeFieldSource::Native("checksum"),
        },
    },
    NativeRecordFieldDef {
        role: NativeRecordField::UncompressedLenHint,
        field: NativeField {
            name: "uncompressed_len_hint",
            ty: NativeFieldType::U32,
            source: NativeFieldSource::Native("uncompressed_len_hint"),
        },
    },
];

const RECORD_FOOTER_FIELDS: &[NativeRecordFieldDef] = &[
    NativeRecordFieldDef {
        role: NativeRecordField::FooterMagic,
        field: NativeField {
            name: "magic",
            ty: NativeFieldType::Bytes { len: 4 },
            source: NativeFieldSource::LiteralBytes(crate::file::RECORD_FOOTER_MAGIC),
        },
    },
    NativeRecordFieldDef {
        role: NativeRecordField::FooterVersion,
        field: NativeField {
            name: "footer_version",
            ty: NativeFieldType::U16,
            source: NativeFieldSource::LiteralU64(crate::file::RECORD_FOOTER_VERSION as u64),
        },
    },
    NativeRecordFieldDef {
        role: NativeRecordField::FooterFlags,
        field: NativeField {
            name: "footer_flags",
            ty: NativeFieldType::U16,
            source: NativeFieldSource::Native("footer_flags"),
        },
    },
    NativeRecordFieldDef {
        role: NativeRecordField::PrevSameBlockOffset,
        field: NativeField {
            name: "prev_same_block_offset",
            ty: NativeFieldType::U64,
            source: NativeFieldSource::Native("prev_same_block_offset"),
        },
    },
    NativeRecordFieldDef {
        role: NativeRecordField::PrevSameKeyOffset,
        field: NativeField {
            name: "prev_same_key_offset",
            ty: NativeFieldType::U64,
            source: NativeFieldSource::Native("prev_same_key_offset"),
        },
    },
    NativeRecordFieldDef {
        role: NativeRecordField::FooterCrc32,
        field: NativeField {
            name: "footer_crc32",
            ty: NativeFieldType::U32,
            source: NativeFieldSource::LiteralU64(0),
        },
    },
    NativeRecordFieldDef {
        role: NativeRecordField::FooterReserved,
        field: NativeField {
            name: "reserved",
            ty: NativeFieldType::U32,
            source: NativeFieldSource::LiteralU64(0),
        },
    },
];

/// Sum of the declared field widths, folded at compile time.
///
/// `NativeFieldType::byte_len` is already `const fn`, so the two per-record
/// folds this used to drive — `read_native_record_header`'s `lead_in_len` and
/// `NativeRecordAnchors::new` — become constants.
const fn native_record_fields_len(fields: &[NativeRecordFieldDef]) -> u64 {
    let mut total = 0;
    let mut index = 0;
    while index < fields.len() {
        total += fields[index].field.ty.byte_len();
        index += 1;
    }
    total
}

const RECORD_HEADER_FIELDS_LEN: u64 = native_record_fields_len(RECORD_HEADER_FIELDS);
const RECORD_FOOTER_FIELDS_LEN: u64 = native_record_fields_len(RECORD_FOOTER_FIELDS);

/// The length contract, discharged by the compiler.
///
/// This used to be `ensure_native_record_layout_contract`, re-derived from the
/// tables on every encode and every decode. A table that no longer sums to the
/// published 32-byte header or footer now fails the build instead of failing
/// `FormatSpec::validate` at open.
const _: () = {
    assert!(RECORD_HEADER_FIELDS.len() == 7);
    assert!(RECORD_FOOTER_FIELDS.len() == 7);
    assert!(RECORD_HEADER_FIELDS_LEN == crate::file::RECORD_HEADER_LEN);
    assert!(RECORD_FOOTER_FIELDS_LEN == crate::file::RECORD_FOOTER_LEN);
};

pub(crate) fn native_file_header_plan_fields(spec: FormatSpec) -> Vec<LayoutPlanField> {
    let extension_len = native_file_header_plan_extension_len(spec);
    let mut fields = Vec::new();
    visit_native_file_header_fields(spec, extension_len, |field| {
        fields.push(native_file_header_field_to_plan(spec, field, extension_len));
        Ok(())
    })
    .expect("native file-header field visitor cannot fail while collecting plan fields");
    fields
}

pub(crate) fn native_file_header_len(spec: FormatSpec, extension_len: u64) -> u64 {
    checked_native_file_header_len(spec, extension_len)
        .expect("native file-header length is constrained to u32 extensions")
}

pub(crate) fn checked_native_file_header_len(spec: FormatSpec, extension_len: u64) -> Result<u64> {
    let ext_len_field = if extension_len == 0 && !spec.spec_needs_record_footer() {
        0
    } else {
        4
    };
    let magic_len =
        u64::try_from(spec.magic.len()).map_err(|_| Error::LengthOverflow { value: u64::MAX })?;
    magic_len
        .checked_add(FILE_HEADER_FIXED_LEN)
        .and_then(|len| len.checked_add(ext_len_field))
        .and_then(|len| len.checked_add(extension_len))
        .ok_or(Error::ResourceArithmeticOverflow {
            resource: "native file-header length",
        })
}

pub(crate) fn write_native_file_header<W: Write>(
    writer: &mut W,
    spec: FormatSpec,
    extensions: &[u8],
) -> Result<u64> {
    let extension_len =
        u64::try_from(extensions.len()).map_err(|_| Error::InvalidCompressionHeader)?;
    let marker = native_container_marker_for_extensions(spec, extension_len);
    visit_native_file_header_fields(spec, extension_len, |field| {
        let value = native_file_header_write_value(spec, field, marker, extensions)?;
        write_native_value(
            writer,
            native_file_header_field(spec, field, extension_len),
            &value,
        )
    })?;
    checked_native_file_header_len(spec, extension_len)
}

pub(crate) fn read_native_file_header<R: Read>(
    reader: &mut R,
    spec: FormatSpec,
) -> Result<DecodedFileHeader> {
    let magic = with_native_bytes(
        reader,
        native_file_header_field(spec, NativeFileHeaderField::Magic, 0),
        |actual| Ok(actual == spec.magic),
    )?;
    if magic != Some(true) {
        return Err(Error::InvalidMagic);
    }

    let (marker, legacy_positional) = with_native_bytes(
        reader,
        native_file_header_field(spec, NativeFileHeaderField::ContainerMarker, 0),
        native_marker_from_bytes,
    )?
    .ok_or(Error::UnsupportedContainer)?;
    if spec.spec_needs_record_footer() != (marker == *CONTAINER_MARKER_V3) {
        return Err(Error::UnsupportedContainer);
    }

    let version = read_native_value(
        reader,
        native_file_header_field(spec, NativeFileHeaderField::FormatVersion, 0),
    )?;
    let version = value_as_u16("format_version", &version)?;
    if version != spec.version {
        return Err(Error::FormatVersionMismatch {
            expected: spec.version,
            actual: version,
        });
    }

    let endian = read_native_value(
        reader,
        native_file_header_field(spec, NativeFileHeaderField::Endian, 0),
    )?;
    let endian = value_as_u8("endian", &endian)?;
    let endian = Endian::from_byte(endian).ok_or(Error::UnsupportedEndian(endian))?;
    if endian != spec.endian {
        return Err(Error::EndianMismatch {
            expected: spec.endian,
            actual: endian,
        });
    }

    let flags = read_native_value(
        reader,
        native_file_header_field(spec, NativeFileHeaderField::Flags, 0),
    )?;
    // Zero, or the anchor policy the file was written with: see
    // `crate::anchor::AnchorPolicy`. A file is read as its header says.
    let anchors = crate::anchor::AnchorPolicy::from_flags(value_as_u8("flags", &flags)?)?;

    let hash = read_native_value(
        reader,
        native_file_header_field(spec, NativeFileHeaderField::SchemaHash, 0),
    )?;
    let schema_hash = value_as_u64("schema_hash", &hash)?;

    let has_extension_len = marker == *CONTAINER_MARKER_V2 || marker == *CONTAINER_MARKER_V3;
    let extensions = if has_extension_len {
        let extension_len = read_native_value(
            reader,
            native_file_header_field(spec, NativeFileHeaderField::ExtensionLen, 0),
        )?;
        let extension_len = value_as_u32("extension_len", &extension_len)?;
        let extension_len = u64::from(extension_len);
        // The region is no longer required to be exactly what this spec would
        // write: a block whose magic this build does not know is skipped, and
        // that is only possible if a longer region can be read at all. What
        // the region *contains* is judged by the block walk in `file.rs`.
        if extension_len > spec.read_limits.effective_max_file_header_extension_len() {
            return Err(Error::InvalidCompressionHeader);
        }
        // No writer emits a length field for an empty region — it picks
        // `VARVE1` — and `checked_native_file_header_len` reconstructs the
        // field's presence from the length alone, so it would compute a header
        // four bytes short for this combination. Refuse it instead.
        if extension_len == 0 && !spec.spec_needs_record_footer() {
            return Err(Error::InvalidCompressionHeader);
        }
        match read_native_value(
            reader,
            native_file_header_field(spec, NativeFileHeaderField::Extensions, extension_len),
        )? {
            LayoutValue::Bytes(bytes) => bytes,
            _ => return Err(Error::InvalidCompressionHeader),
        }
    } else {
        Vec::new()
    };
    let extension_len =
        u64::try_from(extensions.len()).map_err(|_| Error::InvalidCompressionHeader)?;
    Ok(DecodedFileHeader {
        anchors,
        legacy_positional,
        schema_hash,
        extensions,
        has_extension_len,
        header_len: checked_native_file_header_len(spec, extension_len)?,
    })
}

pub(crate) fn native_record_header_plan_fields() -> Vec<LayoutPlanField> {
    native_fields_to_plan(RECORD_HEADER_FIELDS)
}

pub(crate) fn native_record_footer_plan_fields() -> Vec<LayoutPlanField> {
    native_fields_to_plan(RECORD_FOOTER_FIELDS)
}

pub(crate) const fn native_record_header_len() -> u64 {
    RECORD_HEADER_FIELDS_LEN
}

pub(crate) const fn native_record_footer_len() -> u64 {
    RECORD_FOOTER_FIELDS_LEN
}

/// Kept so `FormatSpec::validate` keeps its call site; the check itself now
/// lives in the `const _: ()` assertion beside the field tables, which the
/// compiler discharges once instead of this running per encode and per decode.
pub(crate) fn ensure_native_record_layout_contract() -> Result<()> {
    Ok(())
}

pub(crate) fn ensure_native_file_header_layout_contract(spec: FormatSpec) -> Result<()> {
    let plan_extension_len = native_file_header_plan_extension_len(spec);
    let mut visited_len = 0u64;
    visit_native_file_header_fields(spec, plan_extension_len, |field| {
        visited_len = visited_len
            .checked_add(
                native_file_header_field(spec, field, plan_extension_len)
                    .ty
                    .byte_len(),
            )
            .ok_or(Error::InvalidFormatSpec(
                "native file header layout length overflow",
            ))?;
        Ok(())
    })?;
    if visited_len != checked_native_file_header_len(spec, plan_extension_len)? {
        return Err(Error::InvalidFormatSpec(
            "native file header layout length mismatch",
        ));
    }
    Ok(())
}

pub(crate) fn write_native_record_header<W: Write>(
    writer: &mut W,
    header: RecordHeaderFields,
    record_offset: u64,
    footer_len: u64,
) -> Result<()> {
    let bytes = encode_native_record_header(header, record_offset, footer_len)?;
    writer.write_all(&bytes)?;
    Ok(())
}

pub(crate) fn encode_native_record_header(
    header: RecordHeaderFields,
    record_offset: u64,
    footer_len: u64,
) -> Result<[u8; crate::width::small(crate::file::RECORD_HEADER_LEN)]> {
    let anchors = NativeRecordAnchors::new(record_offset, header.payload_len, footer_len)?;
    let mut bytes = [0; crate::width::small(crate::file::RECORD_HEADER_LEN)];
    let mut cursor = &mut bytes[..];
    for def in RECORD_HEADER_FIELDS {
        let value = native_header_value(*def, header, anchors)?;
        write_native_value(&mut cursor, def.field, &value)?;
    }
    Ok(bytes)
}

// The wire table remains the source of truth. Resolve each scalar's position
// and type at compile time instead of building LayoutValue and dispatching on
// its role for every frame. A missing/duplicate role or changed field type is
// a build error, never an unchecked assumption about input bytes.
const fn record_field_offset<const N: usize>(
    fields: &[NativeRecordFieldDef],
    role: NativeRecordField,
) -> usize {
    let mut at = 0;
    let mut found = None;
    let mut i = 0;
    while i < fields.len() {
        let def = fields[i];
        if def.role as u8 == role as u8 {
            assert!(found.is_none(), "duplicate native record role");
            assert!(
                matches!(
                    (N, def.field.ty),
                    (2, NativeFieldType::U16)
                        | (4, NativeFieldType::U32)
                        | (8, NativeFieldType::U64)
                ),
                "native scalar type changed"
            );
            found = Some(at);
        }
        at += crate::width::small(def.field.ty.byte_len());
        i += 1;
    }
    match found {
        Some(at) => at,
        None => panic!("missing native record role"),
    }
}

#[inline]
fn record_scalar<const N: usize, const AT: usize>(bytes: &[u8]) -> [u8; N] {
    bytes[AT..AT + N].try_into().unwrap()
}

pub(crate) fn read_native_record_header<R: Read>(
    reader: &mut R,
    _offset: u64,
) -> Result<DecodedRecordHeader> {
    let mut bytes = [0; crate::width::small(crate::file::RECORD_HEADER_LEN)];
    reader.read_exact(&mut bytes)?;
    Ok(DecodedRecordHeader {
        fields: RecordHeaderFields {
            block_id: u32::from_le_bytes(record_scalar::<
                4,
                { record_field_offset::<4>(RECORD_HEADER_FIELDS, NativeRecordField::BlockId) },
            >(&bytes)),
            block_version: u16::from_le_bytes(record_scalar::<
                2,
                { record_field_offset::<2>(RECORD_HEADER_FIELDS, NativeRecordField::BlockVersion) },
            >(&bytes)),
            flags: u16::from_le_bytes(record_scalar::<
                2,
                { record_field_offset::<2>(RECORD_HEADER_FIELDS, NativeRecordField::RecordFlags) },
            >(&bytes)),
            sequence: u64::from_le_bytes(record_scalar::<
                8,
                { record_field_offset::<8>(RECORD_HEADER_FIELDS, NativeRecordField::Sequence) },
            >(&bytes)),
            payload_len: u64::from_le_bytes(record_scalar::<
                8,
                { record_field_offset::<8>(RECORD_HEADER_FIELDS, NativeRecordField::PayloadLen) },
            >(&bytes)),
            checksum: u32::from_le_bytes(record_scalar::<
                4,
                { record_field_offset::<4>(RECORD_HEADER_FIELDS, NativeRecordField::Checksum) },
            >(&bytes)),
            uncompressed_len_hint: u32::from_le_bytes(record_scalar::<
                4,
                {
                    record_field_offset::<4>(
                        RECORD_HEADER_FIELDS,
                        NativeRecordField::UncompressedLenHint,
                    )
                },
            >(&bytes)),
        },
        lead_in_len: native_record_header_len(),
    })
}

#[cfg(test)]
fn read_native_record_header_reference<R: Read>(
    reader: &mut R,
    _offset: u64,
) -> Result<DecodedRecordHeader> {
    let mut bytes = [0; crate::file::RECORD_HEADER_LEN as usize];
    reader.read_exact(&mut bytes)?;
    let mut cursor = bytes.as_slice();

    let mut block_id = None;
    let mut block_version = None;
    let mut flags = None;
    let mut sequence = None;
    let mut payload_len = None;
    let mut checksum = None;
    let mut uncompressed_len_hint = None;

    for def in RECORD_HEADER_FIELDS {
        let name = def.field.name;
        let value = read_native_value(&mut cursor, def.field)?;
        match def.role {
            NativeRecordField::BlockId => block_id = Some(value_as_u32(name, &value)?),
            NativeRecordField::BlockVersion => block_version = Some(value_as_u16(name, &value)?),
            NativeRecordField::RecordFlags => flags = Some(value_as_u16(name, &value)?),
            NativeRecordField::Sequence => sequence = Some(value_as_u64(name, &value)?),
            NativeRecordField::PayloadLen => payload_len = Some(value_as_u64(name, &value)?),
            NativeRecordField::Checksum => checksum = Some(value_as_u32(name, &value)?),
            NativeRecordField::UncompressedLenHint => {
                uncompressed_len_hint = Some(value_as_u32(name, &value)?);
            }
            NativeRecordField::FooterMagic
            | NativeRecordField::FooterVersion
            | NativeRecordField::FooterFlags
            | NativeRecordField::PrevSameBlockOffset
            | NativeRecordField::PrevSameKeyOffset
            | NativeRecordField::FooterCrc32
            | NativeRecordField::FooterReserved => {
                return Err(Error::InvalidFormatSpec(
                    "footer role in the native record header table",
                ));
            }
        }
    }
    if !cursor.is_empty() {
        return Err(Error::InvalidFormatSpec(
            "native record header fields did not consume the header",
        ));
    }

    // Keep the canonical field-table decoder, but construct missing-field
    // errors only when a field is absent. Error carries drop glue.
    let Some(block_id) = block_id else {
        return Err(Error::LayoutFieldMissing("block_id"));
    };
    let Some(block_version) = block_version else {
        return Err(Error::LayoutFieldMissing("block_version"));
    };
    let Some(flags) = flags else {
        return Err(Error::LayoutFieldMissing("flags"));
    };
    let Some(sequence) = sequence else {
        return Err(Error::LayoutFieldMissing("sequence"));
    };
    let Some(payload_len) = payload_len else {
        return Err(Error::LayoutFieldMissing("payload_len"));
    };
    let Some(checksum) = checksum else {
        return Err(Error::LayoutFieldMissing("checksum"));
    };
    let Some(uncompressed_len_hint) = uncompressed_len_hint else {
        return Err(Error::LayoutFieldMissing("uncompressed_len_hint"));
    };

    Ok(DecodedRecordHeader {
        fields: RecordHeaderFields {
            block_id,
            block_version,
            flags,
            sequence,
            payload_len,
            checksum,
            uncompressed_len_hint,
        },
        lead_in_len: native_record_header_len(),
    })
}

/// Encodes the record footer into a stack array, as the identical-size header
/// beside it already does.
///
/// The footer is exactly `RECORD_FOOTER_LEN` bytes — the `const _: ()` above
/// makes the compiler prove `RECORD_FOOTER_FIELDS_LEN` equals it — so the `Vec`
/// this used to build was a heap allocation of a statically known 32 bytes,
/// taken and dropped once per appended record. Continuous high-rate streaming
/// append is the primary workload and is specified to make no per-record
/// allocation; this was one.
///
/// The cursor must land exactly at the end. The `Vec` form got that check for
/// free — its length *was* what the fields wrote, and `encode_record_footer`
/// compared it — so a fixed array has to state it, or a field table that stopped
/// short would silently emit trailing zeros as a valid-looking footer.
pub(crate) fn encode_native_record_footer(
    footer: RecordFooterFields,
) -> Result<[u8; crate::width::small(crate::file::RECORD_FOOTER_LEN)]> {
    let mut bytes = [0; crate::width::small(crate::file::RECORD_FOOTER_LEN)];
    let mut cursor = &mut bytes[..];
    for def in RECORD_FOOTER_FIELDS {
        // The magic is a `&'static [u8]` in the field table and four bytes wide.
        // Routing it through `LayoutValue::Bytes(Vec<u8>)` allocated a heap
        // buffer for that constant on every appended record; writing it here
        // emits the identical bytes and touches no allocator.
        if let NativeRecordField::FooterMagic = def.role {
            write_literal_bytes_field(&mut cursor, def.field)?;
            continue;
        }
        let value = native_footer_value(*def, footer)?;
        write_native_value(&mut cursor, def.field, &value)?;
    }
    if !cursor.is_empty() {
        return Err(Error::InvalidFormatSpec(
            "native record footer fields did not fill the footer",
        ));
    }
    Ok(bytes)
}

const fn footer_literal(role: NativeRecordField) -> u64 {
    let mut i = 0;
    while i < RECORD_FOOTER_FIELDS.len() {
        let def = RECORD_FOOTER_FIELDS[i];
        if def.role as u8 == role as u8 {
            return match def.field.source {
                NativeFieldSource::LiteralU64(value) => value,
                _ => panic!("native footer literal changed"),
            };
        }
        i += 1;
    }
    panic!("missing native footer literal")
}

const FOOTER_MAGIC_FIELD: (usize, &[u8]) = {
    let mut at = 0;
    let mut i = 0;
    let mut found = None;
    while i < RECORD_FOOTER_FIELDS.len() {
        let def = RECORD_FOOTER_FIELDS[i];
        if matches!(def.role, NativeRecordField::FooterMagic) {
            assert!(found.is_none(), "duplicate footer magic");
            match (def.field.ty, def.field.source) {
                (NativeFieldType::Bytes { len }, NativeFieldSource::LiteralBytes(bytes)) => {
                    assert!(crate::width::small(len) == bytes.len());
                    found = Some((at, bytes));
                }
                _ => panic!("native footer magic changed"),
            }
        }
        at += crate::width::small(def.field.ty.byte_len());
        i += 1;
    }
    match found {
        Some(field) => field,
        None => panic!("missing footer magic"),
    }
};

#[inline]
pub(crate) fn decode_native_record_footer(
    bytes: &[u8],
    footer_offset: u64,
    record_offset: u64,
) -> Result<RecordFooterFields> {
    let invalid = || Error::InvalidRecordFooter {
        offset: footer_offset,
    };
    if bytes.len() != crate::width::index(native_record_footer_len())? {
        return Err(invalid());
    }
    let (magic_at, magic) = FOOTER_MAGIC_FIELD;
    if &bytes[magic_at..magic_at + magic.len()] != magic
        || u64::from(u16::from_le_bytes(record_scalar::<
            2,
            { record_field_offset::<2>(RECORD_FOOTER_FIELDS, NativeRecordField::FooterVersion) },
        >(bytes)))
            != const { footer_literal(NativeRecordField::FooterVersion) }
        || u64::from(u32::from_le_bytes(record_scalar::<
            4,
            { record_field_offset::<4>(RECORD_FOOTER_FIELDS, NativeRecordField::FooterCrc32) },
        >(bytes)))
            != const { footer_literal(NativeRecordField::FooterCrc32) }
    {
        return Err(invalid());
    }
    let flags = u16::from_le_bytes(record_scalar::<
        2,
        { record_field_offset::<2>(RECORD_FOOTER_FIELDS, NativeRecordField::FooterFlags) },
    >(bytes));
    if flags & !crate::file::RECORD_FOOTER_KNOWN_FLAGS != 0 {
        return Err(invalid());
    }
    let prev_same_block_offset = validate_footer_offset(
        flags,
        crate::file::RECORD_FOOTER_FLAG_PREV_SAME_BLOCK,
        u64::from_le_bytes(record_scalar::<
            8,
            {
                record_field_offset::<8>(
                    RECORD_FOOTER_FIELDS,
                    NativeRecordField::PrevSameBlockOffset,
                )
            },
        >(bytes)),
        record_offset,
        footer_offset,
    )?;
    let prev_same_key_offset = validate_footer_offset(
        flags,
        crate::file::RECORD_FOOTER_FLAG_PREV_SAME_KEY,
        u64::from_le_bytes(record_scalar::<
            8,
            {
                record_field_offset::<8>(RECORD_FOOTER_FIELDS, NativeRecordField::PrevSameKeyOffset)
            },
        >(bytes)),
        record_offset,
        footer_offset,
    )?;
    Ok(RecordFooterFields {
        prev_same_block_offset,
        prev_same_key_offset,
        // The caller applies the format's liveness policy, as before.
        mutable_flags: u32::from_le_bytes(record_scalar::<
            4,
            { record_field_offset::<4>(RECORD_FOOTER_FIELDS, NativeRecordField::FooterReserved) },
        >(bytes)),
    })
}

#[cfg(test)]
fn decode_native_record_footer_reference(
    bytes: &[u8],
    footer_offset: u64,
    record_offset: u64,
) -> Result<RecordFooterFields> {
    let footer_len =
        usize::try_from(native_record_footer_len()).map_err(|_| Error::InvalidRecordFooter {
            offset: footer_offset,
        })?;
    if bytes.len() != footer_len {
        return Err(Error::InvalidRecordFooter {
            offset: footer_offset,
        });
    }

    let mut cursor = bytes;
    let mut flags = None;
    let mut prev_same_block_offset = None;
    let mut prev_same_key_offset = None;
    let mut mutable_flags = 0u32;

    for def in RECORD_FOOTER_FIELDS {
        let invalid = || Error::InvalidRecordFooter {
            offset: footer_offset,
        };
        // Compared against the cursor in place. The generic reader allocates a
        // `Vec` the size of the field to hold bytes it only ever compares, and
        // the footer is decoded once per record on every scan.
        if let NativeRecordField::FooterMagic = def.role {
            let expected = literal_bytes_of(def.field).ok_or_else(invalid)?;
            let (actual, rest) = cursor
                .split_at_checked(expected.len())
                .ok_or_else(invalid)?;
            if actual != expected {
                return Err(invalid());
            }
            cursor = rest;
            continue;
        }
        let name = def.field.name;
        let value =
            read_native_value(&mut cursor, def.field).map_err(|_| Error::InvalidRecordFooter {
                offset: footer_offset,
            })?;
        match def.role {
            NativeRecordField::FooterMagic => return Err(invalid()),
            NativeRecordField::FooterVersion | NativeRecordField::FooterCrc32 => {
                let NativeFieldSource::LiteralU64(expected) = def.field.source else {
                    return Err(invalid());
                };
                if value_as_u64(name, &value).ok() != Some(expected) {
                    return Err(invalid());
                }
            }
            // Handed back rather than checked here. Whether a non-zero value is
            // legitimate depends on the spec's `LivenessPolicy`, which this
            // decoder does not carry; `decode_record_footer` refuses it under
            // `LivenessPolicy::None`, so the strictness this field has always
            // had is unchanged for a format that did not opt in.
            NativeRecordField::FooterReserved => {
                mutable_flags = u32::try_from(value_as_u64(name, &value).map_err(|_| invalid())?)
                    .map_err(|_| invalid())?;
            }
            NativeRecordField::FooterFlags => {
                flags = Some(value_as_u16(name, &value).map_err(|_| invalid())?);
            }
            NativeRecordField::PrevSameBlockOffset => {
                prev_same_block_offset = Some(value_as_u64(name, &value).map_err(|_| invalid())?);
            }
            NativeRecordField::PrevSameKeyOffset => {
                prev_same_key_offset = Some(value_as_u64(name, &value).map_err(|_| invalid())?);
            }
            NativeRecordField::BlockId
            | NativeRecordField::BlockVersion
            | NativeRecordField::RecordFlags
            | NativeRecordField::Sequence
            | NativeRecordField::PayloadLen
            | NativeRecordField::Checksum
            | NativeRecordField::UncompressedLenHint => {
                return Err(invalid());
            }
        }
    }
    if !cursor.is_empty() {
        return Err(Error::InvalidRecordFooter {
            offset: footer_offset,
        });
    }

    let Some(flags) = flags else {
        return Err(Error::InvalidRecordFooter {
            offset: footer_offset,
        });
    };
    if flags & !crate::file::RECORD_FOOTER_KNOWN_FLAGS != 0 {
        return Err(Error::InvalidRecordFooter {
            offset: footer_offset,
        });
    }
    let prev_same_block_offset = validate_footer_offset(
        flags,
        crate::file::RECORD_FOOTER_FLAG_PREV_SAME_BLOCK,
        prev_same_block_offset.unwrap_or(0),
        record_offset,
        footer_offset,
    )?;
    let prev_same_key_offset = validate_footer_offset(
        flags,
        crate::file::RECORD_FOOTER_FLAG_PREV_SAME_KEY,
        prev_same_key_offset.unwrap_or(0),
        record_offset,
        footer_offset,
    )?;
    Ok(RecordFooterFields {
        prev_same_block_offset,
        prev_same_key_offset,
        mutable_flags,
    })
}

#[cfg(test)]
mod tests;

#[cfg(kani)]
#[path = "verification/generated_file.rs"]
mod generated_file_proofs;

include!("native_layout/anchors.rs");
include!("native_layout/header_fields.rs");

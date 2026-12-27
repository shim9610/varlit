use crate::TryClone;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::mem::size_of;
use std::path::{Path, PathBuf};

use crate::{
    Endian, Error, FileHeaderDescriptor, FormatSpec, LayoutAnchor, LayoutFieldDescriptor,
    LayoutFieldSource, LayoutFieldType, LayoutFinalize, LayoutPartKind, LayoutPlan, LayoutPreset,
    ReadLimits, ResourceLimits, Result, SegmentDescriptor, SegmentRepeat,
    format::ReadLimitKey,
    snapshot::{SnapshotCursor, SnapshotFile},
    writer_permit::{GuardedWriter, MutationPermit, PoisonFlag},
};

/// Names this writer in [`Error::WriterPoisoned`].
const LAYOUT_WRITER_POISON_CONTEXT: &str = "layout";

/// The value of a layout field: bytes or an integer.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum LayoutValue {
    Bytes(Vec<u8>),
    U8(u8),
    U16(u16),
    U32(u32),
    U64(u64),
    I64(i64),
}

impl LayoutValue {
    /// Returns a copy of a `Bytes` value.
    ///
    /// Fails with [`Error::LayoutFieldTypeMismatch`] naming `field` for any other variant, and
    /// when the copy cannot be allocated.
    pub fn to_bytes(&self, field: &'static str) -> Result<Vec<u8>> {
        match self {
            Self::Bytes(bytes) => bytes.try_clone(),
            _ => Err(Error::LayoutFieldTypeMismatch(field)),
        }
    }

    /// Returns an integer value as a `u8`.
    ///
    /// Fails with [`Error::LayoutFieldTypeMismatch`] naming `field` when the value is `Bytes` or
    /// does not fit.
    pub fn to_u8(&self, field: &'static str) -> Result<u8> {
        match self {
            Self::U8(value) => Ok(*value),
            Self::U16(value) => {
                u8::try_from(*value).map_err(|_| Error::LayoutFieldTypeMismatch(field))
            }
            Self::U32(value) => {
                u8::try_from(*value).map_err(|_| Error::LayoutFieldTypeMismatch(field))
            }
            Self::U64(value) => {
                u8::try_from(*value).map_err(|_| Error::LayoutFieldTypeMismatch(field))
            }
            Self::I64(value) => {
                u8::try_from(*value).map_err(|_| Error::LayoutFieldTypeMismatch(field))
            }
            Self::Bytes(_) => Err(Error::LayoutFieldTypeMismatch(field)),
        }
    }

    /// Returns an integer value as a `u16`; fails as [`Self::to_u8`] does.
    pub fn to_u16(&self, field: &'static str) -> Result<u16> {
        match self {
            Self::U8(value) => Ok(u16::from(*value)),
            Self::U16(value) => Ok(*value),
            Self::U32(value) => {
                u16::try_from(*value).map_err(|_| Error::LayoutFieldTypeMismatch(field))
            }
            Self::U64(value) => {
                u16::try_from(*value).map_err(|_| Error::LayoutFieldTypeMismatch(field))
            }
            Self::I64(value) => {
                u16::try_from(*value).map_err(|_| Error::LayoutFieldTypeMismatch(field))
            }
            Self::Bytes(_) => Err(Error::LayoutFieldTypeMismatch(field)),
        }
    }

    /// Returns an integer value as a `u32`; fails as [`Self::to_u8`] does.
    pub fn to_u32(&self, field: &'static str) -> Result<u32> {
        match self {
            Self::U8(value) => Ok(u32::from(*value)),
            Self::U16(value) => Ok(u32::from(*value)),
            Self::U32(value) => Ok(*value),
            Self::U64(value) => {
                u32::try_from(*value).map_err(|_| Error::LayoutFieldTypeMismatch(field))
            }
            Self::I64(value) => {
                u32::try_from(*value).map_err(|_| Error::LayoutFieldTypeMismatch(field))
            }
            Self::Bytes(_) => Err(Error::LayoutFieldTypeMismatch(field)),
        }
    }

    /// Returns an integer value as a `u64`; fails as [`Self::to_u8`] does.
    pub fn to_u64(&self, field: &'static str) -> Result<u64> {
        match self {
            Self::U8(value) => Ok(u64::from(*value)),
            Self::U16(value) => Ok(u64::from(*value)),
            Self::U32(value) => Ok(u64::from(*value)),
            Self::U64(value) => Ok(*value),
            Self::I64(value) => {
                u64::try_from(*value).map_err(|_| Error::LayoutFieldTypeMismatch(field))
            }
            Self::Bytes(_) => Err(Error::LayoutFieldTypeMismatch(field)),
        }
    }

    /// Returns an integer value as an `i64`; fails as [`Self::to_u8`] does.
    pub fn to_i64(&self, field: &'static str) -> Result<i64> {
        match self {
            Self::U8(value) => Ok(i64::from(*value)),
            Self::U16(value) => Ok(i64::from(*value)),
            Self::U32(value) => Ok(i64::from(*value)),
            Self::U64(value) => {
                i64::try_from(*value).map_err(|_| Error::LayoutFieldTypeMismatch(field))
            }
            Self::I64(value) => Ok(*value),
            Self::Bytes(_) => Err(Error::LayoutFieldTypeMismatch(field)),
        }
    }
}

/// The name of a layout field with its value: supplied by the caller when writing, returned when
/// reading.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct LayoutFieldValue {
    pub name: &'static str,
    pub value: LayoutValue,
}

impl LayoutFieldValue {
    /// Builds the value from every field, in declaration order. The type is
    /// `#[non_exhaustive]`, so this is how code outside the crate creates one.
    pub const fn new(name: &'static str, value: LayoutValue) -> Self {
        Self { name, value }
    }
}

/// One segment to write with [`LayoutWriter::write_segment`]: the name of its kind, the
/// caller-supplied lead-in and footer field values, and the metadata and raw bytes.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct SegmentWrite<'a> {
    pub name: &'static str,
    pub fields: &'a [LayoutFieldValue],
    pub footer_fields: &'a [LayoutFieldValue],
    pub metadata: &'a [u8],
    pub raw: &'a [u8],
}

impl<'a> SegmentWrite<'a> {
    /// Builds the value from every field, in declaration order. The type is
    /// `#[non_exhaustive]`, so this is how code outside the crate creates one.
    pub const fn new(
        name: &'static str,
        fields: &'a [LayoutFieldValue],
        footer_fields: &'a [LayoutFieldValue],
        metadata: &'a [u8],
        raw: &'a [u8],
    ) -> Self {
        Self {
            name,
            fields,
            footer_fields,
            metadata,
            raw,
        }
    }
}

/// As [`SegmentWrite`], with the metadata and the raw bytes produced by callbacks that write them
/// into the file. For [`LayoutWriter::write_segment_streamed`].
#[derive(Clone, Copy)]
#[non_exhaustive]
pub struct SegmentWriteStream<'a, M, R> {
    pub name: &'static str,
    pub fields: &'a [LayoutFieldValue],
    pub footer_fields: &'a [LayoutFieldValue],
    pub write_metadata: M,
    pub write_raw: R,
}

impl<'a, M, R> SegmentWriteStream<'a, M, R> {
    /// Builds the value from every field, in declaration order. The type is
    /// `#[non_exhaustive]`, so this is how code outside the crate creates one.
    pub const fn new(
        name: &'static str,
        fields: &'a [LayoutFieldValue],
        footer_fields: &'a [LayoutFieldValue],
        write_metadata: M,
        write_raw: R,
    ) -> Self {
        Self {
            name,
            fields,
            footer_fields,
            write_metadata,
            write_raw,
        }
    }
}

/// One segment found in, or written to, a custom-layout file: its kind, its field values, and the
/// file offsets and lengths of its lead-in, metadata, raw region and footer.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct LayoutSegmentInfo {
    pub name: &'static str,
    pub fields: Vec<LayoutFieldValue>,
    pub footer_fields: Vec<LayoutFieldValue>,
    pub segment_start: u64,
    pub lead_in_len: u64,
    pub metadata_offset: u64,
    pub metadata_len: u64,
    pub raw_offset: u64,
    pub raw_len: u64,
    pub footer_offset: u64,
    pub footer_len: u64,
    pub segment_end: u64,
}

/// What [`FormatSpec::inspect_layout_file`] read: the layout plan, the file header and every
/// segment.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct LayoutFileInfo {
    pub plan: LayoutPlan,
    pub file_header_len: u64,
    pub file_header_fields: Vec<LayoutFieldValue>,
    pub segments: Vec<LayoutSegmentInfo>,
}

/// As [`LayoutFileInfo`], for a file that may be incomplete: `tail` says where and why the scan
/// stopped before the end of the file, and is `None` for a complete file.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct LayoutScanReport {
    pub plan: LayoutPlan,
    pub file_header_len: u64,
    pub file_header_fields: Vec<LayoutFieldValue>,
    pub segments: Vec<LayoutSegmentInfo>,
    pub tail: Option<LayoutTailInfo>,
}

impl LayoutScanReport {
    /// Returns `true` when the scan ended without an incomplete tail.
    pub fn is_complete(&self) -> bool {
        self.tail.is_none()
    }
}

/// Where a layout scan stopped before the end of the file, the length of the file and the reason.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct LayoutTailInfo {
    pub offset: u64,
    pub file_len: u64,
    pub kind: LayoutTailKind,
}

impl LayoutTailInfo {
    /// Builds the value from every field, in declaration order. The type is
    /// `#[non_exhaustive]`, so this is how code outside the crate creates one.
    pub const fn new(offset: u64, file_len: u64, kind: LayoutTailKind) -> Self {
        Self {
            offset,
            file_len,
            kind,
        }
    }
}

/// Why a layout scan stopped before the end of the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum LayoutTailKind {
    TruncatedHeader,
    TruncatedLeadIn,
    InvalidSegmentBounds,
    LiteralMismatch,
    AmbiguousSegment,
    NoMatchingSegment,
    RepeatedOnceSegment,
}

impl LayoutSegmentInfo {
    /// A segment named `name` with no fields and every offset and length zero.
    /// The type is `#[non_exhaustive]`, so code outside the crate starts from
    /// this and sets the public fields.
    pub const fn new(name: &'static str) -> Self {
        Self {
            name,
            fields: Vec::new(),
            footer_fields: Vec::new(),
            segment_start: 0,
            lead_in_len: 0,
            metadata_offset: 0,
            metadata_len: 0,
            raw_offset: 0,
            raw_len: 0,
            footer_offset: 0,
            footer_len: 0,
            segment_end: 0,
        }
    }

    /// Returns the value of the header field `name`, or `None` when there is none.
    pub fn field(&self, name: &str) -> Option<&LayoutValue> {
        self.fields
            .iter()
            .find(|field| field.name == name)
            .map(|field| &field.value)
    }

    /// Returns the value of the footer field `name`, or `None` when there is none.
    pub fn footer_field(&self, name: &str) -> Option<&LayoutValue> {
        self.footer_fields
            .iter()
            .find(|field| field.name == name)
            .map(|field| &field.value)
    }
}

/// Writes a custom-layout file one segment at a time and holds its writer lock. The format must
/// declare `preset: none` or `preset: custom`.
#[derive(Debug)]
pub struct LayoutWriter {
    spec: FormatSpec,
    path: PathBuf,
    file: File,
    segment_counts: Vec<SegmentCount>,
    index_bytes: u64,
    /// What was written since the last barrier.
    unsynced: crate::durability::Unsynced,
    poison: PoisonFlag,
    _lock: crate::file::WriterLock,
}

/// Where one segment starts, and which declared kind it is.
///
/// Sixteen bytes, against a `LayoutSegmentInfo` that carries two
/// `Vec<LayoutFieldValue>` and eight offsets — several heap allocations per
/// segment, retained for the life of the reader. Everything the info holds is
/// derived from the segment's own lead-in and footer at this offset, so keeping
/// it in memory is keeping a second copy of the file. This is the same change
/// the record index went through, and for a varlit-native spec these segments
/// *are* records.
#[derive(Clone, Copy, Debug)]
struct SegmentSlot {
    segment_start: u64,
    dispatch_index: u32,
}

impl SegmentSlot {
    fn encode(self) -> [u8; 12] {
        let mut row = [0; 12];
        row[..8].copy_from_slice(&self.segment_start.to_le_bytes());
        row[8..].copy_from_slice(&self.dispatch_index.to_le_bytes());
        row
    }
    fn decode(row: [u8; 12]) -> Self {
        Self {
            segment_start: u64::from_le_bytes(row[..8].try_into().unwrap()),
            dispatch_index: u32::from_le_bytes(row[8..].try_into().unwrap()),
        }
    }
}

/// Reads a custom-layout file: its header fields and, by index, each segment's fields, metadata and
/// raw bytes. The segments are located when the reader is opened.
#[derive(Debug)]
pub struct LayoutReader {
    spec: FormatSpec,
    path: PathBuf,
    snapshot: SnapshotFile,
    file_header_len: u64,
    file_header_fields: Vec<LayoutFieldValue>,
    slots: crate::spill_rows::SpillRows<12>,
}

#[derive(Clone, Copy, Debug)]
struct Patch {
    offset: u64,
    field: LayoutFieldDescriptor,
}

#[derive(Clone, Copy, Debug)]
struct Anchors {
    segment_start: u64,
    after_lead_in: u64,
    metadata_start: u64,
    raw_region_start: u64,
    segment_end: u64,
    footer_start: u64,
    footer_end: u64,
}

#[derive(Clone, Debug)]
struct SegmentDispatch {
    descriptor: SegmentDescriptor,
    key: Option<Vec<u8>>,
    lead_in_len: u64,
}

#[derive(Clone, Debug)]
struct SegmentCount {
    name: &'static str,
    count: u64,
}

struct LayoutFileHeaderRead {
    len: u64,
    fields: Vec<LayoutFieldValue>,
    index_bytes: u64,
}

#[derive(Debug)]
struct LayoutSegmentReadError {
    error: Error,
    recoverable_tail: bool,
}

impl LayoutSegmentReadError {
    fn recoverable(error: Error) -> Self {
        Self {
            error,
            recoverable_tail: true,
        }
    }
}

impl From<Error> for LayoutSegmentReadError {
    fn from(error: Error) -> Self {
        Self {
            error,
            recoverable_tail: false,
        }
    }
}

struct CountingWriter<'a, W: Write> {
    inner: &'a mut W,
    bytes_written: u64,
    start_offset: u64,
    max_region_len: Option<u64>,
    max_scan_len: Option<u64>,
    max_file_len: Option<u64>,
    failure: Option<CountingWriteFailure>,
}

impl<'a, W: Write> CountingWriter<'a, W> {
    fn new(
        inner: &'a mut W,
        start_offset: u64,
        max_region_len: Option<u64>,
        max_scan_len: Option<u64>,
        max_file_len: Option<u64>,
    ) -> Self {
        Self {
            inner,
            bytes_written: 0,
            start_offset,
            max_region_len,
            max_scan_len,
            max_file_len,
            failure: None,
        }
    }

    fn bytes_written(&self) -> u64 {
        self.bytes_written
    }

    fn take_failure(&mut self) -> Option<Error> {
        self.failure.take().map(CountingWriteFailure::into_error)
    }

    fn reject(&mut self, failure: CountingWriteFailure) -> io::Result<usize> {
        self.failure = Some(failure);
        Err(io::Error::other("layout stream exceeded configured bounds"))
    }
}

#[derive(Clone, Copy, Debug)]
enum CountingWriteFailure {
    LimitExceeded {
        resource: &'static str,
        actual: u64,
        limit: u64,
    },
    ArithmeticOverflow {
        resource: &'static str,
    },
}

impl CountingWriteFailure {
    fn into_error(self) -> Error {
        match self {
            Self::LimitExceeded {
                resource,
                actual,
                limit,
            } => Error::LimitExceeded {
                resource,
                actual,
                limit,
            },
            Self::ArithmeticOverflow { resource } => Error::ResourceArithmeticOverflow { resource },
        }
    }
}

impl<W: Write> Write for CountingWriter<'_, W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let requested = match u64::try_from(buf.len()) {
            Ok(requested) => requested,
            Err(_) => {
                return self.reject(CountingWriteFailure::ArithmeticOverflow {
                    resource: "layout stream length",
                });
            }
        };
        let prospective_region_len = match self.bytes_written.checked_add(requested) {
            Some(len) => len,
            None => {
                return self.reject(CountingWriteFailure::ArithmeticOverflow {
                    resource: "layout region length",
                });
            }
        };
        if let Some(limit) = self.max_region_len
            && prospective_region_len > limit
        {
            return self.reject(CountingWriteFailure::LimitExceeded {
                resource: "record payload length",
                actual: prospective_region_len,
                limit,
            });
        }
        let prospective_file_len = match self.start_offset.checked_add(prospective_region_len) {
            Some(len) => len,
            None => {
                return self.reject(CountingWriteFailure::ArithmeticOverflow {
                    resource: "layout file growth",
                });
            }
        };
        // A declared `max_file_len` refuses the write that would pass it,
        // before the bytes go down.
        if let Some(limit) = self.max_file_len
            && prospective_file_len > limit
        {
            return self.reject(CountingWriteFailure::LimitExceeded {
                resource: "file length",
                actual: prospective_file_len,
                limit,
            });
        }
        if let Some(limit) = self.max_scan_len
            && prospective_file_len > limit
        {
            return self.reject(CountingWriteFailure::LimitExceeded {
                resource: "scan bytes",
                actual: prospective_file_len,
                limit,
            });
        }
        let written = self.inner.write(buf)?;
        self.bytes_written = self
            .bytes_written
            .checked_add(written as u64)
            .ok_or_else(|| io::Error::other("layout stream write length overflow"))?;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl TryClone for LayoutValue {
    fn try_clone(&self) -> Result<Self> {
        Ok(match self {
            Self::Bytes(value) => Self::Bytes(value.try_clone()?),
            Self::U8(v) => Self::U8(*v),
            Self::U16(v) => Self::U16(*v),
            Self::U32(v) => Self::U32(*v),
            Self::U64(v) => Self::U64(*v),
            Self::I64(v) => Self::I64(*v),
        })
    }
}

include!("layout/entry_points.rs");
include!("layout/writer.rs");
include!("layout/reader.rs");
include!("layout/fields.rs");
include!("layout/scan.rs");
include!("layout/values.rs");

#[cfg(test)]
mod dispatch_tests;

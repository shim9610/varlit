//! Typed references between storage kinds of one file
//! (`docs/design/typed-references.md`).
//!
//! A reference is a field value that names data elsewhere in the same file:
//! a log record, a span of log records, a key in keyed storage, or a region
//! of a matrix block. It carries its target's block type, and the handle that
//! resolves it checks the target before reading it, so a stale or wrong
//! reference is refused instead of read as whatever is there.

use core::fmt;
use core::hash::{Hash, Hasher};
use core::marker::PhantomData;

use crate::codec::reference_schema_id;
use crate::{
    AppendInfo, Decoder, Encoder, Error, MatrixRegion, Result, VarlitBlock, VarlitDecode,
    VarlitEmpty, VarlitEncode, VarlitKeyedBlock, VarlitMatrixBlock, WireType,
};

/// The offset a null [`RecordRef`] holds. No record starts there: a record
/// header does not fit before the end of the `u64` range.
const NULL_OFFSET: u64 = u64::MAX;

/// One log record of block `T`: its record offset and its sequence.
///
/// Made from the [`AppendInfo`] that `push_info` returns
/// ([`Self::from_append`]) and resolved with `read_record_ref`. The sequence
/// tells the record apart from another record of `T` that a rewrite of an
/// append-log file puts at the same offset.
pub struct RecordRef<T: VarlitBlock> {
    offset: u64,
    sequence: u64,
    block: PhantomData<fn() -> T>,
}

impl<T: VarlitBlock> RecordRef<T> {
    /// The reference to the record `info` describes. `info` must come from
    /// pushing a `T`; a reference made from another block's record is refused
    /// when it is resolved.
    pub const fn from_append(info: &AppendInfo) -> Self {
        Self::from_parts(info.record_offset, info.sequence)
    }

    /// The reference to the record at `offset` with `sequence`, as
    /// [`crate::RecordIndexEntry::record_offset`] and
    /// [`crate::RecordIndexEntry::sequence`] give them.
    pub const fn from_parts(offset: u64, sequence: u64) -> Self {
        Self {
            offset,
            sequence,
            block: PhantomData,
        }
    }

    /// The null reference, which resolves to [`Error::DanglingReference`].
    pub const fn null() -> Self {
        Self::from_parts(NULL_OFFSET, 0)
    }

    /// Whether this is the reference [`RecordRef::null`] makes: it names no
    /// record.
    pub const fn is_null(&self) -> bool {
        self.offset == NULL_OFFSET
    }

    /// The record offset the `*_at` reads take.
    pub const fn offset(&self) -> u64 {
        self.offset
    }

    /// Returns the sequence of the record.
    pub const fn sequence(&self) -> u64 {
        self.sequence
    }
}

impl<T: VarlitBlock> Clone for RecordRef<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T: VarlitBlock> Copy for RecordRef<T> {}

impl<T: VarlitBlock> PartialEq for RecordRef<T> {
    fn eq(&self, other: &Self) -> bool {
        self.offset == other.offset && self.sequence == other.sequence
    }
}

impl<T: VarlitBlock> Eq for RecordRef<T> {}

impl<T: VarlitBlock> Hash for RecordRef<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.offset.hash(state);
        self.sequence.hash(state);
    }
}

impl<T: VarlitBlock> fmt::Debug for RecordRef<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RecordRef")
            .field("block", &T::ID)
            .field("offset", &self.offset)
            .field("sequence", &self.sequence)
            .finish()
    }
}

impl<T: VarlitBlock> VarlitEmpty for RecordRef<T> {
    fn empty() -> Self {
        Self::null()
    }
}

impl<T: VarlitBlock> VarlitEncode for RecordRef<T> {
    const WIRE_TYPE: WireType = WireType::Bytes;
    const SCHEMA_ID: u64 = reference_schema_id(
        b"record_ref",
        &[
            <u64 as VarlitEncode>::SCHEMA_ID,
            <u64 as VarlitEncode>::SCHEMA_ID,
        ],
        T::ID,
        T::VERSION,
    );

    fn encode_varlit(&self, encoder: &mut Encoder) -> Result<()> {
        self.offset.encode_varlit(encoder)?;
        self.sequence.encode_varlit(encoder)
    }
}

impl<T: VarlitBlock> VarlitDecode for RecordRef<T> {
    const WIRE_TYPE: WireType = WireType::Bytes;
    const SCHEMA_ID: u64 = <Self as VarlitEncode>::SCHEMA_ID;

    fn decode_varlit(decoder: &mut Decoder<'_>) -> Result<Self> {
        let offset = decoder.decode_value::<u64>()?;
        let sequence = decoder.decode_value::<u64>()?;
        Ok(Self::from_parts(offset, sequence))
    }
}

/// The log records of block `T` from `first` to `last`, both included, in
/// log order. In a log shared by several blocks the records of other blocks
/// between the two are not part of it.
///
/// Resolved page by page with `read_record_range`, so a range larger than the
/// caller's buffer streams through it.
pub struct RecordRange<T: VarlitBlock> {
    first: RecordRef<T>,
    last: RecordRef<T>,
}

impl<T: VarlitBlock> RecordRange<T> {
    /// The records from `first` to `last`. Refused with
    /// [`Error::InvalidReference`] when `last` starts before `first`, when the
    /// two lie in different log regions, or when only one of them is null.
    pub fn new(first: RecordRef<T>, last: RecordRef<T>) -> Result<Self> {
        check_range(&first, &last)?;
        Ok(Self { first, last })
    }

    /// The range of the single record `record`.
    pub const fn single(record: RecordRef<T>) -> Self {
        Self {
            first: record,
            last: record,
        }
    }

    /// Returns the first record of the range.
    pub const fn first(&self) -> RecordRef<T> {
        self.first
    }

    /// Returns the last record of the range.
    pub const fn last(&self) -> RecordRef<T> {
        self.last
    }
}

pub(crate) fn check_range<T: VarlitBlock>(first: &RecordRef<T>, last: &RecordRef<T>) -> Result<()> {
    use crate::matrix_tiles::log_region::region_of;
    if first.is_null() != last.is_null() {
        return Err(Error::InvalidReference("a record range has one null end"));
    }
    if first.is_null() {
        return Ok(());
    }
    if region_of(first.offset) != region_of(last.offset) {
        return Err(Error::InvalidReference(
            "a record range has its ends in different log regions",
        ));
    }
    if last.offset < first.offset
        || (last.offset == first.offset && last.sequence != first.sequence)
    {
        return Err(Error::InvalidReference(
            "a record range ends before it starts",
        ));
    }
    Ok(())
}

impl<T: VarlitBlock> Clone for RecordRange<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T: VarlitBlock> Copy for RecordRange<T> {}

impl<T: VarlitBlock> PartialEq for RecordRange<T> {
    fn eq(&self, other: &Self) -> bool {
        self.first == other.first && self.last == other.last
    }
}

impl<T: VarlitBlock> Eq for RecordRange<T> {}

impl<T: VarlitBlock> Hash for RecordRange<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.first.hash(state);
        self.last.hash(state);
    }
}

impl<T: VarlitBlock> fmt::Debug for RecordRange<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RecordRange")
            .field("first", &self.first)
            .field("last", &self.last)
            .finish()
    }
}

impl<T: VarlitBlock> VarlitEmpty for RecordRange<T> {
    /// The null range, which resolves to [`Error::DanglingReference`].
    fn empty() -> Self {
        Self::single(RecordRef::null())
    }
}

impl<T: VarlitBlock> VarlitEncode for RecordRange<T> {
    const WIRE_TYPE: WireType = WireType::Bytes;
    const SCHEMA_ID: u64 = reference_schema_id(
        b"record_range",
        &[
            <RecordRef<T> as VarlitEncode>::SCHEMA_ID,
            <RecordRef<T> as VarlitEncode>::SCHEMA_ID,
        ],
        T::ID,
        T::VERSION,
    );

    fn encode_varlit(&self, encoder: &mut Encoder) -> Result<()> {
        self.first.encode_varlit(encoder)?;
        self.last.encode_varlit(encoder)
    }
}

impl<T: VarlitBlock> VarlitDecode for RecordRange<T> {
    const WIRE_TYPE: WireType = WireType::Bytes;
    const SCHEMA_ID: u64 = <Self as VarlitEncode>::SCHEMA_ID;

    fn decode_varlit(decoder: &mut Decoder<'_>) -> Result<Self> {
        let first = decoder.decode_value::<RecordRef<T>>()?;
        let last = decoder.decode_value::<RecordRef<T>>()?;
        // A range a writer could not have made is malformed input, refused
        // as any other codec refuses bytes it does not accept.
        check_range(&first, &last).map_err(|_| {
            Error::InvalidCanonicalEncoding("a record range's ends are out of order")
        })?;
        Ok(Self { first, last })
    }
}

/// A key of keyed block `T`, resolved with `read_key_ref` to the record
/// keyed storage holds for it.
pub struct KeyRef<T: VarlitKeyedBlock> {
    key: T::Key,
}

impl<T: VarlitKeyedBlock> KeyRef<T> {
    /// Creates a reference to the record of `key`.
    pub const fn new(key: T::Key) -> Self {
        Self { key }
    }

    /// Returns the key.
    pub const fn key(&self) -> &T::Key {
        &self.key
    }
}

impl<T: VarlitKeyedBlock> Clone for KeyRef<T> {
    fn clone(&self) -> Self {
        Self {
            key: self.key.clone(),
        }
    }
}

impl<T: VarlitKeyedBlock> PartialEq for KeyRef<T> {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key
    }
}

impl<T: VarlitKeyedBlock> Eq for KeyRef<T> {}

impl<T: VarlitKeyedBlock> Hash for KeyRef<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.key.hash(state);
    }
}

impl<T: VarlitKeyedBlock> fmt::Debug for KeyRef<T>
where
    T::Key: fmt::Debug,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeyRef")
            .field("block", &T::ID)
            .field("key", &self.key)
            .finish()
    }
}

impl<T: VarlitKeyedBlock> VarlitEmpty for KeyRef<T>
where
    T::Key: VarlitEmpty,
{
    fn empty() -> Self {
        Self::new(T::Key::empty())
    }
}

impl<T: VarlitKeyedBlock> VarlitEncode for KeyRef<T> {
    const WIRE_TYPE: WireType = WireType::Bytes;
    const SCHEMA_ID: u64 = reference_schema_id(
        b"key_ref",
        &[<T::Key as VarlitEncode>::SCHEMA_ID],
        T::ID,
        T::VERSION,
    );
    const __VARLIT_UNDELIMITED: bool = <T::Key as VarlitEncode>::__VARLIT_UNDELIMITED;
    const __VARLIT_POSITIONAL_UNDELIMITED: bool =
        <T::Key as VarlitEncode>::__VARLIT_POSITIONAL_UNDELIMITED;

    fn encode_varlit(&self, encoder: &mut Encoder) -> Result<()> {
        self.key.encode_varlit(encoder)
    }
}

impl<T: VarlitKeyedBlock> VarlitDecode for KeyRef<T> {
    const WIRE_TYPE: WireType = WireType::Bytes;
    const SCHEMA_ID: u64 = reference_schema_id(
        b"key_ref",
        &[<T::Key as VarlitDecode>::SCHEMA_ID],
        T::ID,
        T::VERSION,
    );
    const __VARLIT_UNDELIMITED: bool = <T::Key as VarlitDecode>::__VARLIT_UNDELIMITED;

    fn decode_varlit(decoder: &mut Decoder<'_>) -> Result<Self> {
        Ok(Self::new(decoder.decode_value::<T::Key>()?))
    }

    fn decode_varlit_into(out: &mut Self, decoder: &mut Decoder<'_>) -> Result<()> {
        decoder.decode_value_into(&mut out.key)
    }
}

/// A region of the cells of matrix block `T`, resolved with
/// `read_matrix_ref`. It names a place: the cells hold whatever was written
/// there last.
pub struct MatrixRef<T: VarlitMatrixBlock> {
    region: MatrixRegion,
    block: PhantomData<fn() -> T>,
}

impl<T: VarlitMatrixBlock> MatrixRef<T> {
    /// Creates a reference to the cells of `region`.
    pub const fn new(region: MatrixRegion) -> Self {
        Self {
            region,
            block: PhantomData,
        }
    }

    /// Returns the region.
    pub const fn region(&self) -> MatrixRegion {
        self.region
    }
}

impl<T: VarlitMatrixBlock> Clone for MatrixRef<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T: VarlitMatrixBlock> Copy for MatrixRef<T> {}

impl<T: VarlitMatrixBlock> PartialEq for MatrixRef<T> {
    fn eq(&self, other: &Self) -> bool {
        self.region == other.region
    }
}

impl<T: VarlitMatrixBlock> Eq for MatrixRef<T> {}

impl<T: VarlitMatrixBlock> Hash for MatrixRef<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.region.hash(state);
    }
}

impl<T: VarlitMatrixBlock> fmt::Debug for MatrixRef<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MatrixRef")
            .field("block", &T::ID)
            .field("region", &self.region)
            .finish()
    }
}

impl<T: VarlitMatrixBlock> VarlitEmpty for MatrixRef<T> {
    /// The empty region, which a resolve refuses.
    fn empty() -> Self {
        Self::new(MatrixRegion::new(0..0, 0..0))
    }
}

const U64: u64 = <u64 as VarlitEncode>::SCHEMA_ID;

impl<T: VarlitMatrixBlock> VarlitEncode for MatrixRef<T> {
    const WIRE_TYPE: WireType = WireType::Bytes;
    const SCHEMA_ID: u64 =
        reference_schema_id(b"matrix_ref", &[U64, U64, U64, U64], T::ID, T::VERSION);

    fn encode_varlit(&self, encoder: &mut Encoder) -> Result<()> {
        self.region.row_start.encode_varlit(encoder)?;
        self.region.row_end.encode_varlit(encoder)?;
        self.region.col_start.encode_varlit(encoder)?;
        self.region.col_end.encode_varlit(encoder)
    }
}

impl<T: VarlitMatrixBlock> VarlitDecode for MatrixRef<T> {
    const WIRE_TYPE: WireType = WireType::Bytes;
    const SCHEMA_ID: u64 = <Self as VarlitEncode>::SCHEMA_ID;

    fn decode_varlit(decoder: &mut Decoder<'_>) -> Result<Self> {
        let row_start = decoder.decode_value::<u64>()?;
        let row_end = decoder.decode_value::<u64>()?;
        let col_start = decoder.decode_value::<u64>()?;
        let col_end = decoder.decode_value::<u64>()?;
        Ok(Self::new(MatrixRegion::new(
            row_start..row_end,
            col_start..col_end,
        )))
    }
}

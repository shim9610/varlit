use crate::fallible::Arc;
use std::fs;
use std::hash::Hasher;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use crate::{Endian, Error, LayoutScanReport, LayoutSegmentInfo, LayoutTailInfo, Result};

/// Default cap, in bytes (256 MiB), on the size of a main file that
/// [`SidecarIdentity::from_main_file`] fingerprints.
pub const DEFAULT_SIDECAR_FINGERPRINT_SCAN_LIMIT: u64 = 256 * 1024 * 1024;

/// A bounds-checked, endian-aware reader over a byte slice, for the metadata and raw bytes of
/// external formats. Arrays and strings it copies out are charged against a cumulative
/// materialization limit, 256 MiB unless given.
#[derive(Clone, Debug)]
pub struct BinaryCursor<'a> {
    bytes: &'a [u8],
    position: usize,
    endian: Endian,
    materialization_limit: usize,
    materialized_bytes: usize,
}

impl<'a> BinaryCursor<'a> {
    /// Default cap, in bytes (256 MiB), on what one cursor copies into owned values.
    pub const DEFAULT_MATERIALIZATION_LIMIT: usize = 256 * 1024 * 1024;

    /// Creates a cursor at the start of `bytes` with [`Self::DEFAULT_MATERIALIZATION_LIMIT`].
    pub const fn new(bytes: &'a [u8], endian: Endian) -> Self {
        Self::with_materialization_limit(bytes, endian, Self::DEFAULT_MATERIALIZATION_LIMIT)
    }

    /// Creates a cursor at the start of `bytes` that copies at most `materialization_limit` bytes
    /// into owned values ([`Self::array_f64`], [`Self::len_prefixed_string`]).
    pub const fn with_materialization_limit(
        bytes: &'a [u8],
        endian: Endian,
        materialization_limit: usize,
    ) -> Self {
        Self {
            bytes,
            position: 0,
            endian,
            materialization_limit,
            materialized_bytes: 0,
        }
    }

    /// Returns the byte order used for multi-byte values.
    pub const fn endian(&self) -> Endian {
        self.endian
    }

    /// Returns the offset of the next unread byte.
    pub const fn position(&self) -> usize {
        self.position
    }

    /// Returns the cap on bytes copied into owned values.
    pub const fn materialization_limit(&self) -> usize {
        self.materialization_limit
    }

    /// Returns how many more bytes may be copied into owned values before the cap is reached.
    pub const fn materialization_remaining(&self) -> usize {
        self.materialization_limit
            .saturating_sub(self.materialized_bytes)
    }

    /// Returns the number of unread bytes.
    pub fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.position)
    }

    /// Returns `true` when no unread bytes remain.
    pub fn is_empty(&self) -> bool {
        self.remaining() == 0
    }

    /// Returns the next `len` bytes as a borrowed slice and advances past them.
    ///
    /// Fails with [`Error::UnexpectedEof`] when fewer than `len` bytes remain, leaving the position
    /// unchanged.
    pub fn bytes(&mut self, len: usize) -> Result<&'a [u8]> {
        let end = self
            .position
            .checked_add(len)
            .ok_or(Error::LengthOverflow { value: u64::MAX })?;
        let bytes = self
            .bytes
            .get(self.position..end)
            .ok_or(Error::UnexpectedEof)?;
        self.position = end;
        Ok(bytes)
    }

    /// Succeeds when every byte has been read, and fails with [`Error::TrailingBytes`] otherwise.
    pub fn finish(&self) -> Result<()> {
        let remaining = self.remaining();
        if remaining == 0 {
            Ok(())
        } else {
            Err(Error::TrailingBytes { remaining })
        }
    }

    /// Reads one byte. Fails with [`Error::UnexpectedEof`] at the end of the input.
    pub fn u8(&mut self) -> Result<u8> {
        self.bytes(1)?.first().copied().ok_or(Error::UnexpectedEof)
    }

    /// Reads one byte as an `i8`. Fails with [`Error::UnexpectedEof`] at the end of the input.
    pub fn i8(&mut self) -> Result<i8> {
        Ok(i8::from_ne_bytes([self.u8()?]))
    }

    /// Reads a `u16` in the cursor's byte order. Fails with [`Error::UnexpectedEof`] when fewer
    /// than 2 bytes remain.
    pub fn u16(&mut self) -> Result<u16> {
        let mut value = [0; 2];
        value.copy_from_slice(self.bytes(2)?);
        Ok(match self.endian {
            Endian::Little => u16::from_le_bytes(value),
            Endian::Big => u16::from_be_bytes(value),
        })
    }

    /// Reads an `i16` in the cursor's byte order. Fails with [`Error::UnexpectedEof`] when fewer
    /// than 2 bytes remain.
    pub fn i16(&mut self) -> Result<i16> {
        let mut value = [0; 2];
        value.copy_from_slice(self.bytes(2)?);
        Ok(match self.endian {
            Endian::Little => i16::from_le_bytes(value),
            Endian::Big => i16::from_be_bytes(value),
        })
    }

    /// Reads a `u32` in the cursor's byte order. Fails with [`Error::UnexpectedEof`] when fewer
    /// than 4 bytes remain.
    pub fn u32(&mut self) -> Result<u32> {
        let mut value = [0; 4];
        value.copy_from_slice(self.bytes(4)?);
        Ok(match self.endian {
            Endian::Little => u32::from_le_bytes(value),
            Endian::Big => u32::from_be_bytes(value),
        })
    }

    /// Reads an `i32` in the cursor's byte order. Fails with [`Error::UnexpectedEof`] when fewer
    /// than 4 bytes remain.
    pub fn i32(&mut self) -> Result<i32> {
        let mut value = [0; 4];
        value.copy_from_slice(self.bytes(4)?);
        Ok(match self.endian {
            Endian::Little => i32::from_le_bytes(value),
            Endian::Big => i32::from_be_bytes(value),
        })
    }

    /// Reads a `u64` in the cursor's byte order. Fails with [`Error::UnexpectedEof`] when fewer
    /// than 8 bytes remain.
    pub fn u64(&mut self) -> Result<u64> {
        let mut value = [0; 8];
        value.copy_from_slice(self.bytes(8)?);
        Ok(match self.endian {
            Endian::Little => u64::from_le_bytes(value),
            Endian::Big => u64::from_be_bytes(value),
        })
    }

    /// Reads an `i64` in the cursor's byte order. Fails with [`Error::UnexpectedEof`] when fewer
    /// than 8 bytes remain.
    pub fn i64(&mut self) -> Result<i64> {
        let mut value = [0; 8];
        value.copy_from_slice(self.bytes(8)?);
        Ok(match self.endian {
            Endian::Little => i64::from_le_bytes(value),
            Endian::Big => i64::from_be_bytes(value),
        })
    }

    /// Reads an `f32` from the bit pattern of a `u32`; see [`Self::u32`].
    pub fn f32(&mut self) -> Result<f32> {
        Ok(f32::from_bits(self.u32()?))
    }

    /// Reads an `f64` from the bit pattern of a `u64`; see [`Self::u64`].
    pub fn f64(&mut self) -> Result<f64> {
        Ok(f64::from_bits(self.u64()?))
    }

    /// Reads `count` consecutive `f64` values into a new vector and advances past them.
    ///
    /// The `count * 8` bytes count against the materialization limit. Fails with
    /// [`Error::LimitExceeded`] when they exceed what remains of it, [`Error::UnexpectedEof`] when
    /// the input is shorter, and [`Error::AllocationFailed`] when the vector cannot be reserved.
    pub fn array_f64(&mut self, count: usize) -> Result<Vec<f64>> {
        let byte_len = count
            .checked_mul(8)
            .ok_or(Error::LengthOverflow { value: u64::MAX })?;
        let bytes = self.materialized_bytes(byte_len)?;

        let mut values = Vec::new();
        values
            .try_reserve_exact(count)
            .map_err(|_| Error::AllocationFailed {
                resource: "binary cursor materialization",
                requested: usize_to_u64(byte_len),
            })?;
        self.position += byte_len;
        // `as_chunks` rather than `chunks_exact`: the chunk size is a
        // constant, so the element type is `&[u8; 8]` and the intermediate
        // copy into a local array goes away. The discarded `.1` remainder is
        // the same tail `chunks_exact` dropped; `byte_len` is a multiple of 8
        // by construction above, so it is empty.
        for value in bytes.as_chunks::<8>().0 {
            values.push(f64::from_bits(match self.endian {
                Endian::Little => u64::from_le_bytes(*value),
                Endian::Big => u64::from_be_bytes(*value),
            }));
        }
        self.materialized_bytes += byte_len;
        Ok(values)
    }

    /// Reads a length of type `P`, then returns that many bytes as a borrowed slice.
    ///
    /// Fails as [`LengthPrefix::read`] and [`Self::bytes`] do.
    pub fn len_prefixed_bytes<P: LengthPrefix>(&mut self) -> Result<&'a [u8]> {
        let len = P::read(self)?;
        self.bytes(len)
    }

    /// Reads a length of type `P`, then that many bytes as an owned UTF-8 string.
    ///
    /// The bytes count against the materialization limit. Fails with [`Error::LimitExceeded`] when
    /// they exceed what remains of it, [`Error::UnexpectedEof`] when the input is shorter (both
    /// leave the position before the length), and [`Error::InvalidUtf8`] when the bytes are not
    /// valid UTF-8.
    pub fn len_prefixed_string<P: LengthPrefix>(&mut self) -> Result<String> {
        let prefix_position = self.position;
        let len = P::read(self)?;
        let bytes = match self.materialized_bytes(len) {
            Ok(bytes) => bytes,
            Err(error) => {
                self.position = prefix_position;
                return Err(error);
            }
        };
        self.position += len;
        let value = std::str::from_utf8(bytes).map_err(|_| Error::InvalidUtf8)?;
        let mut owned = String::new();
        owned
            .try_reserve_exact(len)
            .map_err(|_| Error::AllocationFailed {
                resource: "binary cursor materialization",
                requested: usize_to_u64(len),
            })?;
        owned.push_str(value);
        self.materialized_bytes += len;
        Ok(owned)
    }

    fn materialized_bytes(&self, len: usize) -> Result<&'a [u8]> {
        let end = self
            .position
            .checked_add(len)
            .ok_or(Error::LengthOverflow { value: u64::MAX })?;
        let total = self
            .materialized_bytes
            .checked_add(len)
            .ok_or(Error::LengthOverflow { value: u64::MAX })?;
        if total > self.materialization_limit {
            return Err(Error::LimitExceeded {
                resource: "binary cursor materialization",
                actual: usize_to_u64(total),
                limit: usize_to_u64(self.materialization_limit),
            });
        }
        self.bytes
            .get(self.position..end)
            .ok_or(Error::UnexpectedEof)
    }
}

fn usize_to_u64(value: usize) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

/// An endian-aware byte builder over a growable buffer: the writing counterpart of
/// [`BinaryCursor`].
#[derive(Clone, Debug)]
pub struct BinaryWriter {
    bytes: Vec<u8>,
    endian: Endian,
}

impl BinaryWriter {
    /// Creates an empty writer that emits multi-byte values in `endian` order.
    pub const fn new(endian: Endian) -> Self {
        Self {
            bytes: Vec::new(),
            endian,
        }
    }

    /// Creates an empty writer with room for `capacity` bytes.
    pub fn with_capacity(endian: Endian, capacity: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(capacity),
            endian,
        }
    }

    /// Returns the byte order used for multi-byte values.
    pub const fn endian(&self) -> Endian {
        self.endian
    }

    /// Returns the number of bytes written so far.
    pub fn position(&self) -> usize {
        self.bytes.len()
    }

    /// Returns the bytes written so far.
    pub fn as_slice(&self) -> &[u8] {
        &self.bytes
    }

    /// Consumes the writer and returns the bytes written.
    pub fn into_inner(self) -> Vec<u8> {
        self.bytes
    }

    /// Appends `bytes` unchanged.
    pub fn bytes(&mut self, bytes: &[u8]) -> Result<()> {
        self.bytes.extend_from_slice(bytes);
        Ok(())
    }

    /// Appends one byte.
    pub fn u8(&mut self, value: u8) -> Result<()> {
        self.bytes.push(value);
        Ok(())
    }

    /// Appends an `i8` as one byte.
    pub fn i8(&mut self, value: i8) -> Result<()> {
        self.bytes.extend_from_slice(&value.to_ne_bytes());
        Ok(())
    }

    /// Appends a `u16` in the writer's byte order.
    pub fn u16(&mut self, value: u16) -> Result<()> {
        self.bytes.extend_from_slice(&match self.endian {
            Endian::Little => value.to_le_bytes(),
            Endian::Big => value.to_be_bytes(),
        });
        Ok(())
    }

    /// Appends an `i16` in the writer's byte order.
    pub fn i16(&mut self, value: i16) -> Result<()> {
        self.bytes.extend_from_slice(&match self.endian {
            Endian::Little => value.to_le_bytes(),
            Endian::Big => value.to_be_bytes(),
        });
        Ok(())
    }

    /// Appends a `u32` in the writer's byte order.
    pub fn u32(&mut self, value: u32) -> Result<()> {
        self.bytes.extend_from_slice(&match self.endian {
            Endian::Little => value.to_le_bytes(),
            Endian::Big => value.to_be_bytes(),
        });
        Ok(())
    }

    /// Appends an `i32` in the writer's byte order.
    pub fn i32(&mut self, value: i32) -> Result<()> {
        self.bytes.extend_from_slice(&match self.endian {
            Endian::Little => value.to_le_bytes(),
            Endian::Big => value.to_be_bytes(),
        });
        Ok(())
    }

    /// Appends a `u64` in the writer's byte order.
    pub fn u64(&mut self, value: u64) -> Result<()> {
        self.bytes.extend_from_slice(&match self.endian {
            Endian::Little => value.to_le_bytes(),
            Endian::Big => value.to_be_bytes(),
        });
        Ok(())
    }

    /// Appends an `i64` in the writer's byte order.
    pub fn i64(&mut self, value: i64) -> Result<()> {
        self.bytes.extend_from_slice(&match self.endian {
            Endian::Little => value.to_le_bytes(),
            Endian::Big => value.to_be_bytes(),
        });
        Ok(())
    }

    /// Appends the bit pattern of an `f32`; see [`Self::u32`].
    pub fn f32(&mut self, value: f32) -> Result<()> {
        self.u32(value.to_bits())
    }

    /// Appends the bit pattern of an `f64`; see [`Self::u64`].
    pub fn f64(&mut self, value: f64) -> Result<()> {
        self.u64(value.to_bits())
    }

    /// Appends each value of `values` as [`Self::f64`] does, with no count before them.
    pub fn array_f64(&mut self, values: &[f64]) -> Result<()> {
        for value in values {
            self.f64(*value)?;
        }
        Ok(())
    }

    /// Appends the length of `bytes` as a `P`, then `bytes`.
    ///
    /// Fails with [`Error::LengthOverflow`] when the length does not fit in `P`.
    pub fn len_prefixed_bytes<P: LengthPrefix>(&mut self, bytes: &[u8]) -> Result<()> {
        P::write(self, bytes.len())?;
        self.bytes(bytes)
    }

    /// Appends the UTF-8 bytes of `value` as [`Self::len_prefixed_bytes`] does.
    pub fn len_prefixed_string<P: LengthPrefix>(&mut self, value: &str) -> Result<()> {
        self.len_prefixed_bytes::<P>(value.as_bytes())
    }
}

// Sealed: the supertrait is crate-private, so only this crate implements it.
/// An unsigned integer type that can hold a length written before a run of bytes. Implemented
/// for `u8`, `u16`, `u32` and `u64`, and for no type outside this crate.
#[allow(private_bounds)]
pub trait LengthPrefix: Sized + crate::sealed::LengthPrefix {
    /// Reads a length of this type from `cursor`. Fails with [`Error::LengthOverflow`] when the
    /// value does not fit in `usize`, or as the cursor's read does.
    fn read(cursor: &mut BinaryCursor<'_>) -> Result<usize>;
    /// Appends `len` to `writer` as this type. Fails with [`Error::LengthOverflow`] when `len`
    /// does not fit.
    fn write(writer: &mut BinaryWriter, len: usize) -> Result<()>;
}

macro_rules! impl_length_prefix {
    ($ty:ty, $read:ident, $write:ident) => {
        impl LengthPrefix for $ty {
            fn read(cursor: &mut BinaryCursor<'_>) -> Result<usize> {
                usize::try_from(cursor.$read()?)
                    .map_err(|_| Error::LengthOverflow { value: u64::MAX })
            }

            fn write(writer: &mut BinaryWriter, len: usize) -> Result<()> {
                let value = <$ty>::try_from(len)
                    .map_err(|_| Error::LengthOverflow { value: len as u64 })?;
                writer.$write(value)
            }
        }
    };
}

impl crate::sealed::LengthPrefix for u8 {}
impl crate::sealed::LengthPrefix for u16 {}
impl crate::sealed::LengthPrefix for u32 {}
impl crate::sealed::LengthPrefix for u64 {}
impl_length_prefix!(u8, u8, u8);
impl_length_prefix!(u16, u16, u16);
impl_length_prefix!(u32, u32, u32);
impl_length_prefix!(u64, u64, u64);

/// A codec for a format that stores a type id next to each value: `decode` reads the value a
/// type id announces, and `encode` writes a value and reports its type id.
pub trait TaggedValueCodec {
    /// The decoded value type.
    type Value;
    /// The type id the format stores for a value.
    type TypeId;

    /// Reads from `cursor` the value that `type_id` announces.
    fn decode(type_id: Self::TypeId, cursor: &mut BinaryCursor<'_>) -> Result<Self::Value>;
    /// Appends `value` to `writer` and returns the type id to store for it.
    fn encode(value: &Self::Value, writer: &mut BinaryWriter) -> Result<Self::TypeId>;
}

/// A value of a format that tags each value with a type id: a scalar, a string or bytes. Usable as
/// the `Value` of a [`TaggedValueCodec`].
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum TaggedValue {
    Bool(bool),
    I64(i64),
    U64(u64),
    F64(f64),
    String(String),
    Bytes(Vec<u8>),
}

/// How the values of a chunk are arranged in its bytes, as an adapter describes it. The crate
/// carries it in chunk index entries and does not interpret it.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ChunkLayout {
    Contiguous,
    Interleaved { stride: u64 },
    Strided { byte_stride: u64 },
    User(&'static str),
}

/// One chunk an adapter found in a segment's raw region: its key, the index of the segment, and its
/// byte range relative to the start of that raw region. Input to [`ChunkIndexBuilder::push`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChunkEntry<K> {
    pub key: K,
    pub segment_index: usize,
    pub byte_offset: u64,
    pub byte_len: u64,
    pub value_count: u64,
    pub layout: ChunkLayout,
}

/// A [`ChunkEntry`] accepted into a [`ChunkIndex`], with the file offset of its segment's raw
/// region (`raw_offset`) added. [`Self::absolute_offset`] is the file offset of the chunk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChunkIndexEntry<K> {
    pub key: K,
    pub segment_index: usize,
    pub raw_offset: u64,
    pub byte_offset: u64,
    pub byte_len: u64,
    pub value_count: u64,
    pub layout: ChunkLayout,
}

impl<K> ChunkIndexEntry<K> {
    /// Returns the file offset of the chunk: `raw_offset + byte_offset`.
    ///
    /// Fails with [`Error::AdapterBounds`] when the sum overflows `u64`.
    pub fn absolute_offset(&self) -> Result<u64> {
        self.raw_offset
            .checked_add(self.byte_offset)
            .ok_or(Error::AdapterBounds {
                offset: self.raw_offset,
                len: self.byte_offset,
                available: u64::MAX,
            })
    }
}

/// The chunks an adapter indexed, in the order they were pushed. Built with [`ChunkIndexBuilder`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChunkIndex<K> {
    entries: Vec<ChunkIndexEntry<K>>,
}

impl<K> ChunkIndex<K> {
    /// Returns the number of entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` when the index has no entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns the entries in the order they were pushed.
    pub fn entries(&self) -> &[ChunkIndexEntry<K>] {
        &self.entries
    }
}

impl<K: PartialEq> ChunkIndex<K> {
    /// Returns the entries whose key equals `key`, in the order they were pushed.
    pub fn entries_for<'a>(&'a self, key: &'a K) -> impl Iterator<Item = &'a ChunkIndexEntry<K>> {
        self.entries.iter().filter(move |entry| &entry.key == key)
    }
}

/// Collects [`ChunkEntry`] values into a [`ChunkIndex`]. A chunk that does not fit its segment's
/// raw region is refused with [`Error::AdapterBounds`].
#[derive(Clone, Debug, Default)]
pub struct ChunkIndexBuilder<K> {
    entries: Vec<ChunkIndexEntry<K>>,
}

impl<K> ChunkIndexBuilder<K> {
    /// Creates a builder with no entries.
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    /// Adds `entry`, recording the raw offset of `segment` with it.
    ///
    /// Fails with [`Error::AdapterBounds`] when the entry's byte range does not fit in the raw
    /// region of `segment`. Whether `segment` is the one `entry.segment_index` names is not
    /// checked.
    pub fn push(&mut self, entry: ChunkEntry<K>, segment: &LayoutSegmentInfo) -> Result<&mut Self> {
        let end = entry
            .byte_offset
            .checked_add(entry.byte_len)
            .ok_or(Error::AdapterBounds {
                offset: entry.byte_offset,
                len: entry.byte_len,
                available: segment.raw_len,
            })?;
        if end > segment.raw_len {
            return Err(Error::AdapterBounds {
                offset: entry.byte_offset,
                len: entry.byte_len,
                available: segment.raw_len,
            });
        }
        self.entries.push(ChunkIndexEntry {
            key: entry.key,
            segment_index: entry.segment_index,
            raw_offset: segment.raw_offset,
            byte_offset: entry.byte_offset,
            byte_len: entry.byte_len,
            value_count: entry.value_count,
            layout: entry.layout,
        });
        Ok(self)
    }

    /// Returns the index of the entries pushed so far. Currently always succeeds.
    pub fn finish(self) -> Result<ChunkIndex<K>> {
        Ok(ChunkIndex {
            entries: self.entries,
        })
    }
}

/// A fold over the segments of a layout: a state, and a step that updates it from one segment
/// and the metadata an adapter read for it. Run by [`reduce_segments`].
pub trait SegmentReducer {
    /// What the adapter supplies with each segment.
    type Metadata;
    /// The accumulated state.
    type State;

    /// Returns the state before any segment is applied.
    fn initial() -> Self::State;
    /// Updates `state` from one segment and its metadata. An error stops the reduction.
    fn apply_segment(
        state: &mut Self::State,
        segment: &LayoutSegmentInfo,
        metadata: Self::Metadata,
    ) -> Result<()>;
}

/// The result of [`reduce_segments`]: the final reducer state and the number of segments applied.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct SegmentReductionReport<S> {
    pub state: S,
    pub segments_applied: usize,
}

/// Applies each `(segment, metadata)` pair to a fresh state of `R`, in iteration order.
///
/// Returns the final state and the number of segments applied, or the first error
/// [`SegmentReducer::apply_segment`] returns.
pub fn reduce_segments<R, I>(segments: I) -> Result<SegmentReductionReport<R::State>>
where
    R: SegmentReducer,
    I: IntoIterator<Item = (LayoutSegmentInfo, R::Metadata)>,
{
    let mut state = R::initial();
    let mut segments_applied = 0;
    for (segment, metadata) in segments {
        R::apply_segment(&mut state, &segment, metadata)?;
        segments_applied += 1;
    }
    Ok(SegmentReductionReport {
        state,
        segments_applied,
    })
}

/// [`reduce_segments`] over borrowed segments.
pub fn reduce_segments_by_ref<'a, R, I>(segments: I) -> Result<SegmentReductionReport<R::State>>
where
    R: SegmentReducer,
    I: IntoIterator<Item = (&'a LayoutSegmentInfo, R::Metadata)>,
{
    let mut state = R::initial();
    let mut segments_applied = 0;
    for (segment, metadata) in segments {
        R::apply_segment(&mut state, segment, metadata)?;
        segments_applied += 1;
    }
    Ok(SegmentReductionReport {
        state,
        segments_applied,
    })
}

/// Whether the sidecar file of a format must exist. A missing sidecar fails the check under
/// `Required` and is a warning under the other modes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SidecarMode {
    Required,
    Optional,
    GeneratedOnFlush,
}

/// Where the sidecar of a main file is (the main path with `extension`) and what is checked about
/// it: its presence, and optionally the main file's length and fingerprint against an expected
/// [`SidecarIdentity`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SidecarPolicy {
    pub extension: &'static str,
    pub mode: SidecarMode,
    pub verify_main_len: bool,
    pub verify_main_fingerprint: bool,
}

impl SidecarPolicy {
    /// Returns the sidecar path: `main` with its extension replaced by the policy's.
    pub fn sidecar_path<P: AsRef<Path>>(&self, main: P) -> PathBuf {
        let main = main.as_ref();
        let mut path = main.to_path_buf();
        path.set_extension(self.extension);
        path
    }

    /// Checks only whether the sidecar of `main` exists: `Passed` when it does, `Failed` when it
    /// is missing and required, `Warning` when it is missing otherwise. Currently never fails.
    pub fn check_presence<P: AsRef<Path>>(&self, main: P) -> Result<AdapterCheckStatus> {
        let path = self.sidecar_path(main);
        let exists = path.exists();
        Ok(match (self.mode, exists) {
            (SidecarMode::Required, false) => AdapterCheckStatus::Failed,
            (_, true) => AdapterCheckStatus::Passed,
            _ => AdapterCheckStatus::Warning,
        })
    }

    /// The full report: presence, status, and the main file's identity as it is
    /// on disk right now.
    ///
    /// # Cost
    ///
    /// Whenever the sidecar exists this fingerprints the main file — the whole
    /// captured extent — **regardless of `verify_main_len` and
    /// `verify_main_fingerprint`, and regardless of whether `expected` is
    /// `Some`**. That is not an oversight to be optimised away: the returned
    /// [`SidecarReport::actual`] publishes a [`SidecarIdentity`] whose
    /// `main_fingerprint` is a plain `u64`, so there is no value it could carry
    /// for a fingerprint that was never computed.
    ///
    /// The consequence is a hard ceiling: a main file longer than
    /// `max_scan_bytes` (256 MiB by default) makes this return
    /// [`Error::LimitExceeded`] rather than a report. When the answer wanted is
    /// a verdict rather than an identity, call [`Self::verify`] instead — it
    /// reads only what the policy's own flags consult, which for a
    /// length-only policy is one `metadata()` at any file size.
    pub fn inspect<P: AsRef<Path>>(
        &self,
        main: P,
        expected: Option<&SidecarIdentity>,
    ) -> Result<SidecarReport> {
        self.inspect_with_scan_limit(main, expected, DEFAULT_SIDECAR_FINGERPRINT_SCAN_LIMIT)
    }

    /// [`Self::inspect`] with an explicit fingerprint I/O ceiling. The cost note
    /// on `inspect` applies here too: raising the ceiling does not skip the
    /// hash, it pays for it.
    pub fn inspect_with_scan_limit<P: AsRef<Path>>(
        &self,
        main: P,
        expected: Option<&SidecarIdentity>,
        max_scan_bytes: u64,
    ) -> Result<SidecarReport> {
        let main = main.as_ref();
        let path = self.sidecar_path(main);
        let present = path.exists();
        let actual = if present {
            Some(SidecarIdentity::from_main_file_with_scan_limit(
                main,
                max_scan_bytes,
            )?)
        } else {
            None
        };
        let status = if !present && self.mode == SidecarMode::Required {
            AdapterCheckStatus::Failed
        } else if let (Some(expected), Some(actual)) = (expected, actual.as_ref()) {
            let len_mismatch = self.verify_main_len && expected.main_len != actual.main_len;
            let fingerprint_mismatch = self.verify_main_fingerprint
                && expected.main_fingerprint != actual.main_fingerprint;
            if len_mismatch || fingerprint_mismatch {
                AdapterCheckStatus::Failed
            } else {
                AdapterCheckStatus::Passed
            }
        } else if present {
            AdapterCheckStatus::Passed
        } else {
            AdapterCheckStatus::Warning
        };
        Ok(SidecarReport {
            path,
            present,
            status,
            actual,
        })
    }

    /// The verdict alone, reading only what this policy's own flags consult.
    ///
    /// Same status table as [`Self::inspect`], row for row, but the identity is
    /// never published — so nothing forces a fingerprint that no flag asked
    /// for. What that buys, stated as a cost:
    ///
    /// | policy | what is read | ceiling |
    /// | --- | --- | --- |
    /// | sidecar absent | nothing | none |
    /// | `expected: None` | nothing | none |
    /// | both flags false | nothing | none |
    /// | `verify_main_len` only | one `metadata()` | none — any file size |
    /// | `verify_main_fingerprint` | the captured extent, hashed | the scan limit, exactly as `inspect` |
    ///
    /// The fourth row is the capability `inspect` cannot offer: a policy that
    /// asked for a length comparison gets its answer on a 4 TB main file, for
    /// one `stat`.
    ///
    /// One deliberate difference from `inspect` beyond the status table, in the
    /// *error* cases rather than the verdicts: where `inspect` opens the main
    /// file whenever the sidecar exists, this touches it only when a flag needs
    /// it, so a missing or unreadable main file is reported by `inspect` and
    /// not by a `verify` whose flags are both false.
    pub fn verify<P: AsRef<Path>>(
        &self,
        main: P,
        expected: Option<&SidecarIdentity>,
    ) -> Result<AdapterCheckStatus> {
        self.verify_with_scan_limit(main, expected, DEFAULT_SIDECAR_FINGERPRINT_SCAN_LIMIT)
    }

    /// [`Self::verify`] with an explicit fingerprint I/O ceiling.
    ///
    /// The ceiling is consulted only on the row that hashes: with
    /// `verify_main_fingerprint` false it is never reached, however small it is
    /// and however large the main file is.
    pub fn verify_with_scan_limit<P: AsRef<Path>>(
        &self,
        main: P,
        expected: Option<&SidecarIdentity>,
        max_scan_bytes: u64,
    ) -> Result<AdapterCheckStatus> {
        let main = main.as_ref();
        // Mirrors `inspect_with_scan_limit`'s table branch for branch, in its
        // order, so the two cannot disagree on a verdict. `adapter_sidecar_verify`
        // sweeps every row of it against `inspect` for that reason.
        if !self.sidecar_path(main).exists() {
            return Ok(if self.mode == SidecarMode::Required {
                AdapterCheckStatus::Failed
            } else {
                AdapterCheckStatus::Warning
            });
        }
        let Some(expected) = expected else {
            return Ok(AdapterCheckStatus::Passed);
        };
        if self.verify_main_len && fs::metadata(main)?.len() != expected.main_len {
            return Ok(AdapterCheckStatus::Failed);
        }
        if self.verify_main_fingerprint {
            let actual = SidecarIdentity::from_main_file_with_scan_limit(main, max_scan_bytes)?;
            if actual.main_fingerprint != expected.main_fingerprint {
                return Ok(AdapterCheckStatus::Failed);
            }
        }
        Ok(AdapterCheckStatus::Passed)
    }
}

/// The length of a main file and a 64-bit FNV-1a fingerprint of its bytes, for a sidecar to record
/// and a later check to compare.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SidecarIdentity {
    pub main_len: u64,
    pub main_fingerprint: u64,
}

impl SidecarIdentity {
    /// Reads the length and fingerprint of the file at `main`, refusing files longer than
    /// [`DEFAULT_SIDECAR_FINGERPRINT_SCAN_LIMIT`]; see [`Self::from_main_file_with_scan_limit`].
    pub fn from_main_file<P: AsRef<Path>>(main: P) -> Result<Self> {
        Self::from_main_file_with_scan_limit(main, DEFAULT_SIDECAR_FINGERPRINT_SCAN_LIMIT)
    }

    /// Reads the length of the file at `main` and fingerprints all of its bytes.
    ///
    /// Fails with [`Error::LimitExceeded`] when the file is longer than `max_scan_bytes`, and with
    /// the I/O error when it cannot be opened or read.
    pub fn from_main_file_with_scan_limit<P: AsRef<Path>>(
        main: P,
        max_scan_bytes: u64,
    ) -> Result<Self> {
        Self::from_main_file_inner(main.as_ref(), max_scan_bytes)
    }

    fn from_main_file_inner(main: &Path, max_scan_bytes: u64) -> Result<Self> {
        let mut file =
            crate::primary_file::open_data_file(std::fs::OpenOptions::new().read(true), main)?;
        let main_len = file.metadata()?.len();
        if main_len > max_scan_bytes {
            return Err(Error::LimitExceeded {
                resource: "sidecar fingerprint scan bytes",
                actual: main_len,
                limit: max_scan_bytes,
            });
        }
        Ok(Self {
            main_len,
            main_fingerprint: fingerprint_file_extent(&mut file, main_len)?,
        })
    }
}

/// What [`SidecarPolicy::inspect`] found: the sidecar path, whether it exists, the verdict, and the
/// main file's identity when the sidecar exists.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct SidecarReport {
    pub path: PathBuf,
    pub present: bool,
    pub status: AdapterCheckStatus,
    pub actual: Option<SidecarIdentity>,
}

/// The verdict of an adapter check: passed, passed with a warning, or failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AdapterCheckStatus {
    Passed,
    Warning,
    Failed,
}

/// One finding of an adapter check: its status, the area it concerns and a message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdapterDiagnostic {
    pub status: AdapterCheckStatus,
    pub domain: AdapterDiagnosticDomain,
    pub message: String,
}

/// The area of an adapter that an [`AdapterDiagnostic`] concerns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AdapterDiagnosticDomain {
    Declaration,
    PhysicalLayout,
    Cursor,
    ChunkIndex,
    Reducer,
    Sidecar,
    Domain,
}

/// The findings of an adapter check, with the incomplete tail of the physical layout scan when
/// there was one. [`Self::status`] is the worst finding; a tail alone makes it a warning.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct AdapterCheckReport {
    pub diagnostics: Vec<AdapterDiagnostic>,
    pub physical_tail: Option<LayoutTailInfo>,
}

impl AdapterCheckReport {
    /// Creates a report with no findings and no tail.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a report from a physical layout scan: it copies the scan's tail and, when there is
    /// one, adds a warning in the `PhysicalLayout` domain that names it.
    pub fn from_layout_report(report: &LayoutScanReport) -> Self {
        let mut check = Self::new();
        check.physical_tail = report.tail.clone();
        if let Some(tail) = &report.tail {
            check.push(
                AdapterCheckStatus::Warning,
                AdapterDiagnosticDomain::PhysicalLayout,
                format!(
                    "physical scan ended with tail {:?} at {}",
                    tail.kind, tail.offset
                ),
            );
        }
        check
    }

    /// Adds a finding.
    pub fn push(
        &mut self,
        status: AdapterCheckStatus,
        domain: AdapterDiagnosticDomain,
        message: impl Into<String>,
    ) {
        self.diagnostics.push(AdapterDiagnostic {
            status,
            domain,
            message: message.into(),
        });
    }

    /// Returns the overall verdict: `Failed` when any finding failed, otherwise `Warning` when
    /// there is a physical tail or a warning, otherwise `Passed`.
    pub fn status(&self) -> AdapterCheckStatus {
        if self
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.status == AdapterCheckStatus::Failed)
        {
            AdapterCheckStatus::Failed
        } else if self.physical_tail.is_some()
            || self
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.status == AdapterCheckStatus::Warning)
        {
            AdapterCheckStatus::Warning
        } else {
            AdapterCheckStatus::Passed
        }
    }

    /// Returns `true` when [`Self::status`] is `Passed`.
    pub fn passed(&self) -> bool {
        self.status() == AdapterCheckStatus::Passed
    }
}

/// An incomplete layout tail together with what an adapter knows about it: where the data was
/// expected to end, how many bytes the file holds from the tail's offset, and optional evidence
/// text.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct AdapterTailStatus {
    pub tail: LayoutTailInfo,
    pub expected_end: Option<u64>,
    pub available_len: u64,
    pub evidence: Option<String>,
}

impl AdapterTailStatus {
    /// Creates a tail status, computing `available_len` as the file length minus the tail's
    /// offset (zero when the offset is past the end).
    pub fn new(tail: LayoutTailInfo, expected_end: Option<u64>, evidence: Option<String>) -> Self {
        let available_len = tail.file_len.saturating_sub(tail.offset);
        Self {
            tail,
            expected_end,
            available_len,
            evidence,
        }
    }
}

/// The input of an adapter as a path: an existing file, or a temporary file holding bytes the
/// caller supplied, which is removed when the last clone is dropped.
#[derive(Clone, Debug)]
pub struct AdapterInputFile {
    path: PathBuf,
    temporary: Option<Arc<crate::temp_file::TempPath>>,
}

impl AdapterInputFile {
    /// Refers to an existing file at `path`. The file is not opened or checked, and is never
    /// removed.
    pub fn from_path<P: AsRef<Path>>(path: P) -> Self {
        Self {
            path: path.as_ref().to_path_buf(),
            temporary: None,
        }
    }

    /// Writes `bytes` to a new temporary file whose name ends in `extension` (a leading `.` is
    /// optional).
    ///
    /// Fails with [`Error::InvalidAdapterExtension`] when the extension is empty, longer than 32
    /// bytes, contains `..`, or has characters other than ASCII letters, digits, `.`, `-` and
    /// `_`, or does not start and end with a letter or digit; and with the I/O error when the
    /// file cannot be created or written.
    pub fn from_bytes(extension: &str, bytes: &[u8]) -> Result<Self> {
        let extension = normalize_adapter_extension(extension)?;
        // The guard exists before any byte is written, so a failed write or
        // allocation below still removes the file.
        let (mut file, temporary) =
            crate::temp_file::named(crate::temp_file::ADAPTER_INPUT_PREFIX, extension)?;
        let temporary = crate::fallible::try_arc(temporary)?;
        file.write_all(bytes)?;
        drop(file);
        Ok(Self {
            path: temporary.path().to_path_buf(),
            temporary: Some(temporary),
        })
    }

    /// Returns the path of the input file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns `true` when the file was created by [`Self::from_bytes`].
    pub fn is_temporary(&self) -> bool {
        self.temporary.is_some()
    }
}

fn normalize_adapter_extension(extension: &str) -> Result<&str> {
    let normalized = extension.strip_prefix('.').unwrap_or(extension);
    let bytes = normalized.as_bytes();
    let valid = !bytes.is_empty()
        && bytes.len() <= 32
        && normalized.is_ascii()
        && matches!(bytes.first(), Some(byte) if byte.is_ascii_alphanumeric())
        && matches!(bytes.last(), Some(byte) if byte.is_ascii_alphanumeric())
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(*byte, b'.' | b'-' | b'_'))
        && !bytes.windows(2).any(|pair| pair == b"..");
    if valid {
        Ok(normalized)
    } else {
        Err(Error::InvalidAdapterExtension(extension.to_string()))
    }
}

fn fingerprint_file_extent(file: &mut fs::File, extent: u64) -> Result<u64> {
    let mut hasher = StableHasher::default();
    let mut buffer = [0; 8192];
    let mut remaining = extent;
    while remaining != 0 {
        let requested = usize::try_from(remaining.min(buffer.len() as u64))
            .map_err(|_| Error::LengthOverflow { value: remaining })?;
        let read = file.read(&mut buffer[..requested])?;
        if read == 0 {
            return Err(Error::UnexpectedEof);
        }
        hasher.write(&buffer[..read]);
        remaining -= u64::try_from(read).unwrap_or(u64::MAX);
    }
    Ok(hasher.finish())
}

struct StableHasher(u64);

impl Default for StableHasher {
    fn default() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
}

impl Hasher for StableHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
        for byte in bytes {
            self.0 ^= u64::from(*byte);
            self.0 = self.0.wrapping_mul(FNV_PRIME);
        }
    }
}

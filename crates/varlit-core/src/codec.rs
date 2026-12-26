// Errors on the decode and encode paths are built in `ok_or_else` closures,
// never eagerly with `ok_or`: an eager `Error` is constructed and then dropped
// through its out-of-line drop glue on every successful read and check.
#![allow(
    clippy::unnecessary_lazy_evaluations,
    reason = "an eager Error is built and dropped on every successful decode step"
)]

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::Hash;
use std::mem::{align_of, size_of};

use crate::{Endian, Error, Result};

/// The encoding class of a field value. Stored as a `u16` in the field headers of variable blocks
/// and recorded in schema descriptors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
#[non_exhaustive]
pub enum WireType {
    Unit = 0,
    Bool = 1,
    U8 = 2,
    I8 = 3,
    U16 = 4,
    I16 = 5,
    U32 = 6,
    I32 = 7,
    U64 = 8,
    I64 = 9,
    U128 = 10,
    I128 = 11,
    F32 = 12,
    F64 = 13,
    Bytes = 14,
    String = 15,
    Seq = 16,
    Nested = 17,
}

impl WireType {
    /// Returns the wire type with the numeric value `value`, or `None` when no wire type has it.
    pub const fn from_u16(value: u16) -> Option<Self> {
        match value {
            0 => Some(Self::Unit),
            1 => Some(Self::Bool),
            2 => Some(Self::U8),
            3 => Some(Self::I8),
            4 => Some(Self::U16),
            5 => Some(Self::I16),
            6 => Some(Self::U32),
            7 => Some(Self::I32),
            8 => Some(Self::U64),
            9 => Some(Self::I64),
            10 => Some(Self::U128),
            11 => Some(Self::I128),
            12 => Some(Self::F32),
            13 => Some(Self::F64),
            14 => Some(Self::Bytes),
            15 => Some(Self::String),
            16 => Some(Self::Seq),
            17 => Some(Self::Nested),
            _ => None,
        }
    }
}

/// FNV-1a 64 state for structural codec identities.
///
/// The derive expands the same folding inline so a generated
/// `SCHEMA_FINGERPRINT` is a const expression over its fields' real
/// `SCHEMA_ID` values rather than over their source spelling.
const SCHEMA_ID_SEED: u64 = 0xcbf2_9ce4_8422_2325;
const SCHEMA_ID_PRIME: u64 = 0x0000_0100_0000_01b3;

const fn schema_id_bytes(acc: u64, bytes: &[u8]) -> u64 {
    let mut acc = acc;
    let mut index = 0;
    while index < bytes.len() {
        acc ^= bytes[index] as u64;
        acc = acc.wrapping_mul(SCHEMA_ID_PRIME);
        index += 1;
    }
    acc
}

const fn schema_id_u64(acc: u64, value: u64) -> u64 {
    schema_id_bytes(acc, &value.to_le_bytes())
}

/// Identity of a leaf codec whose byte layout is fully described by `tag`.
pub(crate) const fn leaf_schema_id(tag: &[u8]) -> u64 {
    schema_id_bytes(SCHEMA_ID_SEED, tag)
}

/// Identity of a container codec, folded transitively over its elements.
///
/// **Absence is contagious.** An element whose `SCHEMA_ID` is `0` declares no
/// identity, so the container built over it cannot claim one either: the
/// result is `0`, not a hash of `0`. Without this rule `Option<Packed>` or
/// `Vec<Packed>` would manufacture a non-zero identity out of two *different*
/// identity-less `Packed` codecs and hand them the same value — exactly the
/// collision `SCHEMA_ID` exists to prevent, merely one container deep. It also
/// keeps the derive's per-field assertion transitively complete: rejecting
/// zero at the field type rejects an identity-less codec at any nesting depth.
const fn container_schema_id(tag: &[u8], elements: &[u64]) -> u64 {
    container_schema_id_with_arity(tag, elements.len() as u64, elements)
}

/// [`container_schema_id`] for containers whose arity is part of the layout
/// rather than an element identity (arrays), so `[T; 0]` is not mistaken for
/// an identity-less element.
pub(crate) const fn container_schema_id_with_arity(
    tag: &[u8],
    arity: u64,
    elements: &[u64],
) -> u64 {
    let mut acc = schema_id_u64(leaf_schema_id(tag), arity);
    let mut index = 0;
    while index < elements.len() {
        if elements[index] == 0 {
            return 0;
        }
        acc = schema_id_u64(acc, elements[index]);
        index += 1;
    }
    acc
}

/// Identity of a reference codec (`crate::references`): a container over
/// the codecs it emits, then the target block's id and version. The target's
/// schema fingerprint is left out, so a block may refer to its own type.
pub(crate) const fn reference_schema_id(
    tag: &[u8],
    emitted: &[u64],
    block_id: u32,
    block_version: u16,
) -> u64 {
    let acc = container_schema_id(tag, emitted);
    if acc == 0 {
        return 0;
    }
    schema_id_u64(schema_id_u64(acc, block_id as u64), block_version as u64)
}

/// A value that can be written in the varlit encoding.
pub trait VarlitEncode {
    /// The wire type recorded for a field holding this value.
    const WIRE_TYPE: WireType;

    /// Structural identity of the bytes this codec emits.
    ///
    /// [`WireType`] is far too coarse to separate two custom codecs that both
    /// encode as [`WireType::Nested`] but disagree on layout, and a derived
    /// block's fingerprint cannot see through a field type's source spelling.
    /// `SCHEMA_ID` is the value that does distinguish them: built-in scalars
    /// and containers define it structurally (containers fold their element
    /// ids transitively), and `#[derive(VarlitBlock)]` computes it from the
    /// block identity plus every field's own `SCHEMA_ID`. Blocks therefore
    /// fingerprint their fields by resolved codec identity, and
    /// [`crate::FormatSpec::computed_schema_hash`] inherits that transitively.
    ///
    /// **Trust boundary.** The default `0` means "this codec declares no
    /// identity". A manual codec that leaves it at `0` is indistinguishable
    /// from any other identity-less codec with the same field type spelling,
    /// so every hand-written codec must declare a value that changes whenever
    /// its emitted bytes change. That requirement is enforced, not merely
    /// documented, wherever it can collide: `#[derive(VarlitBlock)]` rejects at
    /// compile time *any* field whose codec resolves to `SCHEMA_ID == 0`,
    /// regardless of [`WireType`], and the crate-private `container_schema_id`
    /// helper propagates the
    /// zero outward so wrapping an identity-less codec in `Option`, `Vec`, an
    /// array, a map or a tuple cannot launder it into an identity.
    const SCHEMA_ID: u64 = 0;

    /// Whether this codec's bytes carry no end of their own, so that its
    /// decode reads to the end of the input it is given.
    ///
    /// A derived `kind = "variable"` block is such a codec: it is its field
    /// records and nothing else. Where one sits in a positional slot (an
    /// element of a sequence, array or tuple, a map key or value, an
    /// `Option`'s value, a field of a fixed block), the slot carries a `u64`
    /// length before it ([`encode_positional`]); a whole record and a
    /// variable block's field carry a length already. The default is `false`.
    #[doc(hidden)]
    const __VARLIT_UNDELIMITED: bool = false;

    /// Whether this codec puts an undelimited value
    /// ([`Self::__VARLIT_UNDELIMITED`]) in a positional slot anywhere in its
    /// bytes, so that they depend on the file's positional rule: files of
    /// 0.13 and earlier wrote such a value without its length. Containers and
    /// derived blocks fold it over what they hold; the default is `false`.
    #[doc(hidden)]
    const __VARLIT_POSITIONAL_UNDELIMITED: bool = false;

    /// Appends the encoding of `self` to `encoder`.
    fn encode_varlit(&self, encoder: &mut Encoder) -> Result<()>;

    /// Encode consecutive values exactly as repeated [`encode_positional`]
    /// calls would. Fixed-width built-in scalars override this with one limit
    /// check and one fallible reservation; other codecs keep the default.
    #[doc(hidden)]
    fn __varlit_encode_slice(values: &[Self], encoder: &mut Encoder) -> Result<()>
    where
        Self: Sized,
    {
        for value in values {
            encode_positional(value, encoder)?;
        }
        Ok(())
    }
}

/// A value to decode into: the starting point for the read APIs that fill a
/// caller-owned value. It need not be meaningful, only valid and cheap.
/// Derived blocks implement it field by field.
pub trait VarlitEmpty {
    /// Returns a valid, cheap value for a decode to overwrite.
    fn empty() -> Self;
}

macro_rules! empty_zero {
    ($($ty:ty => $zero:expr),+ $(,)?) => {
        $(impl VarlitEmpty for $ty {
            #[inline]
            fn empty() -> Self {
                $zero
            }
        })+
    };
}
empty_zero!(
    () => (), bool => false, u8 => 0, u16 => 0, u32 => 0, u64 => 0, u128 => 0,
    i8 => 0, i16 => 0, i32 => 0, i64 => 0, i128 => 0, f32 => 0.0, f64 => 0.0,
    String => String::new()
);
impl<T> VarlitEmpty for Vec<T> {
    fn empty() -> Self {
        Vec::new()
    }
}
impl<T> VarlitEmpty for Option<T> {
    fn empty() -> Self {
        None
    }
}
impl<T: VarlitEmpty, const N: usize> VarlitEmpty for [T; N] {
    fn empty() -> Self {
        std::array::from_fn(|_| T::empty())
    }
}
impl<K, V> VarlitEmpty for BTreeMap<K, V> {
    fn empty() -> Self {
        BTreeMap::new()
    }
}
impl<K, V, S: Default> VarlitEmpty for HashMap<K, V, S> {
    fn empty() -> Self {
        HashMap::default()
    }
}
impl<A: VarlitEmpty, B: VarlitEmpty> VarlitEmpty for (A, B) {
    fn empty() -> Self {
        (A::empty(), B::empty())
    }
}
impl<A: VarlitEmpty, B: VarlitEmpty, C: VarlitEmpty> VarlitEmpty for (A, B, C) {
    fn empty() -> Self {
        (A::empty(), B::empty(), C::empty())
    }
}
impl<A: VarlitEmpty, B: VarlitEmpty, C: VarlitEmpty, D: VarlitEmpty> VarlitEmpty for (A, B, C, D) {
    fn empty() -> Self {
        (A::empty(), B::empty(), C::empty(), D::empty())
    }
}

/// Internal evidence for a library-owned codec implementation.
/// The private invariant field binds the evidence to its exact output type.
///
/// Safe downstream code cannot construct evidence or reuse another type's:
/// ```compile_fail
/// use varlit_core::__private::BuiltinCodec;
/// let _: BuiltinCodec<()> = BuiltinCodec { invariant: std::marker::PhantomData };
/// ```
/// ```compile_fail
/// use varlit_core::{BuiltinCodec, Decoder, Result, VarlitDecode, WireType};
/// struct Custom;
/// impl VarlitDecode for Custom {
///     const WIRE_TYPE: WireType = WireType::Unit;
///     const __VARLIT_BUILTIN: Option<BuiltinCodec<Self>> = <u64 as VarlitDecode>::__VARLIT_BUILTIN;
///     fn decode_varlit(_: &mut Decoder<'_>) -> Result<Self> { Ok(Self) }
/// }
/// ```
#[doc(hidden)]
pub struct BuiltinCodec<T> {
    invariant: std::marker::PhantomData<fn(T) -> T>,
    callback_free: bool,
}

/// A builtin codec's way to fill its value straight from a record's storage,
/// without the encoded bytes passing through an intermediate buffer. Only
/// this crate can make one.
#[doc(hidden)]
pub struct BulkCodec<T> {
    /// Encoded bytes per element, and the name its budget charge goes by.
    width: usize,
    resource: &'static str,
    fill: fn(&mut T, &mut BulkField<'_>) -> Result<()>,
}

impl<T> BulkCodec<T> {
    /// Checks a declared element count against the data that follows it, as
    /// a slice decode bounds it by its remaining input, and returns the
    /// count with what to charge the materialization budget (under which
    /// name) before [`Self::fill`] reserves anything.
    pub(crate) fn admit(&self, declared: u64, data_len: u64) -> Result<(usize, u64, &'static str)> {
        let len =
            usize::try_from(declared).map_err(|_| Error::LengthOverflow { value: declared })?;
        if declared > data_len / self.width as u64 {
            return Err(Error::UnexpectedEof);
        }
        let bytes =
            len.checked_mul(self.width)
                .ok_or_else(|| Error::ResourceArithmeticOverflow {
                    resource: self.resource,
                })?;
        Ok((len, bytes as u64, self.resource))
    }

    pub(crate) fn fill(&self, out: &mut T, field: &mut BulkField<'_>) -> Result<()> {
        (self.fill)(out, field)
    }
}

/// One admitted, length-prefixed field value whose data is still in storage.
#[doc(hidden)]
pub struct BulkField<'a> {
    pub(crate) endian: Endian,
    /// The element count, admitted and charged.
    pub(crate) len: usize,
    /// Bytes of the value after its prefix.
    pub(crate) data_len: u64,
    /// Fills the whole slice with the next (checked) data bytes.
    pub(crate) read: &'a mut dyn FnMut(&mut [u8]) -> Result<()>,
}

impl BulkField<'_> {
    /// What a slice decode reports for data past the value.
    fn finish(&self, consumed: u64) -> Result<()> {
        match self.data_len - consumed {
            0 => Ok(()),
            remaining => Err(Error::TrailingBytes {
                remaining: usize::try_from(remaining).unwrap_or(usize::MAX),
            }),
        }
    }
}

mod raw_fill;
use raw_fill::{ZeroInit, bools_into_bytes, bytes_into_bools, bytes_of_mut, size_for_fill};

fn fill_bytes_from_storage(
    out: &mut Vec<u8>,
    field: &mut BulkField<'_>,
    resource: &'static str,
) -> Result<()> {
    let len = field.len;
    size_for_fill(out, len, resource)?;
    if let Err(error) = (field.read)(out) {
        out.clear();
        return Err(error);
    }
    field.finish(len as u64)
}

fn fill_string_from_storage(out: &mut String, field: &mut BulkField<'_>) -> Result<()> {
    // The string's own allocation is the destination; it is validated in
    // place and handed back, or left empty.
    let mut bytes = std::mem::take(out).into_bytes();
    fill_bytes_from_storage(&mut bytes, field, "string")?;
    *out = String::from_utf8(bytes).map_err(|_| Error::InvalidUtf8)?;
    Ok(())
}

fn fill_bools_from_storage(out: &mut Vec<bool>, field: &mut BulkField<'_>) -> Result<()> {
    // The vector's allocation is filled and validated as bytes, and only
    // then counted as booleans again.
    let mut bytes = bools_into_bytes(std::mem::take(out));
    fill_bytes_from_storage(&mut bytes, field, "sequence entries")?;
    *out = bytes_into_bools(bytes)?;
    Ok(())
}

/// A fixed-width number every bit pattern of which is a value, so its
/// storage can be filled as bytes and fixed up in place.
trait RawNumeric: ZeroInit {
    fn to_native(self, endian: Endian) -> Self;
}

macro_rules! raw_numeric {
    ($($ty:ty),+) => {$(
        impl RawNumeric for $ty {
            #[inline(always)]
            fn to_native(self, endian: Endian) -> Self {
                let bytes = self.to_ne_bytes();
                match endian {
                    Endian::Little => <$ty>::from_le_bytes(bytes),
                    Endian::Big => <$ty>::from_be_bytes(bytes),
                }
            }
        }
    )+};
}
raw_numeric!(i8, u16, i16, u32, i32, u64, i64, u128, i128, f32, f64);

fn fill_numeric_from_storage<T: RawNumeric>(
    out: &mut Vec<T>,
    field: &mut BulkField<'_>,
) -> Result<()> {
    let len = field.len;
    // Admission already multiplied these without overflow.
    let bytes = len * size_of::<T>();
    size_for_fill(out, len, "sequence entries")?;
    let raw = bytes_of_mut(out.as_mut_slice());
    if let Err(error) = (field.read)(raw) {
        out.clear();
        return Err(error);
    }
    let endian = field.endian;
    if cfg!(target_endian = "little") != matches!(endian, Endian::Little) {
        for value in out.iter_mut() {
            *value = value.to_native(endian);
        }
    }
    field.finish(bytes as u64)
}

/// A value that can be read from the varlit encoding.
pub trait VarlitDecode: Sized {
    #[doc(hidden)]
    const __VARLIT_BUILTIN: Option<BuiltinCodec<Self>> = None;
    /// Set by the builtin codecs that can fill their value from storage.
    #[doc(hidden)]
    const __VARLIT_BULK: Option<BulkCodec<Self>> = None;
    /// The wire type a field holding this value must have.
    const WIRE_TYPE: WireType;

    /// Structural identity of the bytes this codec accepts; see
    /// [`VarlitEncode::SCHEMA_ID`]. Derived block fingerprints fold both the
    /// encode and the decode identity of every field, so an asymmetric manual
    /// codec cannot pass itself off as its own mirror image.
    const SCHEMA_ID: u64 = 0;

    /// The decode side of [`VarlitEncode::__VARLIT_UNDELIMITED`]: a
    /// positional slot reads this codec through [`decode_positional`].
    #[doc(hidden)]
    const __VARLIT_UNDELIMITED: bool = false;

    /// Reads one value from `decoder`.
    fn decode_varlit(decoder: &mut Decoder<'_>) -> Result<Self>;

    /// Decode into an existing value. Codecs that own heap storage override
    /// this to reuse it; the default decodes a fresh value through the
    /// checked boundary and assigns it. Must accept exactly what
    /// [`Self::decode_varlit`] accepts, charge the same budget and leave `out`
    /// equal to what it would return. On error `out` is valid but unspecified.
    fn decode_varlit_into(out: &mut Self, decoder: &mut Decoder<'_>) -> Result<()> {
        *out = decoder.decode_value::<Self>()?;
        Ok(())
    }

    /// Decode a fixed array, including its input and materialization checks.
    ///
    /// The default calls the element codec and drops the initialized prefix on
    /// failure. Implementations may batch equivalent operations, but must retain
    /// the same validation and resource accounting. Existing custom codecs need
    /// not implement this method.
    fn decode_array<const N: usize>(decoder: &mut Decoder<'_>) -> Result<[Self; N]> {
        decoder.preflight_count(
            N,
            minimum_wire_size(Self::WIRE_TYPE),
            size_of::<Self>(),
            "array",
        )?;
        if size_of::<Option<Self>>().saturating_mul(N) <= ARRAY_STACK_DECODE_BUDGET {
            decode_array_on_stack(decoder)
        } else {
            decode_array_on_heap(decoder)
        }
    }
}

/// Writes values in a given byte order into a growable buffer. The write methods return nothing: a
/// size-limit or allocation failure is recorded in the encoder and returned by the encode call that
/// owns it.
#[derive(Debug)]
pub struct Encoder {
    endian: Endian,
    output: Vec<u8>,
    /// Bytes already in `output` before this encode began. Limits and the
    /// lengths they report count only what this encoder appended.
    base: usize,
    max_len: Option<u64>,
    limit_resource: &'static str,
    failure: Option<EncoderFailure>,
    /// Where the first undelimited value written without its length (by the
    /// rule of a file of 0.13 and earlier, see [`encode_positional`]) ended
    /// in the bounded region being written, plus one; 0 when there is none.
    /// That value reads to the end of the region, so the region must end
    /// there. Kept as one integer rather than an `Option` so that a length
    /// prefixed region tests it with a single comparison.
    undelimited_end: usize,
}

// Retain only the failure facts that encoding can produce. Storing the general
// Error (which can contain a boxed I/O error) would remove Encoder's public
// UnwindSafe/RefUnwindSafe auto traits even when that variant is never used.
#[derive(Debug)]
enum EncoderFailure {
    LimitExceeded { actual: u64, limit: u64 },
    AllocationFailed { requested: u64 },
    UndelimitedNotLast,
}

impl EncoderFailure {
    fn into_error(self, resource: &'static str) -> Error {
        match self {
            Self::LimitExceeded { actual, limit } => Error::LimitExceeded {
                resource,
                actual,
                limit,
            },
            Self::AllocationFailed { requested } => Error::AllocationFailed {
                resource,
                requested,
            },
            Self::UndelimitedNotLast => Error::InvalidCanonicalEncoding(UNDELIMITED_NOT_LAST),
        }
    }
}

impl Encoder {
    /// Creates an encoder with an empty buffer and no length limit that writes multi-byte values
    /// in `endian` order.
    pub fn new(endian: Endian) -> Self {
        Self {
            endian,
            output: Vec::new(),
            base: 0,
            max_len: None,
            limit_resource: "encoded payload",
            failure: None,
            undelimited_end: 0,
        }
    }

    pub(crate) fn new_limited(endian: Endian, max_len: u64, resource: &'static str) -> Self {
        Self {
            endian,
            output: Vec::new(),
            base: 0,
            max_len: Some(max_len),
            limit_resource: resource,
            failure: None,
            undelimited_end: 0,
        }
    }

    /// [`Encoder::new_limited`] over a buffer the caller owns and gets back.
    ///
    /// The writer-owned scratch that keeps a steady-state append from
    /// allocating once per record: the capacity survives, only the length is
    /// reset.
    pub(crate) fn new_limited_with_buffer(
        endian: Endian,
        max_len: u64,
        resource: &'static str,
        mut output: Vec<u8>,
    ) -> Self {
        output.clear();
        Self {
            endian,
            output,
            base: 0,
            max_len: Some(max_len),
            limit_resource: resource,
            failure: None,
            undelimited_end: 0,
        }
    }

    /// [`Encoder::new_limited_with_buffer`] that appends after the bytes
    /// already in `output` instead of clearing them. `max_len` and every
    /// reported length count only the appended bytes, so a value staged into
    /// a shared chunk buffer is limited exactly as if it had its own buffer.
    pub(crate) fn new_limited_appending(
        endian: Endian,
        max_len: u64,
        resource: &'static str,
        output: Vec<u8>,
    ) -> Self {
        Self {
            endian,
            base: output.len(),
            output,
            max_len: Some(max_len),
            limit_resource: resource,
            failure: None,
            undelimited_end: 0,
        }
    }

    /// Ends the bounded region an undelimited value was written into
    /// without its length: a byte written after it would be read as part of
    /// it, so the value is refused. An encoder that has already failed
    /// reports that failure instead, so a limit or allocation error keeps its
    /// own variant.
    ///
    /// Only an encode by the rule of a file of 0.13 and earlier sets the end,
    /// so callers test for it before calling this.
    #[cold]
    #[inline(never)]
    fn close_undelimited_region(&mut self) {
        let end_plus_one = std::mem::take(&mut self.undelimited_end);
        if end_plus_one != 0 && self.output.len() != end_plus_one - 1 && self.failure.is_none() {
            self.failure = Some(EncoderFailure::UndelimitedNotLast);
        }
    }

    /// Bytes appended by this encoder (excludes any pre-existing prefix).
    fn appended_len(&self) -> usize {
        self.output.len() - self.base
    }

    /// Hands the buffer back whichever way the encode went.
    ///
    /// [`Encoder::try_into_inner`] drops it on the error path, which is right
    /// when the buffer is the encoder's own and wrong when it belongs to a
    /// writer that needs it for the next record — a failed encode must not cost
    /// the writer its scratch.
    pub(crate) fn into_buffer_and_result(mut self) -> (Vec<u8>, Result<()>) {
        if self.undelimited_end != 0 {
            self.close_undelimited_region();
        }
        match self.failure {
            Some(error) => (self.output, Err(error.into_error(self.limit_resource))),
            None => (self.output, Ok(())),
        }
    }

    /// Returns the byte order used for multi-byte values.
    pub fn endian(&self) -> Endian {
        self.endian
    }

    /// Consumes the encoder and returns the bytes written. A failure the encoder recorded is not
    /// reported here.
    pub fn into_inner(self) -> Vec<u8> {
        self.output
    }

    pub(crate) fn try_into_inner(mut self) -> Result<Vec<u8>> {
        if self.undelimited_end != 0 {
            self.close_undelimited_region();
        }
        if let Some(error) = self.failure {
            return Err(error.into_error(self.limit_resource));
        }
        Ok(self.output)
    }

    /// Encodes a nested value into its own buffer while inheriting this
    /// encoder's remaining output budget.
    ///
    /// A nested field encoded through this method can never buffer past the
    /// limit its parent writer entry point imposed: the child encoder is
    /// capped at the parent's remaining budget and reports the same typed
    /// [`Error::LimitExceeded`] resource on overflow. An unlimited parent
    /// yields an unlimited child, matching [`encode_to_vec`].
    pub fn encode_nested_to_vec<T: VarlitEncode>(&self, value: &T) -> Result<Vec<u8>> {
        let Some(max_len) = self.max_len else {
            return encode_to_vec(value, self.endian);
        };
        let remaining = max_len.saturating_sub(self.appended_len() as u64);
        encode_to_vec_limited(value, self.endian, remaining, self.limit_resource, false)
    }

    /// Appends `bytes` unchanged.
    ///
    /// An encoder with a length limit does not return an error here: when the bytes would pass
    /// the limit or cannot be reserved it records the failure, writes nothing more, and the
    /// function that created it reports the error.
    pub fn write_all(&mut self, bytes: &[u8]) {
        if self.max_len.is_none() {
            self.output.extend_from_slice(bytes);
            return;
        }
        if self.failure.is_some() {
            return;
        }
        let actual = (self.appended_len() as u64).checked_add(bytes.len() as u64);
        if let Some(limit) = self.max_len
            && actual.is_none_or(|actual| actual > limit)
        {
            self.failure = Some(EncoderFailure::LimitExceeded {
                actual: actual.unwrap_or(u64::MAX),
                limit,
            });
            return;
        }
        if bytes.len() > self.output.capacity() - self.output.len()
            && self.output.try_reserve(bytes.len()).is_err()
        {
            self.failure = Some(EncoderFailure::AllocationFailed {
                requested: actual.unwrap_or(u64::MAX),
            });
            return;
        }
        self.output.extend_from_slice(bytes);
    }

    /// Appends one byte; see [`Self::write_all`].
    pub fn write_u8(&mut self, value: u8) {
        self.write_all(&[value]);
    }

    /// Writes fixed-width elements with the bytes, limit failure and output
    /// prefix that one scalar write per element would produce.
    ///
    /// A limited encoder checks the limit before reserving, then reserves only
    /// the elements that fit, once and fallibly. When an element would cross
    /// the limit the fitting prefix is written and the failure reports the
    /// same `actual` length the per-element path reports. An unlimited encoder
    /// keeps the infallible `extend` behaviour of [`Self::write_all`].
    fn write_fixed_slice<T: Copy, const W: usize>(
        &mut self,
        values: &[T],
        little: impl Fn(T) -> [u8; W],
        big: impl Fn(T) -> [u8; W],
    ) {
        if values.is_empty() || self.failure.is_some() {
            return;
        }
        let mut count = values.len();
        let mut exceeded = None;
        if let Some(limit) = self.max_len {
            let used = self.appended_len() as u64;
            let fitting = limit.saturating_sub(used) / W as u64;
            if fitting < count as u64 {
                // `fitting < count`, so it is a count in memory.
                count = crate::width::bounded(fitting, count);
                exceeded =
                    Some(used.saturating_add(fitting.saturating_add(1).saturating_mul(W as u64)));
            }
        }
        let Some(bytes) = count.checked_mul(W) else {
            self.failure = Some(EncoderFailure::AllocationFailed {
                requested: u64::MAX,
            });
            return;
        };
        if self.max_len.is_some() {
            if bytes > self.output.capacity() - self.output.len()
                && self.output.try_reserve(bytes).is_err()
            {
                self.failure = Some(EncoderFailure::AllocationFailed {
                    requested: (self.appended_len() as u64).saturating_add(bytes as u64),
                });
                return;
            }
        } else {
            self.output.reserve(bytes);
        }
        let start = self.output.len();
        self.output.resize(start + bytes, 0);
        let (destination, _) = self.output[start..].as_chunks_mut::<W>();
        match self.endian {
            Endian::Little => {
                for (out, value) in destination.iter_mut().zip(values) {
                    *out = little(*value);
                }
            }
            Endian::Big => {
                for (out, value) in destination.iter_mut().zip(values) {
                    *out = big(*value);
                }
            }
        }
        if let Some(actual) = exceeded {
            self.failure = Some(EncoderFailure::LimitExceeded {
                actual,
                limit: self.max_len.unwrap_or(u64::MAX),
            });
        }
    }

    /// Appends a `u16` in the encoder's byte order; see [`Self::write_all`].
    pub fn write_u16(&mut self, value: u16) {
        match self.endian {
            Endian::Little => self.write_all(&value.to_le_bytes()),
            Endian::Big => self.write_all(&value.to_be_bytes()),
        }
    }

    /// Appends a `u32` in the encoder's byte order; see [`Self::write_all`].
    pub fn write_u32(&mut self, value: u32) {
        match self.endian {
            Endian::Little => self.write_all(&value.to_le_bytes()),
            Endian::Big => self.write_all(&value.to_be_bytes()),
        }
    }

    /// Appends a `u64` in the encoder's byte order; see [`Self::write_all`].
    pub fn write_u64(&mut self, value: u64) {
        match self.endian {
            Endian::Little => self.write_all(&value.to_le_bytes()),
            Endian::Big => self.write_all(&value.to_be_bytes()),
        }
    }

    /// Appends a `u128` in the encoder's byte order; see [`Self::write_all`].
    pub fn write_u128(&mut self, value: u128) {
        match self.endian {
            Endian::Little => self.write_all(&value.to_le_bytes()),
            Endian::Big => self.write_all(&value.to_be_bytes()),
        }
    }
}

/// The header of one field of a variable block: the field id, the wire type and the length of the
/// payload in bytes. Returned by [`read_field_header`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FieldHeader {
    pub field_id: u32,
    pub wire_type: WireType,
    pub payload_len: u64,
}

/// Appends one variable field: the field id, the wire type, zero flags, the payload length
/// and the payload.
///
/// Fails with [`Error::InvalidCanonicalEncoding`] when `field_id` is zero.
pub fn write_field(
    encoder: &mut Encoder,
    field_id: u32,
    wire_type: WireType,
    payload: &[u8],
) -> Result<()> {
    if field_id == 0 {
        return Err(Error::InvalidCanonicalEncoding(
            "variable field id must be nonzero",
        ));
    }
    encoder.write_u32(field_id);
    encoder.write_u16(wire_type as u16);
    encoder.write_u16(0);
    encoder.write_u64(payload.len() as u64);
    encoder.write_all(payload);
    Ok(())
}

/// Writes one variable-block field with its value encoded directly into the
/// parent buffer: the header is written with a zero length, the value is
/// encoded in place, then the length is patched.
///
/// Produces the same bytes as `write_field` over `encode_nested_to_vec`, with
/// no intermediate buffer, copy or allocation. The value is bounded by the
/// encoder's own limit; on a limit or allocation failure the encoder records
/// it, the length is left unpatched and `try_into_inner` reports the error.
#[doc(hidden)]
pub fn encode_field_in_place<T: VarlitEncode + ?Sized>(
    encoder: &mut Encoder,
    field_id: u32,
    value: &T,
) -> Result<()> {
    if field_id == 0 {
        return Err(Error::InvalidCanonicalEncoding(
            "variable field id must be nonzero",
        ));
    }
    encoder.write_u32(field_id);
    encoder.write_u16(T::WIRE_TYPE as u16);
    encoder.write_u16(0);
    encode_length_prefixed(encoder, value)
}

/// Writes `value` behind a `u64` length: the length is written as zero, the
/// value is encoded in place after it, then the length is patched. No buffer
/// of its own; on a limit or allocation failure the encoder records it and
/// the length is left unpatched.
#[inline]
fn encode_length_prefixed<T: VarlitEncode + ?Sized>(
    encoder: &mut Encoder,
    value: &T,
) -> Result<()> {
    encoder.write_u64(0);
    let start = encoder.output.len();
    value.encode_varlit(encoder)?;
    // The length bounds a region of its own: an undelimited value written
    // inside it must end it, which is an end at or past `start` (stored plus
    // one, so past `start`). One written before it ends before the length
    // and is followed by it, which the enclosing region refuses when it
    // closes, whatever is inside.
    if encoder.undelimited_end > start {
        encoder.close_undelimited_region();
    }
    if encoder.failure.is_none() {
        let length = (encoder.output.len() - start) as u64;
        let bytes = match encoder.endian {
            Endian::Little => length.to_le_bytes(),
            Endian::Big => length.to_be_bytes(),
        };
        encoder.output[start - 8..start].copy_from_slice(&bytes);
    }
    Ok(())
}

/// The message of the [`Error::InvalidCanonicalEncoding`] an encode returns,
/// by the rule of a file of 0.13 and earlier, for a value that cannot be read
/// back because bytes follow an undelimited value written without its length.
pub(crate) const UNDELIMITED_NOT_LAST: &str = "a variable-kind block has no length of its own in a \
     file of 0.13 and earlier and can only be the last value of a sequence, map, array, tuple or \
     fixed block there; this value puts bytes after one";

std::thread_local! {
    /// Set while a file of 0.13 and earlier is encoded or decoded on this
    /// thread (see `PositionalRuleScope`). Only [`encode_positional`] and
    /// [`decode_positional`] read it, and only for an undelimited codec, so
    /// no other encode or decode path carries or checks the rule.
    static LEGACY_POSITIONAL_RULE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether undelimited values in positional slots are read and written
/// without their length, by the rule of a file of 0.13 and earlier.
#[inline]
fn legacy_positional_rule() -> bool {
    LEGACY_POSITIONAL_RULE.with(std::cell::Cell::get)
}

/// While alive, undelimited values in positional slots are read and
/// written by the rule of a file of 0.13 and earlier when `legacy` was set
/// (its container marker is `VARVE`, see `crate::format::PositionalRule`),
/// and as before otherwise. The previous rule is restored when it drops, a
/// panic included, so scopes nest. Entering with `legacy` unset touches
/// nothing.
#[must_use]
pub(crate) struct PositionalRuleScope(Option<bool>);

impl PositionalRuleScope {
    #[inline(always)]
    pub(crate) fn enter(legacy: bool) -> Self {
        if legacy {
            Self(Some(enter_legacy_positional_rule()))
        } else {
            Self(None)
        }
    }
}

impl Drop for PositionalRuleScope {
    #[inline(always)]
    fn drop(&mut self) {
        if let Some(previous) = self.0 {
            LEGACY_POSITIONAL_RULE.with(|rule| rule.set(previous));
        }
    }
}

#[cold]
#[inline(never)]
fn enter_legacy_positional_rule() -> bool {
    LEGACY_POSITIONAL_RULE.with(|rule| rule.replace(true))
}

/// Encodes `value` in a positional slot: an element of a sequence, array or
/// tuple, a map key or value, an `Option`'s value, or a field of a fixed
/// block, where whatever follows is the next value.
///
/// A codec with an end of its own (every built-in one, and a fixed block of
/// them) is written as [`VarlitEncode::encode_varlit`] writes it. An
/// undelimited one ([`VarlitEncode::__VARLIT_UNDELIMITED`], a derived
/// variable block), whose decode reads to the end of its input, is written
/// behind a `u64` length, the framing a variable block's field already has,
/// so the slot is read back on a bounded input ([`decode_positional`]). The
/// choice is a constant of `T`: other codecs pay nothing for it.
///
/// Inside a `PositionalRuleScope` for a file of 0.13 and earlier it is
/// written without the length, as those files do.
#[doc(hidden)]
#[inline(always)]
pub fn encode_positional<T: VarlitEncode + ?Sized>(value: &T, encoder: &mut Encoder) -> Result<()> {
    if !T::__VARLIT_UNDELIMITED {
        return value.encode_varlit(encoder);
    }
    if legacy_positional_rule() {
        return encode_undelimited_legacy(value, encoder);
    }
    encode_length_prefixed(encoder, value)
}

/// [`encode_positional`] of an undelimited value by the rule of a file of
/// 0.13 and earlier: without its length, so it reads to the end of the
/// region it is in. The region must therefore end with it, which the encoder
/// checks when the region closes; 0.13.3 and later refuse the same values.
#[cold]
#[inline(never)]
fn encode_undelimited_legacy<T: VarlitEncode + ?Sized>(
    value: &T,
    encoder: &mut Encoder,
) -> Result<()> {
    value.encode_varlit(encoder)?;
    if encoder.undelimited_end == 0 {
        // A `Vec` never holds more than `isize::MAX` bytes, so this cannot
        // wrap.
        encoder.undelimited_end = encoder.output.len() + 1;
    }
    Ok(())
}

/// Decodes a value [`encode_positional`] wrote: an undelimited codec from
/// the bounded input its `u64` length names, through
/// [`Decoder::decode_nested`], and any other codec as
/// [`Decoder::decode_value`] does.
///
/// Inside a `PositionalRuleScope` for a file of 0.13 and earlier an
/// undelimited codec is read with no length in front, to the end of its
/// input, as those files were read.
#[doc(hidden)]
#[inline(always)]
pub fn decode_positional<T: VarlitDecode>(decoder: &mut Decoder<'_>) -> Result<T> {
    if !T::__VARLIT_UNDELIMITED || legacy_positional_rule() {
        return decoder.decode_value::<T>();
    }
    let bytes = decoder.read_positional_frame()?;
    decoder.decode_nested::<T>(bytes)
}

/// [`decode_positional`] into an existing value; see
/// [`Decoder::decode_value_into`].
#[doc(hidden)]
#[inline(always)]
pub fn decode_positional_into<T: VarlitDecode>(
    decoder: &mut Decoder<'_>,
    out: &mut T,
) -> Result<()> {
    if !T::__VARLIT_UNDELIMITED || legacy_positional_rule() {
        return decoder.decode_value_into(out);
    }
    let bytes = decoder.read_positional_frame()?;
    decoder.decode_nested_into(bytes, out)
}

/// Reads the header of one variable field and leaves the decoder at its payload.
///
/// Fails when the flags are not zero, the wire type is unknown, the payload is longer than
/// the remaining input, or the field id is zero or was already read by this decoder.
pub fn read_field_header(decoder: &mut Decoder<'_>) -> Result<FieldHeader> {
    let field_id = decoder.read_u32()?;
    let wire_type = decoder.read_u16()?;
    let flags = decoder.read_u16()?;
    let payload_len = decoder.read_u64()?;
    if flags != 0 {
        return Err(Error::InvalidCanonicalEncoding(
            "variable field flags must be zero",
        ));
    }
    let wire_type =
        WireType::from_u16(wire_type).ok_or_else(|| Error::UnknownWireType(wire_type))?;
    let payload_len_usize: usize =
        usize::try_from(payload_len).map_err(|_| Error::LengthOverflow { value: payload_len })?;
    if payload_len_usize > decoder.remaining() {
        return Err(Error::UnexpectedEof);
    }
    decoder.note_field_id(field_id)?;
    Ok(FieldHeader {
        field_id,
        wire_type,
        payload_len,
    })
}

/// Encodes `value` into a new vector in `endian` order.
///
/// Fails with the error the value's encoder returns or the encoder recorded.
pub fn encode_to_vec<T: VarlitEncode>(value: &T, endian: Endian) -> Result<Vec<u8>> {
    let mut encoder = Encoder::new_limited(endian, u64::MAX, "encoded payload");
    value.encode_varlit(&mut encoder)?;
    encoder.try_into_inner()
}

/// Encodes `value` limited to `max_len` bytes, by the positional rule of
/// a file of 0.13 and earlier when `legacy_positional` is set (see
/// [`encode_positional`]).
pub(crate) fn encode_to_vec_limited<T: VarlitEncode>(
    value: &T,
    endian: Endian,
    max_len: u64,
    resource: &'static str,
    legacy_positional: bool,
) -> Result<Vec<u8>> {
    let _rule = PositionalRuleScope::enter(legacy_positional);
    let mut encoder = Encoder::new_limited(endian, max_len, resource);
    value.encode_varlit(&mut encoder)?;
    encoder.try_into_inner()
}

/// [`encode_to_vec_limited`] into a caller-owned buffer.
///
/// `buffer` is restored on every path, including the error one.
pub(crate) fn encode_into_limited<T: VarlitEncode>(
    value: &T,
    endian: Endian,
    max_len: u64,
    resource: &'static str,
    buffer: &mut Vec<u8>,
    legacy_positional: bool,
) -> Result<()> {
    let _rule = PositionalRuleScope::enter(legacy_positional);
    let mut encoder =
        Encoder::new_limited_with_buffer(endian, max_len, resource, std::mem::take(buffer));
    let encoded = value.encode_varlit(&mut encoder);
    let (output, finished) = encoder.into_buffer_and_result();
    *buffer = output;
    encoded.and(finished)
}

/// [`decode_from_slice`] into an existing value; see [`Decoder::decode_value_into`].
pub fn decode_from_slice_into<T: VarlitDecode>(
    bytes: &[u8],
    endian: Endian,
    out: &mut T,
) -> Result<()> {
    let mut decoder = Decoder::new(bytes, endian);
    decoder.decode_complete_into(out)
}

/// Decodes one `T` from `bytes`, which must hold exactly one value, with
/// [`Decoder::STANDARD_MATERIALIZATION_LIMIT`]; see [`Decoder::decode_from_slice_limited`].
pub fn decode_from_slice<T: VarlitDecode>(bytes: &[u8], endian: Endian) -> Result<T> {
    Decoder::decode_from_slice_limited(bytes, endian, Decoder::STANDARD_MATERIALIZATION_LIMIT)
}

#[cfg(test)]
mod tests;

#[cfg(kani)]
#[path = "verification/decoder.rs"]
mod resource_proofs;

#[cfg(kani)]
#[path = "verification/decoder_callers.rs"]
pub(crate) mod caller_proofs;

include!("codec/decoder.rs");
include!("codec/scalars.rs");
include!("codec/containers.rs");
include!("codec/sequences.rs");
include!("codec/test_mods.rs");

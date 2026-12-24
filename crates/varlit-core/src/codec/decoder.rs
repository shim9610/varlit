// The decoder: reading fields and values from a byte slice.

// Included by `codec.rs`, whose module it shares.

/// Reads values in a given byte order from a byte slice. Bytes that decoded values own are charged
/// against a materialization limit, 1 GiB unless given.
#[derive(Debug)]
pub struct Decoder<'a> {
    endian: Endian,
    input: &'a [u8],
    position: usize,
    small_field_ids: u64,
    large_field_ids: Option<HashSet<u32>>,
    materialization_limit: u64,
    materialization_remaining: u64,
    // A short-lived borrow makes an active callback frame unforgeable by safe
    // custom codecs, including whole-value replacement with a fresh Decoder.
    callback_scope: Option<&'a u8>,
}

// Sealed static adapters keep every extensible trait call inside the checked
// boundary and let the compiler inline builtin codecs without an FnOnce shim.
trait DecoderCallback {
    /// What the adapter is handed besides the frame: nothing for a value
    /// decode, the caller's destination for an in-place decode.
    type Input;
    type Output;
    const BUILTIN: bool;
    const CALLBACK_FREE: bool;
    fn call(input: Self::Input, decoder: &mut Decoder<'_>) -> Result<Self::Output>;
}
struct ValueCallback<T>(std::marker::PhantomData<T>);
struct ArrayCallback<T, const N: usize>(std::marker::PhantomData<T>);
struct IntoCallback<'o, T>(std::marker::PhantomData<&'o mut T>);
impl<T: VarlitDecode> DecoderCallback for ValueCallback<T> {
    type Input = ();
    type Output = T;
    const BUILTIN: bool = T::__VARLIT_BUILTIN.is_some();
    const CALLBACK_FREE: bool = matches!(
        T::__VARLIT_BUILTIN,
        Some(BuiltinCodec {
            callback_free: true,
            ..
        })
    );
    #[inline(always)]
    fn call((): (), decoder: &mut Decoder<'_>) -> Result<T> {
        T::decode_varlit(decoder)
    }
}
impl<T: VarlitDecode, const N: usize> DecoderCallback for ArrayCallback<T, N> {
    type Input = ();
    type Output = [T; N];
    const BUILTIN: bool = T::__VARLIT_BUILTIN.is_some();
    const CALLBACK_FREE: bool = matches!(
        T::__VARLIT_BUILTIN,
        Some(BuiltinCodec {
            callback_free: true,
            ..
        })
    );
    #[inline(always)]
    fn call((): (), decoder: &mut Decoder<'_>) -> Result<[T; N]> {
        T::decode_array(decoder)
    }
}
impl<'o, T: VarlitDecode> DecoderCallback for IntoCallback<'o, T> {
    type Input = &'o mut T;
    type Output = ();
    const BUILTIN: bool = T::__VARLIT_BUILTIN.is_some();
    const CALLBACK_FREE: bool = matches!(
        T::__VARLIT_BUILTIN,
        Some(BuiltinCodec {
            callback_free: true,
            ..
        })
    );
    #[inline(always)]
    fn call(out: &'o mut T, decoder: &mut Decoder<'_>) -> Result<()> {
        T::decode_varlit_into(out, decoder)
    }
}

/// Which part of a keyed-storage record a decode fills: its key fields from
/// the stored key, the other fields from the stored value, or the other
/// fields with the key fields taken from a key the caller holds.
#[derive(Clone, Copy)]
pub(crate) enum KeyedPart<'k, K> {
    Key,
    ValueFields,
    Value(&'k K),
}
struct KeyedCallback<'o, 'k, T: crate::VarlitKeyedBlock>(
    std::marker::PhantomData<(&'o mut T, &'k T::Key)>,
);
impl<'o, 'k, T: crate::VarlitKeyedBlock> DecoderCallback for KeyedCallback<'o, 'k, T> {
    type Input = (&'o mut T, KeyedPart<'k, T::Key>);
    type Output = ();
    const BUILTIN: bool = false;
    const CALLBACK_FREE: bool = false;
    fn call((out, part): Self::Input, decoder: &mut Decoder<'_>) -> Result<()> {
        match part {
            KeyedPart::Key => T::__varlit_decode_key_into(out, decoder),
            KeyedPart::ValueFields => T::__varlit_decode_value_fields_into(out, decoder),
            KeyedPart::Value(key) => T::__varlit_decode_value_into(key, out, decoder),
        }
    }
}

// Nested checked calls already have a short-lived, unforgeable frame borrow.
// Reuse that decoder instead of moving its field-id set at every scalar call.
struct CallbackGuard<'d, 'i> {
    decoder: &'d mut Decoder<'i>,
    input: &'i [u8],
    endian: Endian,
    limit: u64,
    scope: Option<&'i u8>,
}
impl Drop for CallbackGuard<'_, '_> {
    #[inline]
    fn drop(&mut self) {
        *self.decoder = Decoder {
            input: self.input,
            endian: self.endian,
            materialization_limit: self.limit,
            callback_scope: self.scope,
            position: self.input.len(),
            materialization_remaining: 0,
            small_field_ids: 0,
            large_field_ids: None,
        };
    }
}

impl<'a> Decoder<'a> {
    /// Default cap, in bytes (1 GiB), on what the values decoded by one decoder may own.
    pub const STANDARD_MATERIALIZATION_LIMIT: u64 = 1024 * 1024 * 1024;

    /// Creates a decoder at the start of `input` with [`Self::STANDARD_MATERIALIZATION_LIMIT`].
    #[inline]
    pub fn new(input: &'a [u8], endian: Endian) -> Self {
        Self::new_limited(input, endian, Self::STANDARD_MATERIALIZATION_LIMIT)
    }

    /// Creates a decoder at the start of `input` whose decoded values may own at most
    /// `materialization_limit` bytes.
    #[inline]
    pub fn new_limited(input: &'a [u8], endian: Endian, materialization_limit: u64) -> Self {
        Self {
            endian,
            input,
            position: 0,
            small_field_ids: 0,
            large_field_ids: None,
            materialization_limit,
            materialization_remaining: materialization_limit,
            callback_scope: None,
        }
    }

    /// Decodes one `T` from `input` under `materialization_limit`.
    ///
    /// Fails with [`Error::TrailingBytes`] when input remains after the value, and with the
    /// error the value's decoder returns.
    #[inline(always)]
    pub fn decode_from_slice_limited<T: VarlitDecode>(
        input: &'a [u8],
        endian: Endian,
        materialization_limit: u64,
    ) -> Result<T> {
        let mut decoder = Self::new_limited(input, endian, materialization_limit);
        decoder.decode_complete()
    }

    /// [`Self::decode_from_slice_limited`] with a budget shared across calls: the limit is
    /// `*materialization_remaining`, which is set to what the decode left. A decode that panics
    /// leaves it at zero.
    pub fn decode_from_slice_accounted<T: VarlitDecode>(
        input: &'a [u8],
        endian: Endian,
        materialization_remaining: &mut u64,
    ) -> Result<T> {
        let mut decoder = Self::new_limited(input, endian, *materialization_remaining);
        // A panicking callback cannot refund previously charged work.
        *materialization_remaining = 0;
        let result = decoder.decode_complete();
        *materialization_remaining = decoder.materialization_remaining;
        result
    }

    /// [`Self::decode_from_slice_limited`] into an existing value; see
    /// [`Self::decode_value_into`].
    pub fn decode_from_slice_limited_into<T: VarlitDecode>(
        input: &'a [u8],
        endian: Endian,
        materialization_limit: u64,
        out: &mut T,
    ) -> Result<()> {
        let mut decoder = Self::new_limited(input, endian, materialization_limit);
        decoder.decode_complete_into(out)
    }

    /// [`Self::decode_from_slice_accounted`] into an existing value.
    pub fn decode_from_slice_accounted_into<T: VarlitDecode>(
        input: &'a [u8],
        endian: Endian,
        materialization_remaining: &mut u64,
        out: &mut T,
    ) -> Result<()> {
        let mut decoder = Self::new_limited(input, endian, *materialization_remaining);
        // A panicking callback cannot refund previously charged work.
        *materialization_remaining = 0;
        let result = decoder.decode_complete_into(out);
        *materialization_remaining = decoder.materialization_remaining;
        result
    }

    /// [`Self::decode_from_slice_accounted_into`] for a part of a
    /// keyed-storage record (see [`KeyedPart`]): all of `input` decodes into
    /// `out` through the checked callback boundary.
    pub(crate) fn decode_keyed_accounted_into<T: crate::VarlitKeyedBlock>(
        input: &'a [u8],
        endian: Endian,
        materialization_remaining: &mut u64,
        out: &mut T,
        part: KeyedPart<'_, T::Key>,
    ) -> Result<()> {
        let mut decoder = Self::new_limited(input, endian, *materialization_remaining);
        // A panicking callback cannot refund previously charged work.
        *materialization_remaining = 0;
        let result = decoder.with_callback::<KeyedCallback<'_, '_, T>>((out, part));
        *materialization_remaining = decoder.materialization_remaining;
        result?;
        if decoder.remaining() != 0 {
            return Err(Error::TrailingBytes {
                remaining: decoder.remaining(),
            });
        }
        Ok(())
    }

    /// Returns the byte order used for multi-byte values.
    pub fn endian(&self) -> Endian {
        self.endian
    }

    /// Returns the number of unread input bytes.
    pub fn remaining(&self) -> usize {
        self.input.len().saturating_sub(self.position)
    }

    /// Returns how many more bytes decoded values may own before the limit is reached.
    pub fn materialization_remaining(&self) -> u64 {
        self.materialization_remaining
    }

    /// Decodes one `T` from `input`, which must hold exactly one value, in this decoder's byte
    /// order. What the value owns is charged against this decoder's remaining materialization
    /// budget.
    pub fn decode_nested<T: VarlitDecode>(&mut self, input: &[u8]) -> Result<T> {
        let mut nested = Decoder::new_limited(input, self.endian, self.materialization_remaining);
        self.materialization_remaining = 0;
        let result = nested.decode_complete();
        self.materialization_remaining = nested.materialization_remaining;
        result
    }

    /// [`Self::decode_nested`] into an existing value; see
    /// [`Self::decode_value_into`].
    pub fn decode_nested_into<T: VarlitDecode>(&mut self, input: &[u8], out: &mut T) -> Result<()> {
        let mut nested = Decoder::new_limited(input, self.endian, self.materialization_remaining);
        self.materialization_remaining = 0;
        let result = nested.decode_complete_into(out);
        self.materialization_remaining = nested.materialization_remaining;
        result
    }

    /// Deducts `bytes` from the remaining materialization budget.
    ///
    /// Fails with [`Error::LimitExceeded`] naming `resource` when fewer than `bytes` remain; the
    /// budget is then unchanged.
    #[inline]
    pub fn charge_materialization(&mut self, bytes: u64, resource: &'static str) -> Result<()> {
        if let Some(next) = crate::decode_state::charge(self.materialization_remaining, bytes) {
            self.materialization_remaining = next;
            return Ok(());
        }
        let consumed = self
            .materialization_limit
            .checked_sub(self.materialization_remaining)
            .ok_or_else(|| Error::ResourceArithmeticOverflow { resource })?;
        let actual = consumed
            .checked_add(bytes)
            .ok_or_else(|| Error::ResourceArithmeticOverflow { resource })?;
        Err(Error::LimitExceeded {
            resource,
            actual,
            limit: self.materialization_limit,
        })
    }

    /// Decode one value while preserving this decoder's input and budget authority.
    ///
    /// Custom codecs should use this method when composing other codecs. A codec
    /// that returns with a fresh decoder or violates its cursor/budget boundary
    /// is rejected. Completed charges survive errors. A callback panic or invalid
    /// replacement exhausts this frame's input and remaining budget.
    #[inline(always)]
    pub fn decode_value<T: VarlitDecode>(&mut self) -> Result<T> {
        self.with_callback::<ValueCallback<T>>(())
    }

    /// [`Self::decode_value`] into an existing value, reusing what it owns
    /// (vector and string capacity) where its codec supports that. Runs
    /// through the same checked frame, budget and validation. On error `out`
    /// is valid but its contents are unspecified.
    #[inline(always)]
    pub fn decode_value_into<T: VarlitDecode>(&mut self, out: &mut T) -> Result<()> {
        self.with_callback::<IntoCallback<'_, T>>(out)
    }

    #[inline(always)]
    fn with_callback<C: DecoderCallback>(&mut self, input: C::Input) -> Result<C::Output> {
        if C::CALLBACK_FREE || (C::BUILTIN && self.callback_scope.is_some()) {
            return C::call(input, self);
        }
        if self.callback_scope.is_some() {
            return self.with_existing_callback::<C>(input);
        }
        let scope = 0u8;
        let start = self.position;
        let before = self.materialization_remaining;
        // Borrow input only for this call. An active frame cannot be retained
        // in a 'static slot and reused to forge a later invocation's authority.
        let mut frame = Decoder {
            endian: self.endian,
            input: self.input,
            position: start,
            small_field_ids: self.small_field_ids,
            large_field_ids: self.large_field_ids.take(),
            materialization_limit: self.materialization_limit,
            materialization_remaining: before,
            callback_scope: Some(&scope),
        };
        // Establish the safe unwind/rejection state before invoking user code.
        self.position = self.input.len();
        self.materialization_remaining = 0;
        let result = C::call(input, &mut frame);
        let linked = frame
            .callback_scope
            .is_some_and(|actual| std::ptr::eq(actual, &scope))
            && std::ptr::eq(frame.input, self.input)
            && frame.endian as u8 == self.endian as u8
            && frame.materialization_limit == self.materialization_limit;
        if !crate::decode_state::callback_exit(
            linked,
            start,
            frame.position,
            self.input.len(),
            before,
            frame.materialization_remaining,
        ) {
            // Preserve a callback error rather than destroying and replacing
            // it. Successful values are released before rejecting the frame.
            return match result {
                Err(error) => Err(error),
                Ok(_value) => Err(Error::InvalidCanonicalEncoding(
                    "codec replaced or invalidated decoder state",
                )),
            };
        }
        self.position = frame.position;
        self.materialization_remaining = frame.materialization_remaining;
        self.small_field_ids = frame.small_field_ids;
        self.large_field_ids = frame.large_field_ids.take();
        result
    }

    #[inline(always)]
    fn with_existing_callback<C: DecoderCallback>(
        &mut self,
        destination: C::Input,
    ) -> Result<C::Output> {
        let input = self.input;
        let endian = self.endian;
        let limit = self.materialization_limit;
        let scope = self.callback_scope;
        let guard = CallbackGuard {
            decoder: self,
            input,
            endian,
            limit,
            scope,
        };
        let result = C::call(destination, guard.decoder);
        // All safe methods preserve the numeric invariant and immutable frame
        // fields; the MIR closure gate covers every writer. Fresh replacement
        // cannot reproduce the private, short-lived scope borrow.
        if !crate::decode_state::same_scope(scope, guard.decoder.callback_scope) {
            return match result {
                Err(error) => Err(error),
                Ok(_value) => Err(Error::InvalidCanonicalEncoding(
                    "codec replaced or invalidated decoder state",
                )),
            };
        }
        // The guard owns only borrows/scalars. On successful admission its
        // rollback is unnecessary; forgetting it releases no owned resource.
        std::mem::forget(guard);
        result
    }

    #[inline(always)]
    fn decode_complete_into<T: VarlitDecode>(&mut self, out: &mut T) -> Result<()> {
        self.decode_value_into(out)?;
        if self.remaining() != 0 {
            return Err(Error::TrailingBytes {
                remaining: self.remaining(),
            });
        }
        Ok(())
    }

    #[inline(always)]
    fn decode_complete<T: VarlitDecode>(&mut self) -> Result<T> {
        let value = self.decode_value::<T>()?;
        if self.remaining() != 0 {
            return Err(Error::TrailingBytes {
                remaining: self.remaining(),
            });
        }
        Ok(value)
    }

    /// Returns the next `len` input bytes as a borrowed slice and advances past them.
    ///
    /// Fails with [`Error::UnexpectedEof`] when fewer than `len` bytes remain.
    #[inline]
    pub fn read_exact(&mut self, len: usize) -> Result<&'a [u8]> {
        let end = crate::decode_state::read_end(self.position, len, self.input.len())
            .ok_or_else(|| Error::UnexpectedEof)?;
        let bytes = &self.input[self.position..end];
        self.position = end;
        Ok(bytes)
    }

    /// Reads one byte. Fails with [`Error::UnexpectedEof`] at the end of the input.
    #[inline]
    pub fn read_u8(&mut self) -> Result<u8> {
        Ok(self.read_exact(1)?[0])
    }

    /// Reads a `u16` in the decoder's byte order; fails as [`Self::read_exact`] does.
    #[inline]
    pub fn read_u16(&mut self) -> Result<u16> {
        let mut bytes = [0; 2];
        bytes.copy_from_slice(self.read_exact(2)?);
        Ok(match self.endian {
            Endian::Little => u16::from_le_bytes(bytes),
            Endian::Big => u16::from_be_bytes(bytes),
        })
    }

    /// Reads a `u32` in the decoder's byte order; fails as [`Self::read_exact`] does.
    #[inline]
    pub fn read_u32(&mut self) -> Result<u32> {
        let mut bytes = [0; 4];
        bytes.copy_from_slice(self.read_exact(4)?);
        Ok(match self.endian {
            Endian::Little => u32::from_le_bytes(bytes),
            Endian::Big => u32::from_be_bytes(bytes),
        })
    }

    /// Reads a `u64` in the decoder's byte order; fails as [`Self::read_exact`] does.
    #[inline]
    pub fn read_u64(&mut self) -> Result<u64> {
        let mut bytes = [0; 8];
        bytes.copy_from_slice(self.read_exact(8)?);
        Ok(match self.endian {
            Endian::Little => u64::from_le_bytes(bytes),
            Endian::Big => u64::from_be_bytes(bytes),
        })
    }

    /// Reads a `u128` in the decoder's byte order; fails as [`Self::read_exact`] does.
    #[inline]
    pub fn read_u128(&mut self) -> Result<u128> {
        let mut bytes = [0; 16];
        bytes.copy_from_slice(self.read_exact(16)?);
        Ok(match self.endian {
            Endian::Little => u128::from_le_bytes(bytes),
            Endian::Big => u128::from_be_bytes(bytes),
        })
    }

    /// Consumes `count` fixed-width elements as one input slice.
    ///
    /// Callers run [`Self::preflight_count`] first, which already bounds
    /// `count` by the remaining input and charges the materialization budget;
    /// this only performs the bounds-checked read.
    fn read_fixed_run(
        &mut self,
        count: usize,
        width: usize,
        resource: &'static str,
    ) -> Result<&'a [u8]> {
        let bytes = count
            .checked_mul(width)
            .ok_or_else(|| Error::ResourceArithmeticOverflow { resource })?;
        self.read_exact(bytes)
    }

    /// The bounded input of one length-prefixed positional slot (see
    /// [`decode_positional`]): a `u64` length, then that many bytes.
    #[inline]
    fn read_positional_frame(&mut self) -> Result<&'a [u8]> {
        let len = self.read_len()?;
        self.read_exact(len)
    }

    /// Reads a `u64` length and converts it to `usize`.
    ///
    /// Fails with [`Error::LengthOverflow`] when it does not fit, and as [`Self::read_u64`] does.
    pub fn read_len(&mut self) -> Result<usize> {
        let value = self.read_u64()?;
        usize::try_from(value).map_err(|_| Error::LengthOverflow { value })
    }

    fn preflight_count(
        &mut self,
        len: usize,
        minimum_wire_bytes: usize,
        materialized_entry_bytes: usize,
        resource: &'static str,
    ) -> Result<()> {
        if minimum_wire_bytes != 0 && len > self.remaining() / minimum_wire_bytes {
            return Err(Error::UnexpectedEof);
        }
        if minimum_wire_bytes == 0
            && u64::try_from(len).unwrap_or(u64::MAX) > self.materialization_remaining
        {
            return Err(Error::InvalidCanonicalEncoding(
                "collection count cannot make bounded input progress",
            ));
        }
        let charged_entry_bytes = materialized_entry_bytes.max(1);
        let bytes = len
            .checked_mul(charged_entry_bytes)
            .ok_or_else(|| Error::ResourceArithmeticOverflow { resource })?;
        self.charge_materialization(
            u64::try_from(bytes).map_err(|_| Error::ResourceArithmeticOverflow { resource })?,
            resource,
        )
    }

    /// Wire-length screen shared by both map codecs.
    ///
    /// Returns the declared count unchanged once the remaining input could
    /// physically carry it; the caller then charges its own materialization
    /// model on top.
    fn screen_map_wire_length<K: VarlitDecode, V: VarlitDecode>(
        &self,
        len: usize,
        resource: &'static str,
    ) -> Result<()> {
        let key_bytes = minimum_wire_size(K::WIRE_TYPE);
        let entry_bytes = key_bytes.saturating_add(minimum_wire_size(V::WIRE_TYPE));
        let minimum_wire_bytes = len
            .checked_mul(entry_bytes)
            .ok_or_else(|| Error::ResourceArithmeticOverflow { resource })?;
        if minimum_wire_bytes > self.remaining() {
            return Err(Error::UnexpectedEof);
        }
        Ok(())
    }

    /// Preflight for a node-per-entry map (`BTreeMap`), whose storage really is
    /// driven by the entries it has already accepted.
    ///
    /// the charge used to be `len * size_of::<(K, V)>()`, which
    /// treats a `BTreeMap` as if it stored entries packed end to end. It does
    /// not. A std B-tree node carries a fixed-capacity array - it allocates
    /// room for `2B - 1 = 11` entries whatever its fill - behind a header
    /// (parent pointer, parent index, length), and internal nodes additionally
    /// carry `2B = 12` child pointers. A node is only guaranteed to hold
    /// `B - 1 = 5` entries, so per *live* entry the array alone can cost
    /// `11/5 = 2.2x` the naive model before any header is counted.
    ///
    /// The model below is deliberately an over-estimate, not a measurement:
    /// [`BTREE_ENTRY_SLOT_FACTOR`] covers the fixed-capacity array at minimum
    /// fill plus the internal-node fan-out, and [`BTREE_ENTRY_HEADER_BYTES`]
    /// covers node headers and child pointers amortised over the same minimum
    /// fill. `size_of::<(K, V)>()` is itself an upper bound on the two
    /// separate `K` and `V` arrays a node really holds. This charge is smaller
    /// than the hash-table charge in relative terms because a `BTreeMap` only
    /// grows per *accepted* entry, so the input must already carry at least
    /// one wire byte per entry.
    fn preflight_map_count<K: VarlitDecode, V: VarlitDecode>(
        &mut self,
        len: usize,
        resource: &'static str,
    ) -> Result<()> {
        self.screen_map_wire_length::<K, V>(len, resource)?;
        let entry_bytes = size_of::<(K, V)>()
            .max(1)
            .checked_mul(BTREE_ENTRY_SLOT_FACTOR)
            .and_then(|slots| slots.checked_add(BTREE_ENTRY_HEADER_BYTES))
            .ok_or_else(|| Error::ResourceArithmeticOverflow { resource })?;
        self.preflight_count(len, 0, entry_bytes, resource)
    }

    /// Preflight for an open-addressed hash table (`HashMap`), whose storage is
    /// driven by the *declared* count long before any entry is validated
    ///
    ///
    /// `preflight_count` floors a zero-byte entry at a one-byte charge, which
    /// is a wild under-estimate for a hash table: a `HashMap<(), ()>` pays a
    /// control byte per bucket and rounds the bucket count up to a power of
    /// two, so a one-byte-per-entry charge let the standard 1 GiB budget admit
    /// close to one billion declared entries and hand `try_reserve` a
    /// multi-gigabyte table. Charge [`hash_table_reservation_bytes`] instead,
    /// which over-approximates what hashbrown actually allocates.
    fn preflight_hash_map_count<K: VarlitDecode, V: VarlitDecode>(
        &mut self,
        len: usize,
        resource: &'static str,
    ) -> Result<()> {
        self.screen_map_wire_length::<K, V>(len, resource)?;
        // Preserved from `preflight_count`: a count that no amount of bounded
        // input can make progress against is a canonical-encoding fault, not a
        // budget fault, and rejecting it here keeps hostile `u64::MAX` counts
        // out of the arithmetic below.
        if u64::try_from(len).unwrap_or(u64::MAX) > self.materialization_remaining {
            return Err(Error::InvalidCanonicalEncoding(
                "collection count cannot make bounded input progress",
            ));
        }
        // Growth retains the old table until the new table is populated. Both
        // allocations fit the final-count bound individually. Charge two tables
        // when the declared count can exceed the upfront reservation. Payload charges remain separate.
        let bytes =
            hash_map_decode_reservation_bytes::<(K, V)>(len).ok_or_else(|| Error::LimitExceeded {
                resource,
                actual: u64::MAX,
                limit: self.materialization_limit,
            })?;
        self.charge_materialization(bytes, resource)
    }

    fn note_field_id(&mut self, field_id: u32) -> Result<()> {
        if field_id == 0 {
            return Err(Error::InvalidCanonicalEncoding(
                "variable field id must be nonzero",
            ));
        }
        if field_id < u64::BITS {
            let mask = 1u64 << field_id;
            if self.small_field_ids & mask != 0 {
                return Err(Error::InvalidCanonicalEncoding("duplicate variable field"));
            }
            self.small_field_ids |= mask;
            return Ok(());
        }

        if self
            .large_field_ids
            .as_ref()
            .is_some_and(|field_ids| field_ids.contains(&field_id))
        {
            return Err(Error::InvalidCanonicalEncoding("duplicate variable field"));
        }
        // every other decoder-owned container charges the
        // materialization budget before it reserves. Duplicate detection for
        // ids above the small-id mask is the one decoder-owned set whose
        // growth is driven purely by attacker-chosen field ids, so charge
        // before reserving rather than after.
        let count = self.large_field_ids.as_ref().map_or(0, HashSet::len);
        let bound = |count| {
            hash_table_reservation_bytes::<u32>(count)
                .and_then(|bytes| bytes.checked_mul(2))
                .ok_or_else(|| Error::ResourceArithmeticOverflow {
                    resource: "variable field ids",
                })
        };
        // Cover both old and new tables during a rehash, including power-of-two
        // capacity rounding and control bytes. Charge only the bound's growth.
        let charge = bound(
            count
                .checked_add(1)
                .ok_or_else(|| Error::ResourceArithmeticOverflow {
                    resource: "variable field ids",
                })?,
        )? - bound(count)?;
        self.charge_materialization(charge, "variable field ids")?;
        let field_ids = self.large_field_ids.get_or_insert_with(HashSet::new);
        let requested = u64::try_from(field_ids.len())
            .unwrap_or(u64::MAX)
            .saturating_add(1)
            .saturating_mul(4);
        field_ids
            .try_reserve(1)
            .map_err(|_| Error::AllocationFailed {
                resource: "variable field ids",
                requested,
            })?;
        field_ids.insert(field_id);
        Ok(())
    }
}

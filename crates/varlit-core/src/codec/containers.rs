// Codecs of bytes, strings, options, arrays and maps.

// Included by `codec.rs`, whose module it shares.

impl VarlitEncode for Vec<u8> {
    const WIRE_TYPE: WireType = WireType::Bytes;
    const SCHEMA_ID: u64 = leaf_schema_id(b"bytes");

    fn encode_varlit(&self, encoder: &mut Encoder) -> Result<()> {
        encoder.write_u64(self.len() as u64);
        encoder.write_all(self);
        Ok(())
    }
}

impl VarlitDecode for Vec<u8> {
    const __VARLIT_BUILTIN: Option<BuiltinCodec<Self>> = Some(BuiltinCodec {
        invariant: std::marker::PhantomData,
        callback_free: true,
    });
    const __VARLIT_BULK: Option<BulkCodec<Self>> = Some(BulkCodec {
        width: 1,
        resource: "byte vector",
        fill: |out, field| fill_bytes_from_storage(out, field, "byte vector"),
    });
    const WIRE_TYPE: WireType = WireType::Bytes;
    const SCHEMA_ID: u64 = leaf_schema_id(b"bytes");

    #[inline]
    fn decode_varlit(decoder: &mut Decoder<'_>) -> Result<Self> {
        let mut value = Vec::new();
        fill_bytes(decoder, &mut value, "byte vector")?;
        Ok(value)
    }

    #[inline]
    fn decode_varlit_into(out: &mut Self, decoder: &mut Decoder<'_>) -> Result<()> {
        fill_bytes(decoder, out, "byte vector")
    }
}

/// Length-prefixed bytes into `out`, reusing its capacity: input bound and
/// budget charge before any reservation.
#[inline]
fn fill_bytes(decoder: &mut Decoder<'_>, out: &mut Vec<u8>, resource: &'static str) -> Result<()> {
    let len = decoder.read_len()?;
    if len > decoder.remaining() {
        return Err(Error::UnexpectedEof);
    }
    decoder.charge_materialization(len as u64, resource)?;
    let bytes = decoder.read_exact(len)?;
    out.clear();
    if out.capacity() < len {
        // Growing would copy contents that are being replaced; free the old
        // block first so the two are never live together.
        *out = Vec::new();
    }
    out.try_reserve_exact(len)
        .map_err(|_| Error::AllocationFailed {
            resource,
            requested: len as u64,
        })?;
    out.extend_from_slice(bytes);
    Ok(())
}

impl VarlitEncode for String {
    const WIRE_TYPE: WireType = WireType::String;
    const SCHEMA_ID: u64 = leaf_schema_id(b"string");

    fn encode_varlit(&self, encoder: &mut Encoder) -> Result<()> {
        encoder.write_u64(self.len() as u64);
        encoder.write_all(self.as_bytes());
        Ok(())
    }
}

impl VarlitDecode for String {
    const __VARLIT_BUILTIN: Option<BuiltinCodec<Self>> = Some(BuiltinCodec {
        invariant: std::marker::PhantomData,
        callback_free: true,
    });
    const __VARLIT_BULK: Option<BulkCodec<Self>> = Some(BulkCodec {
        width: 1,
        resource: "string",
        fill: fill_string_from_storage,
    });
    const WIRE_TYPE: WireType = WireType::String;
    const SCHEMA_ID: u64 = leaf_schema_id(b"string");

    #[inline]
    fn decode_varlit(decoder: &mut Decoder<'_>) -> Result<Self> {
        let len = decoder.read_len()?;
        if len > decoder.remaining() {
            return Err(Error::UnexpectedEof);
        }
        decoder.charge_materialization(len as u64, "string")?;
        let bytes = decoder.read_exact(len)?;
        let mut value = Vec::new();
        value
            .try_reserve_exact(len)
            .map_err(|_| Error::AllocationFailed {
                resource: "string",
                requested: len as u64,
            })?;
        value.extend_from_slice(bytes);
        String::from_utf8(value).map_err(|_| Error::InvalidUtf8)
    }

    #[inline]
    fn decode_varlit_into(out: &mut Self, decoder: &mut Decoder<'_>) -> Result<()> {
        let len = decoder.read_len()?;
        if len > decoder.remaining() {
            return Err(Error::UnexpectedEof);
        }
        decoder.charge_materialization(len as u64, "string")?;
        let text = std::str::from_utf8(decoder.read_exact(len)?).map_err(|_| Error::InvalidUtf8)?;
        out.clear();
        if out.capacity() < len {
            // As for byte vectors: never hold the replaced block and the new one.
            *out = String::new();
        }
        out.try_reserve_exact(len)
            .map_err(|_| Error::AllocationFailed {
                resource: "string",
                requested: len as u64,
            })?;
        out.push_str(text);
        Ok(())
    }
}

/// Encodes `values` back to back, as [`VarlitEncode::__varlit_encode_slice`]
/// would, when their codec is undelimited (see
/// [`VarlitEncode::__VARLIT_UNDELIMITED`]): the first one reads to the end of
/// its region, so the value is refused as soon as a later one writes a byte.
fn encode_undelimited_run<T: VarlitEncode>(values: &[T], encoder: &mut Encoder) -> Result<()> {
    let Some((first, rest)) = values.split_first() else {
        return Ok(());
    };
    first.encode_varlit(encoder)?;
    let mark = encoder.mark();
    for value in rest {
        value.encode_varlit(encoder)?;
        encoder.refuse_bytes_after_undelimited(mark)?;
    }
    Ok(())
}

/// Encodes map entries in order, key then value, refusing a map that writes a
/// byte after an undelimited key or value.
fn encode_map_entries<'m, K, V>(
    entries: impl Iterator<Item = (&'m K, &'m V)>,
    encoder: &mut Encoder,
) -> Result<()>
where
    K: VarlitEncode + 'm,
    V: VarlitEncode + 'm,
{
    let mut undelimited_at = None;
    for (key, value) in entries {
        key.encode_varlit(encoder)?;
        note_undelimited::<K>(encoder, &mut undelimited_at)?;
        value.encode_varlit(encoder)?;
        note_undelimited::<V>(encoder, &mut undelimited_at)?;
    }
    Ok(())
}

/// After one value of type `T` was written: refuses the bytes if an earlier
/// undelimited value is followed by any, and otherwise remembers where an
/// undelimited `T` ended.
fn note_undelimited<T: VarlitEncode>(
    encoder: &Encoder,
    undelimited_at: &mut Option<usize>,
) -> Result<()> {
    match *undelimited_at {
        Some(mark) => encoder.refuse_bytes_after_undelimited(mark),
        None => {
            if T::__VARLIT_UNDELIMITED {
                *undelimited_at = Some(encoder.mark());
            }
            Ok(())
        }
    }
}

impl<T> VarlitEncode for Option<T>
where
    T: VarlitEncode,
{
    const WIRE_TYPE: WireType = WireType::Nested;
    const SCHEMA_ID: u64 = container_schema_id(b"option", &[T::SCHEMA_ID]);
    // `Some` is the flag and then the value, so nothing follows the value.
    const __VARLIT_UNDELIMITED: bool = T::__VARLIT_UNDELIMITED;

    fn encode_varlit(&self, encoder: &mut Encoder) -> Result<()> {
        match self {
            Some(value) => {
                true.encode_varlit(encoder)?;
                value.encode_varlit(encoder)?;
            }
            None => {
                false.encode_varlit(encoder)?;
            }
        }
        Ok(())
    }
}

impl<T> VarlitDecode for Option<T>
where
    T: VarlitDecode,
{
    const __VARLIT_BUILTIN: Option<BuiltinCodec<Self>> = Some(BuiltinCodec {
        invariant: std::marker::PhantomData,
        callback_free: matches!(
            T::__VARLIT_BUILTIN,
            Some(BuiltinCodec {
                callback_free: true,
                ..
            })
        ),
    });
    const WIRE_TYPE: WireType = WireType::Nested;
    const SCHEMA_ID: u64 = container_schema_id(b"option", &[T::SCHEMA_ID]);

    #[inline]
    fn decode_varlit(decoder: &mut Decoder<'_>) -> Result<Self> {
        if decoder.decode_value::<bool>()? {
            Ok(Some(decoder.decode_value::<T>()?))
        } else {
            Ok(None)
        }
    }

    fn decode_varlit_into(out: &mut Self, decoder: &mut Decoder<'_>) -> Result<()> {
        if decoder.decode_value::<bool>()? {
            match out {
                Some(inner) => decoder.decode_value_into(inner)?,
                None => *out = Some(decoder.decode_value::<T>()?),
            }
        } else {
            *out = None;
        }
        Ok(())
    }
}

impl<T, const N: usize> VarlitEncode for [T; N]
where
    T: VarlitEncode,
{
    const WIRE_TYPE: WireType = WireType::Seq;
    const SCHEMA_ID: u64 = container_schema_id_with_arity(b"array", N as u64, &[T::SCHEMA_ID]);
    const __VARLIT_UNDELIMITED: bool = N > 0 && T::__VARLIT_UNDELIMITED;

    fn encode_varlit(&self, encoder: &mut Encoder) -> Result<()> {
        if T::__VARLIT_UNDELIMITED {
            return encode_undelimited_run(self, encoder);
        }
        T::__varlit_encode_slice(self, encoder)
    }
}

/// Ceiling, in bytes, on the transient `[Option<T>; N]` a fixed-array decode
/// may build on the stack.
///
/// Above it the decode keeps the fallible heap reservation it has always used.
/// A format author's declared array length must not be able to turn into an
/// unbounded stack frame: that would trade a bounded, fallible heap allocation
/// for an unbounded one that cannot be refused, which is the opposite of what
/// this crate's allocation discipline exists for.
const ARRAY_STACK_DECODE_BUDGET: usize = 16 * 1024;

/// Decodes `[T; N]` through a stack `[Option<T>; N]`, allocating nothing.
///
/// `#[inline(never)]` is load-bearing here, not a hint. The budget test in
/// `VarlitDecode::decode_array` is an ordinary runtime `if` over
/// const-foldable operands, so were this body inlined the `[Option<T>; N]` slot
/// would sit in that function's frame whichever branch runs — and a debug
/// build, which is how `cargo test` runs, folds nothing away. Kept as its own
/// non-inlinable function the slot exists only while this function is on the
/// stack, which for an above-budget array is never, in debug and release
/// alike.
///
/// `Option<T>` rather than `MaybeUninit<T>` is what keeps the crate's most
/// adversarially fuzzed surface free of `unsafe`: an early `?` drops the
/// partially filled array through its ordinary `Drop`, the initialised prefix
/// as `Some` and the rest as `None`.
#[inline(never)]
fn decode_array_on_stack<T, const N: usize>(decoder: &mut Decoder<'_>) -> Result<[T; N]>
where
    T: VarlitDecode,
{
    let mut slots: [Option<T>; N] = [const { None }; N];
    for slot in &mut slots {
        *slot = Some(decoder.decode_value::<T>()?);
    }
    Ok(slots.map(|value| value.expect("every array slot was filled by the loop above")))
}

// A byte array has no per-element validity or endian work. Resolve this via
// the actual u8 implementation (including aliases), never via a wire tag that
// a custom codec could also declare. Keep oversized stack frames out of the
// caller just as for the generic array helper.
#[inline(never)]
fn decode_byte_array_on_stack<const N: usize>(decoder: &mut Decoder<'_>) -> Result<[u8; N]> {
    decoder
        .read_exact(N)?
        .try_into()
        .map_err(|_| Error::UnexpectedEof)
}

/// `decode_array` for fixed-width scalars: the default array path's preflight,
/// one input read, and the same stack/heap split, without per-element calls.
fn decode_fixed_array<T: Copy, const W: usize, const N: usize>(
    decoder: &mut Decoder<'_>,
    zero: T,
    little: impl Fn([u8; W]) -> T,
    big: impl Fn([u8; W]) -> T,
) -> Result<[T; N]> {
    match decoder.endian() {
        Endian::Little => decode_fixed_array_with(decoder, zero, little),
        Endian::Big => decode_fixed_array_with(decoder, zero, big),
    }
}

/// [`decode_fixed_array`] for one byte order; `convert` is a concrete,
/// inlinable function so the element loop can be vectorized.
fn decode_fixed_array_with<T: Copy, const W: usize, const N: usize>(
    decoder: &mut Decoder<'_>,
    zero: T,
    convert: impl Fn([u8; W]) -> T,
) -> Result<[T; N]> {
    decoder.preflight_count(N, W, size_of::<T>(), "array")?;
    let bytes = decoder.read_fixed_run(N, W, "array")?;
    let (chunks, _) = bytes.as_chunks::<W>();
    // Same stack/heap boundary as the default `decode_array`, so a declared
    // array length that the default sends to the heap still goes there.
    if size_of::<Option<T>>().saturating_mul(N) <= ARRAY_STACK_DECODE_BUDGET {
        let mut out = [zero; N];
        for (slot, chunk) in out.iter_mut().zip(chunks) {
            *slot = convert(*chunk);
        }
        Ok(out)
    } else {
        let mut values = Vec::new();
        values
            .try_reserve_exact(N)
            .map_err(|_| Error::AllocationFailed {
                resource: "array",
                requested: allocation_request::<T>(N),
            })?;
        values.extend(chunks.iter().map(|chunk| convert(*chunk)));
        values.try_into().map_err(|_| Error::UnexpectedEof)
    }
}

/// Validates canonical booleans (0 or 1) for a run of bytes.
fn check_bool_bytes(bytes: &[u8]) -> Result<()> {
    if bytes.iter().any(|&byte| byte > 1) {
        return Err(Error::InvalidCanonicalEncoding(
            "boolean value must be 0 or 1",
        ));
    }
    Ok(())
}

/// Decodes `[T; N]` through one fallible heap reservation — the behaviour every
/// array decode had before the stack path, kept verbatim for arrays above
/// `ARRAY_STACK_DECODE_BUDGET`.
fn decode_array_on_heap<T, const N: usize>(decoder: &mut Decoder<'_>) -> Result<[T; N]>
where
    T: VarlitDecode,
{
    let mut values = Vec::new();
    values
        .try_reserve_exact(N)
        .map_err(|_| Error::AllocationFailed {
            resource: "array",
            requested: allocation_request::<T>(N),
        })?;
    for _ in 0..N {
        values.push(decoder.decode_value::<T>()?);
    }
    values.try_into().map_err(|_| Error::UnexpectedEof)
}

impl<T, const N: usize> VarlitDecode for [T; N]
where
    T: VarlitDecode,
{
    const __VARLIT_BUILTIN: Option<BuiltinCodec<Self>> = Some(BuiltinCodec {
        invariant: std::marker::PhantomData,
        callback_free: matches!(
            T::__VARLIT_BUILTIN,
            Some(BuiltinCodec {
                callback_free: true,
                ..
            })
        ),
    });
    const WIRE_TYPE: WireType = WireType::Seq;
    const SCHEMA_ID: u64 = container_schema_id_with_arity(b"array", N as u64, &[T::SCHEMA_ID]);

    #[inline]
    fn decode_varlit(decoder: &mut Decoder<'_>) -> Result<Self> {
        decoder.with_callback::<ArrayCallback<T, N>>(())
    }
}

impl<K, V> VarlitEncode for BTreeMap<K, V>
where
    K: VarlitEncode + Ord,
    V: VarlitEncode,
{
    const WIRE_TYPE: WireType = WireType::Nested;
    const SCHEMA_ID: u64 = container_schema_id(b"btreemap", &[K::SCHEMA_ID, V::SCHEMA_ID]);
    const __VARLIT_UNDELIMITED: bool = K::__VARLIT_UNDELIMITED || V::__VARLIT_UNDELIMITED;

    fn encode_varlit(&self, encoder: &mut Encoder) -> Result<()> {
        encoder.write_u64(self.len() as u64);
        encode_map_entries(self.iter(), encoder)
    }
}

impl<K, V> VarlitDecode for BTreeMap<K, V>
where
    K: VarlitDecode + Ord,
    V: VarlitDecode,
{
    const __VARLIT_BUILTIN: Option<BuiltinCodec<Self>> = Some(BuiltinCodec {
        invariant: std::marker::PhantomData,
        callback_free: matches!(
            K::__VARLIT_BUILTIN,
            Some(BuiltinCodec {
                callback_free: true,
                ..
            })
        ) && matches!(
            V::__VARLIT_BUILTIN,
            Some(BuiltinCodec {
                callback_free: true,
                ..
            })
        ),
    });
    const WIRE_TYPE: WireType = WireType::Nested;
    const SCHEMA_ID: u64 = container_schema_id(b"btreemap", &[K::SCHEMA_ID, V::SCHEMA_ID]);

    #[inline]
    fn decode_varlit(decoder: &mut Decoder<'_>) -> Result<Self> {
        let len = decoder.read_len()?;
        decoder.preflight_map_count::<K, V>(len, "BTreeMap entries")?;
        let mut values = BTreeMap::new();
        if len == 0 {
            return Ok(values);
        }

        let mut pending_key = decoder.decode_value::<K>()?;
        for _ in 1..len {
            let pending_value = decoder.decode_value::<V>()?;
            let next_key = decoder.decode_value::<K>()?;
            match pending_key.cmp(&next_key) {
                Ordering::Less => {}
                Ordering::Equal => {
                    return Err(Error::InvalidCanonicalEncoding("duplicate BTreeMap key"));
                }
                Ordering::Greater => {
                    return Err(Error::InvalidCanonicalEncoding(
                        "BTreeMap keys must be strictly increasing",
                    ));
                }
            }
            if values.insert(pending_key, pending_value).is_some() {
                return Err(Error::InvalidCanonicalEncoding("duplicate BTreeMap key"));
            }
            pending_key = next_key;
        }

        let pending_value = decoder.decode_value::<V>()?;
        if values.insert(pending_key, pending_value).is_some() {
            return Err(Error::InvalidCanonicalEncoding("duplicate BTreeMap key"));
        }
        Ok(values)
    }
}

impl<K, V> VarlitEncode for HashMap<K, V>
where
    K: VarlitEncode + Ord + Eq + Hash,
    V: VarlitEncode,
{
    const WIRE_TYPE: WireType = WireType::Nested;
    const SCHEMA_ID: u64 = container_schema_id(b"hashmap", &[K::SCHEMA_ID, V::SCHEMA_ID]);
    const __VARLIT_UNDELIMITED: bool = K::__VARLIT_UNDELIMITED || V::__VARLIT_UNDELIMITED;

    fn encode_varlit(&self, encoder: &mut Encoder) -> Result<()> {
        // Refuse impossible output before allocating one reference pair per
        // entry. Custom Nested/Seq codecs may be zero-width, so only charge
        // the minimum guaranteed by their declared wire type here. Like every
        // other check against `max_len`, this counts only the bytes this
        // encoder appended, not a prefix it was handed (issue #199).
        if let Some(limit) = encoder.max_len {
            let per_entry =
                minimum_wire_size(K::WIRE_TYPE) as u64 + minimum_wire_size(V::WIRE_TYPE) as u64;
            let actual = (self.len() as u64)
                .checked_mul(per_entry)
                .and_then(|n| n.checked_add(8))
                .and_then(|n| n.checked_add(encoder.appended_len() as u64))
                .unwrap_or(u64::MAX);
            if actual > limit {
                return Err(Error::LimitExceeded {
                    resource: encoder.limit_resource,
                    actual,
                    limit,
                });
            }
        }
        let mut entries: Vec<(&K, &V)> = Vec::new();
        entries
            .try_reserve_exact(self.len())
            .map_err(|_| Error::AllocationFailed {
                resource: "HashMap encoding entries",
                requested: allocation_request::<(&K, &V)>(self.len()),
            })?;
        entries.extend(self.iter());
        entries.sort_unstable_by_key(|(key, _)| *key);
        encoder.write_u64(entries.len() as u64);
        encode_map_entries(entries.into_iter(), encoder)
    }
}

impl<K, V> VarlitDecode for HashMap<K, V>
where
    K: VarlitDecode + Ord + Eq + Hash,
    V: VarlitDecode,
{
    const __VARLIT_BUILTIN: Option<BuiltinCodec<Self>> = Some(BuiltinCodec {
        invariant: std::marker::PhantomData,
        callback_free: matches!(
            K::__VARLIT_BUILTIN,
            Some(BuiltinCodec {
                callback_free: true,
                ..
            })
        ) && matches!(
            V::__VARLIT_BUILTIN,
            Some(BuiltinCodec {
                callback_free: true,
                ..
            })
        ),
    });
    const WIRE_TYPE: WireType = WireType::Nested;
    const SCHEMA_ID: u64 = container_schema_id(b"hashmap", &[K::SCHEMA_ID, V::SCHEMA_ID]);

    #[inline]
    fn decode_varlit(decoder: &mut Decoder<'_>) -> Result<Self> {
        let len = decoder.read_len()?;
        decoder.preflight_hash_map_count::<K, V>(len, "HashMap entries")?;
        let mut values = HashMap::new();
        // reserve only a bounded prefix of the declared count, so a
        // hostile count cannot materialize a table before a single entry has
        // been proven decodable. The charge above already bounds the table this
        // map can reach; this bounds what it can reach *on a claim alone*.
        let preallocated = len.min(MAP_PREALLOCATION_ENTRIES);
        values
            .try_reserve(preallocated)
            .map_err(|_| Error::AllocationFailed {
                resource: "HashMap entries",
                requested: allocation_request::<(K, V)>(preallocated),
            })?;
        if len == 0 {
            return Ok(values);
        }

        let mut pending_key = decoder.decode_value::<K>()?;
        for _ in 1..len {
            let pending_value = decoder.decode_value::<V>()?;
            let next_key = decoder.decode_value::<K>()?;
            match pending_key.cmp(&next_key) {
                Ordering::Less => {}
                Ordering::Equal => {
                    return Err(Error::InvalidCanonicalEncoding("duplicate HashMap key"));
                }
                Ordering::Greater => {
                    return Err(Error::InvalidCanonicalEncoding(
                        "HashMap keys must be strictly increasing",
                    ));
                }
            }
            insert_hash_map_entry(&mut values, pending_key, pending_value)?;
            pending_key = next_key;
        }

        let pending_value = decoder.decode_value::<V>()?;
        insert_hash_map_entry(&mut values, pending_key, pending_value)?;
        Ok(values)
    }
}

fn insert_hash_map_entry<K: Eq + Hash, V>(
    values: &mut HashMap<K, V>,
    key: K,
    value: V,
) -> Result<()> {
    if values.len() == values.capacity() {
        values.try_reserve(1).map_err(|_| Error::AllocationFailed {
            resource: "HashMap entries",
            requested: allocation_request::<(K, V)>(values.len().saturating_add(1)),
        })?;
    }
    if values.insert(key, value).is_some() {
        return Err(Error::InvalidCanonicalEncoding("duplicate HashMap key"));
    }
    Ok(())
}

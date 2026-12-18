// Codecs of vectors and tuples, and the allocation each decode may request.

// Included by `codec.rs`, whose module it shares.

macro_rules! vec_seq_codec {
    ($(($ty:ty, $minimum_wire_bytes:expr)),+ $(,)?) => {
        $(
            impl VarlitEncode for Vec<$ty> {
                const WIRE_TYPE: WireType = WireType::Seq;
                const SCHEMA_ID: u64 =
                    container_schema_id(b"seq", &[<$ty as VarlitEncode>::SCHEMA_ID]);

                fn encode_varlit(&self, encoder: &mut Encoder) -> Result<()> {
                    encoder.write_u64(self.len() as u64);
                    <$ty as VarlitEncode>::__varlit_encode_slice(self, encoder)
                }
            }

            impl VarlitDecode for Vec<$ty> {
                const __VARLIT_BUILTIN: Option<BuiltinCodec<Self>> = Some(BuiltinCodec { invariant: std::marker::PhantomData, callback_free: true });
                const WIRE_TYPE: WireType = WireType::Seq;
                const SCHEMA_ID: u64 =
                    container_schema_id(b"seq", &[<$ty as VarlitDecode>::SCHEMA_ID]);

                #[inline]
                fn decode_varlit(decoder: &mut Decoder<'_>) -> Result<Self> {
                    let len = decoder.read_len()?;
                    decoder.preflight_count(
                        len,
                        $minimum_wire_bytes,
                        size_of::<$ty>(),
                        "sequence entries",
                    )?;
                    let mut values = Vec::new();
                    values.try_reserve_exact(len).map_err(|_| Error::AllocationFailed {
                        resource: "sequence entries",
                        requested: allocation_request::<$ty>(len),
                    })?;
                    for _ in 0..len {
                        values.push(decoder.decode_value::<$ty>()?);
                    }
                    Ok(values)
                }

                fn decode_varlit_into(out: &mut Self, decoder: &mut Decoder<'_>) -> Result<()> {
                    let len = decoder.read_len()?;
                    decoder.preflight_count(
                        len,
                        $minimum_wire_bytes,
                        size_of::<$ty>(),
                        "sequence entries",
                    )?;
                    out.truncate(len);
                    let reused = out.len();
                    out.try_reserve_exact(len - reused).map_err(|_| Error::AllocationFailed {
                        resource: "sequence entries",
                        requested: allocation_request::<$ty>(len),
                    })?;
                    for element in out.iter_mut() {
                        decoder.decode_value_into(element)?;
                    }
                    for _ in reused..len {
                        out.push(decoder.decode_value::<$ty>()?);
                    }
                    Ok(())
                }
            }
        )+
    }
}

/// `Vec<T>` for fixed-width scalars. Same wire bytes, preflight, budget charge
/// and reservation as [`vec_seq_codec`]; the elements are converted from one
/// bounds-checked input slice instead of one decoder call per element.
macro_rules! vec_fixed_codec {
    ($(($ty:ty, $width:expr, $little:expr, $big:expr, $check:expr, $bulk:expr)),+ $(,)?) => {
        $(
            impl VarlitEncode for Vec<$ty> {
                const WIRE_TYPE: WireType = WireType::Seq;
                const SCHEMA_ID: u64 =
                    container_schema_id(b"seq", &[<$ty as VarlitEncode>::SCHEMA_ID]);

                fn encode_varlit(&self, encoder: &mut Encoder) -> Result<()> {
                    encoder.write_u64(self.len() as u64);
                    <$ty as VarlitEncode>::__varlit_encode_slice(self, encoder)
                }
            }

            impl VarlitDecode for Vec<$ty> {
                const __VARLIT_BUILTIN: Option<BuiltinCodec<Self>> = Some(BuiltinCodec { invariant: std::marker::PhantomData, callback_free: true });
                const __VARLIT_BULK: Option<BulkCodec<Self>> = $bulk;
                const WIRE_TYPE: WireType = WireType::Seq;
                const SCHEMA_ID: u64 =
                    container_schema_id(b"seq", &[<$ty as VarlitDecode>::SCHEMA_ID]);

                #[inline]
                fn decode_varlit(decoder: &mut Decoder<'_>) -> Result<Self> {
                    let mut values = Vec::new();
                    Self::fill_fixed(decoder, &mut values)?;
                    Ok(values)
                }

                #[inline]
                fn decode_varlit_into(out: &mut Self, decoder: &mut Decoder<'_>) -> Result<()> {
                    Self::fill_fixed(decoder, out)
                }
            }

            impl FillFixedVec for Vec<$ty> {
                /// Decodes into `values`, reusing its capacity.
                #[inline]
                fn fill_fixed(decoder: &mut Decoder<'_>, values: &mut Self) -> Result<()> {
                    let len = decoder.read_len()?;
                    // Bounds `len` by the remaining input and charges the budget
                    // before any reservation, exactly as the element-wise codec.
                    decoder.preflight_count(len, $width, size_of::<$ty>(), "sequence entries")?;
                    values.clear();
                    values.try_reserve_exact(len).map_err(|_| Error::AllocationFailed {
                        resource: "sequence entries",
                        requested: allocation_request::<$ty>(len),
                    })?;
                    let bytes = decoder.read_fixed_run(len, $width, "sequence entries")?;
                    let check: fn(&[u8]) -> Result<()> = $check;
                    check(bytes)?;
                    let chunks = bytes.as_chunks::<$width>().0;
                    // Capacity is already reserved: these extends never
                    // reallocate. One loop per byte order, so each converts
                    // with a direct, inlinable call the compiler can vectorize.
                    match decoder.endian() {
                        Endian::Little => values.extend(chunks.iter().map(|chunk| ($little)(*chunk))),
                        Endian::Big => values.extend(chunks.iter().map(|chunk| ($big)(*chunk))),
                    }
                    Ok(())
                }
            }
        )+
    }
}

/// Shared body of the fixed-width `Vec` codecs (fresh and in place).
trait FillFixedVec: Sized {
    fn fill_fixed(decoder: &mut Decoder<'_>, values: &mut Self) -> Result<()>;
}

fn no_check(_: &[u8]) -> Result<()> {
    Ok(())
}

vec_fixed_codec!(
    (
        bool,
        1,
        |b: [u8; 1]| b[0] == 1,
        |b: [u8; 1]| b[0] == 1,
        check_bool_bytes,
        Some(BulkCodec {
            width: 1,
            resource: "sequence entries",
            fill: fill_bools_from_storage
        })
    ),
    (
        i8,
        1,
        i8::from_le_bytes,
        i8::from_be_bytes,
        no_check,
        Some(BulkCodec {
            width: size_of::<i8>(),
            resource: "sequence entries",
            fill: fill_numeric_from_storage::<i8>,
        })
    ),
    (
        u16,
        2,
        u16::from_le_bytes,
        u16::from_be_bytes,
        no_check,
        Some(BulkCodec {
            width: size_of::<u16>(),
            resource: "sequence entries",
            fill: fill_numeric_from_storage::<u16>,
        })
    ),
    (
        i16,
        2,
        i16::from_le_bytes,
        i16::from_be_bytes,
        no_check,
        Some(BulkCodec {
            width: size_of::<i16>(),
            resource: "sequence entries",
            fill: fill_numeric_from_storage::<i16>,
        })
    ),
    (
        u32,
        4,
        u32::from_le_bytes,
        u32::from_be_bytes,
        no_check,
        Some(BulkCodec {
            width: size_of::<u32>(),
            resource: "sequence entries",
            fill: fill_numeric_from_storage::<u32>,
        })
    ),
    (
        i32,
        4,
        i32::from_le_bytes,
        i32::from_be_bytes,
        no_check,
        Some(BulkCodec {
            width: size_of::<i32>(),
            resource: "sequence entries",
            fill: fill_numeric_from_storage::<i32>,
        })
    ),
    (
        u64,
        8,
        u64::from_le_bytes,
        u64::from_be_bytes,
        no_check,
        Some(BulkCodec {
            width: size_of::<u64>(),
            resource: "sequence entries",
            fill: fill_numeric_from_storage::<u64>,
        })
    ),
    (
        i64,
        8,
        i64::from_le_bytes,
        i64::from_be_bytes,
        no_check,
        Some(BulkCodec {
            width: size_of::<i64>(),
            resource: "sequence entries",
            fill: fill_numeric_from_storage::<i64>,
        })
    ),
    (
        u128,
        16,
        u128::from_le_bytes,
        u128::from_be_bytes,
        no_check,
        Some(BulkCodec {
            width: size_of::<u128>(),
            resource: "sequence entries",
            fill: fill_numeric_from_storage::<u128>,
        })
    ),
    (
        i128,
        16,
        i128::from_le_bytes,
        i128::from_be_bytes,
        no_check,
        Some(BulkCodec {
            width: size_of::<i128>(),
            resource: "sequence entries",
            fill: fill_numeric_from_storage::<i128>,
        })
    ),
    (
        f32,
        4,
        f32::from_le_bytes,
        f32::from_be_bytes,
        no_check,
        Some(BulkCodec {
            width: size_of::<f32>(),
            resource: "sequence entries",
            fill: fill_numeric_from_storage::<f32>,
        })
    ),
    (
        f64,
        8,
        f64::from_le_bytes,
        f64::from_be_bytes,
        no_check,
        Some(BulkCodec {
            width: size_of::<f64>(),
            resource: "sequence entries",
            fill: fill_numeric_from_storage::<f64>,
        })
    )
);

vec_seq_codec!((String, 8));

/// A sequence of whole records (`Vec<T>` where `T` is a block type), stored
/// record after record like a compound array.
///
/// Lets an application hand its records to a block field as they are, without
/// splitting them into one vector per field first. Each record uses its own
/// codec; fixed-width members of a record take the bulk scalar paths.
///
/// Decoding charges `len * size_of::<T>()` to the materialization budget
/// before anything is reserved, reserves no more than the remaining input could
/// carry, and grows fallibly from there, so a forged length cannot force a
/// large allocation.
impl<T: crate::VarlitBlock> VarlitEncode for Vec<T> {
    const WIRE_TYPE: WireType = WireType::Seq;
    const SCHEMA_ID: u64 = container_schema_id(b"recordseq", &[<T as VarlitEncode>::SCHEMA_ID]);
    const __VARLIT_UNDELIMITED: bool = <T as VarlitEncode>::__VARLIT_UNDELIMITED;

    /// A record of an undelimited kind (a variable block) reads to the end
    /// of its region, so a sequence of them is refused when a record after
    /// the first writes any byte: in practice, one with two or more records.
    fn encode_varlit(&self, encoder: &mut Encoder) -> Result<()> {
        encoder.write_u64(self.len() as u64);
        if <T as VarlitEncode>::__VARLIT_UNDELIMITED {
            return encode_undelimited_run(self, encoder);
        }
        T::__varlit_encode_slice(self, encoder)
    }
}

impl<T: crate::VarlitBlock> VarlitDecode for Vec<T> {
    const __VARLIT_BUILTIN: Option<BuiltinCodec<Self>> = Some(BuiltinCodec {
        invariant: std::marker::PhantomData,
        callback_free: matches!(
            <T as VarlitDecode>::__VARLIT_BUILTIN,
            Some(BuiltinCodec {
                callback_free: true,
                ..
            })
        ),
    });
    const WIRE_TYPE: WireType = WireType::Seq;
    const SCHEMA_ID: u64 = container_schema_id(b"recordseq", &[<T as VarlitDecode>::SCHEMA_ID]);

    fn decode_varlit(decoder: &mut Decoder<'_>) -> Result<Self> {
        let len = decoder.read_len()?;
        decoder.preflight_count(
            len,
            minimum_wire_size(<T as VarlitDecode>::WIRE_TYPE),
            size_of::<T>(),
            "record sequence entries",
        )?;
        let mut values = Vec::new();
        let initial = len.min(decoder.remaining());
        values
            .try_reserve_exact(initial)
            .map_err(|_| Error::AllocationFailed {
                resource: "record sequence entries",
                requested: allocation_request::<T>(initial),
            })?;
        for _ in 0..len {
            if values.len() == values.capacity() {
                values.try_reserve(1).map_err(|_| Error::AllocationFailed {
                    resource: "record sequence entries",
                    requested: allocation_request::<T>(values.len().saturating_add(1)),
                })?;
            }
            values.push(decoder.decode_value::<T>()?);
        }
        Ok(values)
    }

    fn decode_varlit_into(out: &mut Self, decoder: &mut Decoder<'_>) -> Result<()> {
        let len = decoder.read_len()?;
        decoder.preflight_count(
            len,
            minimum_wire_size(<T as VarlitDecode>::WIRE_TYPE),
            size_of::<T>(),
            "record sequence entries",
        )?;
        out.truncate(len);
        for element in out.iter_mut() {
            decoder.decode_value_into(element)?;
        }
        for _ in out.len()..len {
            if out.len() == out.capacity() {
                // Grow by what the remaining input could carry, never by the
                // claimed count alone.
                let step = (len - out.len()).min(decoder.remaining().max(1));
                out.try_reserve(step).map_err(|_| Error::AllocationFailed {
                    resource: "record sequence entries",
                    requested: allocation_request::<T>(out.len().saturating_add(step)),
                })?;
            }
            out.push(decoder.decode_value::<T>()?);
        }
        Ok(())
    }
}

const fn minimum_wire_size(wire_type: WireType) -> usize {
    match wire_type {
        WireType::Unit => 0,
        WireType::Bool | WireType::U8 | WireType::I8 => 1,
        WireType::U16 | WireType::I16 => 2,
        WireType::U32 | WireType::I32 | WireType::F32 => 4,
        WireType::U64 | WireType::I64 | WireType::F64 => 8,
        WireType::U128 | WireType::I128 => 16,
        WireType::Bytes | WireType::String => 8,
        WireType::Seq | WireType::Nested => 0,
    }
}

fn allocation_request<T>(len: usize) -> u64 {
    u64::try_from(len.saturating_mul(size_of::<T>())).unwrap_or(u64::MAX)
}

/// Control-group width the reservation model assumes for hashbrown, in bytes.
///
/// This single constant governs three separate parts of the real allocation,
/// all of which scale with `Group::WIDTH`:
///
/// * the trailing duplicated control group appended after the control array;
/// * the minimum bucket count of a small table (: hashbrown rounds a
///   small table with a one-byte-or-smaller entry up to a whole group so the
///   control array is never shorter than one SIMD load);
/// * the control array's alignment, which is `max(Group::WIDTH, align_of::<T>())`
///   and therefore bounds the padding inserted between the bucket array and the
///   control array.
///
/// Shipping hashbrown uses a 16-byte SSE2 group on x86-64 and an 8-byte group
/// on NEON and the generic fallback, so the true width on every target this
/// project supports today is at most 16. The model deliberately assumes **32**
/// instead: the value cannot be read from the standard library at compile time,
/// a wider group is the only way this model can silently start undercharging,
/// and one doubling buys immunity to a future 32-byte-group implementation at a
/// cost of at most a few tens of bytes per map plus a bounded over-charge on
/// tables of fewer than fifteen entries. Charging more than hashbrown allocates
/// is always sound here; charging less is the defect this constant exists to
/// prevent.
/// Entry-slot multiplier for the `BTreeMap` materialization model.
///
/// A std B-tree node allocates a fixed array of `2B - 1 = 11` entry slots
/// whatever its fill, and is only guaranteed to hold `B - 1 = 5` of them, so
/// the array costs up to `11/5 = 2.2` slots per live entry. Internal nodes add
/// a further `1/(B - 1)` of the leaf population. Three is the next integer
/// above that bound and is chosen so a future change of `B` in the standard
/// library cannot silently turn the model into an under-charge.
const BTREE_ENTRY_SLOT_FACTOR: usize = 3;

/// Per-entry allowance for B-tree node headers and child pointers.
///
/// A leaf node header is a parent pointer, a parent index and a length; an
/// internal node adds `2B = 12` child pointers. Amortised over the guaranteed
/// minimum fill of five entries that is under four bytes per entry for leaves
/// and under twenty for internal nodes, of which there are at most a fifth as
/// many. Sixteen bytes per entry covers both comfortably.
const BTREE_ENTRY_HEADER_BYTES: usize = 16;

const HASH_TABLE_GROUP_BYTES: u64 = 32;

/// Entries a map codec reserves for before it has validated a single entry
///
///
/// The declared count is attacker-chosen, so a table sized from it up front is
/// an allocation granted on nothing but a claim. Reserving a small fixed prefix
/// instead keeps the common small-map decode allocation-exact while leaving a
/// hostile count nothing to pre-allocate; beyond this bound the table grows
/// through `insert`'s own amortized doubling, which performs no syscalls and no
/// per-entry allocation.
const MAP_PREALLOCATION_ENTRIES: usize = 1024;

fn hash_map_decode_reservation_bytes<T>(len: usize) -> Option<u64> {
    // The bounded upfront reservation guarantees no growth for small maps.
    let copies = if len > MAP_PREALLOCATION_ENTRIES {
        2
    } else {
        1
    };
    hash_table_reservation_bytes::<T>(len)?.checked_mul(copies)
}

/// Upper bound on the heap a `HashMap<K, V>` allocates when asked to hold `len`
/// entries, with `T = (K, V)`.
///
/// Derivation, from what hashbrown actually allocates:
///
/// * `try_reserve(len)` on an empty map requests a table with capacity `len`.
/// * Entries live at a maximum 7/8 load factor, so a large table needs at least
///   `ceil(len * 8 / 7)` buckets (hashbrown itself floors that division; the
///   ceiling used here can only round the model up).
/// * The bucket count is rounded **up to a power of two**, which can almost
///   double that figure again.
/// * Below that, hashbrown does **not** allocate less: it applies *small-table
///   capacity classes* with a hard floor. On the review toolchain (Rust 1.95,
///   x86-64) an empty `HashMap` asked for any capacity in `1..=14` reports
///   capacity 14, i.e. a **16-bucket** table, for a zero-sized or one-byte
///   entry; larger entries floor at 4 or 8 buckets. This is why the previous
///   comment here — that "small-table specializations only ever allocate less"
///   — was false, and why the old two-bucket model undercharged
///   `HashMap<(), ()>` by charging 19 bytes for a table that really costs 32
///   bytes of control storage alone.
/// * Every bucket owns one `T` *and* one control byte — the true floor is never
///   one byte per entry, not even for a zero-sized `T`.
/// * The allocation additionally carries one trailing duplicated control group,
///   plus the padding that aligns the control array, which is bounded by
///   `max(Group::WIDTH, align_of::<T>())` rather than by `align_of::<T>()`
///   alone (the old model charged only the latter and could undercharge a
///   low-alignment entry by up to a group).
///
/// So the charge is
///
/// ```text
/// buckets = max(next_power_of_two(ceil(len * 8 / 7)), HASH_TABLE_GROUP_BYTES)
/// bytes   = buckets * (size_of::<T>() + 1)
///         + HASH_TABLE_GROUP_BYTES
///         + max(HASH_TABLE_GROUP_BYTES, align_of::<T>())
/// ```
///
/// The bucket floor is *not* a transcription of one observed capacity class: it
/// is [`HASH_TABLE_GROUP_BYTES`], deliberately set to a wider control group
/// (32) than any supported toolchain uses (8 or 16). Every small-table class
/// hashbrown can pick is either a fixed small count (4 or 8 buckets) or one
/// whole control group, so on any implementation whose group is at most 32 wide
/// the class is at most 32 buckets and the floor dominates it — for `len <= 14`
/// this is decided by that floor alone, without hard-coding what any one build
/// was observed to do. From `len = 15` upwards the power-of-two term takes
/// over, and it is already at least 32 there.
///
/// The result is therefore an over-estimate at every capacity, MSRV 1.95 and
/// later stable toolchains alike, and the guard must never charge less than the
/// reservation it guards. `None` means the model overflowed `u64`, which the
/// caller must report as a budget rejection rather than attempt.
pub(crate) fn hash_table_reservation_bytes<T>(len: usize) -> Option<u64> {
    if len == 0 {
        return Some(0);
    }
    let len = u64::try_from(len).ok()?;
    let buckets = len
        .checked_mul(8)?
        .checked_add(6)?
        .checked_div(7)?
        .checked_next_power_of_two()?
        .max(HASH_TABLE_GROUP_BYTES);
    buckets
        .checked_mul((size_of::<T>() as u64).checked_add(1)?)?
        .checked_add(HASH_TABLE_GROUP_BYTES)?
        .checked_add(HASH_TABLE_GROUP_BYTES.max(align_of::<T>() as u64))
}

macro_rules! tuple_codec {
    ($($name:ident),+) => {
        impl<$($name),+> VarlitEncode for ($($name,)+)
        where
            $($name: VarlitEncode),+
        {
            const WIRE_TYPE: WireType = WireType::Nested;
            const SCHEMA_ID: u64 =
                container_schema_id(b"tuple", &[$(<$name as VarlitEncode>::SCHEMA_ID),+]);
            const __VARLIT_UNDELIMITED: bool = false $(|| <$name as VarlitEncode>::__VARLIT_UNDELIMITED)+;

            #[allow(non_snake_case)]
            fn encode_varlit(&self, encoder: &mut Encoder) -> Result<()> {
                let ($($name,)+) = self;
                if !<Self as VarlitEncode>::__VARLIT_UNDELIMITED {
                    $($name.encode_varlit(encoder)?;)+
                    return Ok(());
                }
                // An undelimited element reads to the end of the tuple's
                // region: refuse any byte written after one.
                let mut undelimited_at = None;
                $(
                    $name.encode_varlit(encoder)?;
                    note_undelimited::<$name>(encoder, &mut undelimited_at)?;
                )+
                Ok(())
            }
        }

        impl<$($name),+> VarlitDecode for ($($name,)+)
        where
            $($name: VarlitDecode),+
        {
            const __VARLIT_BUILTIN: Option<BuiltinCodec<Self>> = Some(BuiltinCodec { invariant: std::marker::PhantomData, callback_free: true $(&& matches!($name::__VARLIT_BUILTIN, Some(BuiltinCodec { callback_free:true, .. })))+ });
            const WIRE_TYPE: WireType = WireType::Nested;
            const SCHEMA_ID: u64 =
                container_schema_id(b"tuple", &[$(<$name as VarlitDecode>::SCHEMA_ID),+]);

            #[inline(always)]
            fn decode_varlit(decoder: &mut Decoder<'_>) -> Result<Self> {
                Ok(($(decoder.decode_value::<$name>()?,)+))
            }
        }
    };
}

tuple_codec!(A, B);
tuple_codec!(A, B, C);
tuple_codec!(A, B, C, D);

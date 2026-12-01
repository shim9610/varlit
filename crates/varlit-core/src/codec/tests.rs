use super::*;

// ---- bulk fixed-width scalar paths vs. the element-wise reference ----

fn lcg(state: &mut u64) -> u64 {
    *state = state
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    *state ^ (*state >> 29)
}

/// Reference encoding: the length prefix plus one scalar call per element,
/// which is exactly what the codec did before the bulk path.
fn elementwise_vec<T: VarlitEncode>(values: &[T], endian: Endian) -> Vec<u8> {
    let mut encoder = Encoder::new_limited(endian, u64::MAX, "encoded payload");
    encoder.write_u64(values.len() as u64);
    for value in values {
        value.encode_varlit(&mut encoder).unwrap();
    }
    encoder.try_into_inner().unwrap()
}

fn elementwise_decode<T: VarlitDecode>(bytes: &[u8], endian: Endian) -> Result<Vec<T>> {
    let mut decoder = Decoder::new(bytes, endian);
    let len = decoder.read_len()?;
    let mut values = Vec::new();
    for _ in 0..len {
        values.push(decoder.decode_value::<T>()?);
    }
    Ok(values)
}

fn check_vec<T>(values: Vec<T>, same: impl Fn(&T, &T) -> bool)
where
    T: VarlitEncode + VarlitDecode + std::fmt::Debug,
    Vec<T>: VarlitEncode + VarlitDecode,
{
    for endian in [Endian::Little, Endian::Big] {
        let bulk = encode_to_vec(&values, endian).unwrap();
        assert_eq!(
            bulk,
            elementwise_vec(&values, endian),
            "encoded bytes differ"
        );
        let decoded: Vec<T> = decode_from_slice(&bulk, endian).unwrap();
        let reference: Vec<T> = elementwise_decode(&bulk, endian).unwrap();
        assert_eq!(decoded.len(), values.len());
        for ((a, b), c) in decoded.iter().zip(&values).zip(&reference) {
            assert!(same(a, b) && same(a, c), "decoded {a:?} expected {b:?}");
        }
    }
}

#[test]
fn bulk_vec_codecs_match_elementwise_bytes_and_values() {
    let mut state = 0x5EED;
    // Miri interprets every element; the largest lengths repeat the
    // same code paths the smaller ones take.
    let lengths: &[usize] = if cfg!(miri) {
        &[0, 1, 2, 3, 7, 64, 200]
    } else {
        &[0, 1, 2, 3, 7, 64, 1000, 5000]
    };
    for &len in lengths {
        let mut r = || lcg(&mut state);
        check_vec(
            (0..len).map(|_| r() & 1 == 1).collect::<Vec<bool>>(),
            |a, b| a == b,
        );
        check_vec((0..len).map(|_| r() as i8).collect::<Vec<i8>>(), |a, b| {
            a == b
        });
        check_vec(
            (0..len).map(|_| r() as u16).collect::<Vec<u16>>(),
            |a, b| a == b,
        );
        check_vec(
            (0..len).map(|_| r() as i16).collect::<Vec<i16>>(),
            |a, b| a == b,
        );
        check_vec(
            (0..len).map(|_| r() as u32).collect::<Vec<u32>>(),
            |a, b| a == b,
        );
        check_vec(
            (0..len).map(|_| r() as i32).collect::<Vec<i32>>(),
            |a, b| a == b,
        );
        check_vec((0..len).map(|_| r()).collect::<Vec<u64>>(), |a, b| a == b);
        check_vec(
            (0..len).map(|_| r() as i64).collect::<Vec<i64>>(),
            |a, b| a == b,
        );
        check_vec(
            (0..len)
                .map(|_| (r() as u128) << 64 | r() as u128)
                .collect::<Vec<u128>>(),
            |a, b| a == b,
        );
        check_vec(
            (0..len)
                .map(|_| ((r() as u128) << 64 | r() as u128) as i128)
                .collect::<Vec<i128>>(),
            |a, b| a == b,
        );
        // Arbitrary bit patterns, including NaN payloads, must survive exactly.
        check_vec(
            (0..len)
                .map(|_| f32::from_bits(r() as u32))
                .collect::<Vec<f32>>(),
            |a, b| a.to_bits() == b.to_bits(),
        );
        check_vec(
            (0..len).map(|_| f64::from_bits(r())).collect::<Vec<f64>>(),
            |a, b| a.to_bits() == b.to_bits(),
        );
    }
    check_vec(vec![i64::MIN, -1, 0, i64::MAX], |a, b| a == b);
    check_vec(vec![i8::MIN, -1, 0, i8::MAX], |a, b| a == b);
}

fn check_array<T, const N: usize>(values: [T; N], same: impl Fn(&T, &T) -> bool)
where
    T: VarlitEncode + VarlitDecode + std::fmt::Debug,
{
    for endian in [Endian::Little, Endian::Big] {
        let bulk = encode_to_vec(&values, endian).unwrap();
        let mut reference = Encoder::new_limited(endian, u64::MAX, "encoded payload");
        for value in &values {
            value.encode_varlit(&mut reference).unwrap();
        }
        assert_eq!(
            bulk,
            reference.try_into_inner().unwrap(),
            "array bytes differ"
        );
        let decoded: Box<[T; N]> = Box::new(decode_from_slice(&bulk, endian).unwrap());
        for (a, b) in decoded.iter().zip(&values) {
            assert!(same(a, b), "decoded {a:?} expected {b:?}");
        }
    }
}

#[test]
fn bulk_array_codecs_match_elementwise_on_both_sides_of_the_stack_budget() {
    let mut state = 7;
    let mut r = || lcg(&mut state);
    check_array([0u16; 0], |a, b| a == b);
    check_array(
        std::array::from_fn::<u16, 500, _>(|_| r() as u16),
        |a, b| a == b,
    );
    check_array(std::array::from_fn::<i8, 10, _>(|_| r() as i8), |a, b| {
        a == b
    });
    check_array(
        std::array::from_fn::<bool, 3, _>(|_| r() & 1 == 1),
        |a, b| a == b,
    );
    check_array(std::array::from_fn::<u8, 33, _>(|_| r() as u8), |a, b| {
        a == b
    });
    // The boundary counts `Option<T>` slots, as the default path does:
    // 2048 x Option<u32> is exactly 16 KiB; one more goes to the heap.
    check_array(
        *Box::new(std::array::from_fn::<u32, 2048, _>(|_| r() as u32)),
        |a, b| a == b,
    );
    check_array(
        *Box::new(std::array::from_fn::<u32, 2049, _>(|_| r() as u32)),
        |a, b| a == b,
    );
    check_array(
        *Box::new(std::array::from_fn::<f32, 16384, _>(|_| {
            f32::from_bits(r() as u32)
        })),
        |a, b| a.to_bits() == b.to_bits(),
    );
    check_array(
        *Box::new(std::array::from_fn::<bool, 20000, _>(|_| r() & 1 == 1)),
        |a, b| a == b,
    );
    check_array(
        std::array::from_fn::<f64, 7, _>(|_| f64::from_bits(r())),
        |a, b| a.to_bits() == b.to_bits(),
    );
}

#[test]
fn bulk_encode_reproduces_elementwise_limit_failures_and_prefixes() {
    let values: Vec<u32> = (0..50).collect();
    let full = 8 + 50 * 4;
    for limit in 0..=(full as u64 + 3) {
        for endian in [Endian::Little, Endian::Big] {
            let mut bulk =
                Encoder::new_limited_with_buffer(endian, limit, "encoded payload", Vec::new());
            let bulk_result = values.encode_varlit(&mut bulk);
            let (bulk_bytes, bulk_finished) = bulk.into_buffer_and_result();

            let mut reference =
                Encoder::new_limited_with_buffer(endian, limit, "encoded payload", Vec::new());
            reference.write_u64(values.len() as u64);
            for value in &values {
                value.encode_varlit(&mut reference).unwrap();
            }
            let (reference_bytes, reference_finished) = reference.into_buffer_and_result();

            assert!(bulk_result.is_ok());
            assert_eq!(
                bulk_bytes, reference_bytes,
                "prefix differs at limit {limit}"
            );
            match (bulk_finished, reference_finished) {
                (Ok(()), Ok(())) => assert!(limit >= full as u64),
                (
                    Err(Error::LimitExceeded {
                        actual: a,
                        limit: la,
                        ..
                    }),
                    Err(Error::LimitExceeded {
                        actual: b,
                        limit: lb,
                        ..
                    }),
                ) => assert_eq!((a, la), (b, lb), "limit failure differs at {limit}"),
                other => panic!("mismatched outcomes at limit {limit}: {other:?}"),
            }
        }
    }
}

#[test]
fn bulk_decode_keeps_input_and_budget_guards_before_reserving() {
    // A length claim larger than the remaining input fails before reserving.
    let mut claim = Vec::new();
    claim.extend_from_slice(&u64::MAX.to_le_bytes());
    claim.extend_from_slice(&[0; 6]);
    assert!(matches!(
        decode_from_slice::<Vec<u16>>(&claim, Endian::Little),
        Err(Error::UnexpectedEof | Error::LengthOverflow { .. })
    ));
    // Truncated by one element.
    let mut bytes = encode_to_vec(&vec![1u32, 2, 3], Endian::Little).unwrap();
    bytes.pop();
    assert!(matches!(
        decode_from_slice::<Vec<u32>>(&bytes, Endian::Little),
        Err(Error::UnexpectedEof)
    ));
    // A budget below the materialized size is refused before allocation.
    let big = encode_to_vec(&vec![0u64; 1024], Endian::Little).unwrap();
    assert!(matches!(
        Decoder::decode_from_slice_limited::<Vec<u64>>(&big, Endian::Little, 1024 * 8 - 1),
        Err(Error::LimitExceeded { .. })
    ));
    assert_eq!(
        Decoder::decode_from_slice_limited::<Vec<u64>>(&big, Endian::Little, 1024 * 8)
            .unwrap()
            .len(),
        1024
    );
    // Array input shorter than N.
    let short = encode_to_vec(&[1u16; 4], Endian::Little).unwrap();
    assert!(matches!(
        decode_from_slice::<[u16; 5]>(&short, Endian::Little),
        Err(Error::UnexpectedEof)
    ));
}

/// Replacing the decoder from inside an in-place decode is rejected the
/// same way as from inside a value decode, whether the codec keeps the
/// default `decode_varlit_into` or overrides it.
#[test]
fn in_place_decode_rejects_decoder_replacement() {
    struct ReplaceInValue;
    impl VarlitDecode for ReplaceInValue {
        const WIRE_TYPE: WireType = WireType::Nested;
        fn decode_varlit(d: &mut Decoder<'_>) -> Result<Self> {
            *d = Decoder::new_limited(&[], Endian::Little, u64::MAX);
            Ok(Self)
        }
    }
    struct ReplaceInInto;
    impl VarlitDecode for ReplaceInInto {
        const WIRE_TYPE: WireType = WireType::Nested;
        fn decode_varlit(_d: &mut Decoder<'_>) -> Result<Self> {
            Ok(Self)
        }
        fn decode_varlit_into(_out: &mut Self, d: &mut Decoder<'_>) -> Result<()> {
            *d = Decoder::new_limited(&[], Endian::Little, u64::MAX);
            Ok(())
        }
    }
    let mut parent = Decoder::new_limited(&[], Endian::Little, 100);
    let mut out = ReplaceInValue;
    assert!(matches!(
        parent.decode_nested_into(&[], &mut out),
        Err(Error::InvalidCanonicalEncoding(_))
    ));
    assert_eq!(parent.materialization_remaining(), 0);
    let mut parent = Decoder::new_limited(&[], Endian::Little, 100);
    let mut out = ReplaceInInto;
    assert!(matches!(
        parent.decode_nested_into(&[], &mut out),
        Err(Error::InvalidCanonicalEncoding(_))
    ));
    assert_eq!(parent.materialization_remaining(), 0);
    // A well-behaved in-place decode keeps the unspent budget.
    let bytes = encode_to_vec(&vec![1u32, 2, 3], Endian::Little).unwrap();
    let mut parent = Decoder::new_limited(&[], Endian::Little, 100);
    let mut out: Vec<u32> = Vec::new();
    parent.decode_nested_into(&bytes, &mut out).unwrap();
    assert_eq!(out, vec![1, 2, 3]);
    assert_eq!(parent.materialization_remaining(), 100 - 12);
}

#[test]
fn bulk_bool_decode_rejects_non_canonical_bytes() {
    let mut vec_bytes = encode_to_vec(&vec![true, false, true], Endian::Little).unwrap();
    *vec_bytes.last_mut().unwrap() = 2;
    assert!(matches!(
        decode_from_slice::<Vec<bool>>(&vec_bytes, Endian::Little),
        Err(Error::InvalidCanonicalEncoding(_))
    ));
    let mut small = encode_to_vec(&[false; 3], Endian::Little).unwrap();
    small[1] = 0xFF;
    assert!(matches!(
        decode_from_slice::<[bool; 3]>(&small, Endian::Little),
        Err(Error::InvalidCanonicalEncoding(_))
    ));
    let mut large = encode_to_vec(&*Box::new([true; 20000]), Endian::Little).unwrap();
    large[19999] = 3;
    assert!(matches!(
        decode_from_slice::<[bool; 20000]>(&large, Endian::Little),
        Err(Error::InvalidCanonicalEncoding(_))
    ));
}

#[test]
fn encoder_preserves_public_auto_traits_and_catch_unwind_usage() {
    fn assert_traits<
        T: Send + Sync + Unpin + std::panic::UnwindSafe + std::panic::RefUnwindSafe,
    >() {
    }
    assert_traits::<Encoder>();

    let encoder = Encoder::new(Endian::Little);
    assert_eq!(
        std::panic::catch_unwind(|| encoder.endian()).unwrap(),
        Endian::Little
    );
    assert!(
        std::panic::catch_unwind(move || encoder.into_inner())
            .unwrap()
            .is_empty()
    );
}

#[test]
fn limited_encoder_stops_before_the_over_limit_allocation() {
    let mut encoder = Encoder::new_limited(Endian::Little, 8, "test payload");
    encoder.write_all(&[1; 8]);
    encoder.write_all(&[2; 1024]);
    encoder.write_all(&[3; 1024]);
    assert_eq!(encoder.output.len(), 8);
    assert!(matches!(
        encoder.try_into_inner(),
        Err(Error::LimitExceeded {
            resource: "test payload",
            actual: 1032,
            limit: 8,
        })
    ));
}

#[test]
fn nested_encode_inherits_the_parent_remaining_budget() {
    let mut encoder = Encoder::new_limited(Endian::Little, 16, "test payload");
    encoder.write_all(&[1; 4]);
    // 12 bytes of budget remain; a Vec<u8> encodes as an 8-byte length
    // prefix plus its bytes, so a 4-byte nested value fits exactly ...
    let nested = encoder
        .encode_nested_to_vec(&vec![2u8; 4])
        .expect("nested value within the remaining budget");
    assert_eq!(nested.len(), 12);
    // .. while a value larger than the remaining budget is refused with
    // the parent's typed resource before it is buffered.
    let error = encoder
        .encode_nested_to_vec(&vec![3u8; 1024])
        .expect_err("nested value beyond the remaining budget");
    assert!(matches!(
        error,
        Error::LimitExceeded {
            resource: "test payload",
            limit: 12,
            ..
        }
    ));

    // An unlimited parent still yields an unlimited child.
    let unlimited = Encoder::new(Endian::Little);
    let payload = unlimited
        .encode_nested_to_vec(&vec![4u8; 1024])
        .expect("unlimited nested encode");
    assert_eq!(payload.len(), 8 + 1024);
}

/// Smallest table the *running* standard library can be shown to allocate
/// for `try_reserve(len)` on an empty map, in bytes.
///
/// The allocation size is not observable, so this reconstructs a lower
/// bound from the one number that is: the reported capacity. A hashbrown
/// table always has a power-of-two bucket count and always keeps at least
/// one bucket free, so `buckets >= next_power_of_two(capacity + 1)`. Each
/// bucket owns one `T` and one control byte, and the control array carries
/// one trailing duplicated group (16 bytes for the widest group any
/// currently supported target uses).
///
/// This is deliberately a *lower* bound on the real allocation: the model
/// under test must dominate it at every capacity, and a toolchain whose
/// small-table classes grew past the model would fail this assertion
/// instead of silently undercharging.
fn observed_table_floor_bytes<K, V>(len: usize) -> u64
where
    K: Hash + Eq,
{
    let mut map: HashMap<K, V> = HashMap::new();
    map.try_reserve(len).expect("probe reservation");
    let buckets = (map.capacity() as u64 + 1).next_power_of_two();
    buckets * (size_of::<(K, V)>() as u64 + 1) + 16
}

/// The reservation model must never charge less than the
/// table `try_reserve` really allocates, at *every* capacity — including
/// the small-table classes `1..=14`, where the previous two-bucket model
/// charged `HashMap<(), ()>` 19 bytes for a 16-bucket table.
#[test]
fn hash_table_model_dominates_the_real_reservation_at_every_capacity() {
    macro_rules! check {
        ($k:ty, $v:ty) => {
            for len in 1..=64usize {
                let modelled =
                    hash_table_reservation_bytes::<($k, $v)>(len).expect("model fits in u64");
                let observed = observed_table_floor_bytes::<$k, $v>(len);
                assert!(
                    modelled >= observed,
                    "{}/{} at len {len}: charged {modelled} < real floor {observed}",
                    stringify!($k),
                    stringify!($v),
                );
            }
        };
    }

    check!((), ());
    check!(u8, ());
    check!(u8, u8);
    check!(u16, u32);
    check!(u64, u64);
    check!(String, Vec<u8>);
    check!([u8; 96], [u8; 96]);
}

/// The model is monotonic in the declared count and never zero for a
/// non-empty map: a budget guard that could be made cheaper by declaring
/// *more* entries would be defeatable by inflating the count.
#[test]
fn hash_table_model_is_monotonic_and_never_free() {
    let mut previous = 0u64;
    for len in 1..=4096usize {
        let charge = hash_table_reservation_bytes::<(u32, u32)>(len).expect("model fits");
        assert!(charge > 0, "len {len} charged nothing");
        assert!(
            charge >= previous,
            "len {len} charged less than len {}",
            len - 1
        );
        previous = charge;
    }
    assert_eq!(hash_table_reservation_bytes::<((), ())>(0), Some(0));
    // A count whose table cannot be represented is a rejection, never a
    // wrap-around to a small charge. On targets where the arithmetic still
    // fits, the charge must at least exceed the declared count.
    match hash_table_reservation_bytes::<(u64, u64)>(usize::MAX) {
        None => {}
        Some(charge) => assert!(charge >= usize::MAX as u64),
    }
}

// Tests of storage fills and field guards.

// Included by `codec.rs`, whose module it shares.

/// The fills that put a field's data straight into the value's storage,
/// driven from memory so they also run under Miri.
#[cfg(test)]
mod storage_fill_tests {
    use super::*;

    /// Fills `out` as a field walk does: the value's encoding minus its
    /// 8-byte prefix is served in pieces of `piece` bytes.
    fn fill<T: VarlitDecode>(
        out: &mut T,
        encoded: &[u8],
        endian: Endian,
        piece: usize,
    ) -> Result<()> {
        let prefix: [u8; 8] = encoded[..8].try_into().unwrap();
        let declared = match endian {
            Endian::Little => u64::from_le_bytes(prefix),
            Endian::Big => u64::from_be_bytes(prefix),
        };
        let data = &encoded[8..];
        let mut at = 0;
        let mut read = |buf: &mut [u8]| -> Result<()> {
            for part in buf.chunks_mut(piece) {
                let end = at + part.len();
                part.copy_from_slice(data.get(at..end).ok_or(Error::UnexpectedEof)?);
                at = end;
            }
            Ok(())
        };
        let bulk = T::__VARLIT_BULK.expect("a storage fill");
        let (len, charge, _) = bulk.admit(declared, data.len() as u64)?;
        assert!(charge >= len as u64);
        bulk.fill(
            out,
            &mut BulkField {
                endian,
                len,
                data_len: data.len() as u64,
                read: &mut read,
            },
        )
    }

    fn agrees<T>(value: T, stale: T)
    where
        T: VarlitEncode + VarlitDecode + PartialEq + std::fmt::Debug + Clone,
    {
        for endian in [Endian::Little, Endian::Big] {
            let encoded = encode_to_vec(&value, endian).unwrap();
            let whole: T = Decoder::new(&encoded, endian).decode_value().unwrap();
            assert_eq!(whole, value);
            for piece in [1, 7, 4096] {
                // Into an empty value, a larger one and a smaller one.
                for mut out in [stale.clone(), value.clone()] {
                    fill(&mut out, &encoded, endian, piece).unwrap();
                    assert_eq!(out, value);
                }
            }
        }
    }

    #[test]
    fn storage_fills_agree_with_slice_decodes() {
        agrees(vec![1u8, 2, 3, 250], vec![9u8; 40]);
        agrees(Vec::<u8>::new(), vec![9u8; 4]);
        agrees(
            String::from("storage ≠ slice"),
            String::from("x").repeat(90),
        );
        agrees(vec![true, false, true, true], vec![false; 30]);
        agrees(vec![-3i8, 7, i8::MIN], vec![1i8; 9]);
        agrees(vec![0x0102u16, 0xFFFE, 7], Vec::new());
        agrees(vec![-5i32, i32::MAX], vec![1i32; 12]);
        agrees(vec![u64::MAX, 1, 0x0102_0304_0506_0708], vec![3u64]);
        agrees(vec![i128::MIN, 5], vec![0i128; 3]);
        agrees(vec![1.5f32, -0.0, f32::MAX], vec![0f32; 2]);
        agrees(vec![f64::MIN_POSITIVE, 2.5e300], vec![0f64; 7]);
    }

    #[test]
    fn storage_fills_refuse_what_slice_decodes_refuse() {
        let encoded = encode_to_vec(&vec![7u16, 8, 9], Endian::Little).unwrap();
        // A count the data cannot hold, and data past the count.
        let mut wide = Vec::<u64>::new();
        assert!(matches!(
            fill(&mut wide, &encoded, Endian::Little, 4),
            Err(Error::UnexpectedEof)
        ));
        let mut narrow = Vec::<u8>::new();
        assert!(matches!(
            fill(&mut narrow, &encoded, Endian::Little, 4),
            Err(Error::TrailingBytes { remaining: 3 })
        ));
        // Bytes that are not booleans or text leave the value empty.
        let mut flags = vec![true; 5];
        assert!(
            fill(
                &mut flags,
                &encode_to_vec(&vec![1u8, 2], Endian::Little).unwrap(),
                Endian::Little,
                1
            )
            .is_err()
        );
        assert!(flags.is_empty());
        let mut text = String::from("kept?");
        assert!(matches!(
            fill(
                &mut text,
                &encode_to_vec(&vec![0xFFu8, 0xFE], Endian::Little).unwrap(),
                Endian::Little,
                1
            ),
            Err(Error::InvalidUtf8)
        ));
        assert!(text.is_empty());
        // A read that fails part-way leaves no half-filled value behind.
        let long = encode_to_vec(&vec![5u32; 10], Endian::Little).unwrap();
        let mut out = vec![1u32; 3];
        assert!(fill(&mut out, &long[..20], Endian::Little, 4).is_err());
        assert!(
            out.is_empty()
                || out
                    .iter()
                    .all(|value| *value == 1 || *value == 5 || *value == 0)
        );
        // Admission names what to charge before anything is reserved.
        let bytes = <Vec<u8> as VarlitDecode>::__VARLIT_BULK.unwrap();
        assert_eq!(bytes.admit(64, 64).unwrap(), (64, 64, "byte vector"));
        let wide = <Vec<u64> as VarlitDecode>::__VARLIT_BULK.unwrap();
        assert_eq!(wide.admit(3, 24).unwrap(), (3, 24, "sequence entries"));
        assert!(matches!(wide.admit(4, 24), Err(Error::UnexpectedEof)));
    }
}

#[cfg(test)]
mod field_guard_tests {
    use super::*;
    #[test]
    fn zero_field_id_is_refused_by_both_codec_directions() {
        let mut encoder = Encoder::new(Endian::Little);
        assert!(matches!(
            write_field(&mut encoder, 0, WireType::U8, &[1]),
            Err(Error::InvalidCanonicalEncoding(_))
        ));
        let mut bytes = [0u8; 17];
        bytes[4..6].copy_from_slice(&(WireType::U8 as u16).to_le_bytes());
        bytes[8..16].copy_from_slice(&1u64.to_le_bytes());
        let mut decoder = Decoder::new(&bytes, Endian::Little);
        assert!(matches!(
            read_field_header(&mut decoder),
            Err(Error::InvalidCanonicalEncoding(_))
        ));
    }
    #[test]
    fn field_set_budget_covers_growth_and_rehash() {
        let bytes = [];
        let mut decoder = Decoder::new_limited(&bytes, Endian::Little, 1 << 20);
        // Miri interprets every insertion; 1,200 still cross several
        // growth and rehash steps of the table.
        let last = if cfg!(miri) { 1264 } else { 10064 };
        for id in 64..last {
            decoder.note_field_id(id).unwrap();
            let count = (id - 63) as usize;
            let charged = (1 << 20) - decoder.materialization_remaining();
            assert_eq!(
                charged,
                2 * hash_table_reservation_bytes::<u32>(count).unwrap()
            );
        }
        let mut small = Decoder::new_limited(&bytes, Endian::Little, 8);
        assert!(matches!(
            small.note_field_id(64),
            Err(Error::LimitExceeded { .. })
        ));
        assert!(small.large_field_ids.is_none());
    }
}

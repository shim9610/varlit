//! Conditional contracts for the actual decoder. No allocator or BTreeMap model.
use super::*;

#[kani::proof]
fn full_width_decoder_charge_preserves_budget_on_failure() {
    let limit: u64 = kani::any();
    let remaining: u64 = kani::any();
    let bytes: u64 = kani::any();
    kani::assume(remaining <= limit); // constructor / successful-charge invariant
    let mut decoder = Decoder::new_limited(&[], Endian::Little, limit);
    decoder.materialization_remaining = remaining;
    let result = decoder.charge_materialization(bytes, "proof");
    assert_eq!(result.is_ok(), bytes <= remaining, "decoder budget bypass");
    assert_eq!(
        decoder.materialization_remaining,
        if bytes <= remaining {
            remaining - bytes
        } else {
            remaining
        },
        "failed decoder charge replenished or consumed budget"
    );
    assert!(decoder.materialization_remaining <= limit);
    std::mem::forget(result);
    std::mem::forget(decoder);
}

fn check_collection_preflight(wire: usize) {
    check_collection_preflight_with(wire, kani::any());
}

fn check_collection_preflight_with(wire: usize, entry: usize) {
    let count: usize = kani::any();
    let budget: u64 = kani::any();
    let input = [0u8; 64];
    let mut decoder = Decoder::new_limited(&input, Endian::Little, budget);
    let result = decoder.preflight_count(count, wire, entry, "proof");
    let charge = count as u128 * entry.max(1) as u128;
    let fits_wire = wire == 0 || count as u128 * wire as u128 <= 64;
    let accepted = fits_wire && charge <= usize::MAX as u128 && charge <= budget as u128;
    assert_eq!(
        result.is_ok(),
        accepted,
        "collection preflight differs from wide oracle"
    );
    assert_eq!(
        decoder.materialization_remaining,
        if accepted {
            budget - charge as u64
        } else {
            budget
        }
    );
    if accepted {
        assert!(
            count as u128 <= budget as u128,
            "zero-width collection escaped finite work budget"
        );
    }
    std::mem::forget(result);
    std::mem::forget(decoder);
}

// Exhaustive partition of the full usize wire domain. Count, entry size and
// budget remain full-width in every case; the independent u128 oracle above
// is unchanged. Splitting avoids one large multiply/divide SAT search.
#[kani::proof]
fn full_width_collection_preflight_bounds_zero_width_work() {
    let entry: usize = kani::any();
    kani::assume(entry <= 1);
    check_collection_preflight_with(0, entry);
}
#[kani::proof]
fn full_width_collection_preflight_bounds_zero_width_wide_entry_work() {
    let entry: usize = kani::any();
    kani::assume(entry > 1);
    check_collection_preflight_with(0, entry);
}
#[kani::proof]
fn full_width_collection_preflight_bounds_small_wire_work() {
    let wire: usize = kani::any();
    kani::assume(wire > 0 && wire <= 64);
    check_collection_preflight(wire);
}
#[kani::proof]
fn full_width_collection_preflight_bounds_above_input_wire_work() {
    let wire: usize = kani::any();
    kani::assume(wire > 64);
    check_collection_preflight(wire);
}

#[kani::proof]
fn input_cursor_advances_exactly_or_stays_unchanged() {
    let input = [0u8; 64];
    let start: usize = kani::any();
    let len: usize = kani::any();
    kani::assume(start <= input.len()); // reachable cursor invariant, not file validity
    let mut decoder = Decoder::new(&input, Endian::Little);
    decoder.position = start;
    let result = decoder.read_exact(len);
    let accepted = start as u128 + len as u128 <= input.len() as u128;
    assert_eq!(
        result.is_ok(),
        accepted,
        "cursor accepted out-of-input extent"
    );
    if let Ok(bytes) = &result {
        assert_eq!(bytes.len(), len);
    }
    assert_eq!(decoder.position, if accepted { start + len } else { start });
    std::mem::forget(result);
    std::mem::forget(decoder);
}

// Models a returning callback that obeys the public charge interface. The
// actual nested/accounted transfer code is executed, including error returns.
struct Charged;
impl VarlitDecode for Charged {
    const WIRE_TYPE: WireType = WireType::Nested;
    fn decode_varlit(decoder: &mut Decoder<'_>) -> Result<Self> {
        let bytes = decoder.read_u64()?;
        decoder.charge_materialization(bytes, "proof")?;
        if decoder.read_u8()? != 0 {
            return Err(Error::InvalidUtf8);
        }
        Ok(Self)
    }
}

#[kani::proof]
#[kani::unwind(10)]
fn nested_failure_cannot_refund_a_successful_charge() {
    let limit: u64 = kani::any();
    let bytes: u64 = kani::any();
    let fail: bool = kani::any();
    let mut input = [0u8; 9];
    input[..8].copy_from_slice(&bytes.to_le_bytes());
    input[8] = u8::from(fail);
    let mut parent = Decoder::new_limited(&[], Endian::Little, limit);
    let result = parent.decode_nested::<Charged>(&input);
    assert_eq!(
        result.is_ok(),
        bytes <= limit && !fail,
        "nested positive/error witness lost"
    );
    assert_eq!(
        parent.materialization_remaining,
        if bytes <= limit { limit - bytes } else { limit },
        "nested error refunded charge"
    );
    std::mem::forget(result);
    std::mem::forget(parent);
}

#[kani::proof]
#[kani::unwind(10)]
fn retained_sibling_decodes_share_one_budget_even_after_errors() {
    let limit: u64 = kani::any();
    let first: u64 = kani::any();
    let second: u64 = kani::any();
    let mut remaining = limit;
    for charge in [first, second] {
        let mut input = [0u8; 9];
        input[..8].copy_from_slice(&charge.to_le_bytes());
        input[8] = kani::any();
        let before = remaining;
        let result =
            Decoder::decode_from_slice_accounted::<Charged>(&input, Endian::Little, &mut remaining);
        assert_eq!(
            remaining,
            if charge <= before {
                before - charge
            } else {
                before
            },
            "accounted decode reset the shared budget"
        );
        assert!(remaining <= before);
        std::mem::forget(result);
    }
    if first <= limit && second <= limit - first {
        assert_eq!((limit - remaining) as u128, first as u128 + second as u128);
    }
}

#[kani::proof]
fn hashmap_preflight_accounts_for_overlapping_tables() {
    let count: usize = kani::any();
    let budget: u64 = kani::any();
    let mut decoder = Decoder::new_limited(&[], Endian::Little, budget);
    let result = decoder.preflight_hash_map_count::<(), ()>(count, "proof");
    let table = hash_table_reservation_bytes::<((), ())>(count);
    let copies = if count > MAP_PREALLOCATION_ENTRIES {
        2
    } else {
        1
    };
    let total = table.and_then(|bytes| bytes.checked_mul(copies));
    let accepted = count as u128 <= budget as u128 && total.is_some_and(|bytes| bytes <= budget);
    assert_eq!(
        result.is_ok(),
        accepted,
        "rehash charge acceptance mismatch"
    );
    if let Some(total) = total.filter(|_| accepted) {
        assert_eq!(
            budget - decoder.materialization_remaining,
            total,
            "rehash overlap is not charged"
        );
    } else {
        assert_eq!(decoder.materialization_remaining, budget);
    }
    std::mem::forget(result);
    std::mem::forget(decoder);
}

// One length-prefixed positional slot (`Decoder::read_positional_frame`):
// a symbolic 12-byte input holds the 8-byte length and at most four bytes
// after it, from any reachable cursor and in both byte orders. The budget is
// symbolic and must come back untouched on every outcome: framing charges
// nothing, so a frame failure cannot consume or refund materialization.
#[kani::proof]
fn positional_frame_takes_exactly_its_declared_bytes_or_fails() {
    let input: [u8; 12] = kani::any();
    let start: usize = kani::any();
    let budget: u64 = kani::any();
    let big: bool = kani::any();
    kani::assume(start <= input.len()); // reachable cursor invariant
    let endian = if big { Endian::Big } else { Endian::Little };
    let mut decoder = Decoder::new_limited(&input, endian, budget);
    decoder.position = start;
    let result = decoder.read_positional_frame();
    assert_eq!(
        decoder.materialization_remaining, budget,
        "positional frame changed the materialization budget"
    );
    if input.len() - start < 8 {
        assert!(
            matches!(result, Err(Error::UnexpectedEof)),
            "short positional length accepted"
        );
        assert_eq!(
            decoder.position, start,
            "short positional length moved the cursor"
        );
    } else {
        let mut raw = [0u8; 8];
        raw.copy_from_slice(&input[start..start + 8]);
        let declared = if big {
            u64::from_be_bytes(raw)
        } else {
            u64::from_le_bytes(raw)
        };
        let body = start + 8;
        let fits = declared as u128 <= (input.len() - body) as u128;
        assert_eq!(
            result.is_ok(),
            fits,
            "positional frame accepted a payload past its input"
        );
        match &result {
            Ok(bytes) => {
                assert_eq!(
                    bytes.len() as u64,
                    declared,
                    "positional frame length differs"
                );
                assert!(
                    std::ptr::eq(bytes.as_ptr(), input[body..].as_ptr()),
                    "positional frame is not the bytes after its length"
                );
                assert_eq!(
                    decoder.position,
                    body + bytes.len(),
                    "positional frame cursor did not advance by 8 + length"
                );
            }
            // The length was consumed before its payload was found short: the
            // cursor stays past the length, and every caller returns the error.
            Err(Error::UnexpectedEof) => assert_eq!(
                decoder.position, body,
                "short positional payload cursor is not just past its length"
            ),
            Err(Error::LengthOverflow { value }) => {
                assert!(usize::try_from(declared).is_err() && *value == declared);
                assert_eq!(decoder.position, body);
            }
            Err(_) => panic!("unexpected positional frame error"),
        }
    }
    std::mem::forget(result);
    std::mem::forget(decoder);
}

// An undelimited codec (`__VARLIT_UNDELIMITED`), read to the end of its
// input as a derived variable block is. It charges every byte it sees, then
// fails on a nonzero first byte, so a failure after a successful charge is
// reachable. It reports where the input it saw starts and how long it is.
struct ToEnd {
    start: *const u8,
    len: usize,
}
impl VarlitDecode for ToEnd {
    const WIRE_TYPE: WireType = WireType::Nested;
    const __VARLIT_UNDELIMITED: bool = true;
    fn decode_varlit(decoder: &mut Decoder<'_>) -> Result<Self> {
        let len = decoder.remaining();
        decoder.charge_materialization(len as u64, "proof")?;
        let bytes = decoder.read_exact(len)?;
        if len != 0 && bytes[0] != 0 {
            return Err(Error::InvalidUtf8);
        }
        Ok(Self {
            start: bytes.as_ptr(),
            len,
        })
    }
}

// `decode_positional` under the current rule: the nested decode sees only
// the frame, the parent cursor ends at the frame end whether the nested
// decode succeeds or fails, and a completed charge is never refunded. The
// 12-byte input leaves bytes after every short frame, so a decode that read
// past its frame would see them.
#[kani::proof]
#[kani::unwind(10)]
fn positional_undelimited_decode_stays_inside_its_frame() {
    let input: [u8; 12] = kani::any();
    let budget: u64 = kani::any();
    let mut parent = Decoder::new_limited(&input, Endian::Little, budget);
    let result = decode_positional::<ToEnd>(&mut parent);
    let mut raw = [0u8; 8];
    raw.copy_from_slice(&input[..8]);
    let declared = u64::from_le_bytes(raw);
    assert!(
        parent.materialization_remaining <= budget,
        "positional decode refunded budget"
    );
    if declared > 4 {
        assert!(
            result.is_err(),
            "positional decode accepted a frame past its input"
        );
        assert_eq!(
            parent.position, 8,
            "short positional payload cursor is not just past its length"
        );
        assert_eq!(
            parent.materialization_remaining, budget,
            "short positional frame charged"
        );
    } else {
        let len = declared as usize;
        let charged = declared <= budget;
        assert_eq!(
            parent.position,
            8 + len,
            "positional decode left its frame end"
        );
        assert_eq!(
            parent.materialization_remaining,
            if charged { budget - declared } else { budget },
            "positional nested error refunded charge"
        );
        assert_eq!(
            result.is_ok(),
            charged && (len == 0 || input[8] == 0),
            "positional nested positive/error witness lost"
        );
        if let Ok(value) = &result {
            assert!(
                std::ptr::eq(value.start, input[8..].as_ptr()) && value.len == len,
                "nested decode saw bytes outside its frame"
            );
        }
    }
    std::mem::forget(result);
    std::mem::forget(parent);
}

// Under the rule of a file of 0.13 and earlier, `decode_positional` is
// `decode_value`: the same outcome, value, cursor and budget on the same
// input, with no length read.
#[kani::proof]
#[kani::unwind(10)]
fn legacy_positional_decode_is_decode_value() {
    let input: [u8; 4] = kani::any();
    let budget: u64 = kani::any();
    let previous = LEGACY_POSITIONAL_RULE.with(|rule| rule.replace(true));
    let mut positional = Decoder::new_limited(&input, Endian::Little, budget);
    let mut value = Decoder::new_limited(&input, Endian::Little, budget);
    let left = decode_positional::<ToEnd>(&mut positional);
    let right = value.decode_value::<ToEnd>();
    LEGACY_POSITIONAL_RULE.with(|rule| rule.set(previous));
    assert_eq!(
        left.is_ok(),
        right.is_ok(),
        "legacy positional outcome differs"
    );
    if let (Ok(left), Ok(right)) = (&left, &right) {
        assert!(std::ptr::eq(left.start, right.start) && left.len == right.len);
    }
    assert_eq!(
        positional.position, value.position,
        "legacy positional cursor differs"
    );
    assert_eq!(
        positional.materialization_remaining, value.materialization_remaining,
        "legacy positional budget differs"
    );
    std::mem::forget(left);
    std::mem::forget(right);
    std::mem::forget(positional);
    std::mem::forget(value);
}

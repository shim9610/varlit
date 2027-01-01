//! Position arithmetic of a log region: every stream position has one place
//! in one of the 64 chunks, the place maps to a file offset or is refused,
//! and nothing in between overflows.
use super::{LOG_CHUNK0_MIN, LOG_CHUNKS, LogGeom, LogPlace};

/// Every `u64` position lies in one of the 64 chunks, for every chunk 0 of
/// two bytes or more (a file's is at least [`LOG_CHUNK0_MIN`]): the chunk
/// starts at or below the position and holds it, no other chunk does, and no
/// step overflows. The region record is one byte, so the place inside the
/// chunk is the offset itself; the split into region records is the next
/// harness.
#[kani::proof]
fn every_position_is_in_one_of_64_chunks() {
    let chunk0: u64 = kani::any();
    let position: u64 = kani::any();
    kani::assume(chunk0 >= 2);
    let geom = LogGeom {
        chunk0,
        per_record: 1,
        stride: 1,
    };
    let place = geom.locate(position).expect("a place");
    assert!(place.chunk < LOG_CHUNKS);
    let start = geom.chunk_start(place.chunk).expect("a u64 position");
    assert!(start <= position);
    assert_eq!(place.record, position - start);
    assert_eq!(place.within, 0);
    assert_eq!(place.run, 1);
    // The chunk holds the position: chunk 0 holds `chunk0` bytes, a later
    // chunk as many as all before it.
    let bytes = if place.chunk == 0 { chunk0 } else { start };
    assert_eq!(geom.chunk_bytes(place.chunk), Some(bytes));
    assert!(position - start < bytes);
    // And the chunk is the only one that does: the next one starts past the
    // position, or past every `u64` position.
    match geom.chunk_start(place.chunk + 1) {
        Some(next) => assert!(position < next),
        None => assert!(u128::from(start) + u128::from(bytes) > u128::from(u64::MAX)),
    }
    assert!(LOG_CHUNK0_MIN >= 2);
}

/// A position's place inside its chunk: the byte of the region record is
/// inside the record's payload, and the run from it is never empty, stays in
/// that payload and in the chunk, and stops only at the end of one of them.
/// One harness per region record size (an odd size, a page, the largest);
/// the chunk 0 size and the position are free. That the record and the byte
/// in it are the quotient and the remainder of the offset in the chunk is
/// the language's division.
#[kani::proof]
fn a_place_splits_its_chunk_into_region_records_of_61() {
    a_place_splits_its_chunk::<61>();
}

#[kani::proof]
fn a_place_splits_its_chunk_into_region_records_of_4096() {
    a_place_splits_its_chunk::<4096>();
}

#[kani::proof]
fn a_place_splits_its_chunk_into_region_records_of_a_gibibyte() {
    a_place_splits_its_chunk::<{ 1 << 30 }>();
}

fn a_place_splits_its_chunk<const PER: u64>() {
    let chunk0: u64 = kani::any();
    let position: u64 = kani::any();
    kani::assume(chunk0 >= 2);
    let geom = LogGeom {
        chunk0,
        per_record: PER,
        stride: PER + 32,
    };
    let place = geom.locate(position).expect("a place");
    let start = geom.chunk_start(place.chunk).expect("a u64 position");
    let bytes = geom.chunk_bytes(place.chunk).expect("a u64 length");
    let left = bytes - (position - start);
    assert!(place.within < PER);
    assert!(place.run >= 1);
    assert!(place.run <= PER - place.within);
    assert!(place.run <= left);
    // The run stops only where the file stops being contiguous.
    assert!(place.run == PER - place.within || place.run == left);
}

/// A place maps to the file offset `base + record * stride + within`, with
/// its whole run ending within `i64::MAX`, or is refused; never a wrapped
/// offset. And the first byte of the next region record of the chunk starts
/// no earlier than the run ends, so two bytes of a chunk never share a file
/// byte. Region record sizes and the framing between payloads (a header; a
/// header and a footer) are constants of each case, so the offset is a
/// product by a constant; the base and the place in the record are free.
/// The record is any `u64` for the page and the largest size; for the odd
/// size it is any of the first 65536 (a product of a wider unknown and an
/// odd stride does not decide in the proof budget; the offset is the same
/// expression for every record).
#[kani::proof]
fn a_place_maps_into_the_file_or_is_refused_61() {
    a_place_maps_into_the_file::<61>(u64::from(kani::any::<u16>()));
}

#[kani::proof]
fn a_place_maps_into_the_file_or_is_refused_4096() {
    a_place_maps_into_the_file::<4096>(kani::any());
}

#[kani::proof]
fn a_place_maps_into_the_file_or_is_refused_a_gibibyte() {
    a_place_maps_into_the_file::<{ 1 << 30 }>(kani::any());
}

fn a_place_maps_into_the_file<const PER: u64>(record: u64) {
    let stride = PER + if kani::any() { 32 } else { 64 };
    let geom = LogGeom {
        chunk0: LOG_CHUNK0_MIN,
        per_record: PER,
        stride,
    };
    let base: u64 = kani::any();
    let within: u64 = kani::any();
    let run: u64 = kani::any();
    kani::assume(within < PER && run >= 1 && run <= PER - within);
    let place = LogPlace {
        chunk: 0,
        record,
        within,
        run,
    };
    let exact = u128::from(base) + u128::from(record) * u128::from(stride) + u128::from(within);
    match geom.offset(base, place) {
        Some(at) => {
            assert!(base != 0);
            assert_eq!(u128::from(at), exact);
            assert!(at + run <= i64::MAX as u64);
            // The first byte of the next region record.
            let next = LogPlace {
                chunk: 0,
                record: record.wrapping_add(1),
                within: 0,
                run: 1,
            };
            if record < u64::MAX
                && let Some(after) = geom.offset(base, next)
            {
                assert!(at + run <= after);
            }
        }
        None => assert!(base == 0 || exact + u128::from(run) > i64::MAX as u128),
    }
}

/// A record offset names one region and one position in it: a region of
/// the eight and a position below `2^56` encode to an offset that decodes
/// to them, every offset decodes to the region and position that encode it
/// back, and an offset of the shared region is its position alone, so a
/// file without regions of its own keeps the offsets it had.
#[kani::proof]
fn a_record_offset_names_one_region_and_one_position() {
    use super::{MAX_REGIONS, POSITION_MASK, position_of, region_of, region_offset};
    let region: u8 = kani::any();
    let position: u64 = kani::any();
    kani::assume(usize::from(region) < MAX_REGIONS);
    kani::assume(position <= POSITION_MASK);
    let offset = region_offset(region, position);
    assert_eq!(region_of(offset), region);
    assert_eq!(position_of(offset), position);
    if region == 0 {
        assert_eq!(offset, position);
    }
    let any: u64 = kani::any();
    assert_eq!(region_offset(region_of(any), position_of(any)), any);
}

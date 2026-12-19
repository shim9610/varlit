//! The log region format: round trips, the stream position arithmetic
//! against a walk of the file, and every refusal.

use super::*;
use crate::matrix_tiles::RecordKind;

/// Region records of 1000 payload bytes with a header and a footer between
/// them, and the smallest chunk 0.
const GEOM: LogGeom = LogGeom {
    chunk0: LOG_CHUNK0_MIN,
    per_record: 1000,
    stride: 1064,
};
/// Where the sample file keeps chunks 0, 1 and 2 (4096, 4096 and 8192
/// stream bytes): each after the one before it, clear of [`TAKEN`].
const BASES: [u64; 3] = [10_000, 20_000, 30_000];
const FILE_LEN: u64 = 40_000;
/// The sample file's metadata record and ring.
const TAKEN: &[(u64, u64)] = &[(100, 9_000)];
const BOUNDS: LogBounds<'static> = LogBounds {
    file_len: FILE_LEN,
    taken: TAKEN,
};

fn layout(chained: bool) -> LogLayout {
    LogLayout {
        geom: GEOM,
        chained,
        own: 0,
        index: 0,
    }
}

/// A region of ten records in three chunks.
fn sample(chained: bool) -> LogRegion {
    let mut region = LogRegion::empty(layout(chained), 58);
    region.tail = TailEntry {
        end: 5000,
        records: 10,
        newest_start: 4900,
        newest_sequence: 57,
        head: chained.then_some([0xA5; 32]),
    };
    for (k, base) in BASES.into_iter().enumerate() {
        region.set_chunk(k, base);
    }
    region
}

fn staged(region: &LogRegion) -> Vec<u8> {
    let mut bytes = vec![0u8; region.layout.staged_len() as usize];
    region.encode_staged(&mut bytes);
    bytes
}

/// The whole area of `region`: the fixed part, then the staged part.
fn area(region: &LogRegion) -> Vec<u8> {
    let mut bytes = region.layout.encode().to_vec();
    bytes.extend_from_slice(&staged(region));
    bytes
}

/// Reads an area held in `bytes` as a file would serve it from offset `at`.
fn read_area(bytes: &[u8], at: u64, bounds: &LogBounds<'_>) -> Result<LogRegion> {
    read_log_region(
        at,
        &mut |offset, buf| {
            let from = usize::try_from(offset - at).expect("inside the area");
            let end = from + buf.len();
            if end > bytes.len() {
                return Err(Error::Io(std::io::Error::other("read past the area")));
            }
            buf.copy_from_slice(&bytes[from..end]);
            Ok(())
        },
        bounds,
    )
}

/// The message of a refusal that names damage.
fn refusal<T: std::fmt::Debug>(result: Result<T>) -> &'static str {
    match result {
        Err(Error::InvalidCanonicalEncoding(what)) => {
            // Every refusal names the part of the region it is about.
            assert!(
                damage_of(&Error::InvalidCanonicalEncoding(what)).is_some(),
                "{what:?} names no part"
            );
            what
        }
        other => panic!("expected named damage, got {other:?}"),
    }
}

/// A fixed part with `change` applied and its checksum made right again, so
/// the field checks behind the checksum are reached.
fn resealed(chained: bool, change: impl FnOnce(&mut [u8])) -> Vec<u8> {
    let mut fixed = layout(chained).encode().to_vec();
    change(&mut fixed);
    let crc = crc32fast::hash(&fixed[..32]);
    fixed[32..36].copy_from_slice(&crc.to_le_bytes());
    fixed
}

fn put(bytes: &mut [u8], at: usize, value: u64) {
    bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
}

/// What every region a decode accepts must satisfy, whatever bytes it came
/// from: its tail entry is consistent, and every published byte is in the
/// file, inside a region record's payload and clear of other storage.
fn assert_sound(region: &LogRegion, bounds: &LogBounds<'_>) {
    region
        .tail
        .check(region.next_sequence)
        .expect("a consistent tail");
    let end = region.tail.end;
    assert_eq!(region.file_offset(end).expect("no damage"), None);
    let probes = [
        0,
        1,
        region.tail.newest_start,
        end / 2,
        end.saturating_sub(1),
    ];
    for position in probes.into_iter().filter(|position| *position < end) {
        let (at, run) = region
            .file_offset(position)
            .expect("no damage")
            .expect("a published position");
        assert!(run >= 1 && run <= end - position);
        assert!(at + run <= bounds.file_len, "position {position}");
        for &(start, taken_end) in bounds.taken {
            assert!(at + run <= start || taken_end <= at, "position {position}");
        }
    }
}

#[test]
fn the_region_record_kind_is_version_8() {
    assert_eq!(RecordKind::LogRegion.version(), 8);
    let others = [
        RecordKind::Meta,
        RecordKind::Ring,
        RecordKind::Directory,
        RecordKind::Tile,
        RecordKind::Overflow,
        RecordKind::KeyedMeta,
        RecordKind::Heap,
    ];
    for kind in others {
        assert!(kind.version() < RecordKind::LogRegion.version(), "{kind:?}");
    }
}

#[test]
fn the_area_is_laid_out_as_documented() {
    let plain = layout(false);
    assert_eq!(LOG_FIXED_LEN, 40);
    assert_eq!(LOG_NEXT_SEQUENCE_AT, 40);
    assert_eq!(LOG_TAIL_AT, 48);
    assert_eq!(plain.tail_len(), 32);
    assert_eq!(plain.chunk_at(0), 80);
    assert_eq!(plain.chunk_at(63), 80 + 8 * 63);
    assert_eq!(plain.len(), 592);
    let chained = layout(true);
    assert_eq!(chained.tail_len(), 64);
    assert_eq!(chained.chunk_at(0), 112);
    assert_eq!(chained.len(), 624);
    assert_eq!(chained.staged_len() as usize, LOG_STAGED_MAX);

    // The bytes, field by field.
    let region = sample(true);
    let bytes = area(&region);
    assert_eq!(bytes.len(), 624);
    assert_eq!(&bytes[0..4], b"VLGR");
    assert_eq!(bytes[4..6], 1u16.to_le_bytes());
    assert_eq!(bytes[6..8], 1u16.to_le_bytes());
    assert_eq!(word(&bytes, 8), 4096);
    assert_eq!(word(&bytes, 16), 1000);
    assert_eq!(word(&bytes, 24), 1064);
    assert_eq!(bytes[32..36], crc32fast::hash(&bytes[..32]).to_le_bytes());
    assert_eq!(bytes[36..40], [0; 4]);
    assert_eq!(word(&bytes, 40), 58);
    assert_eq!(word(&bytes, 48), 5000);
    assert_eq!(word(&bytes, 56), 10);
    assert_eq!(word(&bytes, 64), 4900);
    assert_eq!(word(&bytes, 72), 57);
    assert_eq!(bytes[80..112], [0xA5; 32]);
    assert_eq!(word(&bytes, 112), 10_000);
    assert_eq!(word(&bytes, 120), 20_000);
    assert_eq!(word(&bytes, 128), 30_000);
    assert!(bytes[136..].iter().all(|byte| *byte == 0));
    // Without the chain the flag is clear and the offsets follow 32 bytes
    // sooner.
    let bytes = area(&sample(false));
    assert_eq!(bytes[6..8], [0; 2]);
    assert_eq!(word(&bytes, 80), 10_000);
}

#[test]
fn an_area_round_trips_in_both_forms() {
    for chained in [false, true] {
        let region = sample(chained);
        let bytes = area(&region);
        let read = read_area(&bytes, 7_000_000, &BOUNDS).expect("a valid area");
        assert_eq!(read, region);
        assert_eq!(read.tail.head.is_some(), chained);
        assert_eq!(read.tail.len(), read.layout.tail_len());
        assert_eq!(area(&read), bytes);
        assert_sound(&read, &BOUNDS);

        let empty = LogRegion::empty(layout(chained), 3);
        let read = read_area(&area(&empty), 0, &BOUNDS).expect("an empty region");
        assert_eq!(read, empty);
        assert_eq!(read.file_offset(0).expect("no damage"), None);
    }
}

#[test]
fn an_area_is_read_in_two_reads_of_its_own_bytes() {
    for chained in [false, true] {
        let bytes = area(&sample(chained));
        let mut reads = Vec::new();
        read_log_region(
            500,
            &mut |offset, buf| {
                reads.push((offset, buf.len()));
                let from = (offset - 500) as usize;
                buf.copy_from_slice(&bytes[from..from + buf.len()]);
                Ok(())
            },
            &BOUNDS,
        )
        .expect("a valid area");
        assert_eq!(reads, [(500, 40), (540, bytes.len() - 40)]);
    }
    // A read that fails is the caller's error, unchanged.
    let failed = read_log_region(
        0,
        &mut |_, _| Err(Error::Io(std::io::Error::other("no file"))),
        &BOUNDS,
    );
    assert!(matches!(failed, Err(Error::Io(_))));
}

/// Walks the file as a writer lays three chunks out and checks that every
/// stream position is where the arithmetic says, in stream order.
#[test]
fn every_position_is_where_a_walk_of_the_file_finds_it() {
    let mut position = 0u64;
    let mut last = 0u64;
    for (k, base) in (0u64..).zip(BASES) {
        let bytes = GEOM.chunk_bytes(k).expect("a small chunk");
        assert_eq!(GEOM.chunk_start(k), Some(position));
        let mut left = bytes;
        let mut payload = base;
        let mut record = 0u64;
        while left > 0 {
            let here = left.min(GEOM.per_record);
            for within in 0..here {
                let place = GEOM.locate(position).expect("a place");
                assert_eq!(
                    (place.chunk, place.record, place.within),
                    (k, record, within)
                );
                assert_eq!(place.run, here - within, "position {position}");
                let at = GEOM.offset(base, place).expect("inside the file");
                assert_eq!(at, payload + within);
                assert!(at > last, "positions rise through the file");
                last = at;
                position += 1;
            }
            left -= here;
            payload += GEOM.stride;
            record += 1;
        }
        assert_eq!(GEOM.chunk_end(k, base), Some(last + 1));
    }
    assert_eq!(position, GEOM.capacity(3));
    assert_eq!(GEOM.capacity(0), 0);
    assert_eq!(GEOM.capacity(1), 4096);
}

/// Reading the published stream run by run reads every byte once and stops
/// at the published end.
#[test]
fn runs_cover_the_published_stream_once() {
    let mut region = sample(false);
    region.tail.end = 9_500;
    region.tail.newest_start = 9_000;
    let mut position = 0;
    let mut pieces = 0;
    while let Some((at, run)) = region.file_offset(position).expect("no damage") {
        let place = GEOM.locate(position).expect("a place");
        assert_eq!(
            at,
            BASES[place.chunk as usize] + place.record * GEOM.stride + place.within
        );
        assert!(run >= 1);
        position += run;
        pieces += 1;
    }
    assert_eq!(position, 9_500);
    // Five region records in chunk 0, five in chunk 1, two in chunk 2.
    assert_eq!(pieces, 12);
    assert_eq!(region.file_offset(9_500).expect("no damage"), None);
    assert_eq!(region.file_offset(u64::MAX).expect("no damage"), None);
}

#[test]
fn sixty_four_chunks_hold_every_position() {
    for chunk0 in [2, 3, LOG_CHUNK0_MIN, 1 << 30, (1 << 40) + 7, u64::MAX] {
        let geom = LogGeom {
            chunk0,
            per_record: 1 << 20,
            stride: (1 << 20) + 32,
        };
        for position in [
            0,
            1,
            chunk0 - 1,
            chunk0,
            chunk0.saturating_add(1),
            u64::MAX / 2,
            u64::MAX,
        ] {
            let place = geom.locate(position).expect("a place");
            assert!(place.chunk < LOG_CHUNKS);
            // The chunk by division: chunk k >= 1 holds the positions whose
            // quotient by chunk 0's size is in [2^(k-1), 2^k).
            let by_division = match position / chunk0 {
                0 => 0,
                quotient => u64::from(quotient.ilog2()) + 1,
            };
            assert_eq!(place.chunk, by_division, "{chunk0} {position}");
            let start = geom.chunk_start(place.chunk).expect("a position");
            assert!(start <= position);
            assert_eq!(
                u128::from(start)
                    + u128::from(place.record) * u128::from(geom.per_record)
                    + u128::from(place.within),
                u128::from(position)
            );
            assert!(place.run >= 1);
        }
        assert_eq!(geom.capacity(64), u64::MAX);
    }
    // Chunk boundaries of an odd chunk 0, one position either side.
    let odd = LogGeom {
        chunk0: 4097,
        per_record: 7,
        stride: 39,
    };
    for k in 1..52u64 {
        let start = odd.chunk_start(k).expect("a position");
        assert_eq!(start, 4097 << (k - 1));
        assert_eq!(odd.locate(start - 1).map(|place| place.chunk), Some(k - 1));
        assert_eq!(odd.locate(start).map(|place| place.chunk), Some(k));
        assert_eq!(odd.locate(start + 1).map(|place| place.chunk), Some(k));
    }
    // The last position of a chunk and the first of the next.
    let place = GEOM.locate(4095).expect("a place");
    assert_eq!(
        (place.chunk, place.record, place.within, place.run),
        (0, 4, 95, 1)
    );
    let place = GEOM.locate(4096).expect("a place");
    assert_eq!(
        (place.chunk, place.record, place.within, place.run),
        (1, 0, 0, 1000)
    );
    let place = GEOM.locate(u64::MAX).expect("a place");
    assert_eq!(place.chunk, 52);
    // A one-byte chunk 0 would leave the upper half of the positions
    // without a chunk; no file may declare one.
    let tiny = LogGeom {
        chunk0: 1,
        per_record: 1,
        stride: 33,
    };
    assert!(!tiny.admitted());
    assert_eq!(tiny.locate(1 << 63), None);
    assert_eq!(
        tiny.locate((1 << 63) - 1).map(|place| place.chunk),
        Some(63)
    );
    // Shapes with nothing to divide by have no place at all.
    assert_eq!(LogGeom { chunk0: 0, ..GEOM }.locate(0), None);
    assert_eq!(
        LogGeom {
            per_record: 0,
            ..GEOM
        }
        .locate(0),
        None
    );
    assert_eq!(
        LogGeom {
            per_record: 0,
            ..GEOM
        }
        .chunk_end(0, 100),
        None
    );
}

#[test]
fn an_offset_past_every_file_offset_is_refused_not_wrapped() {
    let place = GEOM.locate(0).expect("a place");
    assert_eq!(GEOM.offset(0, place), None, "no chunk");
    let top = i64::MAX as u64;
    assert_eq!(GEOM.offset(top - 1000, place), Some(top - 1000));
    assert_eq!(GEOM.offset(top - 999, place), None);
    assert_eq!(GEOM.offset(u64::MAX, place), None);
    let far = LogPlace {
        chunk: 0,
        record: u64::MAX,
        within: 0,
        run: 1,
    };
    assert_eq!(GEOM.offset(100, far), None);
    // Chunk sizes that are not `u64` lengths belong to no file.
    assert_eq!(GEOM.chunk_bytes(53), None);
    assert_eq!(GEOM.chunk_start(64), None);
    assert_eq!(GEOM.chunk_start(u64::MAX), None);
    assert_eq!(GEOM.chunk_end(53, 100), None);
    assert_eq!(GEOM.chunk_bytes(52), Some(1 << 63));
    assert_eq!(GEOM.chunk_end(52, 100), None, "longer than any file");
    assert!(GEOM.chunk_end(40, 100).is_some());
}

#[test]
fn a_damaged_fixed_part_is_refused() {
    let good = layout(true).encode();
    assert_eq!(LogLayout::decode(&good).expect("valid"), layout(true));
    assert_eq!(
        LogLayout::decode(&layout(false).encode()).expect("valid"),
        layout(false)
    );
    assert_eq!(
        refusal(LogLayout::decode(&good[..39])),
        "log region area is damaged"
    );
    assert_eq!(
        refusal(LogLayout::decode(&[])),
        "log region area is damaged"
    );

    // Any one byte changed, in any way tried: the magic, the checksum or
    // the padding catches it.
    for at in 0..good.len() {
        for mask in [0x01, 0x10, 0x80, 0xFF] {
            let mut bytes = good;
            bytes[at] ^= mask;
            assert_eq!(
                refusal(LogLayout::decode(&bytes)),
                "log region area is damaged",
                "byte {at} ^ {mask:#x}"
            );
        }
    }

    // An intact area of another version is not damage.
    for version in [0u16, 3, u16::MAX] {
        let bytes = resealed(false, |fixed| {
            fixed[4..6].copy_from_slice(&version.to_le_bytes())
        });
        assert!(matches!(
            LogLayout::decode(&bytes),
            Err(Error::StorageVersionMismatch {
                storage: "log region",
                expected: 1,
                actual,
            }) if actual == version
        ));
    }

    // Version 2 is the version of a file with own regions: one that names
    // none is damage, not another version.
    let bytes = resealed(false, |fixed| {
        fixed[4..6].copy_from_slice(&2u16.to_le_bytes())
    });
    assert_eq!(
        refusal(LogLayout::decode(&bytes)),
        "log region area names no region of the file"
    );

    // Fields behind a right checksum.
    type Change = fn(&mut [u8]);
    let table: &[(&str, Change, &str)] = &[
        (
            "an unknown flag",
            |fixed| fixed[6] = 2,
            "log region area has unknown flags",
        ),
        (
            "a high flag",
            |fixed| fixed[7] = 0x80,
            "log region area has unknown flags",
        ),
        (
            "an empty chunk 0",
            |fixed| put(fixed, 8, 0),
            "log region shape is not one a file may declare",
        ),
        (
            "a chunk 0 below the minimum",
            |fixed| put(fixed, 8, LOG_CHUNK0_MIN - 1),
            "log region shape is not one a file may declare",
        ),
        (
            "region records of no bytes",
            |fixed| put(fixed, 16, 0),
            "log region shape is not one a file may declare",
        ),
        (
            "region records past a gibibyte",
            |fixed| {
                put(fixed, 16, (1 << 30) + 1);
                put(fixed, 24, 1 << 40);
            },
            "log region shape is not one a file may declare",
        ),
        (
            "region records that never fit a u64",
            |fixed| put(fixed, 16, u64::MAX),
            "log region shape is not one a file may declare",
        ),
        (
            "no room for a header between payloads",
            |fixed| put(fixed, 24, 1000 + 31),
            "log region shape is not one a file may declare",
        ),
        (
            "payloads on top of each other",
            |fixed| put(fixed, 24, 0),
            "log region shape is not one a file may declare",
        ),
    ];
    for (name, change, expected) in table {
        for chained in [false, true] {
            let bytes = resealed(chained, change);
            assert_eq!(refusal(LogLayout::decode(&bytes)), *expected, "{name}");
        }
    }
    // The edges of what is admitted.
    let edge = resealed(false, |fixed| {
        put(fixed, 16, 1 << 30);
        put(fixed, 24, (1 << 30) + 32);
    });
    LogLayout::decode(&edge).expect("the largest region record with a bare header");
}

#[test]
fn a_tail_entry_round_trips_and_is_checked() {
    for head in [None, Some([7u8; 32])] {
        let entry = TailEntry {
            end: 5000,
            records: 10,
            newest_start: 4900,
            newest_sequence: 57,
            head,
        };
        let mut bytes = [0u8; 64];
        entry.encode(&mut bytes);
        let len = entry.len() as usize;
        assert_eq!(len, if head.is_some() { 64 } else { 32 });
        assert_eq!(
            TailEntry::decode(&bytes[..len], head.is_some(), 58).expect("valid"),
            entry
        );
        // The form is the file's, not the bytes': a length of the other
        // form is refused.
        assert_eq!(
            refusal(TailEntry::decode(&bytes[..len], head.is_none(), 58)),
            "log region tail entry has the wrong length"
        );
        assert_eq!(
            refusal(TailEntry::decode(&bytes[..len - 1], head.is_some(), 58)),
            "log region tail entry has the wrong length"
        );
        let empty = TailEntry::empty(head);
        empty.encode(&mut bytes);
        assert_eq!(
            TailEntry::decode(&bytes[..len], head.is_some(), 0).expect("empty"),
            empty
        );
    }

    // (end, records, newest start, newest sequence, next sequence).
    let accepted: &[[u64; 5]] = &[
        [0, 0, 0, 0, 0],
        [0, 0, 0, 0, u64::MAX],
        [32, 1, 0, 0, 1],
        [32, 1, 0, 900, 901],
        [64, 2, 32, 1, 2],
        [5000, 10, 4900, 57, 58],
        [5000, 2, 4900, 57, u64::MAX],
        [i64::MAX as u64, 2, 32, u64::MAX - 1, u64::MAX],
    ];
    for [end, records, newest_start, newest_sequence, next] in accepted.iter().copied() {
        let entry = TailEntry {
            end,
            records,
            newest_start,
            newest_sequence,
            head: None,
        };
        entry
            .check(next)
            .unwrap_or_else(|error| panic!("{entry:?}: {error}"));
    }

    let refused: &[([u64; 5], &str)] = &[
        (
            [1 << 63, 1, 0, 0, 1],
            "log region end is past every file offset",
        ),
        (
            [u64::MAX, 1, 0, 0, 1],
            "log region end is past every file offset",
        ),
        ([32, 0, 0, 0, 1], "an empty log region names a record"),
        ([0, 0, 1, 0, 1], "an empty log region names a record"),
        ([0, 0, 0, 1, 2], "an empty log region names a record"),
        (
            [0, 1, 0, 0, 1],
            "log region newest record does not end at the region's end",
        ),
        (
            [5000, 10, 5000, 57, 58],
            "log region newest record does not end at the region's end",
        ),
        (
            [5000, 10, 5001, 57, 58],
            "log region newest record does not end at the region's end",
        ),
        (
            [5000, 10, u64::MAX, 57, 58],
            "log region newest record does not end at the region's end",
        ),
        (
            [5000, 10, 4969, 57, 58],
            "log region newest record does not end at the region's end",
        ),
        (
            [5000, 1, 4900, 57, 58],
            "log region record count does not fit below its newest record",
        ),
        (
            [5000, 2, 0, 57, 58],
            "log region record count does not fit below its newest record",
        ),
        (
            [5000, 155, 4900, 900, 901],
            "log region record count does not fit below its newest record",
        ),
        (
            [5000, u64::MAX, 4900, 900, 901],
            "log region record count does not fit below its newest record",
        ),
        (
            [5000, 10, 4900, 8, 58],
            "log region record count is past its newest sequence",
        ),
        (
            [5000, 10, 4900, 58, 58],
            "log region newest sequence is not below the file's next sequence",
        ),
        (
            [5000, 10, 4900, 57, 0],
            "log region newest sequence is not below the file's next sequence",
        ),
        (
            [5000, 10, 4900, u64::MAX, u64::MAX],
            "log region newest sequence is not below the file's next sequence",
        ),
    ];
    for ([end, records, newest_start, newest_sequence, next], expected) in refused.iter().copied() {
        let entry = TailEntry {
            end,
            records,
            newest_start,
            newest_sequence,
            head: None,
        };
        assert_eq!(
            refusal(entry.check(next)),
            expected,
            "{entry:?} next {next}"
        );
        // The same through the bytes, in both forms.
        for chained in [false, true] {
            let mut region = sample(chained);
            region.next_sequence = next;
            region.tail = TailEntry {
                head: chained.then_some([1; 32]),
                ..entry
            };
            let bytes = area(&region);
            let wide = LogBounds {
                file_len: i64::MAX as u64,
                taken: &[],
            };
            let read = read_area(&bytes, 0, &wide);
            assert!(read.is_err(), "{entry:?} next {next}");
        }
    }
}

#[test]
fn damaged_chunk_offsets_are_refused() {
    type Change = fn(&mut LogRegion);
    let table: &[(&str, Change, &str)] = &[
        (
            "a chunk after a missing one",
            |region| region.set_chunk(1, 0),
            "log region has a chunk after a missing one",
        ),
        (
            "chunk 0 missing under later chunks",
            |region| region.set_chunk(0, 0),
            "log region has a chunk after a missing one",
        ),
        (
            "a far chunk with nothing before it",
            |region| region.set_chunk(63, 39_000),
            "log region has a chunk after a missing one",
        ),
        (
            "a chunk that ends past the file",
            |region| region.set_chunk(2, FILE_LEN - 8_703),
            "log region chunk is not inside the file",
        ),
        (
            "a chunk past the file",
            |region| region.set_chunk(2, FILE_LEN + 64),
            "log region chunk is not inside the file",
        ),
        (
            "a chunk at the top of the offsets",
            |region| region.set_chunk(2, u64::MAX),
            "log region chunk is not inside the file",
        ),
        (
            "a chunk past every file offset",
            |region| region.set_chunk(2, i64::MAX as u64),
            "log region chunk is not inside the file",
        ),
        (
            "a chunk whose size no file holds",
            |region| {
                for k in 3..64 {
                    region.set_chunk(k, 39_000);
                }
            },
            "log region chunk is not inside the file",
        ),
        (
            "two chunks at one place",
            |region| region.set_chunk(1, 10_000),
            "log region chunk does not start after the one before it",
        ),
        (
            "a chunk before the one before it",
            |region| region.set_chunk(2, 9_100),
            "log region chunk does not start after the one before it",
        ),
        (
            "a chunk inside the one before it",
            |region| region.set_chunk(1, 12_000),
            "log region chunk does not start after the one before it",
        ),
        (
            "a chunk in the framing of the one before it",
            |region| region.set_chunk(1, 14_352 + 63),
            "log region chunk does not start after the one before it",
        ),
        (
            "a chunk with no header before its payload",
            |region| {
                *region = LogRegion::empty(region.layout, 0);
                region.set_chunk(0, 31);
            },
            "log region chunk does not start after the one before it",
        ),
        (
            "a chunk inside other storage",
            |region| {
                *region = LogRegion::empty(region.layout, 0);
                region.set_chunk(0, 1_000);
            },
            "log region chunk overlaps other storage",
        ),
        (
            "a chunk that runs into other storage",
            |region| {
                *region = LogRegion::empty(region.layout, 0);
                region.set_chunk(0, 64);
            },
            "log region chunk overlaps other storage",
        ),
        (
            "a chunk whose header is other storage's last bytes",
            |region| region.set_chunk(0, 9_000 + 31),
            "log region chunk overlaps other storage",
        ),
        (
            "an end past the chunks",
            |region| {
                region.tail.end = 16_385;
                region.tail.newest_start = 16_000;
            },
            "log region end is past its chunks",
        ),
        (
            "an end with no chunk",
            |region| {
                for k in 0..3 {
                    region.set_chunk(k, 0);
                }
            },
            "log region end is past its chunks",
        ),
        (
            "an end past the only chunk",
            |region| {
                region.set_chunk(1, 0);
                region.set_chunk(2, 0);
            },
            "log region end is past its chunks",
        ),
    ];
    for (name, change, expected) in table {
        for chained in [false, true] {
            let mut region = sample(chained);
            change(&mut region);
            let read = read_area(&area(&region), 64, &BOUNDS);
            assert_eq!(refusal(read), *expected, "{name}");
        }
    }

    // The edges of what is accepted: a chunk right after other storage and
    // right after the chunk before it, a last chunk that ends with the
    // file, an end that fills the chunks, and a chunk appended ahead of the
    // end.
    let mut region = sample(false);
    region.set_chunk(0, 9_000 + 32);
    region.set_chunk(1, 9_032 + 4 * 1064 + 96 + 64);
    region.set_chunk(2, FILE_LEN - 8_704);
    region.tail.end = 16_384;
    region.tail.newest_start = 16_000;
    let read = read_area(&area(&region), 64, &BOUNDS).expect("edges");
    assert_sound(&read, &BOUNDS);
    let mut region = LogRegion::empty(layout(true), 9);
    region.set_chunk(0, 10_000);
    let read = read_area(&area(&region), 64, &BOUNDS).expect("a chunk before its first record");
    assert_eq!(read.chunk(0), 10_000);
    assert_eq!(read.chunk(1), 0);
    assert_eq!(read.chunk(64), 0);
    assert_eq!(read.chunk(u64::MAX), 0);

    // The staged part is exactly as long as the layout says.
    let bytes = staged(&sample(false));
    for len in [0, 8, bytes.len() - 1] {
        assert_eq!(
            refusal(LogRegion::decode(layout(false), &bytes[..len], &BOUNDS)),
            "log region area has the wrong length"
        );
    }
    assert_eq!(
        refusal(LogRegion::decode(layout(true), &bytes, &BOUNDS)),
        "log region area has the wrong length"
    );
    // An area at the top of the offsets is refused before its second read.
    let bytes = area(&sample(false));
    let top = read_log_region(
        u64::MAX - 8,
        &mut |_, buf| {
            buf.copy_from_slice(&bytes[..buf.len()]);
            Ok(())
        },
        &BOUNDS,
    );
    assert_eq!(refusal(top), "log region area is not inside the file");
}

/// Every byte of a valid area changed in four ways, and every word of its
/// staged part set to values at the edges: a decode refuses or returns a
/// region whose every published byte is in the file and clear of other
/// storage. It never panics.
#[test]
fn a_damaged_area_is_refused_or_still_sound() {
    let edges = [
        0,
        1,
        31,
        32,
        4095,
        4096,
        9_000,
        10_000,
        FILE_LEN - 1,
        FILE_LEN,
        u64::from(u32::MAX),
        i64::MAX as u64,
        (i64::MAX as u64) + 1,
        u64::MAX - 1,
        u64::MAX,
    ];
    for chained in [false, true] {
        let good = area(&sample(chained));
        let mut accepted = 0u32;
        let mut refused = 0u32;
        // Where the chunk offsets start: the part a refusal names is the
        // part the changed byte is in. A changed end or next sequence is
        // also answered by the check of the chunks or of the tail.
        let chunks_at = layout(chained).chunk_at(0) as usize;
        let mut try_area = |bytes: &[u8], at: usize| match read_area(bytes, 0, &BOUNDS) {
            Ok(region) => {
                assert_sound(&region, &BOUNDS);
                accepted += 1;
            }
            Err(
                error @ (Error::InvalidCanonicalEncoding(_) | Error::StorageVersionMismatch { .. }),
            ) => {
                let part = damage_of(&error).unwrap_or_else(|| panic!("{error:?} names no part"));
                match part {
                    LogDamage::Area | LogDamage::Version => assert!(at < 40, "{error:?} at {at}"),
                    LogDamage::Tail => assert!((40..chunks_at).contains(&at), "{error:?} at {at}"),
                    LogDamage::Chunks => assert!(at >= 40, "{error:?} at {at}"),
                    // Only an open, which frames the newest record, refuses
                    // that; the area's decoder reads no record.
                    LogDamage::Record => panic!("{error:?} at {at} names a record"),
                }
                refused += 1;
            }
            Err(other) => panic!("unexpected error {other:?}"),
        };
        for at in 0..good.len() {
            for mask in [0x01, 0x10, 0x80, 0xFF] {
                let mut bytes = good.clone();
                bytes[at] ^= mask;
                try_area(&bytes, at);
            }
        }
        for at in (40..good.len()).step_by(8) {
            for value in edges {
                let mut bytes = good.clone();
                put(&mut bytes, at, value);
                try_area(&bytes, at);
            }
        }
        // Both happen: a change that leaves a consistent region (a lower
        // newest sequence, a higher next sequence, another head) is taken
        // as it comes, the rest is refused.
        assert!(refused > 400, "{refused} refused");
        assert!(accepted > 0, "{accepted} accepted");
    }
}

/// Staged parts of arbitrary bytes, and of valid ones with a few words
/// redrawn: never a panic, and whatever is accepted is sound.
#[test]
fn arbitrary_staged_bytes_are_refused_or_sound() {
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let wide = LogBounds {
        file_len: i64::MAX as u64,
        taken: &[(0, 4096)],
    };
    let mut accepted = 0u32;
    for round in 0..20_000u32 {
        let chained = round % 2 == 0;
        let mut bytes = staged(&sample(chained));
        if round % 4 < 2 {
            for byte in &mut bytes {
                *byte = next() as u8;
            }
        } else {
            // Small values reach the checks behind the first ones.
            for _ in 0..1 + next() % 4 {
                let at = (next() as usize % (bytes.len() / 8)) * 8;
                let value = match next() % 3 {
                    0 => next() % 50_000,
                    1 => next() % 64,
                    _ => next(),
                };
                put(&mut bytes, at, value);
            }
        }
        let bounds = if round % 3 == 0 { &wide } else { &BOUNDS };
        match LogRegion::decode(layout(chained), &bytes, bounds) {
            Ok(region) => {
                assert_sound(&region, bounds);
                accepted += 1;
            }
            Err(error @ Error::InvalidCanonicalEncoding(_)) => {
                assert!(
                    matches!(
                        damage_of(&error),
                        Some(LogDamage::Tail | LogDamage::Chunks | LogDamage::Area)
                    ),
                    "{error:?} names no part"
                );
            }
            Err(other) => panic!("unexpected error {other:?}"),
        }
    }
    assert!(accepted > 0, "some changed areas stay valid");
}

/// The fixed part of an own region's area, and of the shared area of a file
/// with own regions: version 2, both bytes inside the checksum.
#[test]
fn an_area_of_a_file_with_own_regions_names_its_region() {
    for (own, index) in [(1u8, 0u8), (1, 1), (7, 0), (7, 7), (3, 2)] {
        let layout = LogLayout {
            geom: GEOM,
            chained: index == 0,
            own,
            index,
        };
        let fixed = layout.encode();
        assert_eq!(fixed[4..6], LOG_REGION_OWN_VERSION.to_le_bytes());
        assert_eq!(LogLayout::decode(&fixed).unwrap(), layout);
        // Bytes 36 to 40 are checked: any change is damage.
        for at in 36..40 {
            let mut bytes = fixed;
            bytes[at] ^= 0x01;
            assert!(LogLayout::decode(&bytes).is_err(), "byte {at}");
        }
    }
    // A version 1 area keeps the checksum it always had.
    let one = layout(false).encode();
    assert_eq!(one[32..36], crc32fast::hash(&one[..32]).to_le_bytes(),);
    assert_eq!(one[36..40], [0; 4]);
    // An own region carries no chain head, and names a region the file has.
    let refused = |own: u8, index: u8, chained: bool| {
        let mut fixed = LogLayout {
            geom: GEOM,
            chained,
            own,
            index,
        }
        .encode();
        // Reseal what `encode` sealed, so only the decoder's own checks
        // refuse.
        fixed[36] = own;
        fixed[37] = index;
        let mut hasher = crc32fast::Hasher::new();
        hasher.update(&fixed[..32]);
        hasher.update(&fixed[36..40]);
        fixed[32..36].copy_from_slice(&hasher.finalize().to_le_bytes());
        refusal(LogLayout::decode(&fixed))
    };
    assert_eq!(
        refused(2, 1, true),
        "an own log region carries a hash chain head"
    );
    assert_eq!(
        refused(2, 3, false),
        "log region area names no region of the file"
    );
    assert_eq!(
        refused(8, 0, false),
        "log region area names no region of the file"
    );
    for (own, index, chained) in [(2, 1, true), (2, 3, false), (8, 0, false)] {
        let what = refused(own, index, chained);
        assert_eq!(
            damage_of(&Error::InvalidCanonicalEncoding(what)),
            Some(LogDamage::Area)
        );
    }
}

/// A record offset names its region in the bits above the position, and
/// gives both back.
#[test]
fn a_record_offset_names_its_region() {
    for region in 0..MAX_REGIONS as u8 {
        for position in [0, 1, 4096, POSITION_MASK - 1, POSITION_MASK] {
            let offset = region_offset(region, position);
            assert_eq!(region_of(offset), region);
            assert_eq!(position_of(offset), position);
        }
    }
    assert_eq!(region_offset(0, 77), 77);
    assert_eq!(region_offset(3, 0), 3 << 56);
    // Offsets of one region keep their order, and every offset of a later
    // region is above every one of an earlier region.
    assert!(region_offset(1, 5) < region_offset(1, 6));
    assert!(region_offset(1, POSITION_MASK) < region_offset(2, 0));
    // Every offset is a file offset `i64` holds.
    assert!(region_offset(7, POSITION_MASK) <= i64::MAX as u64);
}

/// A file with own regions holds every region's end below `2^56`.
#[test]
fn an_own_regions_end_stays_below_its_position_bits() {
    let mut staged = vec![0u8; crate::width::small(layout(false).staged_len())];
    let own = LogLayout {
        geom: GEOM,
        chained: false,
        own: 1,
        index: 1,
    };
    let mut region = LogRegion::empty(own, 10);
    region.tail = TailEntry {
        end: POSITION_MASK + 1,
        records: 2,
        newest_start: POSITION_MASK + 1 - 64,
        newest_sequence: 9,
        head: None,
    };
    region.encode_staged(&mut staged);
    assert_eq!(
        refusal(LogRegion::decode(own, &staged, &BOUNDS)),
        "log region end is past every position of a region"
    );
    assert_eq!(
        damage_of(&Error::InvalidCanonicalEncoding(
            "log region end is past every position of a region"
        )),
        Some(LogDamage::Tail)
    );
}

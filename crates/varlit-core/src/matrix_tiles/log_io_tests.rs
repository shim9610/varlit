//! The splitting of a stream range into pieces, and a log region written
//! through the ring over a store whose crash keeps any of its pending
//! writes.

use super::*;
use crate::matrix_tiles::log_region::LOG_AREA_MAX_LEN;
use crate::matrix_tiles::ring_store::RingStore;
use crate::matrix_tiles::store::memory::MemStore;
use crate::matrix_tiles::wal::MIN_RING;

/// Region records of 1000 payload bytes, 32 bytes of framing between them,
/// and a chunk 0 of 4096 bytes: chunks of 4096, 4096, 8192, ... bytes.
const GEOM: LogGeom = LogGeom {
    chunk0: 4096,
    per_record: 1000,
    stride: 1032,
};

fn collect(position: u64, len: u64) -> Vec<(LogPlace, u64, u64)> {
    let mut found = Vec::new();
    pieces(&GEOM, position, len, &mut |place, done, n| {
        found.push((place, done, n));
        Ok(())
    })
    .unwrap();
    found
}

/// The file offset of a stream position when chunk `k` is at `1 << 40`
/// times `k + 1`: far apart, so no two chunks are adjacent.
fn file_offset(position: u64) -> u64 {
    let place = GEOM.locate(position).unwrap();
    GEOM.offset((place.chunk + 1) << 40, place).unwrap()
}

#[test]
fn pieces_cover_a_range_once_in_order_and_each_is_one_run_of_the_file() {
    let starts = [
        0u64, 1, 999, 1000, 1001, 4000, 4095, 4096, 4097, 8191, 16_383,
    ];
    let lens = [0u64, 1, 2, 96, 999, 1000, 1001, 4096, 4097, 9000, 20_000];
    for position in starts {
        for len in lens {
            let found = collect(position, len);
            assert_eq!(found.is_empty(), len == 0);
            let mut expected = 0u64;
            for (index, &(place, done, n)) in found.iter().enumerate() {
                assert_eq!(done, expected, "pieces follow one another");
                assert_eq!(place, GEOM.locate(position + done).unwrap());
                assert!(n >= 1 && n <= place.run);
                // Every piece but the last ends at a boundary of the file.
                if index + 1 < found.len() {
                    assert_eq!(n, place.run);
                    assert_ne!(
                        file_offset(position + done + n),
                        file_offset(position + done) + n,
                        "two pieces that are one run"
                    );
                }
                // The bytes of a piece are adjacent in the file.
                for step in [0, n / 2, n - 1] {
                    assert_eq!(
                        file_offset(position + done + step),
                        file_offset(position + done) + step
                    );
                }
                expected += n;
            }
            assert_eq!(expected, len, "position {position} length {len}");
        }
    }
}

#[test]
fn pieces_end_at_region_records_and_chunks() {
    // 100 bytes before the end of chunk 0's fifth record (which holds the
    // chunk's last 96 bytes) ... chunk 0 is records of 1000, 1000, 1000,
    // 1000 and 96 bytes.
    let found = collect(3900, 300);
    let runs: Vec<(u64, u64, u64, u64)> = found
        .iter()
        .map(|(place, _, n)| (place.chunk, place.record, place.within, *n))
        .collect();
    assert_eq!(runs, [(0, 3, 900, 100), (0, 4, 0, 96), (1, 0, 0, 104)]);
}

#[test]
fn pieces_refuse_a_range_past_every_position_and_pass_an_error_on() {
    let mut seen = 0u64;
    let result = pieces(&GEOM, u64::MAX - 4, 10, &mut |_, _, n| {
        seen += n;
        Ok(())
    });
    assert!(matches!(result, Err(Error::InvalidCanonicalEncoding(_))));
    assert_eq!(seen, 5, "the bytes that have a position were visited");
    let mut calls = 0;
    let result = pieces(&GEOM, 0, 5000, &mut |_, _, _| {
        calls += 1;
        Err(Error::InvalidMatrixLayout)
    });
    assert!(matches!(result, Err(Error::InvalidMatrixLayout)));
    assert_eq!(calls, 1);
}

/// The memory store with records framed as the file frames them (32 bytes
/// besides the payload) and a record payload limit.
#[derive(Clone)]
struct Framed {
    inner: MemStore,
    limit: u64,
}

impl TileSource for Framed {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        self.inner.read_at(offset, buf)
    }
    fn len(&self) -> Result<u64> {
        TileSource::len(&self.inner)
    }
}

impl TileStore for Framed {
    fn write_at(&mut self, offset: u64, bytes: &[u8]) -> Result<()> {
        self.inner.write_at(offset, bytes)
    }
    fn append_zeroed(&mut self, kind: RecordKind, prefix: &[u8], len: u64) -> Result<u64> {
        self.inner.append_zeroed(kind, prefix, len)
    }
    fn append_hole(&mut self, kind: RecordKind, len: u64) -> Result<(u64, u64)> {
        // The memory store's 16-byte header, then 16 more bytes of framing.
        let at = self.inner.append_zeroed(kind, &[], len + 16)?;
        Ok((at + 16, 32))
    }
    fn record_limit(&self) -> u64 {
        self.limit
    }
    fn sync(&mut self) -> Result<()> {
        self.inner.sync()
    }
}

/// A file of a ring and a metadata record that holds the ring's overflow
/// head and a log region area, the region's records written by hand: a
/// record here is any bytes of at least a header's length.
struct Fixture {
    store: Framed,
    engine: RingStore,
    writer: LogWriter,
    ring: (u64, u64),
    head_at: u64,
    area: u64,
    /// The next sequence, and every byte written, published or not.
    next_sequence: u64,
    stream: Vec<u8>,
}

/// What a handle that opens the file sees.
struct Seen {
    generation: u64,
    region: LogRegion,
    stream: Vec<u8>,
}

fn record(sequence: u64, len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| (sequence as usize * 31 + i * 7) as u8)
        .collect()
}

impl Fixture {
    fn new(limit: u64) -> Self {
        let mut store = Framed {
            inner: MemStore::new(),
            limit,
        };
        let head_at = store
            .append_zeroed(RecordKind::Meta, &[], 16 + LOG_AREA_MAX_LEN)
            .unwrap();
        let area = head_at + 16;
        let mut engine = RingStore::create(&mut store, MIN_RING, head_at).unwrap();
        let ring = (engine.ring.base, engine.ring.len);
        lay_out(&mut engine, &mut store, area).unwrap();
        store.sync().unwrap();
        let writer = LogWriter::open(&engine, &store, area, &[]).unwrap();
        assert_eq!(writer.tail().end, 0);
        Self {
            store,
            engine,
            writer,
            ring,
            head_at,
            area,
            next_sequence: 1,
            stream: Vec::new(),
        }
    }

    /// Other storage of the file: the metadata record and the ring.
    fn taken(&self) -> [(u64, u64); 2] {
        [
            (self.head_at - 16, self.area + LOG_AREA_MAX_LEN),
            (self.ring.0 - 16, self.ring.0 + self.ring.1),
        ]
    }

    fn append(&mut self, len: usize) {
        let position = self.writer.tail().end;
        // A chunk takes a sequence in a file; here it takes none.
        self.writer
            .reserve(&mut self.engine, &mut self.store, position, len as u64)
            .unwrap();
        let sequence = self.next_sequence;
        self.next_sequence += 1;
        let bytes = record(sequence, len);
        // Header and payload separately, as the file writes a record.
        self.writer
            .write(&mut self.engine, &mut self.store, position, &bytes[..32])
            .unwrap();
        self.writer
            .write(
                &mut self.engine,
                &mut self.store,
                position + 32,
                &bytes[32..],
            )
            .unwrap();
        self.writer
            .note_appended(position + len as u64, 1, position, sequence)
            .unwrap();
        self.stream.truncate(position as usize);
        self.stream.extend_from_slice(&bytes);
    }

    fn stage(&mut self) {
        self.writer
            .stage_tail(&mut self.engine, &mut self.store, self.next_sequence)
            .unwrap();
    }

    fn publish(&mut self) {
        self.stage();
        self.engine.publish(&mut self.store).unwrap();
    }

    /// Opens `store` as the next writer does and reads the whole stream.
    fn seen(&self, store: &Framed) -> Seen {
        let engine = RingStore::open(&mut store.clone(), self.ring, self.head_at).unwrap();
        let writer = LogWriter::open(&engine, store, self.area, &self.taken()).unwrap();
        let region = *writer.region();
        let map = StreamMap::new(&region);
        let mut stream = vec![0u8; region.tail.end as usize];
        map.read(&mut |at, buf| engine.read(store, at, buf), 0, &mut stream)
            .unwrap();
        Seen {
            generation: engine.published(),
            region,
            stream,
        }
    }

    /// Continues on `store` as the writer that opens it after a crash.
    fn reopen(&mut self, store: Framed) {
        self.engine = RingStore::open(&mut store.clone(), self.ring, self.head_at).unwrap();
        self.writer = LogWriter::open(&self.engine, &store, self.area, &self.taken()).unwrap();
        self.next_sequence = self.writer.region().next_sequence.max(1);
        self.stream.truncate(self.writer.tail().end as usize);
        self.store = store;
    }

    fn crashed(&self, keep: &dyn Fn(usize) -> bool) -> Framed {
        Framed {
            inner: self.store.inner.crashed_keeping(keep),
            limit: self.store.limit,
        }
    }
}

#[test]
fn records_cross_region_records_and_chunks_and_read_back() {
    let mut f = Fixture::new(1000);
    let geom = f.writer.region().layout.geom;
    assert_eq!((geom.per_record, geom.stride), (1000, 1032));
    // Sizes around a region record, a chunk and several chunks.
    let sizes = [
        32usize, 968, 1000, 1001, 33, 5000, 64, 60_000, 999, 140_000, 40, 300_000,
    ];
    let mut published = 0;
    for (round, len) in sizes.into_iter().enumerate() {
        f.append(len);
        if round % 3 == 2 {
            f.publish();
            published = f.stream.len();
        }
        let seen = f.seen(&f.store);
        assert_eq!(seen.region.tail.end as usize, published);
        assert!(seen.stream == f.stream[..published], "round {round}");
    }
    f.publish();
    let seen = f.seen(&f.store);
    assert_eq!(seen.region.tail.records, sizes.len() as u64);
    assert_eq!(seen.region.next_sequence, sizes.len() as u64 + 1);
    assert!(seen.stream == f.stream);
    // Any range, from any position.
    let map = StreamMap::new(&seen.region);
    for (position, len) in [(0usize, 1usize), (999, 2), (65_000, 70_000), (131_071, 2)] {
        let mut buf = vec![0u8; len];
        map.read(
            &mut |at, buf| f.engine.read(&f.store, at, buf),
            position as u64,
            &mut buf,
        )
        .unwrap();
        assert!(buf == f.stream[position..position + len]);
    }
}

#[test]
fn records_never_published_are_written_over_by_the_next_writer() {
    let mut f = Fixture::new(u64::MAX);
    f.append(700);
    f.publish();
    let end = f.stream.len();
    // Written, a chunk appended for them, and never published.
    f.append(100_000);
    f.append(50);
    let store = f.store.clone();
    f.reopen(store);
    assert_eq!(f.writer.tail().end as usize, end);
    assert_eq!(f.writer.region().chunk(1), 0, "the chunk was not published");
    f.append(90_000);
    f.publish();
    let seen = f.seen(&f.store);
    assert_eq!(seen.region.tail.records, 2);
    assert!(seen.stream == f.stream);
}

/// A write below the published end would change bytes a reader may hold.
#[test]
fn a_write_below_the_published_end_is_refused() {
    let mut f = Fixture::new(u64::MAX);
    f.append(64);
    f.publish();
    assert!(matches!(
        f.writer.write(&mut f.engine, &mut f.store, 63, &[0; 8]),
        Err(Error::InvalidCanonicalEncoding(_))
    ));
}

/// A publication that appends records and a chunk is two barriers: the
/// chunk and the records, then the commit frame that shows them. A crash
/// at either keeps any subset of the writes since the barrier before, and
/// the next writer sees the whole publication (the new end, every byte
/// below it, the chunk) or none of it, and continues either way.
#[test]
fn a_crash_inside_a_publication_with_a_new_chunk_recovers_all_or_nothing() {
    for barrier in 1..=2u64 {
        let mut f = Fixture::new(u64::MAX);
        let geom = f.writer.region().layout.geom;
        // Chunk 0 nearly full and published.
        f.append(geom.chunk0 as usize - 400);
        f.publish();
        let before = f.seen(&f.store);
        let old = f.stream.clone();
        // A record inside chunk 0, one into chunk 1, one inside chunk 1.
        f.append(300);
        f.append(5000);
        f.append(40);
        f.stage();
        f.store.inner.fail_sync_in(barrier);
        assert!(f.engine.publish(&mut f.store).is_err());
        let pending = f.store.inner.writes_since_sync();
        assert!((1..=14).contains(&pending), "{pending} writes pending");
        let mut adopted = 0usize;
        for mask in 0u32..1 << pending {
            let crashed = f.crashed(&|i| mask >> i & 1 == 1);
            let seen = f.seen(&crashed);
            if seen.generation == before.generation + 1 {
                assert_eq!(seen.region.tail.records, 4, "subset {mask:b}");
                assert_eq!(seen.region.next_sequence, 5);
                assert_ne!(seen.region.chunk(1), 0);
                assert!(
                    seen.stream == f.stream,
                    "subset {mask:b}: torn records were published"
                );
                adopted += 1;
            } else {
                assert_eq!(seen.generation, before.generation, "subset {mask:b}");
                assert_eq!(seen.region, before.region, "subset {mask:b}");
                assert!(seen.stream == old, "subset {mask:b}");
            }
            // The next writer continues at the end it found: over the
            // bytes of a lost publication, and past a chunk it left in the
            // file without an offset that names it.
            if mask % 5 == 0 || mask + 1 == 1 << pending {
                let mut next = Fixture {
                    store: crashed.clone(),
                    engine: RingStore::open(&mut crashed.clone(), f.ring, f.head_at).unwrap(),
                    writer: f.writer,
                    ring: f.ring,
                    head_at: f.head_at,
                    area: f.area,
                    next_sequence: 0,
                    stream: seen.stream.clone(),
                };
                next.reopen(crashed);
                next.append(77);
                next.append(9000);
                next.publish();
                let after = next.seen(&next.store);
                assert_eq!(after.region.tail.records, seen.region.tail.records + 2);
                assert!(after.stream == next.stream, "subset {mask:b}");
            }
        }
        if barrier == 1 {
            // The commit frame is written after the first barrier.
            assert_eq!(adopted, 0);
        } else {
            assert_eq!(adopted, 1, "only the whole commit frame publishes");
        }
    }
}

/// A chunk appended by a writer that crashed before publishing its offset
/// stays in the file as a record nothing names. The next writer appends its
/// own, after it, and the region reads whole.
#[test]
fn a_leaked_chunk_does_not_break_the_next_writer() {
    let mut f = Fixture::new(1000);
    let geom = f.writer.region().layout.geom;
    f.append(geom.chunk0 as usize - 100);
    f.publish();
    for round in 0..3 {
        // Into chunk 1 (and, with its 66 region records, no further).
        f.append(2000);
        f.stage();
        f.store.inner.fail_sync_in(1);
        assert!(f.engine.publish(&mut f.store).is_err());
        let leaked = f.store.inner.len();
        let crashed = f.crashed(&|_| true);
        assert_eq!(crashed.inner.len(), leaked, "round {round}");
        f.reopen(crashed);
        assert_eq!(f.writer.region().chunk(1), 0);
        assert_eq!(f.writer.tail().records, 1);
    }
    let leaked = f.store.inner.len();
    f.append(2000);
    f.append(70_000);
    f.publish();
    let seen = f.seen(&f.store);
    assert!(seen.region.chunk(1) > leaked, "the chunk is a new one");
    assert_eq!(seen.region.tail.records, 3);
    assert!(seen.stream == f.stream);
}

/// A region whose area declares a hash chain is one this build does not
/// write: its writer is refused, and nothing is appended to it.
#[test]
fn a_chained_region_is_refused_by_the_writer() {
    let f = Fixture::new(u64::MAX);
    let mut store = f.store.clone();
    let mut region = *f.writer.region();
    region.layout.chained = true;
    region.tail = TailEntry::empty(Some([0; 32]));
    store.write_at(f.area, &region.layout.encode()).unwrap();
    let mut staged = [0u8; crate::matrix_tiles::log_region::LOG_STAGED_MAX];
    let staged = &mut staged[..region.layout.staged_len() as usize];
    region.encode_staged(staged);
    store
        .write_at(
            f.area + crate::matrix_tiles::log_region::LOG_FIXED_LEN,
            staged,
        )
        .unwrap();
    let engine = RingStore::open(&mut store.clone(), f.ring, f.head_at).unwrap();
    assert!(matches!(
        LogWriter::open(&engine, &store, f.area, &f.taken()),
        Err(Error::InvalidFormatSpec(message)) if message.contains("hash chain")
    ));
}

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
        lay_out(&mut engine, &mut store, area, false, 0).unwrap();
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

/// A region whose area declares a hash chain opens with its head, and only
/// such a region takes one.
#[test]
fn a_chained_region_carries_a_head_and_an_unchained_one_refuses_it() {
    let f = Fixture::new(u64::MAX);
    let mut store = f.store.clone();
    let mut region = *f.writer.region();
    let mut plain = LogWriter::resume(f.area, region).unwrap();
    assert!(plain.set_head([1; 32]).is_err());
    region.layout.chained = true;
    region.tail = TailEntry::empty(Some([7; 32]));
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
    let mut writer = LogWriter::open(&engine, &store, f.area, &f.taken()).unwrap();
    assert!(writer.chained());
    assert_eq!(writer.head(), Some([7; 32]));
    writer.set_head([9; 32]).unwrap();
    assert_eq!(writer.head(), Some([9; 32]));
}

impl Fixture {
    /// A fixture whose chunk 0 the file holds: one record published, so the
    /// appends after it go into space the last publication had.
    fn held(limit: u64) -> Self {
        let mut f = Self::new(limit);
        f.append(100);
        assert_eq!(f.publish_counting(), 2, "chunk 0 was appended");
        f
    }

    /// Publishes and returns the barriers it paid.
    fn publish_counting(&mut self) -> u64 {
        let before = self.engine.stats.barriers;
        self.publish();
        self.engine.stats.barriers - before
    }

    /// The checks the newest publication recorded.
    fn checks(&self) -> Vec<(u64, u32, u32)> {
        let ring = self.engine.ring;
        let header = ring.read_header(&self.store).unwrap();
        let newest = self.engine.published();
        let mut scratch = vec![0u8; 64 * 1024];
        let mut found = Vec::new();
        crate::matrix_tiles::wal::scan(
            &mut self.store.clone(),
            ring,
            header.rule,
            header.tail,
            header.checkpointed + 1,
            newest,
            &mut scratch,
            &mut |_, event| {
                if let crate::matrix_tiles::wal::ScanEvent::Check(generation, target, len, crc) =
                    event
                    && generation == newest
                {
                    found.push((target, len, crc));
                }
                Ok(())
            },
        )
        .unwrap();
        found
    }

    /// The pieces the stream range of `len` bytes at `position` is split
    /// into: the region records it touches.
    fn pieces_of(&self, position: u64, len: u64) -> usize {
        let mut count = 0;
        pieces(
            &self.writer.region().layout.geom,
            position,
            len,
            &mut |_, _, _| {
                count += 1;
                Ok(())
            },
        )
        .unwrap();
        count
    }

    /// The writer that opens `crashed` continues: it appends over whatever
    /// lies past the end it found and publishes.
    fn continue_on(&self, crashed: &Framed, seen: &Seen) {
        let mut next = Self {
            store: crashed.clone(),
            engine: RingStore::open(&mut crashed.clone(), self.ring, self.head_at).unwrap(),
            writer: self.writer,
            ring: self.ring,
            head_at: self.head_at,
            area: self.area,
            next_sequence: 0,
            stream: seen.stream.clone(),
        };
        next.reopen(crashed.clone());
        next.append(77);
        next.append(1900);
        next.publish();
        let after = next.seen(&next.store);
        assert_eq!(after.region.tail.records, seen.region.tail.records + 2);
        assert!(after.stream == next.stream);
    }
}

/// Records appended into chunks the file held at the last publication are
/// runs of the ring: the publication pays one barrier and records one check
/// for each region record the records touch, each of bytes the file holds.
/// The framing between two region records' payloads is not part of a run.
#[test]
fn records_into_held_chunks_are_one_check_a_region_record_and_one_barrier() {
    let mut f = Fixture::held(1000);
    let geom = f.writer.region().layout.geom;
    let base = f.writer.region().chunk(0);
    // Inside one region record: one check, whatever the number of writes.
    for len in [40usize, 300, 33] {
        f.append(len);
    }
    assert_eq!(f.publish_counting(), 1);
    assert_eq!(f.engine.stats.checked_publications, 1);
    assert_eq!(
        f.checks(),
        [(base + 100, 373, crc32fast::hash(&f.stream[100..473]))]
    );
    // Across region records: a check for each one touched.
    let from = f.stream.len();
    for len in [600usize, 2500, 32, 900] {
        f.append(len);
    }
    let to = f.stream.len();
    let touched = f.pieces_of(from as u64, (to - from) as u64);
    assert_eq!(touched, 5);
    assert_eq!(f.publish_counting(), 1);
    let mut checks = f.checks();
    checks.sort_unstable();
    assert_eq!(checks.len(), touched);
    let mut at = from;
    for (target, len, crc) in checks {
        let place = geom.locate(at as u64).unwrap();
        assert_eq!(target, geom.offset(base, place).unwrap());
        assert_eq!(u64::from(len), place.run.min((to - at) as u64));
        assert_eq!(crc, crc32fast::hash(&f.stream[at..at + len as usize]));
        at += len as usize;
    }
    assert_eq!(at, to);
    let seen = f.seen(&f.store);
    assert_eq!(seen.region.tail.records, 8);
    assert!(seen.stream == f.stream);
}

/// A publication records at most 256 checks. Records that touch more
/// region records than that are written all the same, and the publication
/// pays the barrier before its commit frame, as it did before runs.
#[test]
fn more_region_records_than_checks_pay_the_barrier() {
    for (len, barriers) in [(255_000usize, 1u64), (257_000, 2)] {
        let mut f = Fixture::new(1000);
        // Chunk 3 holds stream positions 256 KiB to 512 KiB in 263 region
        // records.
        f.append(263_000);
        assert_eq!(f.publish_counting(), 2, "chunks were appended");
        let from = f.stream.len() as u64;
        let mut left = len;
        while left > 0 {
            let n = left.min(50_000);
            f.append(n);
            left -= n;
        }
        let touched = f.pieces_of(from, len as u64);
        assert_eq!(touched <= 256, barriers == 1, "{touched} region records");
        assert_eq!(f.publish_counting(), barriers, "{touched} region records");
        assert_eq!(f.checks().len(), if barriers == 1 { touched } else { 0 });
        let seen = f.seen(&f.store);
        assert!(seen.stream == f.stream);
        // The publication after is checked again.
        f.append(500);
        assert_eq!(f.publish_counting(), 1);
    }
}

/// A publication checks at most the read-back bound of log bytes (lowered
/// here): past it the records are written all the same and the publication
/// pays the barrier before its commit frame.
#[test]
fn records_past_the_read_back_bound_pay_the_barrier() {
    for (len, barriers) in [(5000usize, 1u64), (5001, 2)] {
        let mut f = Fixture::held(1000);
        f.engine.set_run_read_back_limit(5000);
        f.append(len - 2000);
        f.append(2000);
        assert_eq!(f.publish_counting(), barriers, "{len} bytes");
        assert_eq!(f.checks().is_empty(), barriers == 2);
        assert!(f.seen(&f.store).stream == f.stream);
        f.append(5000);
        assert_eq!(f.publish_counting(), 1, "the publication after");
    }
}

/// A chunk appended for the records costs the second barrier, and so does
/// a record written again over bytes of this publication (after a write
/// that failed, the next append starts where it started).
#[test]
fn a_new_chunk_and_a_rewrite_pay_the_barrier() {
    let mut f = Fixture::held(u64::MAX);
    let geom = f.writer.region().layout.geom;
    f.append(geom.chunk0 as usize);
    assert_eq!(f.publish_counting(), 2, "a record into a new chunk");
    assert!(f.checks().is_empty());
    f.append(300);
    assert_eq!(f.publish_counting(), 1, "inside the chunk, now held");
    // Bytes written and not noted, as a failed write leaves them.
    let position = f.writer.tail().end;
    f.writer
        .write(&mut f.engine, &mut f.store, position, &[0x55; 200])
        .unwrap();
    f.append(300);
    assert_eq!(f.publish_counting(), 2, "written over");
    assert!(f.seen(&f.store).stream == f.stream);
}

/// One barrier: the log bytes, the frame of checks and the commit frame are
/// all pending at once, and a crash keeps any subset of them. A publication
/// whose records touch several region records (several runs) is adopted
/// whole, the new end with every byte below it, only when all of it
/// arrived; otherwise the end before it is adopted, whatever part of the
/// frames and of the bytes is in the file. The next writer continues either
/// way.
#[test]
fn a_crash_inside_a_one_barrier_publication_of_several_runs_recovers_all_or_nothing() {
    // Tests a defence behind clearing the free space at open.
    let _guard = crate::matrix_tiles::ring_store::opens_without_clearing();
    let mut f = Fixture::held(1000);
    let before = f.seen(&f.store);
    let old = f.stream.clone();
    // The header of the publication before is still pending.
    let earlier = f.store.inner.writes_since_sync();
    assert_eq!(earlier, 1);
    // Three region records touched: 100..1000, 1000..2000, 2000..2140.
    f.append(900);
    f.append(1200);
    f.append(40);
    assert_eq!(f.pieces_of(100, 2140), 3);
    f.stage();
    let barriers = f.engine.stats.barriers;
    f.store.inner.fail_sync_in(1);
    assert!(f.engine.publish(&mut f.store).is_err());
    assert_eq!(
        f.engine.stats.barriers, barriers,
        "the first barrier failed"
    );
    assert_eq!(f.engine.stats.checked_publications, 1);
    let pending = f.store.inner.writes_since_sync();
    // Seven writes of log bytes, the frames, the earlier header.
    assert!((10..=13).contains(&pending), "{pending} writes pending");
    let mut adopted = 0usize;
    for mask in 0u32..1 << pending {
        let crashed = f.crashed(&|i| mask >> i & 1 == 1);
        let seen = f.seen(&crashed);
        if seen.generation == before.generation + 1 {
            assert_eq!(seen.region.tail.records, 4, "subset {mask:b}");
            assert_eq!(seen.region.tail.end, 2240, "subset {mask:b}");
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
        if mask % 7 == 0 || mask + 1 == 1 << pending {
            f.continue_on(&crashed, &seen);
        }
    }
    assert_eq!(
        adopted,
        1 << earlier,
        "only a crash that kept every write of the publication keeps it"
    );
    // Every write arrived, but one byte of a run is not what was written:
    // the commit frame is whole and the end before it is adopted.
    let base = f.writer.region().chunk(0);
    let geom = f.writer.region().layout.geom;
    for position in [100u64, 131, 999, 1000, 1999, 2000, 2239] {
        let crashed = f.crashed(&|_| true);
        let at = geom.offset(base, geom.locate(position).unwrap()).unwrap();
        crashed.inner.0.borrow_mut().bytes[at as usize] ^= 0x10;
        let seen = f.seen(&crashed);
        assert_eq!(seen.generation, before.generation, "damage at {position}");
        assert_eq!(seen.region, before.region);
        assert!(seen.stream == old);
        f.continue_on(&crashed, &seen);
    }
}

/// Log records, a range staged through the ring (as a matrix cell or a
/// keyed root is) and a page written in place (as a keyed page is), in one
/// publication of one barrier. A crash keeps any subset of its writes, and
/// the next writer sees all three or none of them.
#[test]
fn a_crash_inside_a_publication_of_log_staged_and_page_writes_recovers_all_or_nothing() {
    // Tests a defence behind clearing the free space at open.
    let _guard = crate::matrix_tiles::ring_store::opens_without_clearing();
    use crate::matrix_tiles::ring_store::PAGE_ALIGN;
    let mut f = Fixture::new(1000);
    // Eight spare bytes of the metadata record, and a page.
    let side = f.head_at + 8;
    let page = f
        .engine
        .place_record(&mut f.store, RecordKind::Heap, PAGE_ALIGN)
        .unwrap()
        + 16;
    f.append(950);
    assert_eq!(f.publish_counting(), 2);
    let before = f.seen(&f.store);
    let old = f.stream.clone();
    let earlier = f.store.inner.writes_since_sync();
    assert_eq!(earlier, 1);
    f.append(40);
    f.engine.stage(&mut f.store, side, &[1; 8]).unwrap();
    assert!(
        f.engine
            .write_unreferenced(&mut f.store, page, &[0xAB; 4080])
            .unwrap()
    );
    // Across a region record boundary, after the other writes.
    f.append(300);
    f.engine.stage(&mut f.store, side, &[2; 8]).unwrap();
    f.stage();
    f.store.inner.fail_sync_in(1);
    assert!(f.engine.publish(&mut f.store).is_err());
    assert_eq!(f.engine.stats.checked_publications, 1);
    let pending = f.store.inner.writes_since_sync();
    assert!((9..=13).contains(&pending), "{pending} writes pending");
    let read = |store: &Framed, at: u64, buf: &mut [u8]| {
        let engine = RingStore::open(&mut store.clone(), f.ring, f.head_at).unwrap();
        engine.read(store, at, buf).unwrap();
    };
    let mut adopted = 0usize;
    for mask in 0u32..1 << pending {
        let crashed = f.crashed(&|i| mask >> i & 1 == 1);
        let seen = f.seen(&crashed);
        let mut shown = [0u8; 8];
        read(&crashed, side, &mut shown);
        if seen.generation == before.generation + 1 {
            assert_eq!(seen.region.tail.records, 3, "subset {mask:b}");
            assert!(seen.stream == f.stream, "subset {mask:b}: torn records");
            assert_eq!(shown, [2; 8], "subset {mask:b}");
            let mut bytes = [0u8; 4080];
            read(&crashed, page, &mut bytes);
            assert!(bytes == [0xAB; 4080], "subset {mask:b}: a torn page");
            adopted += 1;
        } else {
            assert_eq!(seen.generation, before.generation, "subset {mask:b}");
            assert_eq!(seen.region, before.region, "subset {mask:b}");
            assert!(seen.stream == old, "subset {mask:b}");
            assert_eq!(shown, [0; 8], "subset {mask:b}");
        }
        if mask % 11 == 0 || mask + 1 == 1 << pending {
            f.continue_on(&crashed, &seen);
        }
    }
    assert_eq!(adopted, 1 << earlier);
    // Without the crash: one barrier, a check for each region record and
    // one for the page.
    let mut f = Fixture::held(1000);
    let page = f
        .engine
        .place_record(&mut f.store, RecordKind::Heap, PAGE_ALIGN)
        .unwrap()
        + 16;
    f.append(100);
    assert_eq!(f.publish_counting(), 2, "the page's record was appended");
    f.append(700);
    f.engine.stage(&mut f.store, side, &[1; 8]).unwrap();
    f.engine
        .write_unreferenced(&mut f.store, page, &[0xAB; 4080])
        .unwrap();
    f.append(300);
    assert_eq!(f.publish_counting(), 1);
    assert_eq!(f.checks().len(), 3);
}

impl Fixture {
    /// The writer that opens `crashed` after the crash.
    fn next_writer(&self, crashed: &Framed, seen: &Seen) -> Self {
        let mut next = Self {
            store: crashed.clone(),
            engine: RingStore::open(&mut crashed.clone(), self.ring, self.head_at).unwrap(),
            writer: self.writer,
            ring: self.ring,
            head_at: self.head_at,
            area: self.area,
            next_sequence: 0,
            stream: seen.stream.clone(),
        };
        next.reopen(crashed.clone());
        next
    }
}

/// A publication of log records crashed before its barrier, a piece of the
/// records lost and its frames kept: the writer that opens the file rejects
/// it. That writer appends the same records again, at the same end (a
/// replay), and stops before its `sync`. The next recovery must not find
/// the first publication's frames and adopt them: the records would be
/// published without any writer publishing them.
#[test]
fn a_rejected_publication_of_log_records_is_not_adopted_when_they_are_replayed() {
    let mut f = Fixture::held(1000);
    let before = f.seen(&f.store);
    let old = f.stream.clone();
    let earlier = f.store.inner.writes_since_sync();
    f.append(600);
    f.stage();
    f.store.inner.fail_sync_in(1);
    assert!(f.engine.publish(&mut f.store).is_err());
    assert_eq!(f.engine.stats.checked_publications, 1);
    // The record's payload, its second write, did not arrive.
    let crashed = f.crashed(&|i| i != earlier + 1);
    let seen = f.seen(&crashed);
    assert_eq!(seen.generation, before.generation, "the record is torn");
    let mut next = f.next_writer(&crashed, &seen);
    next.append(600);
    assert!(next.stream == f.stream, "the same record at the same end");
    let again = next.crashed(&|_| true);
    let seen = f.seen(&again);
    assert_eq!(
        seen.generation, before.generation,
        "a publication no writer made was adopted"
    );
    assert_eq!(seen.region, before.region);
    assert!(seen.stream == old);
    // The writer after continues and publishes its own.
    f.continue_on(&again, &seen);
}

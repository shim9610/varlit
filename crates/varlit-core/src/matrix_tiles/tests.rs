use super::geometry::{BlockGeom, Geometry, Region};
use super::store::TileSource;
use super::store::memory::MemStore;
use super::{TileReader, TileWriter};
use crate::{Error, MatrixKey};

mod chain;

const BLOCK: BlockGeom = BlockGeom {
    block_id: 7,
    stride: 8,
    tile: [2, 4],
    extent: [16, 16],
    growing: false,
    region: Region::NONE,
};

fn geometry(growing: bool) -> Geometry {
    Geometry {
        dims: [16, 16],
        growing,
        blocks: vec![BlockGeom { growing, ..BLOCK }],
        extra_len: 0,
        log: false,
    }
}

fn slot(value: u64) -> [u8; 12] {
    let mut out = [0u8; 12];
    out[..8].copy_from_slice(&value.to_le_bytes());
    let crc = crc32fast::hash(&out[..8]);
    out[8..].copy_from_slice(&crc.to_le_bytes());
    out
}

fn put(w: &mut TileWriter, store: &mut MemStore, key: MatrixKey, value: u64) {
    let (coord, index) = BLOCK.locate(key);
    let tile = w.tile(store, 0, coord, true).unwrap().unwrap();
    // What the matrix API stages with a tile's first write: its header.
    let mut magic = [0u8; 4];
    w.engine.read(store, tile, &mut magic).unwrap();
    if &magic != super::geometry::TILE_MAGIC {
        w.engine
            .stage(
                store,
                tile,
                &BLOCK.empty_tile_header(coord, w.engine.published() + 1, w.session),
            )
            .unwrap();
    }
    w.engine
        .stage(store, tile + BLOCK.slot_at(index), &slot(value))
        .unwrap();
}

/// How many tiles of block 0 the writer finds present.
fn present(w: &TileWriter, store: &MemStore) -> usize {
    let mut count = 0;
    let mut from = 0;
    while let Some((at, _)) = w.next_tile(store, 0, from).unwrap() {
        count += 1;
        from = at + 1;
    }
    count
}

/// The value a writer sees for `key` (`None`: tile absent or never written).
fn mine(w: &mut TileWriter, store: &mut MemStore, key: MatrixKey) -> Option<u64> {
    let (coord, index) = BLOCK.locate(key);
    let tile = w.tile(store, 0, coord, false).unwrap()?;
    let mut bytes = [0u8; 12];
    w.engine
        .read(store, tile + BLOCK.slot_at(index), &mut bytes)
        .unwrap();
    (bytes != [0; 12]).then(|| u64::from_le_bytes(bytes[..8].try_into().unwrap()))
}

fn seen(r: &mut TileReader, store: &MemStore, key: MatrixKey) -> crate::Result<Option<u64>> {
    let (coord, index) = BLOCK.locate(key);
    let Some(tile) = r.tile(store, 0, coord)? else {
        return Ok(None);
    };
    let mut bytes = [0u8; 12];
    r.reader
        .read(store, tile + BLOCK.slot_at(index), &mut bytes)?;
    if bytes == [0; 12] {
        return Ok(None);
    }
    assert_eq!(
        crc32fast::hash(&bytes[..8]),
        u32::from_le_bytes(bytes[8..].try_into().unwrap()),
        "a torn slot reached a reader"
    );
    Ok(Some(u64::from_le_bytes(bytes[..8].try_into().unwrap())))
}

/// Keys of rows past a growing matrix's chunk 0 (16 rows at create): chunks
/// 1 and 2.
fn grown_keys() -> Vec<MatrixKey> {
    (16..40)
        .flat_map(|r| (0..16).map(move |c| MatrixKey::new(r, c)))
        .collect()
}

fn keys() -> Vec<MatrixKey> {
    (0..16)
        .flat_map(|r| (0..16).map(move |c| MatrixKey::new(r, c)))
        .collect()
}

#[test]
fn published_cells_read_back_and_unwritten_tiles_do_not_exist() {
    let store = MemStore::new();
    let mut w = TileWriter::create(&mut store.clone(), geometry(false), 1 << 20, [7; 16]).unwrap();
    let meta = w.meta;
    put(&mut w, &mut store.clone(), MatrixKey::new(3, 5), 35);
    put(&mut w, &mut store.clone(), MatrixKey::new(15, 15), 1515);
    assert_eq!(
        mine(&mut w, &mut store.clone(), MatrixKey::new(3, 5)),
        Some(35),
        "a writer sees its own staging"
    );
    assert_eq!(w.engine.publish(&mut store.clone()).unwrap(), 1);
    let mut r = TileReader::open(&store, geometry(false), meta).unwrap();
    assert_eq!(
        seen(&mut r, &store, MatrixKey::new(3, 5)).unwrap(),
        Some(35)
    );
    assert_eq!(
        seen(&mut r, &store, MatrixKey::new(15, 15)).unwrap(),
        Some(1515)
    );
    assert_eq!(seen(&mut r, &store, MatrixKey::new(3, 4)).unwrap(), None);
    assert_eq!(seen(&mut r, &store, MatrixKey::new(8, 8)).unwrap(), None);
    // Two tiles are present; the region was laid out once, at create, as
    // one record holding all 32.
    assert_eq!(present(&w, &store), 2);
    let regions = store
        .0
        .borrow()
        .appends
        .iter()
        .filter(|(kind, ..)| *kind == super::RecordKind::Tile)
        .count();
    assert_eq!(regions, 1);
}

/// A growing matrix adds chunks as rows are written further out; nothing
/// already written moves, and chunks never reached are never allocated.
#[test]
fn a_growing_matrix_adds_chunks_without_moving_a_tile() {
    let store = MemStore::new();
    let geom = geometry(true);
    let mut w = TileWriter::create(&mut store.clone(), geom.clone(), 1 << 20, [7; 16]).unwrap();
    // 16 rows at create: chunk 0 is tile rows 0..8, chunk 1 8..16, chunk 2
    // 16..32, chunk 6 256..512.
    let keys = [
        MatrixKey::new(0, 0),
        MatrixKey::new(20, 3),
        MatrixKey::new(40, 15),
        MatrixKey::new(1_000, 7),
    ];
    let mut at = Vec::new();
    for (i, key) in keys.iter().enumerate() {
        put(&mut w, &mut store.clone(), *key, i as u64 + 1);
        w.engine.publish(&mut store.clone()).unwrap();
        let (coord, _) = BLOCK.locate(*key);
        at.push(
            w.tile(&mut store.clone(), 0, coord, false)
                .unwrap()
                .unwrap(),
        );
    }
    let mut r = TileReader::open(&store, geom.clone(), w.meta).unwrap();
    for (i, key) in keys.iter().enumerate() {
        assert_eq!(
            seen(&mut r, &store, *key).unwrap(),
            Some(i as u64 + 1),
            "{key:?}"
        );
        let (coord, _) = BLOCK.locate(*key);
        assert_eq!(r.tile(&store, 0, coord).unwrap(), Some(at[i]), "moved");
    }
    assert_eq!(present(&w, &store), 4);
    // Chunks 0, 1, 2 and 6: one record each.
    let regions = store
        .0
        .borrow()
        .appends
        .iter()
        .filter(|(kind, ..)| *kind == super::RecordKind::Tile)
        .count();
    assert_eq!(regions, 4);
    // A row in a chunk never written is absent, for the writer and readers.
    let (coord, _) = BLOCK.locate(MatrixKey::new(100, 0));
    assert_eq!(w.tile(&mut store.clone(), 0, coord, false).unwrap(), None);
    assert_eq!(r.tile(&store, 0, coord).unwrap(), None);
}

#[test]
fn a_reader_keeps_its_snapshot_across_publications_and_checkpoints() {
    let store = MemStore::new();
    // A small ring, so checkpoints happen within the test.
    let mut w =
        TileWriter::create(&mut store.clone(), geometry(false), 80 * 1024, [7; 16]).unwrap();
    for key in keys() {
        put(&mut w, &mut store.clone(), key, 1);
    }
    w.engine.publish(&mut store.clone()).unwrap();
    let mut old = TileReader::open(&store, geometry(false), w.meta).unwrap();
    let mut follower = TileReader::open(&store, geometry(false), w.meta).unwrap();
    let mut expired = false;
    for generation in 2..3000u64 {
        let key = MatrixKey::new(generation % 16, (generation * 7) % 16);
        put(&mut w, &mut store.clone(), key, generation);
        put(&mut w, &mut store.clone(), MatrixKey::new(0, 0), generation);
        w.engine.publish(&mut store.clone()).unwrap();
        follower.reader.follow(&store).unwrap();
        assert_eq!(
            seen(&mut follower, &store, MatrixKey::new(0, 0)).unwrap(),
            Some(generation)
        );
        assert_eq!(seen(&mut follower, &store, key).unwrap(), Some(generation));
        match seen(&mut old, &store, MatrixKey::new(0, 0)) {
            Ok(value) => {
                assert!(!expired, "an expired snapshot came back");
                assert_eq!(value, Some(1), "the old snapshot moved");
            }
            Err(Error::SnapshotExpired { .. }) => expired = true,
            Err(other) => panic!("{other}"),
        }
    }
    assert!(w.engine.stats.checkpoints > 0, "the ring never filled");
    assert!(expired, "a snapshot older than the ring never expired");
    // Following brings it back.
    old.reader.follow(&store).unwrap();
    assert_eq!(
        seen(&mut old, &store, MatrixKey::new(0, 0)).unwrap(),
        Some(2999)
    );
}

#[test]
fn the_ring_holds_the_disk_space_constant() {
    let store = MemStore::new();
    let mut w =
        TileWriter::create(&mut store.clone(), geometry(false), 80 * 1024, [7; 16]).unwrap();
    for key in keys() {
        put(&mut w, &mut store.clone(), key, 0);
    }
    w.engine.publish(&mut store.clone()).unwrap();
    let len = store.len();
    for generation in 1..2_000u64 {
        put(
            &mut w,
            &mut store.clone(),
            MatrixKey::new(generation % 16, generation % 13),
            generation,
        );
        w.engine.publish(&mut store.clone()).unwrap();
    }
    assert_eq!(store.len(), len, "the file grew with overwrites");
    // One barrier per publication, plus two per checkpoint.
    assert_eq!(
        w.engine.stats.barriers,
        1 + 1 + 1999 + 2 * w.engine.stats.checkpoints,
        "{:?}",
        w.engine.stats
    );
}

#[test]
fn a_publication_larger_than_a_frame_spills_and_commits_whole() {
    const WIDE: BlockGeom = BlockGeom {
        block_id: 8,
        stride: 1024,
        tile: [2, 4],
        extent: [16, 16],
        growing: false,
        region: Region::NONE,
    };
    let geom = Geometry {
        dims: [16, 16],
        growing: false,
        blocks: vec![WIDE],
        extra_len: 0,
        log: false,
    };
    let cell = |value: u8| {
        let mut out = vec![value; 1028];
        let crc = crc32fast::hash(&out[..1024]);
        out[1024..].copy_from_slice(&crc.to_le_bytes());
        out
    };
    let store = MemStore::new();
    let mut w = TileWriter::create(&mut store.clone(), geom.clone(), 1 << 20, [7; 16]).unwrap();
    // Every tile write goes through the ring: a region's tiles are reached
    // by position, published or not.
    let put_all = |w: &mut TileWriter, value: u8| {
        for key in keys() {
            let (coord, index) = WIDE.locate(key);
            let tile = w.tile(&mut store.clone(), 0, coord, true).unwrap().unwrap();
            w.engine
                .stage(&mut store.clone(), tile + WIDE.slot_at(index), &cell(value))
                .unwrap();
        }
    };
    put_all(&mut w, 4);
    w.engine.publish(&mut store.clone()).unwrap();
    let frames = w.engine.stats.frames;
    put_all(&mut w, 5);
    // Staged bytes reach the file as they are staged: ring frames, then an
    // index once the publication outgrows the ring.
    assert!(
        w.engine.stats.frames > frames || w.engine.stats.indexed > 0,
        "nothing reached the file before the publication: {:?}",
        w.engine.stats
    );
    let mut r = TileReader::open(&store, geom.clone(), w.meta).unwrap();
    let read = |r: &mut TileReader, key: MatrixKey| {
        let (coord, index) = WIDE.locate(key);
        let tile = r.tile(&store, 0, coord).unwrap()?;
        let mut bytes = vec![0u8; 1028];
        r.reader
            .read(&store, tile + WIDE.slot_at(index), &mut bytes)
            .unwrap();
        Some(bytes[0])
    };
    assert_eq!(
        read(&mut r, MatrixKey::new(0, 0)),
        Some(4),
        "spilled frames are not published"
    );
    w.engine.publish(&mut store.clone()).unwrap();
    r.reader.follow(&store).unwrap();
    for key in keys() {
        assert_eq!(read(&mut r, key), Some(5), "{key:?}");
    }
}

#[test]
fn discarded_changes_never_reach_a_reader_or_the_writer() {
    let store = MemStore::new();
    let mut w = TileWriter::create(&mut store.clone(), geometry(false), 1 << 20, [7; 16]).unwrap();
    put(&mut w, &mut store.clone(), MatrixKey::new(1, 1), 11);
    w.engine.publish(&mut store.clone()).unwrap();
    // In place: the test-only discard drops the open generation's overlay
    // entries, and a later stage of a range replaces the published entry.
    w.engine.checkpoint_all(&mut store.clone()).unwrap();
    put(&mut w, &mut store.clone(), MatrixKey::new(1, 1), 99);
    put(&mut w, &mut store.clone(), MatrixKey::new(9, 9), 99);
    w.discard();
    assert_eq!(
        mine(&mut w, &mut store.clone(), MatrixKey::new(1, 1)),
        Some(11)
    );
    assert_eq!(mine(&mut w, &mut store.clone(), MatrixKey::new(9, 9)), None);
    w.engine.publish(&mut store.clone()).unwrap();
    let mut r = TileReader::open(&store, geometry(false), w.meta).unwrap();
    assert_eq!(
        seen(&mut r, &store, MatrixKey::new(1, 1)).unwrap(),
        Some(11)
    );
}

/// Every crash point inside one publication (frame half written, commit
/// frame missing, header torn) recovers either the state before it or the
/// whole publication, never a mix.
#[test]
fn a_crash_inside_a_publication_recovers_all_or_nothing() {
    let store = MemStore::new();
    let mut w = TileWriter::create(&mut store.clone(), geometry(false), 1 << 20, [7; 16]).unwrap();
    let meta = w.meta;
    for key in keys() {
        put(&mut w, &mut store.clone(), key, 1);
    }
    w.engine.publish(&mut store.clone()).unwrap();
    let changed: Vec<MatrixKey> = keys().into_iter().step_by(3).collect();
    for key in &changed {
        put(&mut w, &mut store.clone(), *key, 2);
    }
    store.fail_sync_in(1);
    assert!(
        w.engine.publish(&mut store.clone()).is_err(),
        "the injected crash did not stop the barrier"
    );
    let writes = store.writes_since_sync();
    assert!(writes > 0);
    let mut outcomes = [0usize; 2];
    for keep in 0..=writes {
        for torn in [0usize, 5, 13, 4000] {
            let crashed = store.crashed(keep, torn);
            let mut recovered =
                TileWriter::open(&mut crashed.clone(), geometry(false), meta).unwrap();
            let values: Vec<_> = changed
                .iter()
                .map(|key| mine(&mut recovered, &mut crashed.clone(), *key))
                .collect();
            let old = values.iter().all(|v| *v == Some(1));
            let new = values.iter().all(|v| *v == Some(2));
            assert!(old || new, "keep {keep} torn {torn}: {values:?}");
            outcomes[usize::from(new)] += 1;
            // And a reader of the recovered file agrees.
            let mut r = TileReader::open(&crashed, geometry(false), meta).unwrap();
            assert_eq!(seen(&mut r, &crashed, changed[0]).unwrap(), values[0]);
        }
    }
    assert!(outcomes[0] > 0 && outcomes[1] > 0, "{outcomes:?}");
}

/// A crash anywhere inside a checkpoint loses nothing that was published.
#[test]
fn a_crash_inside_a_checkpoint_keeps_every_published_value() {
    for fail_at in [1u64, 2] {
        let store = MemStore::new();
        let mut w =
            TileWriter::create(&mut store.clone(), geometry(false), 1 << 20, [7; 16]).unwrap();
        let meta = w.meta;
        for key in keys() {
            put(&mut w, &mut store.clone(), key, 1);
        }
        w.engine.publish(&mut store.clone()).unwrap();
        for generation in 2..30u64 {
            put(
                &mut w,
                &mut store.clone(),
                MatrixKey::new(generation % 16, generation % 11),
                generation,
            );
            w.engine.publish(&mut store.clone()).unwrap();
        }
        let expected: Vec<_> = keys()
            .iter()
            .map(|key| mine(&mut w, &mut store.clone(), *key))
            .collect();
        store.fail_sync_in(fail_at);
        assert!(w.engine.checkpoint_all(&mut store.clone()).is_err());
        let writes = store.writes_since_sync();
        for keep in 0..=writes {
            for torn in [0usize, 3, 9] {
                let crashed = store.crashed(keep, torn);
                let mut recovered =
                    TileWriter::open(&mut crashed.clone(), geometry(false), meta).unwrap();
                let got: Vec<_> = keys()
                    .iter()
                    .map(|key| mine(&mut recovered, &mut crashed.clone(), *key))
                    .collect();
                assert_eq!(got, expected, "barrier {fail_at}, keep {keep}, torn {torn}");
            }
        }
    }
}

/// A publication that allocates tiles writes their cells in place directly.
/// A crash at any point of it, before or after either barrier, recovers no
/// part of it or all of it.
#[test]
fn a_crash_while_allocating_chunks_recovers_all_or_nothing() {
    for fail_at in [1u64, 2] {
        let store = MemStore::new();
        let mut w =
            TileWriter::create(&mut store.clone(), geometry(true), 1 << 20, [7; 16]).unwrap();
        let meta = w.meta;
        put(&mut w, &mut store.clone(), MatrixKey::new(0, 0), 1);
        w.engine.publish(&mut store.clone()).unwrap();
        let new_keys = grown_keys();
        for key in &new_keys {
            put(&mut w, &mut store.clone(), *key, 9);
        }
        store.fail_sync_in(fail_at);
        assert!(w.engine.publish(&mut store.clone()).is_err());
        let writes = store.writes_since_sync();
        let mut outcomes = [0usize; 2];
        // The first and the last writes one by one, and one in eight of the
        // hundreds of cell writes between them.
        let cuts = (0..=writes).filter(|keep| *keep < 8 || keep + 8 > writes || keep % 8 == 0);
        for keep in cuts {
            for torn in [0usize, 11, 3000] {
                let crashed = store.crashed(keep, torn);
                let mut recovered =
                    TileWriter::open(&mut crashed.clone(), geometry(true), meta).unwrap();
                assert_eq!(
                    mine(&mut recovered, &mut crashed.clone(), MatrixKey::new(0, 0)),
                    Some(1)
                );
                // Every new key where the crash kept nothing or everything,
                // and one key in seven in between: seven shares no factor
                // with the sixteen columns, so the sample crosses every row
                // and column.
                let step = if keep == 0 || keep == writes { 1 } else { 7 };
                let values: Vec<_> = new_keys
                    .iter()
                    .step_by(step)
                    .map(|key| mine(&mut recovered, &mut crashed.clone(), *key))
                    .collect();
                let none = values.iter().all(Option::is_none);
                let all = values.iter().all(|v| *v == Some(9));
                assert!(
                    none || all,
                    "barrier {fail_at} keep {keep} torn {torn}: {values:?}"
                );
                outcomes[usize::from(all)] += 1;
                let mut r = TileReader::open(&crashed, geometry(true), meta).unwrap();
                assert_eq!(seen(&mut r, &crashed, new_keys[0]).unwrap(), values[0]);
            }
        }
        if fail_at == 2 {
            assert!(outcomes[1] > 0, "the frames never landed: {outcomes:?}");
        }
    }
}

/// A primary recovery may cut the file back to its last acknowledged sync,
/// taking tiles a later matrix generation was published over. That
/// generation names the file length it needs, so a writer and a reader opened
/// on the cut file never adopt it, and new publications go on from the one
/// before.
#[test]
fn a_generation_needing_records_a_recovery_cut_off_is_not_adopted() {
    let store = MemStore::new();
    let mut w = TileWriter::create(&mut store.clone(), geometry(true), 1 << 20, [7; 16]).unwrap();
    let meta = w.meta;
    put(&mut w, &mut store.clone(), MatrixKey::new(0, 0), 1);
    w.engine.publish(&mut store.clone()).unwrap();
    let acknowledged = store.len();
    // Generation 2 lives in chunks appended after `acknowledged`.
    let new_keys = grown_keys();
    for key in &new_keys {
        put(&mut w, &mut store.clone(), *key, 9);
    }
    put(&mut w, &mut store.clone(), MatrixKey::new(0, 0), 2);
    w.engine.publish(&mut store.clone()).unwrap();
    assert!(store.len() > acknowledged);

    let cut = store.truncated(acknowledged);
    let mut recovered = TileWriter::open(&mut cut.clone(), geometry(true), meta).unwrap();
    assert_eq!(recovered.engine.published(), 1);
    assert_eq!(
        mine(&mut recovered, &mut cut.clone(), MatrixKey::new(0, 0)),
        Some(1)
    );
    assert!(
        new_keys
            .iter()
            .all(|key| mine(&mut recovered, &mut cut.clone(), *key).is_none())
    );
    let mut r = TileReader::open(&cut, geometry(true), meta).unwrap();
    assert_eq!(seen(&mut r, &cut, MatrixKey::new(0, 0)).unwrap(), Some(1));
    assert_eq!(seen(&mut r, &cut, new_keys[0]).unwrap(), None);

    // The cut file grows again; the next generation follows the one kept.
    put(&mut recovered, &mut cut.clone(), new_keys[0], 5);
    put(&mut recovered, &mut cut.clone(), MatrixKey::new(0, 0), 3);
    assert_eq!(recovered.engine.publish(&mut cut.clone()).unwrap(), 2);
    let mut again = TileWriter::open(&mut cut.clone(), geometry(true), meta).unwrap();
    assert_eq!(
        mine(&mut again, &mut cut.clone(), MatrixKey::new(0, 0)),
        Some(3)
    );
    assert_eq!(mine(&mut again, &mut cut.clone(), new_keys[0]), Some(5));
    assert_eq!(mine(&mut again, &mut cut.clone(), new_keys[1]), None);
}

/// A ring length outside the format's bounds, read from a metadata record,
/// is refused before anything is sized by it.
#[test]
fn a_ring_length_outside_the_format_bounds_is_refused() {
    let geom = geometry(false);
    for (len, ok) in [
        (super::wal::MIN_RING, true),
        (super::wal::MAX_RING_BYTES, true),
        (super::wal::MIN_RING - 8, false),
        (super::wal::MAX_RING_BYTES + 8, false),
    ] {
        let mut meta = vec![0u8; geom.meta_len() as usize];
        geom.encode_meta((4096, len), [1; 16], &mut meta);
        assert_eq!(geom.decode_meta(&meta).is_ok(), ok, "ring of {len}");
    }
}

/// A metadata record that is intact but of another layout version is named
/// as that, not as damage; one whose checksum fails is damage whatever its
/// version field says.
#[test]
fn a_metadata_record_of_another_layout_version_is_named() {
    let geom = geometry(false);
    let mut meta = vec![0u8; geom.meta_len() as usize];
    geom.encode_meta((4096, super::wal::MIN_RING), [1; 16], &mut meta);
    let other = super::geometry::LAYOUT_VERSION + 1;
    meta[4..6].copy_from_slice(&other.to_le_bytes());
    assert!(matches!(
        geom.decode_meta(&meta),
        Err(Error::InvalidMatrixLayout)
    ));
    let crc = crc32fast::hash(&meta[..64]);
    meta[64..68].copy_from_slice(&crc.to_le_bytes());
    assert!(matches!(
        geom.decode_meta(&meta),
        Err(Error::StorageVersionMismatch { storage: "matrix", actual, .. }) if actual == other
    ));
}

/// A ring header whose checksum holds but whose offsets or generations are
/// impossible is refused, not followed: a checksum only proves the bytes
/// were written together, not that a sane writer wrote them.
#[test]
fn a_ring_header_with_impossible_fields_is_refused_not_followed() {
    use super::wal::{HEADER_SLOT, Ring, RingHeader};
    let hostile = |edit: &dyn Fn(&mut RingHeader)| {
        let store = MemStore::new();
        let mut w =
            TileWriter::create(&mut store.clone(), geometry(false), 1 << 20, [7; 16]).unwrap();
        let meta = w.meta;
        put(&mut w, &mut store.clone(), MatrixKey::new(1, 1), 11);
        w.engine.publish(&mut store.clone()).unwrap();
        let ring: Ring = w.engine.ring;
        let mut header = ring.read_header(&store).unwrap();
        header.seq += 2;
        edit(&mut header);
        let bytes = header.encode();
        {
            let mut shared = store.0.borrow_mut();
            for slot in 0..2u64 {
                let at = (ring.base + slot * HEADER_SLOT) as usize;
                shared.bytes[at..at + bytes.len()].copy_from_slice(&bytes);
            }
        }
        let reader = TileReader::open(&store, geometry(false), meta).map(|_| ());
        let writer = TileWriter::open(&mut store.clone(), geometry(false), meta).map(|_| ());
        (reader, writer)
    };
    let area = (1u64 << 20) - super::wal::FRAMES_AT;
    type Edit<'a> = &'a dyn Fn(&mut RingHeader);
    let cases: [(&str, Edit<'_>); 6] = [
        ("tail past the ring", &|h| h.tail = area + 8),
        ("tail far past the ring", &|h| h.tail = u64::MAX - 7),
        ("head past the ring", &|h| h.head = area + 8),
        ("unaligned tail", &|h| h.tail = 3),
        ("generations at the limit", &|h| {
            h.checkpointed = u64::MAX;
            h.mark = u64::MAX;
            h.published = u64::MAX;
        }),
        ("sequence at the limit", &|h| h.seq = u64::MAX),
    ];
    for (name, edit) in cases {
        let (reader, writer) = hostile(edit);
        assert!(
            matches!(reader, Err(Error::InvalidMatrixLayout)),
            "{name}: reader {reader:?}"
        );
        assert!(
            matches!(writer, Err(Error::InvalidMatrixLayout)),
            "{name}: writer {writer:?}"
        );
    }
}

/// A metadata record naming a ring outside the file is refused before any
/// ring offset is computed from it.
#[test]
fn a_ring_placed_outside_the_file_is_refused() {
    for base in [u64::MAX - 64, u64::MAX / 2, 1 << 40] {
        let store = MemStore::new();
        let w = TileWriter::create(&mut store.clone(), geometry(false), 1 << 20, [7; 16]).unwrap();
        let meta = w.meta as usize;
        {
            let mut shared = store.0.borrow_mut();
            shared.bytes[meta + 32..meta + 40].copy_from_slice(&base.to_le_bytes());
            let crc = crc32fast::hash(&shared.bytes[meta..meta + 64]);
            shared.bytes[meta + 64..meta + 68].copy_from_slice(&crc.to_le_bytes());
        }
        assert!(matches!(
            TileReader::open(&store, geometry(false), meta as u64).map(|_| ()),
            Err(Error::InvalidMatrixLayout)
        ));
        assert!(matches!(
            TileWriter::open(&mut store.clone(), geometry(false), meta as u64).map(|_| ()),
            Err(Error::InvalidMatrixLayout)
        ));
    }
}

/// Every key maps to exactly one slot of exactly one tile, and back, at the
/// smallest, the odd and the largest shapes a spec may declare. Small tiles
/// are checked cell by cell; the largest at their corners and edges.
#[test]
fn every_key_has_one_slot_in_one_tile_at_every_admitted_shape() {
    use crate::format::{MATRIX_MAX_TILE_BYTES, MATRIX_MAX_TILE_CELLS};
    let shapes: [([u64; 2], u64); 9] = [
        ([1, 1], 1),
        ([1, 7], 3),
        ([5, 3], 8),
        ([16, 16], 12),
        ([1, MATRIX_MAX_TILE_CELLS], 60),
        ([MATRIX_MAX_TILE_CELLS, 1], 60),
        ([1024, 1024], 60),
        ([1 << 13, 1 << 7], 60),
        ([1, 1], MATRIX_MAX_TILE_BYTES - 4),
    ];
    for (tile, stride) in shapes {
        let geom = BlockGeom {
            block_id: 1,
            stride,
            tile,
            extent: [16, 16],
            growing: false,
            region: Region::NONE,
        };
        let [rows, cols] = tile;
        assert!(geom.cells() <= MATRIX_MAX_TILE_CELLS);
        assert!(geom.cells() * geom.slot_len() <= MATRIX_MAX_TILE_BYTES);
        let edge = |n: u64| -> Vec<u64> {
            if n <= 16 {
                (0..n).collect()
            } else {
                vec![0, 1, 2, n / 2 - 1, n / 2, n - 3, n - 2, n - 1]
            }
        };
        let mut slots = std::collections::BTreeSet::new();
        for row in edge(rows) {
            for col in edge(cols) {
                let slot = BlockGeom::slot_index(row, col, cols);
                assert!(slot < geom.cells(), "{tile:?} {row} {col}");
                assert!(slots.insert(slot), "{tile:?}: two cells share slot {slot}");
                assert_eq!((slot / cols, slot % cols), (row, col));
                assert!(geom.slot_at(slot) >= geom.slots_at());
                assert!(geom.slot_at(slot) + geom.slot_len() <= geom.tile_bytes());
                assert!(slot / 8 < geom.bitmap_len());
                // The same cell in tiles far apart, up to the last key.
                for (tile_row, tile_col) in [
                    (0, 0),
                    (3, 9),
                    ((u64::MAX - rows + 1) / rows, (u64::MAX - cols + 1) / cols),
                ] {
                    let key = MatrixKey::new(tile_row * rows + row, tile_col * cols + col);
                    let (coord, located) = geom.locate(key);
                    assert_eq!((coord.row, coord.col, located), (tile_row, tile_col, slot));
                }
            }
        }
    }
    let last = BlockGeom {
        block_id: 1,
        stride: 8,
        tile: [3, 5],
        extent: [u64::MAX, u64::MAX],
        growing: false,
        region: Region::NONE,
    }
    .locate(MatrixKey::new(u64::MAX, u64::MAX));
    assert_eq!((last.0.row, last.0.col), (u64::MAX / 3, u64::MAX / 5));
}

/// A region entry or chunk offset that cannot describe a region is refused
/// before anything is computed from it.
#[test]
fn region_entries_that_cannot_be_regions_are_refused() {
    let build = |growing: bool| {
        let store = MemStore::new();
        let mut w =
            TileWriter::create(&mut store.clone(), geometry(growing), 1 << 20, [7; 16]).unwrap();
        put(&mut w, &mut store.clone(), MatrixKey::new(1, 1), 11);
        w.engine.publish(&mut store.clone()).unwrap();
        w.engine.checkpoint(&mut store.clone(), u64::MAX).unwrap();
        let meta = w.meta;
        let entry = (meta + geometry(growing).region_at(0)) as usize;
        (store, meta, entry)
    };
    let refused_at_open = |store: &MemStore, meta: u64| {
        assert!(matches!(
            TileReader::open(store, geometry(false), meta),
            Err(Error::InvalidMatrixLayout)
        ));
        assert!(matches!(
            TileWriter::open(&mut store.clone(), geometry(false), meta),
            Err(Error::InvalidMatrixLayout)
        ));
    };
    // No tiles per record.
    let (store, meta, entry) = build(false);
    store.0.borrow_mut().bytes[entry..entry + 8].copy_from_slice(&0u64.to_le_bytes());
    refused_at_open(&store, meta);
    // No region.
    let (store, meta, entry) = build(false);
    store.0.borrow_mut().bytes[entry + 32..entry + 40].copy_from_slice(&0u64.to_le_bytes());
    refused_at_open(&store, meta);
    // A chunk offset no tile can be at: the lookup is refused, not wrapped.
    let (store, meta, entry) = build(true);
    let (coord, _) = BLOCK.locate(MatrixKey::new(20, 0));
    let chunk1 = entry + 40;
    store.0.borrow_mut().bytes[chunk1..chunk1 + 8].copy_from_slice(&(u64::MAX - 8).to_le_bytes());
    let mut r = TileReader::open(&store, geometry(true), meta).unwrap();
    assert!(matches!(
        r.tile(&store, 0, coord),
        Err(Error::InvalidMatrixLayout)
    ));
}

/// A block of 1 KiB cells, 64 x 64 of them: one overwrite of every cell is
/// about 4 MiB, sixty times the smallest ring.
const WIDE_CELLS: BlockGeom = BlockGeom {
    block_id: 9,
    stride: 1024,
    tile: [4, 8],
    extent: [16, 16],
    growing: false,
    region: Region::NONE,
};

fn wide_geometry() -> Geometry {
    Geometry {
        dims: [64, 64],
        growing: false,
        blocks: vec![BlockGeom {
            extent: [64, 64],
            ..WIDE_CELLS
        }],
        extra_len: 0,
        log: false,
    }
}

fn wide_cell(value: u8) -> Vec<u8> {
    let mut out = vec![value; 1028];
    let crc = crc32fast::hash(&out[..1024]);
    out[1024..].copy_from_slice(&crc.to_le_bytes());
    out
}

fn wide_keys() -> impl Iterator<Item = MatrixKey> {
    (0..64).flat_map(|r| (0..64).map(move |c| MatrixKey::new(r, c)))
}

fn wide_put_all(w: &mut TileWriter, store: &MemStore, value: u8) {
    for key in wide_keys() {
        let (coord, index) = WIDE_CELLS.locate(key);
        let tile = w.tile(&mut store.clone(), 0, coord, true).unwrap().unwrap();
        w.engine
            .stage(
                &mut store.clone(),
                tile + WIDE_CELLS.slot_at(index),
                &wide_cell(value),
            )
            .unwrap();
    }
}

/// The value a reader sees in a wide cell, after checking the cell is whole.
fn wide_seen(r: &mut TileReader, store: &MemStore, key: MatrixKey) -> crate::Result<Option<u8>> {
    let (coord, index) = WIDE_CELLS.locate(key);
    let Some(tile) = r.tile(store, 0, coord)? else {
        return Ok(None);
    };
    let mut bytes = vec![0u8; 1028];
    r.reader
        .read(store, tile + WIDE_CELLS.slot_at(index), &mut bytes)?;
    assert!(
        bytes[..1024].iter().all(|b| *b == bytes[0]),
        "{key:?} mixes two publications"
    );
    Ok(Some(bytes[0]))
}

#[test]
fn a_publication_larger_than_the_ring_streams_through_overflow_and_commits_whole() {
    let store = MemStore::new();
    let mut w = TileWriter::create(
        &mut store.clone(),
        wide_geometry(),
        super::wal::MIN_RING,
        [7; 16],
    )
    .unwrap();
    let meta = w.meta;
    // The first load appends fresh tiles and never touches the ring.
    wide_put_all(&mut w, &store, 1);
    w.engine.publish(&mut store.clone()).unwrap();
    let mut before = TileReader::open(&store, wide_geometry(), meta).unwrap();

    // Overwriting every cell is sixty rings' worth of bytes in one publication.
    wide_put_all(&mut w, &store, 2);
    // Later spills fill the region the first one opened, and each new region
    // is at least as large as what streamed before it: a few regions, not
    // one per spill.
    assert!(
        (1..=4).contains(&w.engine.stats.overflow_appended),
        "the publication took {} regions: {:?}",
        w.engine.stats.overflow_appended,
        w.engine.stats
    );
    assert_eq!(
        wide_seen(&mut before, &store, MatrixKey::new(63, 63)).unwrap(),
        Some(1),
        "streamed bytes reached a reader before the commit"
    );
    w.engine.publish(&mut store.clone()).unwrap();
    for key in wide_keys() {
        assert_eq!(
            wide_seen(&mut before, &store, key).unwrap(),
            Some(1),
            "{key:?}"
        );
    }
    before.reader.follow(&store).unwrap();
    for key in wide_keys() {
        assert_eq!(
            wide_seen(&mut before, &store, key).unwrap(),
            Some(2),
            "{key:?}"
        );
    }

    // A reopened writer and a new reader find the publication.
    let mut reopened = TileWriter::open(&mut store.clone(), wide_geometry(), meta).unwrap();
    let mut fresh = TileReader::open(&store, wide_geometry(), meta).unwrap();
    for key in wide_keys().step_by(97) {
        assert_eq!(
            wide_seen(&mut fresh, &store, key).unwrap(),
            Some(2),
            "{key:?}"
        );
        let (coord, index) = WIDE_CELLS.locate(key);
        let tile = reopened
            .tile(&mut store.clone(), 0, coord, false)
            .unwrap()
            .unwrap();
        let mut bytes = vec![0u8; 1028];
        reopened
            .engine
            .read(&store, tile + WIDE_CELLS.slot_at(index), &mut bytes)
            .unwrap();
        assert_eq!(bytes[0], 2);
    }
}

/// Many publications each larger than the ring, each streamed through an
/// index: a reader that follows every one (and reads while the next one
/// streams, after the writer put the one before in place) and a reader
/// that falls behind them all both follow, keeping only the indexes not in
/// place yet (a reader holds at most a few).
#[test]
fn a_reader_behind_many_streamed_publications_follows_them() {
    let store = MemStore::new();
    let mut w = TileWriter::create(
        &mut store.clone(),
        wide_geometry(),
        super::wal::MIN_RING,
        [7; 16],
    )
    .unwrap();
    let meta = w.meta;
    wide_put_all(&mut w, &store, 1);
    w.engine.publish(&mut store.clone()).unwrap();
    let mut behind = TileReader::open(&store, wide_geometry(), meta).unwrap();
    let streamed = super::view::MAX_INDEXES as u8 + 4;
    let mut following = TileReader::open(&store, wide_geometry(), meta).unwrap();
    for value in 2..2 + streamed {
        wide_put_all(&mut w, &store, value);
        // A read while the publication streams: the writer has already put
        // the one before in place, and the read sees that header.
        assert_eq!(
            wide_seen(&mut following, &store, MatrixKey::new(5, 9)).unwrap(),
            Some(value - 1)
        );
        w.engine.publish(&mut store.clone()).unwrap();
        following.reader.follow(&store).unwrap();
        assert_eq!(
            wide_seen(&mut following, &store, MatrixKey::new(5, 9)).unwrap(),
            Some(value)
        );
    }
    assert!(
        w.engine.stats.indexed >= u64::from(streamed),
        "{:?}",
        w.engine.stats
    );
    behind.reader.follow(&store).unwrap();
    for key in wide_keys().step_by(31) {
        assert_eq!(
            wide_seen(&mut behind, &store, key).unwrap(),
            Some(1 + streamed),
            "{key:?}"
        );
    }
}

/// Writes `value` into the wide cells `keys` (one tile each, or so).
fn wide_put(w: &mut TileWriter, store: &MemStore, keys: &[MatrixKey], value: u8) {
    for &key in keys {
        let (coord, index) = WIDE_CELLS.locate(key);
        let tile = w.tile(&mut store.clone(), 0, coord, true).unwrap().unwrap();
        w.engine
            .stage(
                &mut store.clone(),
                tile + WIDE_CELLS.slot_at(index),
                &wide_cell(value),
            )
            .unwrap();
    }
}

/// A ring allowed to grow takes segments instead of checkpointing while
/// publications pile up: a reader following every publication, a reader
/// opened at the end and a reopened writer all see each publication whole,
/// and the ring checkpoints less often than one that cannot grow.
#[test]
fn a_ring_that_may_grow_takes_segments_instead_of_checkpointing() {
    let run = |max_segments: usize| {
        let store = MemStore::new();
        let mut w = TileWriter::create(
            &mut store.clone(),
            wide_geometry(),
            super::wal::MIN_RING,
            [7; 16],
        )
        .unwrap();
        w.engine.set_max_segments(1);
        let meta = w.meta;
        wide_put_all(&mut w, &store, 1);
        w.engine.publish(&mut store.clone()).unwrap();
        w.engine.set_max_segments(max_segments);
        let mut following = TileReader::open(&store, wide_geometry(), meta).unwrap();
        let keys: Vec<MatrixKey> = wide_keys().collect();
        let checkpoints = w.engine.stats.checkpoints;
        for round in 0..24u8 {
            // About 20 KiB a publication: three fit one segment.
            let chunk: Vec<MatrixKey> = keys
                .iter()
                .copied()
                .skip(usize::from(round) * 19)
                .take(19)
                .collect();
            wide_put(&mut w, &store, &chunk, 2 + round);
            w.engine.publish(&mut store.clone()).unwrap();
            following.reader.follow(&store).unwrap();
            for key in &chunk {
                assert_eq!(
                    wide_seen(&mut following, &store, *key).unwrap(),
                    Some(2 + round)
                );
            }
        }
        let fresh_reader = TileReader::open(&store, wide_geometry(), meta);
        let reopened = TileWriter::open(&mut store.clone(), wide_geometry(), meta);
        let mut fresh_reader = fresh_reader.unwrap();
        reopened.unwrap();
        for (n, key) in keys.iter().take(24 * 19).enumerate() {
            let want = 2 + (n / 19) as u8;
            assert_eq!(
                wide_seen(&mut fresh_reader, &store, *key).unwrap(),
                Some(want),
                "{key:?}"
            );
        }
        (
            w.engine.stats.segments,
            w.engine.stats.checkpoints - checkpoints,
            w.engine.ring.count,
        )
    };
    let (fixed_segments, fixed_checkpoints, _) = run(1);
    let (grown, grown_checkpoints, count) = run(4);
    assert_eq!(fixed_segments, 0);
    assert_eq!(grown, 3, "count {count}");
    assert_eq!(count, 4);
    assert!(
        grown_checkpoints < fixed_checkpoints,
        "{grown_checkpoints} checkpoints growing, {fixed_checkpoints} fixed"
    );
}

/// A segment table entry that checks out but names space without its
/// segment's stamp (space the file was cut back from and then reused) is
/// not a segment: the ring keeps the segments before it.
#[test]
fn a_table_entry_naming_space_without_a_stamp_is_not_a_segment() {
    use super::wal::Ring;
    let store = MemStore::new();
    let mut w = TileWriter::create(
        &mut store.clone(),
        wide_geometry(),
        super::wal::MIN_RING,
        [7; 16],
    )
    .unwrap();
    w.engine.set_max_segments(1);
    wide_put_all(&mut w, &store, 1);
    w.engine.publish(&mut store.clone()).unwrap();
    let ring = w.engine.ring;
    // Space after the ring the file holds, as long as a segment.
    let at = (ring.base + ring.len + 4096).next_multiple_of(4096);
    assert!(at + ring.seg_area() <= store.len());
    {
        let mut shared = store.0.borrow_mut();
        let slot = ring.table_slot(1) as usize;
        shared.bytes[slot..slot + 16].copy_from_slice(&Ring::table_entry(1, at));
    }
    let loaded = Ring::within(ring.base, ring.len, &store).unwrap();
    assert_eq!(loaded.count, 1);
    // With the stamp in place the same entry is a segment.
    {
        let mut shared = store.0.borrow_mut();
        let stamp = ring.segment_stamp(1);
        let start = (at - super::wal::SEGMENT_STAMP) as usize;
        shared.bytes[start..start + stamp.len()].copy_from_slice(&stamp);
    }
    let loaded = Ring::within(ring.base, ring.len, &store).unwrap();
    assert_eq!(loaded.count, 2);
    assert_eq!(loaded.segs[1], at);
}

/// A crash anywhere inside a publication that grows the ring (the sync that
/// makes the new segment durable, the barrier before the commit, the one
/// after it), keeping any prefix of the writes since the last sync, shows
/// the publication whole or not at all, and every earlier one.
#[test]
#[cfg_attr(miri, ignore = "thousands of ring writes; run natively")]
fn a_crash_while_the_ring_grows_recovers_all_or_nothing() {
    let keys: Vec<MatrixKey> = wide_keys().collect();
    let chunk = |round: usize| -> Vec<MatrixKey> {
        keys.iter().copied().skip(round * 19).take(19).collect()
    };
    // The writer as it is before round `rounds`, every round published.
    let build = |rounds: usize| {
        let store = MemStore::new();
        let mut w = TileWriter::create(
            &mut store.clone(),
            wide_geometry(),
            super::wal::MIN_RING,
            [7; 16],
        )
        .unwrap();
        // The load streams past a ring of one segment; the rounds after it
        // may grow the ring.
        w.engine.set_max_segments(1);
        wide_put_all(&mut w, &store, 1);
        w.engine.publish(&mut store.clone()).unwrap();
        w.engine.set_max_segments(4);
        for round in 0..rounds {
            wide_put(&mut w, &store, &chunk(round), 2 + round as u8);
            w.engine.publish(&mut store.clone()).unwrap();
        }
        (store, w)
    };
    // The first round whose publication grows the ring.
    let (_, probe) = build(0);
    drop(probe);
    let mut growing = None;
    for round in 0..24 {
        let (store, mut w) = build(round);
        let before = w.engine.stats.segments;
        wide_put(&mut w, &store, &chunk(round), 2 + round as u8);
        w.engine.publish(&mut store.clone()).unwrap();
        if w.engine.stats.segments > before {
            growing = Some(round);
            break;
        }
    }
    let round = growing.expect("no publication grew the ring");
    // The sync that makes the new segment durable, while the round stages:
    // nothing of it is published, and the file opens as it was.
    {
        let (store, mut w) = build(round);
        let meta = w.meta;
        store.fail_sync_in(1);
        let mut failed = false;
        for &key in &chunk(round) {
            let (coord, index) = WIDE_CELLS.locate(key);
            let tile = w.tile(&mut store.clone(), 0, coord, true).unwrap().unwrap();
            if w.engine
                .stage(
                    &mut store.clone(),
                    tile + WIDE_CELLS.slot_at(index),
                    &wide_cell(2 + round as u8),
                )
                .is_err()
            {
                failed = true;
                break;
            }
        }
        assert!(failed, "the round staged without growing the ring");
        let writes = store.writes_since_sync();
        for keep in 0..=writes {
            for torn in [0usize, 7, 4000] {
                let crashed = store.crashed(keep, torn);
                let what = format!("growing sync, keep {keep} of {writes}, torn {torn}");
                TileWriter::open(&mut crashed.clone(), wide_geometry(), meta).unwrap();
                let mut r = TileReader::open(&crashed, wide_geometry(), meta).unwrap();
                for key in chunk(round) {
                    assert_eq!(wide_seen(&mut r, &crashed, key).unwrap(), Some(1), "{what}");
                }
                for earlier in 0..round {
                    assert_eq!(
                        wide_seen(&mut r, &crashed, chunk(earlier)[0]).unwrap(),
                        Some(2 + earlier as u8),
                        "{what}: round {earlier}"
                    );
                }
            }
        }
    }
    let mut outcomes = [0usize; 2];
    for fail_at in 1..=3u64 {
        let (store, mut w) = build(round);
        let meta = w.meta;
        wide_put(&mut w, &store, &chunk(round), 2 + round as u8);
        store.fail_sync_in(fail_at);
        if w.engine.publish(&mut store.clone()).is_ok() {
            continue;
        }
        let writes = store.writes_since_sync();
        for keep in 0..=writes {
            for torn in [0usize, 7, 4000] {
                let crashed = store.crashed(keep, torn);
                let what = format!("sync {fail_at}, keep {keep} of {writes}, torn {torn}");
                // The writer recovers first: a commit frame the header does
                // not show yet is adopted then, and the reader sees it.
                TileWriter::open(&mut crashed.clone(), wide_geometry(), meta).unwrap();
                let mut r = TileReader::open(&crashed, wide_geometry(), meta).unwrap();
                let values: Vec<_> = chunk(round)
                    .iter()
                    .map(|key| wide_seen(&mut r, &crashed, *key).unwrap())
                    .collect();
                let old = values.iter().all(|v| *v == Some(1));
                let new = values.iter().all(|v| *v == Some(2 + round as u8));
                assert!(old || new, "{what}: {values:?}");
                outcomes[usize::from(new)] += 1;
                for earlier in 0..round {
                    let key = chunk(earlier)[0];
                    assert_eq!(
                        wide_seen(&mut r, &crashed, key).unwrap(),
                        Some(2 + earlier as u8),
                        "{what}: round {earlier}"
                    );
                }
            }
        }
    }
    assert!(outcomes[0] > 0 && outcomes[1] > 0, "{outcomes:?}");
}

/// Keyed heap pages start on 4 KiB boundaries of the file, in a new record
/// (whose header puts its payload anywhere) and in space carved from a
/// reclaimed overflow region (whose free space ends anywhere): a page write
/// then dirties one page of the host's cache, not two.
#[test]
fn keyed_pages_are_placed_on_page_boundaries() {
    let align = super::ring_store::PAGE_ALIGN;
    let store = MemStore::new();
    let mut w = TileWriter::create(
        &mut store.clone(),
        wide_geometry(),
        super::wal::MIN_RING,
        [7; 16],
    )
    .unwrap();
    // No region yet: the pages go in a new record.
    for pages in [1u64, 3, 16] {
        let at = w
            .engine
            .place_record(&mut store.clone(), super::RecordKind::Heap, pages * align)
            .unwrap();
        assert!(at.is_multiple_of(align), "{pages} new pages at {at}");
        assert!(at + pages * align <= store.len(), "pages past the record");
    }
    assert_eq!(w.engine.stats.carved, 0);
    // Large publications stream into overflow regions; once they are in
    // place and reclaimed, pages are carved from the regions' free space.
    for value in 1..4 {
        wide_put_all(&mut w, &store, value);
        w.engine.publish(&mut store.clone()).unwrap();
    }
    w.engine.checkpoint(&mut store.clone(), u64::MAX).unwrap();
    assert!(w.engine.stats.overflow_appended > 0, "no overflow region");
    let mut placed = Vec::new();
    for pages in [1u64, 2, 5, 1, 7] {
        let at = w
            .engine
            .place_record(&mut store.clone(), super::RecordKind::Heap, pages * align)
            .unwrap();
        assert!(at.is_multiple_of(align), "{pages} carved pages at {at}");
        for &(other, len) in &placed {
            assert!(at + pages * align <= other || other + len <= at, "overlap");
        }
        placed.push((at, pages * align));
    }
    assert!(w.engine.stats.carved > 0, "no pages were carved");
}

/// Bytes a publication writes straight into space the file held are checked
/// instead of paid for with a barrier before the commit frame: one barrier
/// per publication. A crash that keeps the commit frame but not those bytes
/// loses the publication, which never returned; one that keeps them keeps
/// it, even when its header did not reach the disk.
#[test]
fn direct_writes_into_held_space_are_checked_not_ordered() {
    let align = super::ring_store::PAGE_ALIGN;
    let store = MemStore::new();
    let mut w = TileWriter::create(
        &mut store.clone(),
        wide_geometry(),
        super::wal::MIN_RING,
        [7; 16],
    )
    .unwrap();
    // Space the file holds once published: a page appended and published.
    let page = w
        .engine
        .place_record(&mut store.clone(), super::RecordKind::Heap, align)
        .unwrap();
    w.engine.stage(&mut store.clone(), 4096, &[1; 8]).unwrap();
    w.engine.publish(&mut store.clone()).unwrap();
    let published = w.engine.published();
    let barriers = w.engine.stats.barriers;
    // The next publication writes the page straight to the file.
    assert!(
        w.engine
            .write_unreferenced(&mut store.clone(), page + 16, &[0xAB; 4080])
            .unwrap()
    );
    w.engine.stage(&mut store.clone(), 4096, &[2; 8]).unwrap();
    // Its one barrier fails: the crash leaves any of the writes since.
    store.fail_sync_in(1);
    assert!(w.engine.publish(&mut store.clone()).is_err());
    assert_eq!(
        w.engine.stats.barriers, barriers,
        "a barrier before the commit"
    );
    assert_eq!(w.engine.stats.checked_publications, 1);
    let ring = (w.engine.ring.base, w.engine.ring.len);
    let pending = store.writes_since_sync();
    let mut both = false;
    for skip in 0..pending {
        let crashed = store.crashed_keeping(&|i| i != skip);
        let reopened = super::ring_store::RingStore::open(&mut crashed.clone(), ring, 0).unwrap();
        let mut bytes = [0u8; 4080];
        crashed.read_at(page + 16, &mut bytes).unwrap();
        if reopened.published() == published + 1 {
            assert_eq!(
                bytes, [0xAB; 4080],
                "crash {skip}: the publication shows torn bytes"
            );
            both = true;
        } else {
            assert_eq!(reopened.published(), published, "crash {skip}");
        }
    }
    assert!(both, "no crash kept the publication");
    // A range staged over checked bytes in the same generation gives the
    // checks up: a checkpoint would copy it over them.
    let store = MemStore::new();
    let mut w = TileWriter::create(
        &mut store.clone(),
        wide_geometry(),
        super::wal::MIN_RING,
        [8; 16],
    )
    .unwrap();
    let page = w
        .engine
        .place_record(&mut store.clone(), super::RecordKind::Heap, align)
        .unwrap();
    w.engine.stage(&mut store.clone(), 4096, &[1; 8]).unwrap();
    w.engine.publish(&mut store.clone()).unwrap();
    let barriers = w.engine.stats.barriers;
    w.engine
        .write_unreferenced(&mut store.clone(), page + 16, &[0xCD; 4080])
        .unwrap();
    w.engine
        .stage(&mut store.clone(), page + 16, &[0; 16])
        .unwrap();
    w.engine.publish(&mut store.clone()).unwrap();
    assert_eq!(
        w.engine.stats.barriers,
        barriers + 2,
        "the overlap paid the barrier"
    );
}

#[test]
fn overflow_regions_are_reused_once_no_reader_can_need_them() {
    let store = MemStore::new();
    let mut w = TileWriter::create(
        &mut store.clone(),
        wide_geometry(),
        super::wal::MIN_RING,
        [7; 16],
    )
    .unwrap();
    let meta = w.meta;
    wide_put_all(&mut w, &store, 1);
    w.engine.publish(&mut store.clone()).unwrap();
    wide_put_all(&mut w, &store, 2);
    w.engine.publish(&mut store.clone()).unwrap();
    // A reader holding the second generation while the writer moves on.
    let mut held = TileReader::open(&store, wide_geometry(), meta).unwrap();
    let appended = w.engine.stats.overflow_appended;
    let len = store.len();
    for value in 3..8 {
        wide_put_all(&mut w, &store, value);
        w.engine.publish(&mut store.clone()).unwrap();
    }
    assert!(w.engine.stats.overflow_reused > 0, "no region was reused");
    assert!(
        w.engine.stats.overflow_appended <= appended * 2,
        "five more large publications kept appending regions: {} after {appended}",
        w.engine.stats.overflow_appended
    );
    let grown = store.len() - len;
    assert!(
        grown <= 2 * (len / 2).max(8 << 20),
        "the file grew {grown} bytes for five rewrites of the same cells"
    );
    // The held reader sees its own generation or is told it expired; it
    // never reads a reused region's newer bytes as its own.
    for key in wide_keys().step_by(53) {
        match wide_seen(&mut held, &store, key) {
            Ok(value) => assert_eq!(value, Some(2), "{key:?}"),
            Err(Error::SnapshotExpired { .. }) => {}
            Err(error) => panic!("{error}"),
        }
    }
    held.reader.follow(&store).unwrap();
    for key in wide_keys() {
        assert_eq!(
            wide_seen(&mut held, &store, key).unwrap(),
            Some(7),
            "{key:?}"
        );
    }
}

/// A crash at any point of a publication that streamed through overflow
/// regions recovers the state before it or the whole publication.
#[test]
fn a_crash_inside_a_streamed_publication_recovers_all_or_nothing() {
    let mut outcomes = [0usize; 2];
    for failing_sync in 1..=3 {
        let store = MemStore::new();
        let mut w = TileWriter::create(
            &mut store.clone(),
            wide_geometry(),
            super::wal::MIN_RING,
            [7; 16],
        )
        .unwrap();
        let meta = w.meta;
        wide_put_all(&mut w, &store, 1);
        w.engine.publish(&mut store.clone()).unwrap();
        wide_put_all(&mut w, &store, 2);
        store.fail_sync_in(failing_sync);
        if w.engine.publish(&mut store.clone()).is_ok() {
            continue;
        }
        let writes = store.writes_since_sync();
        let step = (writes / 12).max(1);
        for keep in (0..=writes).step_by(step).chain([writes]) {
            for torn in [0usize, 3000] {
                let crashed = store.crashed(keep, torn);
                TileWriter::open(&mut crashed.clone(), wide_geometry(), meta).unwrap();
                let mut r = TileReader::open(&crashed, wide_geometry(), meta).unwrap();
                let values: Vec<_> = wide_keys()
                    .step_by(31)
                    .map(|key| wide_seen(&mut r, &crashed, key).unwrap())
                    .collect();
                let old = values.iter().all(|v| *v == Some(1));
                let new = values.iter().all(|v| *v == Some(2));
                assert!(
                    old || new,
                    "sync {failing_sync} keep {keep} torn {torn}: {values:?}"
                );
                outcomes[usize::from(new)] += 1;
            }
        }
    }
    assert!(outcomes[0] > 0 && outcomes[1] > 0, "{outcomes:?}");
}

/// A checkpoint of every publication copies a range once when later
/// publications of the same checkpoint rewrite it whole: the newest value
/// lands, and the older copies are not written at all.
#[test]
fn a_checkpoint_copies_a_rewritten_range_once() {
    let mut store = MemStore::new();
    let mut w = TileWriter::create(&mut store, geometry(false), 1 << 20, [7; 16]).unwrap();
    let key = MatrixKey::new(3, 5);
    // The tile's first write, with its header, in place first.
    put(&mut w, &mut store, key, 1);
    w.engine.publish(&mut store).unwrap();
    w.engine.checkpoint_all(&mut store).unwrap();
    for generation in 2..=20u64 {
        put(&mut w, &mut store, key, generation);
        w.engine.publish(&mut store).unwrap();
    }
    let before = w.engine.stats.in_place_writes;
    w.engine.checkpoint_all(&mut store).unwrap();
    assert_eq!(w.engine.stats.in_place_writes - before, 1);
    assert_eq!(mine(&mut w, &mut store, key), Some(20));
    let mut r = TileReader::open(&store, geometry(false), w.meta).unwrap();
    assert_eq!(seen(&mut r, &store, key).unwrap(), Some(20));
}

/// A source that counts the reads that reach it.
struct Counting<'a> {
    inner: &'a MemStore,
    reads: std::cell::Cell<usize>,
}

impl TileSource for Counting<'_> {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> crate::Result<()> {
        self.reads.set(self.reads.get() + 1);
        self.inner.read_at(offset, buf)
    }
    fn len(&self) -> crate::Result<u64> {
        TileSource::len(self.inner)
    }
}

#[test]
fn a_reader_reads_a_published_chunk_offset_once() {
    let store = MemStore::new();
    let geom = geometry(true);
    let mut w = TileWriter::create(&mut store.clone(), geom.clone(), 1 << 20, [7; 16]).unwrap();
    // Row 20 is in chunk 2: its offset is an entry of the metadata.
    let key = MatrixKey::new(20, 3);
    put(&mut w, &mut store.clone(), key, 9);
    w.engine.publish(&mut store.clone()).unwrap();
    let (coord, _) = BLOCK.locate(key);
    let at = w.tile(&mut store.clone(), 0, coord, false).unwrap();
    assert!(at.is_some());
    let source = Counting {
        inner: &store,
        reads: std::cell::Cell::new(0),
    };
    let mut r = TileReader::open(&source, geom, w.meta).unwrap();
    let lookup = |r: &mut TileReader| {
        let before = source.reads.get();
        let mut oldest = u64::MAX;
        let found = r.tile_unsettled(&source, 0, coord, &mut oldest).unwrap();
        assert_eq!(found, at);
        source.reads.get() - before
    };
    // A pass that did not settle caches nothing.
    assert!(lookup(&mut r) > 0);
    r.finish_pass(false);
    assert!(lookup(&mut r) > 0);
    // Once a pass settles, the offset is not read again.
    r.finish_pass(true);
    assert_eq!(lookup(&mut r), 0);
    r.finish_pass(true);
    // A validated lookup uses the same cache.
    let before = source.reads.get();
    assert_eq!(r.tile(&source, 0, coord).unwrap(), at);
    assert_eq!(source.reads.get(), before);
    // A chunk not written yet is absent, and its absence is not cached.
    let (empty, _) = BLOCK.locate(MatrixKey::new(100, 0));
    assert_eq!(r.tile(&source, 0, empty).unwrap(), None);
    let before = source.reads.get();
    assert_eq!(r.tile(&source, 0, empty).unwrap(), None);
    assert!(source.reads.get() > before);
}

// ---- runs of adjacent direct writes ----

/// Where the log bytes of a [`RunFile`] start in its region.
const LOG_AT: u64 = 64;

/// A ring engine with a region the file held at the last publication, as a
/// log region is: its first eight bytes are the region's published end,
/// staged through the ring by every publication; log bytes are written
/// straight into it from [`LOG_AT`], as runs. A keyed-style page, also held,
/// stands beside it.
struct RunFile {
    store: MemStore,
    w: TileWriter,
    region: u64,
    page: u64,
}

/// What a recovery of a crashed [`RunFile`] shows.
struct Recovered {
    generation: u64,
    end: u64,
    /// The first bytes of the region header after the end.
    side: [u8; 8],
    log: Vec<u8>,
    page: Vec<u8>,
}

fn run_file(len: u64, id: u8) -> RunFile {
    let store = MemStore::new();
    let mut w = TileWriter::create(
        &mut store.clone(),
        wide_geometry(),
        super::wal::MIN_RING,
        [id; 16],
    )
    .unwrap();
    // Two files made with the same `id` hold the same ring bytes: their
    // writers have one session number. A writer that opens the file later
    // draws its own.
    w.engine.set_session(0x5E55_0000 | u32::from(id));
    let (region, _) = w
        .engine
        .append_hole_record(&mut store.clone(), super::RecordKind::Tile, len)
        .unwrap();
    let page = w
        .engine
        .place_record(
            &mut store.clone(),
            super::RecordKind::Heap,
            super::ring_store::PAGE_ALIGN,
        )
        .unwrap();
    w.engine
        .write_fresh(&mut store.clone(), region, &[0; 16])
        .unwrap();
    w.engine.publish(&mut store.clone()).unwrap();
    RunFile {
        store,
        w,
        region,
        page,
    }
}

impl RunFile {
    fn log(&self, at: u64) -> u64 {
        self.region + LOG_AT + at
    }
    /// Appends `bytes` at log position `at` as a piece of a run.
    fn append(&mut self, at: u64, bytes: &[u8]) {
        let target = self.log(at);
        self.w
            .engine
            .append_run(&mut self.store.clone(), target, bytes)
            .unwrap();
    }
    /// Stages the region's end, as the publication that shows the run does.
    fn set_end(&mut self, end: u64) {
        self.w
            .engine
            .stage(&mut self.store.clone(), self.region, &end.to_le_bytes())
            .unwrap();
    }
    /// Publishes and returns the barriers it paid.
    fn publish(&mut self) -> u64 {
        let before = self.w.engine.stats.barriers;
        self.w.engine.publish(&mut self.store.clone()).unwrap();
        self.w.engine.stats.barriers - before
    }
    /// Publishes into a crash at the first barrier: the writes since the
    /// last one are pending, and a crash keeps any of them.
    fn publish_into_a_crash(&mut self) {
        let before = self.w.engine.stats.barriers;
        self.store.fail_sync_in(1);
        assert!(self.w.engine.publish(&mut self.store.clone()).is_err());
        assert_eq!(self.w.engine.stats.barriers, before);
    }
    fn ring(&self) -> (u64, u64) {
        (self.w.engine.ring.base, self.w.engine.ring.len)
    }
    /// The checks the newest publication the ring holds recorded.
    fn checks(&self) -> Vec<(u64, u32, u32)> {
        let ring = self.w.engine.ring;
        let header = ring.read_header(&self.store).unwrap();
        let newest = self.w.engine.published();
        let mut scratch = vec![0u8; 64 * 1024];
        let mut found = Vec::new();
        super::wal::scan(
            &mut self.store.clone(),
            ring,
            header.rule,
            header.tail,
            header.checkpointed + 1,
            newest,
            &mut scratch,
            &mut |_, event| {
                if let super::wal::ScanEvent::Check(generation, target, len, crc) = event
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
    /// Every check names bytes the file holds with the CRC it records.
    fn assert_checks_hold(&self) {
        for (target, len, crc) in self.checks() {
            let mut bytes = vec![0u8; len as usize];
            self.store.read_at(target, &mut bytes).unwrap();
            assert_eq!(crc32fast::hash(&bytes), crc, "check at {target} of {len}");
        }
    }
    fn recovered(&self, crashed: &MemStore, log_len: usize) -> Recovered {
        let engine =
            super::ring_store::RingStore::open(&mut crashed.clone(), self.ring(), 0).unwrap();
        let mut head = [0u8; 16];
        engine.read(crashed, self.region, &mut head).unwrap();
        let mut log = vec![0u8; log_len];
        crashed.read_at(self.log(0), &mut log).unwrap();
        let mut page = vec![0u8; 4080];
        crashed.read_at(self.page + 16, &mut page).unwrap();
        Recovered {
            generation: engine.published(),
            end: u64::from_le_bytes(head[..8].try_into().unwrap()),
            side: head[8..].try_into().unwrap(),
            log,
            page,
        }
    }
}

/// Bytes that differ from the zeros of a hole and from each other nearby.
fn run_bytes(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i % 251) as u8 + 1).collect()
}

/// Appends `data` to the log in pieces of `sizes`, one after another.
fn append_in_pieces(f: &mut RunFile, data: &[u8], sizes: &[usize]) {
    let mut at = 0usize;
    for &n in sizes {
        f.append(at as u64, &data[at..at + n]);
        at += n;
    }
    assert_eq!(at, data.len());
}

/// Pieces of a run: single bytes, pieces larger than the engine's 64 KiB
/// buffers, and sizes in between.
const PIECES: [usize; 8] = [1, 7, 4096, 33, 70_000, 12, 5000, 1];

/// Many adjacent appends are one run: the publication records one check,
/// the one a single direct write of all the bytes leaves, and pays one
/// barrier. The frames it writes are the same bytes either way, so nothing
/// that reads the ring can tell a run from one write.
#[test]
fn a_run_of_adjacent_appends_is_the_check_of_one_write() {
    let total: usize = PIECES.iter().sum();
    let data = run_bytes(total);
    let mut run = run_file(1 << 18, 21);
    append_in_pieces(&mut run, &data, &PIECES);
    run.set_end(total as u64);
    assert_eq!(run.publish(), 1, "a run pays one barrier");
    assert_eq!(run.w.engine.stats.checked_publications, 1);
    assert_eq!(
        run.checks(),
        [(run.log(0), total as u32, crc32fast::hash(&data))]
    );
    // The same file written with one direct write of the whole run.
    let mut one = run_file(1 << 18, 21);
    let target = one.log(0);
    assert!(
        one.w
            .engine
            .write_unreferenced(&mut one.store.clone(), target, &data)
            .unwrap()
    );
    one.set_end(total as u64);
    assert_eq!(one.publish(), 1);
    assert_eq!(one.checks(), run.checks());
    let (base, len) = run.ring();
    assert_eq!(one.ring(), (base, len));
    let ring = base as usize..(base + len) as usize;
    assert!(
        one.store.0.borrow().bytes[ring.clone()] == run.store.0.borrow().bytes[ring],
        "the ring of a run differs from the ring of one write"
    );
    // A reopened writer adopts it and carries on: the next run is a check
    // of its own bytes only.
    let reopened = run.recovered(&run.store, total);
    assert_eq!(reopened.generation, run.w.engine.published());
    assert_eq!((reopened.end, &reopened.log), (total as u64, &data));
    let more = run_bytes(300);
    run.append(total as u64, &more[..100]);
    run.append(total as u64 + 100, &more[100..]);
    run.set_end(total as u64 + 300);
    assert_eq!(run.publish(), 1);
    assert_eq!(
        run.checks(),
        [(run.log(total as u64), 300, crc32fast::hash(&more))]
    );
}

/// A crash inside the publication of a run keeps any subset of the writes
/// since the last barrier: the pieces of the run, the frame of checks, the
/// commit frame. Recovery shows the whole publication, the new end with
/// every byte below it, or none of it.
#[test]
fn a_crash_inside_the_publication_of_a_run_recovers_all_or_nothing() {
    // A single byte, a page, a piece larger than the engine's buffers and a
    // short one. Every subset of the pending writes is tried, so each piece
    // more doubles the work; the test after this one leaves out each of
    // the eight pieces of `PIECES` in turn.
    const SUBSET_PIECES: [usize; 4] = [1, 4096, 70_000, 12];
    let total: usize = SUBSET_PIECES.iter().sum();
    let data = run_bytes(total);
    let mut f = run_file(1 << 18, 22);
    let published = f.w.engine.published();
    // The header of the publication before is still pending: a crash that
    // loses it loses nothing, the frames show that publication.
    let earlier = f.store.writes_since_sync();
    assert_eq!(earlier, 1);
    append_in_pieces(&mut f, &data, &SUBSET_PIECES);
    f.set_end(total as u64);
    f.publish_into_a_crash();
    assert_eq!(f.w.engine.stats.checked_publications, 1);
    let pending = f.store.writes_since_sync();
    assert!(
        pending > earlier + SUBSET_PIECES.len() && pending <= 8,
        "{pending} writes pending"
    );
    let mut adopted = 0usize;
    for mask in 0u32..1 << pending {
        let crashed = f.store.crashed_keeping(&|i| mask >> i & 1 == 1);
        let seen = f.recovered(&crashed, total);
        if seen.generation == published + 1 {
            assert_eq!(seen.end, total as u64, "subset {mask:b}");
            assert!(seen.log == data, "subset {mask:b}: a torn run was adopted");
            adopted += 1;
        } else {
            assert_eq!(
                (seen.generation, seen.end),
                (published, 0),
                "subset {mask:b}"
            );
        }
    }
    assert_eq!(
        adopted,
        1 << earlier,
        "only a crash that kept every write of the publication keeps it"
    );
    // And every prefix of the writes, the next one torn. The last write,
    // the commit frame, is whole within 4000 bytes.
    for keep in 0..=pending {
        for torn in [0usize, 1, 5, 13, 4000] {
            let seen = f.recovered(&f.store.crashed(keep, torn), total);
            if seen.generation == published + 1 {
                assert!(
                    keep == pending || (keep + 1 == pending && torn == 4000),
                    "keep {keep} torn {torn}"
                );
                assert!(seen.end == total as u64 && seen.log == data);
            } else {
                assert_eq!((seen.generation, seen.end), (published, 0), "keep {keep}");
            }
        }
    }
}

/// A run whose bytes did not all arrive does not match its check: recovery
/// adopts the generation before, whichever piece is missing or damaged and
/// although the commit frame is whole.
#[test]
fn a_torn_run_fails_its_check_and_the_generation_before_is_adopted() {
    let total: usize = PIECES.iter().sum();
    let data = run_bytes(total);
    let mut f = run_file(1 << 18, 23);
    let published = f.w.engine.published();
    let earlier = f.store.writes_since_sync();
    append_in_pieces(&mut f, &data, &PIECES);
    f.set_end(total as u64);
    f.publish_into_a_crash();
    // The pieces are the first writes of the publication, in order.
    for missing in earlier..earlier + PIECES.len() {
        let crashed = f.store.crashed_keeping(&|i| i != missing);
        let seen = f.recovered(&crashed, total);
        assert_eq!(
            (seen.generation, seen.end),
            (published, 0),
            "piece {missing}"
        );
    }
    // Every write arrived, but a byte of the run is not what was written.
    for at in [0usize, 1, 4104, 70_000, total - 1] {
        let crashed = f.store.crashed_keeping(&|_| true);
        let offset = f.log(at as u64) as usize;
        crashed.0.borrow_mut().bytes[offset] ^= 0x40;
        let seen = f.recovered(&crashed, total);
        assert_eq!(
            (seen.generation, seen.end),
            (published, 0),
            "damage at {at}"
        );
    }
    // The last piece cut short, as a torn write leaves it.
    let crashed = f.store.crashed_keeping(&|_| true);
    crashed.0.borrow_mut().bytes[f.log(total as u64 - 1) as usize] = 0;
    assert_eq!(f.recovered(&crashed, total).generation, published);
    // Undamaged, the same crash keeps the publication.
    let crashed = f.store.crashed_keeping(&|_| true);
    assert_eq!(f.recovered(&crashed, total).generation, published + 1);
}

/// A write that follows no open run starts another: a second check, still
/// one barrier. Both runs keep growing, whichever is appended to.
#[test]
fn a_write_apart_from_a_run_starts_another_run() {
    let data = run_bytes(1000);
    let mut f = run_file(1 << 16, 24);
    f.append(0, &data[..100]);
    f.append(500, &data[500..600]);
    f.append(100, &data[100..250]);
    f.append(600, &data[600..1000]);
    f.append(250, &data[250..300]);
    // A write before a run does not join it.
    f.append(400, &data[400..500]);
    f.set_end(1000);
    assert_eq!(f.publish(), 1);
    let mut checks = f.checks();
    checks.sort_unstable();
    assert_eq!(
        checks,
        [
            (f.log(0), 300, crc32fast::hash(&data[..300])),
            (f.log(400), 100, crc32fast::hash(&data[400..500])),
            (f.log(500), 500, crc32fast::hash(&data[500..])),
        ]
    );
}

/// More runs than the engine keeps open: a run that gets no place takes the
/// place of the one extended least recently, whose check keeps the bytes it
/// had. Every byte is still checked and the publication still pays one
/// barrier; only the number of checks grows.
#[test]
fn more_runs_than_places_are_more_checks_not_a_barrier() {
    let data = run_bytes(8 * 1000);
    // Four runs appended to in turn stay four checks.
    let mut f = run_file(1 << 16, 25);
    for round in 0..10usize {
        for place in 0..4usize {
            let at = place * 1000 + round * 10;
            f.append(at as u64, &data[at..at + 10]);
        }
    }
    f.set_end(4000);
    assert_eq!(f.publish(), 1);
    let mut checks = f.checks();
    checks.sort_unstable();
    let expected: Vec<_> = (0..4usize)
        .map(|place| {
            let at = place * 1000;
            (f.log(at as u64), 100, crc32fast::hash(&data[at..at + 100]))
        })
        .collect();
    assert_eq!(checks, expected);
    // Six do not: each turn finds its run sealed and starts a new check.
    let mut f = run_file(1 << 16, 26);
    let earlier = f.store.writes_since_sync();
    for round in 0..10usize {
        for place in 0..6usize {
            let at = place * 1000 + round * 10;
            f.append(at as u64, &data[at..at + 10]);
        }
    }
    f.set_end(6000);
    f.publish_into_a_crash();
    assert_eq!(f.w.engine.stats.checked_publications, 1);
    let published = f.w.engine.published();
    let crashed = f.store.crashed_keeping(&|_| true);
    let seen = f.recovered(&crashed, 6000);
    assert_eq!((seen.generation, seen.end), (published + 1, 6000));
    for place in 0..6usize {
        let at = place * 1000;
        assert_eq!(seen.log[at..at + 100], data[at..at + 100]);
    }
    // A crash that loses any one piece loses the publication.
    for missing in earlier..earlier + 60 {
        let crashed = f.store.crashed_keeping(&|i| i != missing);
        assert_eq!(f.recovered(&crashed, 6000).generation, published);
    }
    // The checks are 60 pieces' bytes in fewer checks, each of bytes the
    // file holds.
    let mut f = run_file(1 << 16, 26);
    for round in 0..10usize {
        for place in 0..6usize {
            let at = place * 1000 + round * 10;
            f.append(at as u64, &data[at..at + 10]);
        }
    }
    f.set_end(6000);
    assert_eq!(f.publish(), 1);
    let checks = f.checks();
    assert!(checks.len() > 6 && checks.len() <= 60, "{}", checks.len());
    assert_eq!(checks.iter().map(|c| u64::from(c.1)).sum::<u64>(), 600);
    f.assert_checks_hold();
}

/// What cannot be one check costs the barrier before the commit frame, as
/// it does without runs. Nothing is refused, and the publication is whole
/// after a reopen.
#[test]
fn a_run_that_cannot_be_checked_pays_the_barrier() {
    let data = run_bytes(4000);
    let expect = |f: &mut RunFile, barriers: u64, what: &str| {
        let checked = f.w.engine.stats.checked_publications;
        let published = f.w.engine.published();
        f.set_end(4000);
        assert_eq!(f.publish(), barriers, "{what}");
        let now = f.w.engine.stats.checked_publications - checked;
        assert_eq!(now, u64::from(barriers == 1), "{what}");
        let seen = f.recovered(&f.store, 4000);
        assert_eq!((seen.generation, seen.end), (published + 1, 4000), "{what}");
        seen
    };
    // A write over part of the open run.
    let mut f = run_file(1 << 16, 27);
    f.append(0, &data[..100]);
    f.append(100, &data[100..200]);
    f.append(150, &data[..20]);
    let seen = expect(&mut f, 2, "an overlap with the run");
    assert_eq!(seen.log[150..170], data[..20]);
    // A write over the start of the run, and over a run not extended last.
    let mut f = run_file(1 << 16, 27);
    f.append(100, &data[100..200]);
    f.append(1000, &data[1000..1100]);
    f.append(90, &data[..20]);
    expect(&mut f, 2, "an overlap with another run");
    // A run that reaches the bytes of another check.
    let mut f = run_file(1 << 16, 27);
    f.append(100, &data[100..200]);
    f.append(0, &data[..50]);
    f.append(50, &data[50..101]);
    expect(&mut f, 2, "a run grown into another");
    // The barrier is paid once: the runs after it are checked again.
    f.append(2000, &data[2000..2100]);
    f.append(2100, &data[2100..2200]);
    expect(&mut f, 1, "the publication after");
    assert_eq!(
        f.checks(),
        [(f.log(2000), 200, crc32fast::hash(&data[2000..2200]))]
    );
    // A range staged over bytes of the run: a checkpoint would copy it
    // over them.
    let mut f = run_file(1 << 16, 27);
    f.append(0, &data[..100]);
    let target = f.log(40);
    f.w.engine
        .stage(&mut f.store.clone(), target, &[9; 8])
        .unwrap();
    expect(&mut f, 2, "a range staged over the run");
    // A run over bytes a range staged in this generation covers.
    let mut f = run_file(1 << 16, 27);
    let target = f.log(40);
    f.w.engine
        .stage(&mut f.store.clone(), target, &[9; 8])
        .unwrap();
    f.append(0, &data[..100]);
    expect(&mut f, 2, "a run over a staged range");
    // And over bytes a published generation staged, not yet in place.
    f.append(30, &data[..20]);
    expect(&mut f, 2, "a run over a published range");
    // Once a checkpoint has put that range in place, nothing covers them.
    f.w.engine.checkpoint_all(&mut f.store.clone()).unwrap();
    f.append(30, &data[..20]);
    expect(&mut f, 1, "a run over a range in place");
    // A run into a record appended since the last publication: nothing
    // points at it, and it is durable only with the barrier.
    let mut f = run_file(1 << 16, 27);
    let (fresh, _) =
        f.w.engine
            .append_hole_record(&mut f.store.clone(), super::RecordKind::Tile, 4096)
            .unwrap();
    f.w.engine
        .append_run(&mut f.store.clone(), fresh, &data[..100])
        .unwrap();
    f.w.engine
        .append_run(&mut f.store.clone(), fresh + 100, &data[100..200])
        .unwrap();
    expect(&mut f, 2, "a run in an appended record");
    // A record appended beside a run in held space.
    f.append(0, &data[..100]);
    f.w.engine
        .append_hole_record(&mut f.store.clone(), super::RecordKind::Tile, 4096)
        .unwrap();
    f.append(100, &data[100..200]);
    expect(&mut f, 2, "a run beside an appended record");
    // An empty write is no piece at all.
    f.append(0, &data[..100]);
    f.append(100, &[]);
    f.append(5000, &[]);
    f.append(100, &data[100..200]);
    expect(&mut f, 1, "empty writes");
    assert_eq!(f.checks(), [(f.log(0), 200, crc32fast::hash(&data[..200]))]);
}

/// A publication records at most 256 checks, runs and single writes
/// together: one piece more and it pays the barrier instead.
#[test]
fn more_pieces_than_checks_fit_pay_the_barrier() {
    let data = run_bytes(1024);
    for pieces in [256usize, 257] {
        let mut f = run_file(1 << 16, 28);
        let published = f.w.engine.published();
        // Pieces a byte apart, each two writes.
        for piece in 0..pieces {
            let at = piece * 3;
            f.append(at as u64, &data[at..=at]);
            f.append(at as u64 + 1, &data[at + 1..at + 2]);
        }
        f.set_end(1024);
        let barriers = f.publish();
        assert_eq!(barriers, if pieces == 256 { 1 } else { 2 }, "{pieces}");
        assert_eq!(f.checks().len(), if pieces == 256 { 256 } else { 0 });
        f.assert_checks_hold();
        let seen = f.recovered(&f.store, 1024);
        assert_eq!((seen.generation, seen.end), (published + 1, 1024));
    }
}

/// One direct write of exactly the bytes of a run so far replaces the run,
/// as a second write of a range replaces its check: the check is of that
/// write, and bytes after it start a run of their own.
#[test]
fn one_write_of_a_whole_run_replaces_it() {
    let data = run_bytes(600);
    let mut f = run_file(1 << 16, 29);
    f.append(0, &data[..100]);
    f.append(100, &data[100..200]);
    let target = f.log(0);
    assert!(
        f.w.engine
            .write_unreferenced(&mut f.store.clone(), target, &data[300..500])
            .unwrap()
    );
    f.append(200, &data[200..250]);
    f.append(250, &data[250..300]);
    f.set_end(300);
    assert_eq!(f.publish(), 1);
    assert_eq!(
        f.checks(),
        [
            (f.log(0), 200, crc32fast::hash(&data[300..500])),
            (f.log(200), 100, crc32fast::hash(&data[200..300])),
        ]
    );
    f.assert_checks_hold();
}

/// A run, ranges staged through the ring and a keyed-style direct write of
/// a page, interleaved in one publication: one barrier, and a crash that
/// keeps any subset of its writes shows all of them or none.
#[test]
fn a_run_among_staged_ranges_and_a_page_write_commits_whole() {
    let data = run_bytes(3000);
    let mut f = run_file(1 << 16, 30);
    let published = f.w.engine.published();
    let earlier = f.store.writes_since_sync();
    let (side, page) = (f.region + 8, f.page + 16);
    f.append(0, &data[..1000]);
    f.w.engine
        .stage(&mut f.store.clone(), side, &[1; 8])
        .unwrap();
    f.append(1000, &data[1000..1500]);
    assert!(
        f.w.engine
            .write_unreferenced(&mut f.store.clone(), page, &[0xAB; 4080])
            .unwrap()
    );
    f.append(1500, &data[1500..1501]);
    f.w.engine
        .stage(&mut f.store.clone(), side, &[2; 8])
        .unwrap();
    f.append(1501, &data[1501..]);
    f.set_end(3000);
    f.publish_into_a_crash();
    assert_eq!(f.w.engine.stats.checked_publications, 1);
    let pending = f.store.writes_since_sync();
    assert!((7..=12).contains(&pending), "{pending} writes pending");
    let mut adopted = 0usize;
    for mask in 0u32..1 << pending {
        let crashed = f.store.crashed_keeping(&|i| mask >> i & 1 == 1);
        let seen = f.recovered(&crashed, 3000);
        if seen.generation == published + 1 {
            assert_eq!((seen.end, seen.side), (3000, [2; 8]), "subset {mask:b}");
            assert!(seen.log == data, "subset {mask:b}: a torn run");
            assert!(seen.page == [0xAB; 4080], "subset {mask:b}: a torn page");
            adopted += 1;
        } else {
            assert_eq!(seen.generation, published, "subset {mask:b}");
            assert_eq!((seen.end, seen.side), (0, [0; 8]), "subset {mask:b}");
        }
    }
    assert_eq!(adopted, 1 << earlier);
    // Without the crash: one barrier, and two checks, the run's and the
    // page's.
    let mut f = run_file(1 << 16, 30);
    let (side, page) = (f.region + 8, f.page + 16);
    f.append(0, &data[..1500]);
    f.w.engine
        .stage(&mut f.store.clone(), side, &[1; 8])
        .unwrap();
    f.w.engine
        .write_unreferenced(&mut f.store.clone(), page, &[0xAB; 4080])
        .unwrap();
    f.append(1500, &data[1500..]);
    f.set_end(3000);
    assert_eq!(f.publish(), 1);
    assert_eq!(
        f.checks(),
        [
            (f.log(0), 3000, crc32fast::hash(&data)),
            (page, 4080, crc32fast::hash(&[0xAB; 4080])),
        ]
    );
}

/// The answers [`super::wal::run_step`] gives at the edges of what a check
/// names: a run grows to the last length a check holds and no further.
#[test]
fn a_run_grows_to_the_length_a_check_holds_and_no_further() {
    use super::wal::{RunStep, run_step};
    let most = u64::from(u32::MAX);
    assert_eq!(run_step(10, 5, 15, 7), RunStep::Extends(12));
    assert_eq!(run_step(10, 5, 15, most - 5), RunStep::Extends(u32::MAX));
    assert_eq!(run_step(10, 5, 15, most - 4), RunStep::Full);
    assert_eq!(run_step(10, u32::MAX, 10 + most, 1), RunStep::Full);
    assert_eq!(run_step(10, 5, 16, 7), RunStep::Apart);
    assert_eq!(run_step(10, 5, 3, 7), RunStep::Apart);
    assert_eq!(run_step(10, 5, 3, 8), RunStep::Overlaps);
    assert_eq!(run_step(10, 5, 14, 1), RunStep::Overlaps);
    assert_eq!(run_step(10, 5, 10, 5), RunStep::Overlaps);
    assert_eq!(run_step(u64::MAX - 4, 5, 0, 1), RunStep::Overlaps);
    assert_eq!(run_step(10, 5, 15, u64::MAX), RunStep::Overlaps);
}

/// Where the bytes a [`Vast`] store does not keep begin.
const VAST_AT: u64 = 1 << 40;

/// A store with eight more GiB from [`VAST_AT`] than it keeps: writes there
/// are dropped and reads return zeros, so a run longer than a check names
/// can be written without the memory for it.
struct Vast(MemStore);

impl TileSource for Vast {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> crate::Result<()> {
        if offset >= VAST_AT {
            buf.fill(0);
            return Ok(());
        }
        self.0.read_at(offset, buf)
    }
    fn len(&self) -> crate::Result<u64> {
        Ok(VAST_AT + (8 << 30))
    }
}

impl super::store::TileStore for Vast {
    fn write_at(&mut self, offset: u64, bytes: &[u8]) -> crate::Result<()> {
        if offset >= VAST_AT {
            return Ok(());
        }
        self.0.write_at(offset, bytes)
    }
    fn append_zeroed(
        &mut self,
        kind: super::RecordKind,
        prefix: &[u8],
        len: u64,
    ) -> crate::Result<u64> {
        self.0.append_zeroed(kind, prefix, len)
    }
    fn append_hole(&mut self, kind: super::RecordKind, len: u64) -> crate::Result<(u64, u64)> {
        self.0.append_hole(kind, len)
    }
    fn record_limit(&self) -> u64 {
        self.0.record_limit()
    }
    fn sync(&mut self) -> crate::Result<()> {
        self.0.sync()
    }
}

/// A check names at most 4 GiB less one byte. A run that would pass it is
/// not cut short and not refused: every byte is written, and the
/// publication pays the barrier before its commit frame. The read-back
/// bound, which a writer reaches long before, is lifted here.
#[test]
fn a_run_longer_than_a_check_names_pays_the_barrier() {
    let piece = &super::ring_store::ZEROS[..];
    let pieces = (1u64 << 32) / piece.len() as u64;
    for (extra, barriers) in [(piece.len() - 1, 1u64), (piece.len(), 2)] {
        let store = MemStore::new();
        let mut vast = Vast(store.clone());
        let mut w =
            TileWriter::create(&mut vast, wide_geometry(), super::wal::MIN_RING, [31; 16]).unwrap();
        let (end_at, _) = w
            .engine
            .append_hole_record(&mut vast, super::RecordKind::Tile, 64)
            .unwrap();
        w.engine.write_fresh(&mut vast, end_at, &[0; 8]).unwrap();
        w.engine.publish(&mut vast).unwrap();
        w.engine.set_run_read_back_limit(u64::MAX);
        let before = w.engine.stats;
        for index in 0..pieces - 1 {
            w.engine
                .append_run(&mut vast, VAST_AT + index * piece.len() as u64, piece)
                .unwrap();
        }
        let last = VAST_AT + (pieces - 1) * piece.len() as u64;
        w.engine
            .append_run(&mut vast, last, &piece[..extra])
            .unwrap();
        let end = last + extra as u64 - VAST_AT;
        w.engine
            .stage(&mut vast, end_at, &end.to_le_bytes())
            .unwrap();
        w.engine.publish(&mut vast).unwrap();
        assert_eq!(w.engine.stats.barriers - before.barriers, barriers, "{end}");
        assert_eq!(
            w.engine.stats.checked_publications - before.checked_publications,
            u64::from(barriers == 1)
        );
        let mut shown = [0u8; 8];
        w.engine.read(&vast, end_at, &mut shown).unwrap();
        assert_eq!(u64::from_le_bytes(shown), end);
    }
}

/// A recovery reads every checked byte of an unconfirmed publication back,
/// so a publication puts at most [`super::ring_store::RUN_READ_BACK_LIMIT`]
/// bytes under running checks: with one byte more, in one run or over
/// several, it pays the barrier before its commit frame instead. Nothing is
/// refused, every byte is written, and the publication after is checked
/// again.
#[test]
fn runs_past_the_read_back_bound_pay_the_barrier() {
    let limit = super::ring_store::RUN_READ_BACK_LIMIT;
    assert_eq!(limit, 32 << 20);
    let piece = run_bytes(1 << 20);
    // One run of the bound exactly, and of a byte more: the real bound.
    for (extra, barriers) in [(0usize, 1u64), (1, 2)] {
        let mut f = run_file(limit + (2 << 20), 32);
        let published = f.w.engine.published();
        let mut at = 0u64;
        for _ in 0..limit / piece.len() as u64 {
            f.append(at, &piece);
            at += piece.len() as u64;
        }
        f.append(at, &piece[..extra]);
        at += extra as u64;
        f.set_end(at);
        assert_eq!(f.publish(), barriers, "{extra} past the bound");
        assert_eq!(
            f.checks().len(),
            usize::from(barriers == 1),
            "{extra} past the bound"
        );
        assert_eq!(
            f.w.engine.stats.checked_publications,
            u64::from(barriers == 1)
        );
        let seen = f.recovered(&f.store, 16);
        assert_eq!((seen.generation, seen.end), (published + 1, at));
        // The bound is per publication.
        f.append(at, &piece[..100]);
        f.set_end(at + 100);
        assert_eq!(f.publish(), 1, "the publication after");
        assert_eq!(
            f.checks(),
            [(f.log(at), 100, crc32fast::hash(&piece[..100]))]
        );
    }
    // The bound counts the bytes of every run of the publication, and not
    // the single direct writes beside them.
    for (last, barriers) in [(400usize, 1u64), (401, 2)] {
        let mut f = run_file(1 << 16, 33);
        f.w.engine.set_run_read_back_limit(1000);
        let page = f.page + 16;
        f.append(0, &piece[..300]);
        f.append(2000, &piece[..300]);
        assert!(
            f.w.engine
                .write_unreferenced(&mut f.store.clone(), page, &[7; 4080])
                .unwrap()
        );
        f.append(300, &piece[..last]);
        f.set_end(2300);
        assert_eq!(f.publish(), barriers, "a last piece of {last}");
        assert_eq!(f.checks().len(), if barriers == 1 { 3 } else { 0 });
        f.assert_checks_hold();
    }
}

// ---- a publication a recovery rejected stays rejected ----

impl RunFile {
    /// The ring engine of the writer that opens `crashed`.
    fn reopened(&self, crashed: &MemStore) -> super::ring_store::RingStore {
        super::ring_store::RingStore::open(&mut crashed.clone(), self.ring(), 0).unwrap()
    }
}

/// A publication that wrote a page in place (as keyed storage does) and
/// crashed before its barrier, the page's bytes lost and its frames kept:
/// the writer that opens the file rejects it. That writer then writes the
/// same page again and stops before publishing. The next recovery must not
/// find the first publication's frames and adopt them: no writer published
/// what they hold.
#[test]
fn a_rejected_publication_of_a_page_is_not_adopted_when_the_page_is_written_again() {
    let mut f = run_file(1 << 16, 40);
    let published = f.w.engine.published();
    let page = f.page + 16;
    let lost = f.store.writes_since_sync();
    assert!(
        f.w.engine
            .write_unreferenced(&mut f.store.clone(), page, &[0xAB; 4080])
            .unwrap()
    );
    // What points at the page, staged through the ring.
    f.set_end(77);
    f.publish_into_a_crash();
    assert_eq!(f.w.engine.stats.checked_publications, 1);
    let crashed = f.store.crashed_keeping(&|i| i != lost);
    let mut next = f.reopened(&crashed);
    assert_eq!(next.published(), published, "the page did not arrive");
    assert!(
        next.write_unreferenced(&mut crashed.clone(), page, &[0xAB; 4080])
            .unwrap()
    );
    let again = crashed.crashed_keeping(&|_| true);
    let seen = f.recovered(&again, 0);
    assert_eq!(
        (seen.generation, seen.end),
        (published, 0),
        "a publication no writer made was adopted"
    );
    // The writer after publishes its own.
    let mut last = f.reopened(&again);
    last.write_unreferenced(&mut again.clone(), page, &[0xCD; 4080])
        .unwrap();
    last.stage(&mut again.clone(), f.region, &78u64.to_le_bytes())
        .unwrap();
    last.publish(&mut again.clone()).unwrap();
    let seen = f.recovered(&again, 0);
    assert_eq!((seen.generation, seen.end), (published + 1, 78));
    assert!(seen.page == [0xCD; 4080]);
}

/// The same with a range the rejected publication staged through the ring
/// beside a run and a page: once the run's bytes are written again, that
/// range must not appear either.
#[test]
fn a_rejected_publication_does_not_show_the_ranges_it_staged_when_its_run_is_written_again() {
    let data = run_bytes(3000);
    let mut f = run_file(1 << 16, 41);
    let published = f.w.engine.published();
    let (side, page) = (f.region + 8, f.page + 16);
    f.append(0, &data[..1000]);
    let lost = f.store.writes_since_sync();
    f.append(1000, &data[1000..]);
    f.w.engine
        .stage(&mut f.store.clone(), side, &[2; 8])
        .unwrap();
    assert!(
        f.w.engine
            .write_unreferenced(&mut f.store.clone(), page, &[0xAB; 4080])
            .unwrap()
    );
    f.set_end(3000);
    f.publish_into_a_crash();
    assert_eq!(f.w.engine.stats.checked_publications, 1);
    let crashed = f.store.crashed_keeping(&|i| i != lost);
    let mut next = f.reopened(&crashed);
    assert_eq!(next.published(), published, "a piece did not arrive");
    // The same records again, at the same end.
    next.append_run(&mut crashed.clone(), f.log(0), &data)
        .unwrap();
    let again = crashed.crashed_keeping(&|_| true);
    let seen = f.recovered(&again, 3000);
    assert_eq!(seen.generation, published, "the rejected publication");
    assert_eq!((seen.end, seen.side), (0, [0; 8]), "its staged ranges");
}

/// Where a [`RunFile`] publication of [`rejected_publication`] stages its
/// ranges through the ring: past the log bytes its run takes.
const STAGED_AT: u64 = 8192;

/// Stages six ranges of 3000 bytes of `value` through the ring: more than
/// one frame of the smallest ring holds.
fn stage_wide(f: &mut RunFile, value: u8) {
    for place in 0..6u64 {
        let target = f.region + STAGED_AT + place * 4096;
        f.w.engine
            .stage(&mut f.store.clone(), target, &[value; 3000])
            .unwrap();
    }
}

/// A publication of a run of `data`, ranges staged beside it and the
/// region's end, crashed at its barrier with every write kept but one piece
/// of the run: its frames are whole and its checks do not hold. Returns the
/// file the crash left, or `None` when no crash leaves that: the
/// publication records no checks (the ring took a segment for it, so it
/// pays the barrier before its commit frame), or the piece was durable
/// before the crash (a checkpoint that made ring room for the publication
/// paid a barrier after it).
fn rejected_publication(f: &mut RunFile, data: &[u8]) -> Option<MemStore> {
    f.append(0, &data[..1000]);
    f.append(1000, &data[1000..]);
    stage_wide(f, 0xEE);
    f.set_end(data.len() as u64);
    let checked = f.w.engine.stats.checked_publications;
    f.publish_into_a_crash();
    if f.w.engine.stats.checked_publications == checked {
        return None;
    }
    let piece = f.log(1000);
    let lost = f
        .store
        .0
        .borrow()
        .since_sync
        .iter()
        .position(|(at, _)| *at == piece)?;
    Some(f.store.crashed_keeping(&|i| i != lost))
}

/// What a read-only handle shows of `store`: its generation and the first
/// range [`stage_wide`] stages. It reads through a source it cannot write.
fn reader_sees(f: &RunFile, store: &MemStore) -> (u64, u8) {
    let pending = store.writes_since_sync();
    let mut reader = super::view::RingReader::open(store, f.ring()).unwrap();
    let mut byte = [0u8; 1];
    reader.read(store, f.region + STAGED_AT, &mut byte).unwrap();
    assert_eq!(store.writes_since_sync(), pending);
    (reader.snapshot(), byte[0])
}

/// A writer pays two barriers when it opens: one for the header that names
/// what the ring keeps, which an earlier process may have left in the page
/// cache alone, and one for the free space it clears behind it (issue #121):
/// after a clean close and after a crash whose publication it adopts alike.
/// An open that rejects a publication pays one more for it. Clearing twice
/// pays nothing the second time.
#[test]
fn an_open_pays_two_barriers_and_one_more_when_it_rejects_a_publication() {
    let data = run_bytes(3000);
    let opened = |f: &RunFile, store: &MemStore| {
        let before = store.0.borrow().syncs;
        // As a file's writer open does, once it has checked the rest.
        let mut engine = f.reopened(store);
        engine.clear_free_space(&mut store.clone()).unwrap();
        assert_eq!(engine.stats.barriers, store.0.borrow().syncs - before);
        (engine.published(), engine.stats.barriers)
    };
    // A clean file: every publication passed its barrier.
    let mut f = run_file(1 << 16, 42);
    f.append(0, &data);
    stage_wide(&mut f, 1);
    f.set_end(3000);
    assert_eq!(f.publish(), 1);
    let published = f.w.engine.published();
    let clean = f.store.crashed_keeping(&|_| true);
    assert_eq!(opened(&f, &clean), (published, 2), "a clean open");
    let durable = f.store.crashed_keeping(&|_| false);
    assert_eq!(opened(&f, &durable), (published, 2), "the header lost");
    // A crash at the barrier that kept every write: adopted.
    let mut f = run_file(1 << 16, 42);
    let published = f.w.engine.published();
    f.append(0, &data);
    stage_wide(&mut f, 1);
    f.set_end(3000);
    f.publish_into_a_crash();
    let whole = f.store.crashed_keeping(&|_| true);
    assert_eq!(opened(&f, &whole), (published + 1, 2), "adopted");
    assert_eq!(opened(&f, &whole), (published + 1, 2), "opened again");
    // A crash that kept nothing of it, and one that tore its commit frame:
    // nothing to reject.
    let none = f.store.crashed_keeping(&|_| false);
    assert_eq!(opened(&f, &none), (published, 2), "nothing arrived");
    let last = f.store.writes_since_sync() - 1;
    let torn = f.store.crashed(last, 7);
    assert_eq!(opened(&f, &torn), (published, 2), "a torn commit frame");
    // A crash that lost a piece of the run: rejected, one more barrier, once.
    let mut f = run_file(1 << 16, 42);
    let published = f.w.engine.published();
    let crashed = rejected_publication(&mut f, &data).unwrap();
    assert_eq!(opened(&f, &crashed), (published, 3), "rejected");
    assert_eq!(crashed.writes_since_sync(), 0, "and durably so");
    let mut engine = f.reopened(&crashed);
    engine.clear_free_space(&mut crashed.clone()).unwrap();
    assert_eq!(
        (engine.published(), engine.stats.barriers),
        (published, 2),
        "the open after finds nothing to reject"
    );
    engine.clear_free_space(&mut crashed.clone()).unwrap();
    assert_eq!(engine.stats.barriers, 2, "cleared once");
    assert_eq!(crashed.0.borrow().syncs, 5);
}

/// The open that rejects a publication crashes at its barrier, and the
/// crash keeps any subset of what it wrote. If any of the frames it retired
/// stays retired, the publication is never adopted, whatever reaches the
/// file afterwards; if none does, the file is as that open found it, and
/// the next writer's open rejects the publication again before it writes
/// anything. Either way a writer that then writes the run's bytes again
/// and stops does not bring the publication back, and a reader never shows
/// it.
#[test]
fn a_crash_while_a_rejection_is_made_durable_leaves_it_rejected() {
    // Tests a defence behind clearing the free space at open.
    let _guard = crate::matrix_tiles::ring_store::opens_without_clearing();
    let data = run_bytes(3000);
    let mut f = run_file(1 << 16, 43);
    let published = f.w.engine.published();
    let crashed = rejected_publication(&mut f, &data).unwrap();
    assert_eq!(reader_sees(&f, &crashed), (published, 0));
    crashed.fail_sync_in(1);
    assert!(super::ring_store::RingStore::open(&mut crashed.clone(), f.ring(), 0).is_err());
    let pending = crashed.writes_since_sync();
    // The writes that retire a frame are four bytes; the header is not.
    let retires: Vec<bool> = crashed
        .0
        .borrow()
        .since_sync
        .iter()
        .map(|(_, bytes)| bytes.len() == 4)
        .collect();
    let frames = retires.iter().filter(|&&retire| retire).count();
    assert!(
        frames >= 3,
        "{frames} frames: several of entries, checks, commit"
    );
    assert!(pending <= frames + 1, "{pending} writes pending");
    let check = |cut: MemStore, retired: bool, what: &str| {
        assert_eq!(reader_sees(&f, &cut), (published, 0), "{what}");
        // Not something a writer can do: the run's bytes reach the file
        // with no writer having opened it.
        let poked = cut.crashed_keeping(&|_| true);
        let at = f.log(0) as usize;
        poked.0.borrow_mut().bytes[at..at + data.len()].copy_from_slice(&data);
        let adopted = f.reopened(&poked).published() == published + 1;
        assert_eq!(adopted, !retired, "{what}: one retired frame is enough");
        // What a writer does: it opens, then writes in place.
        let mut next = f.reopened(&cut);
        assert_eq!(next.published(), published, "{what}");
        assert_eq!(next.stats.barriers, u64::from(!retired), "{what}");
        next.append_run(&mut cut.clone(), f.log(0), &data).unwrap();
        let again = cut.crashed_keeping(&|_| true);
        assert_eq!(reader_sees(&f, &again), (published, 0), "{what}");
        let seen = f.recovered(&again, 0);
        assert_eq!((seen.generation, seen.end), (published, 0), "{what}");
        assert_eq!(reader_sees(&f, &again), (published, 0), "{what}");
    };
    for mask in 0u32..1 << pending {
        let cut = crashed.crashed_keeping(&|i| mask >> i & 1 == 1);
        let retired = (0..pending).any(|i| mask >> i & 1 == 1 && retires[i]);
        check(cut, retired, &format!("subset {mask:b}"));
    }
    // A write cut short: any byte of a frame's check written over retires it.
    for keep in 0..pending {
        for torn in 0..=4usize {
            let cut = crashed.crashed(keep, torn);
            let retired = retires[..keep].contains(&true) || (retires[keep] && torn > 0);
            check(cut, retired, &format!("{keep} writes and {torn} bytes"));
        }
    }
}

/// A rejected publication stays rejected when the writer after it writes
/// the same publication again, frames of the same shape at the same places,
/// and crashes with each of its frame writes cut short: a crash that keeps
/// only the first 32 bytes of each (its header) leaves the rejected
/// publication's bytes after every header, and a retirement that wrote
/// over the magic alone would have them adopted again. Its other writes
/// (the run's bytes, the ring header) are kept whole or lost, and the cut
/// falls after the header, in the middle of the frame, or four bytes
/// before its end. By every frame rule.
#[test]
fn a_rejected_publication_is_not_revived_by_frames_cut_short_over_it() {
    // Tests a defence behind clearing the free space at open.
    let _guard = crate::matrix_tiles::ring_store::opens_without_clearing();
    use super::wal::{FRAME_HEADER, FRAME_MAGIC, FrameRule};
    let data = run_bytes(3000);
    let writer_sees = |f: &RunFile, store: &MemStore| {
        let engine = f.reopened(store);
        let mut byte = [0u8; 1];
        engine.read(store, f.region + STAGED_AT, &mut byte).unwrap();
        (engine.published(), byte[0])
    };
    let mut tried = 0usize;
    for rule in [FrameRule::Digested, FrameRule::Chained, FrameRule::Separate] {
        let mut f = run_file(1 << 16, 45);
        if rule != FrameRule::Digested {
            f.w.engine
                .set_frame_rule(&mut f.store.clone(), rule)
                .unwrap();
        }
        // Both writers open the file as it is: the headers of their frames
        // say the same.
        let opened = f.store.crashed_keeping(&|_| true);
        f.store = opened;
        f.w.engine = f.reopened(&f.store);
        let published = f.w.engine.published();
        let crashed = rejected_publication(&mut f, &data).unwrap();
        // The rejected frames, as they were written.
        let rejected: Vec<(u64, Vec<u8>)> = f
            .store
            .0
            .borrow()
            .since_sync
            .iter()
            .filter(|(_, bytes)| bytes.starts_with(FRAME_MAGIC))
            .cloned()
            .collect();
        assert!(rejected.len() >= 3, "{rule:?}: {} frames", rejected.len());
        // The writer after it rejects it, then writes the same again.
        f.store = crashed;
        f.w.engine = f.reopened(&f.store);
        assert_eq!(f.w.engine.published(), published, "{rule:?}");
        assert_eq!(f.w.engine.stats.barriers, 1, "{rule:?}: rejected");
        f.append(0, &data[..1000]);
        f.append(1000, &data[1000..]);
        stage_wide(&mut f, 0xEE);
        f.set_end(data.len() as u64);
        f.publish_into_a_crash();
        let writes: Vec<(u64, Vec<u8>)> = f.store.0.borrow().since_sync.clone();
        let again: Vec<&(u64, Vec<u8>)> = writes
            .iter()
            .filter(|(_, bytes)| bytes.starts_with(FRAME_MAGIC))
            .collect();
        assert_eq!(
            again
                .iter()
                .map(|(at, bytes)| (*at, bytes.len(), &bytes[..FRAME_HEADER as usize]))
                .collect::<Vec<_>>(),
            rejected
                .iter()
                .map(|(at, bytes)| (*at, bytes.len(), &bytes[..FRAME_HEADER as usize]))
                .collect::<Vec<_>>(),
            "{rule:?}: the same frames at the same places, the same headers"
        );
        // Kept whole, all of it is the new writer's publication.
        let whole = f.store.crashed_keeping(&|_| true);
        assert_eq!(writer_sees(&f, &whole), (published + 1, 0xEE), "{rule:?}");
        for others in [false, true] {
            for cut in [FRAME_HEADER as usize, 1000, usize::MAX] {
                let kept = f.store.crashed_cutting(&|index, len| {
                    if writes[index].1.starts_with(FRAME_MAGIC) {
                        0..if cut == usize::MAX {
                            len - 4
                        } else {
                            cut.min(len)
                        }
                    } else if others {
                        0..len
                    } else {
                        0..0
                    }
                });
                tried += 1;
                assert_eq!(
                    writer_sees(&f, &kept),
                    (published, 0),
                    "{rule:?}: frames cut to {cut} bytes (other writes kept: {others}) \
                     brought the rejected publication back"
                );
                assert_eq!(reader_sees(&f, &kept), (published, 0), "{rule:?}");
            }
        }
    }
    assert_eq!(tried, 18);
}

/// A rejected publication is retired wherever its frames lie: at the start
/// of the ring, across its end, after checkpoints have moved the tail, and
/// in the later segments of a ring that grew. After a number of
/// publications that moves the ring along, a publication of several frames
/// is rejected; a writer writes its bytes again and stops; the next
/// recovery does not adopt it, and the writer after publishes its own.
#[test]
#[cfg_attr(miri, ignore = "thousands of ring writes; run natively")]
fn a_rejected_publication_is_retired_wherever_its_frames_lie() {
    // Tests a defence behind clearing the free space at open.
    let _guard = crate::matrix_tiles::ring_store::opens_without_clearing();
    let data = run_bytes(3000);
    for segments in [1usize, 4] {
        let mut wrapped = 0usize;
        let mut grown = 0u64;
        let mut rejected = 0usize;
        // Rejected publications whose frames go on from the ring's end to
        // an earlier offset, and ones with frames in a later segment.
        let (mut across, mut later) = (0usize, 0usize);
        for before in 0..36usize {
            let mut f = run_file(1 << 16, 44);
            f.w.engine.set_max_segments(segments);
            let ring = f.w.engine.ring;
            let mut head = ring.read_header(&f.store).unwrap().head;
            for round in 0..before {
                stage_wide(&mut f, round as u8 + 1);
                f.set_end(0);
                f.publish();
                // Pending still; the writer's own copy says where it ends.
                let now = f.w.engine.ring.read_header(&f.store).unwrap().head;
                wrapped += usize::from(now < head);
                head = now;
            }
            grown += f.w.engine.stats.segments;
            let shown = before as u8;
            let published = f.w.engine.published();
            let Some(crashed) = rejected_publication(&mut f, &data) else {
                continue;
            };
            rejected += 1;
            // Where the rejected frames were written, in the order written.
            let ring = f.w.engine.ring;
            let segment = |at: u64| {
                (0..ring.count as u64).find(|&index| {
                    let start = ring.at(index * ring.seg_area());
                    (start..start + ring.seg_area()).contains(&at)
                })
            };
            let frames: Vec<(u64, u64)> = f
                .store
                .0
                .borrow()
                .since_sync
                .iter()
                .filter_map(|(at, _)| segment(*at).map(|index| (index, *at)))
                .collect();
            across += usize::from(frames.windows(2).any(|pair| pair[1] < pair[0]));
            later += usize::from(frames.iter().any(|(index, _)| *index > 0));
            let mut next = f.reopened(&crashed);
            assert_eq!(next.published(), published, "after {before}");
            assert_eq!(next.stats.barriers, 1, "after {before}");
            next.append_run(&mut crashed.clone(), f.log(0), &data)
                .unwrap();
            let again = crashed.crashed_keeping(&|_| true);
            assert_eq!(reader_sees(&f, &again), (published, shown));
            let mut last = f.reopened(&again);
            assert_eq!(last.published(), published, "after {before}");
            assert_eq!(last.stats.barriers, 0, "after {before}");
            let mut byte = [0u8; 1];
            last.read(&again, f.region + STAGED_AT, &mut byte).unwrap();
            assert_eq!(byte[0], shown, "after {before}: a staged range");
            // Its own publication, over the retired frames.
            for place in 0..6u64 {
                last.stage(
                    &mut again.clone(),
                    f.region + STAGED_AT + place * 4096,
                    &[0x77; 3000],
                )
                .unwrap();
            }
            last.stage(&mut again.clone(), f.region, &9u64.to_le_bytes())
                .unwrap();
            last.publish(&mut again.clone()).unwrap();
            let seen = f.recovered(&again, 0);
            assert_eq!((seen.generation, seen.end), (published + 1, 9));
            assert_eq!(reader_sees(&f, &again), (published + 1, 0x77));
        }
        assert!(rejected >= 12, "{rejected} publications rejected");
        if segments == 1 {
            assert!(wrapped >= 2, "the ring wrapped {wrapped} times");
            assert!(across >= 1, "no rejected publication crossed the end");
        } else {
            assert!(grown > 0, "the ring never grew");
            assert!(later >= 1, "no rejected frame in a later segment");
        }
    }
}

/// The file offset of a wide cell's slot.
fn wide_slot(w: &mut TileWriter, store: &MemStore, key: MatrixKey) -> u64 {
    let (coord, index) = WIDE_CELLS.locate(key);
    let tile = w
        .tile(&mut store.clone(), 0, coord, false)
        .unwrap()
        .unwrap();
    tile + WIDE_CELLS.slot_at(index)
}

/// A wide cell's bytes as the file holds them in place.
fn wide_in_place(store: &MemStore, at: u64) -> Vec<u8> {
    let mut bytes = vec![0u8; 1028];
    store.read_at(at, &mut bytes).unwrap();
    bytes
}

/// A reader that has not followed reads the newest publication through
/// `read_newest` when that publication streamed into an index: every cell is
/// the newest value, whole, and the reader's own snapshot stays what it was.
#[test]
fn a_reader_behind_an_indexed_publication_reads_the_newest_value_whole() {
    let store = MemStore::new();
    let mut w = TileWriter::create(
        &mut store.clone(),
        wide_geometry(),
        super::wal::MIN_RING,
        [7; 16],
    )
    .unwrap();
    let meta = w.meta;
    wide_put_all(&mut w, &store, 1);
    w.engine.publish(&mut store.clone()).unwrap();
    let mut behind = TileReader::open(&store, wide_geometry(), meta).unwrap();
    let snapshot = behind.reader.snapshot();

    wide_put_all(&mut w, &store, 2);
    let indexed = w.engine.stats.indexed;
    assert!(indexed > 0, "the publication did not use an index");
    let published = w.engine.publish(&mut store.clone()).unwrap();
    assert!(
        w.engine.checkpointed() < published,
        "the indexed publication is already in place"
    );
    let mut followed = TileReader::open(&store, wide_geometry(), meta).unwrap();

    // Cells from the first to the last: those the publication staged in
    // the ring before it spilled, and those in its index.
    let keys: Vec<MatrixKey> = wide_keys().collect();
    for &key in keys.iter().step_by(17).chain(keys.last()) {
        let at = wide_slot(&mut w, &store, key);
        let mut newest = vec![0u8; 1028];
        behind.reader.read_newest(&store, at, &mut newest).unwrap();
        assert_eq!(newest, wide_cell(2), "{key:?}");
        let mut same = vec![0u8; 1028];
        followed.reader.read(&store, at, &mut same).unwrap();
        assert_eq!(newest, same, "{key:?}");
    }
    // One read across the end of a cell and the start of the next.
    let first = wide_slot(&mut w, &store, MatrixKey::new(63, 62));
    let second = wide_slot(&mut w, &store, MatrixKey::new(63, 63));
    assert_eq!(second, first + 1028);
    let mut across = vec![0u8; 1028];
    behind
        .reader
        .read_newest(&store, first + 514, &mut across)
        .unwrap();
    let mut expected = wide_cell(2)[514..].to_vec();
    expected.extend_from_slice(&wide_cell(2)[..514]);
    assert_eq!(across, expected);

    // Nothing was adopted: the snapshot still shows its own generation.
    assert_eq!(behind.reader.snapshot(), snapshot);
    for &key in keys.iter().step_by(41) {
        assert_eq!(wide_seen(&mut behind, &store, key).unwrap(), Some(1));
    }

    // A small publication after the indexed one lies over it.
    wide_put(&mut w, &store, &[MatrixKey::new(9, 9)], 3);
    w.engine.publish(&mut store.clone()).unwrap();
    assert_eq!(w.engine.stats.indexed, indexed);
    for (key, value) in [
        (MatrixKey::new(9, 9), 3),
        (MatrixKey::new(9, 10), 2),
        (MatrixKey::new(63, 63), 2),
        (MatrixKey::new(0, 0), 2),
    ] {
        let at = wide_slot(&mut w, &store, key);
        let mut newest = vec![0u8; 1028];
        behind.reader.read_newest(&store, at, &mut newest).unwrap();
        assert_eq!(newest, wide_cell(value), "{key:?}");
    }
    assert_eq!(behind.reader.snapshot(), snapshot);
}

/// A reader whose snapshot the writer has already put in place and passed
/// reads the newest publication over the bytes in place: an indexed
/// publication after the checkpoint shows whole.
#[test]
fn a_reader_older_than_the_checkpoint_reads_an_indexed_newest_value_whole() {
    let store = MemStore::new();
    let mut w = TileWriter::create(
        &mut store.clone(),
        wide_geometry(),
        super::wal::MIN_RING,
        [7; 16],
    )
    .unwrap();
    let meta = w.meta;
    wide_put_all(&mut w, &store, 1);
    w.engine.publish(&mut store.clone()).unwrap();
    let mut behind = TileReader::open(&store, wide_geometry(), meta).unwrap();

    wide_put(&mut w, &store, &[MatrixKey::new(1, 1)], 2);
    w.engine.publish(&mut store.clone()).unwrap();
    w.engine.checkpoint_all(&mut store.clone()).unwrap();
    assert!(
        w.engine.mark() > behind.reader.snapshot(),
        "the reader's snapshot is still kept"
    );
    wide_put_all(&mut w, &store, 3);
    assert!(w.engine.stats.indexed > 0);
    let published = w.engine.publish(&mut store.clone()).unwrap();
    assert!(w.engine.checkpointed() < published);

    for key in wide_keys().step_by(7) {
        let at = wide_slot(&mut w, &store, key);
        let mut newest = vec![0u8; 1028];
        behind.reader.read_newest(&store, at, &mut newest).unwrap();
        assert_eq!(newest, wide_cell(3), "{key:?}");
    }
    // Its own snapshot is gone, and says so.
    assert!(matches!(
        wide_seen(&mut behind, &store, MatrixKey::new(1, 1)),
        Err(Error::SnapshotExpired { .. })
    ));
}

/// A direct write is refused while an index holds a range over its target,
/// both while the index is being built and once it is published and not yet
/// in place. The value then staged instead survives the checkpoint that
/// copies the index.
#[test]
fn a_direct_write_over_an_indexed_range_is_refused_and_a_checkpoint_keeps_the_later_value() {
    let store = MemStore::new();
    let mut w = TileWriter::create(
        &mut store.clone(),
        wide_geometry(),
        super::wal::MIN_RING,
        [7; 16],
    )
    .unwrap();
    wide_put_all(&mut w, &store, 1);
    w.engine.publish(&mut store.clone()).unwrap();
    w.engine.checkpoint_all(&mut store.clone()).unwrap();

    // The last cells of a large publication are in its index, not the ring.
    let key = MatrixKey::new(63, 63);
    let at = wide_slot(&mut w, &store, key);
    let neighbour = wide_slot(&mut w, &store, MatrixKey::new(63, 62));
    wide_put_all(&mut w, &store, 2);
    assert!(w.engine.stats.indexed > 0);
    let before = wide_in_place(&store, at);
    assert_eq!(before, wide_cell(1));
    for (target, len) in [(at, 1028), (at + 1000, 8), (at - 4, 8), (at + 1024, 4)] {
        assert!(
            !w.engine
                .write_unreferenced(&mut store.clone(), target, &vec![9; len])
                .unwrap(),
            "a direct write at {target}+{len} went under the open index"
        );
    }
    assert_eq!(wide_in_place(&store, at), before);

    let published = w.engine.publish(&mut store.clone()).unwrap();
    assert!(w.engine.checkpointed() < published);
    assert!(
        !w.engine
            .write_unreferenced(&mut store.clone(), at, &wide_cell(9))
            .unwrap(),
        "a direct write went under a published index"
    );
    assert_eq!(wide_in_place(&store, at), before);

    // What the caller does on a refusal: stage it.
    w.engine
        .stage(&mut store.clone(), at, &wide_cell(9))
        .unwrap();
    w.engine.publish(&mut store.clone()).unwrap();
    w.engine.checkpoint_all(&mut store.clone()).unwrap();
    assert_eq!(wide_in_place(&store, at), wide_cell(9));
    assert_eq!(wide_in_place(&store, neighbour), wide_cell(2));

    // With everything in place nothing covers the cell any more.
    assert!(
        w.engine
            .write_unreferenced(&mut store.clone(), at, &wide_cell(4))
            .unwrap()
    );
    w.engine.publish(&mut store.clone()).unwrap();
    w.engine.checkpoint_all(&mut store.clone()).unwrap();
    assert_eq!(wide_in_place(&store, at), wide_cell(4));
}

/// A run written over a range a published index still holds cannot be a
/// check (the checkpoint copies the index over it): the publication pays
/// the barrier.
#[test]
fn a_run_over_an_indexed_range_pays_the_barrier() {
    let store = MemStore::new();
    let mut w = TileWriter::create(
        &mut store.clone(),
        wide_geometry(),
        super::wal::MIN_RING,
        [7; 16],
    )
    .unwrap();
    wide_put_all(&mut w, &store, 1);
    w.engine.publish(&mut store.clone()).unwrap();
    wide_put_all(&mut w, &store, 2);
    let published = w.engine.publish(&mut store.clone()).unwrap();
    assert!(w.engine.checkpointed() < published);
    let at = wide_slot(&mut w, &store, MatrixKey::new(63, 63));

    let checked = w.engine.stats.checked_publications;
    let barriers = w.engine.stats.barriers;
    w.engine
        .append_run(&mut store.clone(), at, &[5; 64])
        .unwrap();
    w.engine.stage(&mut store.clone(), 4096, &[1; 8]).unwrap();
    w.engine.publish(&mut store.clone()).unwrap();
    assert_eq!(
        w.engine.stats.checked_publications, checked,
        "a run under an index was recorded as a check"
    );
    assert_eq!(w.engine.stats.barriers, barriers + 2);

    // The same run with everything in place is a check and one barrier.
    w.engine.checkpoint_all(&mut store.clone()).unwrap();
    let barriers = w.engine.stats.barriers;
    w.engine
        .append_run(&mut store.clone(), at, &[6; 64])
        .unwrap();
    w.engine.stage(&mut store.clone(), 4096, &[2; 8]).unwrap();
    w.engine.publish(&mut store.clone()).unwrap();
    assert_eq!(w.engine.stats.checked_publications, checked + 1);
    assert_eq!(w.engine.stats.barriers, barriers + 1);
}

/// The overflow regions of `store`, oldest first: `(payload offset, length)`.
fn overflow_regions(store: &MemStore) -> Vec<(u64, u64)> {
    store
        .0
        .borrow()
        .appends
        .iter()
        .filter(|(kind, ..)| *kind == super::RecordKind::Overflow)
        .map(|(_, at, len)| (*at, *len))
        .collect()
}

/// A writer that opens a file whose older overflow region has a header
/// that does not check out leaves that region alone: it is never taken
/// again for a later publication. With the header whole it is.
#[test]
fn an_overflow_region_behind_a_damaged_header_is_never_reused() {
    // Two regions: the second publication cannot take the first one's
    // while a generation that used it is not reclaimed.
    let built = || {
        let store = MemStore::new();
        let mut w = TileWriter::create(
            &mut store.clone(),
            wide_geometry(),
            super::wal::MIN_RING,
            [7; 16],
        )
        .unwrap();
        let meta = w.meta;
        wide_put_all(&mut w, &store, 1);
        w.engine.publish(&mut store.clone()).unwrap();
        let mut value = 1;
        while overflow_regions(&store).len() < 2 {
            value += 1;
            assert!(value < 8, "the publications keep to one region");
            wide_put_all(&mut w, &store, value);
            w.engine.publish(&mut store.clone()).unwrap();
        }
        w.engine.checkpoint_all(&mut store.clone()).unwrap();
        let regions = overflow_regions(&store);
        (store.crashed_keeping(&|_| true), meta, value, regions)
    };
    for damaged in [true, false] {
        let (store, meta, value, regions) = built();
        // The newest region is the head of the list; the one before it is
        // reached through the newest one's header.
        let (older, older_len) = regions[regions.len() - 2];
        if damaged {
            let at = older as usize;
            store.0.borrow_mut().bytes[at + 20] ^= 0x01;
            let bytes = store.0.borrow().bytes.clone();
            store.0.borrow_mut().durable = bytes;
        }
        let mut held = vec![0u8; older_len as usize];
        store.read_at(older, &mut held).unwrap();

        let mut w = TileWriter::open(&mut store.clone(), wide_geometry(), meta).unwrap();
        for round in 1..=3 {
            wide_put_all(&mut w, &store, value + round);
            w.engine.publish(&mut store.clone()).unwrap();
        }
        let mut after = vec![0u8; older_len as usize];
        store.read_at(older, &mut after).unwrap();
        assert_eq!(
            after != held,
            !damaged,
            "damaged {damaged}: {:?}",
            w.engine.stats
        );
        // The publications are whole either way.
        let mut r = TileReader::open(&store, wide_geometry(), meta).unwrap();
        for key in wide_keys().step_by(37) {
            assert_eq!(
                wide_seen(&mut r, &store, key).unwrap(),
                Some(value + 3),
                "{key:?}"
            );
        }
    }
}

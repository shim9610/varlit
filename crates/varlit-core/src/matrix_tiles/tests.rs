use super::geometry::{BlockGeom, Geometry, Region};
use super::store::TileSource;
use super::store::memory::MemStore;
use super::{TileReader, TileWriter};
use crate::{Error, MatrixKey};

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
        for keep in 0..=writes {
            for torn in [0usize, 11, 3000] {
                let crashed = store.crashed(keep, torn);
                let mut recovered =
                    TileWriter::open(&mut crashed.clone(), geometry(true), meta).unwrap();
                assert_eq!(
                    mine(&mut recovered, &mut crashed.clone(), MatrixKey::new(0, 0)),
                    Some(1)
                );
                let values: Vec<_> = new_keys
                    .iter()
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

// ---- a publication a recovery rejected stays rejected ----

use super::ring_store::RingStore;

/// A ring store over a block of pages the file holds once published, as
/// keyed storage keeps them: page 0 is written straight to the file under a
/// check, the pages from [`STAGED_PAGE`] on are staged through the ring.
struct PageFile {
    store: MemStore,
    engine: RingStore,
    /// Where the first page is.
    pages: u64,
}

/// The first page [`stage_wide`] stages.
const STAGED_PAGE: u64 = 2;
const PAGE_BYTES: u64 = super::ring_store::PAGE_ALIGN;

impl PageFile {
    fn ring(&self) -> (u64, u64) {
        (self.engine.ring.base, self.engine.ring.len)
    }
    /// The ring engine of the writer that opens `crashed`.
    fn reopened(&self, crashed: &MemStore) -> RingStore {
        RingStore::open(&mut crashed.clone(), self.ring(), 0).unwrap()
    }
    /// Where the bytes of page 0 written under a check start.
    fn checked_at(&self) -> u64 {
        self.pages + 16
    }
    fn staged_at(&self, place: u64) -> u64 {
        self.pages + (STAGED_PAGE + place) * PAGE_BYTES
    }
    /// The barrier of the publication fails: its writes stay pending.
    fn publish_into_a_crash(&mut self) {
        self.store.fail_sync_in(1);
        assert!(self.engine.publish(&mut self.store.clone()).is_err());
    }
}

/// A file of a ring of `ring_len` bytes and sixteen pages, published once.
fn page_file(ring_len: u64) -> PageFile {
    page_file_of(ring_len, 16)
}

/// A file of a ring of `ring_len` bytes and `count` pages, published once.
fn page_file_of(ring_len: u64, count: u64) -> PageFile {
    let store = MemStore::new();
    let mut engine = RingStore::create(&mut store.clone(), ring_len, 0).unwrap();
    let pages = engine
        .place_record(
            &mut store.clone(),
            super::RecordKind::Heap,
            count * PAGE_BYTES,
        )
        .unwrap();
    // The pages are fresh until a publication: one that stages a range in
    // space the file held (the stand-in file header) makes them held space.
    engine.stage(&mut store.clone(), 16, &[1; 8]).unwrap();
    engine.publish(&mut store.clone()).unwrap();
    PageFile {
        store,
        engine,
        pages,
    }
}

/// Stages six ranges of 3000 bytes of `value` through the ring: more than
/// one frame of the smallest ring holds.
fn stage_wide(engine: &mut RingStore, store: &MemStore, f: &PageFile, value: u8) {
    for place in 0..6u64 {
        engine
            .stage(&mut store.clone(), f.staged_at(place), &[value; 3000])
            .unwrap();
    }
}

/// A publication that writes page 0 straight to the file and stages ranges
/// through the ring, crashed at its barrier with every write kept but the
/// page: its frames are whole and its check does not hold. Returns the file
/// the crash left, or `None` when no crash leaves that: the publication
/// recorded no check (the ring took a segment for it, so it paid the barrier
/// before its commit frame), or the page was durable before the crash (a
/// checkpoint that made ring room for the publication paid a barrier after
/// it).
fn rejected_publication(f: &mut PageFile, value: u8) -> Option<MemStore> {
    let store = f.store.clone();
    let at = f.checked_at();
    assert!(
        f.engine
            .write_unreferenced(&mut store.clone(), at, &[value; 4080])
            .unwrap()
    );
    for place in 0..6u64 {
        let to = f.staged_at(place);
        f.engine
            .stage(&mut store.clone(), to, &[value; 3000])
            .unwrap();
    }
    let checked = f.engine.stats.checked_publications;
    f.publish_into_a_crash();
    if f.engine.stats.checked_publications == checked {
        return None;
    }
    let lost = f
        .store
        .0
        .borrow()
        .since_sync
        .iter()
        .position(|(to, _)| *to == at)?;
    Some(f.store.crashed_keeping(&|i| i != lost))
}

/// What a read-only handle shows of `store`: its generation and the first
/// range [`stage_wide`] stages. It reads through a source it cannot write.
fn reader_sees(f: &PageFile, store: &MemStore) -> (u64, u8) {
    let pending = store.writes_since_sync();
    let mut reader = super::view::RingReader::open(store, f.ring()).unwrap();
    let mut byte = [0u8; 1];
    reader.read(store, f.staged_at(0), &mut byte).unwrap();
    assert_eq!(store.writes_since_sync(), pending);
    (reader.snapshot(), byte[0])
}

/// What the writer that opens `store` shows: its generation and the first
/// range [`stage_wide`] stages.
fn writer_sees(f: &PageFile, store: &MemStore) -> (u64, u8) {
    let engine = f.reopened(store);
    let mut byte = [0u8; 1];
    engine.read(store, f.staged_at(0), &mut byte).unwrap();
    (engine.published(), byte[0])
}

/// A publication that wrote a page in place (as keyed storage does) and
/// crashed before its barrier, the page's bytes lost and its frames kept:
/// the writer that opens the file rejects it. That writer then writes the
/// same page again and stops before publishing. The next recovery must not
/// find the first publication's frames and adopt them: no writer published
/// what they hold.
#[test]
fn a_rejected_publication_of_a_page_is_not_adopted_when_the_page_is_written_again() {
    let mut f = page_file(super::wal::MIN_RING);
    let published = f.engine.published();
    let crashed = rejected_publication(&mut f, 0xAB).unwrap();
    assert_eq!(reader_sees(&f, &crashed), (published, 0));
    let mut next = f.reopened(&crashed);
    assert_eq!(next.published(), published, "the page did not arrive");
    assert!(
        next.write_unreferenced(&mut crashed.clone(), f.checked_at(), &[0xAB; 4080])
            .unwrap()
    );
    drop(next);
    let again = crashed.crashed_keeping(&|_| true);
    assert_eq!(reader_sees(&f, &again), (published, 0), "a reader");
    assert_eq!(
        writer_sees(&f, &again),
        (published, 0),
        "a publication no writer made was adopted"
    );
    // The writer after publishes its own.
    let mut last = f.reopened(&again);
    assert!(
        last.write_unreferenced(&mut again.clone(), f.checked_at(), &[0xCD; 4080])
            .unwrap()
    );
    stage_wide(&mut last, &again, &f, 0x77);
    last.publish(&mut again.clone()).unwrap();
    drop(last);
    assert_eq!(writer_sees(&f, &again), (published + 1, 0x77));
    assert_eq!(reader_sees(&f, &again), (published + 1, 0x77));
    let mut page = [0u8; 4080];
    again.read_at(f.checked_at(), &mut page).unwrap();
    assert!(page == [0xCD; 4080]);
}

/// A writer that rejects a publication pays one barrier for it when it
/// opens. An open that finds nothing to reject pays none: not after a clean
/// close, and not after a crash whose publication it adopts.
#[test]
fn only_an_open_that_rejects_a_publication_pays_a_barrier() {
    let opened = |f: &PageFile, store: &MemStore| {
        let engine = f.reopened(store);
        assert_eq!(engine.stats.barriers, store.0.borrow().syncs);
        (engine.published(), engine.stats.barriers)
    };
    let publication = |f: &mut PageFile| {
        let store = f.store.clone();
        let at = f.checked_at();
        assert!(
            f.engine
                .write_unreferenced(&mut store.clone(), at, &[1; 4080])
                .unwrap()
        );
        for place in 0..6u64 {
            let to = f.staged_at(place);
            f.engine.stage(&mut store.clone(), to, &[1; 3000]).unwrap();
        }
    };
    // A clean file: every publication passed its barrier.
    let mut f = page_file(super::wal::MIN_RING);
    publication(&mut f);
    let barriers = f.engine.stats.barriers;
    f.engine.publish(&mut f.store.clone()).unwrap();
    assert_eq!(f.engine.stats.barriers, barriers + 1, "under a check");
    let published = f.engine.published();
    let clean = f.store.crashed_keeping(&|_| true);
    assert_eq!(opened(&f, &clean), (published, 0), "a clean open");
    let durable = f.store.crashed_keeping(&|_| false);
    assert_eq!(opened(&f, &durable), (published, 0), "the header lost");
    // A crash at the barrier that kept every write: adopted.
    let mut f = page_file(super::wal::MIN_RING);
    let published = f.engine.published();
    publication(&mut f);
    f.publish_into_a_crash();
    let whole = f.store.crashed_keeping(&|_| true);
    assert_eq!(opened(&f, &whole), (published + 1, 0), "adopted");
    assert_eq!(opened(&f, &whole), (published + 1, 0), "opened again");
    // A crash that kept nothing of it: nothing to reject.
    let none = f.store.crashed_keeping(&|_| false);
    assert_eq!(opened(&f, &none), (published, 0), "nothing arrived");
    // A crash that lost the page: rejected, one barrier, once.
    let mut f = page_file(super::wal::MIN_RING);
    let published = f.engine.published();
    let crashed = rejected_publication(&mut f, 0xAB).unwrap();
    assert_eq!(opened(&f, &crashed), (published, 1), "rejected");
    assert_eq!(crashed.writes_since_sync(), 0, "and durably so");
    let engine = f.reopened(&crashed);
    assert_eq!(
        (engine.published(), engine.stats.barriers),
        (published, 0),
        "the open after finds nothing to reject"
    );
    assert_eq!(crashed.0.borrow().syncs, 1);
}

/// The open that rejects a publication crashes at its barrier, and the
/// crash keeps any subset of what it wrote, each write whole or cut short.
/// Whatever is kept, the next writer's open rejects the publication again
/// or finds it gone, before it writes anything in place; a writer that then
/// writes the page again and stops does not bring the publication back, and
/// a reader never shows it.
#[test]
fn a_crash_while_a_rejection_is_made_durable_leaves_it_rejected() {
    let mut f = page_file(super::wal::MIN_RING);
    let published = f.engine.published();
    let crashed = rejected_publication(&mut f, 0xAB).unwrap();
    assert_eq!(reader_sees(&f, &crashed), (published, 0));
    crashed.fail_sync_in(1);
    assert!(RingStore::open(&mut crashed.clone(), f.ring(), 0).is_err());
    let pending = crashed.writes_since_sync();
    assert!(pending >= 3, "{pending} writes: entries, checks, commit");
    let check = |cut: MemStore, what: &str| {
        assert_eq!(reader_sees(&f, &cut), (published, 0), "{what}");
        // What a writer does: it opens, then writes in place.
        let mut next = f.reopened(&cut);
        assert_eq!(next.published(), published, "{what}");
        assert!(next.stats.barriers <= 1, "{what}");
        assert!(
            next.write_unreferenced(&mut cut.clone(), f.checked_at(), &[0xAB; 4080])
                .unwrap()
        );
        drop(next);
        let again = cut.crashed_keeping(&|_| true);
        assert_eq!(reader_sees(&f, &again), (published, 0), "{what}");
        assert_eq!(writer_sees(&f, &again), (published, 0), "{what}");
    };
    assert!(pending <= 12, "{pending} writes pending");
    for mask in 0u32..1 << pending {
        let cut = crashed.crashed_keeping(&|i| mask >> i & 1 == 1);
        check(cut, &format!("subset {mask:b}"));
    }
    // A write cut short.
    for keep in 0..pending {
        for torn in [0usize, 1, 2, 3, 4, 100] {
            let cut = crashed.crashed(keep, torn);
            check(cut, &format!("{keep} writes and {torn} bytes"));
        }
    }
}

/// A rejected publication is retired wherever its frames lie: at the start
/// of the ring, across its end, after checkpoints have moved the tail, and
/// in the later segments of a ring that grew. After a number of
/// publications that moves the ring along, a publication of several frames
/// is rejected; a writer writes its page again and stops; the next recovery
/// does not adopt it, and the writer after publishes its own.
#[test]
#[cfg_attr(miri, ignore = "thousands of ring writes; run natively")]
fn a_rejected_publication_is_retired_wherever_its_frames_lie() {
    for segments in [1usize, 4] {
        let mut wrapped = 0usize;
        let mut grown = 0u64;
        let mut rejected = 0usize;
        // Rejected publications whose frames go on from the ring's end to
        // an earlier offset, and ones with frames in a later segment.
        let (mut across, mut later) = (0usize, 0usize);
        for before in 0..36usize {
            let mut f = page_file(super::wal::MIN_RING);
            f.engine.set_max_segments(segments);
            let mut head = f.engine.ring.read_header(&f.store).unwrap().head;
            for round in 0..before {
                let store = f.store.clone();
                for place in 0..6u64 {
                    let to = f.staged_at(place);
                    f.engine
                        .stage(&mut store.clone(), to, &[round as u8 + 1; 3000])
                        .unwrap();
                }
                f.engine.publish(&mut store.clone()).unwrap();
                // Pending still; the writer's own copy says where it ends.
                let now = f.engine.ring.read_header(&f.store).unwrap().head;
                wrapped += usize::from(now < head);
                head = now;
            }
            grown += f.engine.stats.segments;
            let shown = before as u8;
            let published = f.engine.published();
            let Some(crashed) = rejected_publication(&mut f, 0xEE) else {
                continue;
            };
            rejected += 1;
            // Where the rejected frames were written, in the order written.
            let ring = f.engine.ring;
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
            assert!(
                next.write_unreferenced(&mut crashed.clone(), f.checked_at(), &[0xEE; 4080])
                    .unwrap()
            );
            drop(next);
            let again = crashed.crashed_keeping(&|_| true);
            assert_eq!(reader_sees(&f, &again), (published, shown));
            let mut last = f.reopened(&again);
            assert_eq!(last.published(), published, "after {before}");
            assert_eq!(last.stats.barriers, 0, "after {before}");
            let mut byte = [0u8; 1];
            last.read(&again, f.staged_at(0), &mut byte).unwrap();
            assert_eq!(byte[0], shown, "after {before}: a staged range");
            // Its own publication, over the retired frames.
            stage_wide(&mut last, &again, &f, 0x77);
            last.publish(&mut again.clone()).unwrap();
            drop(last);
            assert_eq!(writer_sees(&f, &again), (published + 1, 0x77));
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

/// The file `store` holds with the first entry of the first frame of
/// `generation` aimed at `target`, and the frame's CRC32 made to match again: what a
/// frame no writer wrote looks like when everything else about it is right.
fn with_first_target(f: &PageFile, store: &MemStore, generation: u64, target: u64) -> MemStore {
    use super::wal::{ENTRY_HEADER, FRAME_HEADER, FRAME_MAGIC, FRAMES_AT};
    let crafted = store.crashed_keeping(&|_| true);
    {
        let mut shared = crafted.0.borrow_mut();
        let frames = crate::width::small(f.ring().0 + FRAMES_AT);
        let at = (frames..crate::width::small(f.ring().0 + f.ring().1))
            .step_by(8)
            .find(|at| {
                shared.bytes[*at..].starts_with(FRAME_MAGIC)
                    && shared.bytes[*at + 4..*at + 8] == [0; 4]
                    && u64::from_le_bytes(shared.bytes[*at + 8..*at + 16].try_into().unwrap())
                        == generation
            })
            .expect("a frame of entries of the generation");
        let len = u32::from_le_bytes(shared.bytes[at + 16..at + 20].try_into().unwrap()) as usize;
        let entry = at + crate::width::small(FRAME_HEADER);
        let staged = u32::from_le_bytes(
            shared.bytes[entry + 8..entry + crate::width::small(ENTRY_HEADER)]
                .try_into()
                .unwrap(),
        );
        assert_eq!(staged, 3000, "the entry stage_wide staged first");
        shared.bytes[entry..entry + 8].copy_from_slice(&target.to_le_bytes());
        let crc = crc32fast::hash(&shared.bytes[at..at + len - 4]);
        shared.bytes[at + len - 4..at + len].copy_from_slice(&crc.to_le_bytes());
        shared.durable = shared.bytes.clone();
    }
    crafted
}

/// A frame whose entry is aimed past the end of the file is not a frame,
/// whatever its checksum says: no writer stages a range there (a range
/// staged through the ring rewrites bytes the file already held), and a
/// checkpoint that put the entry in place would write past the end of the
/// file. The generation it belongs to is not adopted, by a writer or a
/// reader; the same frame aimed inside the file is.
#[test]
fn a_frame_entry_aimed_past_the_file_is_not_adopted() {
    let mut f = page_file(super::wal::MIN_RING);
    let published = f.engine.published();
    let mut engine = f.reopened(&f.store);
    stage_wide(&mut engine, &f.store, &f, 0xE7);
    f.engine = engine;
    f.publish_into_a_crash();
    let crashed = f.store.crashed_keeping(&|_| true);
    let len = crashed.len();
    // The frames as written, and the same with the entry where it was put
    // and the checksum made again: the generation is whole.
    assert_eq!(writer_sees(&f, &crashed), (published + 1, 0xE7));
    let same = with_first_target(&f, &crashed, published + 1, f.staged_at(0));
    assert_eq!(writer_sees(&f, &same), (published + 1, 0xE7));
    // The last range that fits is adopted too.
    let last = with_first_target(&f, &crashed, published + 1, len - 3000);
    assert_eq!(f.reopened(&last).published(), published + 1);
    for target in [
        len - 2999,
        len,
        len + 1,
        u64::MAX - 3000,
        u64::MAX - 2999,
        u64::MAX,
    ] {
        let crafted = with_first_target(&f, &crashed, published + 1, target);
        let mut engine = f.reopened(&crafted);
        assert_eq!(engine.published(), published, "target {target}");
        // The writer goes on: what it publishes and checkpoints stays
        // inside the file.
        stage_wide(&mut engine, &crafted, &f, 0xC4);
        engine.publish(&mut crafted.clone()).unwrap();
        engine.checkpoint_all(&mut crafted.clone()).unwrap();
        assert_eq!(crafted.len(), len, "target {target}");
        assert_eq!(writer_sees(&f, &crafted), (published + 1, 0xC4));
    }
    // The same in a generation the ring header names: a reader and a
    // writer show the publication before, as for any damaged frame.
    let f = page_file(super::wal::MIN_RING);
    let mut engine = f.reopened(&f.store);
    stage_wide(&mut engine, &f.store, &f, 0xE7);
    engine.publish(&mut f.store.clone()).unwrap();
    assert_eq!(reader_sees(&f, &f.store), (published + 1, 0xE7));
    let same = with_first_target(&f, &f.store, published + 1, f.staged_at(0));
    assert_eq!(reader_sees(&f, &same), (published + 1, 0xE7));
    let crafted = with_first_target(&f, &f.store, published + 1, f.store.len());
    assert_eq!(reader_sees(&f, &crafted), (published, 0));
    assert_eq!(writer_sees(&f, &crafted), (published, 0));
}

mod leftovers;

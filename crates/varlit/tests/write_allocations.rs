//! Appends reuse the writer's own buffer: once a handle has written one
//! record of each shape, further appends, deletes, flushes and syncs make no
//! allocator calls. That includes a record long enough to be stored in chunks,
//! whose chunk table is written in front of the bytes it was encoded into
//! instead of the payload being copied into a buffer of its own.

#![allow(deprecated)] // exercises the deprecated stream handles

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use varlit::{VarlitEmpty, varlit_format};

struct CountingAllocator;

std::thread_local! {
    static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
    /// Bytes this thread holds: allocated and not yet freed.
    static HELD: Cell<i64> = const { Cell::new(0) };
}

fn count() {
    let _ = ALLOCATIONS.try_with(|count| count.set(count.get() + 1));
}

fn hold(bytes: i64) {
    let _ = HELD.try_with(|held| held.set(held.get() + bytes));
}

// SAFETY: every call is forwarded unchanged to the system allocator.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count();
        hold(layout.size() as i64);
        unsafe { System.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count();
        hold(layout.size() as i64);
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        hold(-(layout.size() as i64));
        unsafe { System.dealloc(pointer, layout) };
    }
    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count();
        hold(new_size as i64 - layout.size() as i64);
        unsafe { System.realloc(pointer, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

varlit_format! {
    pub format Mixed {
        magic: b"WALLOCMX"; version: 1; endian: little; integrity: crc32_with_header;
        blocks {
            fixed Tick(id = 1) { at: u64, value: u64 }
            variable Note(id = 2, key = [id]) { id: u64, tag: String, body: Vec<u8>, }
        }
    }
}

varlit_format! {
    pub format Keyed {
        magic: b"WALLOCKY"; version: 1; endian: little; integrity: crc32;
        keyed_storage: in_place;
        blocks {
            variable Entry(id = 1, key = [id]) { id: u64, body: Vec<u8>, }
        }
    }
}

varlit_format! {
    pub format Grid {
        magic: b"WALLOCGR"; version: 1; endian: little;
        dims { row: u32, col: u32, }
        commit: cell_bitmap { keyspace = [row, col]; categories = [cells]; };
        blocks { matrix Point(id = 1, dims = [row, col], category = cells) { value: u64, } }
    }
}

/// A batch put and a batch remove larger than the order they are sorted
/// through, then a sync, make no allocator call once the handle has made
/// the pages they touch: the order and the blocks pass through buffers
/// reserved when it opened.
#[test]
fn batches_larger_than_their_order_allocate_nothing() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let spec = Keyed::spec().with_keyed_storage(varlit::KeyedStorage::IN_PLACE.with_batch_order(4));
    let mut file = spec.create(directory.path().join("k.varlit"))?;
    let mut blocks: Vec<Entry> = (0..50u64)
        .map(|id| Entry {
            id: (id * 7919) % 50,
            body: vec![id as u8; 40 + (id as usize % 3) * 900],
        })
        .collect();
    let keys: Vec<u64> = (0..50u64).step_by(3).collect();
    let mut round = |file: &mut varlit::VarlitFile, n: u8| -> varlit::Result<()> {
        for block in &mut blocks {
            block.body[0] = n;
        }
        file.put_keyed_many(&blocks)?;
        file.remove_keyed_many::<Entry>(&keys)?;
        file.sync().map(|_| ())
    };
    for n in 0..4 {
        round(&mut file, n)?;
    }
    let before = ALLOCATIONS.with(Cell::get);
    for n in 4..12 {
        round(&mut file, n)?;
    }
    let made = ALLOCATIONS.with(Cell::get) - before;
    assert_eq!(made, 0, "settled keyed batches made {made} allocator calls");

    let mut grid = Grid::spec().create_writer_with_dims(
        directory.path().join("g.varlit"),
        varlit::MatrixDimensions::from_pairs([("row", 512), ("col", 512)]),
    )?;
    // More keys than one tile-order pass takes (4096), in no order.
    let keys: Vec<varlit::MatrixKey> = (0..10_000u64)
        .map(|i| {
            let at = (i * 7919) % (512 * 512);
            varlit::MatrixKey::new(at / 512, at % 512)
        })
        .collect();
    let mut values: Vec<Point> = (0..10_000u64).map(|value| Point { value }).collect();
    let mut round = |grid: &mut varlit::VarlitWriter, n: u64| -> varlit::Result<()> {
        for value in &mut values {
            value.value += n;
        }
        grid.put_matrix_cells(&keys, &values)?;
        grid.sync().map(|_| ())
    };
    for n in 0..3 {
        round(&mut grid, n)?;
    }
    let before = ALLOCATIONS.with(Cell::get);
    for n in 3..8 {
        round(&mut grid, n)?;
    }
    let made = ALLOCATIONS.with(Cell::get) - before;
    assert_eq!(made, 0, "settled cell batches made {made} allocator calls");
    Ok(())
}

/// A region write, larger than the slot buffer and spanning many tiles, at
/// an offset that cuts tiles at every edge, then a sync, make no allocator
/// call once the handle has made the tiles it touches: values pass through
/// the handle's record buffer and slots through the matrix's own.
#[test]
fn region_writes_allocate_nothing() -> varlit::Result<()> {
    // A `Point` tile is 64 by 64 cells and the slot buffer holds one tile,
    // so a 192 by 192 grid is nine tiles.
    const SIDE: u64 = 192;
    let directory = tempfile::tempdir()?;
    let mut grid = Grid::spec().create_writer_with_dims(
        directory.path().join("region.varlit"),
        varlit::MatrixDimensions::from_pairs([("row", SIDE), ("col", SIDE)]),
    )?;
    let regions = [
        // Part of a tile at each edge and at each corner, around a whole one.
        varlit::MatrixRegion::new(7..150, 9..170),
        varlit::MatrixRegion::new(0..SIDE, 0..SIDE),
        varlit::MatrixRegion::row(SIDE - 1, 3..185),
        varlit::MatrixRegion::column(0, 1..SIDE),
    ];
    let mut values: Vec<Point> = (0..SIDE * SIDE).map(|value| Point { value }).collect();
    let mut round = |grid: &mut varlit::VarlitWriter, n: u64| -> varlit::Result<()> {
        for value in &mut values {
            value.value += n;
        }
        for region in regions {
            let cells = region.cells().unwrap_or(0) as usize;
            grid.put_matrix_region(region, &values[..cells])?;
        }
        grid.sync().map(|_| ())
    };
    for n in 0..3 {
        round(&mut grid, n)?;
    }
    let before = ALLOCATIONS.with(Cell::get);
    for n in 3..8 {
        round(&mut grid, n)?;
    }
    let made = ALLOCATIONS.with(Cell::get) - before;
    assert_eq!(made, 0, "settled region writes made {made} allocator calls");
    Ok(())
}

/// A `KeyedBatch` of puts and removes, filled again after `clear` and
/// stored with `put_keyed_batch`, then a sync, makes no allocator call once
/// the handle has made the pages they touch: the batch sorts and is read in
/// the buffers its caller gave it.
#[test]
fn a_warm_keyed_batch_allocates_nothing() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let spec = Keyed::spec();
    let mut file = spec.create(directory.path().join("kb.varlit"))?;
    let mut batch = varlit::KeyedBatch::<Entry>::new(
        spec,
        Vec::with_capacity(256 << 10),
        Vec::with_capacity(256),
    )?;
    let mut blocks: Vec<Entry> = (0..120u64)
        .map(|id| Entry {
            id: (id * 7919) % 120,
            body: vec![id as u8; 40 + (id as usize % 3) * 900],
        })
        .collect();
    let mut round = |file: &mut varlit::VarlitFile,
                     batch: &mut varlit::KeyedBatch<Entry>,
                     n: u8|
     -> varlit::Result<u64> {
        for block in &mut blocks {
            block.body[0] = n;
        }
        batch.clear();
        for (at, block) in blocks.iter().enumerate() {
            batch.push(block)?;
            if at % 4 == 1 {
                batch.remove(&((block.id + 1) % 120))?;
            }
        }
        let before = ALLOCATIONS.with(Cell::get);
        file.put_keyed_batch(batch)?;
        file.sync()?;
        Ok(ALLOCATIONS.with(Cell::get) - before)
    };
    for n in 0..4 {
        round(&mut file, &mut batch, n)?;
    }
    let before = ALLOCATIONS.with(Cell::get);
    let mut stored = 0;
    for n in 4..12 {
        stored += round(&mut file, &mut batch, n)?;
    }
    let made = ALLOCATIONS.with(Cell::get) - before;
    assert_eq!(
        stored, 0,
        "storing warm keyed batches made {stored} allocator calls"
    );
    assert_eq!(
        made, 0,
        "filling and storing warm keyed batches made {made} allocator calls"
    );
    Ok(())
}

/// `replace_keyed_range` of a range whose keys change every round (half
/// removed, half put back), then a sync, makes no allocator call once the
/// handle has made the pages they touch: the walk through the range reads
/// keys into the buffers the handle reserved at open.
#[test]
fn a_warm_keyed_range_replace_allocates_nothing() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let spec = Keyed::spec();
    let mut file = spec.create(directory.path().join("kr.varlit"))?;
    for id in 0..120u64 {
        file.put_keyed(&Entry {
            id,
            body: vec![id as u8; 60],
        })?;
    }
    file.sync()?;
    let mut batch = varlit::KeyedBatch::<Entry>::new(
        spec,
        Vec::with_capacity(256 << 10),
        Vec::with_capacity(256),
    )?;
    let mut blocks: Vec<Entry> = (20..100u64)
        .map(|id| Entry {
            id,
            body: vec![id as u8; 40 + (id as usize % 3) * 900],
        })
        .collect();
    let mut round = |file: &mut varlit::VarlitFile,
                     batch: &mut varlit::KeyedBatch<Entry>,
                     n: u8|
     -> varlit::Result<u64> {
        batch.clear();
        for block in blocks
            .iter_mut()
            .filter(|block| block.id % 2 == u64::from(n % 2))
        {
            block.body[0] = n;
            batch.push(block)?;
        }
        let before = ALLOCATIONS.with(Cell::get);
        let report = file.replace_keyed_range::<Entry, _>(20..100, batch)?;
        file.sync()?;
        let made = ALLOCATIONS.with(Cell::get) - before;
        assert_eq!(report.stored, 40);
        Ok(made)
    };
    for n in 0..4 {
        round(&mut file, &mut batch, n)?;
    }
    let mut replaced = 0;
    for n in 4..12 {
        replaced += round(&mut file, &mut batch, n)?;
    }
    assert_eq!(
        replaced, 0,
        "warm keyed range replaces made {replaced} allocator calls"
    );
    Ok(())
}

#[test]
fn settled_appends_deletes_and_syncs_allocate_nothing() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let mut file = Mixed::spec().create(directory.path().join("w.varlit"))?;
    let mut event = Note::empty();
    event.tag.push_str("event");
    // One short record and one long enough to be stored in four chunks.
    let lengths = [900usize, 4 * 64 * 1024 + 123];
    event.body.resize(lengths[1], 7);
    let mut round = |file: &mut varlit::VarlitFile, batch: u64| -> varlit::Result<()> {
        for at in 0..64 {
            file.push(&Tick {
                at,
                value: at ^ batch,
            })?;
        }
        for (n, len) in lengths.iter().enumerate() {
            event.id = batch * 2 + n as u64;
            event.body.truncate(*len);
            event.body.resize(*len, n as u8);
            file.push(&event)?;
        }
        file.delete::<Note>(&(batch * 2))?;
        file.flush()?;
        file.sync().map(|_| ())
    };
    for batch in 0..4 {
        round(&mut file, batch)?;
    }
    let before = ALLOCATIONS.with(Cell::get);
    for batch in 4..12 {
        round(&mut file, batch)?;
    }
    let made = ALLOCATIONS.with(Cell::get) - before;
    assert_eq!(made, 0, "settled writes made {made} allocator calls");
    Ok(())
}

/// A batch push stages in the caller's buffer: once the handle has written
/// one record of each shape it makes no allocator call, whether the buffer is
/// passed or lent, whether the records fit it or are written on their own,
/// and the writer holds no more heap after it than before.
#[test]
fn settled_batch_pushes_allocate_nothing() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let mut file = Mixed::spec().create(directory.path().join("b.varlit"))?;
    let ticks: Vec<Tick> = (0..5000).map(|at| Tick { at, value: !at }).collect();
    let mut notes: Vec<Note> = Vec::new();
    // Short records, and one long enough to be stored in four chunks, which
    // is longer than every buffer below and so is written on its own.
    for (id, len) in [900usize, 4 * 64 * 1024 + 123, 30, 4000]
        .into_iter()
        .enumerate()
    {
        let mut note = Note::empty();
        note.id = id as u64;
        note.tag.push_str("event");
        note.body.resize(len, id as u8);
        notes.push(note);
    }
    // The caller's buffers, allocated by the caller, before the measurement.
    let mut passed = vec![0u8; 64 * 1024];
    let mut tiny = [0u8; 16];
    let lent: Vec<u8> = Vec::with_capacity(64 * 1024);
    let lent_at = lent.as_ptr();

    let round =
        |file: &mut varlit::VarlitFile, passed: &mut [u8], tiny: &mut [u8]| -> varlit::Result<()> {
            let info = file.push_batch::<Tick, _>(&ticks, passed)?;
            assert!(info.write_calls < 10, "{} writes", info.write_calls);
            file.push_batch::<Note, _>(&notes, passed)?;
            // Too small for any record: one write per record, still no buffer.
            file.push_batch::<Tick, _>(&ticks[..50], tiny)?;
            file.push_batch::<Tick, _>(&ticks[..50], &mut [])?;
            file.push_iter::<Tick, _>(&ticks, varlit::BatchOptions::default())?;
            file.push_iter::<Note, _>(notes.iter(), varlit::BatchOptions::new(2, 1 << 20))?;
            file.flush()?;
            file.sync().map(|_| ())
        };
    assert!(file.lend_batch_buffer(lent).is_none());
    for _ in 0..2 {
        round(&mut file, &mut passed, &mut tiny)?;
    }
    let before = ALLOCATIONS.with(Cell::get);
    let held_before = HELD.with(Cell::get);
    for _ in 0..4 {
        round(&mut file, &mut passed, &mut tiny)?;
    }
    let made = ALLOCATIONS.with(Cell::get) - before;
    let grown = HELD.with(Cell::get) - held_before;
    assert_eq!(made, 0, "settled batch pushes made {made} allocator calls");
    assert_eq!(
        grown, 0,
        "settled batch pushes left {grown} more bytes held"
    );
    // The lent buffer is the caller's allocation still.
    let back = file.take_batch_buffer().expect("the lent buffer");
    assert_eq!((back.as_ptr(), back.capacity()), (lent_at, 64 * 1024));
    Ok(())
}

/// Batching costs a writer no heap of its own: a fresh writer that batches
/// ends up holding exactly what a fresh writer that pushes the same records
/// one by one holds, and lending it a buffer adds only the caller's buffer.
#[test]
fn a_batching_writer_holds_what_a_single_push_writer_holds() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let ticks: Vec<Tick> = (0..3000).map(|at| Tick { at, value: at }).collect();
    let mut note = Note::empty();
    note.body.resize(70_000, 3);
    let mut buffer = vec![0u8; 32 * 1024];
    let lent: Vec<u8> = Vec::with_capacity(32 * 1024);

    let mut held = Vec::new();
    for mode in 0..3 {
        let path = directory.path().join(format!("h{mode}.varlit"));
        let start = HELD.with(Cell::get);
        let mut file = Mixed::spec().create(&path)?;
        let opened = HELD.with(Cell::get) - start;
        match mode {
            0 => {
                for tick in &ticks {
                    file.push(tick)?;
                }
                file.push(&note)?;
            }
            1 => {
                file.push_batch::<Tick, _>(&ticks, &mut buffer)?;
                file.push_batch::<Note, _>([&note], &mut buffer)?;
            }
            _ => {
                // The caller's buffer is handed over and taken back: the
                // writer's own heap is what is left.
                let mut lent = Vec::new();
                std::mem::swap(&mut lent, &mut buffer);
                assert_eq!(HELD.with(Cell::get) - start, opened, "lending allocated");
                file.lend_batch_buffer(lent);
                assert_eq!(HELD.with(Cell::get) - start, opened, "lending allocated");
                file.push_iter::<Tick, _>(&ticks, varlit::BatchOptions::default())?;
                file.push_iter::<Note, _>([&note], varlit::BatchOptions::default())?;
                buffer = file.take_batch_buffer().expect("the lent buffer");
            }
        }
        file.sync()?;
        held.push((opened, HELD.with(Cell::get) - start));
        drop(file);
    }
    drop(lent);
    assert_eq!(held[0], held[1], "a batch changed what the writer holds");
    assert_eq!(
        held[0], held[2],
        "a lent buffer changed what the writer holds"
    );
    Ok(())
}

/// The buffers a writer encodes and frames records in are made when it
/// opens: its first push of each shape, and the sync after it, make no
/// allocator call.
#[test]
fn a_new_writers_first_pushes_allocate_nothing() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let mut file = Mixed::spec().create(directory.path().join("first.varlit"))?;
    let mut note = Note::empty();
    note.tag.push_str("first");
    note.body.resize(900, 3);
    let before = ALLOCATIONS.with(Cell::get);
    file.push(&Tick { at: 1, value: 2 })?;
    file.push(&note)?;
    file.sync()?;
    let made = ALLOCATIONS.with(Cell::get) - before;
    assert_eq!(
        made, 0,
        "a new writer's first pushes made {made} allocator calls"
    );
    Ok(())
}

/// The first `sync` of a created file also syncs its parent directory. Opening
/// that directory by name then would allocate: Windows converts every path to
/// UTF-16 on the heap, and Unix does once the path outgrows std's stack buffer
/// (384 bytes), which the nested directory below exceeds so the check runs on
/// every platform.
#[test]
fn a_new_writers_first_sync_in_a_deep_directory_allocates_nothing() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let mut parent = directory.path().to_path_buf();
    while parent.as_os_str().len() <= 512 {
        parent.push("d".repeat(100));
    }
    std::fs::create_dir_all(&parent)?;
    let mut file = Mixed::spec().create(parent.join("deep.varlit"))?;
    let before = ALLOCATIONS.with(Cell::get);
    file.push(&Tick { at: 1, value: 2 })?;
    file.sync()?;
    let made = ALLOCATIONS.with(Cell::get) - before;
    assert_eq!(
        made, 0,
        "a new writer's first sync made {made} allocator calls"
    );
    Ok(())
}

/// A stream writer's push and sync, the sync marker record included, go
/// through buffers it made when it opened.
#[test]
fn settled_stream_pushes_and_syncs_allocate_nothing() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let mut stream = Mixed::create_stream_writer(
        directory.path().join("stream.varlit"),
        varlit::StreamOptions::default(),
    )?;
    let mut note = Note::empty();
    note.tag.push_str("stream");
    note.body.resize(900, 5);
    let mut before = 0;
    for at in 0..12 {
        if at == 4 {
            before = ALLOCATIONS.with(Cell::get);
        }
        stream.push_tick(&Tick { at, value: at })?;
        note.id = at;
        stream.push_note(&note)?;
        stream.sync()?;
    }
    let made = ALLOCATIONS.with(Cell::get) - before;
    assert_eq!(made, 0, "settled stream writes made {made} allocator calls");
    Ok(())
}

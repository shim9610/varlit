//! Appends reuse the writer's own buffer: once a handle has written one
//! record of each shape, further appends, deletes, flushes and syncs make no
//! allocator calls. That includes a record long enough to be stored in chunks,
//! whose chunk table is written in front of the bytes it was encoded into
//! instead of the payload being copied into a buffer of its own.
#![cfg(feature = "integrity")]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use varlit::{VarlitEmpty, varlit_format};

struct CountingAllocator;

std::thread_local! {
    static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
}

fn count() {
    let _ = ALLOCATIONS.try_with(|count| count.set(count.get() + 1));
}

// SAFETY: every call is forwarded unchanged to the system allocator.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count();
        unsafe { System.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count();
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) };
    }
    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count();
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
        file.sync()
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
        grid.sync()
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
    let directory = tempfile::tempdir()?;
    let mut grid = Grid::spec().create_writer_with_dims(
        directory.path().join("region.varlit"),
        varlit::MatrixDimensions::from_pairs([("row", 512), ("col", 512)]),
    )?;
    let regions = [
        varlit::MatrixRegion::new(7..307, 9..409),
        varlit::MatrixRegion::new(0..512, 0..512),
        varlit::MatrixRegion::row(511, 3..500),
        varlit::MatrixRegion::column(0, 1..512),
    ];
    let mut values: Vec<Point> = (0..512 * 512u64).map(|value| Point { value }).collect();
    let mut round = |grid: &mut varlit::VarlitWriter, n: u64| -> varlit::Result<()> {
        for value in &mut values {
            value.value += n;
        }
        for region in regions {
            let cells = region.cells().unwrap_or(0) as usize;
            grid.put_matrix_region(region, &values[..cells])?;
        }
        grid.sync()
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
        file.sync()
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

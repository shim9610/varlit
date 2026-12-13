//! A file with a shared log region (`log_storage: region`) writes, publishes
//! and reads its log records without the allocator once a handle has
//! handled one record of each shape: pushes (single and batched), the
//! chunks the region grows by, syncs (of one barrier, the log records
//! checked by the ring as runs, and of two), a reader's follow and the
//! paged reads all work from the caller's buffers and from what the handle
//! allocated when it opened. So do deletes of a keyed block placed in the
//! log, whose tombstones the region keeps.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use varlit::{MatrixDimensions, MatrixKey, VarlitEmpty, varlit_format};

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
    pub format Sim {
        magic: b"LOGRGALC";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        keyed_storage: in_place;
        log_storage: region;
        dims { cell: u32, one: u32, }
        commit: cell_bitmap { keyspace = [cell, one]; categories = [field]; };
        blocks {
            matrix Field(id = 1, dims = [cell, one], category = field, tile = [64, 1]) {
                rho: f64,
            }
            variable Particles(id = 2, key = [cell]) {
                cell: u64,
                xs: Vec<f32>,
            }
            variable Event(id = 3) {
                step: u64,
                what: Vec<u8>,
            }
            fixed Tick(id = 4) {
                step: u64,
                at: u64,
            }
        }
    }
}

fn allocations() -> u64 {
    ALLOCATIONS.with(Cell::get)
}

/// Pushes of both shapes, a batch, a matrix cell and a keyed value, then a
/// sync: one step of a simulation.
fn step(
    writer: &mut varlit::VarlitWriter,
    events: &mut [Event],
    particles: &mut Particles,
    step: u64,
) -> varlit::Result<()> {
    for event in events.iter_mut() {
        event.step = step;
        event.what[0] = step as u8;
    }
    writer.push(&Tick { step, at: step * 3 })?;
    writer.push(&events[0])?;
    writer
        .file_mut()
        .push_iter::<Event, _>(&events[1..], varlit::BatchOptions::default())?;
    writer.put_matrix_cell(MatrixKey::new(step % 64, 0), &Field { rho: step as f64 })?;
    particles.cell = step % 64;
    writer.put_keyed(&*particles)?;
    writer.sync().map(|_| ())
}

#[test]
fn settled_pushes_syncs_and_reads_of_a_log_region_allocate_nothing() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("region.varlit");
    let dims = MatrixDimensions::from_pairs([("cell", 64), ("one", 1)]);
    let mut writer = Sim::spec().create_writer_with_dims(&path, dims)?;
    assert!(writer.lend_batch_buffer(vec![0u8; 64 * 1024]).is_none());
    // One record longer than the batch buffer, so it is written on its own,
    // and one longer than chunk 0 of the region.
    let mut events: Vec<Event> = [20_000usize, 300, 0, 5_000, 70_000, 9, 100_000]
        .into_iter()
        .map(|len| Event {
            step: 0,
            what: vec![7; len.max(1)],
        })
        .collect();
    let mut particles = Particles {
        cell: 0,
        xs: vec![1.0; 40],
    };
    // Warm up: every shape once, every keyed page and matrix cell touched.
    for at in 0..64 {
        step(&mut writer, &mut events, &mut particles, at)?;
    }
    let mut reader = Sim::spec().open_reader(&path)?;
    let mut page = vec![Event::empty(); 16];
    let mut payload = Vec::with_capacity(1 << 20);
    let mut entries = vec![varlit::RecordIndexEntry::EMPTY; 64];
    for event in &mut page {
        event.what.reserve(100_000);
    }
    let mut read = |file: &varlit::VarlitFile| -> varlit::Result<(usize, usize)> {
        let (mut records, mut walked) = (0, 0);
        let mut at = file.blocks::<Event>(&mut payload, &mut page)?;
        loop {
            records += at.filled;
            match at.next {
                Some(next) => at = file.blocks_from::<Event>(next, &mut payload, &mut page)?,
                None => break,
            }
        }
        let mut at = file.index_entries(&mut entries)?;
        loop {
            walked += at.filled;
            match at.next {
                Some(next) => at = file.index_entries_from(next, &mut entries)?,
                None => break,
            }
        }
        Ok((records, walked))
    };
    read(reader.file())?;
    read(writer.file())?;

    // Settled. The region grows by a chunk in these rounds: about 200 KiB
    // a step, from about 12 MiB to about 25 MiB, past the chunk that ends
    // at 16 MiB.
    let barriers = writer.file().storage_stats()?.barriers;
    let before = allocations();
    for at in 64..128 {
        step(&mut writer, &mut events, &mut particles, at)?;
    }
    let written = allocations() - before;
    // Both kinds of publication ran: the one that appends the chunk pays
    // two barriers, and the others one, their log records checked by the
    // ring as runs.
    let barriers = writer.file().storage_stats()?.barriers - barriers;
    assert_eq!(barriers, 64 + 1, "barriers of 64 settled syncs");
    let before = allocations();
    let grown = reader.follow()?;
    let (records, walked) = read(reader.file())?;
    let own = read(writer.file())?;
    let reads = allocations() - before;
    assert!(grown > 12_000_000, "the reader followed {grown} bytes");
    assert_eq!((records, walked), (128 * 7, 128 * 8));
    assert_eq!(own, (records, walked));
    assert_eq!(written, 0, "allocator calls in settled pushes and syncs");
    assert_eq!(reads, 0, "allocator calls in a settled follow and reads");
    Ok(())
}

varlit_format! {
    pub format Ledger {
        magic: b"LOGRGALD";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        keyed_storage: in_place;
        log_storage: region;
        dims { cell: u32, one: u32, }
        commit: cell_bitmap { keyspace = [cell, one]; categories = [field]; };
        blocks {
            matrix Rate(id = 1, dims = [cell, one], category = field, tile = [64, 1]) {
                rho: f64,
            }
            variable Audit(id = 5, key = [account], keyed_storage = log) {
                account: u64,
                change: Vec<u8>,
            }
        }
    }
}

#[test]
fn settled_deletes_in_a_log_region_allocate_nothing() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("ledger.varlit");
    let dims = MatrixDimensions::from_pairs([("cell", 64), ("one", 1)]);
    let mut writer = Ledger::spec().create_writer_with_dims(&path, dims)?;
    let mut audit = Audit {
        account: 0,
        change: vec![3; 40],
    };
    // One round: every account written, then half of them deleted, the
    // tombstones kept in the region as history.
    let mut round = |writer: &mut varlit::VarlitWriter| -> varlit::Result<()> {
        for account in 0..32 {
            audit.account = account;
            writer.push_keyed(&audit)?;
        }
        for account in (0..32).step_by(2) {
            writer.delete::<Audit>(&account)?;
        }
        writer.sync().map(|_| ())
    };
    for _ in 0..8 {
        round(&mut writer)?;
    }
    let before = allocations();
    for _ in 0..64 {
        round(&mut writer)?;
    }
    let written = allocations() - before;
    assert_eq!(writer.file().record_count()?, 72 * 48);
    assert_eq!(
        written, 0,
        "allocator calls in settled pushes, deletes and syncs"
    );
    Ok(())
}

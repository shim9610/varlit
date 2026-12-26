//! A format with a hash chain folds, links and verifies without the
//! allocator once a handle has done each once: the writer folds the records
//! it appended at each commit point (an append-log link, a log region's
//! tail head), and `verify_chain` walks the log through the handle's read
//! window. Needs the `hash-chain` feature for the built-in SHA-256.
#![cfg(feature = "hash-chain")]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use varlit::{MatrixDimensions, MatrixKey, VarlitFile, varlit_format};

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

fn allocations() -> u64 {
    ALLOCATIONS.with(Cell::get)
}

mod linear {
    use varlit::varlit_format;

    varlit_format! {
        pub format Linear {
            magic: b"CHAINALL";
            version: 1;
            endian: little;
            schema_hash: computed;
            integrity: crc32_with_header;
            commit: transaction_marker(on_flush);
            hash_chain: sha256;
            blocks {
                fixed Tick(id = 1) { step: u64, }
                variable Note(id = 2) { step: u64, text: Vec<u8>, }
            }
        }
    }
}

varlit_format! {
    pub format Region {
        magic: b"CHAINALR";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        keyed_storage: in_place;
        log_storage: region;
        hash_chain: sha256;
        dims { cell: u32, one: u32, }
        commit: cell_bitmap { keyspace = [cell, one]; categories = [field]; };
        blocks {
            matrix Field(id = 1, dims = [cell, one], category = field, tile = [64, 1]) {
                rho: f64,
            }
            variable Event(id = 3) { step: u64, what: Vec<u8>, }
        }
    }
}

#[test]
fn settled_commits_and_verification_of_an_append_log_chain_allocate_nothing() -> varlit::Result<()>
{
    use linear::{Linear, Note, Tick};
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("linear.varlit");
    let mut file = VarlitFile::create(Linear::spec(), &path)?;
    let mut note = Note {
        step: 0,
        text: vec![3; 40_000],
    };
    let mut round = |file: &mut VarlitFile, step: u64| -> varlit::Result<()> {
        file.push(&Tick { step })?;
        note.step = step;
        file.push(&note)?;
        file.commit()?;
        Ok(())
    };
    for step in 0..8 {
        round(&mut file, step)?;
    }
    let head = file.chain_head()?;
    file.verify_chain(None, head)?;
    let before = allocations();
    for step in 8..40 {
        round(&mut file, step)?;
    }
    let head = file.chain_head()?;
    let report = file.verify_chain(None, head)?;
    let used = allocations() - before;
    assert_eq!(report.records, 80);
    assert_eq!(used, 0, "settled chained commits and a verify allocated");
    Ok(())
}

#[test]
fn settled_syncs_and_verification_of_a_region_chain_allocate_nothing() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("region.varlit");
    let dims = MatrixDimensions::from_pairs([("cell", 64), ("one", 1)]);
    let mut writer = Region::spec().create_writer_with_dims(&path, dims)?;
    let mut event = Event {
        step: 0,
        what: vec![5; 30_000],
    };
    let mut round = |writer: &mut varlit::VarlitWriter, step: u64| -> varlit::Result<()> {
        event.step = step;
        writer.push(&event)?;
        writer.put_matrix_cell(MatrixKey::new(step % 64, 0), &Field { rho: step as f64 })?;
        writer.sync().map(|_| ())
    };
    for step in 0..64 {
        round(&mut writer, step)?;
    }
    let head = writer.file().chain_head()?;
    writer.file().verify_chain(None, head)?;
    let before = allocations();
    for step in 64..96 {
        round(&mut writer, step)?;
    }
    let head = writer.file().chain_head()?;
    let report = writer.file().verify_chain(None, head)?;
    let used = allocations() - before;
    assert_eq!(report.records, 96);
    assert_eq!(used, 0, "settled chained syncs and a verify allocated");
    Ok(())
}

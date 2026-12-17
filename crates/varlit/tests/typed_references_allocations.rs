//! Resolving a typed reference allocates nothing once the handle and the
//! caller's buffers are warm (#86, `docs/design/typed-references.md`,
//! "Allocation"): a record reference, a key reference and a page of a record
//! range in a file whose log is one shared region.
//!
//! One test in its own binary, because the global allocator here counts for
//! the whole process; the count itself is per thread.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use varlit::*;

struct CountingAllocator;

std::thread_local! {
    static COUNTING: Cell<bool> = const { Cell::new(false) };
    static ALLOCATIONS: Cell<usize> = const { Cell::new(0) };
}

fn note() {
    let _ = COUNTING.try_with(|counting| {
        if counting.get() {
            let _ = ALLOCATIONS.try_with(|count| count.set(count.get() + 1));
        }
    });
}

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        note();
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) };
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        note();
        unsafe { System.realloc(pointer, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

/// How many allocations `run` makes on this thread.
fn allocations(run: impl FnOnce() -> Result<()>) -> Result<usize> {
    ALLOCATIONS.with(|count| count.set(0));
    COUNTING.with(|counting| counting.set(true));
    let result = run();
    COUNTING.with(|counting| counting.set(false));
    result?;
    Ok(ALLOCATIONS.with(Cell::get))
}

varlit_format! {
    pub format Alloc {
        magic: b"TYPREFAL";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        keyed_storage: in_place;
        limits { record_payload: 1_048_576; }
        blocks {
            variable Index(id = 1, key = [name]) {
                name: u64,
                first: RecordRef<Event>,
                events: RecordRange<Event>,
            }
            fixed Event(id = 2) {
                step: u64,
                value: u64,
            }
        }
    }
}

#[test]
fn resolving_references_allocates_nothing_once_warm() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("alloc.varlit");
    let spec = Alloc::spec();
    let mut writer = spec.create_writer(&path)?;
    let mut refs = Vec::new();
    for step in 0..200 {
        refs.push(RecordRef::<Event>::from_append(&writer.push_info(
            &Event {
                step,
                value: step * 3,
            },
        )?));
    }
    writer.put_keyed(&Index {
        name: 1,
        first: refs[10],
        events: RecordRange::new(refs[20], refs[180])?,
    })?;
    writer.sync()?;
    drop(writer);

    let reader = spec.open_reader(&path)?;
    let mut index = Index::empty();
    let mut event = Event::empty();
    let mut scratch = Vec::new();
    let mut page = vec![Event::empty(); 16];
    let key = KeyRef::<Index>::new(1);
    let read_range = |index: &Index, scratch: &mut Vec<u8>, page: &mut [Event]| {
        let mut from = None;
        let mut seen = 0;
        loop {
            let got = reader.read_record_range(&index.events, from, scratch, page)?;
            seen += got.filled;
            match got.next {
                Some(next) => from = Some(next),
                None => break,
            }
        }
        assert_eq!(seen, 161);
        Ok::<(), Error>(())
    };
    // Warm: the handle's scratch, window and the caller's buffers reach
    // their sizes.
    reader.read_key_ref(&key, &mut index)?;
    reader.read_record_ref(&index.first, &mut scratch, &mut event)?;
    read_range(&index, &mut scratch, &mut page)?;

    let counted = allocations(|| {
        reader.read_key_ref(&key, &mut index)?;
        reader.read_record_ref(&index.first, &mut scratch, &mut event)?;
        assert_eq!(event.step, 10);
        read_range(&index, &mut scratch, &mut page)
    })?;
    assert_eq!(counted, 0);
    Ok(())
}

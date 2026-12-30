# Varlit quickstart

This example stores a stream of numeric samples in application blocks. It uses
one writer, a buffered append batch and a reader opened while the writer is
still alive. Add the dependency as shown in the [README](../README.md); the
example uses linked commits and `push_frames_in`, which are new in 0.14.

## Write blocks, then read published data

```rust
use varlit::{VarlitEmpty, varlit_format};

varlit_format! {
    pub format Capture {
        magic: b"CAPTURE";
        version: 1;
        endian: little;
        integrity: crc32_with_header;
        commit: transaction_marker(on_flush, linked);
        blocks {
            variable Frame(id = 1) {
                first_sample: u64,
                samples: Vec<u32>,
            }
        }
    }
}

fn main() -> varlit::Result<()> {
    // create_writer creates a new capture and truncates an existing path.
    let path = "capture.varlit";
    let mut writer = Capture::create_writer(path)?;

    // Each physical Frame holds 4,096 samples (about 16 KiB).
    // The append batch contains 16 Frames, not 65,536 tiny records.
    let frames = (0..16u64).map(|block| Frame {
        first_sample: block * 4096,
        samples: (0..4096u32).collect(),
    });
    let mut buffer = vec![0u8; 1 << 20]; // staging buffer, owned by the caller
    writer.push_frames_in(frames, &mut buffer)
        .map_err(|failure| failure.source)?;
    writer.sync()?;

    let reader = Capture::open_reader(path)?;
    let mut samples_read = 0;
    let mut payload = Vec::new(); // read buffer shared by a page
    let mut page: Vec<Frame> = (0..4).map(|_| Frame::empty()).collect(); // decoded into, reused
    let mut block = 0u64;
    let mut read = reader.frames_page(&mut payload, &mut page)?;
    loop {
        for frame in &page[..read.filled] {
            assert_eq!(frame.first_sample, block * 4096);
            block += 1;
            assert_eq!(frame.samples.len(), 4096);
            assert!(frame.samples.iter().enumerate().all(|(i, &v)| v == i as u32));
            samples_read += frame.samples.len();
        }
        match read.next {
            Some(cursor) => read = reader.frames_page_from(cursor, &mut payload, &mut page)?,
            None => break,
        }
    }
    assert_eq!(samples_read, 65_536);
    Ok(())
}
```

Choose block size from acquisition and query needs. `push_frames_in` stages
records in the caller's buffer and writes each full buffer once, but encodes
one record per input `Frame`. `sync()` is the publication boundary in this
example: the format's `transaction_marker(on_flush, linked)` commits and
publishes at each `sync`, and readers see only what a `sync` made durable.
Keep publication frequency appropriate for reader latency and durability;
large batches delay visibility. See [batch sizing](scalable-io.md#choose-the-physical-block-before-choosing-the-batch-size).

## Add readers and producers

Each reader captures a confirmed snapshot. Move a reader to its worker thread
and read there; call `follow()` to adopt new publications, then read on from
the `resume` cursor of the last page
([paged reads](api-reference.md#reading-a-block-type-page-by-page)). A matrix reader also holds one confirmed generation; one that
falls behind the write-ahead ring gets `SnapshotExpired` and must
`follow()`. A reader that has not followed keeps its existing view. Readers own
their buffers and
caches independently.

Feed multiple producers into one writer through a bounded queue. The library
keeps the single-writer contract; it does not start a writer service or impose
an application queue. A producer's sample count is separate from the number of
physical blocks and from the number of publications.

## Choose the next guide

- Need the log, the latest state and a matrix in one file, published together:
  start from the
  [combined example](../README.md#publish-a-log-the-latest-state-and-a-matrix-together).
- Need block-key lookup: declare `keyed_storage: in_place` and use the
  generated `put_*`, `get_*`, `remove_*` and `range_*` on the native
  reader/writer ([keyed storage](api-reference.md#keyed-storage)). Each key has
  one record, updated in place. Without the declaration, keyed blocks are
  appended and lookup is resident. The deprecated stream handles have no
  lookup by key and refuse a keyed-storage format.
- Need direct cell addressing: use [matrix declarations](format-author-guide.md).
- Need a small, directly indexed native file: see the [API reference](api-reference.md).
- Need checks or limits: start with the [read-policy table](api-reference.md#read-validation).
- Need failure handling: read the [durability model](durability-model.md) before
  retrying writes, and use [self-check diagnostics](self-check-guide.md).

Explicit verification, recovery, format migration and compaction remain caller
operations. Read the [known limitations](known-limitations.md) before deploying.

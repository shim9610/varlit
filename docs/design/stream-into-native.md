# Folding the stream handles into the native handles

Status: carried out for 0.14 (#101), with the stream handles deprecated
rather than removed. The study was written 2026-12-11 against the 0.14
integration branch at `2f3b001`, when nothing of it was implemented. Since
then: the native writer has a batch push (#105, gap 1), native readers have
the stream readers' follow API (#142), existing stream files are converted
with `VarlitFile::convert_from_stream` (#143, gap 2), the stream handles'
entry points are deprecated, to be removed in the next release (#144), and
linked commits give native files a commit marker of bounded cost (#145,
[linked commits](linked-commits.md)). The sections touched carry an update;
the rest of the note is the study as written.

How to read the evidence in this note:

- A `path:line` reference means the claim was checked by reading that code on
  this branch. Paths without a crate are under `crates/varlit-core/src`.
- A number in a table was measured for this note with
  `crates/varlit/examples/stream_native_gap.rs` (added with this note), on the
  machine described under [Measurements](#2-measurements).
- *Not measured* and *not checked* mark what was neither run nor read.
  *Inferred* marks a conclusion drawn from code that was read but not run.

## Question

The stream handles (`create_stream_writer`, `open_stream_writer`,
`open_stream_reader`; `VarlitStreamWriter`, `VarlitStreamReader`) exist for
performance. In function they are close to a subset of the native handles.
If the native handles can be made as cheap, the stream handles are redundant,
and 0.14 is a breaking release in which they could go. Can they?

## Short answer

Most of the performance gap that motivated the stream handles is already
closed. Since 0.13 a default native open is anchored and keeps no record
directory, so native open time and memory no longer grow with the file
([measured](#open-on-the-handles-own-file)). Per-record append is equal
within noise.

What is left is four things, and only the first is a throughput gap:

1. **Batch append.** The stream writer has one; the native writer does not.
   Measured 2.4 times the records per second at 100-byte records.
2. **Existing stream files.** A native open of a stream-written file is a
   full scan today (12.5 s warm for 3.6 GiB of 100-byte records), because the
   two families write different anchor summaries and each ignores the other's.
3. **A publication rule.** For a format without commit markers, a stream
   writer makes records visible only at `sync`, with one barrier, and recovers
   exactly the acknowledged prefix. A native writer of the same format makes a
   record visible once written. This is a difference in meaning, not in speed.
4. **Reader open in microseconds.** A stream reader opens with 9 reads and
   142 bytes; a native reader frames the part of the file past the newest
   anchor (2 MiB here: 0.2 ms to 5 ms). Both are flat in file size.

In the other direction the native handles are already ahead: a full read is
1.3 to 4 times faster, a writer holds about 0.15 MB against 6.8 MB, and a
writer open on small records is faster.

Verdict: **feasible in 0.14**, as one handle family in which today's stream
behaviour is a publication mode. It is not a deletion of the stream code: the
sync marker, the recovery root and the verified publication drivers stay and
move. See [Verdict](#verdict) for the conditions.

## 1. Inventory of differences

### What each refuses

| | Stream handles | Native handles |
|---|---|---|
| Matrix blocks, keyed storage | Refused, `StreamingUnsupported` (`stream/roots.rs:9`) | Supported |
| Transaction-marker commit policies | Refused (`stream/roots.rs:31`, in `stream_spec`, `stream/roots.rs:25`) | Supported |
| `checkpoint_on_flush`, non-native layouts | Refused (`stream_spec`, `stream/roots.rs:25`) | Supported |
| Keyed block pushed without the caller's previous-key link, when the format keeps a keyed offset chain | Refused (`stream/writer.rs:298`) | Supported: the writer keeps a keyed tail map (`file/append.rs:91`) |
| A file holding op, index, commit or segment records | The stream scanner refuses them (`file/scan.rs:403`) | Supported |
| Replace, rewrite, defragment, merge, metadata, ops | No such methods (`stream/writer.rs` public list: create, open, `push_info`, `push_iter`, `push_with_prev_key_info`, `delete_with_prev_key_info`, `flush`, `sync`, `close`, `immediate`) | Supported |

### What only the stream handles have

- A batch push, `push_iter` (`stream/writer.rs:303`), with `BatchOptions`
  (`stream.rs:111`; defaults 16,384 records and 4 MiB per chunk).
- Publication by sync marker for formats without commit markers: see
  [Publication](#publication-and-barriers).
- `snapshot_status` (`stream/reader.rs:140`),
  `verify_all_with_progress` with cancellation (`stream/reader.rs:166`),
  `events` / `follow_events` (`stream/reader.rs:198`, `:118`),
  `follow_blocks` (`stream/reader.rs:127`). The native `verify_all`
  (`file/directory/scan.rs:94`) has no progress or cancel variant, and no
  native `snapshot_status` was found by search.
- A creation nonce record written at create (`stream/writer.rs:172`) and a
  parent-directory sync at create (`stream/writer.rs:65` onward).
- `StreamOptions` (`stream.rs:88`), which carries only `ResourceLimits`.

Whether a native reader can resume a paged read exactly where a follow left
off, as `follow_blocks` does, was *not checked*.

Update: the native handles now have `snapshot_status`, `committed_len`,
`verify_all_with_progress` with cancellation, and `Page::resume`, a cursor
from which a paged read continues after `follow()` and returns only the
records it adopted. `follow_events` and `follow_blocks` are that pattern
(see [API Reference](../api-reference.md#following-a-writer-with-a-native-reader)).

### Open

| | Stream | Native (default open) |
|---|---|---|
| Reader | Reads the `VPUB` published end and starts there. It frames nothing unless the file has no published end, in which case it walks from the header (`stream/reader.rs:30`-`61`, `scan_root` at `stream/roots.rs:386`) | Bounds itself by the published end if present (`file/lifecycle.rs:515`), then loads through the newest usable anchor summary and frames from that anchor to the end (`file/scan/anchored.rs:6`, `:40`, `:79`). Falls back to a segment chain, then to a full scan |
| Writer | Resumes from the newest stream summary (`resume_from_anchor`, `stream/writer.rs:229`, `stream/roots.rs:257`), frames to the end, verifies marker links, and runs the verified `restore` driver (`stream/writer.rs:249`) | The same anchored load with writer intent (`file/lifecycle.rs:361`), then cuts an uncommitted tail (`file/lifecycle.rs:378`) |
| Framing I/O | One positional read per record header (`NativeStreamScanner::next_entry`, `file/scan.rs:372`) | Windowed reads |
| Recovery intent | n/a | A recover open never uses anchors (`file/scan/anchored.rs:53`) |

The cases in which a default native open still scans the whole file are
listed in `docs/design/open-without-full-scan.md`. One more belongs on that
list and is the subject of [gap 2](#gap-2-existing-stream-files): any file
whose anchors carry stream summaries.

### Resident memory

| | Stream | Native |
|---|---|---|
| Reader | Position state only | The read buffers of `ChunkCache::for_spec` (`file/record_read.rs:120`). No record directory when the open was anchored (`file/lifecycle.rs:545`); a directory is kept only when the file is short or has no usable anchor (`file/lifecycle.rs:573`) |
| Writer | A 5 MiB staging buffer and a 16,384-entry record table, allocated at create and open (`stream/writer.rs:145`, `stream/blocks.rs:160`-`168`); block tails sized by the declared block count (`stream/roots.rs:86`) | No directory (`ResidentIndex::none_retained_*`, `file/lifecycle.rs:98`, `:393`; `native_directory.rs:304` reserves no row when not retained). A record buffer allocated lazily on the first push (`file/lifecycle.rs:108`, `file/append.rs:277`) |

Native operations that need record positions without a directory walk the
file (`resident_directory` returns `WalkedRecords`, `file/directory.rs:529`,
`file/record_maps.rs:550`). That is the cost native already pays for its
bounded memory; it is unrelated to the stream handles, which have no such
operations.

### Append path

- Stream, single push: one prepared chunk per record
  (`stream/writer.rs:340`, `:377`), one positional write
  (`stream/permit.rs:59`, `:111`).
- Stream, batch push: records are staged into the open-time buffer and each
  full chunk is one positional write (`stream/writer.rs:303`).
- Native, single push: `write_user_record` (`file/mutation_permit.rs:50`)
  reaches `append_record_at_end` (`file/record_file.rs:291`): a record of at
  most 4,096 bytes is staged on the stack and written with one positional
  write (`file/record_file.rs:333`); a larger one is written as header,
  payload and footer.
- Native has no batch push (`file/append.rs` public list: `push`,
  `push_info`, `push_keyed`, `push_keyed_info`, `push_with_prev_key_info`,
  `delete`, `delete_info`, `delete_with_prev_key_info`, `push_op`,
  `write_metadata`).

System calls counted with `strace` for 16,384 records and a sync every 1,000
(17 syncs): stream single 16,428 `pwrite64` and 19 `fsync`; native single
16,390 and 18; stream batch 61 and 19.

### Publication and barriers

- Stream `sync` (`stream/writer.rs:431`, `:437`) runs the verified `commit`
  driver (`publication_protocol.rs:15`): append a sync marker
  (`stream/writer.rs:703`), one `sync_all` (`stream/writer.rs:447`), then a
  best-effort write of the marker's end into `VPUB`
  (`stream/writer.rs:458`). The marker carries the CRC-32 of every byte since
  the previous marker (`sync_marker.rs:1`-`29`). Readers see only what was
  published; a crash leaves exactly the prefix up to the last marker whose
  link verifies, whatever the format's integrity policy.
- Native `sync` on a format without transaction markers is one `sync_all`
  (`file/append.rs:672`, `:707`). `publish_visible_end` does nothing for such
  a format (`file/append/durability.rs:274`), and a native writer that opens a
  file with a `VPUB` block *withdraws* the published end
  (`file/append/durability.rs:241`-`256`): "a record is visible once written,
  so a native writer bounds no reader".
- Native with a transaction-marker policy publishes through commit markers
  and `VPUB`. With `single_barrier` this has the same shape as a stream sync:
  marker, one barrier, published end.

So the stream handles are, in effect, the `single_barrier` publication for
formats that declare no commit marker. `docs/design/one-publication.md` calls
them the third publication mechanism for that reason.

### Follow

- Stream (`stream/reader.rs:82`-`108`): reads `VPUB`; if the published end
  moved, frames the new records by header. A published end beyond the
  committed one resets the marker walk to it, so the link checksum of a
  published sync is not verified by a follower.
- Native (`file/follow.rs:219`): checks the file length, returns at once if
  nothing changed (`file/follow.rs:264`), otherwise resumes a record scan
  kept in a boxed `FollowScan` allocated at the first follow
  (`file/follow.rs:259`).

### Two things seen while measuring

Both are outside the question but touch the allocation rules:

- A stream `sync` makes one heap allocation (64 bytes peak, measured): the
  sync marker record is prepared in a fresh `Vec`
  (`prepare_stream_sync_record`, `file/scan/prepare.rs:282`).
- A native follow that advances makes 10 allocations (26 KiB peak, measured),
  and the first native push allocates the record buffer (131,184 bytes,
  measured).

## 2. Measurements

Machine: 4 virtual CPUs (Intel Xeon, 2.10 GHz), 15 GiB RAM, Linux 6.18, a
virtual machine. Filesystem: ext4 on a virtio disk, mounted
`relatime,discard,nobarrier`.

**`nobarrier` matters.** A storage barrier costs about 0.1 ms here. Every
number that includes a sync understates what a real device charges, and the
difference between one and two barriers cannot be seen on this machine. The
barrier counts above (from `strace`) are the portable result.

Method. One format for both families: `integrity: crc32`, no commit marker,
one variable block of a `u64` and a byte vector. Record sizes on disk: 100
bytes (20-byte payload) and 4,100 bytes (4,016-byte payload). Each file is
built by the handle family under test, synced about every 16 MiB, and ended
about 2 MiB past its newest anchor so that the part an open must frame is the
same at every size. Sizes are 0.25, 1 and 3.5 GiB (the brief's 4 GiB case was
reduced to stay under the 4 GiB data limit of this study). "Cold" drops the
file's pages with `posix_fadvise(DONTNEED)` before each run; it does not drop
filesystem metadata and is not a reboot. Open figures are medians of 5 cold
and 11 warm runs with the range in parentheses. Bytes and read calls come
from `/proc/self/io`; heap from a counting global allocator. Neither side was
tuned: defaults everywhere, native default open.

### Open on the handle's own file

Warm medians (range). The figures did not move with file size, so the three
sizes are given as one range of medians.

| | Stream | Native |
|---|---|---|
| Reader open, 100 B records | 7-11 µs; 9 reads, 142 B | 3.8-5.4 ms (3.5-8.7); 138-144 reads, 2.1 MB |
| Reader open, 4.1 KB records | 8-10 µs; 9 reads, 142 B | 0.23-0.31 ms (0.22-0.41); 135-138 reads, 2.1 MB |
| Reader open, cold, 100 B | 0.08-0.17 ms (0.07-0.47) | 4.9-9.5 ms (4.7-12.4) |
| Reader open, cold, 4.1 KB | 0.08-0.20 ms (0.06-0.44) | 1.5-1.6 ms (1.3-3.3) |
| Writer open, 100 B | 6.2-6.4 ms (6.0-6.6); 21-22 k reads, 0.7 MB | 3.2-3.3 ms (3.1-4.0); 138-144 reads, 2.1 MB |
| Writer open, 4.1 KB | 0.20 ms (0.19-1.0); 534 reads | 0.22-0.27 ms (0.20-0.35) |
| Writer open, cold, 100 B | 7.3-7.5 ms (6.7-10.3) | 4.2-4.9 ms (4.0-6.9) |

The native figures scale with the distance from the newest anchor to the end
of the file, which is at most the 4 MiB anchor spacing; at the worst tail
they would be about twice the above (*inferred*, not measured).

### Memory

| | Stream | Native |
|---|---|---|
| Heap held by an open reader | 176 B | 147.7 KB |
| Heap peak during reader open | 0.4 KB | 2.24 MB (100 B), 0.19-0.23 MB (4.1 KB) |
| Heap held by an open writer | 6.82 MB | 148 KB, plus 131 KB after the first push |
| Heap growth over a 512 MiB append | 0 | 131 KB (the record buffer, once) |
| Process peak RSS, 512 MiB append, single push | 3.2-3.3 MB | 3.5-3.6 MB |
| Process peak RSS, 512 MiB append, batch | 6.3-7.5 MB | n/a |

None of these grew with file size from 0.25 to 3.5 GiB.

### Append throughput

512 MiB of records per run, median of 5 runs (range), thousand records per
second. "Sync every" is in records; 0 means one sync at the end.

| Record | Sync every | Stream single | Native single | Stream batch |
|---|---|---|---|---|
| 100 B | 0 | 1,437 (1,388-1,446) | 1,354 (1,286-1,406) | 3,286 (3,242-3,467) |
| 100 B | 100,000 | 1,312 (1,227-1,378) | 1,256 (1,163-1,294) | 3,219 (2,906-3,240) |
| 100 B | 1,000 | 897 (868-934) | 853 (801-876) | 1,598 (1,410-1,639) |
| 4.1 KB | 0 | 240 (218-254) | 240 (217-266) | 299 (287-309) |
| 4.1 KB | 100,000 | 238 (218-242) | 239 (213-247) | 330 (284-352) |
| 4.1 KB | 1,000 | 158 (149-166) | 170 (151-175) | 226 (177-261) |

Single push: the two families are within 6 % at 100 B, with overlapping
ranges, and equal at 4.1 KB. Treat them as equal. Batch push is 2.4 times
the native single push at 100 B and 1.25 to 1.4 times at 4.1 KB. With a sync
every 1,000 records the ratio is 1.9 and 1.3; on a device with real barriers
the barrier would dominate that row and the ratio would shrink (*inferred*).

### Follow and small publications

Medians of 200 rounds (range). A round pushes 100 records one by one, syncs,
then follows once.

| | Stream | Native |
|---|---|---|
| Push 100 + sync, 100 B | 0.23-0.38 ms (0.20-2.5); 102 writes | 0.25-0.34 ms (0.18-2.2); 100 writes |
| Push 100 + sync, 4.1 KB | 1.06-1.19 ms (0.77-7.0) | 1.13-1.33 ms (0.63-21.7) |
| Follow after it, 100 B | 38-39 µs; 110 reads, 3.4 KB | 28-29 µs; 3 reads, 10 KB |
| Follow after it, 4.1 KB | 62-79 µs; 110 reads, 3.4 KB | 91-113 µs; 26 reads, 410 KB |
| Idle follow | about 1 µs; 1 read, 48 B | under 1 µs; no read |

The publish row is noisy (see the ranges) and shows no difference. A stream
follow reads record headers only; a native follow reads the appended bytes.

### Full read

One warm pass over every record, single run, on the same stream-written
file: the stream cursor against native paged reads.

| File | Stream cursor | Native pages |
|---|---|---|
| 0.31 GiB, 100 B | 2.88 s; 6.7 M reads | 0.70 s; 40 k reads |
| 1.0 GiB, 100 B | 8.14 s; 21.8 M reads | 2.12 s; 128 k reads |
| 3.5 GiB, 100 B | 27.8 s; 75.6 M reads | 7.28 s; 444 k reads |
| 0.26 GiB, 4.1 KB | 0.10 s | 0.08 s |
| 1.0 GiB, 4.1 KB | 0.35 s | 0.24 s |
| 3.5 GiB, 4.1 KB | 1.33 s | 0.90 s |

The stream cursor makes two read calls per record.

### Crossing families

This is what happens today to a stream file when a native handle opens it,
which is what every existing stream file would meet if the stream handles
were removed with nothing else changed.

| File | Native reader open, warm (cold) | Bytes read | Native writer open (1 run) | Stream reader open after that (1 run) |
|---|---|---|---|---|
| 0.31 GiB, 100 B | 1.16 s (1.49 s) | 0.85 GB | 0.78 s | 1.04 s |
| 1.0 GiB, 100 B | 3.30 s (3.75 s) | 2.77 GB | 2.50 s | 3.22 s |
| 3.5 GiB, 100 B | 12.5 s (15.0 s) | 9.59 GB | 9.30 s | 11.0 s |
| 0.26 GiB, 4.1 KB | 0.06 s (0.18 s) | 0.28 GB | 0.17 s | 0.05 s |
| 1.0 GiB, 4.1 KB | 0.28 s (0.68 s) | 1.12 GB | 0.70 s | 0.19 s |
| 3.5 GiB, 4.1 KB | 0.91 s (2.51 s) | 3.91 GB | 2.09 s | 0.57 s |

The native reader open of a stream file is a full scan: it reads 2.65 times
the file at 100 B, spills to a temporary file (143 to 1,621 write calls),
peaks at up to 4.4 MB of heap and keeps up to 2.2 MB. The last column is the reverse
damage: the native writer withdraws the published end, so the next stream
reader has no root and frames the file from the header, one read per record.

### Not measured

- Devices with real barriers; any filesystem other than ext4.
- A true cold start (dropped metadata, fresh process on a cold machine).
- Files above 3.5 GiB. The flat lines above are the evidence that open cost
  does not depend on size; nothing larger was run.
- Formats with block offset chains, keyed log blocks, compression, or
  transaction markers on the native side.
- Recovery opens after a crash, on either family.
- Concurrent writer and follower processes.

## 3. What closes each gap

### Gap 1: batch append

Status: closed after this note was written, without the staging buffer the
closer below asks for. The native writer got `push_batch`, which stages in a
buffer the caller passes, and `push_iter`, which stages in a buffer the
caller lends (`file/append_batch.rs`); the writer allocates none. Measured
with the same example, 512 MiB per run, one sync at the end, 4 MiB buffer,
median of 5 runs (range), thousand records per second: at 100 B, native
single 1,166 (1,133-1,299), native batch 2,641 (2,531-2,773), stream batch
3,121 (2,705-3,225); at 4.1 KB, 182 (174-209), 300 (286-341) and 323
(255-360). The rest of this section is the study as written.

Cause: one positional write per record on the native side against one per
chunk on the stream side.

Closer: a native `push_iter` that stages prepared records and writes each
chunk once, with the stream's `BatchOptions` and its `BatchAppendInfo` /
`BatchAppendError` results.

- On disk: no change.
- Compatibility: none needed; 0.13 readers see ordinary records.
- Allocation rules: this needs a staging buffer on the native writer. The
  stream writer's is 5 MiB plus a 16,384-entry table, allocated at open and
  bounded by constants, not by the file (`stream/blocks.rs:160`-`168`). On a
  native writer it is a new `Vec` in library code and **needs the
  maintainer's approval** under the repository rules. It also multiplies a
  native writer's held heap by about 45 (0.15 MB to 6.8 MB) for callers that
  never batch. Options: allocate it only for a writer opened with a batch
  option; or size it from a declared limit. A lazy allocation on first batch
  would break "after open they allocate nothing" (the existing lazy record
  buffer already does).
- Native bookkeeping per record that a chunk must still do: directory rows
  when a directory is retained (`file/mutation_permit.rs:216`), block tails,
  the keyed tail map, commit-policy accounting, and an anchor summary for
  every anchor the chunk crosses. The stream writer already solves the last
  one for its own summary (`ChunkAnchors`, `stream/roots.rs:438`-`517`); the
  native version writes the native summary
  (`WriterSummary`, `file/mutation_permit.rs:331`).
- Effect on index access, `blocks()`, `keyed_blocks()`, compaction, replace:
  none, provided the batch performs the same per-record bookkeeping.
- Verification: the rollback of a failed chunk write
  (`stream/permit.rs:137`, `:156`) and its fault-injection tests move with
  it; the mutation-permit contracts of the native writer gain one entry
  point. No Kani proof covers batch staging today (*not checked* beyond a
  search of the proof modules).
- Size: medium. *Inferred* 400 to 700 lines with tests, most of it the
  per-record bookkeeping inside a chunk.

Whether the native single push itself can be made cheaper was *not
measured*; the two single pushes are already equal.

### Gap 2: existing stream files

Update: existing stream files are now converted rather than opened natively:
`VarlitFile::convert_from_stream` copies a stream file's confirmed records into
a native file of a commit-marker format (see
[API Reference](../api-reference.md#converting-a-stream-file-into-a-native-file)).
The read-side closer below remains an option if converting is not wanted.

Cause: `AnchorSummary::decode` accepts only its own flag set
(`anchor.rs:629`), and a stream summary uses flag `0x0008`
(`anchor.rs:514`), so a native open treats every anchor of a stream file as
having no summary and falls through to the full scan. The comment at
`anchor.rs:509`-`513` states this as intended.

Closer: let the native anchored open read a stream summary. It holds a record
count before the anchor, the next sequence, and each tracked block's newest
record offset and sequence (`anchor.rs:516`-`560`): what the native open
needs (count, sequence high-water, tails; `anchor.rs:396`-`407`) except the
segment cursor.

- On disk: no change. Read-side only.
- Compatibility: existing stream files open in bounded time; 0.13 native
  readers keep full-scanning them as they do now.
- To check before relying on it: (a) whether the stream's `records_before`
  counts the same records as the native count (the stream tracks tails for
  declared blocks and three internal ids, `stream.rs:41`,
  `stream/roots.rs:86`; whether its count includes sync markers was *not
  checked*); (b) that tails are present only when the format keeps a block
  offset chain (`stream/roots.rs:87`), which is also the only case the
  native open needs them (*inferred*); (c) segment-chained formats: the
  stream scanner refuses segment records (`file/scan.rs:403`), so a stream
  file has none and no cursor is needed (*inferred*).
- Effect on index access and the rest: none; the open ends in the same state.
- Verification: the anchored-open decode path gains one accepted encoding;
  the damage fuzzers (`stream_damage`, `published_end_damage`,
  `native_arbitrary`) should run against the new path.
- Size: small. *Inferred* 100 to 200 lines with tests.

The better long-term form is one summary kind written by one writer. With one
handle family that follows by itself: new anchors carry the native summary,
and the stream summary is read-only legacy.

The reverse damage (a native writer withdrawing the published end) is closed
by gap 3, not here.

### Gap 3: publication at sync for formats without commit markers

Cause: this is a rule, not a cost. The stream handles give a format with
`commit: none` or `record_footer` durable-only visibility and exact
acknowledged-prefix recovery. The native handles give the same format
visible-once-written.

Closer: make the sync-marker publication a mode of the native handles.
Mechanically the parts exist: the native reader already bounds itself by a
published end (`file/lifecycle.rs:515`), the native writer already owns
`VPUB` for transaction-marker formats, and the `commit` / `restore` /
`follow` drivers are independent of the handle type
(`publication_protocol.rs:15`-`57`).

What has to be decided is how a file says which rule it is under. Today the
file does not say: the same format and the same bytes are one or the other
depending on which handle opened it, and a native writer opening a stream
file silently changes the rule by withdrawing the published end
(`file/append/durability.rs:255`). Two shapes:

- **A commit policy.** `commit: sync_marker` (name open) in the format. Clean
  and declared, but existing stream files were written under `none` or
  `record_footer` and their format declarations do not change by themselves.
- **A property of the file.** The presence of a live published end and sync
  markers selects the rule at open, and the writer keeps it. Existing files
  keep working without a declaration; the rule is then data, not format.

A combination is possible: a declared policy for new formats, and the file
property honoured for files that already have it.

- On disk: no new record kinds. A declared policy would add a policy value to
  the format declaration.
- Compatibility: a file written in this mode by 0.14 is, byte for byte, what
  a 0.13 stream writer produces (*inferred*, if the marker and `VPUB` writes
  are kept as they are), so 0.13 stream handles keep opening it.
- Native features under this mode: replace, rewrite and defragment change
  bytes that marker links have already checksummed. The marker module
  already leaves in-place matrix payloads out of a link for that reason
  (`sync_marker.rs:24`-`29`). The simplest rule is that the mode refuses what
  the stream handles refuse today, and widens later.
- Verification: this is where the weight is. The seven Kani proofs of
  `publication_protocol/proofs.rs` and five of `published_end/proofs.rs` are
  about the drivers and are unaffected. The binding check
  `scripts/check_publication_protocol.py` names the stream methods
  (`sync_with`, `follow_records`, `open_recovered`, lines 61-63 and 75-83)
  and must be re-pointed; `docs/verification/production-inventory.json` and
  `caller-contracts.json` list the stream files and callers and must be
  regenerated. No proof is lost if the three drivers keep exactly one
  production caller each.
- Size: large relative to the others. *Inferred* 600 to 1,000 lines moved or
  rewritten, plus the test migration in section 4.

### Gap 4: reader open in microseconds

Cause: a native open establishes the record count, the sequence high-water
and the block tails, so it frames from the newest anchor to the end. A stream
reader establishes none of them.

This gap is constant (at most one anchor spacing), not a scaling gap. Closing
it means deferring that framing until something asks for a count or a tail,
which changes when errors in the tail are reported. Recommendation: do not
close it in 0.14. It is inherent to what the native open promises. If a
caller needs a microsecond open, that is a lazy-open option, to be justified
by a use case; none was found in the repository's tests or benchmarks.

### Gaps that go the other way

Removing the stream handles removes: the per-record-syscall scanner and
cursor (`file/scan.rs:282`, `stream/blocks.rs:52`), 6.8 MB held per writer
for callers that push singly, the second summary kind, and the cross-family
full scans.

## 4. What merging looks like

### API

- `create_stream_writer`, `open_stream_writer`, `open_stream_reader` and the
  generated `<Fmt>StreamWriter` / `<Fmt>StreamReader` types
  (`crates/varlit-macros/src/modules/format_emit/high_cardinality.rs:81`,
  `:90`, `:99`) go. The native constructors and types stay
  (`format_emit.rs:543`-`790`).
- `push_<blocks>` (batch) moves to the native writer with gap 1.
- `StreamOptions` goes; its one field, resource limits, already has a native
  path through the lazy opens (*not checked* for every constructor).
- `snapshot_status`, `verify_all_with_progress`, `follow_events` and
  `follow_blocks` need native equivalents or a decision to drop them.
  `<blocks>_cursor` is replaced by the native paged reads, which measured
  faster.
- Callers that relied on durable-only visibility select the mode of gap 3.

A softer 0.14 is possible: keep the three stream constructors for one
release as deprecated wrappers that open a native handle in the sync-marker
mode. That only works once gap 3 exists, so it costs nothing extra.

### Existing stream files

They must keep opening, in bounded time, with the same visible prefix. That
needs gap 2 (bounded open) and gap 3 (the reader keeps honouring the
published end and the writer keeps publishing it instead of withdrawing it).
Without gap 3, the first native writer to touch a stream file changes what
its readers may see.

### The sync marker as a commit policy

Yes, in substance it already is one: marker, one barrier, published end, and
a recovery rule. See gap 3 for the two ways to name it.

### Where the stream material goes

- `sync_marker.rs`, the roots and recovery code of `stream/roots.rs`, and
  the publication drivers stay, owned by the native handles.
- `stream/writer.rs`, `stream/reader.rs`, `stream/blocks.rs`,
  `stream/permit.rs` and `NativeStreamScanner` go or shrink to what the mode
  needs. The stream sources are about 2,500 lines without tests; the macro
  module is 305.
- `stream/tests.rs` (22 tests), the integration suites that use the stream
  API (`scalable_qualification`, `scalable_reader_follow`,
  `scalable_reader_management`, `scalable_crash_faults`, `scalable_identity`,
  `stream_append_perf_contract`, `publication_failure_results`, and stream
  cases in `immediate_policy`, `validation_coverage`, `generated_from_inner`,
  `single_writer_lock`, `compression_stream`, `device_flush`,
  `read_allocations`), the UI tests, `scripts/qualify_scalable.py`,
  `scripts/load_scalable.py` and `examples/scalable_load.rs` are re-pointed
  at the native handles in the mode. They test the publication rule and its
  crash behaviour, which survive; they should not be deleted with the
  handles.
- Fuzz targets `stream_damage`, `stream_state_machine` and
  `published_end_damage` keep their corpora and drive the native handles.
- A fixture of files written by 0.13 stream writers is needed, opened by the
  0.14 native handles in tests.

## 5. Interactions

### One publication (#85)

`docs/design/one-publication.md` asks, as its open question 1, whether the
stream handles must join the single publication. If the stream handles
become a publication mode of the native handles, the question changes shape:
a file has one publication, and it is either the ring's commit (formats with
matrix or keyed storage; that note's Option A) or the sync marker (formats
without a ring and without commit markers) or the transaction marker. The
stream mode keeps refusing ring formats, so the two never meet in one file.
This study does not depend on #85 landing first, and #85 gets simpler if the
third mechanism is no longer a separate handle family. The ordering risk is
that both touch `open_published_end` and `publish_visible_end`
(`file/append/durability.rs:241`, `:274`).

### Hash chain (#99)

Could the sync marker chain be the hash chain with a cryptographic hash? Not
as it stands, for four reasons read from the code and from
`docs/design/log-hash-chain.md`:

- A sync marker is not chained. Its payload names where its link starts, the
  link's length and a CRC-32 (`sync_marker.rs:40`-`95`); it carries no digest
  of the previous marker. Each link stands alone.
- It covers physical bytes, headers and footers included, and leaves out
  in-place payloads. The #99 proposal covers user records and survives
  operations that move bytes.
- Followers do not verify a link that was published
  (`stream/reader.rs:82`-`108`); only a recovery walk does.
- Verifying a link allocates a 256 KiB buffer per verification
  (`sync_marker.rs:154` onward), which a chain verified on every follow could
  not keep.

What they share is position: both are one record per publication, written
just before the barrier. So the two can share the *slot* (one record per
publication carrying both a physical link checksum and a chained digest, as a
version 2 of the marker) without being the same check. Whether that is worth
it over two records is open question 5 below, and it only arises for files in
the sync-marker mode; #99 also has to serve transaction-marker formats.

### Per-block keyed placement (`keyed_storage = log`)

The stream handles refuse any format with keyed storage
(`stream/roots.rs:9`). Keyed blocks placed in the log are native-only, with
the native keyed tail map (`file/append.rs:91`, built from a kept directory
at `:137` or a block-chain walk at `:147`). Folding the stream handles in
neither helps nor blocks that work. One point of contact: a batch push of
keyed log blocks must update the tail map per record, which the stream batch
avoids by refusing keyed pushes without a caller-supplied link
(`stream/writer.rs:298`). The native batch should start with the same
restriction.

## Verdict

**Feasible in 0.14**, under these conditions:

1. The maintainer approves an open-time staging buffer on the native writer
   (gap 1), or accepts 0.14 without a batch push on the merged handle (a
   measured 2.4 times regression for small-record batch callers).
2. The maintainer decides how a file selects the sync-marker rule (gap 3).
3. Existing stream files are covered by a fixture before any handle is
   removed (gaps 2 and 3).

Evidence for "feasible": after the 0.13 anchored open the native handles are
flat in file size for open time and memory, equal on per-record append, and
faster on full reads. No on-disk change is needed for any of the three
closers. Nothing the stream handles do is impossible for the native handles;
the remaining differences are one missing method, one unread summary and one
unnamed rule.

Evidence against "trivial": the stream handles are not only a performance
path. They carry a publication rule with its own recovery, twelve Kani
proofs' production bindings, three fuzz targets and the scalable
qualification suites. That material moves; it is not deleted.

If condition 2 cannot be settled in the 0.14 window, the fallback is
"feasible, not in 0.14": land gaps 1 and 2 (both additive, both useful on
their own), keep the stream handles, remove them in the next breaking
release.

### Staged plan

Each step is independently shippable and leaves the tree releasable.

1. **Native reads stream summaries** (gap 2). Tests: a stream-written file
   opens natively with bounded reads; damage fuzzing on the new decode.
   Measure with `stream_native_gap open stream ...` (the
   `native_reader_on_stream_file` rows must fall to the native rows).
2. **Native batch push** (gap 1), after approval of the buffer. Tests: the
   `stream_append_perf_contract` cases against the native writer; rollback
   fault injection. Measure with `stream_native_gap append`.
3. **Sync-marker mode on the native handles** (gap 3): reader honours and
   writer maintains the published end and markers; recovery through the
   `restore` driver. Re-point `check_publication_protocol.py` and regenerate
   the inventories. Port `stream/tests.rs`, the scalable suites and the three
   fuzz targets. Add the 0.13 fixture.
4. **Native equivalents of the stream-only reader API**
   (`snapshot_status`, progress and cancel on verify, events), or a recorded
   decision to drop each.
5. **Remove the stream handles and the macro wrappers** (or deprecate for one
   release as wrappers over step 3), delete `NativeStreamScanner`, the
   cursor, and the stream summary writer. Update `docs/spec.md`,
   `docs/how-it-works.md`, `docs/api-reference.md`, `docs/scalable-io.md`,
   `docs/benchmarks.md`.

Steps 1 and 2 have no dependency on each other. Step 3 depends on neither
but should follow step 1 so that the fixture opens in bounded time.

### Risks

- **Silent change of meaning.** A caller moved from a stream handle to a
  default native handle without the mode gets visible-once-written. The
  migration must make the mode impossible to lose for an existing file.
- **Verification drift.** The binding check and inventories are keyed to
  file and method names; a move that is not mirrored there fails CI at best
  and weakens the binding at worst.
- **Memory for non-batch callers**, if the staging buffer is unconditional.
- **Barrier costs were not observable here.** The claim that publication
  costs are equal rests on system-call counts, not on times.
- **Count semantics of the stream summary** (gap 2, item a) are unverified.
  If the counts differ, step 1 needs a translation or a bounded re-count.
- **Overlap with #85** in the published-end code.

## Open questions for the maintainer

1. Is a staging buffer allocated at native writer open acceptable, and under
   what condition: always, only for a writer opened for batching, or sized
   from a declared limit?
2. How does a file select the sync-marker rule: a declared commit policy, a
   property of the file, or both?
3. Should a native writer still be allowed to withdraw a published end and
   turn a sync-marker file into a visible-once-written file? If so, by what
   explicit call?
4. Which of `snapshot_status`, `verify_all_with_progress`, `follow_events`,
   `follow_blocks`, the creation nonce and the create-time parent sync are
   kept on the native handles?
5. For #99: one record per publication carrying both the physical link
   checksum and a chained digest, or two records?
6. Under the sync-marker mode, are replace, rewrite and defragment refused
   (as the stream handles refuse them today) or made to re-seal the links?
7. Is a microsecond reader open (gap 4) wanted by any user? If not, it is
   closed as inherent.
8. Removal in 0.14 outright, or deprecated wrappers for one release?
9. Should the two allocation findings (one allocation per stream sync, ten
   per advancing native follow, the lazy native record buffer) be filed
   separately? They are independent of this study.

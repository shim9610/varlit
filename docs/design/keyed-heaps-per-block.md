# Tuning keyed storage per block type

Status: proposal for review (issue #87). The per-block placement it
recommends merging is in 0.14 (`keyed_storage = log | in_place` per block,
#97); none of the per-type tuning below (A, B or C) is implemented. Written
2026-12-10 against `design/keyed-heaps-per-block` at `94075ac`, which already
holds the per-block placement work (`28f33c5`).

How to read the evidence in this note:

- A `path:line` reference means the claim was checked by reading that code on
  this branch. No test, build or benchmark was run for this note.
- *Inferred* marks a conclusion drawn from the code that was not checked
  directly. *Estimate* marks a size or cost that was not measured.
- Statements about 0.13.1 were checked against the release commit `2432580`.
- Every measurement is quoted from `docs/benchmarks.md` or from #73. This
  note adds none.

## Problem

Issue #87 asks for two things: to place a keyed block type somewhere other
than the format's keyed storage, and to "tune a block type separately". The
branch delivers the first: `keyed_storage = log | in_place` per block
(`KeyedPlacement`, `format/descriptors.rs:45`). It does not deliver the
second. Every block type placed in keyed storage shares one heap, and
`free_space`, `change_budget` and the ring stay the format's
([author guide](../format-author-guide.md#placement-per-block),
[known limitations](../known-limitations.md)).

This note answers what a design with per-type tuning would look like, so that
the maintainer can decide whether the placement-only work may merge as it is.
The short answer is in [Recommendation](#recommendation).

## Today

### One heap, one tree per type

Keyed storage is one metadata record (`VKMT`, version 7,
`keyed_heap/mod.rs:39` to `mod.rs:55`) and blocks of 4 KiB pages:

| Part | Bytes | Changed |
| --- | --- | --- |
| Fixed: magic, version, free-space ratio, creation id, ring place, change budget, CRC | 64 | written once at create (`mod.rs:146`) |
| Overflow list head of the ring | 8 | through the ring |
| State: keys, record bytes, pages, free list head, tail and length, the block being carved, page counts by kind; four reserved words | 128 | through the ring (`mod.rs:198`, `heap.rs:370`) |
| Roots: 64 slots of block id, height, root page | 1024 | through the ring (`mod.rs:287`, `heap.rs:374`) |

A key is stored without its block id; the slot of its type names the tree
(`heap.rs:297`). Every tree takes its pages from the same place: the heap's
one free list, oldest first, then the one block being carved, then a new
block (`heap/pages.rs:152` to `pages.rs:220`). A page freed by any tree is
taken by the next allocation of any tree. So the trees are separate only in
their roots; their pages are interleaved in allocation order, and the space
counters are sums over all types.

Readers follow page offsets from a root. A reader loads the state with the
roots, keeps it and only hands it out for statistics
(`keyed_heap/reader.rs:81`, `reader.rs:88`, `reader.rs:110`); a scan bounds
itself by the file's length, not by the page counts (`keyed_heap/tree.rs:812`).
So which block or free list a page came from never matters to a reader.

### What each setting acts on

| Setting | Where it lives | Where it is enforced | Acts per |
| --- | --- | --- | --- |
| `free_space` (1 to 5 %) | `KeyedStorage` (`format/storage.rs:67`); metadata bytes 6..8 (`mod.rs:150`); folded into the schema hash (`format/spec_schema.rs:178`) | Range-checked at create and open (`mod.rs:128`, `mod.rs:180`). **Read by no write path** (see below) | nothing today |
| `change_budget` (1 MiB to 1 TiB, default 64 MiB) | `KeyedStorage` (`format/storage.rs:71`); metadata bytes 40..48 (`mod.rs:154`); not in the schema hash | `KeyedHeap::after_change` ends the round when the bytes written since the last publication reach it (`heap.rs:436` to `heap.rs:445`). Not applied when the ring is the matrix's (`heap.rs:438`) | ring publication |
| `ring_bytes` (default 2 MiB keyed alone, `mod.rs:95`; matrix default otherwise, `matrix_tiles/api.rs:380`) | `FormatSpec` (`format.rs:140`); the ring's place and length in the metadata (`mod.rs:152`) | `RingStore::create` (`matrix_tiles/ring_store.rs:483`); against the record limit in `format/spec_validation.rs:277` | ring |
| `ring_growth` (default 12 %) | `FormatSpec` only (`format.rs:146`); not stored | `RingStore::max_segments` (`ring_store.rs:721`) | ring, per writer handle |
| Checkpoint trigger | no setting | After a publication, when published frames fill half of what the ring may grow to, everything is put in place in one pass (`heap.rs:395`, `ring_store.rs:732`) | ring |
| Round end on a full ring | no setting | `heap.rs:440`, `ring_store/staging.rs:64` | ring |
| Record payload limit (`max_record_payload_len`) | `ReadLimits` in the spec; not stored | The longest keyed value a writer stores and a reader accepts (`file/keyed_access.rs:1157`, `keyed_access.rs:1179`); the read buffer reserved at open (`keyed_access.rs:1192`); the largest page block (`heap/pages.rs:205`, `mod.rs:87`) and the ring record (`spec_validation.rs:277`) | value; handle; page space; ring |
| Page size | constant 4096 (`keyed_heap/node.rs:31`, `mod.rs:58`); implied by the metadata version | every page buffer is a `[u8; 4096]` | page space (any free page serves any tree) |
| Bytes of a record kept in its leaf (1024, then 256 plus whole overflow pages) | constants (`keyed_heap/tree.rs:24` to `tree.rs:27`) | chosen at put (`heap.rs:689`); a reader recomputes it from the lengths and refuses a cell laid out otherwise (`tree.rs:519` to `tree.rs:532`) | layout |
| Leaf fill | no setting | A full leaf first shifts cells to a sibling, else splits at half its used bytes; a key past the leaf's last starts a new page, so keys put in order leave full pages (`heap/rebalance.rs:21`, `rebalance.rs:208`, `rebalance.rs:631`). A leaf under a quarter full merges (`heap.rs:746`). The limit is `Tuning::node_bytes`, which only tests lower (`heap.rs:72`) | page operation, so per tree if wanted |
| Block growth (16 pages, doubling, up to the larger of 1 MiB and an eighth of the pages held, 16 MiB at most) | constants (`mod.rs:65` to `mod.rs:81`) | `carve` (`pages.rs:201`) | page space |
| Batch order (default 16 384 entries) | `KeyedStorage` (`format/storage.rs:75`); not stored | buffer reserved at open (`keyed_access.rs:42`) | writer handle |
| Writer page buffers (64 pages and a scratch page) | constants (`keyed_heap/nodes.rs:18`) | allocated at open (`nodes.rs:77`) | writer handle, shared by all trees |
| Reader page cache (512 pages) | constants (`keyed_heap/cache.rs:16`) | allocated at open (`cache.rs:39`) | reader handle, shared by all trees |
| 64 keyed block types | the roots array (`mod.rs:54`) | `format/spec_validation.rs:268`, `heap.rs:312` | metadata record |

### `free_space` does nothing

The version 5 B-tree gave up the strict free-space ratio
([bounded keyed storage](bounded-keyed-storage.md#the-b-tree-of-4-kib-pages-version-5),
the "Space" item). The code agrees: `ratio_permille` is validated, encoded
and decoded in `keyed_heap/mod.rs` and passed to `Fixed::new` at create
(`heap.rs:144`, `heap.rs:162`), and a search of `crates/varlit-core/src`
finds no other reader of it. `fixed.budget`, `fixed.ring` and
`fixed.creation` are the only fields of the fixed part that code reads
(`heap.rs:439`, `heap.rs:192`, `reader.rs:55`).

The documentation says otherwise: "5 % free space per page"
(`docs/format-author-guide.md:193`) and "free space allowed in the heap
before the writer compacts" (`format/storage.rs:65`). The setting still changes the
schema hash, so two formats that differ only in it refuse each other's files
although the files are laid out identically.

This matters here because `free_space` is the setting a reader of #87 would
most expect to tune per block type, and there is nothing to tune.

## Which tunings need separate page spaces

**Per ring, whatever the heaps are.** `change_budget`, `ring_bytes`,
`ring_growth`, the checkpoint trigger and how far a reader may fall behind. A
round ends by publishing the ring, and a publication carries everything
staged by every engine on it (`ring_store.rs:608`). A per-type budget could
only be accounted per type and then end the same shared round. Giving a type
its own budget, ring or checkpoint means giving it its own ring, and two
rings cannot commit together without a commit record over both. That would
undo the single publication this file format is built on, so no option below
offers it.

**Per tree, inside the one heap, with no on-disk change.**

- Leaf fill: how full a split leaves a page, for keys put in order and for
  splits in the middle, and the merge threshold. The writer already takes the
  limit from a value chosen at open (`Tuning::node_bytes`).
- The longest value of a type: a check at encode and at read against a
  per-type limit instead of the format's. The buffer reserved at open stays
  sized by the largest.
- A share of the writer's page buffers or the reader's cache per type. This
  changes memory at open only.

**Needing a change to the layout, but not a second page space.** The bytes of
a record kept in its leaf: a reader recomputes them, so a per-type threshold
must be recorded and old readers must refuse the file.

**Needing separate page spaces.**

- Locality: one type's pages contiguous in the file instead of interleaved
  with the others'.
- Space accounted and reclaimed per type: keys, bytes, pages and free pages
  of one type, and one type's deletions not feeding another's growth.
- A different page size per type. The free list hands any page to any tree,
  so one page space has one page size.

## Options

All options keep one ring and one publication. The ring knows byte ranges,
not their meaning (`ring_store.rs:1`), so whatever stages ranges before the
commit frame is committed with it.

### A. Per-tree tuning inside the one heap

A keyed block declares its own leaf fill, and optionally a value limit:

```rust
variable Particles(id = 2, key = [cell], keyed_storage = in_place(fill = 80%)) { .. }
```

The writer applies the declared fill when it splits a leaf of that tree and
the format's default otherwise.

- **On disk.** Nothing. Like `batch_order` and `ring_growth`, the setting is
  the writer's and is not stored or hashed.
- **0.13.x files and readers.** Files open unchanged. A file written with a
  per-type fill is an ordinary version 7 file: 0.13.x reads it, and a 0.13.x
  writer continues it with its own split rule.
- **Ring, publication, checkpoint.** Unchanged. A lower fill spreads the same
  records over more pages and should split less often when values grow;
  whether a publication then stages fewer or more pages is not known
  ([what to measure](#what-to-measure)).
- **Free space and growth.** A fill of `f` on ordered loads costs up to
  `1/f` of the leaf bytes. Nothing else changes.
- **64 types.** Unchanged.
- **Readers and snapshots.** Unchanged.
- **Memory at open.** One inline array in `KeyedHeap`, an entry per root
  slot (64 entries of a few bytes), filled from the spec. No heap container.
- **Verification.** The Kani harnesses cover the page layout, the entry
  search, separators, varints, the leaf-or-overflow split of a record, scan
  fuel and chain freeing (`verification/keyed_heap.rs:14` to
  `keyed_heap.rs:346`); none covers the split point or the merge threshold,
  so none changes. The source digests of `heap.rs` and `rebalance.rs` in
  `docs/verification/production-inventory.json` and the `put_near` entries of
  `caller-contracts.json` are re-recorded. The consistency checks of the
  native tests and the model fuzz target (`fuzz/fuzz_targets/keyed_storage_model.rs`)
  must run with mixed fills.
- **Size.** *Estimate:* 200 to 400 lines in the core and the macro, plus
  tests and documentation.

What A does not give: anything in the "separate page spaces" list.

### B. Several heaps in one file, one ring

Each heap is a metadata record of its own with its own state, roots, page
blocks and free list. A block type names its heap. All heaps stage into the
one `RingStore`. The code already runs a heap on a ring it does not own
(`KeyedHeap::create_on`, `open_on`, `heap.rs:155`, `heap.rs:200`).

- **On disk.** More `VKMT` records and a way to find them. Today the one
  record is the first record of the log, or the matrix metadata names it in
  one field (`keyed_access.rs:229`). A directory of heaps is needed in both
  cases. The directory must not be invisible to 0.13.1: its fixed part has
  unchecked spare bytes (`mod.rs:146`, bytes 48..56), and a chain hidden
  there would let a 0.13.1 writer open the file, see one heap and create
  trees in it for types that live in another. So a file with more than one
  heap carries metadata version 8.
- **0.13.x files and readers.** Version 7 files open unchanged, as a file
  with one heap. A 0.13.1 handle given a version 8 file fails with
  `StorageVersionMismatch` (`mod.rs:170`, the same check at `2432580`). The
  heap assignment is also folded into the schema hash, as the log placement
  is (`spec_schema.rs:225`).
- **Ring and publication.** Atomicity across heaps holds: each heap stages
  its pages, state and roots (`heap.rs:364`), the ring is published once, and
  each heap accounts the publication (`heap.rs:383`), which is what a keyed
  heap and a matrix already do (`keyed_access.rs:1076`). A heap on a shared
  ring ends no round by itself (`heap.rs:438`), so either every publication
  waits for `sync` and large loads stream past the ring, or a coordinator
  above the heaps owns the round. The change budget then belongs to the
  coordinator, that is, to the ring.
- **Checkpoint.** Unchanged in what it writes. Every heap starts its own
  block sequence at 16 pages (`mod.rs:65`), and a generation that appended a
  record pays a second barrier (`ring_store.rs:606`, `ring_store.rs:627`), so
  a young file with several heaps pays that barrier more often. *Inferred.*
- **Free space and growth.** Each heap grows and reuses alone. Pages freed in
  one heap cannot serve another, where today "pages freed by deleting most
  keys stay in the file, for new keys to take" whatever their type
  (`heap.rs:27`). The bound "disk follows information" becomes a bound per
  heap. Each heap also carries its own unused tail of the block being carved.
- **64 types.** Per heap, so more than 64 in a file would be possible. A
  heap per type wastes 63 root slots of each record (1 KiB).
- **Readers and snapshots.** One `KeyedReader` per heap on one `RingReader`,
  each reloading its state and roots when the reader follows
  (`reader.rs:81`). All show one generation, as keyed storage and a matrix do
  today.
- **Memory at open.** Per heap, unless the pools are moved out of the heap
  and shared: a writer's 64 page buffers and scratch page (260 KiB,
  `nodes.rs:90`), a reader's page cache (2 MiB and its tags, `cache.rs:39`),
  and inline state and roots (about 2 KiB twice). With a heap per type and 64
  types that is 16.6 MiB per writer and 128 MiB per reader, so B needs either
  shared pools (a refactor of `Nodes` and `PageCache`) or a small declared
  maximum of heaps. The heaps themselves need a container allocated at open
  (`Box<[KeyedHeap]>` sized by the declared heaps) or a fixed inline array.
  Each of these is a new heap allocation in library code and needs the
  maintainer's approval under `AGENTS.md`.
- **Verification.** Page-level Kani harnesses unchanged. New: a harness for
  the directory's decode; crash tests at every write for a publication over
  several heaps; the allocation tests
  (`crates/varlit/tests/write_allocations.rs:183`,
  `read_allocations.rs:535`) for several heaps; both keyed fuzz targets with
  several heaps; the caller and state-transition inventories re-recorded,
  since `file/keyed_access.rs` (1,246 lines, written around one
  `KeyedEngine`) routes every call by block type.
- **Size.** *Estimate:* 2,000 to 3,000 lines with tests, and a format
  version.

What B gives beyond A: the "separate page spaces" list, with a different page
size still a separate and larger piece of work (below).

### C. Allocation groups inside one heap

The observation under [Today](#one-heap-one-tree-per-type) is that readers do
not care where a page came from. Separate page spaces are therefore writer
allocator state, not separate storages. C keeps one metadata record, one set
of roots, one reader and one pair of page pools, and divides only the
allocator: a small fixed number of **groups**, each with its own free list
and its own block being carved. A block type names its group; a tree's
leaves, interior pages and overflow pages come from its group.

- **On disk.** Metadata version 8: per group the six allocator words the
  state holds today (free list head, tail and length; block place, pages and
  used, `mod.rs:204` to `mod.rs:212`) and the page counts, and a group number
  per root slot. Eight groups add about 640 bytes to the record, staged
  through the ring like the state. The four reserved state words are not
  enough, and 0.13.1 refuses a state whose reserved words are not zero as
  corrupt (`mod.rs:269`), so a version step is required either way. Page
  blocks, tree pages and overflow pages are unchanged.
- **0.13.x files and readers.** As B: version 7 files open unchanged, as one
  group; 0.13.1 refuses a version 8 file with `StorageVersionMismatch`. A
  format that declares no groups keeps writing version 7.
- **Ring, publication, checkpoint.** One heap, so nothing changes in who
  ends a round or who publishes. The second-barrier remark of B applies per
  group.
- **Free space and growth.** Per group, as B per heap, with one difference: a
  group whose list is empty can take another group's free pages before the
  file grows, because all pages belong to one heap. That keeps the file's
  bound as it is today at the cost of locality wearing off; whether to borrow
  is a policy to decide.
- **64 types.** Unchanged.
- **Readers and snapshots.** Unchanged, except statistics per group.
- **Memory at open.** Unchanged pools. The group table is inline in the
  state (a fixed array). No new heap container.
- **Verification.** As A, plus: the state decode's invariant "leaves plus
  interiors plus overflow plus free equals pages" (`mod.rs:273`) becomes one
  per group; crash tests for a page moving between groups if borrowing is
  allowed; fuzz targets with several groups.
- **Size.** *Estimate:* 600 to 1,000 lines with tests, and a format version.

C gives what B gives except more than 64 types and fully independent
metadata, for a third of the work and no memory at open.

### A page size per type

Under B or C a page size per heap or group is possible in principle. In
practice the page size is a compile-time constant behind every stack buffer
(`heap.rs:482`, `pages.rs:65`), the node layout (`node.rs:31`, `node.rs:140`)
and the bounded arrays of the Kani harnesses (`verification/keyed_heap.rs:132`
to `keyed_heap.rs:166`). Making it a run-time value is larger than B and
re-proves the page harnesses for each size. It is not proposed.

### Comparison

| | A: per tree | B: several heaps | C: groups |
| --- | --- | --- | --- |
| Leaf fill, value limit per type | yes | yes | yes |
| Locality, space per type | no | yes | yes |
| Budget, ring, checkpoint per type | no | no | no |
| On-disk change | none | metadata version 8, a directory | metadata version 8 |
| 0.13.1 on a new file | reads and writes it | refuses it | refuses it |
| Memory at open | 64 small inline entries | per heap, or shared pools; a container of heaps | inline group table |
| Free pages shared across types | yes | no | by policy |
| *Estimated* size | 200 to 400 lines | 2,000 to 3,000 | 600 to 1,000 |

### One publication and #73

[One publication](one-publication.md) proposes that the ring's commit frame
also names the log end. All three options stage into the same ring before
the same commit frame, so a joint commit covers them without change. Three
points of contact, none settled here:

- That note asks whether keyed rounds may stop ending on their own in a
  joint file (its open question 10). Under A and C that is one switch on the
  one heap, as today; under B it is the coordinator.
- It proposes a ring header version and asks whether old readers should be
  refused by a version in the metadata record instead (its open question 6).
  B and C need metadata version 8. If both designs go ahead, one version step
  should carry both.
- Its row 5 (a commit marker written when staging appends a page block)
  happens once per appended block. B and C append more blocks early in a
  file's life.

For #73 the measured cost of a checkpoint is per page written, not per
checkpoint. No option changes how many pages a change dirties, except A's
fill through the number of splits, in a direction that must be measured. B
and C might make the pages a checkpoint flushes less scattered; nothing
measured supports or refutes that.

## How this composes with per-block placement

Placement answers "which engine holds this type's records": keyed storage or
the log. It changes the generated methods and the schema hash
(`spec_schema.rs:225`). Tuning answers "how, inside keyed storage", and under
A changes neither.

- **DSL.** `keyed_storage = log | in_place` on a block survives unchanged.
  Per-type settings extend it the way the format-level declaration already
  takes them (`in_place(free_space = .., change_budget = ..)`,
  `varlit-macros/src/modules/format_parse/validation.rs:369`):
  `keyed_storage = in_place(fill = 80%)`, and under C
  `in_place(group = hot)`. A bare `in_place` keeps its meaning.
- **API.** `KeyedPlacement` stays a pure placement. Settings go beside it on
  `BlockIdentity` (a `with_keyed_tuning` next to `with_keyed_placement`,
  `descriptors.rs:93`), not inside the `InPlace` variant: giving an existing
  unit variant fields would break callers that match on it, `non_exhaustive`
  or not. `FormatSpec::keyed_block_in_place` (`format/spec_getters.rs:141`)
  stays true for a type in any group or heap.
- **Schema hash.** The `keyed-placement-log-v1` marker is fixed once
  released. No option needs it to change.

Merging the placement-only work now blocks none of A, B or C. It constrains
one thing: if the maintainer would rather have `KeyedPlacement::InPlace`
carry its settings, that must be decided before the enum is released
([open question 4](#open-questions-for-the-maintainer)). The sentences "there
is one keyed storage per format" in the guide and the limitations stay true
under A and C.

## Recommendation

1. **Merge the placement-only work.** It is the part of #87 with a clear
   meaning, and nothing here depends on changing it.
2. **Settle `free_space` first.** It is documented, hashed and inert. Either
   say so and deprecate it, or give it the meaning the guide already states
   (slack left in a page). Adding per-type settings beside a format-level
   setting that does nothing would be confusing.
3. **Do not build B.** Everything it offers over A, C offers for less work,
   no memory at open and no directory of storages. Its one extra, more than
   64 types, has not been asked for.
4. **Build A only after a measurement shows a gain**, and C only after a
   measurement shows that locality or per-type space matters. Neither has
   evidence today.
5. **Say in the documentation that budget, ring and checkpoint are per file
   by construction**, so that the issue's "tune a block type separately" is
   not read as a promise of them.

### Stages

| Stage | Release | Content |
| --- | --- | --- |
| 0 | 0.14 | Merge placement. Correct the guide and `KeyedStorage` docs about `free_space`. State what is per ring |
| 1 | 0.14 | The measurements below, with a throwaway fill constant; no API |
| 2 | 0.14 if stage 1 shows a gain, else dropped | A: leaf fill per block type, format default, optional per-type value limit. No format change |
| 3 | later, with the next metadata version | C: allocation groups, per-group statistics. Decided together with the version step of one-publication |
| not planned | | B; a page size per type; any second ring |

### What to measure

No scenario in `tools/format-bench` shows a need for per-type tuning today.
Three scenarios declare two keyed block types in one keyed storage:
`oltp-sparse` (`Account` and `RowBranch`, `tools/format-bench/src/oltp/vl_keyed.rs:19`),
and `sim` in both forms (`Particles` and `Obj` beside a matrix,
`sim/vl.rs:52`; `Row` and `RowObj` alone, `sim/vl.rs:83`). None varies a
setting per type, none reports a cost per type, and no full-size scaling
study has been run (`docs/benchmarks.md`, "Scaling study").

For A, on one machine, interleaved, at least three runs each:

- `sim` with the `keyed` candidates and with `FB_OBJECTS`: its records
  change length every step after an ordered load that leaves full leaves.
  Fill 100 (today), 90 and 75 for the growing type only. Steps a second,
  publish p99, file growth during steps and file size, and from
  `StorageStats` the splits, shifts, checkpoints and ring frames per step.
- `oltp-sparse`: load time, file size, transfers and cold point reads at the
  same fills, as the guard that a lower fill does not cost reads.

A is worth building if `sim` gains beyond the run-to-run spread without
`oltp-sparse` losing; a single format-wide fill would then be tried first,
and the per-type form kept only if the two types want different values.

For C: `oltp-sparse` branch sums, which scan `RowBranch` and are behind
SQLite (0.159 s against 0.056 s, Linux 10 GB, `docs/benchmarks.md`), with
pages loaded and device bytes read per sum, comparing a file loaded type by
type (pages already contiguous) with one loaded interleaved. If the two do
not differ, locality is not the cause and C has no case.

A scenario built for this question, one ordered append-mostly type beside
one randomly updated type with growing values, would be more telling than
either. It does not exist.

## Open questions for the maintainer

1. What should `free_space` become: removed from the documentation and
   deprecated, or implemented as page slack? It cannot leave the schema hash
   without changing the hash of every 0.13 keyed format.
2. Does "tune a block type separately" in #87 name a concrete need (a
   workload, a file), or was it written as a possibility? The answer decides
   whether stages 1 and 2 are worth their time.
3. May the documentation say that change budget, ring size, ring growth and
   checkpoints are per file by construction and will not become per type?
4. Should `KeyedPlacement` stay a pure placement with settings beside it on
   `BlockIdentity`, as proposed, or should `InPlace` carry its settings? This
   is the only point that must be decided before the placement work is
   released.
5. If A is built, is a per-type setting that is not stored in the file and
   not hashed acceptable (two builds with different fills write the same
   file differently, as with `batch_order`)?
6. If C is built, may a group take another group's free pages before the
   file grows, or must groups stay strictly apart at the cost of the file's
   space bound becoming per group?
7. Is it acceptable that 0.13 handles refuse files that declare groups
   (`StorageVersionMismatch`), while files without groups stay version 7?
8. Should the metadata version step of C be combined with the one
   [one publication](one-publication.md) may need?
9. Is a new benchmark scenario with two keyed types of opposite workloads
   wanted, or are `sim` and `oltp-sparse` variants enough to decide?
10. Is more than 64 keyed block types in one file a requirement anyone has?
    It is the only thing B offers that C does not.

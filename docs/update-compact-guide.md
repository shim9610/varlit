# Update And Compact Guide

Varlit offers two models for keyed data. The append model below — put, op,
tombstone, then merge or compact — appends every update and reclaims space by
rewriting the file. A format that declares `keyed_storage: in_place` keeps one
record per key in the file, updated in place with `put_<block>` and
`remove_<block>`; its size follows the live data, so it needs no compaction.
The two do not mix: in a keyed-storage format, `push_*` / `delete_*` of a keyed
block fail with `KeyedStorageRequiresPut`, and keyed merge, compaction,
`defragment`, `replace_block` and `replace_rewrite` refuse the format. See
[keyed storage](api-reference.md#keyed-storage).

Use direct replacement only when the caller intentionally wants to rewrite
existing records.

## Keyed Updates

A keyed block declares `key = "..."` and implements `VarlitMerge` when it accepts
ops.

```rust
use varlit::{VarlitBlock, VarlitMerge};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 101, version = 1, kind = "variable", key = "id")]
struct User {
    #[varlit(field_id = 1)]
    id: u64,
    #[varlit(field_id = 2)]
    name: String,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 102, version = 1, kind = "variable")]
struct RenameUser {
    #[varlit(field_id = 1)]
    name: String,
}

impl VarlitMerge for User {
    type Op = RenameUser;

    fn apply_op(&mut self, op: Self::Op) -> varlit::Result<()> {
        self.name = op.name;
        Ok(())
    }
}
```

Append updates:

```rust
let mut file = AppFormat::open("users.varlit")?;
file.push(&User { id: 1, name: "old".to_string() })?; // put
file.push_op::<User>(&1, &RenameUser { name: "new".to_string() })?;
file.delete::<User>(&2)?; // tombstone
file.sync()?;
```

In a file whose log is a shared region (what a new file of a format with
`schema_hash: computed` and none of the policies a region refuses gets by
default), the put, the op and the tombstone go into the region as history and
become visible to readers at the next `sync`, not at a `flush`. With the
append log (`log_storage: linear;`, or a format that cannot hold a region)
nothing changes. See
[log storage](format-author-guide.md#the-same-declarations-inline-and-derived).

Read modes:

- `keyed_blocks::<T>()` gives latest-put keyed lookup after tombstones.
- `materialized_keyed_blocks::<T>()` applies same-file puts, ops, and
  tombstones into final keyed state.

## Merge Ordered Shards

Use base plus ordered delta shards when a workflow naturally writes append-only
deltas.

```rust
use varlit::merge_keyed_files;

merge_keyed_files::<User, _>(
    AppFormat::spec(),
    "base.varlit",
    &["delta-1.varlit", "delta-2.varlit"],
    "merged.varlit",
)?;
```

Conflict order is shard ordinal, then local sequence, then record ordinal. Later
delta shards win over earlier deltas and base records.

## Compact Final State

Compact drops tombstones and ops and writes only final keyed values for one
keyed block type.

```rust
use varlit::{compact_keyed_file, compact_keyed_files};

compact_keyed_file::<User, _>(
    AppFormat::spec(),
    "users.varlit",
    "users.compact.varlit",
)?;

compact_keyed_files::<User, _>(
    AppFormat::spec(),
    "base.varlit",
    &["delta-1.varlit", "delta-2.varlit"],
    "users.final.varlit",
)?;
```

The direct base+delta compact path avoids writing a merged intermediate file.
The first compact API is scoped to one keyed block type per call; non-keyed
records and unrelated block ids are not copied.

Merge and compact outputs are published through same-directory temp files,
flush/sync, and atomic replacement. They read a file whose log is a shared
region, and the output is created as any new file of the format is, with a
region where the format gets one by default.

## Merge And Compact Working Storage

Merge and compact retain bounded index buffers and one operation's decoded
values. Per-key state, encoded value history and final ordering stay in bounded
RAM buffers until full, then spill independently to private unnamed files.
Explicit finite `max_index_bytes` is honored; the unbounded default uses 2 MiB
per buffer. These are per-buffer capacities, not a process-wide RAM limit;
fixed tree-page scratch and one key/record are additional minimum working space.
`max_materialized_bytes` applies to the current operation, not every value ever
seen. An explicitly requested owned `HashMap` still has a cumulative result limit.

Scratch disk usage grows with input history; disk exhaustion can fail the run.
The output path is replaced only after the complete result is written and synced.
Shard/sequence/physical ordering, tombstones, ops, and custom key equality are
preserved. `*_with_key_limit` remains an optional work/cardinality guard, counting
tombstoned keys too. This is bounded-memory execution, not a claim of measured
petabyte throughput.

`estimate_keyed_merge` still reports record counts and a hypothetical fully
resident structural size. Its byte fields and `peak_resident_structural_bytes()`
are **not current external-merge RAM or scratch-disk estimates**. They exclude
payload heap allocations and allocator overhead.

## Direct Replacement

A file whose log is a shared region (the default for a new file where the
format can hold one; see
[log storage](format-author-guide.md#the-same-declarations-inline-and-derived))
is not rewritten by these calls: `replace_block`, `replace_rewrite` ("native
rewrite") and `defragment` refuse it with `InvalidFormatSpec`, and
`replace_fixed`, `replace` of a fixed block and
`replace_fixed_in_place_exclusive` refuse it the same way, before reading
anything.
A format whose records must be replaced declares `log_storage: linear;`, and
so keeps the append log in every new file.

`replace_fixed` is the safe fixed replacement path, and the one
`replace(index, block)` picks for a fixed block on a format that writes no
record footer. The canonical payload size must be unchanged. Varlit copies
the current opened generation to a same-directory temporary file, patches the
record header/payload and checksum, validates the complete new generation,
syncs it, and atomically publishes it. Readers opened before publication keep
their original file object and value; new readers observe the replacement.

`unsafe replace_fixed_in_place_exclusive` retains the lower-copy expert path.
The caller must exclude every reader, writer, mmap, raw reference, handle,
thread, and process for the operation and for every affected view's lifetime.
It is deliberately not a route `replace` will ever pick.

Both in-place routes are refused with `Error::InvalidFormatSpec` on a format
declaring `segment_on_flush` or `open_digest_on_flush`. They restamp a record
that an already written derived record describes, and rewrite no derived record
themselves — while taking a fresh sequence, which leaves a digest's high-water
mark below the file's true maximum. A lazy open resumes from that mark rather
than recounting, so the next append would reuse a sequence and the file would
stop opening. Both such formats declare `block_offset_chain`, so `replace`
routes them to `replace_block` and the capability is not lost; only a direct
call meets the refusal.

Both are also refused on a `transaction_marker(.., single_barrier)` format:
each marker there checks the records it commits, so one of them written again
in place would take its transaction back. `replace` uses `replace_block` for
such a format.

A format declaring `index: header_tails` is not refused — that region has a cold
state a digest record has not — but an in-place replacement resets it: until the following commit warms it
again, a strict lazy open returns `LazyOpenMetadataUnavailable`, while an
ordinary open or `open_readonly_lazy_or_scan` scans.

On a `keyed_offset_chain` format the caller must also keep the record's key
unchanged (F-02). Records appended after the target already carry
`prev_same_key_offset` pointers into it, and this path publishes no new
generation in which the chain could be rebuilt, so a key change silently
rewires the physical chains. The signature takes `T: VarlitBlock` and cannot
check it. What the call does guarantee either way is that the block's resident
keyed-tail map is dropped before the first byte is written, so no later append
can resolve a stale predecessor from it.

Every replacement path — including this one and `replace_rewrite`, which
previously did not check — refuses a stored `block_version` that differs from
`T::VERSION` with `Error::BlockVersionMismatch` (F-01), before any byte is
written.

`replace_rewrite` rewrites the file through a temporary file and atomically
publishes it. Prefer append plus compact for routine updates because
replacement gives up the append-friendly history model.

### Which route `replace` picks

`replace(index, block)` takes no strategy argument. The three routes are not
interchangeable — which one is legal follows from the declaration, so the
declaration is what chooses:

| the format declares | `replace` calls | why |
| --- | --- | --- |
| a record footer (`block_offset_chain`, `keyed_offset_chain`, or a commit marker) | `replace_block` | the only route that rebuilds the offset chains; `replace_rewrite` writes no footer at all, so a file it produced for such a format would frame perfectly and carry no chain |
| no footer, and `T` is a fixed block | `replace_fixed` | a fixed payload cannot change size, so the same-size copy-on-write is exactly right and is the cheapest |
| no footer, and `T` is variable | `replace_rewrite` | the record's length changes, so every record after it moves |

The named methods stay public for a caller who wants a particular mechanism and
would rather be refused than silently rerouted.

An error before atomic publication leaves the old pathname generation in
place. `PublishedButRebindFailed`, however, explicitly means publication
succeeded and only the writer's post-publication reopen/rebind failed. That
writer is poisoned. Drop it, reopen the pathname, and reconcile the published
sequence before issuing another logical update; a blind retry can apply the
operation twice.

Its `parent_sync` field carries the second durability fact when the same
publication also failed to sync the parent directory (F-07). `Some(_)` means
the generation is visible at the pathname *and* the rename is not yet proved
durable against power loss, so reconciliation should re-sync as well as
re-read; `None` means only the rebind failed.

## Performance Check

Run the ignored smoke tests when update, merge, compact, replacement, recovery,
or keyed materialization behavior changes:

```powershell
cargo test -p varlit --test perf_smoke -- --ignored --nocapture
cargo test -p varlit --features mmap --test perf_smoke -- --ignored --nocapture
cargo test -p varlit --features mmap,zero-copy --test perf_smoke -- --ignored --nocapture
```

Watch large cases for accidental O(n^2) scans, repeated allocation, slow open
paths, and direct compact becoming slower than merge-then-compact without a
clear reason.

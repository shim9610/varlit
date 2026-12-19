# Replacing a key range from a batch

Status: implemented for 0.14 (#92).

`VarlitFile::replace_keyed_range(range, &mut KeyedBatch<T>)` makes the
records of `T` with keys in `range` exactly the puts of the batch. A key of
the range the batch puts holds the batch's value. Every other record of the
range is removed. Records outside the range, and other block types, are
untouched. The generated writer method is `replace_<block>_range`.

Before this call, a caller had to:

1. scan the range;
2. work out which keys disappear;
3. hand those keys to `remove_keyed_many`;
4. store the new values with `put_keyed_batch`.

That took two batches and a scan the caller wrote itself, with nothing to
make the result whole: a round could publish the removes without the puts.

## Decisions

The issue left four questions open. Each answer below keeps the behaviour
of the calls that exist.

| Question | Answer | Why |
| --- | --- | --- |
| Does the call publish by itself? | No. It joins the next publication, as `put_keyed_batch` does: the next `sync`, or the round the change budget ends after the call. No publication shows part of it | Keyed batch calls never publish by themselves. What a batch call cannot promise today, a whole result, comes from holding rounds during the call (below) |
| A key outside `range`? | The whole call is refused, with `Error::KeyedBatchOutsideRange`, before anything changes. This covers a remove as well as a put | The issue's proposal. Ignoring the key would drop a change the caller asked for |
| How full are the new pages? | As full as the existing split rules make them. The puts go through the same path as `put_keyed_batch`, in key order, and a key past a leaf's last key starts a new page, so a range loaded in ascending order fills its pages | No new fill target and no new page builder. See "Not done" |
| A streaming form for ranges larger than one batch? | Not added | The batch's memory is the caller's and sized by the caller. The engine side already streams: a replace larger than the ring streams past it (below) |

## How it works

1. **Check.** The batch is checked against the file's format and sorted in
   its own buffer, as for `put_keyed_batch`. Every operation's key is
   compared with the encoded bounds. One outside them refuses the call. Keys
   are compared as encoded (big-endian), the order `range_keyed` uses.
2. **Hold rounds.** `KeyedHeap::hold_rounds` stops `after_change` from
   ending a round until `release_rounds`. While held, keyed storage that is
   alone on its ring behaves as it does on a shared ring or with a log
   region:
   - changed pages are staged into the ring as their buffers are evicted;
   - past half the ring, staging streams into overflow space in the file,
     still one all-or-nothing publication;
   - pages the replace frees are reused only after it is published.
3. **Remove.** A walk through the range in key order, in passes:
   - Search the tree from the lower bound and scan forward.
   - Pass over each key whose last batch operation is a put; those keys are
     counted as replaced.
   - Gather every other key into the handle's keyed read buffer, after the
     encoded upper bound, while they fit.
   - Remove the gathered keys in key order, through one leaf cursor.
   - If the buffer filled, the next pass searches again from just past the
     last key removed.

   Each record of the range is read once. A scan cursor does not survive a
   change to the tree, so no scan is held across a remove.

   Kept keys passed after the last gathered key are counted only when the
   walk ends, so a pass stopped for room never counts them twice.

   The read buffer is reserved at open, at the record payload limit plus
   4 KiB, so most ranges take one pass. The next pass's start is copied
   into the record buffer, also reserved at open. A key longer than these
   buffers grows them once, as a range read does.
4. **Put.** The batch's puts are stored in key order through `put_near`
   with one leaf cursor, exactly as `put_keyed_batch` stores them. Removes
   in the batch were done by the walk.
5. **Release.** `release_rounds` ends the hold. If the replace wrote its
   budget's worth or filled the ring, the round ends at once and publishes
   the whole replace. Otherwise the next `sync` publishes it.

**Failure.** An error after the check (an I/O error while removing or
storing) poisons the writer. The part done is staged but never published.
Reopening the file shows the last publication, which holds the range's old
records. A crash, at any point, leaves the last publication too. So the
range is old or new, never a mix.

**Report.** `ReplaceReport { stored, replaced, removed }`:

- `stored`: keys whose last operation is a put;
- `replaced`: those of them that held a record;
- `removed`: records of the range the batch does not put.

## Cost

**Measured.** 400,000 keys of 8 bytes with 100-byte values, one keyed type.
Replace the range of 100,000 of them: the batch keeps 25,000 and adds
25,000, and 75,000 are removed. Release build, ext4, 3 runs, each followed
by a `sync`.

| Call | Time | File after |
| --- | --- | --- |
| `replace_keyed_range` | 102 to 104 ms | 76,076,932 B |
| `range_keyed` to find the removed keys, `remove_keyed_many`, `put_keyed_batch` | 110 to 128 ms | 67,680,004 B |
| `replace_keyed_range`, first version: one search from the root per removed key | 162 to 763 ms | 76,076,932 B |

The file is 12 % larger after the replace because the pages it frees are
not reused before it is published (below). The caller's own sequence reuses
them as its rounds publish part way, which is what lets a crash leave a mix.

- **Reads.** The walk reads each record of the range once, through the
  writer's page buffers, plus a search from the root at the start of each
  pass.
- **Removes.** In key order through one leaf cursor, as `put_keyed_batch`
  applies its operations.
- **File growth.** Pages the replace frees are reused only after it is
  published. With rounds held, a replace that would have spanned several
  rounds instead takes new pages for all of them. Past half the ring the
  publication streams into overflow space appended to the file. Both are
  the cost of a whole publication on a shared ring today.

## Not done

**Splice of freshly built pages.** The first sketch built the range's new
leaves in fresh pages and spliced them into the tree in place of the old
ones. It would write each new page once and skip the per-key searches of
the removes. It was not done because it needs a second page builder (fill
target, separators, overflow chains, the interior levels above the splice).
It would also need its own crash and consistency proofs. The walk reuses
paths that are already proved and tested.

If measurements show the removes or the puts dominate a workload, the
splice can replace steps 3 and 4 behind the same call.

## Tests

`crates/varlit/tests/keyed_replace_range.rs`:

- any records, any range and any batch inside it, against a model, with
  the counts, before and after a reopen;
- an empty range, a type with no records yet, ranges at either end of a
  tree several levels high, and the whole tree emptied;
- operations outside the range, past either bound, refused with nothing
  changed;
- the typed writer method;
- a replace larger than the ring and the change budget, published whole
  (a reader before the `sync` sees the old records);
- with fault injection, a replace and its sync whose `n`th write fails, for
  every `n`: the file shows the old records or the new ones, and a failed
  replace poisons the writer;
- a range whose removed keys do not fit the read buffer at once (a 70,000
  byte record limit and keys of 200 bytes), walked in several passes,
  against a model.

`crates/varlit/tests/write_allocations.rs`: a warm replace and its sync
make no allocator call.

With the round hold disabled, the large-replace test and the fault test
both find a mix of old and new records.

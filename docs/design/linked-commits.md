# Linked commits: stream-speed commits for native files

Status: implemented for 0.14 (#145, a follow-up of issue #101).

## Why

The 0.14 stream deprecation names native files with a transaction marker as
the replacement for the stream handles. Measured on the gap bench
(`crates/varlit/examples/stream_native_gap.rs`, 256-byte payloads, batch
appends, a sync every 4,096 records, medians of three runs):

| Handle | Records/s | Bytes/record | 1 GB reader open |
|---|---|---|---|
| stream | 1.84M | 336 | 0.07 ms |
| native, no commit policy | 1.74M | 336 | 2.0 ms |
| native, `transaction_marker(on_flush, single_barrier)` | 1.30M | 368 | 8.7 ms |

The marker mode is slower for two reasons:

- Every commit policy other than `None` adds a 32-byte footer to every
  record (`CommitPolicy::requires_record_footer`). That costs 15–20% of
  write throughput. `single_barrier` also requires `crc32_with_header`,
  which costs another 10%.
- Opening a single-barrier file re-reads every record of the newest
  transaction, one positional read per record
  (`verify_single_barrier_commit`). Open time therefore grows with the size
  of the last transaction. A 1 TB file written as one transaction needs
  about 3·10⁹ record reads, which is over an hour.

The stream format avoids both. It closes each sync with one 32-byte sync
marker that holds a CRC of every byte since the previous marker, and its
readers trust the published end (`VPUB`). Linked commits bring that
mechanism to native files and keep everything else native: the record
index, lookups, matrices and keyed storage.

## Requirement: no cost grows with history

Every open path of a linked-commit file must do bounded work:

- The work must not depend on the file's size.
- It must not depend on the size of any transaction.
- It must not depend on how much was written without a commit or without a
  barrier.

The bound is set by two constants: the anchor spacing (4 MiB by default)
and the link bound `B` (4 MiB).

## Declaration

```text
commit = transaction_marker(on_flush, linked)
commit = transaction_marker(explicit, linked)
```

These map to `TransactionMarkerMode::OnFlushLinked` and
`TransactionMarkerMode::ExplicitLinked`. They are transaction-marker modes:

- Records are visible to readers only through the published end.
- `commit` and `commit_durable` exist, and on-flush commits work as in
  the other modes.
- The marker is written at the same points as in the other modes.

What differs is listed below.

- **No record footer.** It is not required. Block and keyed chains still
  add one when declared.
- **No integrity requirement.** The link CRC covers the raw bytes, headers
  included, whatever the integrity policy is.
- **Anchors are required.** A spec with `AnchorPolicy::NONE` is refused,
  because without anchors an open would read the whole file.
- **Some options are refused**, because each one either re-introduces a
  walk over history or rewrites bytes a link has already hashed:
  - `segment_on_flush`, `open_digest_on_flush` and `header_tails`: anchors
    already give the bounded open, and these records would sit after the
    marker that closes the commit.
  - `RecoveryPolicy::MarkTail`: it walks and rewrites the whole
    uncommitted tail, and it needs the footer.
  - In-place payload replacement (`replace_fixed`): it would rewrite
    hashed bytes. `replace` appends a new version instead.

## The marker (commit marker v3)

The marker is a `COMMIT_BLOCK_ID` record whose payload is 32 bytes,
little-endian:

| Bytes | Field |
|---|---|
| 0..4 | magic `VCM3` |
| 4..8 | `flags`: bit 0 `DURABLE`, bit 1 `CHECKED` |
| 8..16 | `link_start`: the end of the previous marker, or the committed end the writer opened at |
| 16..24 | `link_len`: `marker_offset - link_start` |
| 24..28 | `link_crc`: CRC-32 of the link bytes (valid only with `CHECKED`) |
| 28..32 | CRC-32 of bytes 0..28 |

How the link CRC is computed:

- It covers the link's logical bytes. Anchors are not part of the logical
  log, so they are not covered.
- The payloads of records rewritten in place (`MATRIX_TILE_BLOCK_ID`: matrix
  tiles and rings, keyed heap pages) are left out. Their headers stay in.
  The stream sync marker already does this (`sync_marker::verify_link`).
- The writer keeps a running CRC of every byte it appends after a marker,
  so a commit reads nothing back. Any write into the link other than an
  append at its end (a truncation, an in-place rewrite) drops the running
  CRC; the next marker then reads the link back through the snapshot, from
  the page cache. So does the first commit after a writer opens. The CRC is
  recorded only for links of at most `B` bytes. A longer link gets a marker
  without `CHECKED`.

## Writer protocol

Writer state:

- `D`: the durable end. This is the end of the last commit whose barrier
  completed, or the committed end at open.
- `L`: the link start. This is the end of the last marker.

**Non-durable commit** (`commit`, and the on-flush marker written by
`flush`):

1. Write the marker. It is `CHECKED` if the link is at most `B` bytes, and
   never `DURABLE`.
2. Publish nothing. Readers see the commit after the next durable commit,
   as stream readers saw only synced data.

**Durable commit, short** (`commit_durable` when `marker_end - D ≤ B`):

1. Write the marker with `DURABLE | CHECKED`.
2. Barrier.
3. Publish `VPUB = marker_end`. The next barrier makes the slot durable.
4. Set `D = marker_end`.

This is the stream protocol: one barrier per commit.

A barrier that fails leaves its marker in the file. The next commit, durable
or not, completes a barrier before it writes its own marker, since a writer
open reads a marker after a durable one as proof that the durable one was
stored.

**Durable commit, long** (`commit_durable` when `marker_end - D > B`):

1. Write the marker with `DURABLE` only.
2. Barrier.
3. Publish `VPUB = marker_end`.
4. Barrier.
5. Set `D = marker_end`.

The second barrier makes the published end durable before the call returns.
No open ever has to find this commit by walking its link. The commit
already wrote more than `B` bytes, so the extra barrier costs little
compared with the write.

Every `VPUB` slot is written after a barrier. A reader that trusts the
newest slot therefore never adopts bytes that a crash can still lose.

## Open

**Readers** take the published end `V` and load the index from the newest
anchor up to `V`.

- They walk at most one anchor spacing.
- They verify nothing, because everything before `V` was behind a barrier
  when `V` was written.
- This is what readers of marker formats already do. A linked file simply
  never runs the single-barrier verification.

**Writers** compute the committed end `C` before loading anything.

1. `V` is the published end, or the start of the append log if nothing was
   published.
2. Frame forward from `V`, but no further than `V + B + marker record`.
3. Verify each marker's link while framing. Stop at the first record that
   does not frame, the first marker that does not verify, the first marker
   without `CHECKED`, or the window's end.
4. `C` is the end of the last verified marker, or `V` if none verified.
5. Corruption is reported, not truncated:
   - Suppose a link fails, and a later marker in the window frames with
     `DURABLE`.
   - That durable commit's barrier also covered the failed link, so the
     failed link cannot be a torn write.
   - The open returns `ChecksumMismatch` instead of cutting acknowledged
     data.
6. Load the index from the newest anchor up to `C`, cut the file to `C`
   (one `set_len`), sync, publish `C` and set `D = C`.

Why the window is enough:

- **A long commit** published a durable `VPUB` before it returned, so after
  a crash `V` is at or past its end.
- **A short durable commit `P`** ends within `B` of the `D` it started
  from. When `P` was written, the slot naming that `D` had been written
  after `D`'s barrier, and `P`'s own barrier made that slot durable. So
  `V ≥ D` and `P_end − V ≤ B`.
- **A commit that never returned** is not acknowledged. It may be cut.

The cost bounds are:

| Path | Work |
|---|---|
| Reader open | One `VPUB` read, plus framing of at most one anchor spacing |
| Writer open | The reader's work, plus framing and CRC of at most `B` bytes, plus one `set_len`, plus one barrier |
| Follow | Framing of the newly published bytes only |
| Short durable commit | One barrier; the CRC is kept as bytes are appended (the first commit after open reads at most `B` bytes back) |
| Long durable commit | Two barriers, and no CRC |

None of these depends on the file size or the transaction size, except
the `set_len`: a file system frees the cut tail's extents one by one, and a
4 GiB tail took about two seconds on ext4. A writer commits on its own,
durably, once a transaction reaches the format's transaction limit
(`max_transaction_bytes`, 4 MiB unless declared), so the tail an open cuts
is at most about that limit. A format that declares
`max_transaction_bytes: inf;` keeps transactions whole and gives that bound
up.

## What existing modes keep

The existing two-barrier and single-barrier marker modes are unchanged.
Two problems remain in them:

- The single-barrier open re-reads the newest transaction.
- A writer open walks the uncommitted tail past the newest anchor when no
  commit marker follows it.

Both are proportional to how much was written since the last commit, which
the transaction limit (`max_transaction_bytes`, 4 MiB unless declared)
bounds unless a format declares `inf`. Linked commits are the mode without
that dependence. The stream deprecation
notes point to the native handles with a `transaction_marker` format.

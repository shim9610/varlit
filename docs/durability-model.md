# Durability Model

This document defines what each storage path makes durable and visible, and
when: append-log transaction markers, stream syncs, matrix, keyed-storage and
log-region publications, ordered barriers for matrix writes, and the boundary
for post-commit hooks. [How Varlit works](how-it-works.md) shows how the paths fit
together.

Append writers also expose [Immediate policies](immediate-policy.md): block
attributes, automatic conditions, and an explicit `immediate()` boundary. These
do not change the matrix ordered-barrier or transaction-marker visibility rules.

## Default Policy

Without an ordered barrier policy, matrix writers follow the existing Varlit
durability model:

- writes may be buffered
- `flush` pushes buffered bytes to the operating system; it publishes no
  matrix or keyed-storage change and no record of a shared log region, which
  only `sync` (and `commit_durable`) publish
- `sync` requests durable persistence
- no per-cell fsync is implied
- `sync` (and `commit_durable`) additionally makes a pathname *created by that
  handle* durable — see "Created Pathname Durability" below
- a returned write may be visible through the current writer handle before it is
  crash-durable

Safe append-log fixed replacement is copy-on-write. The replacement generation
is written in the target directory, flushed and synced, fully reopened and
validated, then atomically published. Publication failure leaves the original
path generation unchanged, with the single Windows exception of the typed
indeterminate state described below. An already-open reader remains bound to its retained
file object and captured logical EOF rather than reopening the pathname.
If publication succeeds but the writer cannot reopen the published pathname,
Varlit returns `PublishedButRebindFailed` and poisons that writer. This is not a
publication rollback: callers must reopen and reconcile instead of blindly
retrying the operation. When the parent-directory sync for that same
publication also failed, the variant carries both facts — see "Two Durability
Facts, One Result" below.

## Commit Marker Versus Commit Durability

`commit_durable` does two things in order: it appends the transaction's commit
marker, and it then asks the operating system to make the file durable. The
first is the authoritative commit — once the marker bytes are in the file, a
reader that opens the file after a clean process exit sees the transaction as
committed, whether or not the durability request that follows succeeded.

Those two outcomes are therefore reported separately rather than collapsed into
one `Err`:

- a failure **before** the marker is appended returns an ordinary error and the
  transaction is not committed. Re-running it is correct;
- a failure of the `flush`/`sync_all` **after** the marker is appended returns
  `Error::CommittedButDurabilityUnproven { sequence, source }`. The transaction
  *is* committed and `sequence` names the marker record. What is unproven is
  only that it survives a power loss. The correct response is to retry `sync`;
  re-running the transaction appends a second marker for work that is already
  recorded. A `sync` under `transaction_marker(on_flush, linked)`, which writes
  the marker itself before its barrier, reports a failure after that marker
  the same way; its retry then returns `NotCommitted`, since the commit was
  already reported;
- a failure of the created pathname's directory sync after the marker returns
  `Error::PublishedButParentSyncPending`, described in the next section, and
  leaves the request pending so a later `sync` retries it.

### After a failed sync

A sync that failed can be asked for again, on the same handle when it still
accepts calls, or on a new one after reopening. The repeated call stores the
data or fails; it does not succeed because the system forgot the error.

That takes work of its own. When Linux cannot write a page during `fsync`, it
reports the error once and counts the page as clean, and the next `fsync`
succeeds without writing it. So when a barrier fails, the handle at once
writes everything that barrier was to cover again, with the bytes the file
reads. A handle that has not completed a barrier yet covers the whole file,
because an earlier writer may have left bytes it never synced: a first sync
that fails on a large file reads and writes all of it. Holes stay holes on
Linux and Apple systems. A sync that succeeds costs nothing more than before.

Some file systems also drop the page they could not write, and the file then
reads as storage has it. The repeated `sync` or `commit_durable` therefore
verifies the file first (a stream writer, the records since its last completed
sync) and returns the damage it finds, usually `ChecksumMismatch` or
`CorruptTail`, instead of acknowledging it. Only checksums can tell: a format
with `integrity: none`, and a layout file, whose segments have none, cannot
notice such a loss.

A `commit` or `flush` publishes its end on a best-effort basis: when the marker
is written and the slot that announces it is not, the call succeeds, and a
following reader learns of the commit with the next one that is announced.

A read that fails is not damage either. A writer open that gets an I/O error
from storage while it looks for the end of the log, of a transaction or of the
write-ahead ring returns that error and changes nothing; it does not take the
place it could not read for the end of the file
(`crates/varlit/tests/io_failed_sync_and_cut.rs`).

What this does not cover is the directory entry of a new or replaced file. A
directory cannot be written again from here, so a parent sync that succeeds
after one that failed (`PublishedButParentSyncPending`) says only what the
operating system says.

### What readers see before the barrier returns

Under a transaction-marker commit policy a reader, opened or following,
adopts a commit only once the writer has *published* it, and a durable
commit is published after its barrier returns. The writer's records and the
marker reach the file with positional writes before the barrier, so without
this a follower could adopt a transaction that a power loss would then take
away. The published end is a `VPUB` header block (see the
[specification](spec.md#published-end)) that the writer rewrites in place:

- `commit_durable` and `sync` publish after their barrier returns;
- `commit`, `flush` (with `OnFlush` markers) and releasing the writer promise
  visibility without durability, and publish at once, except under a
  `linked` mode, where they publish nothing (see
  [linked commit](#linked-commit));
- a read-write open syncs what an earlier writer left and publishes it.

Publishing costs one 24-byte positional write and no barrier. A reader stops
at the published end; bytes past it are not part of the file it sees. If the
barrier fails, the commit stays unpublished until a later `sync` succeeds
(`a_follower_does_not_adopt_a_commit_whose_barrier_did_not_return`); a clean
release then publishes it, as the paragraph above describes.

A reader bound by a published end does not measure the file on an idle poll:
`follow()` and `snapshot_status()` read the published end and nothing else
while it has not moved. A file cut below that end from outside varlit is
therefore not reported by them; they answer as if nothing had changed. No
wrong value is returned: a read of a record that is no longer there fails
with `UnexpectedEof`, and a new open reads the file as it is. varlit
never shortens a file below its published end
(`a_marked_file_cut_under_a_follower_fails_its_reads_and_its_status_does_not_say_so`).
A format without a published end measures the file on every poll and refuses
the cut file.

After an operating-system crash the newest published end may not have reached
the disk, since it is never synced on its own. A reader then stops at the end
published before it (the next barrier makes each end durable), which can hide
the last durable commit until a writer opens the file again and publishes
what it holds. It never shows a commit that was not durable. A ring header is
rewritten the same way, so a reader of a file with a ring can likewise show an
earlier publication, whole, until a writer opens it (see
[crash and reopen](#crash-and-reopen)).

Formats under other commit policies have no block. In an append log their
records are visible once written, by contract, and no visibility waits on a
barrier; in a file whose log is a shared region they are visible from the
`sync` that publishes them (see [log region publication](#log-region-publication)).

This is the same published-outcome family as `PublishedButRebindFailed`,
`MatrixCommittedButHookFailed` and `MatrixCommittedButDurabilityUnproven`: a
caller that receives one of them must not treat the operation as
not-performed.

## Created Pathname Durability

Decision (DUR-01): `sync` and `commit_durable` establish the durability of a
pathname the calling handle created, in addition to the file's contents.

`sync_all` makes the file's bytes durable, but on platforms that require an
explicit directory sync it does not make the newly created *directory entry*
durable. A fully synced object with no surviving name does not deliver the
"durable persistence" the public contract promises, and the atomic replacement
path already syncs the parent directory and reports a pending parent sync — so a
create path that did not was internally inconsistent with the rest of the model.

The rule, precisely:

- the parent directory is fsynced on the **first** successful `sync` or
  `commit_durable` of a handle that created its pathname, and never again;
- it costs one directory fsync per created file. It is not per sync, not per
  commit, and never on the append path;
- a handle that merely **opened** an existing pathname does not re-establish it,
  because that name's durability is not this handle's to claim;
- if the platform refuses the directory sync, the result is the typed
  `Error::PublishedButParentSyncPending` rather than a silent success. The file
  contents are durable and the pathname is visible; only the directory entry's
  durability is unconfirmed, and the request stays pending so a later `sync`
  retries it.

This is a behaviour change: a first `sync` on a created file can now return
`PublishedButParentSyncPending` where it previously returned `Ok(())`.

## Single-Writer Lock On The Native File Object

The authoritative single-writer guard is an OS lock held on the open native
file *object*, not on a path-derived marker. On Windows Varlit takes an exclusive
`LockFileEx` (`LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY`) over a
one-byte range at a reserved offset that never overlaps real data, so ordinary
readers are unaffected. On Unix it takes an advisory exclusive lock on the same
handle. The guard is bound to freshly created files at create time and probed
for existing files at open time, and it is re-bound to each newly published
copy-on-write generation. Because the lock lives on the file object that every
name for the file shares, a second writer opening the file through a hard link
or reparse alias cannot acquire it — closing the path-alias bypass that the
former path-derived `.lock` scheme allowed.

The file at the writer's path is never without the lock. A copy-on-write
replacement takes it on the replacement before publishing it over the path,
and the writer takes that lock over before it reopens the published file, so
a reopen that fails (`PublishedButRebindFailed`) leaves the file locked by the
poisoned writer. An open keeps the lock its probe took on the file instead of
giving it back to lock the handle it opened. Before this (fixed in 0.13.7 and 0.14.0)
the lock moved after publication, and a second writer opening the published
file through a hard link in between acquired it while the first writer was
alive. Unix publishes with `rename`, which moves a name and leaves the lock on
the object. Windows publishes by renaming through the locked handle itself
(`FileRenameInfoEx` with `FILE_RENAME_FLAG_POSIX_SEMANTICS`), because
`ReplaceFileW` refuses a replacement that any handle still has open. The
rename goes through a second handle on the replacement, the only one with
delete access, which is closed once it is done: while any handle with delete
access is open on a file, Windows refuses every open of it that does not share
deletion, such as the C runtime's `fopen`. Before the rename the temp must
still be found under the name it was made with, as a rename by path would
require, so a working directory changed during a rewrite fails the
publication rather than moving the replacement elsewhere. A Windows
volume that cannot rename that way (an older Windows release, or a file system
other than NTFS) still publishes with `ReplaceFileW`, with the
replacement closed first, and the window remains there. A hard link made to the previous generation
names a different file once a replacement is published: the lock leaves that
object with the writer, and a writer can open it through the link.

On Windows the published file is now the replacement as the writer made it,
as on Unix. It has the previous file's read-only attribute and its
discretionary access control list, which the writer gives the
replacement when it creates it, before any record is written to it, and
again before the rename, so a file locked down tighter than its
directory stays so, and whoever that list keeps out cannot open the
unfinished replacement either; a list that cannot be copied fails the
replacement with nothing published. Because the replacement carries that
list from the start and is published by a rename, a rewrite needs the list
to grant the writer delete access to the file (or its directory to grant
the deletion of children); without it the rewrite fails with an access
error before a record is copied, and the file is unchanged. It does not have the owner, the audit list, other
attributes or alternate data streams that `ReplaceFileW` carried over from
the replaced file. Handles open on the previous generation keep reading it, as before.

The `<file>.lock` marker is retained only as diagnostic and break-policy
metadata (content is written below the reserved lock range). It is never the
authority for exclusion. `clear_stale_writer_lock` locks the marker object
first, then inspects it, and probes the target's native-object lock after that;
under the default `WriterLockBreakPolicy::Refuse` a marker that is present
refuses before the probe is reached at all. An active object lock still cannot
be displaced by recovery, because the marker is cleared only after the probe
succeeds and a live writer's hold makes the probe fail. A
marker that does not parse is reported as `WriterLockMalformed` and left in
place, with one exception: under any policy other than `Refuse`, a marker
whose bytes are a leading part of a varlit marker, optionally followed by zero
bytes, or zero bytes followed by the rest of a varlit marker, line for line,
is treated as stale. That is what a crash inside the marker write leaves, and the marker's own lock, held at that point, proves its writer is
gone. A
zero-length `.lock` file may persist as a stable filesystem identity for future
guard acquisition; `inspect_writer_lock()` reports it as neither active nor
stale.

A rewrite, merge or compaction builds the new generation beside the file as
`.<file>.rewrite.<process id>.<n>.tmp`, up to the size of the whole result.
A process that dies before the rename leaves that temp behind, and a merge or
compaction its `.tmp.lock` marker too, also when it dies just after the
rename. No later open or rewrite reads or removes these files, so repeated
crashes add up. They can be deleted once the process that made them is gone;
the file itself is the old generation or the new one, whole
(`crates/varlit/tests/replacement_crash.rs`, `crates/varlit/tests/merge_crash.rs`).

## Typed Post-Publication Replace Outcome

Atomic replacement renames the validated generation into place (on Windows
through the replacement's own handle, or with `ReplaceFileW` where the volume
cannot do that, and for a merge's output) and then syncs the parent directory. The rename is the publication point:
once it returns, the pathname already names the new generation. A parent-sync
error afterward therefore cannot mean "original unchanged". Varlit models the two
outcomes explicitly rather than letting a late error escape before rebinding:

- On a parent-sync failure after a successful rename, the writer is first
  re-bound to the published generation and then `PublishedButParentSyncPending`
  is returned. Publication happened; only power-loss durability of the new
  directory entry is unconfirmed. Callers may proceed or re-sync, but must not
  treat this as a rollback.
- If the post-publication re-bind itself fails, the writer is poisoned and
  `PublishedButRebindFailed` is returned.

### Two Durability Facts, One Result

Those two outcomes are not exclusive. A replacement learns two independent
facts in a fixed order — whether the parent-directory sync succeeded, and
whether the writer could rebind to the published generation — and only the
second one ends the call. When the sync fails, publication has already
happened, so the writer rebinds anyway and the caller normally learns about the
pending sync through `PublishedButParentSyncPending`. If the rebind then fails
too, that variant is never constructed.

Until F-07 the second failure simply discarded the first. The rebind variant is
now `PublishedButRebindFailed { sequence, source, parent_sync }`, where
`parent_sync: Option<Box<Error>>` carries the earlier sync failure, and its
`Display` renders both clauses:

- `parent_sync: None` — the new generation is visible at the pathname and the
  writer is unusable. The rename's own durability was established.
- `parent_sync: Some(_)` — the same two facts, **plus**: the rename is not yet
  proved durable against power loss, so a crash before the parent directory is
  flushed can leave the pathname naming the old generation. Reopen, reconcile,
  and sync.

The field is attached only to this variant, and only by the replacement paths
that actually observed the sync failure. Every other error from a replacement
path means publication did not happen, so a parent-sync fact would be
meaningless there. This is a source-breaking change for downstream code that
destructured the variant with `{ sequence, source }`; add `parent_sync` or
`..`.

On Windows, `ReplaceFileW` failures are classified per the documented OS
contract (`classify_replace_publication_error`, pure and unit-testable on every
platform):

- `ERROR_UNABLE_TO_REMOVE_REPLACED` (1175) is the documented no-mutation
  failure: the replaced file is intact under its original name.
- Every other error except the two below occurs before any mutation; both
  files retain their original names and the temp may be deleted.
- `ERROR_UNABLE_TO_MOVE_REPLACEMENT` (1176) and
  `ERROR_UNABLE_TO_MOVE_REPLACEMENT_2` (1177) can leave the two files' names,
  streams, and attributes partially moved. Varlit captures the replacement's OS
  object identity before the call and reconciles on 1176/1177: if the target
  pathname already resolves to the replacement object, the publication is
  treated as complete and proceeds through the normal rebind path. Otherwise
  Varlit returns the typed `Error::ReplacePublicationIndeterminate`: the
  replacement temp file is preserved for reconciliation, and a writer bound to
  the target is poisoned so a blind retry is impossible. Callers must inspect
  the pathname and the preserved temp separately before acting.

Any error from replacement other than these typed post-publication and
indeterminate states means publication did not happen and the original
generation still stands.

The parent-directory sync itself is honest about refusal. `FlushFileBuffers`
requires `GENERIC_WRITE` on the handle, so the Windows implementation opens the
parent directory with write access, and no open or flush failure is ever
promoted to a `Durable` result. On filesystems that refuse a directory
write-open or flush, every publication surfaces
`PublishedButParentSyncPending` rather than a false durability claim; the same
honesty applies to stream create, which syncs the parent directory itself
and surfaces the pending state naming the stream file.

Exclusive-create constructors (`VarlitFile::create_new`,
`VarlitWriter::create_new`, and the matrix `create_new_with_dims` pair) open
with `create_new`, never truncating or reusing an existing path; they fail
with an `AlreadyExists` I/O error instead. All create paths bind the
single-writer object lock before destructive initialization: open without
truncate, bind the lock on the file object, then `set_len(0)` and write the
header, so a losing concurrent creator can never truncate the winner's freshly
initialized file inside the pre-bind window.

The unsafe exclusive in-place replacement method does not provide that snapshot
guarantee. Its safety contract requires process-wide and cross-process
exclusion, including mmap and raw references.

It carries a second requirement that F-02 made explicit: on a
`keyed_offset_chain` format, the caller must **not change the record's key**.
The entry point takes `T: VarlitBlock`, which exposes no key, so this cannot be
checked at that signature, and unlike the copy-on-write paths there is no new
generation in which the chain could be rebuilt — records appended after the
target already carry `prev_same_key_offset` pointers into it, and rewriting its
key in place would leave them linking a record that now claims a different key.
Ordinary keyed replacement enforces the same-key contract through
`VarlitReplaceBlock::validate_replacement`; here it is part of the unsafe
contract.

What the method guarantees regardless of whether that contract is honoured is
that no resident keyed-tail cache survives the mutation. The affected block's
tail map is dropped **before** the first byte is written, so a stale
predecessor can never be read afterwards — not after a write that fails
part-way, not through a poisoned writer that is later inspected, and not after
a contract violation. The invalidation is infallible and allocation-free, so it
adds no fallible step in either direction of the commit.

## Stream Sync

The stream handles are deprecated in 0.14 and planned for removal in the next
release; a native format with `transaction_marker(on_flush | explicit, linked)`
gives the same commit (see [linked commit](#linked-commit)), and
`VarlitFile::convert_from_stream` converts an existing stream file. The stream
handles refuse `log_storage: region`.

A stream file's durable boundary is in the file: the `VPUB` published end in
its header.

1. `sync()` writes the buffered records and a sync marker whose CRC-32 covers
   every byte since the previous marker.
2. One barrier makes them durable.
3. The marker's end is written into the next `VPUB` slot (24 bytes, no barrier
   of its own; the next sync's barrier makes it durable).

Readers see records only up to the published end plus later syncs whose markers
verify, so a follower never sees a stream record before the sync that covers
it has completed. `flush()` publishes nothing. After a crash,
`open_stream_writer` keeps every sync whose marker verifies and cuts the rest;
a slot torn by the crash fails its checksum and the other slot holds. See
[stream files](how-it-works.md#stream-files).

## Matrix Storage And Publication

A matrix lives inside the primary file. Its metadata record and a write-ahead
ring are the first records of the append log. Each matrix block's
tiles (the `tile = [rows, cols]` shape a matrix block declares) lie back to
back in a region of internal records laid out as holes when the matrix is
created, so a tile's position is computed from its coordinates; a growing
dimension appends the region in chunks that double, the first time a write
reaches one ([design](design/matrix-computed-tile-positions.md)). Cell slots,
tile headers and commit bitmaps, chunk offsets, single and per-channel commit
flags and aux bytes are rewritten in place. Overwrites do not grow the file
(`overwrites_keep_the_file_size_and_new_tiles_add_one_tile`,
`the_ring_holds_the_disk_space_constant`), except that a publication larger
than half the ring adds overflow records once, which later large publications
of the same writer reuse (see below), and that the ring may grow by segments
(see below). There is no companion file:
the matrix lives in the file `path()` names, and copying the primary
copies the whole matrix. Primary-file replacement, rewrite and defragmentation
are refused for matrix files with `InvalidFormatSpec`. Stream handles refuse
a format that declares a matrix block with `StreamingUnsupported`; the indexed
primary that could carry a matrix was removed.

Readers trust only commit bits. A clear commit bit means `NotCommitted`
regardless of slot bytes. A slot holds the payload followed by its CRC32;
`write_matrix_cell()` stores the slot and clears the cell's commit bit, and
`commit_matrix_cell()` sets it.

### What a publication is

Matrix changes are staged in the writer and reach the file when they are
staged. A change to a tile no publication has written is written in place at
once, its header naming the open generation and the writer's session; a
reader treats a tile newer than its snapshot as not there, so it appears with
the publication. Any other change is written into the open ring frame,
which is not yet committed, or, once the publication outgrows the ring, into
overflow space under an on-disk index (see [publications larger than the ring](#publications-larger-than-the-ring)).
Bytes are copied through a fixed 64 KiB buffer, so staging holds no growing
set in memory. A writer handle reads its own staged changes; no other handle
sees them.

`flush()` does not publish matrix changes. `sync()`, `immediate()`,
`commit_durable()` and the durable cell API publish them as the next
generation. A publication:

1. syncs the file first if it appended records (region chunks, ring
   segments, overflow data or index pages), so they are durable before a
   frame points at them;
2. writes the staged byte ranges to the ring as one or more frames, each with a
   four-byte check, the last one marked as the commit frame. In a ring
   created by 0.14 or later the frames of a publication are chained: the
   first holds the writer's session number and each later one's check covers
   the check of the frame before it, so the commit frame is accepted only
   after the frames it was written after. In a ring this build creates
   (version 4) a frame's check also covers an XXH3-64 digest of everything
   after its header, so a frame written in pieces is accepted only with the
   pieces it was written with;
3. syncs the file (`sync_data`);
4. writes a ring header naming the new generation into one of two alternating
   checksummed header slots.

Readers see the generation after step 4. That is one sync per publication, two
when the publication appended records
(`the_ring_holds_the_disk_space_constant` counts one barrier per publication
plus two per checkpoint). When the matrix has staged changes, `sync()` uses the
publication's sync as the file's barrier, so records appended before it become
durable through the same sync. The header write in step 4 is not synced on its
own: on reopen the frames, not the header, decide which generations were
published.

A crash between steps 2 and 3 can keep any of the frames and lose the others,
and any piece of a frame: a frame larger than the 64 KiB buffer is written
in pieces, its header last, and a device can keep some sectors of a write and
lose others. A publication is adopted on reopen only when all its frames are
read in order up to the commit frame. In a ring created by 0.14 or later that
also holds when another writer's unpublished frames lie where lost ones
were: the chain breaks at the first frame that follows a frame of another
sequence. In a ring this build creates (header version 4) it also holds when
a lost piece of a frame leaves a piece of another frame of the same layout
in its place, from another writer or from an earlier generation of the same
one: the frame's check covers a digest of its body, which ranges that end in
their own CRC32 (keyed pages, checksummed cells) do not cancel out of, as
they do out of a CRC32. A ring of header version 3 (created by builds of the
0.14 line before this check) keeps its rule and stays exposed to that case.
A file created by an earlier release keeps its ring as it is (header version
1 or 2, each frame checked alone), stays readable and writable by 0.13, and
stays exposed to both: if one writer's crash keeps its commit frame and
loses an earlier frame, and a second writer crashes after leaving a frame of
the same generation and length in that place, the next open adopts a
publication made of both writers' ranges. A file is moved to the new ring by
writing its contents into a file created by this build.

An open that does not adopt a torn publication does not destroy its frames.
If the frames a crash kept lack only bytes that the next writer then writes
identically (a frame header of the same generation, length and entry count
at the same place) and that writer crashes too, a later open finds the first
writer's frames complete, byte for byte, and adopts that publication. It is
the whole publication of one writer, whose own crash could have kept all of
it; nothing is mixed and nothing acknowledged is lost
(`any_cut_of_a_frame_of_self_checked_ranges_is_one_publication_or_none`).

Under a transaction-marker commit policy, a publication that appended matrix
records first writes a commit marker when the log has records after the last
marker, so the matrix records are inside the committed prefix; that marker also
commits any user records appended since the previous marker. A publication
that appended nothing leaves uncommitted user records uncommitted, and a writer
reopen still discards them
(`matrix_only_sync_never_publishes_a_native_tail_that_recovery_will_truncate`).
With transaction-marker formats, `sync()` does not otherwise write a marker:
use `commit_durable()`, or `flush()` followed by `sync()` for `OnFlush` markers.

### The ring and checkpoints

The ring size is set when the matrix is created.
`FormatSpec::with_ring_bytes(bytes)` (`ring_bytes` in `varlit_format!`)
declares it, for keyed storage sharing the ring too; otherwise it is twice
the slot bytes of the declared extents, kept between 256 KiB and 16 MiB and no
larger than the `RecordPayloadLen` limit, and at least 2 MiB when keyed
storage shares it. Keyed storage alone takes 2 MiB, and the ring a log-only
format's [log region](#log-region-publication) brings takes
`FormatSpec::MIN_RING_BYTES` (68 KiB); a declared ring below that is rounded
up to it. A ring larger than 64 MiB (`FormatSpec::MAX_RING_BYTES`) is refused
with `LimitExceeded`. A frame holds at most a quarter of the ring.

A writer may grow the ring by segments appended after its last one, up to
the share of the file `FormatSpec::with_ring_growth_percent` allows
(`ring_growth: P;`, 12 % by default, at most 32 segments), before it
checkpoints to make room. A segment is made durable before the ring names
it.

A checkpoint puts a generation in place only once both ring header slots on
the disk name it as published. A reader writes nothing, not even after a power
loss: it reads the file and lays over it what the header names, so a value put
in place under an older header would show beside values of the generation
before. A checkpoint of the newest generations therefore pays one more
barrier first; the lazy ones of keyed storage leave those generations for the
next checkpoint instead. The frames a checkpoint frees are reused only when
both slots record it, since a power loss can tear the newer one
(`a_crash_keeping_any_writes_while_checkpoints_settle_shows_a_whole_publication`).

### Publications larger than the ring

A publication is not limited by the ring, and its size never grows the
writer's memory. Every staged byte goes from the caller's buffer to the file
when it is staged: into a ring frame while the publication is small, and once
its frames would take more than half the ring (or a reader's overlay could
not hold its ranges, or one range does not fit a frame), into overflow space,
with an on-disk index (a B+tree keyed by target) recording where each range's
newest bytes are. The commit frame then names the index root: one 64-byte
frame whatever the publication's size. The commit is unchanged: the file,
index pages and overflow data included, is synced before the commit frame is
written, so readers see the whole publication or none of it
(`a_sync_larger_than_the_ring_publishes_whole_and_reuses_its_overflow`,
`a_crash_inside_a_streamed_publication_recovers_all_or_nothing`).

Readers look ranges up in the index through a fixed page cache; a checkpoint
walks the index in key order and writes each range in place through a fixed
copy buffer. Before a publication starts an index the writer puts every
published generation in place, so the overflow space earlier indexes used is
free again: repeating a large rewrite reuses the same regions instead of
growing the file. Overflow data is written over only after its generation is
checkpointed and the ring header records that no reader may still read it
(`reclaimed`); a reader that was behind gets `SnapshotExpired`, never
the newer bytes. Regions are whole mebibytes, each at least as long as what
its publication put in overflow space before it (so a long publication takes
a few regions of doubling size) and at most the record payload limit. The
metadata record points at a list of the regions, so a reopened writer finds
and reuses them too.

Overflow space holds only publications: since layout version 3 a tile's
place is computed, so new tiles never go into it.

### Memory

A matrix handle allocates what it needs when it is opened: the ring overlay
(`ring length / 256` ranges), a 256-page index cache, 64 KiB scan and copy
buffers, and cell, bitmap and key-order buffers sized by the format. After
that, writing and committing cells, publishing (through the ring or an
index), following, reading and checkpointing allocate nothing
(`matrix_data_paths_allocate_nothing_after_open`). Region chunks,
ring segments and overflow regions are appended as hole records, without a
buffer of their size; the file's in-memory record index still grows by one
entry for each such record.

When a frame does not fit and the ring may not grow, the writer runs a
checkpoint inside that call. It
chooses the oldest published generations whose removal leaves room for the
frame and at least half the ring free, records in the ring header that the
file is about to hold values of those generations, writes the newest bytes of
each of their ranges in place, syncs, writes a header that moves the ring's
tail past them, and syncs again. A publication that needs a checkpoint
therefore costs two more syncs, or three when the generations it puts in
place include one of the newest (see
[the ring and checkpoints](#the-ring-and-checkpoints)). Nothing runs in the
background.

How many generations one automatic checkpoint takes is a matter of pace, not
of safety. By default it takes the oldest ones until half the ring is free;
`FormatSpec::with_checkpoint_bytes` (`checkpoint_bytes: N;`) lets it stop after
about `N` ring bytes. The order of writes and syncs is the same
(`a_crash_keeping_any_writes_while_checkpoints_settle_shows_a_whole_publication`
runs with both).

`checkpoint()` runs the same work when the caller asks: it syncs, then puts
every published generation in place and empties the ring, with the same two
syncs and the same header order, so a crash during it recovers as one during
an automatic checkpoint does ([API reference](api-reference.md#matrix-api)).

### What readers see

A read-only handle opens its matrix when the handle opens. Its snapshot is the
newest confirmed generation at that moment, one whose frames all verified and
whose commit frame is present: the file as of the last checkpoint, with an
overlay of the ranges published since, read from the ring.
Queries take `&self` and read that snapshot. Readers take no lock and do not
hold back the writer. Each reader is `Send + !Sync` and owns its caches.

`follow(&mut self)` adopts the newest published generation. Its return value
counts record bytes, so a matrix-only publication returns zero; compare
`matrix_generation()`, the number of the published generation the handle
shows, to observe it. A read-write handle's `follow()` returns zero and changes
nothing.

A checkpoint writes in place only generations up to its target, and it records
that target in the ring header before it writes. A reader whose snapshot is
older than that target can no longer read its snapshot from the file and the
ring, so its next read returns `SnapshotExpired { snapshot, checkpointed }`
instead of a mix of generations. `follow()` (or a reopen) moves it to the
newest generation. A reader expires only once a newer generation has been
published after its snapshot and the writer needs the ring space: for later
publications, or for staging that outgrows half the ring and starts an
overflow publication, which first puts the published generations in place
(`a_reader_that_falls_behind_the_ring_is_told_to_follow`,
`a_reader_keeps_its_snapshot_across_publications_and_checkpoints`). A reader
on the newest published generation does not expire however much is staged. An open or
`follow()` whose scan of the ring is overtaken by checkpoints 32 times in a row
also returns `SnapshotExpired`.

A read re-checks the ring header after it has read, and reads again (up to
eight times) if a checkpoint moved under it. A region page or a key batch does
this once for the whole call. A read returns values of the reader's snapshot
or `SnapshotExpired`, never a mix
(`a_page_never_mixes_generations`, `a_key_batch_never_mixes_generations`).

### Crash and reopen

Changes that were staged but not published are lost when the writer is dropped
or the process stops; dropping a writer does not publish
(`reopened_writer_discards_unpublished_matrix_changes`,
`unpublished_and_torn_publications_never_reach_a_reopen`).

Opening a writer reads the ring from the last checkpoint. A generation is
adopted only when all of its frames verify and its commit frame is present;
the scan stops at the first frame that is torn, out of sequence or fails its
CRC, so neither that generation nor any later one is adopted, and the next
publication overwrites its frames. Adopted generations become the writer's
overlay; nothing is moved in place at open, so a reader's snapshot stays
readable across a writer reopen. Each frame records the file length it depends
on; if recovery of the primary cut the file back to its last acknowledged sync
and below that length, the generation is not adopted, and the next publication
takes its number (`a_generation_needing_records_a_recovery_cut_off_is_not_adopted`).

A crash inside a publication leaves either the previous generation or the
whole new one (`a_crash_inside_a_publication_recovers_all_or_nothing`,
`a_crash_while_allocating_chunks_recovers_all_or_nothing`), and a crash inside a
checkpoint loses no published value
(`a_crash_inside_a_checkpoint_keeps_every_published_value`). These tests run
the engine on an in-memory store whose crash keeps the synced bytes plus an
in-order prefix of the later writes, with the next write torn;
`a_crash_keeping_any_writes_while_checkpoints_settle_shows_a_whole_publication`
keeps any subset of them, and also opens a reader on each. None of them is a
storage device's power loss.

`a_killed_writer_leaves_whole_publications` kills a real writer process 12
times at varying points and reopens the real file each time. Every cell must
show one round, the round must be the last acknowledged one or the one after
it, and it must never go back. A reader may show one round less than the next
writer adopts: a publication whose frames are complete in the ring but whose
header update did not happen is finished by that writer's recovery, after
which readers see it. After a power loss a torn header slot can leave the one
before it, so a reader may show an even earlier publication, always a whole
one; no acknowledged publication is lost, and the next writer's open shows
it. A killed process loses nothing the kernel accepted, so
this checks partial sequences of system calls, not power loss.

Storage that grows the file (a tile, overflow or keyed record, a ring
segment, a chunk of a log region) is appended as a record whose header is
written first and whose extent is made after it, so a writer killed between
the two leaves a last record that runs past the end of the file. No
publication names it: a publication names storage only after the append that
made it returned. A reader stops before that record and a writer, or
`open_recover`, cuts it off and appends from where it began, under every
commit policy
(`a_chunk_append_cut_short_by_a_kill_is_dropped_by_the_next_open`,
`an_overflow_append_cut_short_by_a_kill_is_dropped_by_the_next_open`). The
header is one positional write, which a kill or power loss can keep only part
of; once at least its first four bytes reached the file, they carry the
reserved storage block id and the append is recognised and cut the same way.
So is a header of which only a part arrived when the file already has its new
length: one that names storage and does not verify, with nothing but zeros
from there to the end of the file
(`a_growth_cut_off_anywhere_leaves_the_published_generation`).
Storage a publication names is never cut. The ring says how long the file was
when it published, in every format with storage, so a record before that length
that runs past the end has a damaged length, or the file was cut short, and
the open is refused with `CorruptTail`. The ring of an earlier release does not
say; there a header that does not verify, with data after it, refuses the open
with `ChecksumMismatch`
(`damage_to_the_header_of_published_storage_cuts_nothing`,
`damage_to_a_storage_header_of_a_released_file_cuts_nothing`).
Fewer than four bytes name no block. A user record that runs past the end, and
such a short header, are not known to be such an append and are still refused
with `CorruptTail` where the commit policy cannot tell them from a damaged one.
A file whose log is a [region](#log-region-publication) appends nothing but
storage records, so there the end of the file is always such an append: a
header cut to any length, a header whose kept part decodes as something else
or as a storage header of no length when nothing follows it, and zeros where
a header should be with no intact record after them (the file grew and the
header, or the whole append, did not reach the disk) are cut the same way
(`a_torn_tail_of_a_region_file_is_cut_by_a_strict_writer`).

Several storage appends can be pending at a power loss, and any of them can be
lost with a later one kept. In a region file the ring tells such a loss from
damage: its header and its frames record how long the file was when what they
publish was made durable. When a walk fails and every record before that length
is whole, what follows was appended for a publication that never completed;
readers stop before it and a writer cuts it
(`an_unpublished_append_lost_before_an_intact_one_is_cut`). A damaged record
before that length is refused on every route and nothing is cut
(`a_lost_header_of_published_storage_is_damage`), as is a file shorter than
that length (`a_published_storage_record_cut_short_is_refused`) and any damage when the
ring does not read back or does not record the length.

The same holds of an append log whose format has keyed storage or matrix
blocks, no block that goes to the log, and no policy that a log region refuses:
its ring speaks for the whole log
(`a_storage_append_lost_before_an_intact_one_is_cut_from_an_append_log`). What
an application can still append there beside storage (metadata, tombstones,
operations) the ring does not publish, so the `sync` that acknowledges such a
record first makes it durable and records the file's length in the ring header,
which costs that `sync` one more barrier
(`damage_to_acknowledged_metadata_of_a_storage_log_is_refused`). A whole record
appended and not synced is kept: the cut is at the first record that is not
whole. A file with a ring of header version 3 or below, which earlier releases
also write to, keeps the older rule.

The checksums detect accidental corruption, not deliberate rewriting. A ring
header or metadata record whose checksum holds but whose fields are impossible
(offsets outside the ring, unordered or saturated generations, a ring outside
the file) is refused with `InvalidMatrixLayout`
(`a_ring_header_with_impossible_fields_is_refused_not_followed`,
`a_ring_placed_outside_the_file_is_refused`). A region entry or chunk offset
that cannot describe a region, or that puts a tile past `i64::MAX`, is refused
the same way (`a_region_entry_that_cannot_be_a_region_is_refused`); one
rewritten to another valid offset is detected only by `verify_matrix_metadata`,
which checks each tile's header against the place it was read from
(`a_tile_header_that_names_another_tile_is_reported`), and only when tiles
lie at that offset: where none do, the cells read as never written, as below.

No stored object says which tiles were written. A tile whose header magic or
creation generation is damaged is not there for any handle: its cells read
`MatrixNotCommitted`, as cells never written do, and `verify_matrix_metadata`
does not visit it.

### Compaction

There is no matrix compaction; `compact_matrix()` was removed in 0.13.0.
Overwrites happen in place and the ring's size is bounded, so there is
nothing to reclaim. Tiles, once appended, are never removed.

## Keyed Storage Publication

A format that declares `keyed_storage: in_place` keeps its keyed blocks in a
B-tree inside the file and publishes changes to it through its own write-ahead
ring, like a matrix. What a writer puts or removes is visible to that writer at
once and to readers once it is published:

- `sync()` (and `commit_durable()`, after its marker barrier) publishes
  everything staged.
- A put or remove that ends a *round* — it filled the change budget
  (`KeyedStorage::with_change_budget`, default 64 MiB) or the ring — publishes
  everything staged up to and including it before `sync`. A large load is
  therefore several publications, each atomic. In a file with a shared
  [log region](#log-region-publication) no put or remove ends a round: the
  ring also publishes the region's records, which only `sync` stages, so
  `sync` alone publishes.
- A publication pays one barrier. Values it writes straight into space the
  file already held (overflow pages, pages carved from free space) are named
  with their CRC32s in a frame of checks before its commit frame instead of
  being made durable first; a recovery that finds the newest publication
  unconfirmed by the ring header reads them back and drops the publication if
  any did not arrive. Such a publication never returned from its barrier, so
  nothing acknowledged is lost. The writer whose open drops it makes its
  frames unreadable (it writes over each frame's check with its complement)
  and pays one barrier before it writes anything else, so the dropped
  publication stays dropped: a later recovery cannot adopt it when the same
  bytes are written again, nor when a later writer writes frames of the same
  shape over it and a crash keeps only their headers. Every writer's open
  then pays one barrier (the ring header it read may never have been made
  durable, and the one on the disk may still need frames it is about to
  clear), writes zeros over the ring's free space and pays a
  second, so no
  frame a torn or rejected publication left survives to be completed by
  bytes a later writer writes at the same place, in a ring of any version
  (issue #121; an open of a build before this one does not, see the
  [known limitations](known-limitations.md#concurrency-and-publication)).
  A reader, which shows only what the ring header names, writes nothing. A
  publication that appended a record (a new
  block of pages), wrote more than 256 such ranges, or staged a range over
  one of them in the same generation still makes them durable before its
  commit frame: two barriers.
  The ring grows by segments (up to 12 % of the file by default, see
  [the ring and checkpoints](#the-ring-and-checkpoints)) before it checkpoints,
  and once publications fill half of what it may grow to, the writer puts
  them all in place in one pass: a few large checkpoints instead of many
  small ones. That checkpoint has no barriers of its own: its pages become
  durable with the next publication's barrier, the header that moves the
  ring's tail is written after it and becomes durable with the barrier after
  that, and until then a crash still shows the header from before, which
  replays the same bytes from the ring. The ring space it frees is reused
  only once that header is durable; a frame that needs the space sooner
  finishes the checkpoint at once (one or two barriers).
- A freed page is taken again by the next change that needs one. Its new
  bytes go through the ring until a checkpoint, which raises the ring's mark
  before it writes anything in place; only bytes written straight to the
  file wait for the checkpoint to pass the generation that freed the page.
  The writer also raises the mark at the end of every round. A reader whose
  snapshot is older than the mark gets `SnapshotExpired` and must
  `follow()`.

A crash before a publication's commit frame leaves readers and the next open
at the previous publication.

With matrix blocks in the same format, keyed storage and the matrix share one
ring: `sync` publishes both as one generation, and no put or remove ends a
round (it would publish the matrix's staged changes). A `sync` larger than the
ring streams past it into a publication index, still one generation.

## Log Region Publication

A new file of a format that declares no `log_storage` keeps its log records
in a shared log region, not in the append log, where the format can hold one
(`LogStorage::Auto`, the default; `FormatSpec::log_region_by_default()`): it
has log blocks, pins its computed schema hash, and declares none of the
policies a region refuses (transaction markers, index checkpoints, segments,
open digests, header tails, offset chains, an embedded manifest, liveness
flags); a log-only format also needs a record limit its ring fits in.
`log_storage: linear;` keeps the append log, and an existing file
opens in the form it was written in, so a file written by 0.13 or with the
append log keeps it. A release before 0.14 does not read a file with a
region. The format of the region is in the
[design note](design/log-as-matrix.md#the-format-of-a-shared-log-region).

- **Visibility.** A push writes its record into the region at once, but
  readers see it only from the `sync` that publishes it: `sync` stages the
  region's tail entry into the same ring generation as the matrix and keyed
  changes, so a reader and a crash see all of them or none. `flush` and a
  writer's drop publish nothing; a writer dropped without `sync` leaves none
  of the records it pushed since the last one.
- **The ring.** The region is published through the format's ring: the
  matrix's, keyed storage's in a format without matrix blocks, or, in a
  log-only format (no matrix blocks, no keyed storage), a ring of its own of
  `FormatSpec::MIN_RING_BYTES` (68 KiB) unless the format declares
  `ring_bytes`. A log block declared `log_region = own` keeps its records in
  a region of its own; one `sync` publishes every region.
- **Barriers.** A publication whose log records went into chunks of the
  region the file already held pays one barrier: the ring records a CRC32 of
  their bytes, and a recovery that finds the publication unconfirmed reads
  them back and keeps the publication before it when they did not all
  arrive. A publication that appends a chunk of the region, puts more than
  32 MiB of log records under such checks, or records more than 256 checks
  pays two, as when it appends any other record
  ([one barrier](design/log-as-matrix.md#what-step-5-changes-one-barrier)).
- **Hash chain.** With `hash_chain` declared, `sync` folds the records into
  the chain and stores its head in the region's tail entry, in the same
  publication.

## Append-Log Transaction Markers

Append-log transaction markers follow the same explicit durability principle.
`commit()` writes a logical visibility marker for
`transaction_marker(explicit)` formats, but it is not a hidden fsync barrier.
Use `commit_durable()` when the marker itself must only be published after
commit-covered records, embedded manifest data, and index checkpoints have been
flushed and synced.

The durable append-log order is:

1. write commit-covered records, manifest, and index checkpoint as needed
2. flush and `sync_data` those bytes
3. write the commit marker
4. flush and `sync_all` the marker

Then readers may adopt the marker, and any staged matrix or keyed-storage
changes are published as their own generation, with their own barriers.
A writer that changes both can therefore be seen half-done, by a follower and
after a crash; [one publication over the ring and the log](design/one-publication.md)
lists where. A shared [log region](#log-region-publication) publishes log
records with the matrix and keyed changes in one `sync`, but holds no
transaction markers: a transaction-marker format keeps the append log and
this split.

In a chained log the link the commit adds is one of its records: it is written
before the barrier of step 1, never beside the marker
(`a_chain_link_is_durable_before_the_marker_that_commits_it`).

A crash between steps 1 and 2 can leave the file longer than the bytes that
reached the disk: a filesystem may persist the new length before the data, and
the missing bytes read back as zeros. Everything past the file's latest
marker is uncommitted, so a record there whose footer does not decode is cut
on the same terms as one whose checksum fails, on every open route
(`a_zeroed_uncommitted_tail_does_not_block_a_transaction_open`). A walk
learns which marker is the latest only by looking past the damage: a commit
marker that frames and verifies after it makes the damage part of committed
transactions, and it is refused on every route and nothing is cut
(`a_zeroed_header_inside_committed_transactions_is_damage`). Zeros in the
place of a whole record header are a torn tail under every commit policy, not
only this one, when nothing intact follows them: no writer produces an
all-zero header, since every block version is at least 1, so readers stop
before it, a strict open refuses it with `CorruptTail` and
`recovery: truncate_tail` cuts it (`a_zero_filled_tail_is_a_torn_tail`,
`a_lost_header_whose_payload_reached_the_disk_is_a_torn_tail`). A header
whose first bytes were lost and whose rest reached the disk has block version
0 too, and is the same torn tail (`a_lost_head_of_the_last_header_is_a_torn_tail`,
`a_lost_head_of_a_large_last_header_is_a_torn_tail`). What follows the torn
last append of a crash is its own bytes; what follows damage inside the file
is intact records, so a record that frames and verifies after the header
(under this policy, a commit marker) makes it damage, refused on every route
(`a_zeroed_header_with_records_after_it_is_damage`). The same bytes appear
when a power loss drops an earlier record of the last unsynced batch and a
later one reaches the disk; without a commit marker nothing tells that apart
from damage, so it is refused too, as 0.13.6 refused it, and nothing is cut.
A header naming a
record that runs past the end of the file is cut short like any record that
does when nothing whole follows it. With a commit marker after it under this
policy, or without one a record whose payload its checksum verifies, its
length is damaged: it is refused with `ChecksumMismatch` and nothing is cut
(`a_length_naming_an_end_past_the_file_with_records_after_it_is_damage`,
`a_damaged_record_length_before_later_commits_is_reported`). The bytes after
the header of a torn append are its own, so nothing weaker counts: a format
with `integrity: none` and no commit marker is cut there as before.
Bytes of the torn record that merely read as headers are read back and fail
their checksum, at any length of it that reached the disk
(`a_torn_record_whose_first_bytes_resemble_headers_is_cut_at_any_length`).
A run of bytes is read back only when what follows the record it names is a
record, the end of the file or a torn append, so a payload that is a table of
small integers, which reads as a header every few bytes, costs the search a
header read each (`a_lost_header_before_a_table_of_small_integers_is_a_torn_tail`,
`a_lost_header_before_a_table_with_records_after_it_is_damage`).
Reading them back is bounded, as every such search is; a torn record with
more of them than the bound reads is cut as the torn tail it is, where a
search for records after a lost header refuses instead
(`a_torn_record_of_more_header_like_bytes_than_are_read_back_is_cut`).
A `follow` does not make this search: the writer it follows is inside that
record, and the follow stops before it
(`a_follow_stops_before_a_half_written_record_at_every_length`).
A record whose header
reached the disk and whose payload did not is still a checksum mismatch, which
only this policy can tell from damage to a committed record. That holds
whichever field of the torn bytes an open reads first: a record whose fields do
not decode (a chunk header, a compression envelope, a commit marker) is checked
against its stored checksum, and a mismatch is reported as one
(`a_lost_payload_of_a_chunked_last_record_is_a_checksum_mismatch`).
That checksum is read on the record's own terms: a payload larger than the
read limits allow is not read, and the record's first error stands
(`a_record_the_limits_refuse_is_not_read_to_classify_its_damage`). The
search for an intact record after damage is charged to `ScanBytes` like the
walk, and reading candidates back may cost at most twice the bytes searched;
a search that reaches that bound has not shown that nothing intact follows,
and refuses instead of cutting
(`a_tail_of_headers_that_only_resemble_records_is_not_searched_without_end`).
Without a transaction marker, a record whose footer is all zeros - a footer
that never reached the disk - is cut on the same terms where the walk may stop
before an unfinished record (under `record_footer`, whose footer is the
record's commit, on a follow, and under `recovery: truncate_tail`): when
nothing intact follows it (`a_zeroed_footer_of_the_last_record_is_a_torn_tail`),
and never when intact records do
(`a_zeroed_footer_with_records_after_it_is_damage`). A footer whose bytes were
written but do not decode is damage even on the last record, and nothing is
cut (`a_written_but_invalid_last_footer_is_damage`).

### What a marker proves

`commit()` and `flush()` write the marker with no barrier between it and the
records it commits, so after a power loss the marker can be in the file while
part of a record before it is not. A marker by itself therefore proves nothing
about the bytes before it. Each marker of a format that is neither
`single_barrier` nor `linked` names a *proven end*: every byte before that
offset was whole and under a completed storage barrier of the writing handle
when the marker was written. `commit_durable` completes its barrier before
the marker, so its marker names its own offset; a marker written by `flush()`
or `commit()` names the end of the file at the handle's last `sync()`,
`commit_durable` or checkpoint, and `0` in a file no barrier has covered.

Under `transaction_marker(on_flush)`, `sync()` and `close()` commit what was
appended since the last commit: they write the marker as `flush()` does and
then complete the barrier, so what they return success for is committed and
stored (`crates/varlit/tests/sync_commits.rs`). A crash inside the call can
tear the transaction, as after a `flush()`; `commit_durable()` completes a
barrier between the records and the marker too. Under
`transaction_marker(explicit)` they commit nothing: the records are stored,
no reader sees them, and the next writer open cuts them unless a
`commit()` or `commit_durable()` follows.

A record that does not verify is then one of two things
(`crates/varlit/tests/marker_proven_end.rs`):

- **Before the proven end of a whole marker after it: damage.** A crash
  cannot tear what a barrier covered. Recovery refuses it
  (`ChecksumMismatch`), no open cuts it, and the transactions after it stay.
- **Past the proven end of every marker: a torn transaction.** A writer open
  and `open_recover` with `truncate_tail` end the file before it, with every
  transaction after it: none of those was under a barrier either. What the
  last barrier covered is kept. The first transaction of a file is no
  exception: until something is synced, damage in it cannot be told from a
  crash, and a writer open cuts it.

The index segment and the open digest a commit point writes behind its marker
are kept with it, and a crash can tear them alone. A writer open reads them
back too and cuts a torn one, with what follows it: they hold nothing the
records before them do not say
(`a_torn_segment_behind_the_newest_marker_is_cut`).

A rewritten generation (`replace_block`, `replace_rewrite`, `defragment`) is
synced whole before it is published, and its markers are built again for the
records they follow there: each names its own offset, or for `single_barrier`
its own anchor, count and chain
(`crates/varlit/tests/commit_markers_after_rewrite.rs`).

A marker is written before the `sync()` that covers it, so it cannot say so
itself. The [published end](spec.md#published-end) does: after a barrier its
slot names the newest marker the barrier covered, in every
`transaction_marker` format. Nothing at or before that marker can be torn. A
record there that does not verify is damage: an open refuses the file or keeps
the record, whose read reports the mismatch, and never cuts at or before the
marker, whatever `recovery` says (`crates/varlit/tests/synced_after_flush.rs`
flips every third byte of the synced log on six open routes). Records whose
own checksums hold but which are not the ones a single-barrier marker counted
would read as values, so they refuse the file
(`a_stale_record_under_a_whole_marker_uncommits_the_transaction`). The slot is
not synced on its own: after a power loss right behind a `sync()` it may still
name the marker before, and an open then judges the records past that one by
their markers alone.

A read-only open does not verify payloads and does not change the file: it
shows the transactions up to the newest marker, and reading the torn record
reports `ChecksumMismatch`. A record whose header is lost is found by every
open: a reader shows what precedes it.

A writer continues only past whole records, because its next barrier proves
everything before it. A writer open therefore reads, with their checksums,
the records between the newest marker's proven end and that marker. Two rules
keep that read short without adding a barrier to every commit: a marker is
preceded by a `sync_data` once the file runs 64 MiB past its proven end, and
a writer that found more than 1 MiB unproven when it opened completes one
before its first marker. A workload that commits with `flush()` and never
syncs pays one barrier per 64 MiB written; one that calls `sync()` or
`commit_durable` pays none of its own. The read costs about what the open's
scan of the same records costs: measured on 20,200 records of 80 bytes
committed with `flush()` alone, a writer open ran 93 M instructions where
0.13.7 ran 40 M; the same file committed with `commit_durable` opens in
41 M.

A file whose newest marker is the bare `VCMT` of 0.13 and earlier is read
with its markers taken for what they were: proof of everything before them.
What 0.13 left in it cannot be told apart afterwards, so a page that release
lost before one of its unsynced markers is still refused on every route. A
writer of this release does not add to that: before the first marker it
writes to such a file it runs `sync_data`, and that marker names the whole
file before it as proven. Every transaction written from then on is
recovered as in a file this release created. A 0.13 release refuses a file
that holds the new marker (`InvalidCommitMarker`) and leaves it unchanged,
whether this release created the file or continued it.

### Transaction limit

A transaction is everything appended since the last marker, and a writer
open cuts an uncommitted tail with one `set_len` whose cost grows with the
tail: the file system frees its extents one by one (about two seconds for
4 GiB on ext4). Every `transaction_marker` format therefore bounds a
transaction. Before a push, delete, merge op, metadata record or batch
chunk appends to a transaction that already holds the limit, the writer
commits it on its own: with `commit()`'s marker, or under `linked` with
`commit_durable()`'s, since a linked writer open checks only
`LINKED_COMMIT_BOUND` past the published end and only a durable commit moves
that end. A crash then leaves at most about the limit to cut.

- The limit is `max_transaction_bytes: N;` in the DSL
  (`FormatSpec::with_transaction_limit(TransactionLimit::Bytes(N))`), at
  least `TransactionLimit::MIN_BYTES` (4096). It is 4 MiB
  (`TransactionLimit::DEFAULT`) when not declared.
- A transaction larger than the limit is no longer atomic: its pieces are
  committed one by one, and a crash keeps the pieces committed before it.
  `commit`, `commit_durable`, `flush` and `sync` return
  `CommitOutcome::Split { last, auto_commits }` for the transaction they
  close when the writer committed pieces of it, `Committed(info)` when they
  committed it whole, and `NotCommitted` when they wrote no marker.
- `max_transaction_bytes: inf;` (`TransactionLimit::Unbounded`) keeps every
  transaction whole, and with it the open cost that grows with the
  uncommitted tail.
- The auto-commit runs before the record. When it fails, the push fails
  with nothing of its own written, so a retry appends the record once.

The limit is a writer setting: it is not part of the schema hash or the
manifest, and files written under one limit open under any other.

### Single-barrier commit

`transaction_marker(on_flush, single_barrier)` /
`transaction_marker(explicit, single_barrier)` drop step 2: records and marker
are written and made durable by one `sync_all`. Storage may then persist the
marker without some bytes before it, so the marker (v2 payload `VCM2`) names
what it commits: the newest marker known durable when it was written (its
*anchor*, the last marker a completed `commit_durable` or `sync` barrier
covered), and
the count and order-sensitive checksum chain of every record after the
anchor's commit point. Every open route (scan, segment chain, header tails,
open digest) verifies the newest marker's run of records with full checksums
before treating it as a commit point; `crates/varlit/tests/single_barrier_commit.rs`
covers the scan, lazy-or-scan, header-tails and anchored routes. A run that does not verify is not
committed: the file ends at the newest commit point that does verify, a
read-only open shows exactly that prefix without changing the file, and a
writer open truncates the rest. That commit point is the anchor's, or that of
a non-durable `commit()` marker after it whose own records all arrived: such a
marker names the same anchor and its own count and chain, so a tear of a later
transaction does not take it back
(`a_tear_of_the_newest_transaction_keeps_the_whole_ones_before_it`), and a
tear of an earlier one takes back every marker after the tear. A newest
marker that does not itself verify commits nothing and the marker before it
is judged in its place
(`a_torn_newest_marker_commits_nothing_and_takes_nothing_back`). Only what
was written after the anchor can be torn: a whole marker whose anchor no
longer verifies is damage, and the open is refused with the file unchanged
(`a_damaged_anchor_is_refused_and_nothing_is_cut`), as is a record before
the anchor when it is read
(`damage_before_a_synced_marker_is_not_a_torn_transaction`).
Whatever part of a record was lost, header and footer included, a marker
proves it was durable only when its anchor lies past the record
(`any_part_of_a_record_lost_beside_its_marker_uncommits_the_transaction`).

The mode requires `integrity: crc32_with_header` (so every byte of every record
is under a checksum open can check) and refuses `recovery: mark_tail`. A writer
handle pays one extra `sync_all` before its first record, so that what an
earlier handle left unsynced is durable before it becomes the anchor. Strict
`open_*_lazy` routes return an error for an unverified newest transaction;
`*_lazy_or_scan` falls back to the scan.

Opening a single-barrier file re-reads every record of the newest
transaction, so its cost grows with that transaction; a writer open also
walks back over an uncommitted tail that has no marker after the newest
anchor. Linked commits, below, have neither cost.

### Linked commit

`transaction_marker(on_flush, linked)` / `transaction_marker(explicit,
linked)` give native files the stream format's commit: one storage barrier per
durable commit, no per-record footer, and opens whose cost depends on neither
the file's size nor any transaction's. The design note is
[linked commits](design/linked-commits.md).

- **The marker.** A linked marker (v3 payload `VCM3`) names where its link
  starts (the end of the previous marker) and how long it is, and carries
  the CRC-32 of every logical byte in the link, record headers included. A
  link longer than `LINKED_COMMIT_BOUND` (4 MiB) carries no CRC; under the
  default [transaction limit](#transaction-limit) a writer commits durably
  before a transaction grows past it.
- **`commit_durable`** (and `sync` under `on_flush`) writes the marker, takes
  one barrier, then publishes its end. When the commit leaves more than the
  bound between the previous durable end and its own, a second barrier makes
  the published end durable before the call returns.
- **`commit` and `flush`** (under `on_flush`) write a marker and publish
  nothing: readers see those commits after the next durable commit or
  `sync`, as stream readers saw only synced data.
- **Readers** adopt the published end without checking anything: every
  published end was written after a barrier. They frame from the newest
  anchor to it, at most one anchor spacing.
- **A writer open** frames forward from the published end through at most
  the bound, keeps everything up to the last marker whose link verifies, and
  cuts the rest. An acknowledged durable commit always ends within that
  window. When a durable marker's link fails and a later marker follows, the
  failed bytes were behind a completed barrier: the open returns
  `ChecksumMismatch` instead of cutting them.
- **After a barrier that failed**, no commit of any kind writes a marker
  before a barrier completes, because a later marker is that proof. A
  `commit` or `flush` then takes one, and returns its error with nothing
  committed if it fails too.

The mode requires anchors and refuses the options that would walk history
or rewrite bytes a marker has hashed: `segment_on_flush`,
`open_digest_on_flush`, `header_tails`, `recovery: mark_tail`, matrix blocks,
keyed storage, and record replacement or defragmentation. It needs no
particular integrity policy. `crates/varlit/tests/linked_commits.rs` writes
each crash state the protocol allows.

Matrix `commit_*` calls stage commit bits without a sync. A reader sees them
only after a publication (see "What a publication is" above).

## Ordered Barrier Policy

The ordered barrier is opt-in per call rather than a format declaration, and is
intended for workflows that emit live progress only after durable commit.
`VarlitFile::write_matrix_cell_durable(key, value, hook)` runs the sequence with
file-handle `sync_data`/`sync_all`;
`write_matrix_cell_durable_with_barrier(key, value, &mut barrier, hook)`
substitutes a caller-supplied `MatrixDurabilityBarrier` for the two sync phases.
There is no `durability:` key in `varlit_format!` — the macro refuses one with
`unsupported varlit_format key` — and the hook is a closure argument rather than a
declared option.

The durable cell API runs:

1. stage the new slot (payload and CRC32) and clear the cell's commit bit,
   as `write_matrix_cell()` does;
2. call the data barrier;
3. stage the commit bit, as `commit_matrix_cell()` does;
4. call the commit barrier;
5. `sync()`: publish every staged matrix change as the next generation (see
   "What a publication is" above);
6. invoke the post-commit hook.

The barrier callbacks receive the primary file, which holds the matrix and its
ring. They must only synchronize it, not seek or write. Both callbacks precede
publication, so a fresh reader still sees the previous generation while they
run (`matrix_durable_barrier_observes_data_then_commit_sync_then_hook`). A
callback failure is returned as is, poisons the writer, and leaves readers on
the previous generation
(`barrier_failures_before_generation_publication_leave_readers_unchanged`).
Before step 5 the staged slot and commit bit are in a tile no publication has
written, in uncommitted ring frames or in overflow space, none of
which a reader or an open adopts, so the barriers alone do not make the new
value durable; the publication's commit frame and its sync do. Other staged matrix changes are published with the
cell.

## Hook Contract

The post-commit hook receives storage facts only:

```rust
pub struct MatrixCommitEvent {
    pub block_id: u32,
    pub category: &'static str,
    pub key: MatrixKey,
    pub slot_offset: u64,
    pub slot_len: u64,
}
```

Hook behavior is caller-owned. Varlit should not interpret progress messages,
network delivery, UI updates, or domain side effects.

If the hook fails after durable commit, the data remains committed. The error is
reported to the caller as a post-commit failure, not as a storage rollback.

That distinction is now in the type, not only in this document (F-04). A hook
failure returns
`Error::MatrixCommittedButHookFailed { event: Box<MatrixCommitEvent>, source }`,
the same shape as `PublishedButParentSyncPending` and
`ReplacePublicationIndeterminate`. Retrying the whole call after this variant
repeats the durable write and re-runs the hook, which is how a result-driven
retry used to duplicate external work. The carried event is the one the hook
was given; it is built from the cell's tile position before the commit, so
producing it cannot fail for a cell that is already durable.

If step 5 fails, the writer is poisoned and the hook does not run. When the
handle's matrix generation had not advanced at the failure, the result is
`MatrixPublicationUncertain`: the frames may or may not be on disk, and the
next writer open decides whether the generation counts. Reopen and inspect the
confirmed generation before retrying the write. When the generation had
advanced (the ring header was written and a later step of `sync()` failed,
such as the created pathname's parent-directory sync), the result is
`MatrixCommittedButDurabilityUnproven`. A successful publication followed by a
hook error returns `MatrixCommittedButHookFailed`; retry the notification
rather than the write.

## Allocator Failure And Published Outcomes

Published-outcome errors must preserve the distinction between a failed operation
and an operation that completed but needs recovery or notification. Allocation
refusal must not turn the latter into an apparently retryable append.

`write_matrix_cell_durable` reserves both boxes with `try_box`: the error box
before the working cell is written, the event box after that write and before
the cell is committed. The error box initially holds a scalar placeholder;
a later failure moves its actual source into that already allocated slot, so
both boxes keep their existing public types without a post-commit allocation.
The hook receives a clone of the event. A refusal of either reservation returns
before the cell is committed; a post-commit hook failure still returns
`MatrixCommittedButHookFailed` (both checked in
`crates/varlit/tests/fallible_publication.rs`). The successful durable-write
path pays these two allocations.

Record append, index publication and replacement errors use fallible boxing.
If detailed source/path storage cannot be allocated, they return
`Error::ErrorContextAllocationFailed` with an inline `AllocationFailureContext`:
append/commit sequence, published index, replacement rebind (including pending
parent sync), published replacement, or experimental reuse generation and its
uncertainty. Details can be lost; the completed/uncertain outcome is retained.
A caller must inspect that outcome before retrying.

This replaces the earlier abort-on-error-box policy. Preallocation of a scalar
placeholder makes it possible to reserve space before the eventual source error
exists; recursion in `Error` does not prevent allocating that box in advance.

These paths do not prove global allocation safety. Existing public `Clone` and
infallible convenience APIs remain compatible, `BTreeMap` allocation is deferred,
and formatting, application codecs/callbacks and other dependency internals need
separate coverage. An allocator that aborts internally, reference-count overflow,
an OS OOM kill or a power loss cannot be converted to an ordinary Rust error by
these helpers. Other allocation errors also retain their existing writer
poison/recovery rules; there is no blanket promise that retrying is safe.

## Drive Cache Flush (`DeviceFlush`)

Every durable sync in the library (native commits, stream `sync()`, matrix
and keyed publications, rewrites, created-pathname and parent-directory
syncs) runs under the format's `DeviceFlush`:

| Setting | Sync on Apple platforms | Elsewhere | A completed sync survives |
| --- | --- | --- | --- |
| `Full` (default) | `fcntl(F_FULLFSYNC)`: flushes the drive's write cache | the platform's sync | power loss, on drives that honour the flush |
| `Os` | plain `fsync(2)`: the data has left the OS but may sit in the drive's volatile cache | same as `Full` | a process or OS crash; a power loss can lose or reorder writes the sync reported complete |

`Os` is what SQLite does on macOS by default (`PRAGMA fullfsync=OFF`). It
trades that power-loss window for latency: on the Apple M4 the benchmark ran
on, one `F_FULLFSYNC` took about 4 ms. Declare it in the DSL with
`device_flush: os;` or set it on a spec with
`spec.with_device_flush(DeviceFlush::Os)`. It is runtime policy, like read
limits: it is not stored in the file and not part of the schema hash, so a
file written under one setting opens under the other and the bytes are the
same. `DeviceFlush::differs_on_this_platform()` says whether it changes
anything on the build target.

## Sync Granularity

The first implementation may use file-handle `sync_data`/`sync_all` primitives
for portability. Later implementations can add platform-specific range syncs
without changing the logical barrier.

With the default `FileMatrixDurabilityBarrier`, `write_matrix_cell_durable`
calls `sync_data` on the primary file as the data barrier and `sync_all` as the
commit barrier, then publishes with the publication's own sync (two if the
write appended a region chunk), then invokes the hook. The first write of a
generation into a tile no publication has written pays one more barrier
before it.
`write_matrix_cell_durable_with_barrier` takes a caller-supplied
`MatrixDurabilityBarrier` for the two barrier phases, which lets tests and
policy adapters record or replace them; the publication's sync is not part of
the barrier.

Per-record or per-cell fsync is not the default. Ordered barrier is chosen only
when callers need the stronger completion semantics.

## Resume State

Varlit keeps no resume companion for a matrix. The matrix sidecar API
(`write_matrix_sidecar`, `read_matrix_sidecar*`,
`matrix_sidecar_resume_signal`, `matrix_verified_sidecar_resume_signal*` and
`MatrixSidecarManifest`) was removed in 0.13.0. `matrix_resume_signal(category)`
reports a category's commit progress; a caller that needs resume state stores
it in its own records or matrix aux, which publish with the matrix.

## Acceptance Tests

Durability tests should use an injectable sync/hook recorder so ordering can be
verified without depending on real crash behavior:

- data sync occurs before commit sync
- commit sync occurs before post-commit hook
- hook failure does not clear a committed bit
- default policy does not perform per-cell sync

The injectable recorder verifies that a fresh reader still sees the previous
generation during both barrier callbacks, and sees the new generation after success.

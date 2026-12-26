# Matrix Recovery Model

This document describes how a tiled matrix detects damage, what it reports, and
the primitive actions that repair it. Varlit reports facts and offers primitive
actions; callers choose domain policy. Crash recovery of the write-ahead ring
(which publications survive a crash) is described in the
[durability model](durability-model.md#crash-and-reopen).

## What Is Checked

Keyed storage shares the matrix's ring when a format declares both, but
never its tiles: its pages are
checked as the [spec](spec.md#page-identity) describes, by their checksums,
which cover each page's offset, and by the generations each page is stamped
with, so a page a recovery or a lost write left older than the tree around
it is refused when it names a page freed since.

A matrix lives inside the primary file as internal records: a metadata record,
the write-ahead ring, and each block's region of tiles. Each check below is in
the code path named; nothing else is checked.

| Stored object | Check | Where | Failure |
| --- | --- | --- | --- |
| Metadata record (extents, ring position and length, creation nonce) | magic, layout version, block count, growing flag, CRC32, ring length within the format bounds | every matrix open | `InvalidMatrixLayout` |
| Ring header (two slots) | magic, version, CRC32 per slot; the valid slot with the higher sequence is used | every open, follow and read | `InvalidMatrixLayout` when neither slot is valid after retries |
| Ring frame | magic, generation sequence, length, the file length it depends on, and a four-byte check: by ring version, a CRC32 over the frame (1, 2), also over the check of the frame before it in its generation (3), or a CRC32 over the link, the frame header and the XXH3-64 digest of the rest of the frame (4, what this build creates; [spec](spec.md#write-ahead-ring)) | every scan of the ring (writer open, reader open, follow, checkpoint) | the scan stops there; that generation and later ones are not adopted |
| Tile commit bitmap | CRC32 over the bitmap | every read that consults it, every commit-bit change, `matrix_resume_signal` | `InvalidMatrixLayout` |
| Tile header (layout version, block id, tile coordinates) of a tile that is there | CRC32, and the coordinates against the place the tile was read from | `verify_matrix_metadata()` only | a `Recoverable` finding |
| Tile header magic and creation generation | none: they decide whether a tile is there, and one that is not reads as never written | — | — |
| Cell slot (payload and its CRC32) | CRC32 of the payload | cell reads when the read-validation policy checks data CRCs (by default unless the format declares `integrity: none`); `commit_matrix_cell()` always | `MatrixChecksumMismatch` |
| Region entries (tiles per record, stride, chunk offsets) | tiles per record and chunk 0 nonzero; a tile's end within `i64::MAX` | every matrix open; every tile lookup | `InvalidMatrixLayout` |
| Fresh-tile area | CRC32 | every writer open, reader open and follow | `InvalidMatrixLayout` after eight reads |
| Single and per-channel commit flags, aux bytes | none | — | — |

Every slot stores the CRC32 of its payload whatever the integrity policy, so
the per-cell evidence that `rebuild_matrix_commit_from_crc` uses is present in
every tiled matrix. An unwritten slot is all zero, and a written slot never
is: a nonzero payload is not, and the CRC32 stored after an all-zero payload
is not zero. So a written slot is told apart from an unwritten one without
extra state. `commit_matrix_cell()` refuses
an unwritten slot with `MatrixCellNotWritten` and a slot whose CRC32 does not
match with `MatrixChecksumMismatch` (`a_zero_valued_cell_can_be_committed`,
`a_cell_never_written_still_refuses_to_commit`).

## Classification

```rust
pub enum MatrixCorruptionSeverity {
    Fatal,
    Recoverable,
    Advisory,
}

pub enum MatrixCorruptionKind {
    Header,
    Layout,
    CommitMap,
    Slot,
    Sidecar,
}
```

The tiled implementation produces one kind of finding: a `Recoverable`
`CommitMap` finding from `verify_matrix_metadata()` for a tile whose header or
commit bitmap fails its check. The other kinds and severities remain in the
public enums but no current code path produces them. Damage found by an
ordinary read is returned as that read's error, not recorded as a finding.

## Recovery Report

```rust
pub struct MatrixRecoveryReport {
    pub findings: Vec<MatrixRecoveryFinding>,
    pub recommended_actions: Vec<MatrixRecoveryAction>,
}

pub enum MatrixRecoveryAction {
    ClearCell { category: String, key: MatrixKey },
    ClearCategory { category: String },
    RebuildCommitMap { category: Option<String> },
    Resume,
    Restart,
}
```

An open runs no verification pass and holds no findings;
`matrix_recovery_report()` was removed in 0.13.0. `verify_matrix_metadata()` visits
every tile that exists in the handle's view, checks its header and commit
bitmap, and returns a report with one `Recoverable` `CommitMap` finding per
damaged tile and one `ClearCategory` recommendation per category that has a
damaged tile. It reports; it does not block later access, and its cost is
proportional to the written tiles. `diagnose_file` runs the same check on a
matrix file and reports each finding as `file.matrix.recovery_finding`, or
the error `file.matrix.verification_failed` if the check itself fails.

There is no quarantine. `MatrixCommitQuarantined`, `MatrixFatalCorruption` and
`FormatSpec::with_matrix_fatal_forensics()` were removed in 0.13.0.

`apply_matrix_recovery_action` runs `ClearCell` as
`clear_matrix_cell_by_category` and `ClearCategory` as `clear_matrix_category`.
It refuses `RebuildCommitMap` with `InvalidFormatSpec` because the rebuild needs
the block type: call `rebuild_matrix_commit_from_crc::<T>()`. `Resume`,
and `Restart` are caller decisions and do nothing. `DiscardSidecar` was
removed in 0.13.0 with the matrix sidecar API.

Every action is a writer call. Its changes are staged like any other matrix
change and reach readers at the next publication (`sync()`); a reader that is
open keeps its snapshot until it follows.

## Recovering A Damaged Commit Bitmap

A tile whose commit bitmap fails its CRC32 makes every read of that tile's
cells, every write, commit or clear of one of them, and the category's
`matrix_resume_signal` fail with `InvalidMatrixLayout`. Cells in other tiles
of the category stay readable.

`clear_matrix_category(category)` reads each tile's bitmap without checking
it, sets every bit to zero, reseals the bitmap and returns how many bits were
set. It is the operation that recovers a damaged bitmap.
`rebuild_matrix_commit_from_crc::<T>()` also rewrites each tile's bitmap whole
without reading its old bits.

`damage_in_place_is_reported_and_a_category_clear_recovers` flips a bitmap
bit, checks that a read fails and that `verify_matrix_metadata()` reports a
finding, then, in one writer session with no reopen, clears the category,
rebuilds it from the slot checksums, syncs, and reads both cells back.

## Rebuild Commit Bits From Slot Checksums

`rebuild_matrix_commit_from_crc::<T>()` visits every tile of `T`'s block that
exists, reads all of its slots, and rewrites its commit bitmap: a bit is set
exactly when the slot's stored CRC32 matches its payload. It returns the
number of cells committed afterwards. Growing and fixed matrices are handled
the same way.

A matching CRC32 shows that the slot was written and is intact. It does not
show that the cell was committed before the damage. A cell written and never
committed, or committed and later cleared with `clear_matrix_cell`, keeps its
bytes and is committed by the rebuild. Clear or rewrite such cells afterwards
if that matters. A slot whose payload no longer matches its CRC32 is left
uncommitted. The CRC32 detects accidental damage, not deliberate rewriting.

## Cell And Category Clearing

Clearing a cell or a category changes only commit bits. Slot bytes stay, so
committing a cleared cell again without a new write makes its old value
visible again. Reads of a cleared cell return `NotCommitted` /
`MatrixNotCommitted`.

The writer API is `clear_matrix_cell::<T>(key)`,
`clear_matrix_cell_by_category(category, key)`, `clear_matrix_category(category)`
and `MatrixRecoveryAction::ClearCell` / `ClearCategory` through
`apply_matrix_recovery_action`. `clear_matrix_category` returns the number of
commit bits it cleared and counts zero on a second call
(`matrix_recovery_clear_category_and_cell_actions_are_applied`,
`clearing_a_category_counts_the_open_chunk_and_reaches_a_written_one`). It
reaches every tile of the category, including tiles past a growing
dimension's declared extent (`the_bulk_clear_reaches_every_written_chunk_and_reaches_the_file`).

This is the action for localized slot damage: keep the file, hide the
affected cells, and leave recomputation to the caller.

## Resume Signals

```rust
pub enum MatrixResumeSignal {
    Clean,
    Partial { committed: u64, total: u64 },
}
```

`matrix_resume_signal(category)` returns `Clean` when none or all of the
category's cells are committed and `Partial` otherwise. The caller decides
whether to resume, restart, or discard. Varlit keeps no resume companion: the
matrix sidecar API and the sidecar-only signals `ResumeAvailable`,
`RestartRecommended` and `DiscardRecommended` were removed in 0.13.0. Resume
state a caller needs goes in its own records or matrix aux, which publish with
the matrix.

## Tests

- `damage_in_place_is_reported_and_a_category_clear_recovers`
  (`crates/varlit/tests/matrix_tiles.rs`): a flipped slot byte is
  `MatrixChecksumMismatch` for that cell only; a flipped bitmap byte fails the
  tile's reads and is a `verify_matrix_metadata()` finding; a category clear
  followed by a CRC rebuild recovers both cells.
- `unpublished_and_torn_publications_never_reach_a_reopen`
  (`matrix_tiles.rs`): a damaged newest ring frame is not adopted, and the
  publication before it stands.
- `matrix_recovery_clear_category_and_cell_actions_are_applied`
  (`crates/varlit/tests/matrix.rs`): clear-category and `ClearCell` hide
  committed cells; the resume signal afterwards is `Clean`.
- `a_rejected_publication_of_a_page_is_not_adopted_when_the_page_is_written_again`
  and `a_crash_while_a_rejection_is_made_durable_leaves_it_rejected`
  (`crates/varlit-core/src/matrix_tiles/tests.rs`): a publication a
  writer's open dropped, because bytes it wrote in place did not arrive,
  stays dropped when those bytes are written again, whatever a crash
  inside that open keeps.
- `a_commit_frame_is_not_adopted_after_another_writers_first_frame`,
  `a_middle_frame_of_another_writer_is_not_adopted` and
  `any_frames_two_crashed_writers_leave_are_one_publication_or_none`
  (`crates/varlit-core/src/matrix_tiles/tests/chain.rs`): each frame after
  the first checks the frame before it, so frames a writer left in the ring
  without publishing them are never adopted together with frames of a later
  writer. A ring of header version 1 or 2 keeps its unchained rule and stays
  exposed to this (see the [known limitations](known-limitations.md)).
- The ring crash tests in `crates/varlit-core/src/matrix_tiles/tests.rs`,
  listed in the [durability model](durability-model.md#crash-and-reopen).
- `a_frame_mixed_from_the_pieces_of_two_writers_is_not_adopted` and
  `a_torn_frame_over_an_older_frame_of_its_layout_is_not_adopted`
  (`crates/varlit-core/src/matrix_tiles/tests/chain.rs`): a ring frame larger
  than 64 KiB, written in pieces, whose crash kept its header and last piece
  over a stale piece of another frame of the same layout, is not adopted in
  a ring of version 4 (issue #121);
  `any_cut_of_a_frame_of_self_checked_ranges_is_one_publication_or_none`
  and the three tests beside it cut every piece of such a frame, of one
  writer and then of a second one, whole, lost or halved.
  `a_torn_publication_is_not_completed_by_the_next_writers_frame_header`
  (same file): a next writer that writes a frame header byte for byte the
  same as one a crash tore off an earlier publication, then crashes keeping
  only that header, does not revive the earlier publication, because the
  next writer's open zeroed the ring's free space first (issue #121).

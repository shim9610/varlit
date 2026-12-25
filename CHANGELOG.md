# Changelog

All notable repository releases are documented here. Varlit (formerly Varve) follows semantic
versioning; while the crates remain below 1.0, incompatible Rust API changes
increment the minor version.

## 0.13.8 - 2026-12-25

- Fixed (Windows): a rewrite (`replace_block`, `replace_rewrite`,
  `replace_fixed`, `defragment`) left the file with the access control list
  its directory hands down instead of the one the replaced file had, so a
  file locked down tighter than its directory was no longer locked down
  afterwards. 0.13.7 introduced this when it began publishing by a rename
  through the locked handle instead of `ReplaceFileW`. The replaced file's
  discretionary access control list is now given to the replacement when
  its temp is created, before any record is written to it, and again
  before the rename, so whoever the list keeps out cannot open the
  unfinished temp either. The temp that received the list is recognized
  afterwards by its volume serial number and 128-bit file identifier where
  the file system gives one, because the 64-bit file index is not unique
  on ReFS. A list that cannot be copied fails the rewrite with nothing
  published. The owner, the audit list, attributes other than
  read-only and alternate data streams are still not carried over. 0.13.6
  and earlier are not affected.
- Fixed (Windows): a keyed merge or compaction over an existing output
  (`merge_keyed_files`, `compact_keyed_file`, `compact_keyed_files`) built
  the output in a temp that had the list its directory hands down, not the
  output file's, so a principal the file's list kept out could open the temp
  while it was written. The temp now gets the existing output's access
  control list before a byte is written, as a writer's replacement does,
  read from the file the writer lock holds open and not from the name. Every earlier release builds that
  temp the same way.

## 0.13.7 - 2026-12-22

- Fixed: a crash that left zeros where appended records should be (the file
  grew and the bytes never reached the disk) could make a file no open
  accepted. A zeroed header passed as an empty record whose sequence
  collided with the first, so readers, writers and `open_recover` all
  returned `InvalidCanonicalEncoding("duplicate native record sequence")`,
  even under `recovery: truncate_tail`. No writer produces an all-zero
  header, so it is now a torn tail under every commit policy. Under
  `transaction_marker`, an uncommitted record whose footer did not decode
  likewise failed every open with `InvalidRecordFooter`; it is now cut like
  one whose checksum fails.
- Fixed: a lock marker whose write kept only its later part, after zero bytes
  where its beginning was, still returned `WriterLockMalformed` from every
  writer open. Like a marker cut short (#219), it is now stale under any
  `WriterLockBreakPolicy` other than `Refuse`. The bytes after the zeros must
  be the rest of a marker line for line; other content is still reported and
  kept.
- Fixed: other shapes a crash leaves in the last record were reported as
  whichever of its fields was read first, by readers, writers and
  `open_recover` alike, even under `recovery: truncate_tail`. A header whose
  first bytes were lost and whose rest reached the disk passed as a record
  whose sequence collided with the first
  (`InvalidCanonicalEncoding("duplicate native record sequence")`); a chunked
  record whose payload did not reach the disk failed on its chunk header
  (`InvalidCanonicalEncoding("chunked record header magic")`), and one whose
  header kept only its first half as a compressed record of length zero
  (`InvalidCompressionHeader`). A header with block version 0, which no
  writer produces, now ends the walk like an all-zero one where nothing could
  follow the record it names, and is damage anywhere else. A record whose
  fields do not decode is checked against its stored checksum first, and a
  mismatch is reported as `ChecksumMismatch` (cut past the latest marker under
  `transaction_marker`), as it already was for a plain record. Only a tail is
  cut: a header with block version 0 is a torn tail only when nothing intact
  follows it (no record that frames and verifies, or under
  `transaction_marker` no commit marker that does), and damage with intact
  records after it is refused by every route, which cuts nothing. The
  header of the last append lost while its payload reached the disk, and
  the lost head of a large last header, are torn tails too. The checksum is
  read only for a payload the read limits allow (`max_record_payload_len`);
  a larger one keeps the record's own error and is not read. The bytes these
  checks read, and the search for an intact record, are charged to
  `max_scan_bytes`, and reading candidates back costs at most twice the bytes
  searched; a search that reaches that bound refuses instead of cutting.
- Fixed: a last record whose footer did not reach the disk was refused with
  `InvalidRecordFooter` by every open, even under `commit: record_footer`,
  where the footer is the record's commit, and under
  `recovery: truncate_tail`. With nothing intact after it, it is now the torn
  tail it is: readers under `record_footer` stop before it, a strict writer
  reports `CorruptTail`, and `truncate_tail` cuts it. Only a footer that is
  all zeros counts as one that did not reach the disk: a footer whose bytes
  were written but do not decode, or one with intact records after it, is
  still refused, and `transaction_marker` keeps its own terms.
- Fixed: under `transaction_marker`, a record whose checksum failed between
  two commit markers was cut back to the first of them under
  `recovery: truncate_tail` and by writer opens that verify checksums at open
  (`IntegrityVerification::AtOpen`), deleting the committed transactions
  after it. Past the latest marker a walk
  has met nothing need be committed, but a later marker in the file is; such
  damage is now refused with `ChecksumMismatch` and the file is left
  unchanged.
- Fixed: a second writer could acquire the single-writer lock while the
  first was alive, by opening the file through a hard link while a
  copy-on-write replacement (`replace_block`, `replace_rewrite`,
  `replace_fixed`, `defragment`) was being published. The lock moved to the
  published file only after the rename, and the first writer's next call
  then failed with `PublishedButRebindFailed`. The lock is now taken on the
  replacement before publication, and an open keeps the lock its probe took
  instead of giving it back to lock its own handle. On Windows the
  replacement is published by a rename through that locked handle instead
  of `ReplaceFileW`, which needs it closed; volumes that cannot rename that
  way still use `ReplaceFileW`. The published file no longer takes the
  replaced file's security descriptor, attributes other than read-only, or
  alternate data streams there. The writer takes the lock over before it
  reopens the published file, so a reopen that fails leaves it locked.
- Fixed: a reader's open or `follow()` racing a writer's recovery could
  return `Io(UnexpectedEof)`: the recovery cut a crashed writer's
  uncommitted tail below the length the reader had measured, and the
  reader's next read crossed the cut. The reader now ends where the file was
  cut, as an open made then would; nothing it may adopt was in the tail.
- Changed: a file that 0.14 created with its log in a shared region, or with
  keyed storage metadata of version 9 or 10, is refused with
  `StorageVersionMismatch` (`storage: "log region"` or `"keyed storage"`).
  The first was refused with `SchemaHashMismatch`, as if the declaration had
  changed (0.14 folds the region into the schema hash, and this build
  recognises that hash under any recovery policy), and the second with
  `InvalidCanonicalEncoding("keyed storage metadata is missing: the file's
  creation did not finish; create it again")`, advice that would discard a
  complete file. Both are still refused and left unchanged. The first needs
  a spec whose schema hash is pinned (`schema_hash: computed` or a literal):
  with the hash left 0 nothing in such a file tells this build its log is
  elsewhere, and it is read as an empty append log, as before.

## 0.13.6 - 2026-12-19

- Fixed: a writer killed while it wrote its lock marker (`<file>.lock`)
  could leave a marker that did not parse, and then every writer open and
  `clear_stale_writer_lock` returned `WriterLockMalformed` under every
  policy, so only deleting the marker by hand recovered the file. A marker
  that is a cut-short varlit marker (a leading part of one, optionally
  followed by zero bytes) is now stale under any `WriterLockBreakPolicy`
  other than `Refuse`, because the marker's own lock, which the acquisition
  holds by then, proves its writer is gone. Other content that does not
  parse is still reported and kept, and `Refuse` is unchanged (#219).
- Fixed: a crash that kept only part of the header of a matrix or keyed
  storage append (its header is one 32-byte write) left a file whose writers
  and `open_recover` returned `CorruptTail` under commit policies without a
  publish boundary. From four header bytes on, the reserved storage block id
  identifies the append, and it is cut off like one whose extent was never
  made (0.13.4, #214). Fewer than four bytes are still refused. The file
  format is unchanged (#220).

## 0.13.5 - 2026-12-19

- Fixed: after `defragment` or `replace_block` on a `transaction_marker`
  format, a crash that tore the writer's first published-end write left a
  file whose fresh readers saw no records until a writer opened it again.
  The replacement leaves both published-end slots blank (0.13.3, #197) and
  the rebind writes one; a blank slot beside a damaged one was read as
  damage, which keeps a new reader at the start of the log. It is now read
  as the blank block, which bounds no reader. A process kill does not tear
  this write; a torn sector on power loss can. The file format is
  unchanged (#218).

## 0.13.4 - 2026-12-19

- Fixed: a writer killed while it appended matrix or keyed storage (a tile
  or overflow record, a ring segment, a keyed page) could leave a file that
  no open accepted. The record's header was in the file and its extent was
  not, and `open_reader`, `open_writer` and `open_recover` all returned
  `CorruptTail`. A matrix publication larger than half the ring appends such
  a record. The record is never published, so readers now stop before it and
  the next writer cuts it off. The file format is unchanged (#214).

## 0.13.3 - 2026-12-18

- Fixed: a writer opened through `open_lazy` or `open_recover` did not set
  the liveness bit of a `liveness: footer_flags` format. When such a writer
  crashed after `sync`, the next open read the file as cleanly released,
  `opened_after_crash()` returned `false`, and under `recovery: mark_tail`
  the synced records were truncated instead of kept and marked dead. Both
  routes also reported no crash when they opened an abandoned file, and
  their clean close then cleared the evidence. Both now take the same
  read-then-set step as `open`, and `open_recover` marks a crashed tail
  under `mark_tail` and counts it in its `RecoveryReport` (#193).
- Fixed: in a matrix format with single commit flags, setting a single
  after a per-channel flag or an aux write hid that flag or those bytes, and
  the next write to the same page made the loss permanent. The per-channel
  and aux pages a write stages were counted from the start of the singles
  instead of the grid the layout uses, so a staged page covered the
  singles' own staged ranges. Pages are now counted from the metadata
  record's start. The layout and the file format are unchanged (#194).
- Fixed: a `kind = "variable"` block nested where something followed it (a
  `Vec` or map of two or more, an array of two, a tuple element that is not
  last, a map key, a fixed block field that is not last) was written and
  could never be read back: reads failed with
  `InvalidCanonicalEncoding("duplicate variable field")` or `UnexpectedEof`.
  The wire format cannot change in a patch release, so such a value is now
  refused: a fixed or matrix block field holding a variable block that is
  not the last field is a compile error, and an encode that would put a
  byte after a variable block returns `InvalidCanonicalEncoding` before
  anything is written. Every value that read back before encodes to the
  same bytes
  ([upgrade notes](docs/api-changes.md#a-variable-block-is-refused-where-it-cannot-be-read-back), #196).
- Fixed: `replace_block`, `defragment` and `replace_rewrite` wrote the new
  generation's header with the published end the writer had read when it
  opened. A crash after the rename and before the writer republished the
  end (or a power loss before that write reached the disk) left readers of
  the new generation stopped at that stale offset, hiding committed records.
  The new generation's published end is now written blank, which bounds no
  reader, and the writer publishes the real end when it takes the file over,
  as before. Also, in a `commit: transaction_marker` format, records
  committed after `replace_fixed` stayed invisible to readers until a
  writer reopened the file: the writer did not take over the new
  generation's published end and published none of its later commits. It
  now does, as after `replace_block` and `defragment` (#197).
- Fixed: a record with a `HashMap` field was refused with `LimitExceeded`
  although it fit: the map's size pre-check counted bytes already in the
  encoder's buffer (the chunk-table room of a native push, the record header
  of a stream push, a keyed value's key) against a limit that covers only
  the record's own bytes. It now counts only those (#199).
- Fixed: a stream reader's `follow` allocated a 256 KiB buffer for each sync
  marker it verified, which it does whenever the writer's published end lags
  behind the markers. Links are now read through a buffer on the stack
  (#200).

## 0.13.2 - 2026-12-11

- Fixed: `merge_keyed_files`, `compact_keyed_files`, their
  `_with_key_limit` forms and `compact_keyed_file` created the temporary
  file for their output, closed it, and opened the same name again to write
  it. If the name had been replaced in between by a symbolic link, the file
  the link pointed at was emptied and written with the merged records, and
  the link was renamed over the output. The output is now written through
  the handle that created the temporary file, and the name is compared with
  that file before it is renamed over the output. If it names anything else
  the call fails with an `Io` error of kind `NotFound`, the output stays as
  it was and nothing is written through the name.
- Fixed: after `replace`, `replace_block`, `replace_rewrite`,
  `replace_fixed` or `defragment` renamed the new generation over the
  writer's path, the writer reopened the path and accepted whatever file of
  the same format it found there: it moved its writer lock to that file and,
  on the `replace_block` and `defragment` routes, wrote header state to it
  at once. The writer now compares the reopened file with the one it
  published before it locks or writes. If they differ the call returns
  `PublishedButRebindFailed`, the writer is poisoned and nothing is written
  to the file found at the path. On Unix the published file is held open
  across the rename, so the comparison cannot be satisfied by a reused inode
  number; on Windows the file is closed before the replacement, as before,
  and the comparison uses the volume serial number and file index.
- Fixed: a writer handle of a format with keyed storage and no matrix
  blocks read keyed storage through a reader's view until its first write.
  After a crash that kept a `sync`'s ring frames and lost the ring header
  update, its reads showed the publication before that `sync`, and its
  first write then adopted the newer one; a value read before that write
  and written back undid the acknowledged change. The writer now replays
  the ring when the handle opens, so its reads show the publication its
  recovery adopts. Readers still show what the ring header names.
- Fixed: a publication that a writer's recovery had rejected could be
  adopted by a later recovery. A `sync` of keyed storage whose pages are
  written into space the file already held pays one barrier, and a crash
  can keep its ring frames and lose some of those bytes; the next writer's
  open then reads the bytes back, finds the mismatch and shows the
  publication before. The rejected frames stayed in the ring, so if that
  writer wrote the same bytes at the same places (the same value put again)
  and stopped before its own `sync`, the following open found the old
  frames, found the bytes matching, and showed the old publication, with
  the keyed values and cells it had staged. Nothing acknowledged was lost
  and no torn publication was shown, but a state no `sync` had published
  became the published one. A writer's open that rejects a publication now
  makes its frames unreadable and pays one barrier before it returns; an
  open that rejects nothing pays none, and a reader writes nothing. The
  file format is unchanged. A rejection is now permanent, so a read that
  fails inside the file while those bytes are read back fails the open
  instead of counting as a mismatch; only bytes past the end of the file
  count as never arrived (#109).
- Fixed: ring frames of two writers could be adopted as one publication.
  A frame is accepted by its magic, generation, length and CRC32, and
  nothing ties the frames of a publication to each other. A writer that
  crashed could leave frames of an unpublished generation in the ring (a
  commit frame whose earlier frame was lost, for example); the next writer
  started the same generation at the same place, and if it stopped before
  its own `sync`, the following recovery could read its first frame
  followed by the old commit frame and show the two as a publication, with
  keyed values and cells no `sync` had published together. A writer's open
  now looks through the free ring space for frame headers of unpublished
  generations; when it finds one, or rejected a publication, it zeroes the
  free ring space and pays one barrier before the writer stages anything.
  An open that finds none writes no frame and pays no barrier, a reader
  writes nothing, and the file format is unchanged. Not covered: pieces of
  a frame larger than 64 KiB whose header never reached the file carry
  nothing to find; see `docs/known-limitations.md` (#111).
- Fixed: a ring frame or an overflow index entry whose target range ended
  past the end of the file was accepted when its checksum matched. No
  writer stages such an entry (a range staged through the ring rewrites
  bytes the file already held), but a damaged or crafted file could hold
  one, and a checkpoint that put it in place wrote past the end of the
  file. A scan now takes such a frame for no frame, as it does one whose
  check lies past the file, and an index walk reports
  `InvalidMatrixLayout`, as it does for an entry whose staged bytes lie
  outside the file. The offset arithmetic of the checkpoint's copies is
  checked.
- Fixed: reopening a tiled matrix did not check the `max_matrix_*` limits
  that its create checks, or that the extents its metadata record stores
  agree with each other. An open now holds the stored extents to
  `max_matrix_dimension` and `max_matrix_cells`, and the tile and metadata
  sizes they give to `max_matrix_slot_region_len`, `max_matrix_crc_bytes`
  and `max_matrix_metadata_bytes`, returning `LimitExceeded` as create
  does, and refuses region entries that disagree about a dimension or with
  the stored pair with `InvalidMatrixLayout`. `max_matrix_bitmap_bytes` is
  still checked at create only. The file format is unchanged.
- Fixed: reopening a tiled matrix did not compare the layout it computes
  from the stored extents with the length of the metadata record, so extents
  changed in the file could place per-channel commit flags, aux regions and
  the keyed storage state past the record or over one another. An open now
  refuses, with `InvalidMatrixLayout`, a metadata record whose length is not
  the one its stored extents lay out. Every file a 0.13 create wrote has
  that length.
- Fixed: a tiled matrix format whose channel dimension is not one of the
  first block's two dimensions took the first block's second extent for the
  channel count after a reopen. A reopened handle refused the per-channel
  commit flags of channels at or past that extent with
  `MatrixCommitMissing`, and when the two extents need a different number
  of 256-byte flag pages (2048 channels each) it placed the later flag
  categories and the aux regions at other offsets than create did: it did
  not find aux bytes the creating handle wrote, and wrote its own elsewhere
  in the record. A reopen now takes the channel extent from the block that
  spans it and uses the count and offsets of create; flags and aux bytes
  that a reopened 0.13.0 or 0.13.1 handle wrote at the other offsets of
  such a file are not found.
- Fixed: `max_records` was not applied to the records before the anchor an
  open started from, so a file with more records than the limit opened
  through an anchor while an open that walked it from the header refused
  it. The count an anchor's summary carries is now added to the records the
  open frames and held to the limit, for native handles (reader, writer,
  lazy writer) and for a stream writer; the open returns `LimitExceeded`
  for "record count". A stream writer's open also reported a record count
  over the limit as a corrupt tail, and a stream reader took it for the end
  of the records; both now return `LimitExceeded`.
- Fixed: keyed storage whose stored counts or page offsets were damaged
  could overflow an addition or subtraction (a panic in a build with
  overflow checks, a wrapped count or offset in one without) instead of
  returning an error. Those are checked and return
  `InvalidCanonicalEncoding`, and an open refuses root pages, free-list ends
  and a current block that are off a 4096-byte boundary or outside the file,
  and two block types sharing a root page. The pages 0.13.0 and 0.13.1
  write meet these checks; a file written by 0.13.1 is among the tests.
- Documentation: `max_file_len` is not enforced by native, stream or layout
  handles, and the documentation now says so everywhere. The doc comment of
  `ReadLimits::UNTRUSTED`, the API reference and `SECURITY.md` no longer
  present its 16 GiB as a bound on the files an open accepts, and
  [known limitations](docs/known-limitations.md#resource-and-allocation-limits)
  has the entry the API reference refers to. Behavior is unchanged.

## 0.13.1 - 2026-12-09

A bug-fix release for keyed storage. Update the Cargo dependency requirement
to `0.13.1`; there are no API or format changes, and files written by 0.13.0
open with 0.13.1. Schema fingerprints are unchanged.

- Fixed: the keyed storage writer bounded a value by the logical payload
  limit, but readers hold it to the record payload limit, so a value between
  the two (by default, from 64 MiB to 256 MiB; with a 1 MiB record limit,
  a 3 MiB value) was stored and read back by the writer while every reader
  refused it with `LimitExceeded`. `put_keyed` and `put_keyed_many` now
  refuse such a value with `LimitExceeded` before anything is written. Files
  written by 0.13.0 that hold such a value stay unreadable by readers for
  that key (see [known limitations](docs/known-limitations.md#keyed-storage)).
- Fixed: keyed storage stopped growing under a declared record payload
  limit. Its page blocks grew to 256 pages, a record of 1 MiB and 4095 bytes,
  whatever the limit, so with a 1 MiB limit puts failed after a few thousand
  keys with `LimitExceeded` ("record payload length"). A block now holds no
  more pages than a record within the limit can, so the limit bounds the
  block, not the storage.
- Fixed: a keyed storage format without a declared write-ahead ring got the
  2 MiB default even under a smaller record payload limit, and `create`
  failed; the default ring now fits the limit, also when keyed storage
  shares a matrix's ring. A declared ring larger than the record payload
  limit is refused by `FormatSpec::validate` with `InvalidFormatSpec`
  instead of failing at `create`.
- Fixed: a format with keyed storage and more than 64 keyed block types was
  refused only at the first put of the 65th type. `FormatSpec::validate`
  now refuses it with `InvalidFormatSpec`, and `varlit_format!` when the
  crate compiles.

## 0.13.0 - 2026-12-08

This release has breaking API and format changes; see the
[upgrade notes](docs/api-changes.md#0130). Update the Cargo dependency
requirement from `0.12.1` to `0.13.0`. Files written by the 0.13.0-alpha
pre-releases are not guaranteed to open with 0.13.0: rewrite them from their
source with this release. Schema fingerprints are unchanged.

- Fixed: a cold matrix cell read waited for two random pages one after the
  other, the tile header that holds the commit bitmap and then the cell's
  slot, because the computed tile layout keeps the bitmap in the tile header
  instead of a separate bitmap area. The slot is now hinted to the kernel
  before the header is read (`posix_fadvise(WILLNEED)` on Linux and FreeBSD,
  `F_RDADVISE` on macOS), so both pages are fetched together. In the dense
  `oltp` benchmark on Linux, 20,000 cold point reads took 35 % less time at
  1 GB (1.42 to 0.92 s, 3 runs per side) and 1.29 s instead of 2.00 s at
  10 GB. The hint is a system call per cell read, so reads from the page
  cache take a little longer: 20,000 warm point reads took 0.069 s instead
  of 0.064 s. On macOS (Apple M4, 1 GB) cold point reads took 2.90 s instead
  of 3.56 s by median, with overlapping ranges, and warm point reads 0.044 s
  instead of 0.034 s (see [known limitations](docs/known-limitations.md)).
- Fixed: the matrix writer's cache of tile headers kept only part of a
  small matrix's tiles (one slot per tile and one place a tile could sit),
  so cell writes read the rest from the file again. A tile now has two
  slots it may sit in and there are four slots per tile within the same
  256 KiB bound. For 1,024 cell writes over 64 tiles, tile header reads
  went from 631 to none, and a 65,536-cell run with 200 such steps made
  394,000 read calls instead of 526,000.
- Fixed: a checkpoint read the published frames of the ring twice over
  just to choose how many generations to put in place. It needs only where
  each generation ends, so the frames are now read once there. Over 60
  steps of the 1 GB simulation run, 64 KiB ring reads went from 31,386 to
  20,049. Throughput did not change measurably (24.8 to 25.2 steps a second
  before, 25.0 to 26.3 after): a checkpoint there takes about 85 ms, of
  which about 50 ms is the device flush of the pages it wrote.
- Fixed: on Apple Silicon a matrix with a growing dimension took far more
  disk than it wrote. APFS there allocates and zero-fills a gap of up to
  16 MiB when a file is extended past it, and each tile region is laid out
  as such a gap: a matrix grown to row 1,000,000 with three tiles written
  took 221 MB on disk (macOS 27, Apple M-series; under 16 MiB on Linux and
  Intel macOS). The writer now gives the unwritten blocks of a region back
  with `F_PUNCHHOLE` after laying it out. Contents are unchanged.
- Fixed: walks that follow page links read from the file now end on any
  file, including one whose pages were crafted with valid checksums. The
  index of a matrix publication larger than the ring (a leaf chain that
  loops, an entry outside the file), a keyed storage scan (interior pages
  that name themselves or share children), a keyed record's overflow chain
  when read or freed (a chain that loops or ends early, a record length the
  file cannot hold) and the direct-write checks of ring recovery (more
  checks than a publication records) are each bounded by the file's length
  or the format's own limit, and return a corruption error past it. Kani
  proves the bounds; tests run each walk on such pages.
- Fixed: a reader of a matrix or of keyed storage is told when its file was
  emptied and created again at the same path. `create` on an existing path
  rewrites the same file object, so `is_current()` answered `true` and
  `follow()` went on with the geometry and pages of the file that was there
  before. Both now compare the creation identity in the metadata record with
  the one read at open: `is_current()` answers `false` and `follow()` returns
  the new `Error::FileRecreated`. Keyed storage with its own ring keeps the
  identity in bytes 8..24 of its metadata record, which were zero; records
  written before hold zeros there and open as before.
- Fixed: `verify_matrix_metadata` checked the tiles from a list of every tile
  offset it had collected first, which grew with the matrix. It now visits
  one tile at a time, and its report names at most 256 damaged tiles (every
  damaged category is still recommended for clearing).
- Changed: a typed matrix read started from inside a codec while another
  typed read on the same handle is decoding is refused with
  `InvalidCanonicalEncoding`, as a re-entered record read is. It used to
  allocate a second staging buffer for the call.
- Added: `Error::StorageVersionMismatch` for matrix or keyed storage metadata
  that is intact but of another layout version; it was reported as damage.
  A published end block whose version word is another one is refused at open
  instead of being read as this version's.
- Fixed: `SnapshotExpired` from a matrix region read named generation 0 as
  the newest one written in place; it names the generation the ring header
  shows. A staged range of 4 GiB or more is an error, not a panic.
- Fixed: a matrix row or cell run whose last key would pass `u64::MAX` is
  refused instead of wrapping to a low key.
- Fixed: a zero-length read-ahead hint is no longer passed to
  `posix_fadvise`, where a length of zero means the rest of the file, and a
  hint longer than `F_RDADVISE` can express on macOS is clamped instead of
  truncated. A hint over an anchored file is one call for the whole range
  instead of one for every run between anchors, which did not end in useful
  time for a very long range.
- Tested: files written by the published 0.12.1 (plain records, transaction
  markers and key chains, header tails, checkpoints, a footer) are checked
  in as fixtures; this release reads every record of each and appends to
  them. 0.12.1 refuses a native file this release created, with an error
  naming the header flags.
- Changed: a reader caches the published chunk offsets of a growing matrix
  block (64 per block, allocated when the handle opens) instead of reading
  the offset again for every cell. An offset is written once and never
  changes; one read without validation is cached only after its pass
  settles.
- Dependencies: `crc32fast` 1.5.6, `zerocopy` 0.8.66 and `zstd` 0.14.5,
  whose bundled C library moves from zstd 1.5.7 to 1.6.0. These are also
  the lowest versions the manifests accept: the ones the release was tested
  with. Files and data
  checksums are unchanged: the compression, codec and core tests, and the
  0.13 pre-release fixture, pass on the new versions. Varlit-only A/Bs
  (7 scenarios, 1 GB) flagged no regression on Linux (3 runs per side) or
  macOS (5 runs per side).
- Documented: the segments a write-ahead ring grows by stay in the file. A
  format that updates in place grows by up to its `ring_growth` share of the
  file (default 12 %) in exchange for fewer checkpoints; in the `cells`
  benchmark (1 GB) the default grew the file by 35 MB and made 42 % more
  updates per second than `ring_growth: 0`, which keeps one segment.

- Breaking: the public API is narrowed for stability: `#[non_exhaustive]` on
  policy, status, output, option and descriptor types; descriptors are built
  with `new(..)`; option builders (`BatchOptions::new`, `with_*`) and
  `FormatSpec::with_schema_hash`; internal block ids, `try_box*` and items
  for generated code moved to the hidden `varlit::__private`;
  `effective_layout()`/`LayoutPlan*` hidden as unstable; `RecordDirectory`,
  `MatrixNumeric` and `LengthPrefix` sealed; `scalable-fault-injection`
  renamed `__test-fault-injection`; `varlit` pins `varlit-core` and
  `varlit-macros` with `=`. See the
  [upgrade notes](docs/api-changes.md#api-stability).
- Breaking: dead and legacy public API is removed. The matrix sidecar API
  (`write_matrix_sidecar`, `read_matrix_sidecar`,
  `read_matrix_sidecar_with_generation`, `matrix_sidecar_resume_signal`,
  `matrix_verified_sidecar_resume_signal`,
  `matrix_verified_sidecar_resume_signal_with_generation` on `VarlitFile`,
  `VarlitReader` and `VarlitWriter`, and `MatrixSidecarManifest`) with the
  errors `InvalidMatrixSidecar`, `MatrixSidecarMismatch` and
  `MatrixSidecarChecksumMismatch`, the `MatrixResumeSignal` variants
  `ResumeAvailable`, `RestartRecommended` and `DiscardRecommended`,
  `MatrixRecoveryAction::DiscardSidecar` and `MatrixCorruptionKind::Sidecar`:
  use `matrix_resume_signal(category)` and keep resume state in your own
  records or matrix aux. `matrix_generation_path()` on the file, reader,
  writer and generated handles: use `path()`, the matrix lives in the
  primary file. The generated path-taking `read_payload`,
  `read_payload_limited`, `read_logical_payload`,
  `read_logical_payload_limited` and
  `read_logical_payload_with_resource_limits`, and the hidden
  `RecordIndexEntry::__read_payload*` helpers: read through an open handle's
  `read_payload_into` / `read_logical_payload_into`, opened with
  `open_readonly_with_limits` for stricter ceilings.
  `AllocationFailureContext::PublishedIndex`, which nothing produced.
  `ReadLimits::max_sidecar_len`, `with_max_sidecar_len` and the DSL key
  `limits { sidecar: .. }` are removed: nothing read a sidecar any more.
  `VarlitFile::prime_keyed_tails` is now `#[doc(hidden)]` like the writer's:
  only generated writers call it. See the
  [upgrade notes](docs/api-changes.md#removed-and-changed-during-the-013-pre-releases).
- Breaking: the public fields of `FormatSpec`, `IndexPolicy`, `KeyedStorage`,
  `RecordIndexEntry` and `MatrixKey` are private, so their layout can change
  without a breaking change. Read through getters named after the field
  (`spec.read_limits()`, `policy.header_tails()`, `entry.record_offset()`,
  `key.row()`/`key.col()`, ...) and set through the `with_*` methods;
  `FormatSpec::with_version` and `with_endian` are new. `IndexPolicy`,
  `KeyedStorage` and `RecordIndexEntry` are `#[non_exhaustive]`.
  `KeyedStorage::budget()` is renamed `change_budget()`, and the stored
  permille reads as `free_space_percent()`. `RecordIndexEntry` loses
  `Default`: fill page buffers with `RecordIndexEntry::EMPTY`; its framing
  words (`flags`, `checksum`, `mutable_flags`, `uncompressed_len_hint`) have no
  getter. Schema hashes and the file format are unchanged. See the
  [upgrade notes](docs/api-changes.md#removed-and-changed-during-the-013-pre-releases).
- Breaking: missing pieces of the public API are filled in, and reads that
  returned a fresh `Vec` per call fill the caller's buffer instead.
  `matrix_cell_payload` and `read_matrix_aux` on `VarlitFile`, `VarlitReader`
  and `VarlitWriter` become `matrix_cell_payload_into(key, &mut out)` and
  `read_matrix_aux_into(name, offset, len, &mut out)`; generated
  `read_<aux>_aux(offset, len)` becomes `read_<aux>_aux_into(offset, len,
  &mut out)`; `LayoutReader::read_metadata`, `read_metadata_range`,
  `read_raw`, `read_raw_range` and their generated per-segment forms
  (`read_<segment>_metadata`, ...) become `*_into` taking `&mut Vec<u8>`.
  The buffer is cleared and ends exactly the bytes read; the same read limits
  apply, and growth fails with `AllocationFailed` rather than aborting.
  `VarlitFile::metadata_into`, `VarlitReader::metadata_into` and
  `with_directory(&dir)?.metadata_into` are new
  (`metadata` stays). Generated readers', layout handles' and stream
  handles' `from_inner` now return `Result`, and every generated reader's and
  writer's `from_inner` (file, layout and stream) refuses a handle whose spec
  has another magic (`InvalidMagic`) or another computed schema hash
  (`SchemaHashMismatch`). New: `VarlitStreamReader::spec` and
  `VarlitStreamWriter::spec`; `FormatSpecBuilder::keyed_storage`,
  `ring_bytes`, `ring_growth_percent`, `anchors` and `device_flush`;
  `keyed_storage_stats()` on `VarlitReader`, `VarlitWriter` and the
  generated reader and writer of a keyed-storage format; `inner()` on the
  generated reader. See the
  [upgrade notes](docs/api-changes.md#removed-and-changed-during-the-013-pre-releases).
- Breaking: the block identity tuple `(u32, Option<Endian>, bool, u64)` is
  replaced by `BlockIdentity` (`BlockIdentity::new(id, endian, keyed,
  fingerprint)`, read with `id()`, `endian()`, `is_keyed()` and
  `fingerprint()`), in `VarlitBlock::IDENTITY`,
  `FormatSpec::block_identities`, `with_block_identities`,
  `block_identity()` and `FormatSpecBuilder::block_identities`. The computed
  schema hash is unchanged (`block_identity_type_keeps_the_computed_schema_hash`
  pins it).
- Breaking: more public types are `#[non_exhaustive]`: the enums `Endian`,
  `LayoutPreset`, `SegmentRepeat`, `LayoutPartKind`, `LayoutBytesSource`,
  `LayoutFieldType`, `LayoutFieldSource`, `LayoutAnchor`, `LayoutValue`,
  `TaggedValue` and `ChunkLayout` (a `match` needs a `_` arm), and the structs
  `BlockEvent`, `ImmediateEvent`, `MatrixCommitEvent`, `Anchor`,
  `LayoutSegmentInfo`, `LayoutTailInfo`, `AdapterTailStatus`, `Diagnostic`,
  `FormatDiagnostics`, `SchemaBlockDescriptor`, `SchemaFieldDescriptor`,
  `BatchAppendError`, `Page`, `MatrixPage`, `RecordPage`, `ReadValidation`,
  `HeaderSlots`, `BlockCompressionDescriptor`, `BlockResidencyDescriptor`,
  `GrowingMatrixDimension` and `MatrixRegion` (fields stay readable). New
  constructors replace struct literals: `BlockResidencyDescriptor::new`,
  `BlockCompressionDescriptor::new`, `ReadValidation::new`,
  `LayoutTailInfo::new`, `LayoutSegmentInfo::new` and
  `MatrixCommitEvent::new`.
- Breaking: `FieldWalk`, `matrix_default_tile` and
  `MATRIX_DEFAULT_TILE_BYTES` moved from the crate root to the hidden
  `varlit::__private`; only generated code uses them. A matrix block's
  default tile is still reported by `MatrixBlockDescriptor::effective_tile()`
  and `VarlitMatrixBlock::TILE`.
- Breaking: `FormatSpec::with_chunk_compression`, `FormatSpecBuilder::chunk_compression`
  and the `chunk_compression` field are removed. Every spec that set them was
  refused by validation: matrix tiles are rewritten in place and cannot be
  compressed.
- Breaking: one write-ahead ring setting. `FormatSpec::with_ring_bytes(bytes)`
  and `FormatSpec::ring_bytes()` (field `ring_bytes`) size the ring of new
  files whatever uses it: matrix blocks, keyed storage, or both sharing it.
  `FormatSpec::with_matrix_ring_bytes`, `matrix_ring_bytes()` and the
  `matrix_ring_bytes` field, and `KeyedStorage::with_ring_bytes` and the
  `KeyedStorage::ring_bytes` field are removed. Unset, each kind keeps its
  default (a matrix: two rewrites of its declared cells within 256 KiB to
  16 MiB, at least 2 MiB when keyed storage shares it; keyed storage alone:
  2 MiB). A declared ring in a format with both is now exactly that ring;
  before, the API raised a matrix ring to keyed storage's (2 MiB by
  default). Schema hashes and file layouts are unchanged.
- Breaking: `FormatSpec::with_ring_growth_percent` no longer clamps a value
  above 100 to 100: `validate()` (and so every create and open) refuses it
  with `InvalidFormatSpec`.
- Added: `varlit_format!` keys `ring_growth: P;` (0 to 100, emits
  `with_ring_growth_percent`) and `change_budget = B` in
  `keyed_storage: in_place(..)` (1 MiB to 1 TiB, emits
  `KeyedStorage::with_change_budget`), checked when the crate compiles.
  `ring_bytes: N;` now emits `FormatSpec::with_ring_bytes` once;
  `ring_growth` without matrix blocks or keyed storage is refused, like
  `ring_bytes`.
- Changed: `push_with_prev_key_info` and `delete_with_prev_key_info` refuse a
  previous same-key offset with `Error::KeyedChainNotDeclared` when the format
  does not chain keyed offsets, instead of dropping it silently.
- Changed: `check_file` reports no `sidecar.coherence` check. It only ever
  reported `NotApplicable` once the disk-index companion was removed.
- Changed: the default native open starts from an anchor in more cases
  instead of walking the whole file. It now searches every anchor from the
  newest back (past damaged summaries, and past an uncommitted tail in a
  marker format, framing that tail about twice). An in-place `replace_*`
  raises later anchors' sequence high-water mark instead of clearing their
  summaries. A writer opened with `open_lazy*` learns the record count at
  open, so its anchors carry summaries too. See
  [the design](docs/design/open-without-full-scan.md).
- Breaking: generated plural accessors name their shape:
  `<plural>_page` / `<plural>_page_from` (paged reads of a block without a
  key), `<plural>_by_key` (keyed `KeyedBlockVec`) and `<plural>_cursor`
  (stream reader). The delete, remove and clear verbs are documented side by
  side in the API reference.
- Breaking: keyed reads no longer take a scratch buffer:
  `get_<block>(&key, &mut out)` and `range_<block>(range, &mut out, visit)`
  (and `get_keyed` / `range_keyed`) read through a buffer the handle reserves
  at open, sized by the declared `max_record_payload_len`.
- Breaking: `MatrixSnapshotExpired` is renamed `SnapshotExpired`; keyed
  storage reports it too.
- Changed: the write-ahead ring grows by segments (records appended as
  holes, 8 segments at most by default) instead of checkpointing whenever
  its first record is full, and checkpoints once publications fill half of
  what it may grow to. Checkpoints are fewer and larger; a reader's memory
  stays sized by the first record. Ring header version 2; a version 1 ring
  reads as one segment.
- Fixed: a matrix or keyed reader that read while the writer streamed a
  publication larger than the ring past it, and then followed, kept the
  index of every such publication even after it was in place; after eight
  of them `follow()` failed with `InvalidMatrixLayout` until the reader
  was reopened.
- Fixed: keyed storage pages carry a CRC32 again (lost when keyed storage
  became a B-tree), checked when a page is read from the file unless the
  file is read trusted (`ReadValidation::data_crc` off): a flipped bit in a
  page in place was returned as data. Keyed metadata version 7; overflow
  pages hold 4060 bytes.
- Changed: the keyed writer no longer checksums every tree page it reads to
  skip writing back an unchanged one, and finds a buffer to reuse with a
  clock instead of scanning for the least recently used: a put takes about
  half the instructions it did.
- Changed: a keyed leaf that overflows moves cells into a neighbour with
  room before it splits, as SQLite spreads cells over siblings. Leaves stay
  fuller when records are rewritten with other sizes, so the file grows
  less.
- Changed: a freed keyed page is taken again by the next change instead of
  waiting for the ring's mark; its bytes go through the ring until a
  checkpoint. A file rewriting its records grows less, and the writer no
  longer expires readers to reuse pages. The free-space ratio no longer
  delays reuse.
- Added: keyed batches: `put_keyed_many` and `remove_keyed_many` on
  `VarlitFile` and `VarlitWriter`, and the generated `put_<block>_many` and
  `remove_<block>_many`. A batch checks every item before changing
  anything, and sizes the next heap block for itself.
  The batch calls, keyed and matrix, are a convenience: they apply their
  items one at a time and are no faster than a loop of single calls (see
  the measurements in the [API reference](docs/api-reference.md)).
- Added: typed matrix batches: `put_matrix_run(start, &values)` writes and
  commits consecutive cells in storage order, and `put_matrix_cells(&keys,
  &values)` the cells of any keys (consecutive keys are staged as one run),
  on `VarlitFile` and `VarlitWriter`; the generated writer gets
  `put_<block>_run`. A batch checks its keys and every value's encoding
  before staging anything and allocates nothing.
- Changed: keyed heap blocks are appended as holes and grow to the larger of
  1 MiB and an eighth of the file's pages (16 MiB at most), so a growing
  file appends a block, and pays its barrier, less often.
- Added: `close()` on `VarlitFile`, `VarlitWriter` and `VarlitStreamWriter`
  syncs and releases the writer, reporting every failure. A debug build warns
  on stderr when a writer is dropped with records appended since its last
  sync.
- Added: `put_matrix_cell` on `VarlitFile` and `VarlitWriter`, and the
  generated `put_<cell>(key, &value)` built on it, write and commit a matrix
  cell in one step: one tile lookup, no read-back, and an update of a cell
  that is already committed stages only its slot. `write_matrix_cell` then
  `commit_matrix_cell` cleared and set the commit bit, staging the bitmap
  twice and finding the tile three times.
- Breaking (format): matrix layout version 3. Each matrix block's tiles lie
  back to back in a region laid out, as holes, when the matrix is created,
  so a tile's place is computed from its coordinates: the tile directory and
  the tile cache are gone, and a cell read is its bitmap, its slot and the
  ring header, whatever the matrix's size. A growing dimension adds the region
  in chunks that double. Tiles no publication has written are written in
  place, not through the ring; a tile header names the generation and writer
  session that first wrote it, and the metadata record's fresh-tile area
  keeps a crashed session's tiles from appearing. Files written with layout
  version 2 (0.13 pre-releases) are refused with `InvalidMatrixLayout`. See
  [the design](docs/design/matrix-computed-tile-positions.md). On Windows a
  file is marked sparse before its first region is appended, so NTFS keeps
  the region's unwritten tiles as holes instead of allocating them.
- Added: a format may declare keyed storage and matrix blocks together.
  Keyed storage then publishes through the matrix's write-ahead ring, and
  every `sync` publishes both as one generation: a step that changes matrix
  cells and keyed records is seen whole or not at all, by readers and after a
  crash, and a reader reads both at one generation. In such a format no put or
  remove ends a round on its own; a `sync` larger than the ring streams past
  it. Formats that declare only one of them are unchanged.
- Changed: a publication pays one barrier when what it wrote straight to the
  file went into space the file already held (keyed overflow pages, pages
  carved from free space). A frame of checks before the commit frame names
  those bytes with their CRC32s, and a recovery that finds the newest
  publication unconfirmed reads them back and drops it if any did not
  arrive; before, every such publication made them durable first, a second
  barrier. The ring gains a frame kind (flag 8): an earlier build stops its
  scan at the first such frame and shows the publication before it.
  Publications that append a record still pay two barriers.
- Fixed: a keyed-storage file whose create stopped after the file header (the
  create failed, or the process died) opened, and failed only at the first
  keyed call. Every open now refuses it at once: the keyed metadata must
  check out and name a ring the file holds. Such a file holds no data;
  create it again. Matrix formats already refused it when their matrix
  opened.
- Added: `ring_bytes: N;` in `varlit_format!` sizes the write-ahead ring of
  new files (keyed storage alone, or a matrix's ring shared with keyed
  storage), checked at compile time against the new
  `FormatSpec::MIN_RING_BYTES` and `FormatSpec::MAX_RING_BYTES`. A ring past
  the bound given through the API (now `FormatSpec::with_ring_bytes`) is refused at create
  with `LimitExceeded` instead of by the record payload limit.
- Fixed: keyed storage pages start on 4096-byte boundaries of the file again.
  The 0.12 matrix layout aligned its pages; the record-based storage that
  replaced it did not, so every keyed page sat across two pages of the host's
  cache and each page write dirtied both. In the simulation benchmark the
  cache pages a step dirties fell from 1.92 to 1.46 times the bytes written,
  and throughput rose 6% (matrix and keyed storage) to 12% (keyed storage
  alone), and 10% with matrix and keyed storage at 2 GB. Each new block
  holds up to 4095 more bytes.
- Changed: a keyed-storage checkpoint no longer syncs twice on its own. Its
  pages become durable with the next publication's barrier and the header
  that frees its ring space with the one after; until then the ring space,
  overflow regions and pages it frees are not reused. In the simulation
  benchmark this cut fsyncs by 17% and the median publication from 38 ms to
  14 ms; throughput is unchanged.
- Added: each matrix block has extents of its own: a block's
  `dims = [rows, cols]` may name any two of the format's `dims`, and its
  region is sized by them, so a format can hold matrices of different shapes
  (a large one next to a small index). Runs across rows of a block whose
  tiles are as wide as the block are written and read a tile stretch at a
  time.
- Fixed: ranges staged at one place in a matrix now always have the same
  extent. A run written over cells written one by one (or a header staged
  apart from its bitmap) left ranges that partly overlapped in the ring, and
  a read could return the older bytes until a checkpoint.
- Changed: a read inside one staged range is served by the newest copy
  covering it from a publication index too, with one read, not the file and
  then the index.
- Added: `From<BatchAppendError> for Error`, so `?` carries a batch failure.
- Fixed: dropping a poisoned writer, or one unwound in the middle of a
  mutation, no longer marks the file cleanly closed or publishes its tail;
  the next open runs the recovery pass a crash would get.
- Changed: a stream writer allocates its staging buffers once, at create or
  open (about 5 MiB of bytes and 16,384 record descriptors). `push_iter` with
  bounds larger than that is split into more chunks through them instead of
  growing memory with the batch.
- Docs: the memory-mapping safety contracts of `VarlitFile` and
  `VarlitReader` are reconciled and list what may continue while a mapping
  is alive.
- Breaking: typed reads decode into a value the caller owns (`out: &mut T`)
  instead of returning one.
- Breaking: `blocks::<T>()` on `VarlitFile` and `VarlitReader`, and the
  generated `<plural>()` accessor of a block without a key, fill one page of a
  caller-owned buffer (`blocks::<T>(&mut payload, &mut out) -> Page`,
  continued with `blocks_from`) instead of returning a `BlockVec<T>`. A
  `BlockVec<T>` remains at `with_directory(&dir)?.blocks::<T>()`; keyed blocks
  and stream readers keep their accessors.
- A format declaring keyed storage is refused by the operations that do not
  read its in-place heap: stream handles (`StreamingUnsupported`), keyed merge
  and compaction (`merge_keyed_files`, `compact_keyed_file[s]`), `defragment`,
  `replace_block` and `replace_rewrite` (`InvalidFormatSpec`). Before, a stream
  writer wrote a file whose keyed storage could not be opened, merge and
  compaction reported success with an empty output, and the rewrites failed
  with an unrelated checksum error. Equal-size `replace_fixed` of an ordinary
  block still works.
- Breaking (behavior): native lazy opens (`open_readonly_lazy`, `open_lazy`,
  their report variants, `VarlitWriter`'s lazy opens and `reopen_readonly()` on
  a lazily opened handle) return `LazyOpenMetadataUnavailable` or
  `LazyOpenVerificationRequiresScan` instead of falling back to a full scan.
  Signatures and file bytes are unchanged; `*_lazy_or_scan[_with_report]` keeps
  the former behavior.
- Breaking: matrices are stored as tiles in the primary file, overwritten in
  place through a write-ahead ring; the `VMAT` layout and the `.vmg` companion
  file are gone. A matrix spec's schema hash now includes its tile shape, so
  matrix files written by 0.12.x are refused (with `SchemaHashMismatch` when the
  format declares a schema hash); recreate them, or convert them by reading
  with 0.12.1 and writing with 0.13 (see the migration guide). A reader that falls behind the
  ring gets `SnapshotExpired` and must `follow()`.
- Breaking: remove matrix APIs that tiled storage never used:
  `MatrixMetadataResidency`, `MatrixMetadataVerification` and the `ReadLimits`
  fields, setters and accessors for matrix metadata residency, verification,
  generation-cache and directory-cache bytes;
  `FormatSpec::matrix_fatal_forensics` and `with_matrix_fatal_forensics()`;
  `compact_matrix()`; `matrix_recovery_report()` (call
  `verify_matrix_metadata()`); `matrix_storage_diagnostics()` and
  `MatrixStorageDiagnostics`; the zero-range and sparse-zeroing accessors of
  `MatrixRecoveryReport`; and the error variants `MatrixCommitQuarantined`,
  `MatrixFatalCorruption`, `MatrixChunkNotReopenable`, `MatrixChunkClosed`,
  `InvalidMatrixChunk` and `MatrixDimensionMismatch`. See the
  [migration guide](docs/migration-guide.md#upgrading-from-0121-to-0130).
- Variable records longer than 64 KiB in formats with data checksums are stored
  chunked (record flag `0x0002`) with a CRC per 64 KiB chunk. 0.12.x rejects
  such records as having an unknown flag.
- Breaking: remove the indexed primary. Updating a keyed record appended a new
  version and an indexed primary could never reclaim the old ones, so a file
  grew with the number of updates rather than with its data; the replacement is
  designed in [bounded keyed storage](docs/design/bounded-keyed-storage.md).
  Removed: `VarlitIndexedWriter`, `VarlitIndexedReader`, `rebuild_disk_index`,
  `rebuild_disk_index_with_progress`, `DiskIndexRebuildReport`,
  `DiskIndexPlan`, `DiskIndexedBlock`, `DiskIndexEntry`, `DiskIndexKeyTag`,
  `VarlitDiskKey`, `disk_index_sidecar_path`, the `.vki` sidecar, the
  generated `*_indexed_*` constructors and `*Indexed*` handle types,
  `DiskIndexError::PageReclaimed` and `DiskIndexOptions::max_tail_records`.
  The `key_index` block attribute is now a compile error. Stream handles,
  native keyed files and matrices are unchanged; read indexed data with 0.12.1
  and rewrite it (see the [migration guide](docs/migration-guide.md)).
- Add `DeviceFlush`: whether a durable sync also flushes the drive's write
  cache. `Full` (the default, unchanged behavior) is `F_FULLFSYNC` on Apple
  platforms; `Os` is a plain `fsync(2)`, as SQLite does there by default. Set
  it with `device_flush: os;` in the DSL or `FormatSpec::with_device_flush`;
  every durable sync honours it, parent-directory syncs included. It is not
  stored in the file nor part of the schema hash, and changes nothing off
  Apple platforms. Breaking: `FileMatrixDurabilityBarrier` is no longer a
  unit struct; use `FileMatrixDurabilityBarrier::default()` or
  `with_device_flush`.
- Breaking: remove the stream `.vks` state sidecar. A stream file carries its
  durable boundary itself: each `sync()` writes its end into the file's `VPUB`
  header block (two 24-byte slots, written after the barrier), readers expose
  that end plus every later sync whose marker verifies, and a writer resumes
  from the stream summary of the newest anchor before it, so opening a writer
  frames at most one anchor spacing and a clean reader open frames nothing.
  `open_stream_writer` recovers automatically. Stream files written before the
  block existed open as they are, framed from the header; an existing `.vks`
  is ignored and can be deleted. Removed: `DiskIndexOptions`,
  `DiskIndexBatchOptions`, `DiskIndexConfirmPolicy`, `DiskIndexDigest`,
  `DiskIndexError`, `DiskIndexMode`, `IndexCompaction`, `StreamOptions::state`,
  `StreamBootstrapReport`, `bootstrap_stream_checkpoint[_with_progress]`,
  `VarlitStreamWriter::restore_checkpoint_and_open`, `compact_index`,
  `VarlitStreamReader::release_snapshot`, the generated
  `restore_stream_writer` and `bootstrap_stream_checkpoint[_with_progress]`,
  and the error variants `DiskIndex`, `IndexBusy` and `PublishedButIndexStale`.
  `SnapshotStatus` now reports how far a reader trails
  (`committed_len`, `records_behind`, `bytes_behind`). Stream create syncs
  the parent directory and reports `PublishedButParentSyncPending` naming the
  file when that fails.
- Add `Endian::NATIVE`, the byte order of the compilation target: a raw
  zero-copy type of plain integer fields declares it, so its views are refused
  on a host whose order is not the file's instead of reading swapped values.
- Add `MmapPayloads::raw_fixed_or_decode` and `MmapMatrix::raw_cell_or_decode`:
  the raw view where it can be taken, else the value decoded in its place
  (`RawView::Decoded`, `is_fallback()`), when the view is refused for byte
  order (decoded, converting it) or alignment (the bytes copied out, no
  decoding). Other refusals are returned unchanged; the value is not
  allocated.
- `zerocopy::byteorder` numbers (`U16`..`U128`, `I16`..`I128`, `F32`, `F64`,
  either order) are block fields, stored as the plain number they hold, with
  the same wire type and schema id: raw types built from them have alignment
  1 and are viewed in place on every host, which plain-field types (needing
  aligned payloads, which records and matrix slots generally are not) are
  not.
- Run the library and integration tests for big-endian `s390x` under QEMU in
  CI, and refuse host-byte-order conversions (`to_ne_bytes`, `transmute`, ...)
  in shipped code outside the three reviewed uses.
- Add bounded keyed storage (opt-in). A format that declares
  `keyed_storage: in_place(free_space = N%)` (or
  `FormatSpec::with_keyed_storage`) stores each keyed block once per key
  inside the file, in a B-tree of 4 KiB pages laid out the way SQLite lays
  out a table: leaves hold the records in key order (whole up to 1 KiB,
  else their first bytes and a chain of full overflow pages), interior
  pages hold the shortest separators between neighbouring keys. Pages are
  carved from blocks appended as needed and staged whole through the
  write-ahead ring; freed pages are reused once no reader or recovery can
  show a generation that used them (the writer raises the ring's mark,
  expiring older readers). Splits and merges keep pages at least half
  full; pages freed by mass deletes stay in the file for new keys.
  Each keyed block type has its own tree under a first branch held in the
  metadata (up to 64 types), so keys carry no type id. Keys are encoded
  big-endian, so keys put in increasing order fill pages in order, and a
  record stores its key fields once (in the key, not again in the value).
  `range_keyed` (and generated `range_<block>`) visits a type's records in
  key order over any range, on writers and readers, decoding each into the
  caller's value; it allocates nothing beyond the caller's buffer.
  `write_matrix_run_bytes` writes and commits a run of matrix cells in
  storage order in one call, staging a tile row at a time and each tile's
  commit bitmap once: loading 1M 44-byte cells takes 0.24 s instead of
  2.3 s cell by cell.
  Once publications take half its ring the writer checkpoints all of them:
  one read of the ring, without re-checking frames it published, and a
  range a later publication rewrites whole is not copied (matrix
  checkpoints of every generation skip it too). A reader keeps 512 tree
  pages (2 MiB, allocated at open) of its generation in memory. The keyed ring is 2 MiB and blocks grow to 1 MiB, so a
  file carries little space it does not use.
  Repeated updates no longer grow the file (the growth the security advisory
  describes). `KeyedStorage::with_change_budget` (64 MiB by default) bounds
  one round of changes; past it the writer publishes the round itself. Generated `put_<block>`, `get_<block>` and `remove_<block>`;
  `VarlitFile::put_keyed`, `get_keyed`, `remove_keyed`, `keyed_storage_stats`;
  `KeyedStorage`, `KeyedStorageStats` and
  `Error::KeyedStorageRequiresPut`. Kani proofs cover the entry search,
  separators, varints and how much of a record a cell keeps; the layouts are checked under
  Miri on a big-endian target; `keyed_storage_model` fuzzes it against a model.
- Stream `sync` and stream reader `follow` now run through the verified
  publication drivers that the indexed writer used, so the commit and follow
  protocols checked by Kani are the ones stream handles execute.
- Fix: a stream writer's immediate policy counted the format's own creation
  nonce and manifest records, so `after_records(n)` and `after_bytes(n)` fired
  one record early after `create`; counting now starts at the first caller
  write.

- Add explicit typed file inspection and strict application self-test qualification.
  Generated registries include user-defined block types; incomplete coverage is
  reported rather than accepted. See the [setup template](docs/self-check-guide.md#application-qualification-template).
- Organize native file operations into focused implementation files while
  retaining their logical module and private boundary. Consolidate current
  documentation and keep superseded audit/release evidence in Git history.
- Merge duplicate platform tests, remove empty feature placeholders, and expand
  allocation-refusal/retry checks with eight independent readers. Require local
  documentation links and the executable grouped-block quickstart in CI.
- Align the workspace, sibling dependencies and standalone consumer lockfiles
  at 0.13.0. Valid 0.12.1 native files are read without migration; matrix
  files must be recreated (see above).
- Add `ReadValidation::{FULL, CRC_ONLY, STRUCTURE_ONLY, TRUSTED}` through
  `ReadLimits::with_read_validation`. An unset override preserves existing
  behavior. Explicit choices separate data CRC from additional structure
  checks without changing stored checksums or resource ceilings. Bounds,
  finite traversal and committed-publication guards remain in every mode;
  explicit verification, recovery and index reconstruction retain strict checks.
- Add `ChunkedBytes::decoded_len` and `stream_range` for selected decoded ranges
  through caller-owned scratch. The scratch never grows; overlapping chunks
  are checked completely, and callback output is provisional until success.
- A matrix publication is no longer limited by the write-ahead ring. One that
  would take more than half the ring streams the rest of its changes into
  overflow records and names them with small ring frames; it commits with the
  same single barrier and is still all-or-nothing for readers and after a
  crash. Previously a sync that overwrote more than the ring held failed with
  `LimitExceeded`. A publication of any size commits with one small ring
  frame naming an on-disk index of its ranges; staged bytes go from the
  caller's buffer to the file through the handle's fixed buffers, and a matrix handle
  allocates nothing after open to write, publish, follow, read or
  checkpoint. Overflow records are reused once no reader can need them, also
  after the writer is reopened, and their free space takes new tiles and
  directory pages before the file grows. The matrix layout version is now 2:
  the metadata record gains the overflow list head, and matrix files written
  by an earlier 0.13 pre-release are refused with `InvalidMatrixLayout`.
- Readers no longer adopt a durable commit before its barrier returns. A
  transaction-marker format's file header gains a 64-byte `VPUB` block, the
  published end, which the writer rewrites in place (one 24-byte write, no
  barrier) after `commit_durable` and `sync` return, and at once for `commit`,
  `flush` and release. Readers, opened or following, stop there. Previously
  a follower could see the marker while its fsync was still running (96 % of
  windows in the format-bench `mixed-live` run). After an operating-system
  crash the last durable commit can stay hidden until a writer reopens the
  file. Files written before this have no block and are read as before; the
  header of a new transaction-marker file is 64 bytes longer.
- Matrix writes and follows issue fewer system calls. The entries of an open
  ring frame collect in the writer's existing 64 KiB copy buffer and reach
  the file in one write per buffer, the frame header with them when the frame
  fits (before: two writes per staged range and two per frame); the writer's
  own reads of what it staged are served from that buffer. An idle
  `follow()` reads the file length through the handle it holds instead of
  duplicating the handle. In the format-bench `cells` scenario (64 random
  1 KiB cells per durable update, four followers) this took the writer from
  about 184 to 4 writes per update; the update rate did not change measurably
  (an interleaved A/B of five 10 GB runs each was within noise), since
  checkpoint write-back dominates that scenario.
- Refuse data files that are not regular files. Opening a FIFO, socket,
  device or directory by path returns an `Io` error of kind `InvalidInput`
  instead of reading it, and on Unix the open no longer waits on a FIFO with
  no peer: the data file, lock marker and sidecars open with `O_NONBLOCK` and
  the type is checked on the open handle. Document the remaining I/O progress
  assumptions and where cancellation is observed.
- Refuse narrowing conversions that could silently truncate a length or count
  written to a file. Library code converts with a check or states the bound at
  the cast; `clippy::cast_possible_truncation` is denied outside tests.
- Add `ChunkedBytes::decode_into` to write a whole payload to an `io::Write`.
  It buffers one chunk, refuses a declared total above the limit before any
  output, and writes a chunk only after its length and CRC check; a failure
  leaves the earlier verified chunks in the writer.
- Add `Decoder::decode_value` and use it for library-owned codec composition.
  Reject whole-decoder replacement, retain completed charges on errors and
  exhaust callback authority on unwind. Add exact scalar transition contracts
  and compiler checks for state writes, mutable loans and callback routing.
- Verify the actual native header/footer producer-consumer pairs with full-width
  scalar fields. Exercise successfully generated files across writer resume,
  derived payloads, endians and compatible CRC/structure read policies.
- Add `TryClone`, `try_box`, `try_box_uninit`, `try_box_with` and
  `ScanCancellationToken::try_new`. Supported allocation refusals return errors
  with partial-output cleanup. Existing infallible APIs remain available.
  `ErrorContextAllocationFailed` retains allocation-free publication facts in
  `AllocationFailureContext`; callers must inspect them before retrying writes.
- Retain native follow progress across unchanged polls and incremental growth.
  A newly discovered commit replays its pending batch before publication.
  Writer changes and incompatible file state invalidate cached progress.
  Cache validated nonresident offsets within the existing directory budget,
  spilling when needed; acceleration failure falls back to checked traversal.
- Reduce ordinary native private directory rows to 13 bytes and compact eligible
  rewritten directories within the existing working allowance. These are private
  in-memory/scratch representations, not file-format changes.
- Screen zstd frame and chunk-container allocation hints against complete block
  output bounds, including legacy frames, before reserving output buffers.
- Audit vendored package identities separately from lockfiles and document mmap
  exposure to external writes and truncation.
- Allow disposable spills on `VARLIT_SPILL_DIR`. Each spill file is limited to
  `VARLIT_SPILL_MAX_BYTES`, 4 GiB when unset; a spill past the limit returns an
  `io::ErrorKind::StorageFull` error. Without `VARLIT_SPILL_DIR` spills use the
  platform temporary directory.

- Keep native frame validation in CRC-enabled indexed point reads: matching
  record/sidecar checksums do not permit unknown record flags. Share the
  positional frame parser without adding a payload checksum pre-pass.
- Preserve mutable liveness flags in positional record entries and block/key
  chain walks, so a record marked dead reports that state consistently.
- Reserve all declared internal stream tails when an embedded manifest is
  present. Indexed deletes no longer fail after writing their tombstone due
  to an undersized companion capacity. Accept the exact legacy capacity and
  upgrade it in the next ordinary write; clean opens and recovery need no
  primary scan or separate migration write.
- Preserve the format contract when skipping the redundant CRC pre-pass in
  typed streaming reads and disk-index rebuilds. `FormatContract` compression
  with CRC no longer rejects valid files with a schema-hash mismatch; consumed
  payloads still receive one checksum-verified read.
- Verify native record CRCs before returning mmap or raw fixed-block views.
  Whole-file mappings cache successful checks for their immutable lifetime;
  individual payload windows verify at construction.
- Bound matrix generation directory traversal by both checkpoint size and the
  declared scan budget, including empty aliased subtrees. Propagate malformed
  COW allocation-directory errors instead of silently omitting their evidence.
- Validate native mutation boundaries and rewrite sources, and bound disk-index
  descent using checked child metadata and finite visit budgets. Tests
  cover hostile metadata, allocation refusal, short reads, I/O failure, cleanup,
  retry and independent readers around publication.
- Add required Kani contracts and deliberate-defect controls, Loom cancellation
  models, coverage reports and dependency inventories. Audit all existing Miri
  exclusions against their native/ASan coverage and remaining gaps. See the
  [verification guide](docs/verification.md) for exact scopes and commands.
- Native handles allocate their read buffers when they open and reuse them. A
  format with variable blocks and no compression holds about 144 KiB from open
  (two 64 KiB chunk buffers and a 16 KiB read window); compression adds a
  compressed-chunk buffer and a decompression context. The read paths listed
  in `crates/varlit/tests/read_allocations.rs` make no allocator calls once the
  handle and the caller's values have been used once. Keyed passes such as
  `key_tail_offsets_into` still allocate their result.
- When a byte, string or numeric vector field must grow, its old buffer is
  freed before the new one is allocated, so the two are not live together.
- `VarlitFile::verify_all` no longer grows the handle's buffer to the largest
  record: records longer than the buffer are checksummed by streaming them.
- On a handle without a record list, `VarlitFile::verify_all` and paged
  `blocks`/`blocks_from` check and decode small records from the read window
  that framed them instead of reading each record again. In `mixed_load_bench`
  on a 5.5 GiB file, read system calls fell from 2.68 M to 36 k for a paged
  pass over 2.65 M fixed records, and from 2.77 M to 137 k for `verify_all`.
- `VarlitFile` appends no longer copy a chunked record's payload into a second
  buffer, and unlinked deletes reuse the writer's buffer for the tombstone.
  For the cases in `crates/varlit/tests/write_allocations.rs` (no
  compression), appends, deletes, flushes and syncs make no allocator calls
  after warm-up. Stream writers are unchanged.
- Fix `merge_keyed_files`, `compact_keyed_file(s)` and the merge estimate failing
  with `UnexpectedEof` on inputs large enough to open from an anchor.
- Fix `follow()` failing with `CorruptTail` when it met the writer's next record
  half written under a format without a commit marker (matrix cell-bitmap
  formats included); it now stops before that record and reads it on a later
  call. Opening a file still reports a torn tail.
- Fix `MmapMatrix::cell_payload_window` refusing cells whose slot an anchor
  splits (`MmapPayloadOutOfBounds`); such a cell is copied once on first use.
- `diagnose_file` no longer reports `matrix.storage.sparse_disabled`,
  `matrix.storage.allocation_map_unavailable` and
  `matrix.storage.hole_punch_unavailable` on every matrix file. They described
  the removed layout; tiled storage uses none of those capabilities.
- `diagnose_file` on a matrix file now runs `verify_matrix_metadata()`, which
  checks every tile header and commit bitmap, and reports each finding as
  `file.matrix.recovery_finding`. If verification itself fails it reports the
  error `file.matrix.verification_failed`. It previously reported no matrix
  findings.
- Refuse a matrix write-ahead ring header whose checksum holds but whose
  fields are impossible (offsets outside the ring, unordered or saturated
  generations) and a ring placed outside the file, with `InvalidMatrixLayout`.
  Such a file previously overflowed an offset computation at open, which
  panics in builds with overflow checks.
- Refuse a matrix tile directory root or entry that cannot be a file offset,
  and a directory height above eight, with `InvalidMatrixLayout`. Directory
  pages carry no checksum; such a value previously overflowed an offset
  computation (found by `matrix_arbitrary`).
- Verification of tiled matrix storage: ten Kani harnesses (ring headers and
  offsets, frame stepping, frame placement, frame entry bounds, slot ranges,
  Morton keys, metadata region ends), two Loom models of the tile reader lock,
  and a test that kills a writer process mid-publication and reopens the file.
- 32-bit and big-endian targets are checked in CI as unstable support: the
  workspace's tests run as `i686-unknown-linux-gnu` binaries, and Miri
  interprets the unsafe modules for i686 and s390x and the
  byte-order-sensitive unit tests for s390x. Nothing was run on such hardware.
- `varlit-core` no longer converts a file-sized `u64` to `usize` with `as`:
  263 conversions go through checked helpers, so a value that does not fit a
  32-bit address space is refused with `LengthOverflow` (or was a format
  constant, checked at compile time) instead of losing its high half. 64-bit
  behaviour is unchanged.
- The crates deny `unsafe_code`: `varlit` and `varlit-macros` forbid it, and
  `varlit-core` allows it only at declared sites, each with a reason. The
  codec's raw-memory code moved into one module with safe functions.
- Miri interprets the unit tests of the modules containing `unsafe` code it can
  execute instead of every portable unit test, and refuses to run when
  `unsafe` appears outside `scripts/miri-scope.json`. The run takes minutes
  instead of exceeding its five-and-a-half-hour limit.
- A bulk vector decode whose size computation overflows now leaves the
  destination empty, as every other refused fill does.
- Verus verifies the matrix tile slot arithmetic in the production source for
  every admitted block shape (`tools/verus`, run in CI). The specifications
  are behind a cfg only Verus sets; ordinary builds are unchanged.
- The matrix writer's frame placement and its checkpoint's room estimate now
  share one rule; they differed by one byte when the oldest kept frame started
  at ring offset 0, which could cost one extra checkpoint. Matrix metadata
  layout uses checked arithmetic and refuses a layout that would overflow.
- Refuse matrix overlay ranges whose offset would overflow with
  `InvalidMatrixLayout` instead of panicking (found by `matrix_arbitrary`).
- Add the `mixed_load_bench` example: a concurrent writer and follower on a
  file of a given size, reporting per-phase heap peak, allocator calls and read
  system calls.

Earlier releases are recorded in the [version history](https://github.com/shim9610/varlit/blob/9343ea1754947d3af8e03dfa525d6ba5af856008/CHANGELOG.md).

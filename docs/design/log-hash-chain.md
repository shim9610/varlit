# A hash chain over log records

Status: stage 1 and stage 2 implemented, experimental, behind the
off-by-default `hash-chain` cargo feature (issue #99). The decisions taken and
what remains are in [Implementation](#implementation) at the end. The rest of
this note is the proposal as reviewed, written 2026-12-10 against
`design/log-hash-chain` at `4ef697a`; where the implementation differs, the
last section says so.

How to read the evidence in this note:

- A `path:line` reference means the claim was checked by reading that code or
  document on this branch; a path without a crate is under
  `crates/varlit-core/src`. No test, build or benchmark was run for this note.
- *Inferred* marks a conclusion that was not checked directly. *Estimate*
  marks a size or cost that was not measured.
- Statements about 0.13.1 were checked against the release commit `2432580`.
- Crate facts (versions, licences, dependencies, features, MSRV) were read
  from the crates.io registry on 2026-12-10. Speeds are orders of magnitude
  recalled from published benchmarks, not measured here.

## Problem

A keyed block kept in the log (`keyed_storage = log`) and every unkeyed log
block keep all their records, and the maintainer wants them to serve as audit
trails ([known limitations](../known-limitations.md#keyed-storage)). The only
check on those records is CRC-32, which the spec itself calls "a
corruption-detection aid, not an authenticity or tamper-proofing mechanism"
(`docs/spec.md:1540`). Anyone who can write the file can change a record and
its CRC, remove a record, or cut the file at a commit boundary, and nothing
in the file shows it. Issue #99 asks for an optional hash chain.

## Today

- **Record checksum.** CRC-32 over the stored payload and footer, and over the
  header under `crc32_with_header` (`file/record_checksum.rs:114` to `:129`).
  Under `liveness: footer_flags` the footer's last word is outside it
  (`record_checksum.rs:104`).
- **Footer.** Fixed 32 bytes: magic `VRF1`, version, flags, two offsets, a
  zero `footer_crc32`, a reserved word (`native_layout.rs:194`,
  `file.rs:96`). A reader refuses a version other than 1, a non-zero
  `footer_crc32` and unknown flags with `InvalidRecordFooter`
  (`native_layout.rs:783`, `:796`). There is no room for a 32-byte digest.
- **Two chains exist, neither cryptographic.** The `VCM2` marker folds
  `(offset, sequence, header checksum)` of a transaction's records with a
  64-bit mix (`file/scan/commit_marker.rs:54`), from state the writer keeps
  inline (`CommitScope`, `file/tails.rs:631`). A stream sync marker carries
  the CRC-32 of every byte since the previous one (`sync_marker.rs:42`,
  `docs/spec.md:155`). Both exist to find torn writes after a crash.
- **Offset chains.** `prev_same_block_offset` and `prev_same_key_offset` are
  navigation, rewritten when a rewrite moves records
  (`file/mutation/defragment.rs:19` to `:31`).
- **What an old reader refuses.** An unknown container marker
  (`UnsupportedContainer`, `native_layout/header_fields.rs:150`), unknown
  record flags (`file/header_codec/payloads.rs:410`), a footer that is not
  version 1. What it does **not** refuse: an unknown header extension block
  is skipped (`file/header_codec/slots.rs:502`), an unknown internal block id
  is kept without being interpreted (`payloads.rs:477`), and a schema hash is
  compared only when the format pins one (`file/record_io.rs:58`,
  `format/spec_getters.rs:27`). The three functions are the same at
  `2432580`.

## What a chain can claim

The adversary considered can write, replace or truncate the file. The writer
process is trusted while it writes. A hash chain gives each covered record a
place in a running digest; the newest digest is the **head**.

| Held by the verifier | Detected | Not detected |
| --- | --- | --- |
| Nothing but the file (unkeyed chain) | Damage and edits made without recomputing the chain: a changed, dropped, duplicated or reordered covered record whose own CRC still holds | Any edit by someone who recomputes the later links. This is consistency, not tamper evidence |
| A head stored where the adversary cannot write | Any change, removal, insertion or reorder among the records that head covers; truncation below it; a rewritten file that no longer contains that history | Anything after that head until a newer head is exported; rollback to a state at or after the head the verifier holds |
| A key the adversary lacks (keyed MAC per link), no external head | Any change, removal or reorder inside the published links | Truncation at a link boundary and replacement by an older copy (both are valid prefixes); forgery by any holder of the key, which includes every verifier and anyone who later reads the key from the writer's host |
| Both | The union of the two rows above; the external store is needed only against rollback | A writer that records false data. No scheme here addresses that |

In every row the claim covers only the blocks the chain covers, only from the
publication that linked them, and only at the moment of verification. Keyed
storage pages and matrix tiles are never covered (see
[extent](#what-the-chain-covers)).

**Where a trusted head can live.** Outside the file: the writer returns the
head after a publication and the caller stores it elsewhere or signs it with
its own key. A caller's signature is what lets a third party verify without
being able to forge; varlit would not sign anything. Or as a MAC under a
caller-supplied key that is never stored in the file. Or both. A head kept
in the same file (say, in the editable header region) adds nothing against
this adversary.

**With no external head and no key, the honest claim is** stronger accident
detection than CRC-32, including removal and reordering of intact records.
The documentation must not call that tamper evidence.

**How other systems do it.** Hash chains with an evolving MAC key (Schneier
and Kelsey's secure audit logs; systemd-journald's forward secure sealing,
which seals each interval and keeps the verification key off the host).
Signed hash blocks sent with the log (signed syslog, RFC 5848). Merkle trees
with a signed tree head, inclusion and consistency proofs (Certificate
Transparency, RFC 6962 and RFC 9162), which rely on parties outside the log
to notice a rollback or a fork. In all of them the trust anchor is a key or
a head outside the log's own bytes.

**Chain or Merkle tree.** A Merkle tree buys two things: a proof that one
record is in the log, of `O(log n)` hashes, for a party that holds only the
root; and a proof that a newer root extends an older one. Both serve
verifiers that do not have the file. A varlit file has one writer, and its
verifiers open the file and read it sequentially. For them a chain with a
stored head per publication gives the partial verification that matters,
"verify only what was appended since the head I hold", for much less work.
A plain chain fits better now. The leaf below is defined so that a tree over
the same leaves can be added later.

## Hash function and dependency

| | SHA-256 | BLAKE3 | BLAKE2b |
| --- | --- | --- | --- |
| Crate | `sha2` 0.11.3 | `blake3` 1.8.9 | `blake2` 0.11.0 |
| Licence | MIT OR Apache-2.0 | CC0-1.0 OR Apache-2.0 OR Apache-2.0 WITH LLVM-exception | MIT OR Apache-2.0 |
| Dependencies | `cfg-if`, `cpufeatures`, `digest`, `crypto-common`, `hybrid-array`, `typenum`; `block-buffer` (*inferred*, through `digest`'s default feature) | `arrayvec`, `cfg-if`, `constant_time_eq`, `cpufeatures` (x86); build: `cc` | `digest` and what it brings |
| New in `Cargo.lock` | 6 (`cfg-if`, `cpufeatures`, `libc` are there) | 3; `cc` is there only through `zstd-sys` | 5 (*inferred*) |
| Build | Rust only | a build script; C and assembly unless feature `pure` | Rust only |
| `no_std`, alloc | `no_std`; `alloc` is a default feature that can be turned off | `no_std` without the default `std` feature | `no_std`; `alloc` can be turned off |
| MSRV | 1.88 | not declared; edition 2024, so at least 1.85 | 1.85 |
| Speed, one core | about 0.3 to 0.5 GB/s portable, 1.5 to 2.5 GB/s with SHA instructions | several GB/s with AVX2, AVX-512 or NEON | about 1 GB/s |
| Keyed mode | no; HMAC through `hmac` 0.13.0 (one more crate, `digest` only) | built in (32-byte key) | part of the algorithm; the crate's MAC types were not checked |

For scale, `crc32fast` runs at several GB/s. The workspace MSRV is 1.95
(`Cargo.toml:15`), above every candidate. Also considered: SHA-512/256 (same
crate; faster only without SHA instructions); SHA-3 (no advantage here);
`ring` and `aws-lc-rs` (C and assembly, far more than one hash; not
evaluated); SHA-256 written in this repository (no dependency, but portable
speed only and our own cryptographic code to maintain).

**Against the dependency policy.**

- `scripts/check_runtime_dependencies.py:21` refuses `redb`, `crossbeam*`,
  `loom`, `kani-verifier`, `cargo-llvm-cov`, `cargo-cyclonedx`, `tempfile`
  and `windows-sys` on any non-dev edge. No candidate has one of them as a
  normal or build dependency; `blake3` names `tempfile` and `windows-sys`
  only as dev-dependencies.
- `deny.toml:15` allows Apache-2.0, BSD-2-Clause, BSD-3-Clause, MIT and
  Unicode-3.0. The `sha2` and `blake2` families pass as they are. `blake3`
  and `constant_time_eq` pass through the Apache-2.0 arm of their
  expressions (*inferred*; `cargo deny` was not run).
- Every candidate comes from crates.io, the only allowed source
  (`deny.toml:82`). `cpufeatures` 0.3 is already locked at 0.3.1, so no
  second version appears.
- The change must also update `fuzz/Cargo.lock` and the five lockfiles
  under `tools/`, because the locked fuzz job fails when a lockfile is
  rewritten (`docs/verification.md:496`), and regenerate the six SBOMs
  (`docs/verification.md:517`).

**Proposed: SHA-256 through `sha2`, with `default-features = false`.** A
head can be recomputed with common tools, the crate has no build script and
no C, and SHA instructions make it fast on current x86-64 and ARM64. BLAKE3
is faster in software and has a keyed mode, at the price of a build script
and `cc` in every build. The link record carries a function byte, so a
second function can be added later.

**A cargo feature, `hash-chain`, off by default.** `integrity` became
always-on because it gated no dependency ("No dependency is added",
`CHANGELOG.md:22`) and made the same format behave differently between
builds. This is the other case: six packages that most users do not need.
It follows `compression-zstd`: a build without the feature refuses to create
or open a format that declares a chain, with a typed error, as compressed
records are refused without their backend (`docs/spec.md:888`). It must
refuse, never ignore: a writer that ignored the declaration would append
unlinked records.

## What the chain covers

**One chain per file**, over the records of the covered blocks, in log
order.

- *Per block type* would not show that records of two types were reordered
  against each other, and needs one head per type.
- *Per key* would not show that a key and its whole history were removed,
  and the number of heads would grow with the keys, which a writer may not
  hold in memory under the allocation rules.

**Declaration.** The format declares the chain and its function,
`hash_chain: sha256;`, and every log block is covered unless it opts out
with `hash_chain = off`. Opt-out is proposed because a forgotten opt-in is a
silent gap in an audit format (open question 3). The block setting is read
by the shared declaration parser
(`crates/varlit-macros/src/modules/block_decl.rs:1`), next to
`keyed_storage` (`format_parse/blocks.rs:114` there), so an inline block and
the derive accept the same spelling. It is carried on `BlockIdentity` beside the keyed placement
(`format/descriptors.rs:93`), and `FormatSpec` gains the function.

**Covered.**

- Every user record of a covered block, fixed or variable, keyed or not.
- Every tombstone and op record (`0xFFFF_FFFE`, `0xFFFF_FFFD`) of a file
  whose format covers a keyed block: a removed tombstone would bring a
  deleted key back. They share one id across block types
  (`file/append.rs:452`), so all of them are covered.

**Not covered.**

- Commit markers and sync markers, which decide where the log ends. That is
  the truncation question, and only an external head answers it.
- Index checkpoints, segments and open digests, whose payloads are offsets
  (`docs/spec.md:1267`, `:1372`); the manifest; the stream creation nonce;
  application metadata entries ([open question 3](#open-questions-for-the-maintainer)).
- In-place records (`0xFFFF_FFF3`): matrix tiles, the ring, keyed storage
  pages. Their payloads change after they are appended and are outside even
  the record CRC (`file.rs:113`, `record_checksum.rs:32`). **A format may
  declare a chain beside a matrix or keyed storage, and the chain says
  nothing about either.** Every report names the covered block ids and
  states this.
- Header extension blocks, anchors, the mutable footer word, and footer
  offsets. The file's magic, format version, computed schema hash and the
  chain function are bound into the genesis value instead.

**The existing offset chains** stay what they are; the hash chain is not
walked through them. All records of a covered keyed block are in the chain
in log order, so the history of one key is complete relative to a trusted
head.

**Leaf and fold.** With `H` the declared function and all integers
little-endian whatever the format's byte order:

```text
genesis = H(0x02 | "varlit-chain-v1" | magic | format version | schema hash | function)
leaf(r) = H(0x00 | block id | block version | flags | sequence
                 | stored length | uncompressed_len_hint | stored payload)
h       = H(0x01 | h | leaf(r))          for each covered record, in log order
head    = H(0x03 | h | link index | covered end | total records)
```

The leaf takes every header field except the checksum, and nothing of the
footer, so it does not depend on where the record lies. The next range
continues from `h = head`. The prefixes separate the four uses, as RFC 6962
separates leaves from nodes.

**Stored bytes, not logical bytes.** The leaf hashes the payload as stored:
compressed if the record is compressed, with the `VRCK` header and table if
it is chunked (`docs/spec.md:119`). The writer hashes what it writes; a
verifier needs no decoder and no `compression-zstd` build, and checks bytes
before any decoder reads them. The price: recompressing a record changes its
leaf. No operation allowed on a chained file does that
([below](#operations-that-rewrite-or-drop-records)).

## Options

Common to all three: the declaration above, and the chain folded into the
schema hash only when declared, as the other optional parts are
(`format/spec_schema.rs:166` to `:195`). A format without a chain writes the
bytes and the hash it writes today, so **0.13.x files open unchanged**.

**Old readers and writers must refuse a chained file.** The schema hash
cannot do it, being compared only when pinned. A header block or a new
internal record alone cannot either: 0.13.1 skips both, and a 0.13.1
*writer* would then append records no link covers. The proposal is a new
container marker (`VARVE4`: `VARVE3` framing plus a header block listing the
features a build must know), which 0.13.1 answers with
`UnsupportedContainer`. (0.14 already adds the `VARVF1/2/3` family that way,
for the framing of variable blocks in positional slots; a chained marker
would need its own value in both families.) [One publication](one-publication.md) asks for the
same kind of refusal (its open question 6) and
[keyed heaps](keyed-heaps-per-block.md) for a metadata version (its
question 8); one mechanism should serve all three
([open question 4](#open-questions-for-the-maintainer)). An existing file
cannot be given a chain in place: its records are copied into a new file.

### A. A digest in every record footer

Footer version 2: the 32 bytes of today plus a 32-byte running digest; the
head is the digest of the newest covered record. It costs 32 bytes per
record, covered or not, or a footer length that depends on the block id.
`RECORD_FOOTER_LEN` is a constant behind the layout tables and every extent
computation (`native_layout.rs:269`, `file/record_index_entry.rs:140`,
`:394`, `:404`, `file/mutation.rs:493`, `file/mmap_views.rs:320`, `:837`),
so this is the widest change. It gives damage located to one record, and no
record is ever unlinked.

### B. A link record per publication

The writer folds each covered record into `h` in memory. A publication that
added covered records appends one internal **link record** before its commit
marker or sync marker. Proposed id `0xFFFF_FFF2`, the next free one
(`docs/spec.md:65` to `:78`), version 1, payload 88 bytes, little-endian:

```text
"VHCL" | version u16 = 1 | function u8 | flags u8 | link index u64
| previous link offset u64 (u64::MAX: none) | covered start u64
| covered end u64 | total covered records u64 | head [32] | self offset u64
```

- **On disk.** 152 bytes per publication (header, payload, footer), nothing
  per record. A publication without covered records writes no link, as with
  segments (`docs/spec.md:1227`). Record framing is unchanged.
- **Finding the head.** The newest link: met by the scan of an ordinary
  open, or reached through the block tail of its id on the routes that carry
  tails (`file/mutation_permit.rs:272`, `:413`). The header-tail table
  reserves ten internal ids and pins that number (`file.rs:410` to `:416`);
  a chained format either reserves one more or refuses `header_tails`.
- **Gives.** The head becomes durable exactly with the publication;
  verification from a held head is a seek and a forward read; a failure is
  located to one publication.
- **Costs.** Records are linked only at publication, so the format must have
  a commit boundary (see [write path](#write-path)).

### C. A Merkle tree

Leaves as above; the writer keeps the frontier (at most 64 digests, 2 KiB
inline) and stores a root per publication as in B. Inclusion proofs need the
interior nodes stored (about 32 bytes per record more) or recomputed by
reading the log. It gives proofs for verifiers without the file, and costs
everything in B plus the tree arithmetic, node storage and its recovery. No
user of the proofs is known.

### Comparison

| | A: footer digest | B: link per publication | C: Merkle |
| --- | --- | --- | --- |
| On-disk change | footer v2, +32 B per record | one internal record per publication | B plus nodes |
| Record framing | changes | unchanged | unchanged |
| 0.13.x files | open unchanged | open unchanged | open unchanged |
| 0.13.x on a chained file | refuses | refuses (by the marker) | refuses |
| Hashing per record | payload once, +1 block | payload once, +2 blocks | payload once, +2 to +`log n` |
| Extra barriers | none | none | none |
| Fixed state in the handle | 32 B | about 100 B | about 2 KiB |
| Verify from a held head | walk back to it, then forward | seek, then forward | as B |
| Failure located to | a record | a publication | a publication, or a record with nodes |
| Kani | record-extent and framing harnesses redone for two footer lengths | link codec and fold transition (hash stubbed) | B plus tree harnesses |
| *Estimated* size with tests | 1,500 to 2,500 lines | 800 to 1,400 | B plus 1,000 to 2,000 |

## Write path

For option B.

**Cost per record.** One leaf hash over 29 bytes and the stored payload, and
one fold over 65 bytes. The native writer holds the stored payload as one
slice at that point (`file/mutation_permit.rs:150` to `:166`), where it
already computes the CRC (`mutation_permit.rs:303`); the stream writer's
append path was not read. The fold would be applied after the write
succeeded, where the block tail and the commit scope advance
(`mutation_permit.rs:413`, `:415`), and the append snapshot would carry the
old value so that a rolled-back append restores it
(`file/append/durability.rs:7`). **Per publication:** one 152-byte record
and one hash, and no barrier of its own, since the link is among the bytes
the publication's barrier covers.

**Fixed state.** Inline in the writer handle, like `CommitScope`: `h`
(32 bytes), link index, previous link offset, covered start, pending and
total record counts (five `u64`), and later a 32-byte key. A reader that
verifies while it follows holds `h` and three `u64`. Hasher objects live on
the stack. Verification reads through the 64 KiB stream buffer the handle
already uses for checksums (`file.rs:436`, `record_checksum.rs:63`). **No
`Vec`, `Box` or other heap container is needed**, and nothing grows with the
log, a publication or a record. A record over 64 KiB is stored chunked; its
leaf covers the stored payload, table included, and a verifier streams it
through the same buffer without holding the record. No size is refused.

**Commit boundary required.** A covered record is tamper-evident from the
link that covers it; until then it has a CRC only. To keep unlinked records
from ever being committed, the first version requires a boundary record:
a `transaction_marker` policy for native handles, the sync marker for stream
handles (which refuse marker policies and write one at every sync,
`stream/roots.rs:31`, `stream/writer.rs:431`, `:703`). Every path that
writes a marker writes the link first, including the marker a matrix or
keyed store sync writes over user records (row 5 of
[one publication](one-publication.md); not re-read). A covered record with
no link before the next boundary is then an error, not a state.
Supporting `none` and `record_footer` would need a rule for an unlinked
committed tail, which a keyed chain cannot make safe: the next writer would
link records it did not write
([open question 5](#open-questions-for-the-maintainer)).

**Crash and torn tails.** A writer open under a marker policy truncates
everything after the last valid marker (`docs/spec.md:881`); a stream writer
open cuts after the last sync marker that verifies (`docs/spec.md:162`). The
link lies before its marker, so it is kept or cut with the records it
covers. After recovery the head is the newest surviving link's, and the
writer restores its state from that record alone. No new recovery rule is
needed.

**A head can be rolled back.** `commit()` promises visibility without a
barrier, and under `single_barrier` such commits roll back with their anchor
(`docs/durability-model.md:589`). A head exported after one can name records
a crash removes, and a later verification against it reports truncation,
correctly. Each head therefore says whether it is durable, and callers are
told to export heads after `commit_durable` or `sync`.

**One publication.** That design moves the commit point of a file with ring
storage and log blocks into the ring's commit frame (its Option A) or a
`VPUB` slot (its Option B). Either way the link is an ordinary log record
inside the run the publication names, so it is adopted or cut with its
generation, and this note does not depend on which is chosen. Two points of
contact: the boundary requirement above becomes "a marker policy or joint
publication", and the commit-path code touched here (`close_commit_point`,
`file/append/durability.rs:174`; `commit_durable`, `file/append.rs:541`) is
the code #85 restructures. The 64-bit chain in that design's log frame is a
torn-write check and is not replaced by this one.

## Operations that rewrite or drop records

A format with keyed storage already refuses `defragment`, keyed merge and
compaction, `replace_block`, `replace_rewrite` and stream handles
(`file/mutation/defragment.rs:59`, `file/merge.rs:223`,
`file/mutation.rs:26`, `file/mutation/rewrite.rs:43`, `stream/roots.rs:9`).
A chained format refuses more, per format and not per block, because every
generation rewrite moves the links:

| Operation | On a chained format | Later, if wanted |
| --- | --- | --- |
| `defragment` | refused | a new file whose genesis binds the old head and what was dropped |
| `merge_keyed_files`, `compact_keyed_file(s)` | refused: the output would be a new history without the input's | an output whose genesis names the input heads |
| `replace_block` | refused | none: it changes a covered record |
| `replace_rewrite` | already refused for footer formats (`rewrite.rs:33`), which a marker policy implies; refused by name as well | none |
| `replace_fixed`, `replace_fixed_in_place_exclusive` | refused. For an uncovered block they would leave the links valid (*inferred* from `mutation.rs:287`), which could be allowed after checking | allow for uncovered blocks |
| `mark_record_dead` | refused for a covered record: the mark asks `defragment` to drop it (`file.rs:98`) | |
| `delete` (tombstone), `push_op` | allowed: they append, and the appended record is covered | |
| Truncation by recovery | cuts only what no publication committed; see [write path](#write-path) | |
| Re-creating the file at its path, or renaming another file over it | not preventable; detected only against an external head | |

No public truncate or rewind call exists (searched `pub fn` in
`crates/varlit-core/src`). Each refusal is `InvalidFormatSpec` with a
message naming the chain, as the existing ones name keyed storage.

## Verification

A `ChainHead` is a small `Copy` value: function, link index, count of
covered records, covered end, the link's offset (a hint, checked when used),
the 32-byte digest, and whether it is durable.

- `chain_head()` on writers and readers, native and stream: the newest
  published link, or `None` before the first.
- `verify_chain(from, expect)`: recomputes the chain and compares it with
  every link. `from = None` starts at the genesis and reads every covered
  record once: I/O proportional to the file, memory fixed. `from = Some(h)`
  finds the link `h` names, requires its stored head to equal `h.digest`,
  and reads only what follows: I/O proportional to the bytes appended since.
  `expect` is the head held outside the file; without it the result is
  consistency only, and the report says so.
- Verifying while following: an opt-in reader mode folds the covered records
  `follow()` frames (`file/follow.rs:219`) and checks each link it meets. A
  failed link is an error and the reader keeps its previous end. Whether
  `follow` reads payloads today was not checked; this mode reads them.
- A stream reader offers the same calls; its links precede sync markers.

**Errors.** A new variant of the non-exhaustive `Error` (`error.rs:8`),
`ChainMismatch { kind, link_index, link_offset, covered_start, covered_end }`,
distinct from `ChecksumMismatch { offset }` (`error.rs:252`), which a
damaged covered record still raises first.
The kind is `Head` (the recomputed head differs from the stored one),
`Expected` (the stored head differs from the caller's), `Truncated` (the
file ends before the caller's head), `Unlinked` (a covered record with no
link before its boundary) or `Structure` (a link's index, offsets or counts
do not follow the previous link). It carries no digests, to keep the error
small; they are in the report.

**Reports.** `verify_chain` returns the links and records verified, the
head reached, the covered block ids, and whether an external head was
compared. There is no function named `self_check`; the guide's entry points
are `diagnostics()`, `diagnose_file` and `self_test`
(`docs/self-check-guide.md:64` to `:100`). `diagnose_file`
(`diagnostics/diagnose.rs:88`) would add `chain.verified` (information, with
the head and the words "consistency only; compare this head with one held
outside the file") or `chain.mismatch` (error), and `classify_error`
(`diagnose.rs:291`) a domain for the new variant. `self_test` gains a step
that publishes, reads the head and verifies. `verify_all`
(`file/directory/scan.rs:94`) stays a CRC check and says so.

## Recommendation

Option B, SHA-256, one chain per file, an unkeyed chain with an exported
head first.

1. Record framing does not change, which keeps the change away from the
   code every reader and most proofs depend on.
2. The head moves only at a publication, so its durability is the
   publication's and crash recovery needs no new rule.
3. The trusted head lives outside the file, the only place that answers
   truncation and rollback. A keyed mode can follow without a new format
   version (a flag and 32 more bytes in the link).
4. About 100 bytes of inline state meet the allocation rules.
5. A Merkle structure over the same leaves stays possible.

**For 0.14 the honest answer is: the design, and at most stage 1.** The
feature needs the refusal mechanism that #85 also needs, and it edits the
commit path #85 rewrites. A format with keyed storage and an audit block in
the log is exactly the "joint file" of that design, so the case the issue is
about should be built after #85, not beside it.

| Stage | Release | Content |
| --- | --- | --- |
| 0 | 0.14 | This note reviewed; the open questions answered; the refusal mechanism decided together with #85; id `0xFFFF_FFF2` reserved in the spec |
| 1 | 0.14 only if stage 0 ends early, else next | Behind `hash-chain`, marked experimental: declaration, link record, fold, `chain_head`, whole-file `verify_chain`, the refusals, for formats without ring storage and for stream handles |
| 2 | after #85 | Files with ring storage; the link inside a joint publication |
| 3 | later | Verify from a held head, verify while following, `diagnose_file` and `self_test` |
| 4 | later, on request | Keyed links (HMAC-SHA-256 or BLAKE3), key evolution; allowed rewrites of uncovered blocks |
| not planned | | Option A; Option C until someone needs proofs without the file; signing inside varlit |

### Tests and proofs

| Stage | Tests | Proofs and gates |
| --- | --- | --- |
| 1 | Known-answer vectors for genesis, leaf, fold and head; every single-byte change of a covered record or a link fails `verify_chain`; dropped, duplicated and swapped records; truncation at each boundary against a held head; a crash at every write of a publication leaves the previous head or the new one; each refusal; 0.13 fixtures open unchanged; a build without the feature refuses a chained format; `write_allocations.rs` and `read_allocations.rs` cases for the chained paths | Kani: link encode and decode round trip, and the fold and link transition with the hash stubbed, registered in `docs/verification/proof-contracts.json` (120 harnesses in 20 groups today, `docs/verification.md:137`); `production-inventory.json`, `caller-contracts.json` and `state-transitions.json` re-recorded for the append and commit paths; `check_publication_protocol.py` if the stream commit driver gains a step (`stream/writer.rs:437`); the dependency checks above |
| 1 | Fuzz: a new `hash_chain_damage` target (no panic; any change inside the covered range fails against a held head), and a chained format added to `native_arbitrary`, `stream_damage` and `stream_state_machine` | Miri scope unchanged if the new module has no `unsafe` |
| 2 | The joint crash tests of [one publication](one-publication.md), step 4, with a chained log block | Its ring harnesses, unchanged by this feature |
| 3 | A live follower that verifies at every poll; verification from each earlier head | Reader-side fold harness |

While developing, only the checks of the changed code run; a full suite run
needs the maintainer's approval (`AGENTS.md`).

## Open questions for the maintainer

1. Is the first deliverable an unkeyed chain with an exported head, with
   the documentation saying that the file alone proves consistency only?
2. Is SHA-256 through `sha2` acceptable (six new packages), behind an
   off-by-default `hash-chain` feature, or always on like `integrity`?
3. Is every log block of a chained format covered unless it opts out
   (proposed), or only blocks that opt in? Are application metadata entries
   (`write_metadata`) covered?
4. How should 0.13.x be made to refuse a chained file: a new container
   marker with a required-features block (proposed) or something else, and
   is it the same mechanism as the version step #85 and #87 ask about?
5. May the first version require a `transaction_marker` policy or a stream
   handle, leaving `none` and `record_footer` formats without a chain?
6. Is a failure located to a publication enough, or is per-record location
   (Option A: 32 bytes per record and a footer change) required?
7. A separate leaf hash per record (proposed: two more hash blocks per
   record, keeps a Merkle tree possible), or records hashed straight into
   the running value?
8. Should the genesis bind a per-file random value, so that two files with
   the same records have different heads? A log-only native file has no
   creation identity today (`docs/known-limitations.md:220`).
9. Are the blanket refusals acceptable at first, including `replace_fixed`
   on blocks the chain does not cover, and `header_tails` with a chain?
10. Is a keyed mode wanted, with which function, and with key evolution
    (forward security) or a fixed key?
11. Is a head from a non-durable `commit()` returned and marked not durable
    (proposed), or withheld until a durable publication?
12. Is stage 1 wanted in 0.14 for formats without ring storage, or does all
    implementation wait for #85?

## Implementation

The maintainer's answers (issue #99) and the choices made while building it.

### Decisions

| Question | Answer |
| --- | --- |
| 1, 10. Keyed or unkeyed | Both. `hash_chain: sha256` is unkeyed; `hash_chain: hmac_sha256` takes a 32-byte key the application lends to the handle. No key evolution. |
| 2. Function and dependency | A `ChainHash` trait (`reset`, `update`, `finish -> [u8; 32]`, `function_id`, `keyed`). SHA-256 (id 1) and HMAC-SHA-256 (id 2, RFC 2104 over `sha2`) ship behind `hash-chain`, which adds `sha2` and its five dependencies. Ids 128 to 255 name an application's own function, lent with `set_chain_hash`; those need no feature. |
| 3. Coverage | Every log block, unless the block says `hash_chain = off`; tombstones, ops and metadata entries are covered. Other internal records and in-place records are not. |
| 4. Refusal by older builds | Through the schema hash: a chain needs a pinned schema hash, and the declaration, its function and the opted-out block ids are folded into the computed one. A build that does not declare the chain computes another hash and refuses the file. There is no new container marker. |
| 5. Policies | An append-log file needs a `transaction_marker` policy; a file with `log_storage: region` keeps the head in its region. `none`, `record_footer` and stream handles are refused. |
| 6. Location | To a link (a commit point), not to a record. |
| 7. Leaf hash | A separate leaf per record, as proposed. |
| 8. Per-file random value | Not added: the genesis binds the magic, version, schema hash, function and keyedness. Two files with the same records have the same heads. |
| 9. Refusals | As proposed: defragment, `replace_block`, the rewrite helpers, in-place replacement (also of uncovered blocks), `mark_record_dead`, keyed merge and compaction, stream handles, and header tails. |
| 11. Non-durable commits | An append-log writer links before every commit marker, so `chain_head` after a `commit()` names a head as durable as that commit. A region file stores its head only at `sync`. |
| 12. Release | Built in 0.14, after #85, including region files. |

### Construction

```text
genesis = H(0x02 | "varlit-chain-v1" | magic_len u64 | magic | version u16
            | schema_hash u64 | function u8 | keyed u8)
leaf    = H(0x00 | block_id u32 | block_version u16 | flags u16 | sequence u64
            | payload_len u64 | uncompressed_len_hint u32 | stored payload)
running = H(0x01 | running | leaf)
```

`H` is the declared function (keyed under its key for HMAC). The stored head
is the running value itself. Known-answer vectors for the three steps are in
`chain/tests.rs`, computed independently.

### Where the head lives

- **Append log.** A link record, internal id `0xFFFF_FFF2`, version 1, an
  88-byte payload `"VHCL" | version u16 | function u8 | flags u8 (bit 0
  keyed) | link_index u64 | previous_link u64 (MAX = none) | covered_start
  u64 | covered_end u64 | records u64 | head[32] | reserved u64`, appended
  just before each commit marker that follows new covered records. The
  writer folds lazily: at the commit point it reads back what it appended,
  so nothing on the append path hashes.
- **Log region.** No link records. The tail entry of the region carries the
  head in its 32 reserved bytes (area flag `LOG_FLAG_CHAINED`, decision 4 of
  [log-as-matrix](log-as-matrix.md)), staged with the publication at `sync`,
  so the published end and the head covering it never disagree.

### API

`FormatSpec::with_hash_chain(HashChain)`, `BlockIdentity::without_hash_chain`
and `VarlitBlock::HASH_CHAIN`; in `varlit_format!`, `hash_chain: sha256 |
hmac_sha256 | custom(N)` and the block setting `hash_chain = off`.
`VarlitFile::set_chain_hash`, `chain_head`, `verify_chain` and
`verify_chain_with`. `ChainHead` encodes to 48 bytes for keeping outside the
file. Errors: `HashChainFeatureDisabled`, `ChainHashRequired`, and
`ChainMismatch { kind, .. }` with `Head`, `Expected`, `Truncated`,
`Unlinked`, `Structure` or `Function`.

### Checked so far

- Unit: link and head round trips, link checks, genesis binding, SHA-256
  and HMAC RFC 4231 vectors, pinned construction vectors.
- Integration (`crates/varlit/tests/hash_chain.rs`): an application hash
  over commits and reopen, verification from a held head, a changed payload
  byte, a foreign head, an older copy of the file (truncation), a missing
  hasher, a wrong function, the refusals, declaration validation and the
  schema hash, SHA-256 without a lent hasher, a wrong HMAC key and a rewrite
  under another key, a region file over syncs and reopen, and a build
  without the feature.
- `hash_chain_allocations.rs`: settled commits, syncs and verification
  allocate nothing.

### Not done yet

- Kani harnesses for the link codec and the fold transition, and the
  contract re-recordings they need.
- The `hash_chain_damage` fuzz target and chained formats in the existing
  targets.
- Crash tests at every write of a chained publication.
- `diagnose_file` and `self_test` steps; verification while following.
- A per-file random value in the genesis (question 8).

# Opening a native file without a full scan

Status: design for 0.13.0. Implementation lands in the PR that adds this page.

## Goal

The default `open` of a native file (`VarlitFile::open`, `open_readonly`,
`VarlitWriter::open`, `VarlitReader::open`) reads a bounded amount of the file,
whatever its size: the newest anchor and the records after it, at most one
anchor spacing (4 MiB by default). No caller has to choose a special open for
that. A full walk of the log happens only when the caller asks for one
(`open_recover*`, `open_readonly_scan`, `verify_all`) or when the file carries
nothing to start from (it is shorter than one anchor spacing).

Holding memory proportional to the file is the other half of the same
problem: an open that resumes at an anchor keeps a count and the anchor
summary, not a list of every record.

## How an open finds its state today

`load_generation_index_to` (`file/scan.rs`) tries, in order:

1. **Anchored open** (`anchored_open`). The newest of the last four anchors
   that carries an *open summary* (resident record count, sequence
   high-water mark, each block's newest record, the segment position) seeds
   the state; only the records from that anchor to the end are framed.
2. **Segment chain**, where the format writes index segments.
3. **Full scan** of every record from the header.

## When the default open still walks the whole file

Each case below was traced in the code at `8c59f57`.

| # | Case | Why the anchored open gives up | Fix in this change |
| --- | --- | --- | --- |
| 1 | The file is shorter than one anchor spacing | There is no anchor yet | None needed: the walk is bounded by the spacing |
| 2 | A writer opened lazily (`open_lazy*`, from the open digest or the header tails) wrote the newest anchors | That handle does not know the whole file's resident record count (`whole_file_count()` is `None`), so `WriterSummary::write_summary` writes no summary | The writer learns the count at open, from the newest usable anchor (below) |
| 2b | An in-place `replace_*` withdrew every later anchor's summary | The replaced record takes a new sequence, and the summaries were cleared rather than updated | Raise those summaries' sequence high-water mark instead; nothing else they describe changes |
| 3 | A marker format whose newest summarized anchor lies after the last commit marker | `anchored_open` requires a commit marker after the anchor and gives up when there is none | Step back to older summarized anchors until one precedes a commit, not just the last four |
| 4 | None of the last four anchors has a summary (damage, or case 2 for a long time) | The search stops after four | Search every anchor from the newest back, stopping at the first usable one |
| 5 | More block types than an anchor's summary holds (333 with the default 4 KiB anchor, 13 with the small 256-byte one) | `encode_summary` refuses tails that do not fit | Unchanged; documented as a limit of the small anchor |
| 6 | A recovery open | By design: recovery looks at every record | Unchanged |

Two notes from tracing:

- A rewrite (`replace_*`, `defragment`) already writes summaries
  (`RewriteSummary`), so it is not a case.
- An append encodes its summary into a stack buffer. A rewrite, though,
  allocated a `Vec` the size of the anchor each time it crossed one
  (`PrimaryFile::begin_record_summarized`). This change reuses one buffer for
  the whole rewrite.

## Design

### Search back through anchors (cases 3 and 4)

`anchored_open` walks anchors from the newest back to the first and takes the
first one that:

- carries a valid summary,
- starts at or after the append log and before the captured end, and
- for a marker format, is followed by a commit marker before the end.

The walk from a candidate anchor frames the records from it to the end, so
stepping back one anchor costs one more spacing. The cost is bounded by how
far back the last usable anchor lies, which is what a full scan from there
would cost anyway: the uncommitted tail must be framed to be rejected. A file
in which no anchor qualifies falls back to the full scan, as today.

To avoid framing the same range once per candidate, the search reads only the
anchors' summaries first (one 4 KiB read each) and frames once, from the
newest qualifying anchor. For the marker condition it frames forward from the
candidate and, if no marker follows, retries from the previous candidate; the
second walk reuses nothing but stays bounded by the distance to it.

### A lazy writer learns the count at open (case 2)

A writer opened from the open digest or the header tails knows each block's
tail and the sequence high-water mark but not the resident record count. At
open it now runs the anchored open's walk once (`anchored_record_count`): the
newest usable anchor's `records_before` plus the resident records framed
after it, up to the digest's end. That is the same bounded work a default
open does. The append path is unchanged.

If no anchor qualifies, the count stays unknown and its anchors carry no
summary, as before. The next writer that opens with a full count heals the
chain.

### An in-place replacement keeps later summaries (case 2b)

`replace_*` rewrites a record where it is and gives it a new, highest
sequence. Every later summary's sequence high-water mark is raised to it
before the record is written; a crash between the two leaves a mark above
every sequence in the file, which only skips sequences.

### Memory after an open

An open that resumes at an anchor keeps the resident count, not a list of
every record, so its memory does not grow with the file. The full-scan
fallback still keeps its list. With the changes above it is reached only for
a file shorter than one spacing, or one with no usable anchor, so that list
is bounded in practice. Dropping it as well would change what many reads do
on small files for little gain, so this change leaves it.

### One summary buffer per rewrite

A rewrite takes the anchor-sized summary buffer once and reuses it for every
anchor it crosses.

## Compatibility

No format change: anchors and summaries keep their layout, and files written
before this change open the same way, just faster once a summarized anchor
exists.

A writer opened with `open_lazy*` on a file with anchors now reads its
newest usable anchor and the records after it at open (about one spacing).
Before, it read only the digest.

## Tests

- A file written by a lazy writer across several anchors opens without a full
  scan (scanner and frame counters as in
  `clean_reader_open_and_steady_appends_construct_no_scanner`).
- A marker format with an uncommitted tail longer than four spacings opens
  from the anchor before the tail, and still rejects the tail.
- Damaged summaries on the newest anchors fall back to an older one.
- An in-place replacement leaves the next open framing about one spacing.

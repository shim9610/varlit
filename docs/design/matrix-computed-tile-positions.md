# Matrix tiles at computed positions

Status: implemented in 0.13.0 (matrix layout version 3). Since 0.14 a matrix
file with a log region carries layout version 4: the same layout, with
the region's area in the extra area.

## Problem

Layout version 2 appends a tile the first time one of its cells is written,
wherever the append log ends at that moment, and finds it again through a
radix directory keyed by the tile's Morton code. Directory pages are appended
on demand between the tiles. So:

- every cell lookup that misses the tile cache walks the directory (root plus
  one entry per level) before it reads the bitmap and the slot;
- a writer's `&self` reads do not cache what they find, so a read followed by
  a write of the same cell walks twice;
- tiles of a matrix written in order are not contiguous, because directory
  pages land between them.

None of this is needed. A matrix's blocks, their cell sizes and tile shapes
are declared, and its extents are fixed when the file is created (except a
growing dimension 0). Where each tile goes can be decided then, and a tile's
position computed from its coordinates.

## Layout version 3

### Regions

When a matrix is created, each matrix block gets a **region**: its tiles laid
out back to back in row-major tile order (tile row, then tile column), in as
many consecutive internal records as the format's record payload limit needs
(and at most 1 GiB each). The records are appended as holes: only their
headers, footers and the last anchor inside each are written, so a tile that
is never written takes no disk space on a file system with sparse files.

- `per_record`: tiles per region record, `min(limit, 1 GiB) / tile_bytes`
  (at least 1; a tile larger than the limit is refused at create, as before).
- `stride`: bytes from one region record's payload to the next: a full
  record, its tiles and its header and footer, even when there is only one
  record, because every chunk of a growing matrix uses it. The records are
  appended one after another with nothing between them, which creation and
  every chunk append check.
- Tile `i` of the region is at
  `base + (i / per_record) * stride + (i % per_record) * tile_bytes`.

A tile's position is a computation: no directory, no tile cache, no read.

### Growing dimension 0

A format that declares a growing dimension cannot size its region at create.
Its region is a list of **chunks**, each laid out like a region:

- chunk 0 holds the tile rows of the extent at create (`T0`, at least one);
- chunk `k >= 1` holds tile rows `[T0 * 2^(k-1), T0 * 2^k)`.

The metadata record holds 64 chunk offsets per block (enough for any `u64`
row). A chunk is appended the first time a write reaches one of its rows,
and its offset is staged through the ring, so it becomes part of the file at
the same publication as the cells written into it. A lookup in chunk `k >= 1`
reads that one 8-byte offset; chunk 0's offset is known at open.

### Tiles

A tile is a 56-byte header, the commit bitmap and its CRC32, then the slots.
The header is the version 2 header (magic, layout version, block id, tile
coordinates, their CRC32) followed by who first wrote the tile: the
generation (bytes 40..48) and the writer session (bytes 48..56), a random
number each writer draws when it opens. A tile never written is all zero (a
hole).

The header and the bitmap unit are always written together, as one range:
every range staged at one place in the file is the same range (a slot, a
tile's header and bitmap, a 256-byte page, a chunk offset), so ranges in the
ring never partly overlap. A read inside one such range is served by the
newest copy covering it, whether in the ring or in an index, with one read.

### Writing a tile no publication has written

A tile no published generation has written has no earlier version to keep.
A write puts its header, bitmap and slots straight into place, not through
the ring, naming the open generation and the session in the header. A reader
treats a tile whose generation is newer than its snapshot as not there, so
the tile appears with the publication that wrote it, as a version 2 tile
appeared with the directory entry pointing at it. Every later change to it
goes through the ring.

A writer reads a tile's header with its bitmap (one read either way) and
tells three cases apart:

| Header | The tile is | A write |
| --- | --- | --- |
| no magic, or a crashed session's (below) | new | writes it in place, header first |
| open generation, this session | written in place this generation | goes on in place |
| an older generation, admitted | published | goes through the ring |

### A crash before the publication

A crash before the commit leaves tiles written in place with a generation the
next writer opens again. The metadata record keeps a **fresh-tile area**:

- `started`: the generation and session that last began writing tiles in
  place. A writer records it and syncs before its first such write in a
  generation (once per generation, and only for generations that write new
  tiles, such as a load).
- up to 16 entries `(generation, session)`: the only session whose tiles of
  that generation are there.

A writer that opens and finds `started` newer than the last publication adds
an entry naming itself for that generation, and syncs. Tiles of that
generation by any other session are then not there, for readers and writers
alike; a write into one clears the whole tile first, slots included, so no
cell of it comes back, not even through a rebuild from the slots' checksums.
When the list is full, the writer clears every such tile and starts the list
over. Readers read the area at open and after every follow that moves them.

### Each block has its own extents

A block's region is sized by the block's own two dimensions, not by one
shape shared by every block of the format: a format can hold a large matrix
next to small ones (an index, a table of offsets) without the small ones
taking the large one's extent. Each block names its two dimensions among the
format's `dims` (`dims = [rows, cols]`); the extents given at create are
stored in the block's region entry. A tile as wide as its block holds
consecutive rows back to back, so runs across rows of such a block are
written and read a tile stretch at a time.

### Metadata

Version 3 replaces each block's 16-byte directory root, and adds the
fresh-tile area:

| Bytes | Field |
| --- | --- |
| 0..80 | fixed part, as in version 2 |
| 80..368 | fresh-tile area: `started` (16), entry count (4), 4 zero bytes, 16 entries of 16 bytes, CRC32 of the area's first 280 bytes, 4 zero bytes |
| 368.. | per block: `per_record`, `stride`, the block's extents (rows, columns), then the chunk offsets (1 for a fixed extent, 64 for a growing one; `0` for a chunk not allocated) |

## What goes away

The directory (pages, roots, Morton keys, height checks), the tile cache (a
per-handle table sized at open), and placing tiles in overflow regions' free
space. Overflow regions still carry spilled publications.

## Costs

- Creating a matrix appends `ceil(tiles / per_record)` record headers and
  footers per block, and one anchor in each. A block declared over the whole
  keyspace takes its whole region as a hole, written or not: its apparent
  size, not its disk use.
- A file system without sparse files (FAT) allocates the whole region at
  create; on Windows the file is marked sparse before the first region is
  appended, so NTFS keeps the holes. A copy that does not keep holes
  allocates them too.
- Walks over a block's tiles (category clear, commit rebuild, progress,
  metadata verification) read every tile header of the region, or of its
  allocated chunks, to find present ones; a matrix written sparsely pays for
  its extent there. Cell reads and writes do not.
- A generation that writes new tiles pays one more barrier, before its first
  one.

## Compatibility

Layout version 2 files are refused with `InvalidMatrixLayout` (the version is
checked at open). Only 0.13 pre-releases wrote version 2, so no converter
from it is provided; the 0.12 converter writes version 3.

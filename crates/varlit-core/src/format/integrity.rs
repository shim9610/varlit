/// Which checksum a format stores with each log record: `None`, a CRC32 over the
/// stored payload (`Crc32`), or a CRC32 that also covers the record header
/// (`Crc32WithHeader`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum IntegrityPolicy {
    None,
    Crc32,
    Crc32WithHeader,
}

/// Whether a record can be marked dead after it was written.
///
/// Every other way a varlit record stops being the answer is either keyed — a
/// tombstone names a block id and a *key*, never an offset — or destructive,
/// where a `replace_*` publishes a whole new generation in which the record
/// simply is not there. A block with no key had no way to say "this record is
/// dead" at all, and that is what a defragmenting rewrite needs to be told.
///
/// # `FooterFlags`: the last word of the record footer, outside the checksum
///
/// The footer already ends with two fields that are written as zero and
/// validated as zero — a `crc32` placeholder that never held a checksum, and a
/// `reserved` word. This policy turns the trailing `reserved` word into a
/// mutable flag word, and takes it **out of the record checksum**, which is
/// what makes it writable after the fact:
///
/// - the record's own checksum stays valid when a flag is set, so nothing has
///   to re-read the payload to recompute a CRC;
/// - `IntegrityPolicy::Crc32WithHeader` is unaffected, because the mutable word
///   is in the footer and that policy covers the *header*;
/// - a reader holding a resident index does not disagree with the disk, because
///   the seven fields that establish a record's identity are all header fields.
///
/// The cost is that the word is unauthenticated: a flipped bit there is not
/// detected by anything. That is the honest trade for a field that must be
/// writable without rewriting the record, and it is why the flags are advisory
/// — a set flag says "the writer marked this dead", never "these bytes are
/// corrupt".
///
/// # What it costs to turn on
///
/// **No bytes.** The word is already in every footer this format writes; only
/// its meaning and its checksum coverage change. But turning it on changes the
/// schema hash, because excluding four bytes from the checksum changes the
/// checksum of every record — an existing file does not open under it.
///
/// Requires a record footer, for the obvious reason that there is nowhere to
/// put the word without one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum LivenessPolicy {
    /// The trailing footer word stays reserved, is written as zero, and is
    /// refused if it is not zero. Byte-identical to every file written before
    /// this policy existed.
    None,
    /// The trailing footer word carries mutable record flags and is excluded
    /// from the record checksum.
    FooterFlags,
}

/// What, if anything, checksums the editable header region.
///
/// The region is the one part of a varlit file that is *meant* to change without
/// the file becoming a new generation, which puts it outside every guarantee the
/// append log gets for free: a record is checksummed once and never rewritten,
/// so a torn write lands past the committed end and open truncates it. A header
/// write has no such luxury --- it overwrites the only copy, in place, at a
/// fixed offset. This is the knob that decides what that costs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum HeaderSlotIntegrity {
    /// No checksum, no verification, editable for the life of the file.
    ///
    /// The region is excluded from every checksum the format computes, which is
    /// the point: a write is one `write_all` and nothing else in the file has to
    /// be recomputed. What you give up is detection --- a torn or rotted region
    /// reads back as whatever the bytes say, and the entry framing is the only
    /// thing that would notice.
    None,
    /// A checksum rewritten on every write and verified on every read.
    ///
    /// Costs one checksum over the region per write and per read; catches a
    /// torn write, which on a fixed-offset in-place rewrite is the failure that
    /// actually happens. The region stays editable for the life of the file.
    Rolling,
    /// A checksum written once, by an explicit seal, after which the region is
    /// frozen.
    ///
    /// Until the seal the region is editable and unverified; the seal computes
    /// the checksum and sets a flag, and from then on every write is refused and
    /// every read verifies. For the shape where a header is assembled during
    /// commissioning and must not move afterwards --- the seal is the moment the
    /// file stops being configurable, and it is recorded in the file rather than
    /// remembered by a caller.
    Sealed,
}

/// A fixed-size region of the file header that user blocks can be written into
/// after the file exists.
///
/// # Why the size is fixed and cannot be otherwise
///
/// Everything in a varlit file after the header is addressed by an absolute
/// offset --- `append_log_start`, every record offset, every chain link, the
/// matrix region. The header's *length* is therefore part of the file's
/// geometry, and a region that could grow would move every one of those. So the
/// capacity is declared once, reserved at create, and never changes; a write
/// that would not fit is refused rather than served by growing.
///
/// That is also why enabling this changes the schema hash: it moves
/// `append_log_start`, so a build that did not know about the region would
/// compute a different one and misread the file. Declaring it means existing
/// files of the old spec do not open, and there is no way to add the region to a
/// file in place --- write a new one.
///
/// # What it holds
///
/// Ordinary declared blocks, named by id in [`Self::blocks`], each stored at
/// most once. Writing the same block again replaces it. They are *header* blocks
/// rather than append-log records: they have no sequence, they are not part of
/// any chain, no commit marker covers them, and `blocks::<T>()` does not return
/// them.
///
/// # Cost
///
/// `capacity` bytes in every file of the format, whether written or not, plus 16
/// bytes of region header and 8 of block framing. One `write_all` per write, of
/// the whole region, at a fixed offset --- no record is appended and the file
/// does not grow. Reads are served from the header bytes open already holds, so
/// they cost no I/O at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct HeaderSlots {
    /// Bytes reserved for entries. Zero means the format declares no region and
    /// is byte-identical to one written before this existed.
    pub capacity: u32,
    /// What checksums the region. See [`HeaderSlotIntegrity`].
    pub integrity: HeaderSlotIntegrity,
    /// The block ids allowed in the region. A write of any other block is
    /// refused, so the declaration is what the file's header can ever contain.
    pub blocks: &'static [u32],
}

impl HeaderSlots {
    /// No region. The default, and byte-identical to a format written before
    /// this option existed.
    pub const NONE: Self = Self {
        capacity: 0,
        integrity: HeaderSlotIntegrity::None,
        blocks: &[],
    };

    /// Whether the format reserves a region at all.
    pub const fn is_declared(&self) -> bool {
        self.capacity > 0
    }

    /// Reserves `capacity` bytes for the given block ids.
    pub const fn new(
        capacity: u32,
        integrity: HeaderSlotIntegrity,
        blocks: &'static [u32],
    ) -> Self {
        Self {
            capacity,
            integrity,
            blocks,
        }
    }

    /// Whether `block_id` may be written into the region.
    pub fn permits(&self, block_id: u32) -> bool {
        let mut index = 0;
        while index < self.blocks.len() {
            if self.blocks[index] == block_id {
                return true;
            }
            index += 1;
        }
        false
    }
}

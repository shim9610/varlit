// The `IndexPolicy` constructors and setters. Included by `format.rs`, whose
// module it shares.
#[allow(non_upper_case_globals)]
impl IndexPolicy {
    /// Scan on open only: no checkpoint and no offset chains.
    pub const ScanOnOpen: Self = Self {
        scan_on_open: true,
        checkpoint_on_flush: false,
        block_offset_chain: false,
        keyed_offset_chain: false,
        segment_on_flush: false,
        open_digest_on_flush: false,
        header_tails: false,
    };

    /// Scan on open, with an index checkpoint appended on flush.
    pub const CheckpointOnFlush: Self = Self {
        scan_on_open: true,
        checkpoint_on_flush: true,
        block_offset_chain: false,
        keyed_offset_chain: false,
        segment_on_flush: false,
        open_digest_on_flush: false,
        header_tails: false,
    };

    /// Scan on open, with the block offset chain; see [`Self::block_offset_chain()`].
    pub const BlockOffsetChain: Self = Self {
        scan_on_open: true,
        checkpoint_on_flush: false,
        block_offset_chain: true,
        keyed_offset_chain: false,
        segment_on_flush: false,
        open_digest_on_flush: false,
        header_tails: false,
    };

    /// Scan on open, with the block and keyed offset chains; see
    /// [`Self::keyed_offset_chain()`].
    pub const KeyedOffsetChain: Self = Self {
        scan_on_open: true,
        checkpoint_on_flush: false,
        block_offset_chain: true,
        keyed_offset_chain: true,
        segment_on_flush: false,
        open_digest_on_flush: false,
        header_tails: false,
    };

    /// Segment-chained open, built on the block offset chain it needs.
    pub const SegmentOnFlush: Self = Self {
        scan_on_open: true,
        checkpoint_on_flush: false,
        block_offset_chain: true,
        keyed_offset_chain: false,
        segment_on_flush: true,
        open_digest_on_flush: false,
        header_tails: false,
    };

    /// Builds a policy from the four basic flags exactly as given, with segments, open digests
    /// and header tails off. Unlike the `with_*` setters, it turns on no flag that another
    /// needs.
    pub const fn new(
        scan_on_open: bool,
        checkpoint_on_flush: bool,
        block_offset_chain: bool,
        keyed_offset_chain: bool,
    ) -> Self {
        Self {
            scan_on_open,
            checkpoint_on_flush,
            block_offset_chain,
            keyed_offset_chain,
            segment_on_flush: false,
            open_digest_on_flush: false,
            header_tails: false,
        }
    }

    /// Sets [`Self::scan_on_open()`].
    pub const fn with_scan_on_open(mut self, enabled: bool) -> Self {
        self.scan_on_open = enabled;
        self
    }

    /// Sets [`Self::checkpoint_on_flush()`]. Enabling it also enables scan on open.
    pub const fn with_checkpoint_on_flush(mut self, enabled: bool) -> Self {
        self.checkpoint_on_flush = enabled;
        if enabled {
            self.scan_on_open = true;
        }
        self
    }

    /// Sets [`Self::block_offset_chain()`]. Enabling it also enables scan on open.
    pub const fn with_block_offset_chain(mut self, enabled: bool) -> Self {
        self.block_offset_chain = enabled;
        if enabled {
            self.scan_on_open = true;
        }
        self
    }

    /// Sets [`Self::keyed_offset_chain()`]. Enabling it also enables scan on open and the block
    /// offset chain.
    pub const fn with_keyed_offset_chain(mut self, enabled: bool) -> Self {
        self.keyed_offset_chain = enabled;
        if enabled {
            self.scan_on_open = true;
            self.block_offset_chain = true;
        }
        self
    }

    /// Enables the internal segment chain.
    ///
    /// The chain *is* `prev_same_block_offset` in the record footer, so this
    /// turns the block offset chain on with it; there is no segment chain
    /// without a footer to carry it.
    pub const fn with_segment_on_flush(mut self, enabled: bool) -> Self {
        self.segment_on_flush = enabled;
        if enabled {
            self.scan_on_open = true;
            self.block_offset_chain = true;
        }
        self
    }

    /// Enables the open digest.
    ///
    /// Turns the block offset chain on with it, for the same reason
    /// `segment_on_flush` does and for one more: the digest hands out each
    /// block's tail offset, and the only thing to do with a tail offset is walk
    /// back through `prev_same_block_offset`. Handing out an entry point to a
    /// chain that is not there would be handing out a dead end.
    pub const fn with_open_digest_on_flush(mut self, enabled: bool) -> Self {
        self.open_digest_on_flush = enabled;
        if enabled {
            self.scan_on_open = true;
            self.block_offset_chain = true;
        }
        self
    }

    /// Enables the header tail region.
    ///
    /// Turns the block offset chain on with it, for the reason
    /// [`Self::with_open_digest_on_flush`] does: the region hands out each
    /// block's tail offset, and the only thing to do with one is walk back
    /// through `prev_same_block_offset`.
    pub const fn with_header_tails(mut self, enabled: bool) -> Self {
        self.header_tails = enabled;
        if enabled {
            self.scan_on_open = true;
            self.block_offset_chain = true;
        }
        self
    }

    /// Whether an open may scan records to build its index.
    pub const fn scan_on_open(self) -> bool {
        self.scan_on_open
    }

    /// Whether a flush appends an index checkpoint.
    pub const fn checkpoint_on_flush(self) -> bool {
        self.checkpoint_on_flush
    }

    /// Whether each record's footer links to the previous record of its block.
    pub const fn block_offset_chain(self) -> bool {
        self.block_offset_chain
    }

    /// Whether each keyed record's footer links to the previous record of its key.
    pub const fn keyed_offset_chain(self) -> bool {
        self.keyed_offset_chain
    }

    /// Whether a commit point appends an internal *segment* record.
    ///
    /// A segment is varlit's own lookup unit, not a unit the declaration names:
    /// one segment covers exactly the records a single commit point added, and
    /// its record's footer chains back to the previous segment through
    /// `prev_same_block_offset`. Open follows that chain backwards from the
    /// last record footer and never reads a data record.
    ///
    /// Deliberately absent from the layout DSL. Blocks are what a user
    /// declares; segment granularity is varlit's decision, so there is nothing
    /// here for a declaration to choose.
    ///
    /// **A recovery open does not take the chain**, and the cost difference is
    /// the whole file: `open_recover_writer` frames every record where
    /// `open_readonly` and `open_writer` frame one per commit point. Measured
    /// on a 20-per-flush file, 200 records then 800: 10 and 40 framed for the
    /// chained opens, 220 and 880 for the recovering one. That is deliberate --
    /// a recovery open exists to look at every record, and the chain names only
    /// the records a commit point closed, so walking it would skip exactly what
    /// recovery is there to find. See `segment_chain_open_is_allowed`, which
    /// also excludes `IntegrityVerification::AtOpen` for the same reason.
    ///
    /// **Combines with [`Self::open_digest_on_flush()`]**, and the two are not
    /// alternatives: the chain builds an index and the digest avoids building
    /// one, so they serve different open entry points rather than competing to
    /// answer the same question. What they do interact over is the end of the
    /// file -- a digest is appended after the segment closing the same commit
    /// point, so the newest segment no longer ends at `file_len`, which the
    /// walk checks. `trailing_open_digest` finds the digest and ends the chain
    /// at it; without that the digest would silently switch the chain off, and
    /// silently is the word, because the result is a slower open rather than a
    /// failed one. Contrast [`Self::header_tails()`], which *is* refused
    /// alongside the digest: two summary tables answering one question need a
    /// precedence rule, and no safe one exists.
    pub const fn segment_on_flush(self) -> bool {
        self.segment_on_flush
    }

    /// Whether a commit point appends an internal *open digest* record.
    ///
    /// The three facts an open needs that are not in any one record: where the
    /// committed file ends, what the next append's sequence is, and where each
    /// block's newest record sits. Today they are the by-product of walking
    /// every record, which is the only reason an open that keeps no index still
    /// reads the whole file.
    ///
    /// A digest is those three facts written down. It is **constant size in the
    /// record count** — a header plus twelve bytes per distinct block id —
    /// where a segment writes an entry per record it covers. That is the whole
    /// difference between the two, and it is why this one can be on for a file
    /// that gets a billion records.
    ///
    /// It does not build an index and is not a substitute for one:
    /// [`VarlitFile::open_readonly_lazy`] is the open it serves, and the caller
    /// builds whatever index it needs with `record_map`. An open that wants the
    /// index still scans or walks the segment chain.
    ///
    /// **Combines with [`Self::segment_on_flush()`]** for exactly that reason:
    /// the two serve different open entry points, so there is no choice to make
    /// between them and no precedence rule to define. `open_readonly_lazy`
    /// reads this digest, `open_readonly` walks the chain, and
    /// [`crate::LazyOpenSource`] reports which route a lazy open actually took.
    ///
    /// The one interaction is positional, and it is handled rather than
    /// forbidden. A digest is appended *after* the segment closing the same
    /// commit point, so with both on the newest segment no longer ends at
    /// `file_len` -- which is precisely what the chain walk verifies.
    /// `trailing_open_digest` frames the digest and ends the chain there, so
    /// the walk still succeeds and the digest still appears in the index it
    /// produces. Without it, declaring the digest would turn the chain off
    /// without any error, which surfaces as an open that got slower rather than
    /// one that failed.
    ///
    /// Refused alongside [`Self::header_tails()`], which is the case that really
    /// is a conflict: both are summary tables answering one question, and their
    /// safety properties differ, so "whichever is newer" would sometimes prefer
    /// the weaker one.
    pub const fn open_digest_on_flush(self) -> bool {
        self.open_digest_on_flush
    }

    /// Whether the file header carries a fixed region holding each block's
    /// newest record offset.
    ///
    /// The same three facts as [`Self::open_digest_on_flush()`], written to a
    /// place that cannot move instead of appended as a record. That is the
    /// whole difference, and it is the difference between a resume that works
    /// and one that works most of the time: a digest record is only usable
    /// while it is the file's *last* record, so anything appended after it —
    /// a partial write, a record from a run that then crashed — hides it and
    /// the open falls back to reading every record. The moment a resume is
    /// needed is the moment that is most likely.
    ///
    /// The region is written at create and rewritten at the end of every commit
    /// point, after the commit marker and inside the durability request that
    /// already follows it — so it costs **no extra `fsync`**, and its length
    /// never changes, so it moves no record.
    ///
    /// **A slot has to earn belief, and it does so in two bounded steps.** It
    /// records the offset of the commit marker it was written for. An open
    /// frames that record and requires it to be a commit marker, then walks
    /// forward — at most a segment and an open digest may follow one — and
    /// requires the walk to land exactly on the end of the file. The second
    /// step is the one that matters: a stale table names an older marker that
    /// is still in the file and still checksums, and adopting it would seed the
    /// next append with a `prev_same_block_offset` that skips every record in
    /// between. "Reaches the end of the file" is exactly "nothing was committed
    /// after this". Every tail is then re-framed and its block id checked.
    ///
    /// **It serves a fresh open, not an open handle.** The header is read once,
    /// at open, so a handle held across many commits keeps the table it opened
    /// with. That is what the option is for — a resume — and it is not a live
    /// view.
    ///
    /// **The handle it opens keeps no resident directory.** That is the point —
    /// the memory a resume costs must not grow with the file — but it is a
    /// smaller handle than a scanning open's: `blocks::<T>()` and
    /// `mmap_payloads` refuse with `NoResidentDirectory`, and `record_map` is
    /// the way to walk records. Keyed lookups work: `key_tail_offsets` rebuilds
    /// from the chains, at a cost bounded by the keyed records rather than by
    /// the file.
    ///
    /// **What the two slots buy, precisely.** They alternate, and only one can
    /// pass the walk — the other names an older marker by construction. The
    /// exception is a commit point that appended nothing: both slots then name
    /// the same marker and both are true of the file, so a torn write to one is
    /// answered by the other, with `generation` breaking the tie. Outside that
    /// case a torn slot means the scan.
    ///
    /// **With [`Self::segment_on_flush()`]** the commit point appends a segment
    /// after its marker, and the walk steps through it. That is the only
    /// combination where the walk covers more than the marker itself.
    ///
    /// Refused together with [`Self::open_digest_on_flush()`]: they are two
    /// answers to the same question with different safety properties, and no
    /// precedence rule between them is safe in both directions. Also refused
    /// for a format declaring matrix blocks (the matrix region sits at a fixed
    /// offset behind the header, which these bytes would move), without a
    /// crc32 integrity policy (only a per-slot checksum separates a torn
    /// in-place rewrite from a good one), and without a `transaction_marker`
    /// commit policy (with no marker there is nothing for a slot to name, and
    /// the region would stay cold for the life of the file).
    ///
    /// **Changes the bytes on disk.** The region lives in the header, so
    /// `append_log_start` and every record offset move, and the schema hash
    /// changes with it — a file written without this option does not open with
    /// it, and there is no way to add the region to an existing file in place.
    ///
    /// Requires [`Self::block_offset_chain()`], for the reason
    /// [`Self::open_digest_on_flush()`] does: a tail offset is an entry point to
    /// a chain, and without the chain it names a record with nothing behind it.
    pub const fn header_tails(self) -> bool {
        self.header_tails
    }

    /// Returns `true` when the policy needs a footer after each record: with the block offset
    /// chain, the keyed offset chain or segments on flush.
    pub const fn requires_record_footer(self) -> bool {
        self.block_offset_chain || self.keyed_offset_chain || self.segment_on_flush
    }
}

// Fault injection and I/O counters for tests.

// Included by `append.rs`, whose module it shares.

impl VarlitFile {
    /// OS-object identity bytes of this writer's native file.
    ///
    /// Diagnostic scaffolding captures this at creation time so cleanup can
    /// refuse to delete a file that another process has since swapped in at
    /// the same pathname.
    pub(crate) fn native_object_identity(&self) -> Result<Vec<u8>> {
        self.file.object_identity()
    }

    /// Arms `count` injected post-publication parent-directory sync failures.
    ///
    /// Fault-testing hook only: each armed failure makes the next
    /// `replace.parent_sync` boundary return an error after a publication has
    /// already succeeded, which is otherwise hard to reproduce on demand.
    #[cfg(feature = "__test-fault-injection")]
    #[doc(hidden)]
    pub fn inject_parent_sync_failures(count: u64) {
        INJECTED_PARENT_SYNC_FAILURES.store(count, std::sync::atomic::Ordering::Release);
    }

    /// Arms `count` injected indeterminate replacement failures.
    ///
    /// Fault-testing hook only: each armed failure makes the next atomic
    /// pathname publication fail with
    /// [`Error::ReplacePublicationIndeterminate`] before touching the target,
    /// which models an unreconciled Windows `ReplaceFileW` 1176/1177 outcome
    /// that cannot be produced on demand by a real filesystem.
    #[cfg(feature = "__test-fault-injection")]
    #[doc(hidden)]
    pub fn inject_replace_indeterminate_failures(count: u64) {
        INJECTED_REPLACE_INDETERMINATE_FAILURES.store(count, std::sync::atomic::Ordering::Release);
    }

    /// Arms `count` injected rename failures.
    ///
    /// Fault-testing hook only: each armed failure makes the next rename of
    /// a finished replacement onto its target fail with
    /// [`std::io::ErrorKind::OutOfMemory`] before the file system is asked,
    /// as the Windows rename through a handle does when the buffer for the
    /// target name cannot be reserved. Both names are unchanged.
    /// Thread-local.
    #[cfg(feature = "__test-fault-injection")]
    #[doc(hidden)]
    pub fn inject_rename_failures(count: u64) {
        INJECTED_RENAME_FAILURES.with(|armed| armed.set(count));
    }

    /// Arms `count` injected rewrite-temp preparation failures (STO4-P2).
    ///
    /// Fault-testing hook only: each armed failure makes the next internal
    /// merge/compact publication fail immediately after creating its rewrite
    /// temp and before the scope that used to be responsible for deleting it.
    /// The observable contract is that no `.rewrite.` artifact survives.
    /// Thread-local.
    #[cfg(feature = "__test-fault-injection")]
    #[doc(hidden)]
    pub fn inject_rewrite_temp_preparation_failures(count: u64) {
        INJECTED_REWRITE_TEMP_PREPARATION_FAILURES.with(|armed| armed.set(count));
    }

    /// Sets, or with `None` clears, this thread's publication-window hook.
    ///
    /// Fault-testing hook only: the function is called with a point name and a
    /// pathname where a publication moves from one use of that pathname to the
    /// next (`"rewrite_temp.created"`, `"replace.published"`), so a test can
    /// change the directory entry at that exact point. Thread-local.
    #[cfg(feature = "__test-fault-injection")]
    #[doc(hidden)]
    pub fn set_publication_window_hook(hook: Option<fn(&'static str, &Path)>) {
        PUBLICATION_WINDOW_HOOK.with(|armed| armed.set(hook));
    }

    /// Arms `count` injected generic keyed-tail reservation failures.
    ///
    /// Fault-testing hook only: each armed failure makes the next generic
    /// keyed push/delete fail its pre-append tail-cache reservation with
    /// [`Error::AllocationFailed`]. The observable contract under this fault is
    /// that the append did **not** happen, which is exactly what the previous
    /// append-then-reserve ordering could not guarantee. Thread-local.
    #[cfg(feature = "__test-fault-injection")]
    #[doc(hidden)]
    pub fn inject_keyed_tail_reservation_failures(count: u64) {
        INJECTED_KEYED_TAIL_RESERVATION_FAILURES.with(|armed| armed.set(count));
    }

    /// Arms `count` injected post-append keyed-tail reservation losses
    ///
    ///
    /// Fault-testing hook only: each armed loss makes the next generic keyed
    /// push/delete behave as if the slot reserved before the append were no
    /// longer usable afterwards. The mutation still succeeds; the cached tail
    /// map for that block id must be discarded rather than left holding the
    /// superseded predecessor, so the following mutation still links to the
    /// record that succeeded. Thread-local.
    #[cfg(feature = "__test-fault-injection")]
    #[doc(hidden)]
    pub fn inject_keyed_tail_commit_losses(count: u64) {
        INJECTED_KEYED_TAIL_COMMIT_LOSSES.with(|armed| armed.set(count));
    }

    /// Arms an injected I/O failure of the in-place write of keyed storage
    /// or a matrix (a page, a slot, the ring) that follows `after` successful
    /// ones; `None` disarms it.
    ///
    /// Fault-testing hook only: it makes a batch put fail part way, the way
    /// a full or failing disk would, so a test can check what the file holds
    /// once it is opened again. Thread-local.
    #[cfg(feature = "__test-fault-injection")]
    #[doc(hidden)]
    pub fn inject_in_place_write_failure(after: Option<u64>) {
        matrix_tiles_io::arm_tile_write_failure(after);
    }

    /// Arms `count` injected post-commit-marker durability failures.
    ///
    /// Fault-testing hook only: each armed failure makes the next
    /// [`Self::commit_durable`], or [`Self::sync`] that writes a linked
    /// commit marker, fail its `flush`/`sync_all` *after* the commit marker
    /// has been appended. The observable contract under this fault is
    /// that the caller receives [`Error::CommittedButDurabilityUnproven`]
    /// rather than a bare `Err`, because the marker bytes are in the file and
    /// re-running the transaction would append a second marker for work that
    /// is already recorded. Thread-local.
    #[cfg(feature = "__test-fault-injection")]
    #[doc(hidden)]
    pub fn inject_commit_durability_failures(count: u64) {
        INJECTED_COMMIT_DURABILITY_FAILURES.with(|armed| armed.set(count));
    }

    /// Returns the cumulative number of resident index entries this thread's
    /// block-offset-chain predecessor machinery has examined.
    ///
    /// Fault-testing hook only. The append path resolves predecessors from the
    /// maintained tail table and must never advance this counter, so a
    /// regression test can delta-measure an append window and assert zero for
    /// any record count; only wholesale index loads (open, recovery, rebind,
    /// rollback) pay one pass.
    #[cfg(feature = "__test-fault-injection")]
    #[doc(hidden)]
    pub fn block_tail_index_touches() -> u64 {
        BLOCK_TAIL_INDEX_TOUCHES.with(|touches| touches.get())
    }

    /// Returns the cumulative number of block-tail tuples this thread has
    /// displaced by inserting into the sorted tail vector.
    ///
    /// Fault-testing hook only. Wholesale tail construction must not advance
    /// this counter at all: it orders the distinct block ids once instead of
    /// inserting each first-seen id, so a reverse-ordered index no longer pays
    /// the `Theta(B^2)` movement the index-visit counter above cannot see.
    #[cfg(feature = "__test-fault-injection")]
    #[doc(hidden)]
    pub fn block_tail_entries_moved() -> u64 {
        BLOCK_TAIL_ENTRIES_MOVED.with(|moved| moved.get())
    }

    /// Returns the cumulative number of records this thread has framed - read a
    /// header, an extent and a footer for - while building an index.
    ///
    /// Fault-testing hook only. This is the unit `IndexPolicy::segment_on_flush`
    /// exists to reduce: a scan frames every record in the file, and a segment
    /// chain frames one record per commit point and no data record at all, so a
    /// regression test can delta-measure an open and tell the two apart by the
    /// count rather than by the wall clock.
    #[cfg(feature = "__test-fault-injection")]
    #[doc(hidden)]
    pub fn records_framed() -> u64 {
        RECORDS_FRAMED.with(|framed| framed.get())
    }

    /// Reads and clears the number of index-entry comparisons this thread has
    /// made resolving a rewritten record's chain predecessor.
    ///
    /// Fault-testing hook only. `replace_block` validates every rewritten
    /// record's predecessor against the prefix it has already written; a
    /// front-to-back scan of that growing prefix costs `Theta(N^2)` and the
    /// sorted lookup that replaced it costs `O(N log N)`, which a regression
    /// test tells apart by this count rather than by the clock.
    #[cfg(any(test, feature = "__test-fault-injection"))]
    #[doc(hidden)]
    pub fn take_replacement_predecessor_probes() -> u64 {
        REPLACEMENT_PREDECESSOR_PROBES.with(|probes| probes.replace(0))
    }

    /// Reads and clears the number of `fstat`s this thread has issued to bind
    /// a snapshot's length (`snapshot.rs`'s `checked_snapshot_bounds`).
    ///
    /// Fault-testing hook only. The append path rebinds through
    /// `SnapshotFile::with_written_len`, which proves `len <= physical_len`
    /// from the write that just returned, so an append window must leave this
    /// at zero for any record count. Open still pays one per snapshot bind,
    /// which is what tells a real fix apart from a neutered counter.
    #[cfg(any(test, feature = "__test-fault-injection"))]
    #[doc(hidden)]
    pub fn take_snapshot_bounds_fstats() -> u64 {
        crate::snapshot::take_snapshot_bounds_fstats()
    }

    /// Record bytes this thread has walked while scanning, read and cleared.
    ///
    /// Fault-testing hook only. An open that follows the on-disk segment chain
    /// walks the chain; an open that scans walks the file. This is the number
    /// that tells them apart.
    #[cfg(any(test, feature = "__test-fault-injection"))]
    #[doc(hidden)]
    pub fn take_open_scan_bytes() -> u64 {
        take_open_scan_bytes()
    }

    /// Reads and clears the number of `fstat`s this thread has issued through
    /// the writer's own record handle (`RecordFile::metadata`).
    ///
    /// Fault-testing hook only, and a sibling of the counter above rather than
    /// the same one: this is the `AppendSnapshot` end-of-file probe, which the
    /// writer now answers from the snapshot it maintains.
    #[cfg(any(test, feature = "__test-fault-injection"))]
    #[doc(hidden)]
    pub fn take_record_file_metadata_calls() -> u64 {
        record_file::take_record_file_metadata_calls()
    }

    /// Reads and clears this thread's count of `lseek`s `RecordFile` issued on
    /// its own handle.
    ///
    /// The sibling the metadata counter did not have. The append path's
    /// `AppendSnapshot` took its rollback cursor with a per-record
    /// `stream_position`, which is an `lseek`, which
    /// `an_append_window_issues_no_metadata_syscall` could not see because it
    /// counts `metadata` only.
    #[cfg(any(test, feature = "__test-fault-injection"))]
    #[doc(hidden)]
    pub fn take_record_file_seeks() -> u64 {
        record_file::take_record_file_seeks()
    }

    /// Reads and clears this thread's count of writes to the file header's
    /// tail region. Positional, so the seek counter above no longer sees
    /// them.
    #[cfg(any(test, feature = "__test-fault-injection"))]
    #[doc(hidden)]
    pub fn take_header_region_writes() -> u64 {
        record_file::take_header_region_writes()
    }

    /// Reads and clears this thread's count of resident-index entries rebuilt
    /// from their record headers.
    ///
    /// The resident index stores an offset and a commit bit per record, not the
    /// entry — every read of an entry is one positional read of that record's
    /// header (`fault_record_entry`). So this counts what walking the directory
    /// actually costs, which no byte counter does: `take_open_scan_bytes`
    /// measures the open scan, and a directory walk after open is invisible to
    /// it.
    #[cfg(any(test, feature = "__test-fault-injection"))]
    #[doc(hidden)]
    pub fn take_record_entry_faults() -> u64 {
        take_record_entry_faults()
    }
}

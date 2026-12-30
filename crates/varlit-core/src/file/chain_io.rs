//! A handle's hash chain over its log records (see `crate::chain` and
//! `docs/design/log-hash-chain.md`).
//!
//! A writer folds the records it appended into the chain at each commit
//! point, by reading them back: just before a commit marker in an
//! append-log file, where it then appends a link record, and just before a
//! publication in a file with a log region, where the head goes into the
//! region's tail entry. Nothing on the append path hashes.
//!
//! The handle's state is fixed: the hasher (SHA-256 inline, or one the
//! caller lent), the position in the chain and how far the writer has
//! folded. Records are read through a stack buffer or the walk's window.

use super::*;
use crate::chain::{
    self, CHAIN_DIGEST_LEN, CHAIN_LINK_PAYLOAD_LEN, CHAIN_LINK_VERSION, ChainHash, ChainHead,
    ChainMismatchKind, ChainReport, ChainState, LeafFields, LinkPayload,
};

/// The bytes a leaf reads at a time when the walk's window does not hold the
/// record.
const LEAF_BUFFER_LEN: usize = 16 * 1024;

/// The hasher a handle computes its chain with.
enum Hasher {
    #[cfg(feature = "hash-chain")]
    Sha256(crate::chain::Sha256Chain),
    Lent(Box<dyn ChainHash>),
}

impl Hasher {
    fn get(&mut self) -> &mut dyn ChainHash {
        match self {
            #[cfg(feature = "hash-chain")]
            Self::Sha256(hash) => hash,
            Self::Lent(hash) => hash.as_mut(),
        }
    }
}

/// How far a writer has folded its log into the chain.
#[derive(Clone, Copy, Debug)]
struct Progress {
    /// The chain as of `walked_to`; `None` until the writer's first commit
    /// point loads it.
    state: Option<ChainState>,
    /// Where the next fold starts: every record below has been folded (in
    /// each region, in a file whose blocks have log regions of their own).
    walked_to: PageCursor,
}

impl Default for Progress {
    fn default() -> Self {
        Self {
            state: None,
            walked_to: PageCursor::at(0),
        }
    }
}

/// A handle's chain: its hasher and, on a writer, its progress.
#[derive(Default)]
pub(super) struct ChainIo {
    hasher: Option<Hasher>,
    progress: Progress,
    /// Set while an open commits a crashed writer's marked tail, before the
    /// caller can lend a hasher: the records that close that commit point go
    /// in, and what they commit is left for the next link to cover.
    committing_marked_tail: bool,
}

impl core::fmt::Debug for ChainIo {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ChainIo")
            .field("hasher", &self.hasher.as_ref().map(|_| "set"))
            .field("progress", &self.progress)
            .finish()
    }
}

impl ChainIo {
    /// The chain of a handle of `spec`: SHA-256 ready when the format
    /// declares it, otherwise no hasher until the caller lends one. A
    /// declaration this build cannot compute is refused.
    pub(super) fn for_spec(spec: FormatSpec) -> Result<Self> {
        let Some(chain) = spec.hash_chain() else {
            return Ok(Self::default());
        };
        if chain.needs_feature() && !cfg!(feature = "hash-chain") {
            return Err(Error::HashChainFeatureDisabled);
        }
        #[cfg(feature = "hash-chain")]
        if chain.is_builtin() {
            return Ok(Self {
                hasher: Some(Hasher::Sha256(crate::chain::Sha256Chain::new())),
                progress: Progress::default(),
                committing_marked_tail: false,
            });
        }
        Ok(Self::default())
    }
}

/// What a walk checks besides folding: the head held outside the file, and
/// the head a log region's tail entry stores.
#[derive(Default)]
struct Checks {
    expect: Option<ChainHead>,
    reached_expect: bool,
    /// The region's published end and the head stored for it.
    region: Option<(u64, [u8; CHAIN_DIGEST_LEN])>,
    links: u64,
    newest: Option<ChainHead>,
    /// The first covered record no stored head covers yet.
    first_pending: Option<u64>,
}

impl Checks {
    /// Checks the chain at the record boundary `at`.
    fn boundary(&mut self, function: u8, state: &mut ChainState, at: u64) -> Result<()> {
        if let Some(expect) = self.expect
            && expect.position == at
        {
            if expect.function != function || expect.digest != state.running {
                return Err(mismatch(ChainMismatchKind::Expected, state.next_link, at));
            }
            self.reached_expect = true;
        }
        if let Some((end, head)) = self.region
            && end == at
        {
            if head != state.running {
                return Err(mismatch(ChainMismatchKind::Head, 0, at));
            }
            self.links += 1;
            self.newest = Some(ChainHead {
                function,
                position: at,
                digest: head,
            });
            state.pending = 0;
            self.first_pending = None;
        }
        Ok(())
    }
}

const fn mismatch(kind: ChainMismatchKind, link_index: u64, offset: u64) -> Error {
    Error::ChainMismatch {
        kind,
        link_index,
        offset,
    }
}

impl VarlitFile {
    /// Lends the hasher this handle computes the format's hash chain with:
    /// an `HmacSha256Chain` (feature `hash-chain`) under the key for
    /// [`crate::HashChain::HMAC_SHA256`], or the application's own
    /// [`ChainHash`] for [`crate::HashChain::custom`]. A writer of such a
    /// format refuses to append until it has one; a reader needs one to
    /// [`verify_chain`](Self::verify_chain). For
    /// [`crate::HashChain::SHA256`] the handle has its own and this replaces
    /// it.
    ///
    /// Refused with [`Error::ChainHashRequired`] when its function id is not
    /// the declared one, and with `InvalidFormatSpec` on a format without a
    /// chain.
    pub fn set_chain_hash(&mut self, hash: Box<dyn ChainHash>) -> Result<()> {
        let declared = self.declared_chain()?;
        if hash.function_id() != declared.function_id() {
            return Err(Error::ChainHashRequired {
                function: declared.function_id(),
            });
        }
        self.chain.get_mut().hasher = Some(Hasher::Lent(hash));
        Ok(())
    }

    /// The newest head the file stores, as this handle sees it: the head in
    /// a log region's published tail entry, or the newest link record of an
    /// append-log file. `None` before the first. Export it after a `sync`
    /// and keep it outside the file to verify against later.
    pub fn chain_head(&self) -> Result<Option<ChainHead>> {
        let declared = self.declared_chain()?;
        if self.has_log_region() {
            return Ok(self
                .log_region_chain_tail()?
                .map(|(position, digest)| ChainHead {
                    function: declared.function_id(),
                    position,
                    digest,
                }));
        }
        let Some(offset) = self.block_tails.tail(CHAIN_LINK_BLOCK_ID) else {
            return Ok(None);
        };
        let (link, _) = self.read_link(offset)?;
        Ok(Some(chain::head_of(&link, offset)))
    }

    /// Recomputes the hash chain from the log records with this handle's
    /// hasher and checks every stored head; see
    /// [`verify_chain_with`](Self::verify_chain_with).
    pub fn verify_chain(
        &self,
        from: Option<ChainHead>,
        expect: Option<ChainHead>,
    ) -> Result<ChainReport> {
        let declared = self.declared_chain()?;
        let mut io = self.chain.borrow_mut();
        let hash = io.hasher.as_mut().ok_or(Error::ChainHashRequired {
            function: declared.function_id(),
        })?;
        self.verify_chain_with(hash.get(), from, expect)
    }

    /// Recomputes the hash chain from the log records with `hash` and checks
    /// it against every head the file stores, and against `expect`, a head
    /// held outside the file.
    ///
    /// `from = None` starts at the beginning of the log and reads every
    /// covered record once: I/O in proportion to the log, memory fixed.
    /// `from = Some(head)` starts at a head checked earlier and reads only
    /// what follows it; in an append-log file the link it names must still
    /// hold its digest. What lies before `from` is not checked.
    ///
    /// Without `expect`, and with an unkeyed function, a pass shows that the
    /// records agree with the heads stored beside them, which catches damage
    /// and dropped, duplicated or reordered records, but not a rewrite that
    /// recomputed every head. With `expect`, the file must hold that head:
    /// [`ChainMismatchKind::Truncated`] when it ends before it,
    /// [`ChainMismatchKind::Expected`] when it holds another.
    ///
    /// A covered record that a reader sees after the newest stored head is
    /// [`ChainMismatchKind::Unlinked`]; on a writer it is a record it has not
    /// committed yet, counted in [`ChainReport::pending_records`].
    pub fn verify_chain_with(
        &self,
        hash: &mut dyn ChainHash,
        from: Option<ChainHead>,
        expect: Option<ChainHead>,
    ) -> Result<ChainReport> {
        let declared = self.declared_chain()?;
        let function = declared.function_id();
        if hash.function_id() != function {
            return Err(Error::ChainHashRequired { function });
        }
        let log_start = self.record_log_start()?;
        let region = if self.has_log_region() {
            self.log_region_chain_tail()?
        } else {
            None
        };
        let end = self.snapshot.len();
        let (mut state, start) = match from {
            None => (self.chain_genesis(hash, log_start), log_start),
            Some(head) => {
                if head.function != function {
                    return Err(mismatch(ChainMismatchKind::Function, 0, head.position));
                }
                if head.position > end {
                    return Err(mismatch(ChainMismatchKind::Truncated, 0, head.position));
                }
                if self.has_log_region() {
                    // One position cannot say where each of several
                    // regions stood when the head was stored.
                    if self.snapshot.has_own_regions() {
                        return Err(Error::InvalidFormatSpec(
                            "a file whose blocks have log regions of their own verifies its chain from the start",
                        ));
                    }
                    let mut state = ChainState::at_genesis(head.digest, head.position);
                    state.records = 0;
                    (state, head.position)
                } else {
                    let (link, link_end) = self.read_link(head.position)?;
                    if link.head != head.digest {
                        return Err(mismatch(
                            ChainMismatchKind::Expected,
                            link.link_index,
                            head.position,
                        ));
                    }
                    (
                        ChainState::after_link(&link, head.position, link_end),
                        link_end,
                    )
                }
            }
        };
        // A link's record count runs from the start of the log; the report
        // counts what this call folded.
        let folded_before = state.records;
        let mut checks = Checks {
            expect,
            region,
            ..Checks::default()
        };
        let reached = self
            .walk_chain(hash, &mut state, PageCursor::at(start), &mut checks)?
            .offset();
        if let Some(expect) = expect
            && !checks.reached_expect
        {
            let kind = if expect.position > reached {
                ChainMismatchKind::Truncated
            } else {
                ChainMismatchKind::Expected
            };
            return Err(mismatch(kind, state.next_link, expect.position));
        }
        if let Some((published, _)) = region
            && published > reached
        {
            return Err(mismatch(ChainMismatchKind::Truncated, 0, published));
        }
        let mut pending = 0;
        if let Some(at) = checks.first_pending {
            if self.mode == OpenMode::ReadWrite {
                pending = state.pending;
            } else {
                return Err(mismatch(ChainMismatchKind::Unlinked, state.next_link, at));
            }
        }
        Ok(ChainReport {
            links: checks.links,
            records: state.records - folded_before,
            head: checks.newest,
            compared_external_head: expect.is_some(),
            pending_records: pending,
        })
    }

    /// The format's declared chain, or a refusal for a format without one.
    fn declared_chain(&self) -> Result<crate::HashChain> {
        self.spec.hash_chain().ok_or(Error::InvalidFormatSpec(
            "the format declares no hash chain",
        ))
    }

    /// Refuses `what` on a format that declares a hash chain: an operation
    /// that rewrites or drops records the chain covers.
    pub(super) fn refuse_with_hash_chain(&self, what: &'static str) -> Result<()> {
        if self.spec.hash_chain().is_some() {
            return Err(Error::InvalidFormatSpec(what));
        }
        // A linked marker holds the CRC of the bytes it commits, so rewriting
        // a committed record is refused for the same reason.
        if self.spec.commit_policy.linked() {
            return Err(Error::InvalidFormatSpec(
                "record replacement and defragmentation are not supported with linked commits",
            ));
        }
        Ok(())
    }

    /// Whether this open is committing a crashed writer's marked tail in a
    /// format whose hasher only the caller has. The next link starts after
    /// the newest one and so covers those records.
    pub(super) fn commits_marked_tail_unlinked(&self) -> bool {
        let io = self.chain.borrow();
        io.committing_marked_tail && io.hasher.is_none()
    }

    /// [`ChainIo::committing_marked_tail`].
    pub(super) fn set_committing_marked_tail(&mut self, now: bool) {
        self.chain.get_mut().committing_marked_tail = now;
    }

    /// Refuses an append to a chained format before its hasher is lent, so
    /// that no record is written that its commit point could not link.
    pub(super) fn require_chain_hash(&self) -> Result<()> {
        if let Some(chain) = self.spec.hash_chain()
            && self.chain.borrow().hasher.is_none()
        {
            return Err(Error::ChainHashRequired {
                function: chain.function_id(),
            });
        }
        Ok(())
    }

    /// The chain's starting state for this file.
    fn chain_genesis(&self, hash: &mut dyn ChainHash, log_start: u64) -> ChainState {
        let running = chain::genesis(
            hash,
            self.spec.magic,
            self.spec.version,
            self.spec.schema_hash,
        );
        ChainState::at_genesis(running, log_start)
    }

    /// Reads and decodes the link record at `offset`, and where it ends.
    fn read_link(&self, offset: u64) -> Result<(LinkPayload, u64)> {
        let entry = fault_record_entry(&self.snapshot, self.spec, offset, true)?;
        let structure = mismatch(ChainMismatchKind::Structure, 0, offset);
        if entry.block_id != CHAIN_LINK_BLOCK_ID
            || entry.payload_len != CHAIN_LINK_PAYLOAD_LEN as u64
        {
            return Err(structure);
        }
        let mut payload = [0u8; CHAIN_LINK_PAYLOAD_LEN];
        self.snapshot
            .read_exact_at(entry.payload_offset, &mut payload)?;
        let link = LinkPayload::decode(&payload).map_err(|_| structure)?;
        Ok((link, entry.checked_physical_end()?))
    }

    /// Folds every record from `from` to the end of this handle's view into
    /// `state`, checking each link it meets and what `checks` asks at each
    /// record boundary. Returns where it stopped: the end of the view.
    ///
    /// In a file whose blocks have log regions of their own the records
    /// are folded in sequence order across the regions, and the only
    /// boundary checked is the end: a position of the shared region does
    /// not say where the others stand.
    fn walk_chain(
        &self,
        hash: &mut dyn ChainHash,
        state: &mut ChainState,
        from: PageCursor,
        checks: &mut Checks,
    ) -> Result<PageCursor> {
        let function = hash.function_id();
        let mut unused = Vec::new();
        let window = lend_window(&self.record_cache)?;
        let mut walk = RecordMap::new_page(self, &mut unused, Some(from), window)?;
        let merged = self.snapshot.has_own_regions();
        let result = (|| -> Result<PageCursor> {
            loop {
                let at = walk.position();
                let Some(entry) = walk.frame_any()? else {
                    checks.boundary(function, state, at)?;
                    return Ok(walk.resume_cursor());
                };
                let record_end = entry.checked_physical_end()?;
                // A link is checked before the boundary it starts, so a
                // changed record reads as the stored head it breaks rather
                // than as a head held outside the file.
                if entry.block_id != CHAIN_LINK_BLOCK_ID && !merged {
                    checks.boundary(function, state, at)?;
                }
                if entry.block_id == CHAIN_LINK_BLOCK_ID {
                    let mut payload = [0u8; CHAIN_LINK_PAYLOAD_LEN];
                    read_payload(self, &walk, &entry, |bytes| {
                        if bytes.len() == CHAIN_LINK_PAYLOAD_LEN {
                            payload.copy_from_slice(bytes);
                        }
                    })?;
                    let link = LinkPayload::decode(&payload).map_err(|_| {
                        mismatch(
                            ChainMismatchKind::Structure,
                            state.next_link,
                            entry.record_offset,
                        )
                    })?;
                    state
                        .check_link(hash, &link, entry.record_offset)
                        .map_err(|kind| mismatch(kind, link.link_index, entry.record_offset))?;
                    checks.boundary(function, state, at)?;
                    checks.links += 1;
                    checks.newest = Some(chain::head_of(&link, entry.record_offset));
                    checks.first_pending = None;
                    *state = ChainState::after_link(&link, entry.record_offset, record_end);
                } else if self.spec.block_in_hash_chain(entry.block_id) {
                    chain::leaf_start(
                        hash,
                        LeafFields {
                            block_id: entry.block_id,
                            block_version: entry.block_version,
                            flags: entry.flags,
                            sequence: entry.sequence,
                            payload_len: entry.payload_len,
                            uncompressed_len_hint: entry.uncompressed_len_hint,
                        },
                    );
                    read_payload(self, &walk, &entry, |bytes| hash.update(bytes))?;
                    let leaf = hash.finish();
                    state.running = chain::fold(hash, &state.running, &leaf);
                    state.records = state.records.saturating_add(1);
                    state.pending = state.pending.saturating_add(1);
                    checks.first_pending.get_or_insert(entry.record_offset);
                }
            }
        })();
        return_window(&self.record_cache, walk.into_window());
        result
    }

    /// Runs `op` with this writer's hasher and progress taken out of the
    /// handle, and puts them back whatever it returns.
    fn with_chain_progress<R>(
        &mut self,
        op: impl FnOnce(&mut Self, &mut dyn ChainHash, &mut Progress) -> Result<R>,
    ) -> Result<R> {
        let declared = self.declared_chain()?;
        let io = self.chain.get_mut();
        let mut hasher = io.hasher.take().ok_or(Error::ChainHashRequired {
            function: declared.function_id(),
        })?;
        let mut progress = io.progress;
        let result = op(self, hasher.get(), &mut progress);
        let io = self.chain.get_mut();
        io.hasher = Some(hasher);
        io.progress = progress;
        result
    }

    /// Where an append-log writer's chain stands when it is opened: just
    /// after its newest link record, or at the genesis before the first.
    fn load_linear_chain(&self, hash: &mut dyn ChainHash) -> Result<Progress> {
        let log_start = self.record_log_start()?;
        match self.block_tails.tail(CHAIN_LINK_BLOCK_ID) {
            None => Ok(Progress {
                state: Some(self.chain_genesis(hash, log_start)),
                walked_to: PageCursor::at(log_start),
            }),
            Some(offset) => {
                let (link, end) = self.read_link(offset)?;
                if link.function != hash.function_id() || link.keyed != hash.keyed() {
                    return Err(mismatch(
                        ChainMismatchKind::Function,
                        link.link_index,
                        offset,
                    ));
                }
                Ok(Progress {
                    state: Some(ChainState::after_link(&link, offset, end)),
                    walked_to: PageCursor::at(end),
                })
            }
        }
    }

    /// Where a log region writer's chain stands when it is opened: the
    /// head of the published tail entry at its end, or the genesis for an
    /// empty region.
    fn load_region_chain(&self, hash: &mut dyn ChainHash) -> Result<Progress> {
        let mut state = self.chain_genesis(hash, 0);
        if let Some((_, head)) = self.log_region_chain_tail()? {
            state.running = head;
        }
        let published = self.log_region_published()?;
        state.range_start = published.offset();
        Ok(Progress {
            state: Some(state),
            walked_to: published,
        })
    }

    /// Folds what this writer appended since its last commit point into
    /// the chain.
    fn fold_appended(
        &self,
        hash: &mut dyn ChainHash,
        progress: &mut Progress,
    ) -> Result<ChainState> {
        let mut state = match progress.state {
            Some(state) => state,
            None => {
                *progress = if self.has_log_region() {
                    self.load_region_chain(hash)?
                } else {
                    self.load_linear_chain(hash)?
                };
                progress
                    .state
                    .ok_or(Error::InvalidFormatSpec("hash chain state"))?
            }
        };
        let end = self.walk_chain(hash, &mut state, progress.walked_to, &mut Checks::default())?;
        progress.state = Some(state);
        progress.walked_to = end;
        Ok(state)
    }

    /// Appends the link record that the commit marker about to be written
    /// needs: on a writer of an append-log file with a hash chain, when
    /// records were appended since the last link.
    pub(super) fn link_chain_before_commit(&mut self) -> Result<()> {
        if self.spec.hash_chain().is_none()
            || self.mode != OpenMode::ReadWrite
            || self.has_log_region()
            || self.commits_marked_tail_unlinked()
        {
            return Ok(());
        }
        self.with_chain_progress(|file, hash, progress| {
            let state = file.fold_appended(hash, progress)?;
            if progress.walked_to.offset() <= state.range_start {
                return Ok(());
            }
            let offset = file.linear_len();
            let link = state.link(hash, offset);
            let info = file.ensure_write()?.write_record_with_prev_key(
                CHAIN_LINK_BLOCK_ID,
                CHAIN_LINK_VERSION,
                RECORD_FLAG_INTERNAL,
                0,
                &link.encode(),
                None,
            )?;
            if info.record_offset != offset {
                return Err(Error::InvalidCanonicalEncoding(
                    "hash chain link was not appended where it was computed for",
                ));
            }
            let end = file.linear_len();
            progress.state = Some(ChainState::after_link(&link, offset, end));
            progress.walked_to = PageCursor::at(end);
            Ok(())
        })
    }

    /// Sets the head the region's next tail entry carries: on a writer of a
    /// file with a log region and a hash chain, when records were written
    /// since the last publication.
    pub(super) fn fold_chain_into_region_tail(&mut self) -> Result<()> {
        if self.spec.hash_chain().is_none()
            || self.mode != OpenMode::ReadWrite
            || !self.has_log_region()
        {
            return Ok(());
        }
        self.with_chain_progress(|file, hash, progress| {
            let mut state = file.fold_appended(hash, progress)?;
            // Nothing was folded since the last head. A record in the shared
            // region resets the tail entry it publishes, so the head is set
            // again for it even when the chain covers none of the records.
            if state.pending == 0 && progress.walked_to.offset() <= state.range_start {
                return Ok(());
            }
            file.set_log_region_head(state.running)?;
            state.range_start = progress.walked_to.offset();
            state.pending = 0;
            progress.state = Some(state);
            Ok(())
        })
    }
}

/// Hands `entry`'s stored payload to `take` in pieces: from the walk's
/// window when it still holds the record, otherwise read through a buffer
/// on the stack.
fn read_payload(
    file: &VarlitFile,
    walk: &RecordMap<'_>,
    entry: &RecordIndexEntry,
    mut take: impl FnMut(&[u8]),
) -> Result<()> {
    if let Some(record) = walk.buffered_record(entry) {
        let start = crate::width::index(entry.payload_offset - entry.record_offset)?;
        let len = crate::width::index(entry.payload_len)?;
        take(&record[start..start + len]);
        return Ok(());
    }
    let mut buffer = [0u8; LEAF_BUFFER_LEN];
    let mut at = entry.payload_offset;
    let mut remaining = entry.payload_len;
    while remaining != 0 {
        let len = crate::width::index(remaining.min(LEAF_BUFFER_LEN as u64))?;
        file.snapshot.read_exact_at(at, &mut buffer[..len])?;
        take(&buffer[..len]);
        at += len as u64;
        remaining -= len as u64;
    }
    Ok(())
}

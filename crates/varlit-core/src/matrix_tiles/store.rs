//! What the tile engine needs from the file under it.

use super::RecordKind;
use crate::Result;

/// Read access at logical offsets of the append log.
pub(crate) trait TileSource {
    /// Fills `buf` from `offset`; a short file is an error.
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<()>;
    /// The logical length of the file: how far appended records reach.
    fn len(&self) -> Result<u64>;
    /// A hint that `offset..offset + len` is read next, so the kernel can
    /// start fetching it while another read is waited on. Changes nothing
    /// but speed; the default ignores it.
    fn will_need(&self, _offset: u64, _len: u64) {}
}

impl<T: TileSource + ?Sized> TileSource for &T {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        (**self).read_at(offset, buf)
    }
    fn len(&self) -> Result<u64> {
        (**self).len()
    }
    fn will_need(&self, offset: u64, len: u64) {
        (**self).will_need(offset, len);
    }
}

/// Write access for the single writer.
pub(crate) trait TileStore: TileSource {
    /// Overwrites bytes inside a record the engine appended earlier.
    fn write_at(&mut self, offset: u64, bytes: &[u8]) -> Result<()>;
    /// Appends an internal record of `kind` whose payload is `prefix`
    /// followed by zeros up to `len` bytes, without a buffer of that size,
    /// and returns the logical offset of its payload. Not durable until
    /// [`Self::sync`].
    fn append_zeroed(&mut self, kind: RecordKind, prefix: &[u8], len: u64) -> Result<u64>;
    /// Appends an internal record of `kind` whose `len` payload bytes read
    /// as zeros and are left unwritten (a hole, on a file system with sparse
    /// files), and returns the logical offset of its payload and the bytes
    /// the record takes besides its payload (its header and footer), the
    /// same for every record of the store.
    fn append_hole(&mut self, kind: RecordKind, len: u64) -> Result<(u64, u64)>;
    /// The longest record payload this store accepts.
    fn record_limit(&self) -> u64;
    /// Makes every write and append so far durable: the one barrier a
    /// publication pays.
    fn sync(&mut self) -> Result<()>;
}

/// Whether the 16 bytes at `at` are still `creation`, the identity a handle
/// read when it opened. They are written once when the storage is created,
/// so they differ, or are missing, only when the file was emptied and
/// created again in place.
pub(crate) fn same_creation(source: &dyn TileSource, at: u64, creation: &[u8; 16]) -> Result<bool> {
    let end = at
        .checked_add(16)
        .ok_or(crate::Error::InvalidMatrixLayout)?;
    if source.len()? < end {
        return Ok(false);
    }
    let mut now = [0u8; 16];
    source.read_at(at, &mut now)?;
    Ok(now == *creation)
}

#[cfg(test)]
pub(crate) mod memory {
    //! An in-memory store whose crash keeps exactly what was synced plus any
    //! prefix of what was written after, the last write possibly torn.

    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[derive(Default)]
    pub(crate) struct Shared {
        pub bytes: Vec<u8>,
        pub durable: Vec<u8>,
        /// Writes since the last sync, in order: `(offset, bytes)`.
        pub since_sync: Vec<(u64, Vec<u8>)>,
        pub syncs: u64,
        pub appends: Vec<(RecordKind, u64, u64)>,
        /// The sync numbered this fails instead, as a crash before the
        /// barrier would, leaving the writes since the last sync pending.
        pub fail_sync_at: Option<u64>,
        /// The sync numbered this copies the store as it stands before the
        /// barrier into `before_sync`, and then succeeds.
        pub copy_sync_at: Option<u64>,
        pub before_sync: Option<MemStore>,
    }

    #[derive(Clone, Default)]
    pub(crate) struct MemStore(pub Rc<RefCell<Shared>>);

    impl MemStore {
        pub(crate) fn new() -> Self {
            let store = Self::default();
            // A stand-in for the file header: offset 0 is never a payload.
            store.0.borrow_mut().bytes.resize(64, 0);
            store.0.borrow_mut().durable.resize(64, 0);
            store
        }
        /// The file after a crash: everything synced, then the first `keep`
        /// later writes, the next one cut to `torn` bytes.
        pub(crate) fn crashed(&self, keep: usize, torn: usize) -> Self {
            let shared = self.0.borrow();
            let mut bytes = shared.durable.clone();
            for (index, (at, data)) in shared.since_sync.iter().enumerate() {
                let take = if index < keep {
                    data.len()
                } else if index == keep {
                    torn.min(data.len())
                } else {
                    break;
                };
                let end = *at as usize + take;
                if bytes.len() < end {
                    bytes.resize(end, 0);
                }
                bytes[*at as usize..end].copy_from_slice(&data[..take]);
            }
            let store = Self::default();
            store.0.borrow_mut().durable = bytes.clone();
            store.0.borrow_mut().bytes = bytes;
            store
        }
        /// The file after a crash that keeps, of the writes since the last
        /// sync, exactly those `keep` picks by their order: a device may
        /// make them durable in any order, or not at all.
        pub(crate) fn crashed_keeping(&self, keep: &dyn Fn(usize) -> bool) -> Self {
            let shared = self.0.borrow();
            let mut bytes = shared.durable.clone();
            for (index, (at, data)) in shared.since_sync.iter().enumerate() {
                if !keep(index) {
                    continue;
                }
                let end = *at as usize + data.len();
                if bytes.len() < end {
                    bytes.resize(end, 0);
                }
                bytes[*at as usize..end].copy_from_slice(data);
            }
            let store = Self::default();
            store.0.borrow_mut().durable = bytes.clone();
            store.0.borrow_mut().bytes = bytes;
            store
        }
        /// The file after a crash that keeps, of each write since the last
        /// sync, the bytes `keep(index, len)` names (a range within the
        /// write's `len` bytes; empty for none): a device may make any
        /// sectors of a write durable and lose the others.
        pub(crate) fn crashed_cutting(
            &self,
            keep: &dyn Fn(usize, usize) -> std::ops::Range<usize>,
        ) -> Self {
            let shared = self.0.borrow();
            let mut bytes = shared.durable.clone();
            for (index, (at, data)) in shared.since_sync.iter().enumerate() {
                let kept = keep(index, data.len());
                let (from, to) = (kept.start.min(data.len()), kept.end.min(data.len()));
                if from >= to {
                    continue;
                }
                let end = *at as usize + to;
                if bytes.len() < end {
                    bytes.resize(end, 0);
                }
                bytes[*at as usize + from..end].copy_from_slice(&data[from..to]);
            }
            let store = Self::default();
            store.0.borrow_mut().durable = bytes.clone();
            store.0.borrow_mut().bytes = bytes;
            store
        }
        /// A copy holding this store's bytes cut back to `len`, as a
        /// recovery that drops an unacknowledged tail leaves a file.
        pub(crate) fn truncated(&self, len: u64) -> Self {
            let mut bytes = self.0.borrow().bytes.clone();
            bytes.truncate(len as usize);
            let store = Self::default();
            store.0.borrow_mut().durable = bytes.clone();
            store.0.borrow_mut().bytes = bytes;
            store
        }
        pub(crate) fn writes_since_sync(&self) -> usize {
            self.0.borrow().since_sync.len()
        }
        pub(crate) fn len(&self) -> u64 {
            self.0.borrow().bytes.len() as u64
        }
        /// Keeps a copy of the store as the `n`th sync from now finds it:
        /// what a crash at that barrier would leave, without ending the
        /// history there.
        pub(crate) fn copy_before_sync_in(&self, n: u64) {
            let mut shared = self.0.borrow_mut();
            shared.copy_sync_at = Some(shared.syncs + n);
        }
        /// The copy [`Self::copy_before_sync_in`] asked for.
        pub(crate) fn take_before_sync(&self) -> Option<MemStore> {
            self.0.borrow_mut().before_sync.take()
        }
        /// Makes the `n`th sync from now fail.
        pub(crate) fn fail_sync_in(&self, n: u64) {
            let mut shared = self.0.borrow_mut();
            shared.fail_sync_at = Some(shared.syncs + n);
        }
    }

    impl TileSource for MemStore {
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
            let shared = self.0.borrow();
            let end = offset as usize + buf.len();
            if end > shared.bytes.len() {
                return Err(crate::Error::InvalidMatrixLayout);
            }
            buf.copy_from_slice(&shared.bytes[offset as usize..end]);
            Ok(())
        }
        fn len(&self) -> Result<u64> {
            Ok(self.0.borrow().bytes.len() as u64)
        }
    }

    impl MemStore {
        fn append(&mut self, kind: RecordKind, payload: &[u8]) -> Result<u64> {
            let mut shared = self.0.borrow_mut();
            // A 16-byte stand-in record header, so payloads are not adjacent.
            let at = shared.bytes.len() as u64 + 16;
            let mut record = vec![0xA5u8; 16];
            record.extend_from_slice(payload);
            let start = shared.bytes.len() as u64;
            shared.bytes.extend_from_slice(&record);
            shared.since_sync.push((start, record));
            shared.appends.push((kind, at, payload.len() as u64));
            Ok(at)
        }
    }

    impl TileStore for MemStore {
        fn write_at(&mut self, offset: u64, bytes: &[u8]) -> Result<()> {
            let mut shared = self.0.borrow_mut();
            let end = offset as usize + bytes.len();
            assert!(end <= shared.bytes.len(), "write past the end");
            shared.bytes[offset as usize..end].copy_from_slice(bytes);
            shared.since_sync.push((offset, bytes.to_vec()));
            Ok(())
        }
        fn append_zeroed(&mut self, kind: RecordKind, prefix: &[u8], len: u64) -> Result<u64> {
            let mut payload = vec![0u8; len as usize];
            payload[..prefix.len()].copy_from_slice(prefix);
            self.append(kind, &payload)
        }
        fn append_hole(&mut self, kind: RecordKind, len: u64) -> Result<(u64, u64)> {
            // The 16-byte stand-in header, no footer.
            Ok((self.append_zeroed(kind, &[], len)?, 16))
        }
        fn record_limit(&self) -> u64 {
            u64::MAX
        }
        fn sync(&mut self) -> Result<()> {
            let mut shared = self.0.borrow_mut();
            if shared.fail_sync_at == Some(shared.syncs + 1) {
                return Err(crate::Error::Io(std::io::Error::other("injected crash")));
            }
            if shared.copy_sync_at == Some(shared.syncs + 1) {
                let copy = Shared {
                    bytes: shared.bytes.clone(),
                    durable: shared.durable.clone(),
                    since_sync: shared.since_sync.clone(),
                    syncs: shared.syncs,
                    appends: shared.appends.clone(),
                    ..Shared::default()
                };
                shared.before_sync = Some(MemStore(Rc::new(RefCell::new(copy))));
            }
            shared.durable = shared.bytes.clone();
            shared.since_sync.clear();
            shared.syncs += 1;
            Ok(())
        }
    }
}

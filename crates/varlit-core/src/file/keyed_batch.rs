//! A batch of keyed puts and removes held in memory the caller owns, sorted
//! by key once when it is stored (see [`KeyedBatch`]).

use super::*;

/// One operation of a [`KeyedBatch`]: where its encoded key and value lie in
/// the batch's bytes, whether it removes the key, and its place in the
/// batch. Only a batch makes and reads them; a caller provides room for
/// them, as `Vec::with_capacity(n)`, when it makes the batch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeyedBatchEntry {
    /// Where the key starts in the batch's bytes; the value follows it.
    at: usize,
    key_len: usize,
    value_len: usize,
    /// The place of the operation in the batch, which orders operations on
    /// the same key.
    seq: usize,
    remove: bool,
}

/// A batch of puts and removes of keyed blocks of `T`, for
/// [`VarlitFile::put_keyed_batch`], held in two buffers the caller gives
/// it: one for the encoded keys and values, one for an entry per operation.
///
/// [`Self::push`] and [`Self::remove`] encode an operation at the end of the
/// buffers, checked against the format's limits as
/// [`VarlitFile::put_keyed`] checks it. The batch never grows its buffers:
/// an operation that does not fit in the room left is refused with
/// [`Error::LimitExceeded`] (resource `"keyed batch bytes"` or `"keyed batch
/// entries"`) and the batch is left as it was, so the caller stores it,
/// [`Self::clear`]s it and goes on. All of its memory is the caller's: made
/// once, with the capacities the caller chooses, and taken back with
/// [`Self::into_parts`].
///
/// When it is stored the batch is sorted, once, by the whole encoded key
/// and, for a key given more than once, by its place in the batch; the last
/// operation on a key is the one that counts (a put after a remove puts,
/// a remove after a put removes). Sorting moves entries in their buffer and
/// allocates nothing. Stored in key order, the operations that fall in one
/// leaf of the tree are applied one after another with one search for the
/// leaf, and each leaf is read and written once for the batch.
pub struct KeyedBatch<T> {
    bytes: Vec<u8>,
    entries: Vec<KeyedBatchEntry>,
    /// The byte order values are encoded in.
    endian: Endian,
    /// The format's logical payload limit, which bounds each key (with its
    /// envelope) and each value.
    logical_limit: u64,
    /// The longest value a reader of the format reads: the logical payload
    /// limit or, when smaller, the record payload limit.
    value_limit: u64,
    /// The resource a value over `value_limit` is refused for.
    value_resource: &'static str,
    /// Whether the entries are in key order.
    sorted: bool,
    /// The positional rule the batch encodes by (see
    /// `crate::format::PositionalRule`): the one a new file of the format
    /// gets.
    legacy_positional: bool,
    block: std::marker::PhantomData<fn(&T)>,
}

impl<T> std::fmt::Debug for KeyedBatch<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeyedBatch")
            .field("len", &self.entries.len())
            .field("capacity", &self.entries.capacity())
            .field("bytes", &self.bytes.len())
            .field("byte_capacity", &self.bytes.capacity())
            .field("sorted", &self.sorted)
            .finish()
    }
}

/// What [`KeyedBatch::apply`] calls with a key and, for a put, its value.
pub(super) type ApplyOp<'a> = dyn FnMut(&[u8], Option<&[u8]>) -> Result<()> + 'a;

/// The longest keyed value of `spec` and the resource a longer one is
/// refused for: the logical payload limit, or the record payload limit a
/// reader holds a keyed value to when that is smaller (as `put_keyed` does).
fn value_limit(spec: FormatSpec, logical_limit: u64) -> (u64, &'static str) {
    let record_limit = super::keyed_access::keyed_value_limit(spec);
    if record_limit < logical_limit {
        (record_limit, "keyed record payload")
    } else {
        (logical_limit, ReadLimitKey::LogicalPayloadLen.resource())
    }
}

/// The envelope in front of an encoded internal key (block id and length):
/// the logical payload limit counts it with the key.
const ENVELOPE: u64 = 12;

impl<T: VarlitKeyedBlock> KeyedBatch<T> {
    /// A batch of `T` for files of `spec`, holding its keys and values in
    /// `bytes` and an entry per operation in `entries`. Both are emptied;
    /// their capacities are what the batch can hold, and it never grows
    /// them. Fails when `spec` does not register `T`.
    pub fn new(
        spec: FormatSpec,
        mut bytes: Vec<u8>,
        mut entries: Vec<KeyedBatchEntry>,
    ) -> Result<Self> {
        let () = crate::traits::KeyedBlockContract::<T>::OK;
        // The limits a file of `spec` opens with.
        let spec = spec.resolve_entrypoint();
        crate::collections::ensure_registered_block::<T>(spec)?;
        let logical_limit = spec
            .read_limits
            .require(ReadLimitKey::LogicalPayloadLen)?
            .unwrap_or(u64::MAX);
        let (value_limit, value_resource) = value_limit(spec, logical_limit);
        bytes.clear();
        entries.clear();
        Ok(Self {
            bytes,
            entries,
            endian: T::ENDIAN.unwrap_or(spec.endian),
            logical_limit,
            value_limit,
            value_resource,
            sorted: true,
            legacy_positional: spec.legacy_positional(),
            block: std::marker::PhantomData,
        })
    }

    /// Adds a put of `block`: its key and value are encoded into the
    /// batch's bytes. Refused, leaving the batch as it was, when either is
    /// over the format's limits or the batch has no room left for them.
    pub fn push(&mut self, block: &T) -> Result<()> {
        let at = self.bytes.len();
        let result = self.add_entry(&block.key(), Some(block));
        if result.is_err() {
            self.bytes.truncate(at);
        }
        result
    }

    /// Adds a remove of `key`. Refused, leaving the batch as it was, when
    /// the key is over the format's limits or the batch has no room left.
    pub fn remove(&mut self, key: &T::Key) -> Result<()> {
        let at = self.bytes.len();
        let result = self.add_entry(key, None);
        if result.is_err() {
            self.bytes.truncate(at);
        }
        result
    }

    fn add_entry(&mut self, key: &T::Key, block: Option<&T>) -> Result<()> {
        if self.entries.len() == self.entries.capacity() {
            return Err(Error::LimitExceeded {
                resource: "keyed batch entries",
                actual: self.entries.len() as u64 + 1,
                limit: self.entries.capacity() as u64,
            });
        }
        let at = self.bytes.len();
        let key_limit = self
            .logical_limit
            .checked_sub(ENVELOPE)
            .ok_or(Error::LimitExceeded {
                resource: ReadLimitKey::LogicalPayloadLen.resource(),
                actual: ENVELOPE,
                limit: self.logical_limit,
            })?;
        let key_resource = ReadLimitKey::LogicalPayloadLen.resource();
        let key_len = self.append(Endian::Big, key_limit, key_resource, |encoder| {
            key.encode_varlit(encoder)
        })?;
        let value_len = match block {
            Some(block) => self.append(
                self.endian,
                self.value_limit,
                self.value_resource,
                |encoder| block.__varlit_encode_value(encoder),
            )?,
            None => 0,
        };
        let seq = self.entries.len();
        // Within capacity: no allocation.
        self.entries.push(KeyedBatchEntry {
            at,
            key_len,
            value_len,
            seq,
            remove: block.is_none(),
        });
        self.sorted = false;
        Ok(())
    }

    /// Encodes with `encode` after the batch's bytes, limited to `limit`
    /// bytes and to the room left, so the buffer is never grown. Returns
    /// the bytes appended.
    fn append(
        &mut self,
        endian: Endian,
        limit: u64,
        resource: &'static str,
        encode: impl FnOnce(&mut crate::Encoder) -> Result<()>,
    ) -> Result<usize> {
        let start = self.bytes.len();
        let capacity = self.bytes.capacity();
        let room = (capacity - start) as u64;
        let _rule = crate::codec::PositionalRuleScope::enter(self.legacy_positional);
        let mut encoder = crate::codec::Encoder::new_limited_appending(
            endian,
            limit.min(room),
            resource,
            std::mem::take(&mut self.bytes),
        );
        let encoded = encode(&mut encoder);
        let (output, finished) = encoder.into_buffer_and_result();
        self.bytes = output;
        match encoded.and(finished) {
            Ok(()) => Ok(self.bytes.len() - start),
            Err(Error::LimitExceeded { actual, .. }) if room < limit => Err(Error::LimitExceeded {
                resource: "keyed batch bytes",
                actual: (start as u64).saturating_add(actual),
                limit: capacity as u64,
            }),
            Err(error) => Err(error),
        }
    }

    /// Empties the batch for reuse; its buffers keep their capacity.
    pub fn clear(&mut self) {
        self.bytes.clear();
        self.entries.clear();
        self.sorted = true;
    }

    /// Operations in the batch, puts and removes, repeated keys counted
    /// each time.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the batch holds no operation.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Operations the batch can hold: the capacity of its entry buffer.
    pub fn capacity(&self) -> usize {
        self.entries.capacity()
    }

    /// Encoded key and value bytes the batch holds, and can hold.
    pub fn bytes_used(&self) -> (usize, usize) {
        (self.bytes.len(), self.bytes.capacity())
    }

    /// Sorts the batch by key, and operations on the same key by their
    /// place in the batch; [`VarlitFile::put_keyed_batch`] does it when the
    /// batch is not sorted yet. In place: it allocates nothing.
    pub fn sort(&mut self) {
        if self.sorted {
            return;
        }
        let bytes = &self.bytes;
        let key = |entry: &KeyedBatchEntry| &bytes[entry.at..entry.at + entry.key_len];
        // Unstable sorts in place, where a stable sort allocates; the place
        // in the batch makes the order total.
        self.entries
            .sort_unstable_by(|a, b| key(a).cmp(key(b)).then(a.seq.cmp(&b.seq)));
        self.sorted = true;
    }

    /// The buffers the batch was made with, emptied.
    pub fn into_parts(mut self) -> (Vec<u8>, Vec<KeyedBatchEntry>) {
        self.clear();
        (self.bytes, self.entries)
    }

    /// Fails unless the batch was made for a format that encodes `T` as
    /// `spec` does: same value byte order, logical payload limit and value
    /// limit.
    pub(super) fn check_spec(&self, spec: FormatSpec) -> Result<()> {
        let limit = spec
            .read_limits
            .require(ReadLimitKey::LogicalPayloadLen)?
            .unwrap_or(u64::MAX);
        if self.endian != T::ENDIAN.unwrap_or(spec.endian)
            || self.logical_limit != limit
            || self.value_limit != value_limit(spec, limit).0
        {
            return Err(Error::InvalidFormatSpec(
                "the keyed batch was made for a format with another byte order or payload limit",
            ));
        }
        // Bytes that put a variable block in a positional slot differ
        // between the two rules; any other block's bytes are the same.
        if <T as crate::VarlitEncode>::__VARLIT_POSITIONAL_UNDELIMITED
            && self.legacy_positional != spec.legacy_positional()
        {
            return Err(Error::InvalidFormatSpec(
                "the keyed batch encodes variable blocks in positional slots by another rule than the file's container marker records",
            ));
        }
        Ok(())
    }

    /// The puts that count once the batch is sorted (the last operation on
    /// each key, when it is a put) and their key and value bytes.
    pub(super) fn put_totals(&self) -> (u64, u64) {
        let mut puts = 0u64;
        let mut bytes = 0u64;
        self.for_each_last(|entry| {
            if !entry.remove {
                puts += 1;
                bytes = bytes.saturating_add((entry.key_len + entry.value_len) as u64);
            }
            Ok(())
        })
        .ok();
        (puts, bytes)
    }

    /// Calls `apply` with the key and, for a put, the value of the last
    /// operation on each key of the sorted batch, in key order.
    pub(super) fn apply(&self, apply: &mut ApplyOp<'_>) -> Result<()> {
        let bytes = &self.bytes;
        self.for_each_last(|entry| {
            let key = &bytes[entry.at..entry.at + entry.key_len];
            let value =
                (!entry.remove).then(|| &bytes[entry.at + entry.key_len..][..entry.value_len]);
            apply(key, value)
        })
    }

    /// Whether every operation's key lies in `from..to`, bounds given as
    /// encoded keys: what [`VarlitFile::replace_keyed_range`] checks before
    /// it changes anything.
    pub(super) fn keys_within(
        &self,
        from: core::ops::Bound<&[u8]>,
        to: core::ops::Bound<&[u8]>,
    ) -> bool {
        use core::ops::Bound;
        self.entries.iter().all(|entry| {
            let key = &self.bytes[entry.at..entry.at + entry.key_len];
            let above = match from {
                Bound::Included(from) => key >= from,
                Bound::Excluded(from) => key > from,
                Bound::Unbounded => true,
            };
            let below = match to {
                Bound::Included(to) => key <= to,
                Bound::Excluded(to) => key < to,
                Bound::Unbounded => true,
            };
            above && below
        })
    }

    /// Whether the last operation of the sorted batch on `key` (an encoded
    /// key) is a put. A search of the sorted entries: nothing is allocated.
    pub(super) fn puts_key(&self, key: &[u8]) -> bool {
        debug_assert!(self.sorted);
        let key_of = |entry: &KeyedBatchEntry| &self.bytes[entry.at..entry.at + entry.key_len];
        // The entries past the last one on `key` are those with a greater
        // key; the one before them is the last operation on `key`, if any.
        let end = self.entries.partition_point(|entry| key_of(entry) <= key);
        end.checked_sub(1)
            .map(|last| &self.entries[last])
            .is_some_and(|entry| key_of(entry) == key && !entry.remove)
    }

    /// Calls `visit` with each entry of the sorted batch that the next one
    /// does not override: the last of each run of equal keys.
    fn for_each_last(&self, mut visit: impl FnMut(&KeyedBatchEntry) -> Result<()>) -> Result<()> {
        debug_assert!(self.sorted);
        let key = |entry: &KeyedBatchEntry| &self.bytes[entry.at..entry.at + entry.key_len];
        let mut entries = self.entries.iter().peekable();
        while let Some(entry) = entries.next() {
            if entries.peek().is_some_and(|next| key(next) == key(entry)) {
                continue;
            }
            visit(entry)?;
        }
        Ok(())
    }
}

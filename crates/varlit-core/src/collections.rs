use crate::TryClone;
use std::collections::HashMap;
use std::hash::Hash;
use std::marker::PhantomData;

use crate::traits::KeyedBlockContract;
use crate::{
    BlockKind, Decoder, Endian, FormatSpec, ReadLimit, RecordIndexEntry, Result, SnapshotFile,
    VarlitBlock, VarlitDecode, VarlitKeyedBlock, format::ReadLimitKey,
};

/// The ceiling `max_materialized_bytes` puts on decoded payload bytes.
///
/// **Where a budget is cumulative and where it is per record.** One budget
/// threaded through a loop bounds the *sum* over that loop; a budget rebuilt
/// (or [`reset`](Self::reset)) per iteration bounds the *peak* of one step. The
/// deciding rule is what the loop keeps:
///
/// - **Cumulative where the results are retained.** `all_metadata`,
///   `blocks_migrated`, `materialized_keyed_blocks` and
///   manifest decodes each build a `Vec`/`HashMap` of decoded values whose live
///   size really is the sum, so the sum is the thing to bound.
/// - **Per record where each value is yielded and dropped.** `BlockVec::get`,
///   `KeyedBlockVec::get`, `VarlitFile::read_block_at` and
///   `StreamingBlocks::next` and external merge/compact use this rule: peak residency is one
///   payload, and charging the sum refuses a healthy file for reading too much
///   of it *over time* rather than at once.
///
/// [`BlockVec::iter`], `VarlitFile::metadata`, `VarlitFile::keyed_blocks` and
/// `VarlitFile::key_tail_offsets` were on the wrong side of that line: each
/// decodes a record, extracts something small (or nothing) from it and drops
/// the payload, but charged the whole walk to one budget. `key_tail_offsets` is
/// the sharpest case because it is reached from `push_keyed`, so the cumulative
/// drain could refuse an *append* to an undamaged file.
///
/// `diagnostics::diagnose_file` also validates one payload at a time and uses
/// a fresh budget for each record; its directory is visited without an owned copy.
#[derive(Clone, Copy, Debug)]
pub(crate) struct MaterializationBudget {
    limit: u64,
    remaining: u64,
    /// The positional rule of the file the spec was resolved against (see
    /// `crate::format::PositionalRule`): every decode follows it.
    legacy_positional: bool,
}

impl MaterializationBudget {
    pub(crate) fn new(spec: FormatSpec) -> Self {
        let limit = match spec.read_limits.resolve().max_materialized_bytes {
            ReadLimit::Finite(limit) => limit,
            ReadLimit::Missing | ReadLimit::TrustedUnbounded => u64::MAX,
        };
        Self {
            limit,
            remaining: limit,
            legacy_positional: spec.legacy_positional(),
        }
    }

    /// Returns the budget to its declared ceiling.
    ///
    /// The cheap form of "a fresh budget for this record": equivalent to
    /// [`Self::new`] without re-resolving the spec's limit profile, so a loop
    /// that bounds the peak of one step rather than the sum over the walk costs
    /// one store per record.
    pub(crate) fn reset(&mut self) {
        self.remaining = self.limit;
    }

    pub(crate) fn consume(&mut self, bytes: u64) -> Result<()> {
        if let Some(next) = crate::decode_state::charge(self.remaining, bytes) {
            self.remaining = next;
            return Ok(());
        }
        let consumed = self.limit.checked_sub(self.remaining).ok_or(
            crate::Error::ResourceArithmeticOverflow {
                resource: "materialized bytes",
            },
        )?;
        let actual =
            consumed
                .checked_add(bytes)
                .ok_or(crate::Error::ResourceArithmeticOverflow {
                    resource: "materialized bytes",
                })?;
        Err(crate::Error::LimitExceeded {
            resource: ReadLimitKey::MaterializedBytes.resource(),
            actual,
            limit: self.limit,
        })
    }

    pub(crate) fn remaining(&self) -> u64 {
        self.remaining
    }

    pub(crate) fn decode<T: VarlitDecode>(&mut self, bytes: &[u8], endian: Endian) -> Result<T> {
        let _rule = crate::codec::PositionalRuleScope::enter(self.legacy_positional);
        Decoder::decode_from_slice_accounted(bytes, endian, &mut self.remaining)
    }

    pub(crate) fn decode_into<T: VarlitDecode>(
        &mut self,
        bytes: &[u8],
        endian: Endian,
        out: &mut T,
    ) -> Result<()> {
        let _rule = crate::codec::PositionalRuleScope::enter(self.legacy_positional);
        Decoder::decode_from_slice_accounted_into(bytes, endian, &mut self.remaining, out)
    }

    /// Decodes a part of a keyed-storage record from all of `bytes` into
    /// `out`, charged to this budget.
    pub(crate) fn decode_keyed_into<T: crate::VarlitKeyedBlock>(
        &mut self,
        bytes: &[u8],
        endian: Endian,
        out: &mut T,
        part: crate::codec::KeyedPart<'_, T::Key>,
    ) -> Result<()> {
        let _rule = crate::codec::PositionalRuleScope::enter(self.legacy_positional);
        Decoder::decode_keyed_accounted_into(bytes, endian, &mut self.remaining, out, part)
    }
}

/// The records of one block type in a handle's snapshot. It holds index entries, not
/// decoded values: [`Self::get`] and [`Self::cursor`] read and decode a record when
/// asked.
#[derive(Debug)]
pub struct BlockVec<T> {
    spec: FormatSpec,
    snapshot: SnapshotFile,
    entries: Vec<RecordIndexEntry>,
    _marker: PhantomData<T>,
}

impl<T> Clone for BlockVec<T> {
    fn clone(&self) -> Self {
        Self {
            spec: self.spec,
            snapshot: self.snapshot.clone(),
            entries: self.entries.clone(),
            _marker: PhantomData,
        }
    }
}

impl<T> BlockVec<T>
where
    T: VarlitBlock,
{
    pub(crate) fn new(
        spec: FormatSpec,
        snapshot: SnapshotFile,
        entries: Vec<RecordIndexEntry>,
    ) -> Self {
        Self {
            spec,
            snapshot,
            entries,
            _marker: PhantomData,
        }
    }

    /// Returns the number of records of the block type.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` when the snapshot holds no record of the block type.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Decodes the record at `index` into `out`, reusing what `out` owns.
    ///
    /// Returns `false` (and leaves `out` untouched) when `index` is past the
    /// end. **This allocates** a payload buffer per call;
    /// [`get_into`](Self::get_into) reads through the caller's, which is what
    /// [`Self::cursor`] does. On error `out` is valid but unspecified.
    pub fn get(&self, index: usize, out: &mut T) -> Result<bool> {
        let mut payload = Vec::new();
        self.get_into(index, &mut payload, out)
    }

    /// Decodes the record at `index` into `out`, reading its bytes through
    /// the caller's `payload` buffer.
    ///
    /// `payload` is scratch: it holds whatever the last record's bytes were.
    /// Reusing both buffers across a walk is the difference between no
    /// allocation per record and several.
    pub fn get_into(&self, index: usize, payload: &mut Vec<u8>, out: &mut T) -> Result<bool> {
        let mut budget = MaterializationBudget::new(self.spec);
        let Some(entry) = self.entries.get(index) else {
            return Ok(false);
        };
        if entry.block_version != T::VERSION {
            return Err(crate::Error::BlockVersionMismatch {
                block_id: T::ID,
                expected: T::VERSION,
                actual: entry.block_version,
            });
        }
        crate::file::decode_record_into(
            self.spec,
            &self.snapshot,
            entry,
            payload,
            &mut budget,
            &Default::default(),
            out,
        )?;
        Ok(true)
    }

    /// Walks the block's records, decoding each into the caller's value.
    ///
    /// `max_materialized_bytes` bounds **one** record here, exactly as it does
    /// in [`Self::get`] and `StreamingBlocks::next_into`: nothing is retained
    /// between steps, so the peak is one payload however long the walk is.
    /// The cursor owns one payload buffer and the caller owns the value, so a
    /// walk of `N` same-shaped records allocates neither per record.
    pub fn cursor(&self) -> BlockCursor<'_, T> {
        BlockCursor {
            collection: self,
            index: 0,
            payload: Vec::new(),
        }
    }
}

/// A forward cursor over the records of a [`BlockVec`] that decodes each record into a value the
/// caller owns. Created by [`BlockVec::cursor`].
pub struct BlockCursor<'a, T> {
    collection: &'a BlockVec<T>,
    index: usize,
    /// Reused across steps. See [`BlockVec::cursor`].
    payload: Vec<u8>,
}

impl<T> BlockCursor<'_, T>
where
    T: VarlitBlock,
{
    /// Decodes the next record into `out`. Returns `false` at the end, leaving
    /// `out` untouched. On error `out` is valid but unspecified.
    pub fn next_into(&mut self, out: &mut T) -> Result<bool> {
        if self.index >= self.collection.len() {
            return Ok(false);
        }
        // `get_into` builds the budget, so one step of the walk is charged
        // exactly what the same `get(i)` call is charged.
        let index = self.index;
        self.index += 1;
        self.collection.get_into(index, &mut self.payload, out)
    }
}

/// The records of one keyed block type, addressed by key: [`Self::get`] decodes the
/// latest record of a key. [`Self::as_blocks`] gives the underlying [`BlockVec`].
#[derive(Debug)]
pub struct KeyedBlockVec<K, T> {
    inner: BlockVec<T>,
    by_key: HashMap<K, RecordIndexEntry>,
}

impl<K, T> KeyedBlockVec<K, T>
where
    K: Eq + Hash + Clone,
    T: VarlitKeyedBlock<Key = K>,
{
    pub(crate) fn from_parts(inner: BlockVec<T>, by_key: HashMap<K, RecordIndexEntry>) -> Self {
        // Post-monomorphization keyedness contract: constructing a keyed
        // collection for a type whose VarlitBlock impl denies being keyed is a
        // compile error, not a runtime index-consistency hazard.
        let () = KeyedBlockContract::<T>::OK;
        Self { inner, by_key }
    }

    /// Returns the number of distinct keys.
    pub fn len(&self) -> usize {
        self.by_key.len()
    }

    /// Returns `true` when there are no keys.
    pub fn is_empty(&self) -> bool {
        self.by_key.is_empty()
    }

    /// Decodes the latest record for `key` into `out`. Returns `false` (and
    /// leaves `out` untouched) when the key is absent.
    pub fn get(&self, key: &K, out: &mut T) -> Result<bool> {
        let () = KeyedBlockContract::<T>::OK;
        let mut budget = MaterializationBudget::new(self.inner.spec);
        let Some(entry) = self.by_key.get(key) else {
            return Ok(false);
        };
        if entry.block_version != T::VERSION {
            return Err(crate::Error::BlockVersionMismatch {
                block_id: T::ID,
                expected: T::VERSION,
                actual: entry.block_version,
            });
        }
        crate::file::decode_record_into(
            self.inner.spec,
            &self.inner.snapshot,
            entry,
            &mut Vec::new(),
            &mut budget,
            &Default::default(),
            out,
        )?;
        Ok(true)
    }

    /// Returns the keys, in no particular order.
    pub fn keys(&self) -> impl Iterator<Item = &K> {
        self.by_key.keys()
    }

    /// Returns the underlying collection of the block type's records.
    pub fn as_blocks(&self) -> &BlockVec<T> {
        &self.inner
    }
}

/// Refuses a read that resolves through the resident index for a block that is
/// not in it.
///
/// Not folded into [`ensure_registered_block`]: appending to a non-resident
/// block is the whole point of declaring one, and that path shares the gate.
pub(crate) fn ensure_resident_block<T: VarlitBlock>(spec: FormatSpec) -> Result<()> {
    if spec.block_is_resident(T::ID) {
        return Ok(());
    }
    Err(crate::Error::BlockNotResident { block_id: T::ID })
}

pub(crate) fn ensure_registered_block<T: VarlitBlock>(spec: FormatSpec) -> Result<()> {
    let descriptor = spec
        .block(T::ID)
        .ok_or(crate::Error::UnregisteredBlock(T::ID))?;
    if descriptor.kind != T::KIND && descriptor.kind != BlockKind::Internal {
        return Err(crate::Error::BlockKindMismatch {
            expected: descriptor.kind,
            actual: T::KIND,
        });
    }
    if descriptor.version != T::VERSION {
        return Err(crate::Error::BlockVersionMismatch {
            block_id: T::ID,
            expected: descriptor.version,
            actual: T::VERSION,
        });
    }
    ensure_block_contract::<T>(spec)
}

/// Validated endian, keyedness, and schema fingerprint per registered block
/// identity.
#[derive(Clone, Copy)]
struct BlockContract {
    fingerprint: u64,
    keyed: bool,
    /// Declared endian **override**, exactly as
    /// [`crate::VarlitBlock::ENDIAN`] and
    /// [`FormatSpec::block_identities()`] spell it.
    ///
    /// `None` is not "unknown": it is the positive declaration *"no override —
    /// inherit the format endian"*, which is why it is compared after
    /// resolution through [`FormatSpec::endian()`] rather than as an opaque
    /// tag. See [`check_block_contract`].
    endian: Option<Endian>,
}

fn check_block_contract<T: VarlitBlock>(spec: FormatSpec, recorded: BlockContract) -> Result<()> {
    if recorded.keyed != T::IS_KEYED {
        return Err(crate::Error::BlockKeyednessMismatch {
            block_id: T::ID,
            registered: recorded.keyed,
            declared: T::IS_KEYED,
        });
    }
    if recorded.fingerprint != T::SCHEMA_FINGERPRINT {
        return Err(crate::Error::BlockSchemaFingerprintMismatch {
            block_id: T::ID,
            registered: recorded.fingerprint,
            declared: T::SCHEMA_FINGERPRINT,
        });
    }
    // every typed encode/decode path resolves the block's byte order
    // as `T::ENDIAN.unwrap_or(spec.endian)`. Comparing the *resolved* byte
    // order is what makes this total and exact:
    //
    // - both sides unspecified, or both specified alike: equal, and the bytes
    //   really are identical;
    // - one side unspecified against an override that differs from
    //   `spec.endian`: rejected, which is the byte-swap the fixture caught;
    // - one side unspecified against an override *equal* to `spec.endian`:
    //   accepted, because the two declarations encode and decode the same
    //   bytes — accepting it is agreement, not a silent pass.
    //
    // Comparing the raw `Option`s instead would reject that last, genuinely
    // equivalent case while adding no protection.
    let registered = recorded.endian.unwrap_or(spec.endian);
    let declared = T::ENDIAN.unwrap_or(spec.endian);
    if registered != declared {
        return Err(crate::Error::EndianMismatch {
            expected: registered,
            actual: declared,
        });
    }
    Ok(())
}

fn ensure_block_contract<T: VarlitBlock>(spec: FormatSpec) -> Result<()> {
    // Where the format declares an immutable identity for this block id, that
    // identity — not whichever `T` happened to be used first — is the
    // authority, and it is a pure function of the spec's `&'static` data.
    // Validating it directly is both cheaper (no process-global shared-lock
    // acquire on the per-record append path) and structurally immune to cache
    // aliasing: nothing keyed by an address is consulted. `varlit_format!`
    // always emits identities, so this is the path every generated format
    // takes.
    if let Some(identity) = spec.block_identity(T::ID) {
        return check_block_contract::<T>(
            spec,
            BlockContract {
                fingerprint: identity.fingerprint(),
                keyed: identity.is_keyed(),
                endian: identity.endian(),
            },
        );
    }
    Err(crate::Error::InvalidFormatSpec(
        "typed block access requires a declared block identity",
    ))
}

#[cfg(kani)]
#[path = "verification/materialization.rs"]
mod resource_proofs;

impl<T> TryClone for BlockVec<T> {
    fn try_clone(&self) -> Result<Self> {
        Ok(Self {
            spec: self.spec,
            snapshot: self.snapshot.clone(),
            entries: self.entries.try_clone()?,
            _marker: PhantomData,
        })
    }
}
impl<K: Eq + Hash + TryClone, T> TryClone for KeyedBlockVec<K, T> {
    fn try_clone(&self) -> Result<Self> {
        Ok(Self {
            inner: self.inner.try_clone()?,
            by_key: self.by_key.try_clone()?,
        })
    }
}

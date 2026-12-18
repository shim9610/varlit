use std::hash::Hash;
use std::marker::PhantomData;

use crate::{
    BlockIdentity, BlockKind, Endian, FieldDescriptor, KeyedPlacement, Result, VarlitDecode,
    VarlitEncode,
};

pub trait VarlitBlock: VarlitEncode + VarlitDecode {
    const ID: u32;
    const VERSION: u16;
    const KIND: BlockKind;
    const ENDIAN: Option<Endian>;
    /// Require a durable boundary after each append or deletion of this type.
    /// This is a writer policy, not part of the on-disk schema identity.
    const IMMEDIATE: bool = false;

    /// An optional value-dependent Immediate condition, ORed with `IMMEDIATE`.
    /// Called before publication; implementations should be pure.
    fn immediate_if(&self) -> bool {
        false
    }
    /// Whether this block has a generated logical key.
    ///
    /// Generated blocks set this exactly. Manual implementations must declare
    /// it explicitly so keyedness cannot silently
    /// default to the chain-unsafe value.
    const IS_KEYED: bool;
    /// Where this keyed block type's records live in a format that declares
    /// keyed storage: `keyed_storage = in_place | log` on the block sets it.
    /// It reaches a format through [`Self::IDENTITY`], and the format's
    /// identity for the block is what a file handle follows.
    const KEYED_PLACEMENT: KeyedPlacement = KeyedPlacement::Format;
    /// Whether a format's hash chain covers this block type's records:
    /// `hash_chain = off` on the block clears it. It reaches a format through
    /// [`Self::IDENTITY`]; a format without a hash chain ignores it.
    const HASH_CHAIN: bool = true;
    /// Whether this block type's records go into a log region of its own
    /// in a file whose log is a region: `log_region = own` on the block sets
    /// it. It reaches a format through [`Self::IDENTITY`]; see
    /// [`BlockIdentity::with_own_log_region`].
    const OWN_LOG_REGION: bool = false;
    /// How a derived variable block decodes itself field by field from
    /// storage. Set by the derive; a manual implementation leaves it unset
    /// and is decoded from its whole payload.
    #[doc(hidden)]
    const __VARLIT_FIELDS: Option<crate::__private::FieldsCodec<Self>> = None;
    /// Process-local identity of this block's declared schema.
    ///
    /// `#[derive(VarlitBlock)]` computes this deterministically (FNV-1a 64 over
    /// the canonical schema: id, version, kind, endian, keyedness, and ordered
    /// field name/type identities). Typed registration rejects two
    /// implementations that claim the same block id with different
    /// fingerprints, so a manual implementation cannot impersonate a
    /// registered type by matching only id/version/kind. Manual
    /// implementations mirroring a generated block should reuse that block's
    /// const instead of inventing a value. This is deliberately not part of
    /// the wire format or on-disk descriptors.
    const SCHEMA_FINGERPRINT: u64;
    /// Immutable registration contract for manual `FormatSpec` declarations.
    /// Pass a static slice of these values to `with_block_identities`.
    const IDENTITY: BlockIdentity = BlockIdentity::new(
        Self::ID,
        Self::ENDIAN,
        Self::IS_KEYED,
        Self::SCHEMA_FINGERPRINT,
    )
    .with_keyed_placement(Self::KEYED_PLACEMENT)
    .with_hash_chain_member(Self::HASH_CHAIN)
    .with_own_log_region(Self::OWN_LOG_REGION)
    .with_positional_undelimited(<Self as crate::VarlitEncode>::__VARLIT_POSITIONAL_UNDELIMITED);
    const FIELDS: &'static [FieldDescriptor] = &[];

    /// Typed dispatch used only by the explicit file-check utility.
    #[doc(hidden)]
    const __VARLIT_RECORD_VALIDATOR: crate::__private::RecordValidator =
        crate::__private::RecordValidator::of::<Self>();
}

/// Compile-time proof that a keyed implementation agrees with its declared
/// [`VarlitBlock::IS_KEYED`] value.
///
/// Keyed-only generic entry points evaluate [`KeyedBlockContract::OK`], which
/// turns `impl VarlitKeyedBlock` + `IS_KEYED = false` into a
/// post-monomorphization compile error at every keyed use site instead of a
/// silent index-consistency hazard.
pub struct KeyedBlockContract<T: VarlitKeyedBlock>(PhantomData<T>);

impl<T: VarlitKeyedBlock> KeyedBlockContract<T> {
    pub const OK: () = assert!(
        T::IS_KEYED,
        "this type implements VarlitKeyedBlock but declares VarlitBlock::IS_KEYED = false; \
         keyed blocks must declare IS_KEYED = true"
    );
}

/// Opts a block into sequence-preserving copy-on-write replacement.
///
/// Implementations may reject a replacement before any new generation is
/// published. Generated keyed blocks use this hook to require equal keys.
pub trait VarlitReplaceBlock: VarlitBlock {
    fn validate_replacement(old: &Self, new: &Self) -> Result<()>;
}

pub trait VarlitKey:
    Eq + Hash + Clone + VarlitEncode + VarlitDecode + Send + Sync + 'static
{
}

impl<T> VarlitKey for T where
    T: Eq + Hash + Clone + VarlitEncode + VarlitDecode + Send + Sync + 'static
{
}

pub trait VarlitKeyedBlock: VarlitBlock {
    type Key: VarlitKey;

    fn key(&self) -> Self::Key;

    /// Whether this value's key equals `other`, without building the key.
    ///
    /// [`key`](Self::key) clones every key field, so asking a record "is this
    /// your key?" allocated once per heap-typed key field and dropped the
    /// answer immediately. On the disk-index verify path that is per candidate
    /// record, for a value that is thrown away when it matches.
    ///
    /// The default is the old behaviour, so a hand-written implementation that
    /// predates this method keeps compiling and keeps working. `varlit_format!`
    /// generates a field-by-field override that borrows.
    fn key_eq(&self, other: &Self::Key) -> bool {
        &self.key() == other
    }

    /// Encodes what keyed storage keeps as the value of this record: every
    /// field but the key fields, which the record's key already holds.
    ///
    /// The default encodes the whole block, for hand-written
    /// implementations; it must match [`Self::__varlit_decode_value_into`].
    /// `varlit_format!` generates both, leaving the key fields out.
    #[doc(hidden)]
    fn __varlit_encode_value(&self, encoder: &mut crate::Encoder) -> Result<()> {
        self.encode_varlit(encoder)
    }

    /// Decodes a value written by [`Self::__varlit_encode_value`] into `out`,
    /// taking the key fields from `key`.
    #[doc(hidden)]
    fn __varlit_decode_value_into(
        key: &Self::Key,
        out: &mut Self,
        decoder: &mut crate::Decoder<'_>,
    ) -> Result<()> {
        let _ = key;
        decoder.decode_value_into(out)
    }

    /// Decodes a stored key (its fields encoded big-endian, in key order)
    /// into the key fields of `out`. Range reads use it with
    /// [`Self::__varlit_decode_value_fields_into`]. The default decodes
    /// nothing: its value is the whole block.
    #[doc(hidden)]
    fn __varlit_decode_key_into(out: &mut Self, decoder: &mut crate::Decoder<'_>) -> Result<()> {
        let _ = (out, decoder);
        Ok(())
    }

    /// Decodes a value written by [`Self::__varlit_encode_value`] into the
    /// fields of `out` that are not key fields.
    #[doc(hidden)]
    fn __varlit_decode_value_fields_into(
        out: &mut Self,
        decoder: &mut crate::Decoder<'_>,
    ) -> Result<()> {
        decoder.decode_value_into(out)
    }
}

pub trait VarlitMatrixBlock: VarlitBlock {
    const DIMENSIONS: [&'static str; 2];
    const CATEGORY: &'static str;
    const SLOT_STRIDE: u64;
    /// `[rows, cols]` of the tiles this block is stored in. Must equal the
    /// spec descriptor's effective tile.
    const TILE: [u64; 2] = crate::format::matrix_default_tile(Self::SLOT_STRIDE);
}

pub trait VarlitMigration<From, To>
where
    From: VarlitBlock,
    To: VarlitBlock,
{
    fn migrate(from: From) -> crate::Result<To>;
}

#[cfg(feature = "zero-copy")]
/// Raw fixed blocks can be viewed directly from mmap-backed payload bytes.
///
/// # Safety
///
/// Implementors must guarantee that every payload for this block id/version is
/// a valid immutable instance of `Self` in Rust's raw memory layout, using
/// `RAW_ENDIAN`, `size_of::<Self>()`, and `align_of::<Self>()`. This is not the
/// same contract as Varlit's canonical fixed encoding.
#[allow(unsafe_code, reason = "an `unsafe trait` an implementer vouches for")]
pub unsafe trait VarlitRawFixedBlock:
    VarlitBlock + zerocopy::FromBytes + zerocopy::Immutable + zerocopy::KnownLayout
{
    const RAW_ENDIAN: Endian;
}

#[cfg(feature = "zero-copy")]
/// Raw matrix blocks can be viewed directly from mmap-backed fixed-stride slots.
///
/// # Safety
///
/// Implementors must guarantee that every committed slot payload for this block
/// id/version/category is a valid immutable instance of `Self` in Rust's raw
/// memory layout, using `RAW_ENDIAN`, `size_of::<Self>()`, and
/// `align_of::<Self>()`. This is an explicit opt-in contract and is separate
/// from Varlit's normal canonical matrix decoding.
#[allow(unsafe_code, reason = "an `unsafe trait` an implementer vouches for")]
pub unsafe trait VarlitRawMatrixBlock:
    VarlitMatrixBlock + zerocopy::FromBytes + zerocopy::Immutable + zerocopy::KnownLayout
{
    const RAW_ENDIAN: Endian;
}

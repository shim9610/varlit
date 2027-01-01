//! format parse implementation, kept within the original parent privacy boundary.
use super::*;

pub(super) struct FormatInput {
    pub(super) vis: Visibility,
    pub(super) name: Ident,
    pub(super) magic: LitByteStr,
    pub(super) version: u16,
    pub(super) endian: EndianChoice,
    pub(super) schema_hash: SchemaHashChoice,
    pub(super) extension: Option<LitStr>,
    pub(super) index: IndexChoice,
    pub(super) commit: CommitChoice,
    pub(super) integrity: IntegrityChoice,
    pub(super) liveness: LivenessChoice,
    pub(super) header_slots: Option<HeaderSlotsChoice>,
    /// `keyed_storage: in_place(free_space = N%, change_budget = B)`.
    pub(super) keyed_storage: Option<KeyedStorageChoice>,
    /// `ring_bytes: N`: the write-ahead ring of new files, for the matrix
    /// (shared with keyed storage) or for keyed storage alone.
    pub(super) ring_bytes: Option<LitInt>,
    /// `ring_growth: P`: the percent of the file the ring may grow to.
    pub(super) ring_growth: Option<LitInt>,
    /// `checkpoint_bytes: N`: about how much one automatic checkpoint puts in
    /// place.
    pub(super) checkpoint_bytes: Option<LitInt>,
    /// `max_transaction_bytes: N | inf`: when a writer commits on its own.
    pub(super) transaction_limit: Option<TransactionLimitDecl>,
    /// `log_storage: region`: the log goes into a shared region published
    /// through the ring.
    pub(super) log_region: Option<Ident>,
    /// `log_storage: linear`: every new file keeps the append log. With
    /// neither declaration the spec keeps its default, `LogStorage::Auto`.
    pub(super) log_linear: Option<Ident>,
    /// `hash_chain: sha256 | hmac_sha256 | custom(N)`: the format's
    /// tamper-evidence chain, with the key's span.
    pub(super) hash_chain: Option<(HashChainDecl, Ident)>,
    /// `device_flush: full|os`: `true` for `os`.
    pub(super) device_flush_os: bool,
    pub(super) recovery: RecoveryChoice,
    pub(super) manifest: ManifestChoice,
    pub(super) compression: CompressionChoice,
    pub(super) limits: LimitsChoice,
    pub(super) dims: Vec<MatrixDim>,
    pub(super) matrix_commit: Option<MatrixCommit>,
    pub(super) matrix_aux: Vec<MatrixAux>,
    pub(super) registry_blocks: Vec<Type>,
    pub(super) inline_blocks: Vec<InlineBlock>,
    pub(super) layout_preset: Option<LayoutPresetChoice>,
    pub(super) layout_file_header: Option<LayoutFileHeader>,
    pub(super) layout_segments: Vec<LayoutSegment>,
    pub(super) typed_api: bool,
    /// `crate: path;`: where generated code finds the `varlit` facade;
    /// `None` keeps the default `::varlit`.
    pub(super) crate_path: Option<syn::Path>,
}

/// The options of `keyed_storage: in_place(...)`.
pub(super) struct KeyedStorageChoice {
    /// `free_space = N%`: 1 to 5, 5 when not given.
    pub(super) free_space: u16,
    /// `change_budget = B`: bytes one round of changes may allocate.
    pub(super) change_budget: Option<LitInt>,
}

pub(super) enum EndianChoice {
    Little,
    Big,
}

pub(super) enum SchemaHashChoice {
    Literal(u64),
    Computed,
}

#[derive(Clone)]
pub(super) struct IndexChoice {
    pub(super) scan_on_open: bool,
    pub(super) checkpoint_on_flush: bool,
    pub(super) block_offset_chain: bool,
    pub(super) keyed_offset_chain: bool,
    pub(super) header_tails: bool,
}

impl IndexChoice {
    pub(super) fn empty() -> Self {
        Self {
            scan_on_open: false,
            checkpoint_on_flush: false,
            block_offset_chain: false,
            keyed_offset_chain: false,
            header_tails: false,
        }
    }

    pub(super) fn scan_on_open() -> Self {
        Self {
            scan_on_open: true,
            ..Self::empty()
        }
    }

    pub(super) fn with_block_offset_chain(mut self) -> Self {
        self.scan_on_open = true;
        self.block_offset_chain = true;
        self
    }

    pub(super) fn with_keyed_offset_chain(mut self) -> Self {
        self.scan_on_open = true;
        self.block_offset_chain = true;
        self.keyed_offset_chain = true;
        self
    }

    /// The region hands out a block's tail offset, and the only way to use one
    /// is to walk back through `prev_same_block_offset`, so the chain comes
    /// with it.
    pub(super) fn with_header_tails(mut self) -> Self {
        self.scan_on_open = true;
        self.block_offset_chain = true;
        self.header_tails = true;
        self
    }
}

pub(super) enum CommitChoice {
    None,
    RecordFooter,
    TransactionMarkerOnFlush,
    TransactionMarkerExplicit,
    TransactionMarkerOnFlushSingleBarrier,
    TransactionMarkerExplicitSingleBarrier,
    TransactionMarkerOnFlushLinked,
    TransactionMarkerExplicitLinked,
}

/// `max_transaction_bytes: N` or `max_transaction_bytes: inf`.
pub(super) enum TransactionLimitDecl {
    Bytes(LitInt),
    Unbounded(Ident),
}

pub(super) enum ParsedCommitChoice {
    Append(CommitChoice),
    Matrix(MatrixCommit),
}

pub(super) enum IntegrityChoice {
    None,
    Crc32,
    Crc32WithHeader,
}

pub(super) enum LivenessChoice {
    None,
    FooterFlags,
}

/// `header_slots { capacity: N; integrity: ...; blocks: [..]; }`, parsed.
///
/// Held as the block *types* rather than ids: the DSL names blocks the way the
/// rest of the format does, and the id is read off the type in the generated
/// spec, so a renamed or renumbered block cannot drift out of this list.
pub(super) struct HeaderSlotsChoice {
    pub(super) capacity: u32,
    pub(super) integrity: HeaderSlotIntegrityChoice,
    pub(super) blocks: Vec<Type>,
}

pub(super) enum HeaderSlotIntegrityChoice {
    None,
    Rolling,
    Sealed,
}

pub(super) enum RecoveryChoice {
    Strict,
    TruncateTail,
    MarkTail,
}

pub(super) enum ManifestChoice {
    None,
    Embedded,
}

pub(super) enum CompressionChoice {
    None,
    VariableBlocks(VariableCompressionChoice),
}

pub(super) enum LimitsChoice {
    Finite(Vec<LimitEntry>),
    TrustedUnbounded,
}

pub(super) struct LimitEntry {
    pub(super) key: Ident,
    pub(super) value: u64,
}

pub(super) struct VariableCompressionChoice {
    pub(super) algorithm: CompressionAlgorithmChoice,
    pub(super) level: CompressionLevelChoice,
    pub(super) header: CompressionHeaderChoice,
    pub(super) min_len: u64,
    pub(super) only_if_smaller: bool,
    pub(super) max_len: u64,
}

pub(super) enum CompressionAlgorithmChoice {
    Zstd,
}

pub(super) enum CompressionLevelChoice {
    Fast,
    Default,
    Best,
    Exact(i32),
}

pub(super) enum CompressionHeaderChoice {
    RecordExplicit,
    FileExplicit,
    FormatContract,
}

#[derive(Clone, Copy)]
pub(super) enum LayoutPresetChoice {
    VarlitNative,
    None,
    Custom,
}

pub(super) struct LayoutFileHeader {
    pub(super) name: Ident,
    pub(super) fields: Vec<LayoutField>,
}

pub(super) struct LayoutSegment {
    pub(super) name: Ident,
    pub(super) repeat: SegmentRepeatChoice,
    pub(super) lead_in: LayoutLeadIn,
    pub(super) metadata: Ident,
    pub(super) raw_region: Ident,
    pub(super) footer: Option<LayoutFooter>,
}

#[derive(Clone, Copy)]
pub(super) enum SegmentRepeatChoice {
    Once,
    UntilEof,
}

pub(super) struct LayoutLeadIn {
    pub(super) name: Ident,
    pub(super) fields: Vec<LayoutField>,
}

pub(super) struct LayoutFooter {
    pub(super) name: Ident,
    pub(super) fields: Vec<LayoutField>,
}

pub(super) struct LayoutField {
    pub(super) name: Ident,
    pub(super) ty: LayoutFieldTypeChoice,
    pub(super) source: LayoutFieldSourceChoice,
}

pub(super) enum LayoutFieldTypeChoice {
    Bytes(u64),
    U8,
    U16,
    U32,
    U64,
    I64,
}

pub(super) enum LayoutFieldSourceChoice {
    LiteralBytes(LitByteStr),
    LiteralU64(u64),
    LiteralI64(i64),
    Caller,
    Finalize(LayoutFinalizeChoice),
}

pub(super) struct LayoutFinalizeChoice {
    pub(super) target: LayoutAnchorChoice,
    pub(super) relative_to: LayoutAnchorChoice,
}

#[derive(Clone, Copy)]
pub(super) enum LayoutAnchorChoice {
    SegmentStart,
    AfterLeadIn,
    MetadataStart,
    RawRegionStart,
    SegmentEnd,
    FooterStart,
    FooterEnd,
}

pub(super) enum InlineBlockKind {
    Fixed,
    Variable,
    Matrix(MatrixBlockMeta),
}

pub(super) struct InlineBlock {
    /// The doc comments written in front of the block.
    pub(super) docs: Vec<syn::Attribute>,
    pub(super) kind: InlineBlockKind,
    pub(super) name: Ident,
    pub(super) id: u32,
    pub(super) version: u16,
    pub(super) key_fields: Vec<Ident>,
    pub(super) finite_key: Option<finite_key::FiniteKey>,
    /// `endian = little|big`: the block's byte order, over the format's.
    pub(super) endian: Option<EndianDecl>,
    /// `durability = immediate|deferred`: `true` for `immediate`.
    pub(super) durability: Option<bool>,
    pub(super) immediate_if: Option<syn::Path>,
    /// `keyed_storage = in_place|log`: where this keyed block's records
    /// live, over the format's `keyed_storage`.
    pub(super) keyed_placement: Option<(KeyedPlacementDecl, Ident)>,
    /// `hash_chain = on|off`: whether a format's hash chain covers this
    /// block's records; `None` leaves it covered.
    pub(super) hash_chain: Option<bool>,
    /// `log_region = own|shared`: whether this block's records go into a
    /// log region of their own; `None` shares the format's.
    pub(super) own_log_region: Option<bool>,
    pub(super) fields: Vec<InlineField>,
}

pub(super) struct MatrixDim {
    pub(super) name: Ident,
    pub(super) ty: Type,
}

pub(super) struct MatrixCommit {
    pub(super) keyspace: Vec<Ident>,
    pub(super) categories: Vec<Ident>,
    pub(super) singles: Vec<Ident>,
    pub(super) per_channel: Vec<Ident>,
}

pub(super) struct MatrixAux {
    pub(super) name: Ident,
    pub(super) byte_len: u64,
}

pub(super) struct MatrixBlockMeta {
    pub(super) dims: Vec<Ident>,
    pub(super) category: Ident,
    /// `tile = [rows, cols]`: the tile shape the cells of this block are
    /// stored in. `None` lets the library choose one from the slot stride.
    pub(super) tile: Option<[u64; 2]>,
}

pub(super) struct InlineField {
    /// The doc comments written in front of the field.
    pub(super) docs: Vec<syn::Attribute>,
    pub(super) name: Ident,
    pub(super) ty: Type,
    pub(super) field_id: u32,
    pub(super) default: bool,
}

include!("format_parse/format_input.rs");
include!("format_parse/settings.rs");
include!("format_parse/blocks.rs");
include!("format_parse/validation.rs");

/// The hash function a format's `hash_chain:` names.
pub(super) enum HashChainDecl {
    Sha256,
    HmacSha256,
    Custom(LitInt),
}

/// `sha256`, `hmac_sha256` or `custom(N)` with `N` from 128 to 255.
pub(super) fn parse_hash_chain_decl(input: ParseStream<'_>) -> Result<HashChainDecl> {
    let name: Ident = input.parse()?;
    match name.to_string().as_str() {
        "sha256" => Ok(HashChainDecl::Sha256),
        "hmac_sha256" => Ok(HashChainDecl::HmacSha256),
        "custom" => {
            let inner;
            syn::parenthesized!(inner in input);
            let id: LitInt = inner.parse()?;
            let value = id
                .base10_parse::<u8>()
                .map_err(|_| syn::Error::new_spanned(&id, "custom hash ids run from 128 to 255"))?;
            if value < 128 {
                return Err(syn::Error::new_spanned(
                    &id,
                    "custom hash ids run from 128 to 255; lower ids are reserved for built-in functions",
                ));
            }
            Ok(HashChainDecl::Custom(id))
        }
        _ => Err(syn::Error::new_spanned(
            name,
            "expected sha256, hmac_sha256, or custom(N)",
        )),
    }
}

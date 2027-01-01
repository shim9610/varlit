// Block, field, layout and layout-plan descriptors.

// Included by `format.rs`, whose module it shares.

/// Whether a block field must be present in a record (`Required`) or was declared with a default
/// (`Defaulted`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum FieldPresence {
    Required,
    Defaulted,
}

/// Describes one field of a block: its id, name, wire type and presence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct FieldDescriptor {
    pub id: u32,
    pub name: &'static str,
    pub wire_type: WireType,
    pub presence: FieldPresence,
}

impl FieldDescriptor {
    /// Builds the value from every field, in declaration order. The type is
    /// `#[non_exhaustive]`, so this is how code outside the crate creates one.
    pub const fn new(
        id: u32,
        name: &'static str,
        wire_type: WireType,
        presence: FieldPresence,
    ) -> Self {
        Self {
            id,
            name,
            wire_type,
            presence,
        }
    }
}

/// Where the records of one keyed block type live in a format that declares
/// keyed storage ([`FormatSpec::with_keyed_storage`]). A block type declares
/// it with `keyed_storage = in_place | log` in `varlit_format!` and
/// `#[derive(VarlitBlock)]`, or with [`BlockIdentity::with_keyed_placement`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum KeyedPlacement {
    /// What the format declares: keyed storage when it declares
    /// [`KeyedStorage`], the append log when it does not.
    #[default]
    Format,
    /// Keyed storage: one record per key, updated in place, written and read
    /// with the `put_keyed` / `get_keyed` family. The format must declare
    /// keyed storage.
    InPlace,
    /// The append log, in a format whose other keyed block types are in
    /// keyed storage: every version is a record of the log, appended and
    /// read like the keyed blocks of a format without keyed storage.
    Log,
}

/// A block type's registration contract: its id, endian override, keyedness,
/// generated codec fingerprint and keyed placement.
/// [`crate::VarlitBlock::IDENTITY`] builds it from the type;
/// [`FormatSpec::block_identities()`] holds one per registered block, and
/// [`FormatSpec::computed_schema_hash`] folds it in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct BlockIdentity {
    id: u32,
    endian: Option<Endian>,
    keyed: bool,
    fingerprint: u64,
    keyed_placement: KeyedPlacement,
    hash_chain: bool,
    own_log_region: bool,
    /// Whether the block's bytes put a variable block in a positional slot
    /// (`VarlitEncode::__VARLIT_POSITIONAL_UNDELIMITED`), so that a file of
    /// the format is created with the framed positional rule. Not part of
    /// the schema hash: the file's container marker records the rule.
    positional_undelimited: bool,
}

impl BlockIdentity {
    /// Builds an identity from the block id, its endian override (`None`
    /// inherits [`FormatSpec::endian()`]), whether it is keyed, and its codec
    /// fingerprint ([`crate::VarlitBlock::SCHEMA_FINGERPRINT`]).
    pub const fn new(id: u32, endian: Option<Endian>, keyed: bool, fingerprint: u64) -> Self {
        Self {
            id,
            endian,
            keyed,
            fingerprint,
            keyed_placement: KeyedPlacement::Format,
            hash_chain: true,
            own_log_region: false,
            positional_undelimited: false,
        }
    }

    /// Records whether the block's bytes put a variable block in a
    /// positional slot; [`crate::VarlitBlock::IDENTITY`] sets it from the
    /// type.
    pub(crate) const fn with_positional_undelimited(mut self, holds: bool) -> Self {
        self.positional_undelimited = holds;
        self
    }

    /// Whether the block's bytes put a variable block in a positional slot.
    pub(crate) const fn has_positional_undelimited(&self) -> bool {
        self.positional_undelimited
    }

    /// Leaves this block's records out of the format's hash chain (see
    /// [`FormatSpec::with_hash_chain`]). Without a chain it does nothing.
    pub const fn without_hash_chain(self) -> Self {
        self.with_hash_chain_member(false)
    }

    /// Sets whether a declared hash chain covers this block's records;
    /// `true` unless set. [`crate::VarlitBlock::HASH_CHAIN`] reaches a
    /// format through this.
    pub const fn with_hash_chain_member(mut self, member: bool) -> Self {
        self.hash_chain = member;
        self
    }

    /// Whether a declared hash chain covers this block's records.
    pub const fn in_hash_chain(&self) -> bool {
        self.hash_chain
    }

    /// Sets whether this block's records go into a log region of its own
    /// instead of the region every other log block shares; `false` unless
    /// set. [`crate::VarlitBlock::OWN_LOG_REGION`] reaches a format through
    /// this. `FormatSpec` validation refuses it on a keyed block, in a
    /// format whose log is not a region, and on more than
    /// [`FormatSpec::MAX_OWN_LOG_REGIONS`] blocks.
    pub const fn with_own_log_region(mut self, own: bool) -> Self {
        self.own_log_region = own;
        self
    }

    /// Whether this block's records go into a log region of its own.
    pub const fn has_own_log_region(&self) -> bool {
        self.own_log_region
    }

    /// Places this keyed block type's records (see [`KeyedPlacement`]);
    /// [`KeyedPlacement::Format`] unless set. `FormatSpec` validation
    /// refuses a placement other than `Format` on a block without a key, and
    /// [`KeyedPlacement::InPlace`] in a format without keyed storage.
    pub const fn with_keyed_placement(mut self, placement: KeyedPlacement) -> Self {
        self.keyed_placement = placement;
        self
    }

    /// The declared keyed placement; [`FormatSpec::keyed_block_in_place`]
    /// resolves it against the format.
    pub const fn keyed_placement(&self) -> KeyedPlacement {
        self.keyed_placement
    }

    /// The block id.
    pub const fn id(&self) -> u32 {
        self.id
    }

    /// The endian override; `None` inherits [`FormatSpec::endian()`].
    pub const fn endian(&self) -> Option<Endian> {
        self.endian
    }

    /// Whether the block is keyed.
    pub const fn is_keyed(&self) -> bool {
        self.keyed
    }

    /// The generated codec fingerprint.
    pub const fn fingerprint(&self) -> u64 {
        self.fingerprint
    }
}

/// Describes one block type of a format: its id, name, version, kind and fields.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct BlockDescriptor {
    pub id: u32,
    pub name: &'static str,
    pub version: u16,
    pub kind: BlockKind,
    pub fields: &'static [FieldDescriptor],
}

impl BlockDescriptor {
    /// Builds the value from every field, in declaration order. The type is
    /// `#[non_exhaustive]`, so this is how code outside the crate creates one.
    pub const fn new(
        id: u32,
        name: &'static str,
        version: u16,
        kind: BlockKind,
        fields: &'static [FieldDescriptor],
    ) -> Self {
        Self {
            id,
            name,
            version,
            kind,
            fields,
        }
    }
}

/// Which physical layout a format uses: the varlit-native container (`VarlitNative`), or a declared
/// layout that owns the file from byte zero (`None` and `Custom`, which are validated alike and
/// differ in the schema hash only).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum LayoutPreset {
    VarlitNative,
    None,
    Custom,
}

/// How often a kind of segment may occur in a file: once, or any number of times up to the end of
/// the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SegmentRepeat {
    Once,
    UntilEof,
}

/// The kind of a declared layout part, with its descriptor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum LayoutPartKind {
    FileHeader(FileHeaderDescriptor),
    Segment(SegmentDescriptor),
    LeadIn(LeadInDescriptor),
    Metadata(MetadataDescriptor),
    RawRegion(RawRegionDescriptor),
    Footer(FooterDescriptor),
}

/// One named part of a declared layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct LayoutPartDescriptor {
    pub name: &'static str,
    pub kind: LayoutPartKind,
}

impl LayoutPartDescriptor {
    /// Builds the value from every field, in declaration order. The type is
    /// `#[non_exhaustive]`, so this is how code outside the crate creates one.
    pub const fn new(name: &'static str, kind: LayoutPartKind) -> Self {
        Self { name, kind }
    }
}

/// Declares the fields at the start of a custom-layout file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct FileHeaderDescriptor {
    pub name: &'static str,
    pub fields: &'static [LayoutFieldDescriptor],
}

impl FileHeaderDescriptor {
    /// Builds the value from every field, in declaration order. The type is
    /// `#[non_exhaustive]`, so this is how code outside the crate creates one.
    pub const fn new(name: &'static str, fields: &'static [LayoutFieldDescriptor]) -> Self {
        Self { name, fields }
    }
}

/// Declares one kind of segment of a custom layout: its lead-in fields, a metadata region, a raw
/// region and an optional footer, and how often it may occur.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct SegmentDescriptor {
    pub name: &'static str,
    pub repeat: SegmentRepeat,
    pub lead_in: LeadInDescriptor,
    pub metadata: MetadataDescriptor,
    pub raw_region: RawRegionDescriptor,
    pub footer: Option<FooterDescriptor>,
}

impl SegmentDescriptor {
    /// Builds the value from every field, in declaration order. The type is
    /// `#[non_exhaustive]`, so this is how code outside the crate creates one.
    pub const fn new(
        name: &'static str,
        repeat: SegmentRepeat,
        lead_in: LeadInDescriptor,
        metadata: MetadataDescriptor,
        raw_region: RawRegionDescriptor,
        footer: Option<FooterDescriptor>,
    ) -> Self {
        Self {
            name,
            repeat,
            lead_in,
            metadata,
            raw_region,
            footer,
        }
    }
}

/// Declares the fields that open a segment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct LeadInDescriptor {
    pub name: &'static str,
    pub fields: &'static [LayoutFieldDescriptor],
}

impl LeadInDescriptor {
    /// Builds the value from every field, in declaration order. The type is
    /// `#[non_exhaustive]`, so this is how code outside the crate creates one.
    pub const fn new(name: &'static str, fields: &'static [LayoutFieldDescriptor]) -> Self {
        Self { name, fields }
    }
}

/// Declares the metadata region of a segment and where its bytes come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct MetadataDescriptor {
    pub name: &'static str,
    pub source: LayoutBytesSource,
}

impl MetadataDescriptor {
    /// Builds the value from every field, in declaration order. The type is
    /// `#[non_exhaustive]`, so this is how code outside the crate creates one.
    pub const fn new(name: &'static str, source: LayoutBytesSource) -> Self {
        Self { name, source }
    }
}

/// Declares the raw data region of a segment and where its bytes come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct RawRegionDescriptor {
    pub name: &'static str,
    pub source: LayoutBytesSource,
}

impl RawRegionDescriptor {
    /// Builds the value from every field, in declaration order. The type is
    /// `#[non_exhaustive]`, so this is how code outside the crate creates one.
    pub const fn new(name: &'static str, source: LayoutBytesSource) -> Self {
        Self { name, source }
    }
}

/// Declares the fields that close a segment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct FooterDescriptor {
    pub name: &'static str,
    pub fields: &'static [LayoutFieldDescriptor],
}

impl FooterDescriptor {
    /// Builds the value from every field, in declaration order. The type is
    /// `#[non_exhaustive]`, so this is how code outside the crate creates one.
    pub const fn new(name: &'static str, fields: &'static [LayoutFieldDescriptor]) -> Self {
        Self { name, fields }
    }
}

/// Where the bytes of a metadata or raw region come from. The caller supplies them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum LayoutBytesSource {
    Caller,
}

/// Declares one field of a file header, lead-in or footer: its name, type, value source and an
/// optional byte-order override.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct LayoutFieldDescriptor {
    pub name: &'static str,
    pub ty: LayoutFieldType,
    pub source: LayoutFieldSource,
    pub endian: Option<Endian>,
}

impl LayoutFieldDescriptor {
    /// Builds the value from every field, in declaration order. The type is
    /// `#[non_exhaustive]`, so this is how code outside the crate creates one.
    pub const fn new(
        name: &'static str,
        ty: LayoutFieldType,
        source: LayoutFieldSource,
        endian: Option<Endian>,
    ) -> Self {
        Self {
            name,
            ty,
            source,
            endian,
        }
    }
}

/// The stored type of a layout field: a byte string of fixed length or an integer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum LayoutFieldType {
    Bytes { len: u64 },
    U8,
    U16,
    U32,
    U64,
    I64,
}

impl LayoutFieldType {
    /// Returns the stored width of the field in bytes.
    pub const fn byte_len(self) -> u64 {
        match self {
            Self::Bytes { len } => len,
            Self::U8 => 1,
            Self::U16 => 2,
            Self::U32 => 4,
            Self::U64 | Self::I64 => 8,
        }
    }
}

/// Where the value of a layout field comes from: a literal in the declaration, the caller at write
/// time, or a distance computed when the segment is finished (`Finalize`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum LayoutFieldSource {
    LiteralBytes(&'static [u8]),
    LiteralU64(u64),
    LiteralI64(i64),
    Caller,
    Finalize(LayoutFinalize),
}

/// A computed layout field value: the offset of `target` minus the offset of `relative_to`, both
/// positions in the segment being written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct LayoutFinalize {
    pub target: LayoutAnchor,
    pub relative_to: LayoutAnchor,
}

impl LayoutFinalize {
    /// Builds the value from every field, in declaration order. The type is
    /// `#[non_exhaustive]`, so this is how code outside the crate creates one.
    pub const fn new(target: LayoutAnchor, relative_to: LayoutAnchor) -> Self {
        Self {
            target,
            relative_to,
        }
    }
}

/// A position in a segment that a [`LayoutFinalize`] field measures from or to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum LayoutAnchor {
    SegmentStart,
    AfterLeadIn,
    MetadataStart,
    RawRegionStart,
    SegmentEnd,
    FooterStart,
    FooterEnd,
}

/// A format's physical layout declaration: a preset and, for a declared layout, its parts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct LayoutSpec {
    pub preset: LayoutPreset,
    pub parts: &'static [LayoutPartDescriptor],
}

impl LayoutSpec {
    /// Builds the value from every field, in declaration order. The type is
    /// `#[non_exhaustive]`, so this is how code outside the crate creates one.
    pub const fn new(preset: LayoutPreset, parts: &'static [LayoutPartDescriptor]) -> Self {
        Self { preset, parts }
    }
}

/// The resolved layout of a format in owned form: the declared parts, or for the varlit-native
/// preset the container's own file header and record structure. For introspection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayoutPlan {
    pub preset: LayoutPreset,
    pub parts: Vec<LayoutPlanPartDescriptor>,
}

/// One named part of a [`LayoutPlan`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayoutPlanPartDescriptor {
    pub name: String,
    pub kind: LayoutPlanPartKind,
}

/// The kind of a [`LayoutPlan`] part, with its description.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LayoutPlanPartKind {
    FileHeader(LayoutPlanFieldGroup),
    Segment(LayoutPlanSegment),
    LeadIn(LayoutPlanFieldGroup),
    Metadata(LayoutPlanRegion),
    RawRegion(LayoutPlanRegion),
    Footer(LayoutPlanFieldGroup),
}

/// A segment of a [`LayoutPlan`]: the owned counterpart of [`SegmentDescriptor`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayoutPlanSegment {
    pub name: String,
    pub repeat: SegmentRepeat,
    pub lead_in: LayoutPlanFieldGroup,
    pub metadata: LayoutPlanRegion,
    pub raw_region: LayoutPlanRegion,
    pub footer: Option<LayoutPlanFieldGroup>,
}

/// A named group of fields in a [`LayoutPlan`]: a file header, a lead-in or a footer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayoutPlanFieldGroup {
    pub name: String,
    pub fields: Vec<LayoutPlanField>,
}

/// A named byte region of a [`LayoutPlan`] segment and its source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayoutPlanRegion {
    pub name: String,
    pub source: LayoutPlanRegionSource,
}

/// Where the bytes of a [`LayoutPlan`] region come from: the caller, or a named part of the native
/// container.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LayoutPlanRegionSource {
    Caller,
    Native(&'static str),
}

/// One field of a [`LayoutPlan`]: the owned counterpart of [`LayoutFieldDescriptor`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayoutPlanField {
    pub name: String,
    pub ty: LayoutPlanFieldType,
    pub source: LayoutPlanFieldSource,
    pub endian: Option<Endian>,
}

/// The stored type of a [`LayoutPlan`] field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayoutPlanFieldType {
    Bytes { len: LayoutPlanLen },
    U8,
    U16,
    U32,
    U64,
    I64,
}

/// The length of a byte field in a [`LayoutPlan`]: fixed by the declaration, or not fixed by it
/// (`Dynamic`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayoutPlanLen {
    Fixed(u64),
    Dynamic,
}

/// Where the value of a [`LayoutPlan`] field comes from: as [`LayoutFieldSource`], plus `Native`
/// for a value the native container writes itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LayoutPlanFieldSource {
    LiteralBytes(Vec<u8>),
    LiteralU64(u64),
    LiteralI64(i64),
    Caller,
    Finalize(LayoutFinalize),
    Native(&'static str),
}

impl LayoutSpec {
    /// Returns the native varlit layout with no declared parts. This is the default layout.
    pub const fn varlit_native() -> Self {
        Self {
            preset: LayoutPreset::VarlitNative,
            parts: &[],
        }
    }

    /// Returns a layout with the `None` preset and no parts.
    pub const fn none() -> Self {
        Self {
            preset: LayoutPreset::None,
            parts: &[],
        }
    }

    /// Returns a layout with the `Custom` preset made of `parts`.
    pub const fn custom(parts: &'static [LayoutPartDescriptor]) -> Self {
        Self {
            preset: LayoutPreset::Custom,
            parts,
        }
    }

    /// Returns a layout with the `None` preset that still carries `parts`.
    pub const fn none_with_parts(parts: &'static [LayoutPartDescriptor]) -> Self {
        Self {
            preset: LayoutPreset::None,
            parts,
        }
    }

    /// Returns `true` for the native varlit layout with no declared parts.
    pub const fn is_varlit_native_default(self) -> bool {
        matches!(self.preset, LayoutPreset::VarlitNative) && self.parts.is_empty()
    }

    /// Returns the first segment part of the layout, or `None` when it has none.
    pub fn first_segment(self) -> Option<SegmentDescriptor> {
        self.parts.iter().find_map(|part| match part.kind {
            LayoutPartKind::Segment(segment) => Some(segment),
            _ => None,
        })
    }

    /// Returns the first file header part of the layout, or `None` when it has none.
    pub fn file_header(self) -> Option<FileHeaderDescriptor> {
        self.parts.iter().find_map(|part| match part.kind {
            LayoutPartKind::FileHeader(header) => Some(header),
            _ => None,
        })
    }
}

//! A hash chain over log records (issue #99, `docs/design/log-hash-chain.md`).
//!
//! A format that declares `hash_chain` folds every covered log record into a
//! running digest, in log order. The digest at a commit point is the
//! **head**, and the file stores it with the commit point:
//!
//! - in a file with a log region, in the region's tail entry, staged with the
//!   publication, so the published end and the head covering it never
//!   disagree;
//! - in an append-log file (a `transaction_marker` policy), in an internal
//!   **link record** appended just before each commit marker that follows new
//!   records.
//!
//! A verifier recomputes the digest from the records and compares it with
//! every stored head, and with a head it holds outside the file.
//!
//! What the chain proves depends on what the verifier holds:
//!
//! - the file alone and an unkeyed function: the records are consistent with
//!   the links, which catches damage, and dropped, duplicated or reordered
//!   records, but not someone who rewrites the records and recomputes every
//!   later link;
//! - a head kept outside the file: any change, removal or reorder of what that
//!   head covers;
//! - a keyed function whose key the editor lacks: any change inside the links,
//!   from the file alone.
//!
//! The hash is the application's choice through [`ChainHash`]. varlit ships
//! SHA-256 and HMAC-SHA-256 behind the `hash-chain` cargo feature; any other
//! function is a [`ChainHash`] the application implements, with a function id
//! of [`CHAIN_FUNCTION_CUSTOM_FIRST`] or above.
//!
//! Nothing here allocates: hashers live inline or are lent by the caller, and
//! records are read through fixed buffers.

use crate::error::{Error, Result};

/// The internal record id of a chain link.
pub const CHAIN_LINK_BLOCK_ID: u32 = 0xFFFF_FFF2;
/// The block version of a chain link.
pub(crate) const CHAIN_LINK_VERSION: u16 = 1;
/// The bytes of a chain link's payload.
pub(crate) const CHAIN_LINK_PAYLOAD_LEN: usize = 88;
/// The length of every digest of a chain.
pub const CHAIN_DIGEST_LEN: usize = 32;
const LINK_MAGIC: &[u8; 4] = b"VHCL";
const LINK_PAYLOAD_VERSION: u16 = 1;
/// No previous link.
const NO_LINK: u64 = u64::MAX;
/// Link flag: the function is keyed.
const LINK_FLAG_KEYED: u8 = 1;

/// The function id of SHA-256.
pub const CHAIN_FUNCTION_SHA256: u8 = 1;
/// The function id of HMAC-SHA-256 under a caller's key.
pub const CHAIN_FUNCTION_HMAC_SHA256: u8 = 2;
/// The first function id an application may give its own [`ChainHash`];
/// ids below are varlit's.
pub const CHAIN_FUNCTION_CUSTOM_FIRST: u8 = 128;

const PREFIX_LEAF: u8 = 0x00;
const PREFIX_FOLD: u8 = 0x01;
const PREFIX_GENESIS: u8 = 0x02;
const GENESIS_LABEL: &[u8] = b"varlit-chain-v1";

/// A hash function a chain is computed with.
///
/// One value computes one digest at a time: [`reset`](Self::reset), any
/// number of [`update`](Self::update)s, then [`finish`](Self::finish). Every
/// digest is 32 bytes; a function with a longer output truncates it, a
/// shorter one is not suitable.
///
/// A keyed function (a MAC) holds its key itself and says so with
/// [`keyed`](Self::keyed); the key never goes into the file. Implementations
/// must be deterministic: the same calls give the same digest on every
/// platform.
pub trait ChainHash: Send {
    /// The id written into every link: [`CHAIN_FUNCTION_SHA256`],
    /// [`CHAIN_FUNCTION_HMAC_SHA256`], or an id of
    /// [`CHAIN_FUNCTION_CUSTOM_FIRST`] or above for an application's own
    /// function. A verifier refuses a link written with another id.
    fn function_id(&self) -> u8;

    /// Whether the function is keyed. Recorded in every link and checked by
    /// a verifier.
    fn keyed(&self) -> bool {
        false
    }

    /// Starts a new digest.
    fn reset(&mut self);

    /// Adds `bytes` to the digest being computed.
    fn update(&mut self, bytes: &[u8]);

    /// Ends the digest being computed and returns it.
    fn finish(&mut self) -> [u8; CHAIN_DIGEST_LEN];
}

/// SHA-256 ([`CHAIN_FUNCTION_SHA256`]).
#[cfg(feature = "hash-chain")]
#[derive(Clone, Default)]
pub struct Sha256Chain {
    state: sha2::Sha256,
}

#[cfg(feature = "hash-chain")]
impl Sha256Chain {
    /// A hasher ready for its first digest.
    pub fn new() -> Self {
        Self::default()
    }
}

#[cfg(feature = "hash-chain")]
impl core::fmt::Debug for Sha256Chain {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("Sha256Chain")
    }
}

#[cfg(feature = "hash-chain")]
impl ChainHash for Sha256Chain {
    fn function_id(&self) -> u8 {
        CHAIN_FUNCTION_SHA256
    }

    fn reset(&mut self) {
        self.state = sha2::Sha256::default();
    }

    fn update(&mut self, bytes: &[u8]) {
        sha2::Digest::update(&mut self.state, bytes);
    }

    fn finish(&mut self) -> [u8; CHAIN_DIGEST_LEN] {
        let digest = sha2::Digest::finalize_reset(&mut self.state);
        let mut out = [0u8; CHAIN_DIGEST_LEN];
        out.copy_from_slice(&digest);
        out
    }
}

/// HMAC-SHA-256 (RFC 2104) under a caller's 32-byte key
/// ([`CHAIN_FUNCTION_HMAC_SHA256`]). The key stays in this value and is
/// overwritten, as far as the compiler lets that be ensured, when it is
/// dropped.
#[cfg(feature = "hash-chain")]
#[derive(Clone)]
pub struct HmacSha256Chain {
    inner: sha2::Sha256,
    inner_pad: [u8; 64],
    outer_pad: [u8; 64],
}

#[cfg(feature = "hash-chain")]
impl HmacSha256Chain {
    /// A keyed hasher under `key`, ready for its first digest.
    pub fn new(key: &[u8; 32]) -> Self {
        let mut inner_pad = [0x36u8; 64];
        let mut outer_pad = [0x5cu8; 64];
        for (at, byte) in key.iter().enumerate() {
            inner_pad[at] ^= byte;
            outer_pad[at] ^= byte;
        }
        let mut chain = Self {
            inner: sha2::Sha256::default(),
            inner_pad,
            outer_pad,
        };
        chain.reset();
        chain
    }
}

#[cfg(feature = "hash-chain")]
impl Drop for HmacSha256Chain {
    fn drop(&mut self) {
        self.inner_pad.fill(0);
        self.outer_pad.fill(0);
        // Best effort: keeps the stores above from being dropped as dead.
        core::hint::black_box((&self.inner_pad, &self.outer_pad));
    }
}

#[cfg(feature = "hash-chain")]
impl core::fmt::Debug for HmacSha256Chain {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("HmacSha256Chain { key: <hidden> }")
    }
}

#[cfg(feature = "hash-chain")]
impl ChainHash for HmacSha256Chain {
    fn function_id(&self) -> u8 {
        CHAIN_FUNCTION_HMAC_SHA256
    }

    fn keyed(&self) -> bool {
        true
    }

    fn reset(&mut self) {
        self.inner = sha2::Sha256::default();
        sha2::Digest::update(&mut self.inner, self.inner_pad);
    }

    fn update(&mut self, bytes: &[u8]) {
        sha2::Digest::update(&mut self.inner, bytes);
    }

    fn finish(&mut self) -> [u8; CHAIN_DIGEST_LEN] {
        let inner = sha2::Digest::finalize_reset(&mut self.inner);
        let mut outer = sha2::Sha256::default();
        sha2::Digest::update(&mut outer, self.outer_pad);
        sha2::Digest::update(&mut outer, inner);
        let mut out = [0u8; CHAIN_DIGEST_LEN];
        out.copy_from_slice(&sha2::Digest::finalize(outer));
        self.reset();
        out
    }
}

/// The hash chain a format declares: the function every link of its files is
/// written with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct HashChain {
    function: u8,
}

impl HashChain {
    /// SHA-256: varlit computes it itself (feature `hash-chain`).
    pub const SHA256: Self = Self {
        function: CHAIN_FUNCTION_SHA256,
    };
    /// HMAC-SHA-256: the writer and every verifier lend an
    /// [`HmacSha256Chain`] under the key (feature `hash-chain`).
    pub const HMAC_SHA256: Self = Self {
        function: CHAIN_FUNCTION_HMAC_SHA256,
    };

    /// The application's own function with id `function`
    /// ([`CHAIN_FUNCTION_CUSTOM_FIRST`] or above): the writer and every
    /// verifier lend a [`ChainHash`] with that id. Validation refuses a
    /// lower id.
    pub const fn custom(function: u8) -> Self {
        Self { function }
    }

    /// The declared function id.
    pub const fn function_id(self) -> u8 {
        self.function
    }

    /// Whether varlit computes the function itself, so that a writer needs
    /// no hasher lent: only [`HashChain::SHA256`].
    pub const fn is_builtin(self) -> bool {
        self.function == CHAIN_FUNCTION_SHA256
    }

    pub(crate) const fn is_known(self) -> bool {
        self.function == CHAIN_FUNCTION_SHA256
            || self.function == CHAIN_FUNCTION_HMAC_SHA256
            || self.function >= CHAIN_FUNCTION_CUSTOM_FIRST
    }

    pub(crate) const fn needs_feature(self) -> bool {
        self.function == CHAIN_FUNCTION_SHA256 || self.function == CHAIN_FUNCTION_HMAC_SHA256
    }
}

/// A chain's head: the digest of every covered record below a position of
/// the log. What a caller keeps outside the file to verify against later.
///
/// Export a head after a `sync` (or `commit_durable`): a head taken after a
/// commit without a barrier can name records a crash removes, and a later
/// verification against it then reports them missing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ChainHead {
    pub(crate) function: u8,
    pub(crate) position: u64,
    pub(crate) digest: [u8; CHAIN_DIGEST_LEN],
}

impl ChainHead {
    /// The bytes of an encoded head.
    pub const ENCODED_LEN: usize = 48;

    /// Rebuilds a head from the bytes [`ChainHead::to_bytes`] wrote.
    pub fn from_bytes(bytes: &[u8; Self::ENCODED_LEN]) -> Result<Self> {
        if &bytes[..4] != b"VHCH" || bytes[4] != 1 || bytes[6..8] != [0, 0] {
            return Err(Error::InvalidCanonicalEncoding("not an encoded chain head"));
        }
        let mut digest = [0u8; CHAIN_DIGEST_LEN];
        digest.copy_from_slice(&bytes[16..48]);
        Ok(Self {
            function: bytes[5],
            position: le_u64(&bytes[8..16]),
            digest,
        })
    }

    /// The head as 48 bytes, to store or sign outside the file:
    /// `"VHCH" | 1 | function | 0 | 0 | position u64 | digest [32]`.
    pub fn to_bytes(&self) -> [u8; Self::ENCODED_LEN] {
        let mut out = [0u8; Self::ENCODED_LEN];
        out[..4].copy_from_slice(b"VHCH");
        out[4] = 1;
        out[5] = self.function;
        out[8..16].copy_from_slice(&self.position.to_le_bytes());
        out[16..48].copy_from_slice(&self.digest);
        out
    }

    /// The function id the chain is computed with.
    pub const fn function_id(&self) -> u8 {
        self.function
    }

    /// The log position the head covers the records below: where its link
    /// record lies in an append-log file, the published end (a stream
    /// position) in a file with a log region.
    pub const fn position(&self) -> u64 {
        self.position
    }

    /// The digest.
    pub const fn digest(&self) -> &[u8; CHAIN_DIGEST_LEN] {
        &self.digest
    }
}

/// What [`verify_chain`](crate::VarlitFile::verify_chain) checked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ChainReport {
    /// The stored heads checked: links in an append-log file, the tail
    /// entry's head in a file with a log region.
    pub links: u64,
    /// The covered records folded.
    pub records: u64,
    /// The newest stored head reached, `None` when the file has none.
    pub head: Option<ChainHead>,
    /// Whether a head held outside the file was compared. Without one the
    /// result shows consistency only, unless the function is keyed.
    pub compared_external_head: bool,
    /// Covered records a writer appended after its newest link, not yet
    /// linked: they are linked at its next commit point. Always 0 on a
    /// reader, where such a record is an error.
    pub pending_records: u64,
}

/// What a [`Error::ChainMismatch`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ChainMismatchKind {
    /// A stored head (a link's, or a log region's tail entry's) is not the
    /// one the records below it give.
    Head,
    /// The head held outside the file is not in the file.
    Expected,
    /// The file ends before the head held outside it.
    Truncated,
    /// A covered record is published with no link after it.
    Unlinked,
    /// A link's number, previous link, range or count does not follow the
    /// link before it.
    Structure,
    /// A link was written with another function, or with or without a key,
    /// than the hasher given.
    Function,
}

/// A decoded link payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LinkPayload {
    pub(crate) function: u8,
    pub(crate) keyed: bool,
    pub(crate) link_index: u64,
    pub(crate) previous_link: Option<u64>,
    pub(crate) covered_start: u64,
    pub(crate) covered_end: u64,
    pub(crate) records: u64,
    pub(crate) head: [u8; CHAIN_DIGEST_LEN],
}

impl LinkPayload {
    /// `"VHCL" | version u16 | function u8 | flags u8 | link index u64 |
    /// previous link u64 (u64::MAX: none) | covered start u64 | covered end
    /// u64 | records u64 | head [32] | reserved u64 (0)`, little-endian.
    pub(crate) fn encode(&self) -> [u8; CHAIN_LINK_PAYLOAD_LEN] {
        let mut out = [0u8; CHAIN_LINK_PAYLOAD_LEN];
        out[..4].copy_from_slice(LINK_MAGIC);
        out[4..6].copy_from_slice(&LINK_PAYLOAD_VERSION.to_le_bytes());
        out[6] = self.function;
        out[7] = if self.keyed { LINK_FLAG_KEYED } else { 0 };
        out[8..16].copy_from_slice(&self.link_index.to_le_bytes());
        out[16..24].copy_from_slice(&self.previous_link.unwrap_or(NO_LINK).to_le_bytes());
        out[24..32].copy_from_slice(&self.covered_start.to_le_bytes());
        out[32..40].copy_from_slice(&self.covered_end.to_le_bytes());
        out[40..48].copy_from_slice(&self.records.to_le_bytes());
        out[48..80].copy_from_slice(&self.head);
        out
    }

    pub(crate) fn decode(bytes: &[u8]) -> Result<Self> {
        let invalid = Error::InvalidCanonicalEncoding("invalid hash chain link");
        if bytes.len() != CHAIN_LINK_PAYLOAD_LEN
            || &bytes[..4] != LINK_MAGIC
            || u16::from_le_bytes([bytes[4], bytes[5]]) != LINK_PAYLOAD_VERSION
            || bytes[7] & !LINK_FLAG_KEYED != 0
            || bytes[80..].iter().any(|byte| *byte != 0)
        {
            return Err(invalid);
        }
        let previous = le_u64(&bytes[16..24]);
        let mut head = [0u8; CHAIN_DIGEST_LEN];
        head.copy_from_slice(&bytes[48..80]);
        let link = Self {
            function: bytes[6],
            keyed: bytes[7] & LINK_FLAG_KEYED != 0,
            link_index: le_u64(&bytes[8..16]),
            previous_link: (previous != NO_LINK).then_some(previous),
            covered_start: le_u64(&bytes[24..32]),
            covered_end: le_u64(&bytes[32..40]),
            records: le_u64(&bytes[40..48]),
            head,
        };
        if link.covered_start > link.covered_end
            || link
                .previous_link
                .is_some_and(|at| at >= link.covered_start)
        {
            return Err(invalid);
        }
        Ok(link)
    }
}

fn le_u64(bytes: &[u8]) -> u64 {
    let mut word = [0u8; 8];
    word.copy_from_slice(&bytes[..8]);
    u64::from_le_bytes(word)
}

/// The fields of a record a leaf binds besides its stored payload: every
/// header field but the checksum. Nothing in it depends on where the record
/// lies.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LeafFields {
    pub(crate) block_id: u32,
    pub(crate) block_version: u16,
    pub(crate) flags: u16,
    pub(crate) sequence: u64,
    pub(crate) payload_len: u64,
    pub(crate) uncompressed_len_hint: u32,
}

/// The chain's starting value: it binds the format's magic, version and
/// schema hash and the function, so the chain of one format is never the
/// chain of another.
pub(crate) fn genesis(
    hash: &mut dyn ChainHash,
    magic: &[u8],
    format_version: u16,
    schema_hash: u64,
) -> [u8; CHAIN_DIGEST_LEN] {
    hash.reset();
    hash.update(&[PREFIX_GENESIS]);
    hash.update(GENESIS_LABEL);
    hash.update(&(magic.len() as u64).to_le_bytes());
    hash.update(magic);
    hash.update(&format_version.to_le_bytes());
    hash.update(&schema_hash.to_le_bytes());
    hash.update(&[hash.function_id(), u8::from(hash.keyed())]);
    hash.finish()
}

/// Starts a record's leaf; the caller adds the stored payload with
/// [`ChainHash::update`] and ends it with [`ChainHash::finish`].
pub(crate) fn leaf_start(hash: &mut dyn ChainHash, fields: LeafFields) {
    hash.reset();
    hash.update(&[PREFIX_LEAF]);
    hash.update(&fields.block_id.to_le_bytes());
    hash.update(&fields.block_version.to_le_bytes());
    hash.update(&fields.flags.to_le_bytes());
    hash.update(&fields.sequence.to_le_bytes());
    hash.update(&fields.payload_len.to_le_bytes());
    hash.update(&fields.uncompressed_len_hint.to_le_bytes());
}

/// Folds a leaf into the running value.
pub(crate) fn fold(
    hash: &mut dyn ChainHash,
    running: &[u8; CHAIN_DIGEST_LEN],
    leaf: &[u8; CHAIN_DIGEST_LEN],
) -> [u8; CHAIN_DIGEST_LEN] {
    hash.reset();
    hash.update(&[PREFIX_FOLD]);
    hash.update(running);
    hash.update(leaf);
    hash.finish()
}

/// A writer's or verifier's position in a chain: fixed size, inline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ChainState {
    /// The running value: the genesis with every covered record folded
    /// since, in log order.
    pub(crate) running: [u8; CHAIN_DIGEST_LEN],
    /// The number the next link takes.
    pub(crate) next_link: u64,
    /// Where the last link lies.
    pub(crate) previous_link: Option<u64>,
    /// Where the range the next link covers starts: the end of the last
    /// link, or the start of the log.
    pub(crate) range_start: u64,
    /// Covered records folded since the genesis.
    pub(crate) records: u64,
    /// Covered records folded since the last link.
    pub(crate) pending: u64,
}

impl ChainState {
    pub(crate) fn at_genesis(running: [u8; CHAIN_DIGEST_LEN], log_start: u64) -> Self {
        Self {
            running,
            next_link: 0,
            previous_link: None,
            range_start: log_start,
            records: 0,
            pending: 0,
        }
    }

    /// The state just after the link `link`, which ends at `link_end`.
    pub(crate) fn after_link(link: &LinkPayload, link_offset: u64, link_end: u64) -> Self {
        Self {
            running: link.head,
            next_link: link.link_index.saturating_add(1),
            previous_link: Some(link_offset),
            range_start: link_end,
            records: link.records,
            pending: 0,
        }
    }

    /// The link a writer appends at `link_offset`: the running value as its
    /// head.
    pub(crate) fn link(&self, hash: &dyn ChainHash, link_offset: u64) -> LinkPayload {
        LinkPayload {
            function: hash.function_id(),
            keyed: hash.keyed(),
            link_index: self.next_link,
            previous_link: self.previous_link,
            covered_start: self.range_start,
            covered_end: link_offset,
            records: self.records,
            head: self.running,
        }
    }

    /// Checks that `link`, found at `link_offset`, follows this state, and
    /// returns what is wrong if it does not.
    pub(crate) fn check_link(
        &self,
        hash: &dyn ChainHash,
        link: &LinkPayload,
        link_offset: u64,
    ) -> core::result::Result<(), ChainMismatchKind> {
        if link.function != hash.function_id() || link.keyed != hash.keyed() {
            return Err(ChainMismatchKind::Function);
        }
        if link.link_index != self.next_link
            || link.previous_link != self.previous_link
            || link.covered_start != self.range_start
            || link.covered_end != link_offset
            || link.records != self.records
        {
            return Err(ChainMismatchKind::Structure);
        }
        if self.running != link.head {
            return Err(ChainMismatchKind::Head);
        }
        Ok(())
    }
}

/// The head a link gives.
pub(crate) fn head_of(link: &LinkPayload, link_offset: u64) -> ChainHead {
    ChainHead {
        function: link.function,
        position: link_offset,
        digest: link.head,
    }
}

#[cfg(test)]
mod tests;

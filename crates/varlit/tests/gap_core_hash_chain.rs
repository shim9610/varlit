//! Tamper cases a hash chain must name: a link record that no longer
//! decodes or no longer follows its predecessor, a head that does not match
//! the link it points at, and a covered record published with no link.

use varlit::{
    ChainHash, ChainHead, ChainMismatchKind, Error, RecordIndexEntry, VarlitBlock, VarlitFile,
    varlit_format,
};

varlit_format! {
    pub format Toyed {
        magic: b"GCCHAIN1";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: none;
        commit: transaction_marker(on_flush);
        hash_chain: custom(200);
        blocks {
            fixed Tick(id = 1) { step: u64, }
            variable Note(id = 2) { step: u64, text: Vec<u8>, }
            fixed Noise(id = 3, hash_chain = off) { step: u64, }
        }
    }
}

/// FNV-1a 64 spread over 32 bytes: not a secure hash, enough for a chain.
#[derive(Default)]
struct Fnv(u64);

impl ChainHash for Fnv {
    fn function_id(&self) -> u8 {
        200
    }
    fn reset(&mut self) {
        self.0 = 0xcbf2_9ce4_8422_2325;
    }
    fn update(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 = (self.0 ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    fn finish(&mut self) -> [u8; 32] {
        let mut out = [0; 32];
        for (at, chunk) in out.chunks_mut(8).enumerate() {
            chunk.copy_from_slice(&(self.0 ^ at as u64).to_le_bytes());
        }
        out
    }
}

fn mismatch(result: varlit::Result<varlit::ChainReport>) -> ChainMismatchKind {
    match result {
        Err(Error::ChainMismatch { kind, .. }) => kind,
        other => panic!("expected a chain mismatch, got {other:?}"),
    }
}

/// Three commits of covered records. Returns the head after each.
fn build(path: &std::path::Path) -> varlit::Result<Vec<ChainHead>> {
    let mut file = VarlitFile::create(Toyed::spec(), path)?;
    file.set_chain_hash(Box::new(Fnv::default()))?;
    let mut heads = Vec::new();
    for round in 0..3u64 {
        for step in 0..3 {
            file.push(&Tick {
                step: round * 10 + step,
            })?;
            file.push(&Note {
                step,
                text: vec![round as u8; 20 + step as usize],
            })?;
            file.push(&Noise { step })?;
        }
        file.commit()?;
        heads.push(file.chain_head()?.expect("a head after a commit"));
    }
    Ok(heads)
}

fn entries(path: &std::path::Path) -> varlit::Result<Vec<RecordIndexEntry>> {
    let file = VarlitFile::open_readonly(Toyed::spec(), path)?;
    let mut all = Vec::new();
    file.index_entries_into(&mut all)?;
    Ok(all)
}

fn verify(
    path: &std::path::Path,
    from: Option<ChainHead>,
    expect: Option<ChainHead>,
) -> varlit::Result<varlit::ChainReport> {
    let file = VarlitFile::open_readonly(Toyed::spec(), path)?;
    file.verify_chain_with(&mut Fnv::default(), from, expect)
}

/// `head` with one field of its encoded form replaced.
fn head_with(head: ChainHead, position: Option<u64>, flip_digest: bool) -> ChainHead {
    let mut bytes = head.to_bytes();
    if let Some(position) = position {
        bytes[8..16].copy_from_slice(&position.to_le_bytes());
    }
    if flip_digest {
        bytes[20] ^= 0x10;
    }
    ChainHead::from_bytes(&bytes).expect("a well-formed head")
}

fn patch(path: &std::path::Path, at: u64, bytes: &[u8]) {
    let mut image = std::fs::read(path).expect("read");
    image[at as usize..at as usize + bytes.len()].copy_from_slice(bytes);
    std::fs::write(path, image).expect("write");
}

#[test]
fn an_untouched_file_verifies_read_only_from_any_head() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("chain");
    let heads = build(&path)?;
    let report = verify(&path, None, Some(heads[2]))?;
    assert_eq!(report.links, 3);
    assert_eq!(report.records, 18);
    assert_eq!(report.pending_records, 0);
    assert_eq!(report.head, Some(heads[2]));
    let tail = verify(&path, Some(heads[0]), Some(heads[2]))?;
    assert_eq!(tail.links, 2);
    assert_eq!(tail.records, 12);
    Ok(())
}

#[test]
fn a_link_record_that_does_not_decode_is_a_structure_mismatch() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("chain");
    let heads = build(&path)?;
    let link = entries(&path)?
        .into_iter()
        .find(|entry| entry.record_offset() == heads[1].position())
        .expect("the second link record");
    let image = std::fs::read(&path)?;
    let payload = link.payload_offset() as usize;
    assert_eq!(&image[payload..payload + 4], b"VHCL");

    // The link's magic.
    patch(&path, link.payload_offset(), b"XHCL");
    assert_eq!(
        mismatch(verify(&path, None, None)),
        ChainMismatchKind::Structure
    );
    assert_eq!(
        mismatch(verify(&path, None, Some(heads[2]))),
        ChainMismatchKind::Structure
    );
    // Starting from that link, or from the one before it.
    assert_eq!(
        mismatch(verify(&path, Some(heads[1]), None)),
        ChainMismatchKind::Structure
    );
    assert_eq!(
        mismatch(verify(&path, Some(heads[0]), None)),
        ChainMismatchKind::Structure
    );
    // The part of the chain before the damage still verifies up to its head.
    std::fs::write(&path, &image)?;

    // A reserved byte that must be zero.
    patch(&path, link.payload_offset() + link.payload_len() - 1, &[1]);
    assert_eq!(
        mismatch(verify(&path, None, None)),
        ChainMismatchKind::Structure
    );
    std::fs::write(&path, &image)?;
    verify(&path, None, Some(heads[2]))?;
    Ok(())
}

#[test]
fn a_link_that_does_not_follow_its_predecessor_is_a_structure_mismatch() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("chain");
    let heads = build(&path)?;
    let link = entries(&path)?
        .into_iter()
        .find(|entry| entry.record_offset() == heads[1].position())
        .expect("the second link record");
    let image = std::fs::read(&path)?;
    let payload = link.payload_offset();

    // Link number, previous link, covered range start and end, record count.
    for (field, value) in [
        (8u64, 5u64),
        (16, 0),
        (24, 1),
        (32, heads[1].position() + 1),
        (40, 1_000),
    ] {
        patch(&path, payload + field, &value.to_le_bytes());
        assert_eq!(
            mismatch(verify(&path, None, None)),
            ChainMismatchKind::Structure,
            "link field at {field}"
        );
        std::fs::write(&path, &image)?;
    }

    // The stored digest itself is a head mismatch, not a structural one.
    patch(&path, payload + 50, &[image[(payload + 50) as usize] ^ 1]);
    assert_eq!(mismatch(verify(&path, None, None)), ChainMismatchKind::Head);
    Ok(())
}

#[test]
fn a_starting_head_must_name_a_link_record_and_its_digest() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("chain");
    let heads = build(&path)?;
    let all = entries(&path)?;

    // A position that holds an ordinary record.
    let tick = all
        .iter()
        .find(|entry| entry.block_id() == Tick::ID)
        .expect("a tick");
    assert_eq!(
        mismatch(verify(
            &path,
            Some(head_with(heads[0], Some(tick.record_offset()), false)),
            None
        )),
        ChainMismatchKind::Structure
    );
    // A position past the end of the file.
    assert_eq!(
        mismatch(verify(
            &path,
            Some(head_with(heads[0], Some(1 << 40), false)),
            None
        )),
        ChainMismatchKind::Truncated
    );
    // The right link, another digest.
    assert_eq!(
        mismatch(verify(&path, Some(head_with(heads[0], None, true)), None)),
        ChainMismatchKind::Expected
    );
    // One link's position with another link's digest.
    assert_eq!(
        mismatch(verify(
            &path,
            Some(head_with(heads[2], Some(heads[0].position()), false)),
            None
        )),
        ChainMismatchKind::Expected
    );
    Ok(())
}

#[test]
fn an_expected_head_must_match_the_link_at_its_position() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("chain");
    let heads = build(&path)?;
    for head in &heads {
        assert_eq!(
            mismatch(verify(&path, None, Some(head_with(*head, None, true)))),
            ChainMismatchKind::Expected
        );
    }
    // A head that sits between two links is not in the file either.
    assert_eq!(
        mismatch(verify(
            &path,
            None,
            Some(head_with(heads[1], Some(heads[1].position() + 1), false))
        )),
        ChainMismatchKind::Expected
    );
    // Verifying from a later head cannot reach an earlier expected one.
    assert_eq!(
        mismatch(verify(&path, Some(heads[1]), Some(heads[0]))),
        ChainMismatchKind::Expected
    );
    Ok(())
}

#[test]
fn a_covered_record_published_without_a_link_is_unlinked_to_a_reader() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("chain");
    let heads = build(&path)?;

    // Relabel the newest link record as a covered block: the records of
    // the last commit, and this one, are then published with no link.
    let all = entries(&path)?;
    let link = all
        .iter()
        .find(|entry| entry.record_offset() == heads[2].position())
        .expect("the newest link record");
    let image = std::fs::read(&path)?;
    // Block id, version and flags lead a record header; take them from a
    // record that really is a note.
    let note = all
        .iter()
        .find(|entry| entry.block_id() == Note::ID)
        .expect("a note");
    let at = link.record_offset() as usize;
    assert_eq!(&image[at..at + 4], link.block_id().to_le_bytes());
    let lead = note.record_offset() as usize;
    assert_eq!(&image[lead..lead + 4], Note::ID.to_le_bytes());
    patch(&path, link.record_offset(), &image[lead..lead + 8]);

    let relabelled = entries(&path)?;
    assert_eq!(relabelled.len(), all.len());
    assert_eq!(
        mismatch(verify(&path, None, None)),
        ChainMismatchKind::Unlinked
    );
    assert_eq!(
        mismatch(verify(&path, Some(heads[1]), None)),
        ChainMismatchKind::Unlinked
    );
    // The earlier heads are still in the file, but what follows the last
    // link is not vouched for.
    assert_eq!(
        mismatch(verify(&path, None, Some(heads[1]))),
        ChainMismatchKind::Unlinked
    );
    Ok(())
}

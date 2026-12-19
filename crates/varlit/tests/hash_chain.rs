//! A hash chain over the log (`hash_chain: ...`): every covered log record
//! is folded into a running hash whose head the file keeps, beside the
//! records, so `verify_chain` can show the log was not changed after the
//! head was taken.

use varlit::{
    ChainHash, ChainHead, ChainMismatchKind, Error, FormatSpec, HashChain, LogStorage, VarlitFile,
    varlit_format,
};

varlit_format! {
    pub format Toyed {
        magic: b"CHAINTOY";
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

/// An application hash: FNV-1a 64, spread over 32 bytes. Not a secure
/// hash; it shows that any function can be plugged in.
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

fn toy_writer(path: &std::path::Path) -> varlit::Result<VarlitFile> {
    let mut file = VarlitFile::create(Toyed::spec(), path)?;
    file.set_chain_hash(Box::new(Fnv::default()))?;
    Ok(file)
}

fn note(step: u64) -> Note {
    Note {
        step,
        text: vec![step as u8; (step as usize * 37) % 300],
    }
}

#[test]
fn an_application_hash_links_every_commit_and_verifies() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("toy");
    let mut file = toy_writer(&path)?;
    let mut heads = Vec::new();
    for round in 0..4u64 {
        for step in 0..5 {
            file.push(&Tick {
                step: round * 10 + step,
            })?;
            file.push(&note(round * 10 + step))?;
            file.push(&Noise { step })?;
        }
        file.commit()?;
        heads.push(file.chain_head()?.expect("a head after a commit"));
    }
    // A commit with nothing new adds no link.
    file.commit()?;
    assert_eq!(file.chain_head()?, heads.last().copied());
    let report = file.verify_chain(None, heads.last().copied())?;
    assert_eq!(report.links, 4);
    // Ticks and notes; the opted-out noise is not folded.
    assert_eq!(report.records, 40);
    assert_eq!(report.pending_records, 0);
    assert!(report.compared_external_head);

    // A pending record on the writer is counted, not refused.
    file.push(&Tick { step: 99 })?;
    assert_eq!(file.verify_chain(None, None)?.pending_records, 1);
    file.commit()?;
    drop(file);

    // Every head taken still verifies, from the start and from an earlier
    // head, and a head round-trips through its encoded form.
    let mut reader = VarlitFile::open(Toyed::spec(), &path)?;
    reader.set_chain_hash(Box::new(Fnv::default()))?;
    for head in &heads {
        let bytes = head.to_bytes();
        assert_eq!(ChainHead::from_bytes(&bytes)?, *head);
        reader.verify_chain(None, Some(*head))?;
    }
    let tail = reader.verify_chain(Some(heads[1]), None)?;
    assert_eq!(tail.links, 3);
    assert_eq!(tail.records, 21);

    // Writing on after reopening continues the same chain.
    drop(reader);
    let mut file = VarlitFile::open(Toyed::spec(), &path)?;
    file.set_chain_hash(Box::new(Fnv::default()))?;
    file.push(&note(7))?;
    file.commit()?;
    let report = file.verify_chain(None, Some(heads[0]))?;
    assert_eq!(report.links, 6);
    assert_eq!(report.records, 42);
    Ok(())
}

#[test]
fn changed_bytes_and_a_foreign_head_are_found() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("tamper");
    let mut file = toy_writer(&path)?;
    let marker = b"MARKERMARKERMARKER".to_vec();
    file.push(&Note {
        step: 1,
        text: marker.clone(),
    })?;
    file.push(&Tick { step: 2 })?;
    file.commit()?;
    let head = file.chain_head()?.expect("head");
    drop(file);

    // Another file's head is not this file's.
    let other_path = dir.path().join("other");
    let mut other = toy_writer(&other_path)?;
    other.push(&Tick { step: 3 })?;
    other.commit()?;
    let foreign = other.chain_head()?.expect("head");
    drop(other);
    let mut reader = VarlitFile::open(Toyed::spec(), &path)?;
    reader.set_chain_hash(Box::new(Fnv::default()))?;
    assert_eq!(
        mismatch(reader.verify_chain(None, Some(foreign))),
        ChainMismatchKind::Expected
    );
    drop(reader);

    // An older copy of the file put back: it ends before the head taken
    // since.
    let older = dir.path().join("older");
    std::fs::copy(&path, &older)?;
    let mut file = VarlitFile::open(Toyed::spec(), &path)?;
    file.set_chain_hash(Box::new(Fnv::default()))?;
    file.push(&Tick { step: 4 })?;
    file.commit()?;
    let later = file.chain_head()?.expect("head");
    drop(file);
    let mut reader = VarlitFile::open(Toyed::spec(), &older)?;
    reader.set_chain_hash(Box::new(Fnv::default()))?;
    reader.verify_chain(None, Some(head))?;
    assert_eq!(
        mismatch(reader.verify_chain(None, Some(later))),
        ChainMismatchKind::Truncated
    );
    drop(reader);

    // One changed byte in a record payload, with no checksum to catch it.
    let mut bytes = std::fs::read(&path)?;
    let at = bytes
        .windows(marker.len())
        .position(|window| window == marker)
        .expect("payload");
    bytes[at + 3] ^= 0x01;
    std::fs::write(&path, &bytes)?;
    let mut reader = VarlitFile::open(Toyed::spec(), &path)?;
    reader.set_chain_hash(Box::new(Fnv::default()))?;
    assert_eq!(
        mismatch(reader.verify_chain(None, None)),
        ChainMismatchKind::Head
    );
    assert_eq!(
        mismatch(reader.verify_chain(None, Some(head))),
        ChainMismatchKind::Head
    );
    Ok(())
}

#[test]
fn a_writer_needs_its_hasher_and_history_rewrites_are_refused() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("refusals");
    let mut file = VarlitFile::create(Toyed::spec(), &path)?;
    assert!(matches!(
        file.push(&Tick { step: 1 }),
        Err(Error::ChainHashRequired { function: 200 })
    ));
    // A hasher of another function is refused.
    struct Other;
    impl ChainHash for Other {
        fn function_id(&self) -> u8 {
            201
        }
        fn reset(&mut self) {}
        fn update(&mut self, _: &[u8]) {}
        fn finish(&mut self) -> [u8; 32] {
            [0; 32]
        }
    }
    assert!(matches!(
        file.set_chain_hash(Box::new(Other)),
        Err(Error::ChainHashRequired { function: 200 })
    ));
    assert!(matches!(
        file.verify_chain_with(&mut Other, None, None),
        Err(Error::ChainHashRequired { function: 200 })
    ));
    file.set_chain_hash(Box::new(Fnv::default()))?;
    file.push(&Tick { step: 1 })?;
    file.commit()?;
    assert!(file.defragment().is_err());
    Ok(())
}

mod plain {
    use varlit::varlit_format;

    varlit_format! {
        pub format Plain {
            magic: b"CHAINPLN";
            version: 1;
            endian: little;
            schema_hash: computed;
            commit: transaction_marker(on_flush);
            blocks {
                fixed Tick(id = 1) { step: u64, }
                variable Note(id = 2) { step: u64, text: Vec<u8>, }
                fixed Noise(id = 3) { step: u64, }
            }
        }
    }
}

mod unmarked {
    use varlit::varlit_format;

    varlit_format! {
        pub format Unmarked {
            magic: b"CHAINUNM";
            version: 1;
            endian: little;
            schema_hash: computed;
            blocks { fixed Tick(id = 1) { step: u64, } }
        }
    }
}

#[test]
fn a_chain_is_declared_only_where_it_can_be_kept() {
    let chained = |spec: FormatSpec, chain| spec.with_hash_chain(chain).with_computed_schema_hash();
    plain::Plain::spec().validate().expect("the plain format");
    chained(plain::Plain::spec(), HashChain::custom(200))
        .validate()
        .expect("a chained format");
    // Without a pinned schema hash, without a commit point, or with an id
    // no function owns, the declaration is refused.
    let unpinned = plain::Plain::spec()
        .with_schema_hash(0)
        .with_hash_chain(HashChain::custom(200));
    assert!(matches!(
        unpinned.validate(),
        Err(Error::InvalidFormatSpec(
            "a hash chain requires a pinned schema hash"
        ))
    ));
    // `linear` keeps the log-only format off a log region, so it has no
    // commit point.
    assert!(matches!(
        chained(
            unmarked::Unmarked::spec().with_log_storage(LogStorage::Linear),
            HashChain::custom(200)
        )
        .validate(),
        Err(Error::InvalidFormatSpec(
            "a hash chain links records at commit points: it requires a transaction_marker commit policy or log_storage: region"
        ))
    ));
    // Without a commit point the format still keeps a chain where its file
    // gets a log region, whose publication is the commit point: a log-only
    // format does by default.
    chained(unmarked::Unmarked::spec(), HashChain::custom(200))
        .validate()
        .expect("a chained log-only format with a log region");
    assert!(matches!(
        chained(plain::Plain::spec(), HashChain::custom(7)).validate(),
        Err(Error::InvalidFormatSpec(
            "unknown hash chain function: use sha256, hmac_sha256, or an application id of 128 or above"
        ))
    ));
    // The declaration, its function and the opted-out blocks are in the
    // schema hash, so a build that reads the file another way refuses it.
    let plain = plain::Plain::spec()
        .with_computed_schema_hash()
        .schema_hash();
    let toy = chained(plain::Plain::spec(), HashChain::custom(200)).schema_hash();
    let other = chained(plain::Plain::spec(), HashChain::custom(201)).schema_hash();
    let opted_out = Toyed::spec().schema_hash();
    assert_ne!(plain, toy);
    assert_ne!(toy, other);
    assert_ne!(toy, opted_out);
}

#[cfg(feature = "hash-chain")]
mod builtin {
    use super::*;
    use varlit::{HmacSha256Chain, MatrixDimensions, MatrixKey, Sha256Chain};

    varlit_format! {
        pub format Shaped {
            magic: b"CHAINSHA";
            version: 1;
            endian: little;
            schema_hash: computed;
            integrity: crc32_with_header;
            commit: transaction_marker(on_flush);
            hash_chain: sha256;
            blocks {
                fixed Tick(id = 1) { step: u64, }
            }
        }
    }

    mod keyed {
        use varlit::varlit_format;

        varlit_format! {
            pub format Keyed {
                magic: b"CHAINKEY";
                version: 1;
                endian: little;
                schema_hash: computed;
                integrity: none;
                commit: transaction_marker(on_flush);
                hash_chain: hmac_sha256;
                blocks {
                    fixed Tick(id = 1) { step: u64, }
                }
            }
        }
    }

    varlit_format! {
        pub format Region {
            magic: b"CHAINREG";
            version: 1;
            endian: little;
            schema_hash: computed;
            integrity: crc32_with_header;
            keyed_storage: in_place;
            log_storage: region;
            hash_chain: sha256;
            dims { cell: u32, one: u32, }
            commit: cell_bitmap { keyspace = [cell, one]; categories = [field]; };
            blocks {
                matrix Field(id = 1, dims = [cell, one], category = field, tile = [16, 1]) {
                    rho: f64,
                }
                variable Particles(id = 2, key = [cell]) { cell: u64, xs: Vec<f32>, }
                variable Event(id = 3) { step: u64, what: Vec<u8>, }
            }
        }
    }

    mod opted_out {
        use varlit::varlit_format;

        varlit_format! {
            pub format RegionOptOut {
                magic: b"CHAINROO";
                version: 1;
                endian: little;
                schema_hash: computed;
                integrity: crc32_with_header;
                keyed_storage: in_place;
                log_storage: region;
                hash_chain: sha256;
                dims { cell: u32, one: u32, }
                commit: cell_bitmap { keyspace = [cell, one]; categories = [field]; };
                blocks {
                    matrix Field(id = 1, dims = [cell, one], category = field, tile = [16, 1]) {
                        rho: f64,
                    }
                    variable Event(id = 3) { step: u64, what: Vec<u8>, }
                    fixed Noise(id = 4, hash_chain = off) { step: u64, }
                }
            }
        }
    }

    #[test]
    fn sha256_needs_no_hasher_from_the_caller() -> varlit::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("sha");
        let mut file = VarlitFile::create(Shaped::spec(), &path)?;
        for step in 0..100 {
            file.push(&Tick { step })?;
            if step % 25 == 24 {
                file.commit()?;
            }
        }
        let head = file.chain_head()?.expect("head");
        assert_eq!(head.function_id(), HashChain::SHA256.function_id());
        drop(file);
        let reader = VarlitFile::open(Shaped::spec(), &path)?;
        let report = reader.verify_chain(None, Some(head))?;
        assert_eq!((report.links, report.records), (4, 100));
        // The same check with a hasher the caller holds.
        let again = reader.verify_chain_with(&mut Sha256Chain::new(), None, Some(head))?;
        assert_eq!(again, report);
        Ok(())
    }

    #[test]
    fn a_keyed_chain_refuses_a_wrong_key_and_a_recomputed_rewrite() -> varlit::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("hmac");
        let key = [7u8; 32];
        let mut file = VarlitFile::create(keyed::Keyed::spec(), &path)?;
        assert!(matches!(
            file.push(&keyed::Tick { step: 0 }),
            Err(Error::ChainHashRequired { .. })
        ));
        file.set_chain_hash(Box::new(HmacSha256Chain::new(&key)))?;
        for step in 0..10 {
            file.push(&keyed::Tick { step })?;
        }
        file.commit()?;
        drop(file);

        let mut reader = VarlitFile::open(keyed::Keyed::spec(), &path)?;
        // A reader without the key cannot check it.
        assert!(matches!(
            reader.verify_chain(None, None),
            Err(Error::ChainHashRequired { .. })
        ));
        reader.verify_chain_with(&mut HmacSha256Chain::new(&key), None, None)?;
        assert_eq!(
            mismatch(reader.verify_chain_with(&mut HmacSha256Chain::new(&[8; 32]), None, None)),
            ChainMismatchKind::Head
        );
        reader.set_chain_hash(Box::new(HmacSha256Chain::new(&key)))?;
        reader.verify_chain(None, None)?;
        drop(reader);

        // Someone without the key rewrites a record and every head after it
        // with another key: the stored heads agree with each other, but not
        // under the real key.
        let forged_path = dir.path().join("forged");
        let mut forged = VarlitFile::create(keyed::Keyed::spec(), &forged_path)?;
        forged.set_chain_hash(Box::new(HmacSha256Chain::new(&[9; 32])))?;
        for step in 0..10 {
            forged.push(&keyed::Tick { step: step + 1 })?;
        }
        forged.commit()?;
        drop(forged);
        let reader = VarlitFile::open(keyed::Keyed::spec(), &forged_path)?;
        assert_eq!(
            mismatch(reader.verify_chain_with(&mut HmacSha256Chain::new(&key), None, None)),
            ChainMismatchKind::Head
        );
        Ok(())
    }

    fn dims() -> MatrixDimensions {
        MatrixDimensions::from_pairs([("cell", 16), ("one", 1)])
    }

    #[test]
    fn a_log_region_keeps_its_head_in_the_published_tail() -> varlit::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("region");
        let mut writer = Region::spec().create_writer_with_dims(&path, dims())?;
        assert_eq!(writer.file().chain_head()?, None);
        let mut heads = Vec::new();
        for round in 0..3u64 {
            for step in 0..20 {
                writer.push(&Event {
                    step: round * 100 + step,
                    what: vec![step as u8; (step as usize * 911) % 5000],
                })?;
            }
            writer.put_keyed(&Particles {
                cell: round,
                xs: vec![round as f32; 100],
            })?;
            writer.put_matrix_cell(MatrixKey::new(round, 0), &Field { rho: 1.0 })?;
            writer.sync()?;
            heads.push(writer.file().chain_head()?.expect("a head after sync"));
        }
        assert_ne!(heads[0], heads[1]);
        let report = writer.file().verify_chain(None, heads.last().copied())?;
        assert_eq!(report.records, 60);
        drop(writer);

        let reader = Region::spec().open_reader(&path)?;
        assert_eq!(reader.file().chain_head()?, heads.last().copied());
        reader.file().verify_chain(None, heads.last().copied())?;
        let tail = reader.file().verify_chain(Some(heads[0]), None)?;
        assert_eq!(tail.records, 40);
        // An older head is a prefix the file still holds; a forged one is
        // not.
        reader.file().verify_chain(None, Some(heads[0]))?;
        let mut bytes = heads[0].to_bytes();
        bytes[47] ^= 1;
        let forged = ChainHead::from_bytes(&bytes)?;
        assert_eq!(
            mismatch(reader.file().verify_chain(None, Some(forged))),
            ChainMismatchKind::Expected
        );
        drop(reader);

        let mut writer = Region::spec().open_writer(&path)?;
        writer.push(&Event {
            step: 999,
            what: vec![1; 10],
        })?;
        writer.sync()?;
        let report = writer.file().verify_chain(None, None)?;
        assert_eq!(report.records, 61);
        Ok(())
    }

    /// A sync whose new records the chain does not cover still publishes
    /// the chain's head for the new end, not an empty one: as the first
    /// sync and after one that carried covered records.
    #[test]
    fn a_region_sync_of_opted_out_records_keeps_the_head() -> varlit::Result<()> {
        use opted_out::{Event, Field, Noise, RegionOptOut};
        let dir = tempfile::tempdir()?;

        // The first sync carries only an opted-out record.
        let first = dir.path().join("first");
        let mut writer = RegionOptOut::spec().create_writer_with_dims(&first, dims())?;
        writer.push(&Noise { step: 1 })?;
        writer.put_matrix_cell(MatrixKey::new(0, 0), &Field { rho: 1.0 })?;
        writer.sync()?;
        let head = writer.file().chain_head()?.expect("a head after sync");
        assert_ne!(head.digest(), &[0; 32]);
        writer.file().verify_chain(None, None)?;
        writer.file().verify_chain(None, Some(head))?;
        drop(writer);
        let reader = RegionOptOut::spec().open_reader(&first)?;
        assert_eq!(reader.file().chain_head()?, Some(head));
        reader.file().verify_chain(None, Some(head))?;
        drop(reader);

        // A covered sync, then one that carries only an opted-out record.
        let after = dir.path().join("after");
        let mut writer = RegionOptOut::spec().create_writer_with_dims(&after, dims())?;
        writer.push(&Event {
            step: 1,
            what: vec![7; 40],
        })?;
        writer.put_matrix_cell(MatrixKey::new(0, 0), &Field { rho: 1.0 })?;
        writer.sync()?;
        let h1 = writer.file().chain_head()?.expect("a head after sync");
        writer.push(&Noise { step: 2 })?;
        writer.sync()?;
        let h2 = writer.file().chain_head()?.expect("a head after sync");
        assert!(h2.position() > h1.position());
        assert_eq!(h2.digest(), h1.digest());
        let report = writer.file().verify_chain(None, Some(h2))?;
        assert_eq!(report.records, 1);
        drop(writer);
        let reader = RegionOptOut::spec().open_reader(&after)?;
        assert_eq!(reader.file().chain_head()?, Some(h2));
        reader.file().verify_chain(None, None)?;
        reader.file().verify_chain(None, Some(h1))?;
        reader.file().verify_chain(None, Some(h2))?;
        Ok(())
    }
}

#[cfg(not(feature = "hash-chain"))]
#[test]
fn a_builtin_chain_needs_the_cargo_feature() {
    let spec = plain::Plain::spec()
        .with_hash_chain(HashChain::SHA256)
        .with_computed_schema_hash();
    let dir = tempfile::tempdir().expect("dir");
    assert!(matches!(
        VarlitFile::create(spec, dir.path().join("off")),
        Err(Error::HashChainFeatureDisabled)
    ));
}

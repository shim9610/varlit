use super::*;

/// A toy function for tests that need no feature: FNV-1a over the bytes,
/// spread over 32 bytes. Not a hash to use.
#[derive(Default)]
struct Toy {
    state: u64,
}

impl ChainHash for Toy {
    fn function_id(&self) -> u8 {
        CHAIN_FUNCTION_CUSTOM_FIRST
    }

    fn reset(&mut self) {
        self.state = 0xcbf2_9ce4_8422_2325;
    }

    fn update(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.state ^= u64::from(*byte);
            self.state = self.state.wrapping_mul(0x0100_0000_01b3);
        }
    }

    fn finish(&mut self) -> [u8; CHAIN_DIGEST_LEN] {
        let mut out = [0u8; CHAIN_DIGEST_LEN];
        for (at, word) in out.chunks_mut(8).enumerate() {
            word.copy_from_slice(&(self.state ^ at as u64).to_le_bytes());
        }
        out
    }
}

fn sample_link() -> LinkPayload {
    LinkPayload {
        function: CHAIN_FUNCTION_SHA256,
        keyed: true,
        link_index: 7,
        previous_link: Some(100),
        covered_start: 200,
        covered_end: 900,
        records: 42,
        head: [9; CHAIN_DIGEST_LEN],
    }
}

#[test]
fn a_link_round_trips_and_damage_is_refused() {
    let link = sample_link();
    let bytes = link.encode();
    assert_eq!(LinkPayload::decode(&bytes).unwrap(), link);
    let none = LinkPayload {
        previous_link: None,
        ..link
    };
    assert_eq!(LinkPayload::decode(&none.encode()).unwrap(), none);
    for (at, value) in [(0usize, b'X'), (4, 2), (7, 2), (80, 1), (87, 1)] {
        let mut damaged = bytes;
        damaged[at] = value;
        assert!(LinkPayload::decode(&damaged).is_err(), "byte {at}");
    }
    assert!(LinkPayload::decode(&bytes[..87]).is_err());
    let backwards = LinkPayload {
        covered_start: 901,
        ..link
    };
    assert!(LinkPayload::decode(&backwards.encode()).is_err());
}

#[test]
fn a_head_round_trips() {
    let head = head_of(&sample_link(), 900);
    assert_eq!(ChainHead::from_bytes(&head.to_bytes()).unwrap(), head);
    let mut bytes = head.to_bytes();
    bytes[0] = 0;
    assert!(ChainHead::from_bytes(&bytes).is_err());
}

#[test]
fn a_state_checks_the_link_it_wrote_and_refuses_any_other() {
    let mut hash = Toy::default();
    let start = genesis(&mut hash, b"MAGIC", 1, 77);
    let mut state = ChainState::at_genesis(start, 64);
    leaf_start(
        &mut hash,
        LeafFields {
            block_id: 1,
            block_version: 1,
            flags: 0,
            sequence: 3,
            payload_len: 2,
            uncompressed_len_hint: 0,
        },
    );
    hash.update(b"ab");
    let leaf = hash.finish();
    state.running = fold(&mut hash, &state.running, &leaf);
    state.records += 1;
    let link = state.link(&hash, 500);
    assert_eq!(link.head, state.running);
    assert_eq!(state.check_link(&hash, &link, 500), Ok(()));
    let mut wrong = link;
    wrong.head[0] ^= 1;
    assert_eq!(
        state.check_link(&hash, &wrong, 500),
        Err(ChainMismatchKind::Head)
    );
    assert_eq!(
        state.check_link(&hash, &link, 501),
        Err(ChainMismatchKind::Structure)
    );
    let mut keyed = link;
    keyed.keyed = true;
    assert_eq!(
        state.check_link(&hash, &keyed, 500),
        Err(ChainMismatchKind::Function)
    );
    let next = ChainState::after_link(&link, 500, 500 + 150);
    assert_eq!(next.next_link, 1);
    assert_eq!(next.previous_link, Some(500));
    assert_eq!(next.range_start, 650);
    assert_eq!(next.running, link.head);
}

#[test]
fn the_genesis_binds_the_format() {
    let mut hash = Toy::default();
    let base = genesis(&mut hash, b"MAGIC", 1, 77);
    assert_ne!(base, genesis(&mut hash, b"MAGID", 1, 77));
    assert_ne!(base, genesis(&mut hash, b"MAGIC", 2, 77));
    assert_ne!(base, genesis(&mut hash, b"MAGIC", 1, 78));
}

#[cfg(feature = "hash-chain")]
mod sha256 {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    #[test]
    fn sha256_matches_its_known_answer() {
        let mut hash = Sha256Chain::new();
        hash.reset();
        hash.update(b"abc");
        assert_eq!(
            hex(&hash.finish()),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn hmac_sha256_matches_rfc_4231() {
        // A key shorter than 32 bytes is the same key padded with zeros.
        let mut key = [0u8; 32];
        key[..20].fill(0x0b);
        let mut hash = HmacSha256Chain::new(&key);
        hash.update(b"Hi There");
        assert_eq!(
            hex(&hash.finish()),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
        let mut key = [0u8; 32];
        key[..4].copy_from_slice(b"Jefe");
        let mut hash = HmacSha256Chain::new(&key);
        hash.reset();
        hash.update(b"what do ya want ");
        hash.update(b"for nothing?");
        assert_eq!(
            hex(&hash.finish()),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        assert!(hash.keyed());
    }

    /// Pins the chain's construction: a change to the genesis, the leaf or
    /// the fold changes these and every chain already written.
    #[test]
    fn the_construction_is_pinned() {
        let mut hash = Sha256Chain::new();
        let start = genesis(&mut hash, b"VARLITKA", 1, 0x0102_0304_0506_0708);
        leaf_start(
            &mut hash,
            LeafFields {
                block_id: 1,
                block_version: 2,
                flags: 3,
                sequence: 4,
                payload_len: 5,
                uncompressed_len_hint: 6,
            },
        );
        hash.update(b"hello");
        let leaf = hash.finish();
        let running = fold(&mut hash, &start, &leaf);
        assert_eq!(hex(&start), PINNED[0]);
        assert_eq!(hex(&leaf), PINNED[1]);
        assert_eq!(hex(&running), PINNED[2]);
    }

    /// Computed independently (Python `hashlib`) from the construction in
    /// `docs/design/log-hash-chain.md`.
    const PINNED: [&str; 3] = [
        "61f0f43f8ddce509152cabcd30a501603938cf9b96b076fa45f036656ab84117",
        "47d7ad409959cb2958c1d3328f80c76d00dd2d1b7676cf3131ac0a52f1f8403d",
        "07337d136c585636322e0f8ce0a66aba27f633962c7a0327f0bc2d9cba7df915",
    ];
}

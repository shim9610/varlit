// What a commit of a chained log makes durable before its marker.

/// An application hash for the test below: a sum, not a secure hash.
#[derive(Default)]
struct SumChain(u64);

impl crate::ChainHash for SumChain {
    fn function_id(&self) -> u8 {
        200
    }
    fn reset(&mut self) {
        self.0 = 0;
    }
    fn update(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 = self.0.wrapping_mul(31).wrapping_add(u64::from(byte));
        }
    }
    fn finish(&mut self) -> [u8; 32] {
        let mut out = [0; 32];
        out[..8].copy_from_slice(&self.0.to_le_bytes());
        out
    }
}

/// The chain link is one of the records a marker commits. Written after the
/// barrier before the marker, it was pending together with the marker, and a
/// power loss that kept the marker and lost the link left a file every open
/// refused.
#[test]
fn a_chain_link_is_durable_before_the_marker_that_commits_it() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("chained.varlit");
    let spec = replace_test_spec()
        .with_commit_policy(CommitPolicy::TransactionMarker(
            crate::TransactionMarkerMode::Explicit,
        ))
        .with_hash_chain(crate::HashChain::custom(200))
        .with_computed_schema_hash();
    let mut writer = VarlitFile::create(spec, &path)?;
    writer.set_chain_hash(Box::new(SumChain::default()))?;
    for value in 0..3 {
        writer.push(&ReplaceTestBlock { value })?;
        crate::durability::take_synced_lengths();
        writer.commit_durable()?;
        let synced = crate::durability::take_synced_lengths();
        let marker = all_entries!(writer)
            .into_iter()
            .rfind(|entry| entry.block_id == COMMIT_BLOCK_ID)
            .expect("the commit's marker")
            .record_offset;
        assert!(
            synced.first().is_some_and(|&len| len == marker),
            "the first barrier covers everything before the marker at {marker}: {synced:?}",
        );
    }
    assert_eq!(writer.verify_chain(None, None)?.links, 3);
    Ok(())
}

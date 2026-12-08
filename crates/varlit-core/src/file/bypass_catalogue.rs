// Test-only catalogue of writer paths that bypass the mutation permit.

// Included by `file.rs`, whose module it shares.

/// Unit tests for private witness construction and refused reservations.
#[cfg(test)]
mod bypass_catalogue {
    use super::*;

    /// A directory over an empty file. The token tests never produce an entry,
    /// so what backs it never has to hold a record.
    fn empty_index() -> (tempfile::TempDir, ResidentIndex) {
        let directory = tempfile::tempdir().expect("temp dir");
        let path = directory.path().join("empty.varlit");
        std::fs::write(&path, b"").expect("create");
        let snapshot = SnapshotFile::new(File::open(&path).expect("open")).expect("snapshot");
        let spec = FormatSpec::new(
            b"VSBYPS",
            1,
            Endian::Little,
            0,
            IndexPolicy::ScanOnOpen,
            IntegrityPolicy::None,
            RecoveryPolicy::Strict,
            ManifestPolicy::None,
            &[],
        );
        let index = ResidentIndex::empty(snapshot, spec);
        (directory, index)
    }

    /// The legitimate route still works, and still costs the reservation: the
    /// only producer of the token is the fallible half of the append.
    #[test]
    fn the_checked_route_still_produces_the_reservation_it_should() {
        let (_directory, mut index) = empty_index();
        let slot = index.reserve(|| Ok(64)).expect("reservation");
        index.install(slot, &sample_index_entry());
        assert_eq!(index.len(), 1);
    }

    /// And a charge that refuses yields no token at all, so the append that
    /// would have followed it cannot be spelled.
    #[test]
    fn a_refused_charge_yields_no_reservation() {
        let (_directory, mut index) = empty_index();
        assert!(
            index
                .reserve(|| Err(Error::AllocationFailed {
                    resource: "record index",
                    requested: 1,
                }))
                .is_err()
        );
        assert!(index.is_empty());
    }

    fn sample_index_entry() -> RecordIndexEntry {
        RecordIndexEntry {
            block_id: 1,
            block_version: 1,
            flags: 0,
            sequence: 1,
            record_offset: 0,
            payload_offset: 0,
            payload_len: 0,
            checksum: 0,
            uncompressed_len_hint: 0,
            footer_offset: None,
            prev_same_block_offset: None,
            prev_same_key_offset: None,
            mutable_flags: 0,
            committed: true,
        }
    }
}

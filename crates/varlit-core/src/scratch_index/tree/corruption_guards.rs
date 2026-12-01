// Tests that corrupted pages are refused.

// Included by `tree.rs`, whose module it shares.

#[cfg(test)]
mod corruption_guards {
    use super::*;
    #[test]
    fn key_extent_overflow_returns_an_allocation_error_before_io() {
        let file = Arc::new(tempfile::tempfile().unwrap());
        let reader = Reader::new(file, 0, usize::MAX, 1024);
        let key = Key {
            offset: 0,
            len: usize::MAX,
            prefix: [0; 16],
            decoded: None,
        };
        assert!(matches!(
            reader.long_key(&key),
            Err(ScratchError::Io(error)) if error.kind() == std::io::ErrorKind::OutOfMemory
        ));
        assert_eq!(reader.key_reads.get(), 0);
    }
    fn page(height: u8, child: Root) -> [u8; PAGE] {
        let mut bytes = [0; PAGE];
        bytes[..8].copy_from_slice(MAGIC);
        bytes[8] = height;
        let count: u16 = if height == 0 { 1 } else { 2 };
        bytes[10..12].copy_from_slice(&count.to_le_bytes());
        for i in 0..count as usize {
            let at = HEADER + i * entry_size(PageFormat::Append, height);
            bytes[at + 8..at + 12].copy_from_slice(&8u32.to_le_bytes());
            bytes[at + 12..at + 20].copy_from_slice(&((i + 1) as u64).to_be_bytes());
            if height != 0 {
                bytes[at + 28..at + 36].copy_from_slice(&child.offset.to_le_bytes());
                bytes[at + 36..at + 44].copy_from_slice(&child.count.to_le_bytes());
            }
        }
        let checksum = crc32fast::hash(&bytes);
        bytes[16..20].copy_from_slice(&checksum.to_le_bytes());
        bytes
    }
    fn image(height: u8) -> (Arc<File>, Root) {
        let file = Arc::new(tempfile::tempfile().unwrap());
        file.set_len(PAGE as u64).unwrap();
        let mut root = Root::default();
        for level in 0..=height {
            let bytes = page(level, root);
            let offset = file.metadata().unwrap().len();
            write_at(&file, offset, &bytes).unwrap();
            root = Root {
                birth: 0,
                offset,
                count: if level == 0 { 1 } else { root.count * 2 },
            };
        }
        (file, root)
    }
    #[test]
    fn hostile_child_with_short_reads_io_errors_and_allocation_refusal_recovers() {
        use std::io::ErrorKind;
        let (file, root) = image(1);
        let valid = page(0, Root::default());
        let mut hostile = valid;
        hostile[8] = 255;
        hostile[16..20].fill(0);
        let crc = crc32fast::hash(&hostile);
        hostile[16..20].copy_from_slice(&crc.to_le_bytes());
        let end = file.metadata().unwrap().len();
        let mut trials = 0;
        let mut io_errors = 0;
        let mut allocation_errors = 0;
        for verify_metadata in [true, false] {
            for chunk in [31, 4096] {
                // Fail before reading, inside the root, and inside the bad child;
                // MAX lets the CRC-valid hostile shape itself cause rejection.
                let root_calls = PAGE.div_ceil(chunk);
                for fail_at in [1, 2, root_calls + 2, usize::MAX] {
                    for kind in [ErrorKind::UnexpectedEof, ErrorKind::PermissionDenied] {
                        for allocation in [1, 2, 3, 4, usize::MAX] {
                            write_at(&file, PAGE as u64, &hostile).unwrap();
                            let read = Reader::new(file.clone(), end, 4096, 8192)
                                .with_metadata_verification(verify_metadata);
                            let (result, calls) = with_read_fault(chunk, fail_at, kind, || {
                                crate::pib_probe::with_allocation_refusal(allocation, || {
                                    read.get(root, &1u64.to_be_bytes())
                                })
                            });
                            assert!(result.is_err(), "hostile child accepted");
                            // A native syscall may return LESS than the supplied chunk
                            // (Miri exercises this). Each non-interrupted success
                            // advances at least one byte; at most one terminal error.
                            assert!(calls <= 2 * PAGE + 1, "unbounded read work: {calls}");
                            if let Err(ScratchError::Io(error)) = &result {
                                io_errors += usize::from(error.kind() == kind);
                                allocation_errors +=
                                    usize::from(error.kind() == ErrorKind::OutOfMemory);
                            }
                            // Repair only the rejected child. Retry on the SAME
                            // reader, including any partially warmed root cache.
                            write_at(&file, PAGE as u64, &valid).unwrap();
                            assert!(read.get(root, &1u64.to_be_bytes()).unwrap().is_some());
                            let cache = read.cache.borrow();
                            assert!(cache.pages.values().all(Option::is_some));
                            assert!(cache.keys.values().all(Option::is_some));
                            assert!(cache.bytes <= read.budget);
                            drop(cache);
                            drop(read);
                            assert_eq!(Arc::strong_count(&file), 1);
                            trials += 1;
                        }
                    }
                }
            }
        }
        assert!(io_errors > 0 && allocation_errors > 0);
        assert_eq!(trials, 160);
        println!(
            "COMPOUND_READ trials={trials} retries={trials} bounded=true strict_and_trusted=true"
        );
    }

    #[test]
    fn duplicated_subtrees_stop_before_repeated_leaf_delivery() {
        for height in [4, 8, 12] {
            let (file, root) = image(height);
            let bytes = file.metadata().unwrap().len();
            let read = Reader::new(file, bytes, 4096, 1024 * 1024);
            assert!(read.get(root, &1u64.to_be_bytes()).unwrap().is_some());
            let mut visits = 0;
            let result = read.visit(root, &mut |_, _| {
                visits += 1;
                Ok(())
            });
            assert!(
                result.is_err(),
                "shared child must not masquerade as a second subtree"
            );
            assert!(visits <= 1, "repeated leaf reached the visitor");
            assert!(
                read.get(root, &1u64.to_be_bytes()).unwrap().is_some(),
                "failure left a cache lease detached"
            );
        }
    }
    #[test]
    fn direct_cycles_are_rejected_by_lookup_and_visit() {
        let (file, mut root) = image(1);
        let bytes = page(1, root);
        write_at(&file, root.offset, &bytes).unwrap();
        root.count *= 2;
        let read = Reader::new(
            file.clone(),
            file.metadata().unwrap().len(),
            4096,
            1024 * 1024,
        );
        assert!(read.get(root, &1u64.to_be_bytes()).is_err());
        assert!(read.visit(root, &mut |_, _| Ok(())).is_err());
    }
    #[test]
    fn checksummed_hostile_heights_and_counts_terminate() {
        let mut cases = 0;
        for verify_metadata in [true, false] {
            for height in 1..=u8::MAX {
                for count in [1, u64::MAX / 2, u64::MAX] {
                    let file = Arc::new(tempfile::tempfile().unwrap());
                    let root = Root {
                        birth: 0,
                        offset: PAGE as u64,
                        count,
                    };
                    // Self-references with freshly recomputed, valid CRCs.
                    write_at(&file, root.offset, &page(height, root)).unwrap();
                    let read = Reader::new(file, 2 * PAGE as u64, 4096, 0)
                        .with_metadata_verification(verify_metadata);
                    assert!(read.get(root, &1u64.to_be_bytes()).is_err());
                    let mut delivered = 0;
                    assert!(
                        read.visit(root, &mut |_, _| {
                            delivered += 1;
                            Ok(())
                        })
                        .is_err()
                    );
                    assert_eq!(delivered, 0);
                    cases += 1;
                }
            }
            // Valid, backward child extents reach the height check (cycles above
            // can be rejected earlier by the extent/shape checks).
            for height in 2..=31 {
                let (file, leaf) = image(0);
                let root = Root {
                    birth: 0,
                    offset: 2 * PAGE as u64,
                    count: 2,
                };
                write_at(&file, root.offset, &page(height, leaf)).unwrap();
                let read = Reader::new(file, 3 * PAGE as u64, 4096, 0)
                    .with_metadata_verification(verify_metadata);
                assert!(read.get(root, &1u64.to_be_bytes()).is_err());
                assert!(
                    read.page_reads.get() >= 2,
                    "child height check was not reached"
                );
                let mut delivered = 0;
                assert!(
                    read.visit(root, &mut |_, _| {
                        delivered += 1;
                        Ok(())
                    })
                    .is_err()
                );
                assert_eq!(delivered, 0);
                cases += 1;
            }
        }
        println!("HOSTILE_INDEX valid_crc_cases={cases} delivered=0");
    }

    #[test]
    fn child_keys_cannot_overlap_the_next_separator() {
        for long in [false, true] {
            let file = Arc::new(tempfile::tempfile().unwrap());
            file.set_len(PAGE as u64).unwrap();
            let values: BTreeMap<_, _> = (0..150u64)
                .map(|n| {
                    let mut key = if long { vec![b'x'; 32] } else { Vec::new() };
                    key.extend_from_slice(&n.to_be_bytes());
                    (key, [0; LATEST_LEN])
                })
                .collect();
            let initial = Reader::new(file.clone(), PAGE as u64, 4096, 1024 * 1024);
            let root = apply(&file, &initial, Root::default(), &values).unwrap();
            let end = file.metadata().unwrap().len();
            let clean = Reader::new(file.clone(), end, 4096, 1024 * 1024);
            let parent = clean.node(root).unwrap();
            assert_eq!(parent.height, 1);
            let child = parent.entries[0].child();
            let next = &parent.entries[1].key;
            let mut bytes = [0; PAGE];
            read_at(&file, child.offset, &mut bytes).unwrap();
            let count = u16::from_le_bytes(bytes[10..12].try_into().unwrap()) as usize;
            let at = HEADER + (count - 1) * LEAF_ENTRY;
            bytes[at..at + 8].copy_from_slice(&next.offset.to_le_bytes());
            bytes[at + 8..at + 12].copy_from_slice(&(next.len as u32).to_le_bytes());
            bytes[at + 12..at + 28].copy_from_slice(&next.prefix);
            bytes[16..20].fill(0);
            let crc = crc32fast::hash(&bytes);
            bytes[16..20].copy_from_slice(&crc.to_le_bytes());
            write_at(&file, child.offset, &bytes).unwrap();
            let damaged = Reader::new(file, end, 4096, 1024 * 1024);
            // The leaf is locally sorted and CRC-valid; only its inherited
            // exclusive upper bound reveals this cross-page inconsistency.
            assert!(damaged.node(child).is_ok());
            let mut visits = 0;
            assert!(
                damaged
                    .visit(root, &mut |_, _| {
                        visits += 1;
                        Ok(())
                    })
                    .is_err()
            );
            assert_eq!(visits, 0);
        }
    }
    #[test]
    fn old_and_rewritten_roots_visit_each_key_once_with_tiny_caches() {
        let file = Arc::new(tempfile::tempfile().unwrap());
        file.set_len(PAGE as u64).unwrap();
        let values: BTreeMap<_, _> = (0..350u64)
            .map(|n| (n.to_be_bytes().to_vec(), [0; LATEST_LEN]))
            .collect();
        let initial = Reader::new(file.clone(), PAGE as u64, 4096, 1024);
        let old = apply(&file, &initial, Root::default(), &values).unwrap();
        let pinned = Reader::new(file.clone(), file.metadata().unwrap().len(), 4096, 1024);
        let changes = BTreeMap::from([(125u64.to_be_bytes().to_vec(), [1; LATEST_LEN])]);
        let new = apply(&file, &pinned, old, &changes).unwrap();
        let current = Reader::new(file.clone(), file.metadata().unwrap().len(), 4096, 1024);
        let node = current.node(new).unwrap();
        assert!(
            node.entries
                .windows(2)
                .any(|p| p[0].child().offset > p[1].child().offset)
        );
        drop(node);
        for (read, root) in [(&pinned, old), (&current, new)] {
            let mut count = 0u64;
            read.visit(root, &mut |key, _| {
                assert_eq!(key.as_slice(), count.to_be_bytes());
                count += 1;
                Ok(())
            })
            .unwrap();
            assert_eq!(count, 350);
            let failed = read.visit(root, &mut |_, _| {
                Err(std::io::Error::from(std::io::ErrorKind::OutOfMemory).into())
            });
            assert!(failed.is_err());
            assert!(read.get(root, &125u64.to_be_bytes()).unwrap().is_some());
        }
    }
}

// Unit tests of the resident index.

// Included by `native_directory.rs`, whose module it shares.

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn boundary_certificates_do_not_publish_reservations_and_truncate_exactly() -> Result<()> {
        let mut proof = BoundaryProof::new(100, 2048);
        for at in [100u64, 180, 260] {
            proof.note(at, at + 80)?;
        }
        proof.rows.push(340u64.to_le_bytes())?;
        for at in 0..500 {
            assert_eq!(proof.contains(at)?, [100, 180, 260].contains(&at));
        }
        proof.publish_reserved(340, 420);
        for at in 0..500 {
            assert_eq!(proof.contains(at)?, [100, 180, 260, 340].contains(&at));
        }
        proof.truncate_to(260)?;
        for at in 0..500 {
            assert_eq!(proof.contains(at)?, [100, 180].contains(&at));
        }
        assert_eq!((proof.next, proof.prefix_rows), (260, 2));
        Ok(())
    }
    #[test]
    fn appended_suffix_does_not_claim_an_unscanned_gap() -> Result<()> {
        let mut proof = BoundaryProof::new(100, 2048);
        proof.note(100, 180)?;
        proof.rows.push(500u64.to_le_bytes())?;
        proof.publish_reserved(500, 580);
        for at in 0..600 {
            assert_eq!(proof.contains(at)?, [100, 500].contains(&at));
        }
        assert_eq!(
            (proof.next, proof.prefix_rows, proof.verified_rows),
            (180, 1, 2)
        );
        Ok(())
    }
    #[test]
    fn resident_rows_keep_the_boundary_working_set_within_the_same_allowance() -> Result<()> {
        // A scaled version of 131,072 data rows plus final internal rows at
        // the ordinary 2-MiB boundary. Padding must not evict this working set.
        let spec = FormatSpec::builder()
            .magic(b"VROWWORK")
            .build()?
            .with_resource_limits(crate::ReadLimits::STANDARD.with_max_index_bytes(2048));
        let snapshot = SnapshotFile::new(tempfile::tempfile()?)?;
        let mut index = ResidentIndex::empty(snapshot, spec);
        let mut entry = super::super::read_index_entry_payload(&[0; 73], 3);
        let mut expected = Vec::new();
        for i in 0..130u64 {
            entry.record_offset = 100 + i * 80 + i % 3;
            entry.block_id = if i < 128 {
                7
            } else {
                super::super::SEGMENT_BLOCK_ID
            };
            entry.committed = i % 2 == 0;
            expected.push(encode(&entry));
            let slot = index.reserve(|| Ok(0))?;
            index.install(slot, &entry);
        }
        for row in expected {
            let offset = u64::from_le_bytes(row[..8].try_into().unwrap());
            // No I/O populates the read cache first: all rows must still be
            // present in the original bounded buffer, including their fields.
            assert_eq!(
                index.slots.cached_floor(offset, |row| {
                    u64::from_le_bytes(row[..8].try_into().unwrap())
                }),
                Some(row)
            );
        }
        Ok(())
    }

    #[test]
    fn compact_and_fallback_rewrite_rows_preserve_exact_membership_and_fields() -> Result<()> {
        for budget in [256, 65536] {
            let spec = FormatSpec::builder()
                .magic(b"VCMPTROW")
                .build()?
                .with_resource_limits(crate::ReadLimits::STANDARD.with_max_index_bytes(budget));
            let mut rows = RewriteRows::with_page_rows(rewrite_buffer_bytes(spec), 16);
            let mut expected = Vec::new();
            let mut offset = 100u64;
            for i in 0..128u64 {
                offset += 64 + i * 37 % 271;
                let mut row = [0; 62];
                row[..4].copy_from_slice(&(i as u32 % 3 + 1).to_le_bytes());
                row[16..24].copy_from_slice(&offset.to_le_bytes());
                row[56] = (i % 2) as u8;
                expected.push(RewrittenRows::project(&row));
                rows.push(row)?;
            }
            let rows = RewrittenRows::new(rows, spec);
            assert_eq!(matches!(rows, RewrittenRows::Compact(_)), budget == 65536);
            for (i, expected) in expected.iter().enumerate().rev() {
                let offset = u64::from_le_bytes(expected[..8].try_into().unwrap());
                assert_eq!(rows.get(i)?, Some(*expected));
                assert!(rows.contains(offset)?);
                assert!(!rows.contains(offset + 1)?);
                assert!(!rows.contains(offset - 1)?);
            }
            assert_eq!(rows.get(128)?, None);
        }
        Ok(())
    }

    #[test]
    fn rewritten_membership_hints_preserve_gaps_and_truncated_prefixes() -> Result<()> {
        for budget in [256, 65536] {
            let spec = FormatSpec::builder()
                .magic(b"VRWHINTS")
                .build()?
                .with_resource_limits(crate::ReadLimits::STANDARD.with_max_index_bytes(budget));
            let mut rows = RewriteRows::new(rewrite_buffer_bytes(spec));
            let mut offsets = Vec::new();
            let mut offset = 100u64;
            for i in 0..129u64 {
                offset += 64 + i * 37 % 271 + if i == 64 { 4096 } else { 0 };
                let mut row = [0; 62];
                row[..4].copy_from_slice(&7u32.to_le_bytes());
                row[16..24].copy_from_slice(&offset.to_le_bytes());
                rows.push(row)?;
                offsets.push(offset);
            }
            let file = tempfile::tempfile()?;
            file.set_len(offset + 64)?;
            let snapshot = SnapshotFile::new(file)?;
            let mut index = ResidentIndex::from_rewrite_rows(rows, None, snapshot, spec);
            for retained in [129, 65, 17, 1, 0] {
                index.truncate(retained);
                for probe in 0..129 {
                    let at = offsets[probe * 73 % 129];
                    for wanted in [at - 1, at, at + 1] {
                        assert_eq!(
                            index.has_verified_boundary(wanted)?,
                            offsets[..retained].binary_search(&wanted).is_ok(),
                            "budget={budget}, retained={retained}, wanted={wanted}"
                        );
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn uniform_prefix_never_authorizes_unobserved_or_truncated_offsets() {
        for break_at in 1..24 {
            let mut run = UniformPrefix {
                first_row: 7,
                count: 1,
                start: 100,
                step: 0,
                last: 100,
                closed: false,
            };
            let mut observed = vec![100u64];
            for n in 1..32 {
                let step = if n < break_at { 72 } else { 64 + n as u64 % 7 };
                let offset = observed.last().unwrap() + step;
                observed.push(offset);
                run.push(7 + n, offset);
                for probe in 0..=offset + 1 {
                    if run.contains(probe) {
                        assert!(observed.contains(&probe));
                    }
                }
            }
            for retained in (0..=32).rev() {
                run.truncate(7 + retained);
                for probe in 0..2400 {
                    if run.contains(probe) {
                        assert!(observed[..retained].contains(&probe));
                    }
                }
            }
            run.push(7, 8192);
            run.push(8, 9000);
            assert!(run.contains(8192) && run.contains(9000));
            assert!(!run.contains(8500));
        }
    }

    #[test]
    fn adopted_prefix_and_append_tail_rollback_independently() -> Result<()> {
        let spec = FormatSpec::builder()
            .magic(b"VROWTEST")
            .build()?
            .with_resource_limits(crate::ReadLimits::STANDARD.with_max_index_bytes(256));
        let snapshot = SnapshotFile::new(tempfile::tempfile()?)?;
        let mut packed = RewriteRows::new(128);
        for i in 0..300u64 {
            let mut row = [0; 62];
            row[..4].copy_from_slice(&(i as u32 + 1).to_le_bytes());
            row[16..24].copy_from_slice(&(100 + i * 80).to_le_bytes());
            packed.push(row)?;
        }
        let mut index = ResidentIndex::from_rewrite_rows(packed, None, snapshot, spec);
        let entry = super::super::read_index_entry_payload(&[0; 73], 3);
        let result = index.extend((0..30).map(|i| {
            if i == 29 {
                return Err(Error::UnexpectedEof);
            }
            Ok(entry.clone())
        }));
        assert!(result.is_err());
        assert_eq!(index.len(), 300);
        assert_eq!(index.block_id_at(299), Some(300));
        index.truncate(150);
        let mut appended = entry;
        appended.block_id = 999;
        appended.record_offset = 98765;
        let slot = index.reserve(|| Ok(0))?;
        index.install(slot, &appended);
        assert_eq!(index.len(), 151);
        assert_eq!(index.block_id_at(149), Some(150));
        assert_eq!(index.block_id_at(150), Some(999));
        assert_eq!(index.block_id_at(151), None);
        Ok(())
    }
}

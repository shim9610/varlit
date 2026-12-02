// Tests of read limits and matrix tile settings.

// Included by `format.rs`, whose module it shares.

#[cfg(test)]
mod read_limit_tests {
    use super::*;

    #[test]
    fn scalar_meet_never_promotes_missing_to_trust() {
        use ReadLimit::{Finite, Missing, TrustedUnbounded};

        assert_eq!(Finite(9).meet(Finite(4)), Finite(4));
        assert_eq!(Finite(0).meet(TrustedUnbounded), Finite(0));
        assert_eq!(Missing.meet(Finite(7)), Finite(7));
        assert_eq!(Missing.meet(TrustedUnbounded), Missing);
        assert_eq!(TrustedUnbounded.meet(Missing), Missing);
        assert_eq!(TrustedUnbounded.meet(TrustedUnbounded), TrustedUnbounded);
    }

    #[test]
    fn runtime_limits_only_tighten_finite_declarations() {
        let declared = ReadLimits::finite_all(100)
            .with_max_file_len(50)
            .with_max_records(0);
        let runtime = ReadLimits::trusted_unbounded()
            .with_max_file_len(75)
            .with_max_records(10);
        let effective = declared.tighten(runtime);

        assert_eq!(effective.max_file_len, ReadLimit::Finite(50));
        assert_eq!(effective.max_records, ReadLimit::Finite(0));
        assert!(!effective.is_trusted_api);
    }

    #[test]
    fn missing_fields_resolve_from_standard_policy() {
        let resolved = ReadLimits::missing()
            .with_max_record_payload_len(7)
            .resolve();

        assert_eq!(resolved.max_record_payload_len, ReadLimit::Finite(7));
        assert_eq!(resolved.max_file_len, ReadLimit::Finite(u64::MAX));
        assert_eq!(resolved.max_scan_bytes, ReadLimit::Finite(u64::MAX));
        assert_eq!(resolved.max_records, ReadLimit::Finite(u64::MAX));
        assert_eq!(resolved.max_segments, ReadLimit::Finite(u64::MAX));
        assert_eq!(
            resolved.max_index_bytes,
            ReadLimit::Finite(1024 * 1024 * 1024)
        );
        assert_eq!(
            resolved.max_keyed_tail_bytes,
            ReadLimit::Finite(256 * 1024 * 1024)
        );
        assert_eq!(
            resolved.max_logical_payload_len,
            ReadLimits::STANDARD.max_logical_payload_len
        );
    }

    #[test]
    fn resource_overlay_can_raise_or_lower_format_defaults() {
        let spec = FormatSpec::new(
            b"LIMITS",
            1,
            Endian::Little,
            0,
            IndexPolicy::ScanOnOpen,
            IntegrityPolicy::None,
            RecoveryPolicy::Strict,
            ManifestPolicy::None,
            &[],
        )
        .with_resource_defaults(
            ReadLimits::missing()
                .with_max_record_payload_len(10)
                .with_max_materialized_bytes(100),
        );

        let raised =
            spec.with_resource_limits(ReadLimits::missing().with_max_record_payload_len(20));
        assert_eq!(
            raised.read_limits.max_record_payload_len,
            ReadLimit::Finite(20)
        );
        assert_eq!(
            raised.read_limits.max_materialized_bytes,
            ReadLimit::Finite(100)
        );

        let lowered =
            spec.with_resource_limits(ReadLimits::missing().with_max_record_payload_len(5));
        assert_eq!(
            lowered.read_limits.max_record_payload_len,
            ReadLimit::Finite(5)
        );

        let tightened =
            spec.tighten_read_limits(ReadLimits::missing().with_max_record_payload_len(20));
        assert_eq!(
            tightened.read_limits.max_record_payload_len,
            ReadLimit::Finite(10)
        );
    }

    #[test]
    fn ordinary_and_trusted_resolution_are_distinct() {
        let missing = ReadLimits::missing();
        assert!(matches!(
            missing.require(ReadLimitKey::FileLen),
            Err(Error::MissingResourceLimit { .. })
        ));

        let trusted = ReadLimits::trusted_unbounded();
        assert!(matches!(
            trusted.require(ReadLimitKey::FileLen),
            Err(Error::TrustedUnboundedRequiresExplicitApi { .. })
        ));
        assert_eq!(
            trusted
                .authorize_trusted_api()
                .require(ReadLimitKey::FileLen)
                .unwrap(),
            None
        );

        let bounded = trusted.with_max_file_len(3).authorize_trusted_api();
        assert!(bounded.check(ReadLimitKey::FileLen, 3).is_ok());
        assert!(matches!(
            bounded.check(ReadLimitKey::FileLen, 4),
            Err(Error::LimitExceeded { limit: 3, .. })
        ));
    }

    #[test]
    fn untrusted_preset_is_finite_in_every_aggregate_dimension() {
        let limits = ReadLimits::untrusted();
        for (name, limit) in [
            ("file length", limits.max_file_len),
            ("record count", limits.max_records),
            ("index bytes", limits.max_index_bytes),
            ("scan bytes", limits.max_scan_bytes),
            ("segment count", limits.max_segments),
        ] {
            match limit {
                ReadLimit::Finite(value) => {
                    assert!(value < u64::MAX, "{name} must have a real finite bound");
                }
                other => panic!("{name} must be finite, got {other:?}"),
            }
        }
        assert_eq!(
            limits.max_record_payload_len,
            ReadLimits::STANDARD.max_record_payload_len
        );
        assert_eq!(
            limits.max_materialized_bytes,
            ReadLimits::STANDARD.max_materialized_bytes
        );
    }

    #[test]
    fn read_limits_do_not_change_schema_hash() {
        let base = FormatSpec::new(
            b"LIMITS",
            1,
            Endian::Little,
            0,
            IndexPolicy::ScanOnOpen,
            IntegrityPolicy::None,
            RecoveryPolicy::Strict,
            ManifestPolicy::None,
            &[],
        );
        let bounded = base.with_read_limits(ReadLimits::finite_all(1));
        assert_eq!(base.computed_schema_hash(), bounded.computed_schema_hash());
    }
}

#[cfg(test)]
mod matrix_tile_tests {
    use super::*;

    #[test]
    fn the_default_tile_fills_about_64_kib_nearly_square() {
        // 1 KiB cells (+4 checksum bytes): 63 fit, so 32 cells as 4 x 8.
        assert_eq!(matrix_default_tile(1024), [4, 8]);
        // 4-byte cells: 8192 fit, 64 x 128.
        assert_eq!(matrix_default_tile(4), [64, 128]);
        // A cell larger than the target still gets a tile of one.
        assert_eq!(matrix_default_tile(1 << 20), [1, 1]);
        for stride in [1u64, 3, 8, 100, 1000, 4096, 65_532, 65_533] {
            let [rows, cols] = matrix_default_tile(stride);
            let cells = rows * cols;
            assert!(cells.is_power_of_two() && rows <= cols, "stride {stride}");
            assert!(cells == 1 || cells * (stride + 4) <= MATRIX_DEFAULT_TILE_BYTES);
            assert!(
                cells * 2 * (stride + 4) > MATRIX_DEFAULT_TILE_BYTES,
                "stride {stride}"
            );
        }
    }

    #[test]
    fn a_declared_tile_is_used_and_zero_means_default() {
        let mut block = MatrixBlockDescriptor {
            block_id: 1,
            dimensions: ["r", "c"],
            category: "data",
            slot_stride: 8,
            tile: [0, 0],
        };
        assert_eq!(block.effective_tile(), matrix_default_tile(8));
        block.tile = [16, 2];
        assert_eq!(block.effective_tile(), [16, 2]);
    }
}

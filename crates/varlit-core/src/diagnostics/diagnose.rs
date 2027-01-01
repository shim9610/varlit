// Diagnosing specs and files, and classifying errors with hints.

// Included by `diagnostics.rs`, whose module it shares.

/// Checks a format declaration without touching a file: validation, registered
/// blocks, schema hash pinning and the compression feature the format needs.
pub fn diagnose_spec(spec: FormatSpec) -> FormatDiagnostics {
    let mut report = FormatDiagnostics::new("format spec", spec);
    match spec.validate() {
        Ok(()) => report.push(Diagnostic::info(
            DiagnosticDomain::FormatDefinition,
            "format.spec.valid",
            "format spec validation passed",
        )),
        Err(error) => {
            let (domain, hint) = classify_error_with_hint(&error);
            report.push(
                Diagnostic::error(domain, "format.spec.invalid", error.to_string()).with_hint(hint),
            );
            return report;
        }
    }

    if spec.blocks.is_empty() && spec.matrix_blocks.is_empty() {
        report.push(
            Diagnostic::warning(
                DiagnosticDomain::FormatDefinition,
                "format.blocks.empty",
                "format has no registered user blocks",
            )
            .with_hint("register at least one fixed, variable, or matrix block"),
        );
    }

    if spec.schema_hash == 0 {
        report.push(
            Diagnostic::warning(
                DiagnosticDomain::FormatDefinition,
                "format.schema_hash.unpinned",
                "schema_hash is 0, so header-level schema pinning is disabled",
            )
            .with_hint(
                "use schema_hash: computed; or pin computed_schema_hash() before stable files",
            ),
        );
    } else if spec.schema_hash != spec.declared_schema_hash() {
        report.push(
            Diagnostic::warning(
                DiagnosticDomain::FormatDefinition,
                "format.schema_hash.literal_mismatch",
                "pinned schema_hash differs from computed_schema_hash()",
            )
            .with_hint("this is allowed except for format-contract compression, but check that the pinned value is intentional"),
        );
    }

    if uses_zstd_compression(spec) && !cfg!(feature = "compression-zstd") {
        report.push(
            Diagnostic::error(
                DiagnosticDomain::FeatureGate,
                "feature.compression_zstd.disabled",
                "format can write zstd-compressed records but compression-zstd is not enabled",
            )
            .with_hint("enable the varlit/compression-zstd feature or disable compression"),
        );
    }

    report.push(Diagnostic::info(
        DiagnosticDomain::FormatDefinition,
        "format.schema_hash.computed",
        format!(
            "computed schema hash is {:#018x}",
            spec.computed_schema_hash()
        ),
    ));
    report
}

/// Runs [`diagnose_spec`] and, if it reports no error, opens `path` read-only and
/// reports on the writer lock, the records' payloads, the embedded manifest and the
/// matrix metadata. Decodes no application type.
pub fn diagnose_file<P: AsRef<Path>>(spec: FormatSpec, path: P) -> FormatDiagnostics {
    let path = path.as_ref();
    let mut report = diagnose_spec(spec);
    report.subject = format!("file {}", path.display());
    if !report.passed() {
        return report;
    }
    // `diagnose_spec` above reports on the format *as declared*; everything
    // below reads a real file, so it must use the policy a real read would.
    // `VarlitFile::open_readonly` resolves internally and the handle it returns
    // carries the resolved spec, but the local one did not: the record loop
    // charged payloads against unresolved limits, so a format that declares no
    // `limits { }` block reported `MissingResourceLimit` for every record of a
    // healthy file while `open_reader` on the same format succeeded. Resolve
    // once, here, exactly as `FormatSpec::open_reader` does.
    let spec = spec.ordinary_read();

    match VarlitFile::inspect_writer_lock(path) {
        Ok(Some(lock)) => report.push(
            Diagnostic::warning(
                DiagnosticDomain::Environment,
                "file.writer_lock.present",
                format!("writer lock is present for process {:?}", lock.process_id),
            )
            .with_hint("snapshot reads may still work, but writes should wait for or explicitly handle the lock"),
        ),
        Ok(None) => {}
        Err(error) => {
            let (domain, hint) = classify_error_with_hint(&error);
            report.push(
                Diagnostic::warning(domain, "file.writer_lock.inspect_failed", error.to_string())
                    .with_hint(hint),
            );
        }
    }

    let file = match VarlitFile::open_readonly(spec, path) {
        Ok(file) => file,
        Err(error) => {
            let (domain, hint) = classify_error_with_hint(&error);
            report.push(
                Diagnostic::error(domain, "file.open_readonly.failed", error.to_string())
                    .with_hint(hint),
            );
            diagnose_log_region_refusal(&mut report, spec, &error);
            return report;
        }
    };

    // Tiled matrix storage allocates what it writes and uses no sparse files,
    // allocation maps or range removal, so there is no storage capability to
    // warn about.

    report.push(Diagnostic::info(
        DiagnosticDomain::FileData,
        "file.open_readonly.ok",
        "file opened with the supplied format spec",
    ));

    // A file with a shared log region keeps its log records in the region:
    // the walk below is a walk of the region's stream up to its published
    // end, and the area is reported first so a reader of the report knows
    // which log it describes.
    let regions = match file.log_region_states() {
        Ok(regions) => regions,
        Err(error) => {
            // The open read the same area; it can only differ if the file
            // changed under the inspection.
            push_log_region_refusal(&mut report, &error);
            return report;
        }
    };
    let regions = regions.as_ref().map(|regions| regions.all()).unwrap_or(&[]);
    let region = regions.first();
    for (index, each) in regions.iter().enumerate() {
        report.push(log_region_report(each, index, spec));
    }

    let records = match file.record_entries() {
        Ok(records) => records,
        Err(error) => {
            let (domain, hint) = classify_error_with_hint(&error);
            report.push(
                Diagnostic::error(domain, "file.index_entries.refused", error.to_string())
                    .with_hint(hint),
            );
            return report;
        }
    };
    let mut scanned = 0usize;
    // Per log region: the records walked, where the newest starts, its
    // sequence and where it ends, to hold each region's tail entry to the
    // records it names.
    let mut walked = [(0u64, None, 0u64); crate::matrix_tiles::log_region::MAX_REGIONS];
    for entry in records.iter() {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                let (domain, hint) = classify_error_with_hint(&error);
                report.push(
                    Diagnostic::error(domain, "file.index_entries.refused", error.to_string())
                        .with_hint(hint),
                );
                // An unreadable directory entry is a failed scan, never EOF.
                if let Some(region) = region {
                    let (scanned, _, walked_to) = walked[0];
                    report.push(log_region_walk_failure(
                        region,
                        crate::width::bounded(scanned, usize::MAX),
                        walked_to,
                    ));
                }
                return report;
            }
        };
        scanned += 1;
        // An end past every offset is no end the tail entry can name.
        let walked_to = entry.checked_physical_end().unwrap_or(u64::MAX);
        if region.is_some() {
            use crate::matrix_tiles::log_region::{position_of, region_of};
            let slot = &mut walked[usize::from(region_of(entry.record_offset))];
            slot.0 += 1;
            slot.1 = Some((position_of(entry.record_offset), entry.sequence));
            slot.2 = position_of(walked_to);
        }
        let validation = (|| {
            // The payload dies at the end of this iteration. Bound the live
            // allocation, not the bytes validated over the file's lifetime.
            let mut materialization = MaterializationBudget::new(spec);
            let logical_len = entry.logical_payload_len_snapshot(spec, file.snapshot())?;
            materialization.consume(logical_len)?;
            entry
                .read_logical_payload_snapshot(spec, file.snapshot())
                .map(|_| ())
        })();
        if let Err(error) = validation {
            let (domain, hint) = classify_error_with_hint(&error);
            report.push(
                Diagnostic::error(
                    domain,
                    "file.record.payload_invalid",
                    format!(
                        "record block {} at {} {} failed logical payload validation: {}",
                        entry.block_id,
                        // A record of a log region is at a stream position.
                        if region.is_some() {
                            "log region position"
                        } else {
                            "offset"
                        },
                        entry.record_offset,
                        error
                    ),
                )
                .with_hint(hint),
            );
        }
    }
    match region {
        None => report.push(Diagnostic::info(
            DiagnosticDomain::FileData,
            "file.records.scanned",
            format!("{scanned} append-log records validated"),
        )),
        Some(_) => {
            report.push(Diagnostic::info(
                DiagnosticDomain::FileData,
                "file.records.scanned",
                format!("{scanned} log region records validated"),
            ));
            for (region, (scanned, newest, walked_to)) in regions.iter().zip(walked) {
                let tail = &region.tail;
                let named =
                    (tail.records != 0).then_some((tail.newest_start, tail.newest_sequence));
                if scanned != tail.records || newest != named || walked_to != tail.end {
                    report.push(log_region_tail_mismatch(
                        region,
                        crate::width::bounded(scanned, usize::MAX),
                        walked_to,
                    ));
                }
            }
        }
    }

    match file.schema_manifest() {
        Ok(Some(manifest)) => {
            if manifest.format_version != spec.version
                || manifest.endian != spec.endian
                || manifest.schema_hash != spec.schema_hash
            {
                report.push(
                    Diagnostic::warning(
                        DiagnosticDomain::FileData,
                        "file.manifest.mismatch",
                        "embedded manifest does not match the supplied static spec",
                    )
                    .with_hint(
                        "ensure the reader is using the exact format registry that wrote the file",
                    ),
                );
            } else {
                report.push(Diagnostic::info(
                    DiagnosticDomain::FileData,
                    "file.manifest.ok",
                    "embedded manifest matches the supplied static spec",
                ));
            }
        }
        Ok(None) if spec.manifest_policy == crate::ManifestPolicy::Embedded => report.push(
            Diagnostic::warning(
                DiagnosticDomain::FileData,
                "file.manifest.missing",
                "format requests embedded manifests but no manifest record was found",
            )
            .with_hint("older or manually written files may be missing diagnostic manifests"),
        ),
        Ok(None) => {}
        Err(error) => {
            let (domain, hint) = classify_error_with_hint(&error);
            report.push(
                Diagnostic::error(domain, "file.manifest.invalid", error.to_string())
                    .with_hint(hint),
            );
        }
    }

    if spec.has_matrix_blocks() {
        // The check reads every tile header and commit bitmap; a file that
        // cannot be walked is itself a finding.
        let matrix = match file.verify_matrix_metadata() {
            Ok(matrix) => matrix,
            Err(error) => {
                report.push(
                    Diagnostic::error(
                        classify_error(&error),
                        "file.matrix.verification_failed",
                        error.to_string(),
                    )
                    .with_hint("the matrix metadata could not be verified; restore from a backup or recreate the file"),
                );
                return report;
            }
        };
        for finding in &matrix.findings {
            report.push(
                Diagnostic::warning(
                    DiagnosticDomain::FileData,
                    "file.matrix.recovery_finding",
                    format!(
                        "matrix recovery finding {:?} with severity {:?}",
                        finding.kind, finding.severity
                    ),
                )
                .with_hint(
                    "inspect MatrixRecoveryReport and apply caller-approved recovery actions",
                ),
            );
        }
        report.push(Diagnostic::info(
            DiagnosticDomain::FileData,
            "file.matrix.recovery_report",
            format!(
                "{} matrix findings, {} recommended actions",
                matrix.findings.len(),
                matrix.recommended_actions.len()
            ),
        ));
    }

    report
}

/// What `diagnose_file` reports of a log region it opened: the shared one
/// (`index` 0), or the own region `index` of a block.
fn log_region_report(
    region: &crate::matrix_tiles::log_region::LogRegion,
    index: usize,
    spec: FormatSpec,
) -> Diagnostic {
    use crate::matrix_tiles::log_region::LOG_CHUNKS;
    // The chunks in the file are the first ones of the region; the open
    // refused anything else. At most 64.
    let chunks = (0..LOG_CHUNKS)
        .take_while(|k| region.chunk(*k) != 0)
        .count();
    let tail = &region.tail;
    let newest = if tail.records == 0 {
        "none".to_string()
    } else {
        tail.newest_sequence.to_string()
    };
    Diagnostic::info(
        DiagnosticDomain::FileData,
        "file.log_region.area",
        format!(
            "{}: area version {}, chunk 0 holds {} stream bytes, {chunks} chunks present, published end {}, {} records, newest sequence {newest}, hash chain {}",
            match index {
                0 => "shared log region".to_string(),
                own => format!(
                    "own log region {own} of block {}",
                    spec.block_identities()
                        .iter()
                        .filter(|identity| identity.has_own_log_region())
                        .nth(own - 1)
                        .map_or(0, |identity| identity.id())
                ),
            },
            region.layout.version(),
            region.layout.geom.chunk0,
            tail.end,
            tail.records,
            if region.layout.chained { "yes" } else { "no" },
        ),
    )
}

/// The tail entry of `region` does not describe the `scanned` records a
/// walk of its stream framed, the last of them ending at `walked_to`.
fn log_region_tail_mismatch(
    region: &crate::matrix_tiles::log_region::LogRegion,
    scanned: usize,
    walked_to: u64,
) -> Diagnostic {
    let tail = &region.tail;
    Diagnostic::error(
        DiagnosticDomain::FileData,
        "file.log_region.tail_mismatch",
        format!(
            "the log region's tail entry names {} records up to position {}, the newest starting at {} with sequence {}; the walk framed {scanned} records up to position {walked_to}",
            tail.records, tail.end, tail.newest_start, tail.newest_sequence
        ),
    )
    .with_hint(
        "the tail entry does not describe the records below the published end; the file bytes are damaged",
    )
}

/// A walk of `region`'s stream stopped after `scanned` records, the last
/// ending at `walked_to`. Records that end where the published end is mean
/// the tail entry counts records that are not there; anything else is a
/// record that does not frame.
fn log_region_walk_failure(
    region: &crate::matrix_tiles::log_region::LogRegion,
    scanned: usize,
    walked_to: u64,
) -> Diagnostic {
    if walked_to == region.tail.end {
        return log_region_tail_mismatch(region, scanned, walked_to);
    }
    Diagnostic::error(
        DiagnosticDomain::FileData,
        "file.log_region.record_invalid",
        format!(
            "the log region's stream does not frame as a record at position {walked_to}, after {scanned} records; the published end is {}",
            region.tail.end
        ),
    )
    .with_hint(
        "a record below the published end is damaged, or the tail entry's end is; the records before it are intact as far as they were validated",
    )
}

/// Names the part of a shared log region `error` refuses, when it is one of
/// the region's own refusals. Returns whether it was.
fn push_log_region_refusal(report: &mut FormatDiagnostics, error: &Error) -> bool {
    use crate::matrix_tiles::log_region::{LogDamage, damage_of};
    let (code, hint) = match damage_of(error) {
        Some(LogDamage::Area) => (
            "file.log_region.area_invalid",
            "the fixed part of the log region area (magic, checksum, flags or shape) is damaged",
        ),
        Some(LogDamage::Version) => (
            "file.log_region.version_unsupported",
            "the log region area is intact but of a version this build does not read",
        ),
        Some(LogDamage::Tail) => (
            "file.log_region.tail_invalid",
            "the log region's tail entry or next sequence is not one a writer publishes",
        ),
        Some(LogDamage::Chunks) => (
            "file.log_region.chunks_invalid",
            "a chunk offset of the log region is damaged, or the published end is past the chunks in the file",
        ),
        Some(LogDamage::Record) => (
            "file.log_region.record_invalid",
            "the newest record the tail entry names is damaged, or the tail entry's end or newest sequence is",
        ),
        None => return false,
    };
    report.push(Diagnostic::error(classify_error(error), code, error.to_string()).with_hint(hint));
    true
}

/// After a refused open: says what the refusal has to do with a shared log
/// region, so a region file is not left looking like a damaged file of the
/// append log, nor a file of the append log like a damaged region file.
fn diagnose_log_region_refusal(report: &mut FormatDiagnostics, spec: FormatSpec, error: &Error) {
    use crate::LogStorage;
    // The metadata record that holds the region's area carries a layout
    // version of its own: the matrix's, or keyed storage's in a format
    // without a matrix.
    use crate::matrix_tiles::geometry::{LAYOUT_VERSION, LOG_LAYOUT_VERSION};
    // A keyed storage version mismatch between a layout with a log region
    // area and the same layout without one (pages with an identity or
    // not): `Some(true)` when the file has the area and the format does
    // not declare it, `Some(false)` for the other way round.
    let keyed_area = |expected: u16, actual: u16| {
        let expected = crate::keyed_heap::Fixed::layout_of(expected)?;
        let actual = crate::keyed_heap::Fixed::layout_of(actual)?;
        (expected.1 == actual.1 && expected.0 != actual.0).then_some(actual.0)
    };
    if matches!(spec.log_storage(), LogStorage::Region) {
        if push_log_region_refusal(report, error) {
            return;
        }
        if matches!(
            error,
            Error::InvalidFormatSpec(
                "the file's log region and the format disagree on a hash chain"
            )
        ) {
            report.push(
                Diagnostic::error(
                    DiagnosticDomain::FormatDefinition,
                    "file.log_region.chain_disagrees",
                    "the file's log region area and the supplied format disagree on a hash chain",
                )
                .with_hint(
                    "open the file with the format that wrote it: with its hash_chain declaration, or without one",
                ),
            );
            return;
        }
        let absent = match error {
            // The layout version of a file without a region.
            Error::StorageVersionMismatch {
                storage: "matrix",
                expected: LOG_LAYOUT_VERSION,
                actual: LAYOUT_VERSION,
            } => true,
            Error::StorageVersionMismatch {
                storage: "keyed storage",
                expected,
                actual,
            } => keyed_area(*expected, *actual) == Some(false),
            // The hash this format computes without the declaration.
            Error::SchemaHashMismatch { actual, .. } => {
                *actual
                    == spec
                        .with_log_storage(LogStorage::Linear)
                        .computed_schema_hash()
            }
            _ => false,
        };
        if absent {
            report.push(
                Diagnostic::error(
                    DiagnosticDomain::FormatDefinition,
                    "file.log_region.absent",
                    "the format declares log_storage: region, but the file has no log region: its log records are in the append log",
                )
                .with_hint("read the file with the format that wrote it, without log_storage: region"),
            );
        }
        return;
    }
    let undeclared = match error {
        Error::StorageVersionMismatch {
            storage: "matrix",
            expected: LAYOUT_VERSION,
            actual: LOG_LAYOUT_VERSION,
        } => true,
        Error::StorageVersionMismatch {
            storage: "keyed storage",
            expected,
            actual,
        } => keyed_area(*expected, *actual) == Some(true),
        // The hash the file carries is the one this format computes once it
        // declares a log region.
        Error::SchemaHashMismatch { actual, .. } => {
            *actual
                == spec
                    .with_log_storage(LogStorage::Region)
                    .computed_schema_hash()
        }
        _ => false,
    };
    if undeclared {
        report.push(
            Diagnostic::error(
                DiagnosticDomain::FormatDefinition,
                "file.log_region.undeclared",
                "the file keeps its log records in a shared log region, which the supplied format does not declare",
            )
            .with_hint("the file is not damaged by this; read it with the format that wrote it, which declares log_storage: region"),
        );
    }
}

/// The [`DiagnosticDomain`] an error belongs to: where to look first.
pub fn classify_error(error: &Error) -> DiagnosticDomain {
    match error {
        // A spec that declares an index policy a lazy writer cannot serve is a
        // format-definition problem: the combination is refused at open, and
        // the fix is in the declaration.
        Error::InvalidFormatSpec(_)
        | Error::ReservedBlockId(_)
        | Error::LazyWriterIndexPolicy { .. } => DiagnosticDomain::FormatDefinition,

        Error::UnregisteredBlock(_)
        | Error::BlockVersionMismatch { .. }
        | Error::BlockKindMismatch { .. }
        | Error::BlockSchemaFingerprintMismatch { .. }
        | Error::BlockKeyednessMismatch { .. }
        | Error::SchemaHashMismatch { .. }
        | Error::FormatVersionMismatch { .. }
        | Error::StorageVersionMismatch { .. }
        | Error::EndianMismatch { .. }
        | Error::ReplaceSizeMismatch { .. }
        | Error::ReplacementKeyMismatch
        | Error::MissingMergeTarget
        | Error::MigrationBlockIdMismatch { .. }
        | Error::MatrixDimensionsRequired
        | Error::MatrixDimensionMissing(_)
        | Error::MatrixBlockMissing(_)
        | Error::MatrixCommitMissing(_)
        | Error::MatrixKeyOutOfBounds { .. }
        | Error::MatrixAuxMissing(_)
        | Error::MatrixAuxOutOfBounds { .. }
        | Error::MatrixSizeMismatch { .. }
        | Error::MatrixNumericOutOfBounds { .. }
        | Error::MatrixNotCommitted
        | Error::SnapshotExpired { .. }
        | Error::FileRecreated
        | Error::MatrixCellNotWritten
        | Error::LayoutFieldMissing(_)
        | Error::LayoutFieldUnexpected(_)
        | Error::LayoutFieldTypeMismatch(_)
        | Error::LayoutSegmentMissing(_)
        | Error::LayoutRepeatedOnceSegment { .. }
        | Error::LayoutSegmentIndexOutOfBounds { .. }
        | Error::AdapterDiagnostic(_)
        | Error::InvalidAdapterExtension(_)
        | Error::SequenceExhausted
        | Error::MissingResourceLimit { .. }
        | Error::TrustedUnboundedRequiresExplicitApi { .. }
        | Error::ZeroCopyBlockKindMismatch { .. }
        | Error::ZeroCopyEndianMismatch { .. }
        | Error::ZeroCopyPayloadSizeMismatch { .. }
        | Error::ZeroCopyAlignmentMismatch { .. }
        | Error::KeyedChainRequiresKeyedApi { .. }
        | Error::KeyedChainNotDeclared { .. }
        | Error::KeyedStorageRequiresPut { .. }
        | Error::KeyedStorageBusy
        | Error::KeyedBatchOutsideRange { .. }
        | Error::NoResidentDirectory { .. }
        // Caller usage rather than file data: the file is fine, and so is the
        // directory — they just belong to different generations of it.
        | Error::DirectoryDoesNotDescribeThisFile { .. }
        | Error::LazyOpenVerificationRequiresScan => DiagnosticDomain::CallerUsage,

        Error::StreamingUnsupported => DiagnosticDomain::FeatureGate,

        Error::InvalidBatchOptions { .. }
        | Error::BatchBufferNotLent
        | Error::ScanCancelled { .. } => {
            DiagnosticDomain::CallerUsage
        }

        // The integrity variant is deprecated and no longer returned.
        #[allow(deprecated)]
        Error::IntegrityFeatureDisabled
        | Error::CompressionFeatureDisabled
        | Error::HashChainFeatureDisabled => DiagnosticDomain::FeatureGate,

        Error::ChainHashRequired { .. } => DiagnosticDomain::CallerUsage,

        Error::InvalidFollowCursor(_) | Error::InvalidImmediatePolicy => DiagnosticDomain::CallerUsage,
        // A reference is the caller's data: the file is fine, the reference
        // names something else, or nothing.
        Error::ReferenceTypeMismatch { .. }
        | Error::DanglingReference { .. }
        | Error::InvalidReference(_) => DiagnosticDomain::CallerUsage,

        Error::Io(_)
        | Error::AppendedButImmediateFailed { .. }
        | Error::AllocationFailed { .. }
        | Error::ErrorContextAllocationFailed { .. }
        | Error::WriterLockHeld(_)
        | Error::WriterLockMalformed(_)
        | Error::WriterPoisoned(_)
        | Error::WriteRollbackFailed { .. }
        | Error::PublishedButRebindFailed { .. }
        | Error::PublishedButParentSyncPending { .. }
        // The commit marker is in the file; only the durability request the
        // operating system was asked for failed.
        | Error::CommittedButDurabilityUnproven { .. }
        // The commit bit is in the file; only the durability request the
        // operating system was asked for failed.
        | Error::MatrixPublicationUncertain { .. }
        | Error::MatrixCommittedButDurabilityUnproven { .. }
        | Error::ReplacePublicationIndeterminate { .. } => DiagnosticDomain::Environment,

        Error::InvalidMagic
        | Error::UnsupportedContainer
        | Error::UnsupportedEndian(_)
        | Error::UnexpectedEof
        | Error::LengthOverflow { .. }
        | Error::InvalidUtf8
        | Error::TrailingBytes { .. }
        | Error::InvalidCanonicalEncoding(_)
        | Error::LimitExceeded { .. }
        | Error::ResourceArithmeticOverflow { .. }
        | Error::SnapshotRangeOutOfBounds { .. }
        | Error::MissingField { .. }
        | Error::WireTypeMismatch { .. }
        | Error::UnknownWireType(_)
        | Error::CorruptTail { .. }
        | Error::InvalidIndexCheckpoint
        | Error::InvalidIndexSegment
        | Error::BlockNotResident { .. }
        | Error::ChecksumMismatch { .. }
        | Error::ChainMismatch { .. }
        | Error::UnsupportedCompressionAlgorithm(_)
        | Error::InvalidCompressionHeader
        | Error::InvalidChunkedBytes
        | Error::ChunkChecksumMismatch { .. }
        | Error::UnknownRecordFlags(_)
        | Error::InvalidRecordFooter { .. }
        | Error::InvalidCommitMarker { .. }
        | Error::DecompressedLengthMismatch { .. }
        | Error::DecompressedLengthLimitExceeded { .. }
        | Error::InvalidSchemaManifest
        | Error::MmapEntryNotInSnapshot
        | Error::MmapPayloadOutOfBounds { .. }
        | Error::MmapRecordRangeOutOfBounds { .. }
        | Error::MatrixChecksumMismatch { .. }
        | Error::InvalidMatrixLayout
        | Error::LayoutLiteralMismatch { .. }
        | Error::LayoutAmbiguousSegment { .. }
        | Error::LayoutNoMatchingSegment { .. }
        | Error::LayoutTruncatedLeadIn { .. }
        | Error::LayoutTruncatedHeader { .. }
        | Error::LayoutInvalidSegmentBounds { .. }
        | Error::AdapterBounds { .. }
        | Error::AdapterUnsupportedType { .. }
        | Error::AdapterInvalidLength { .. } => DiagnosticDomain::FileData,

        Error::LazyOpenMetadataUnavailable { .. } => DiagnosticDomain::FileData,

        Error::WriterLockBreakRefused(_)
        | Error::BufferTooSmall { .. }
        | Error::InvalidChunkedRange { .. } => DiagnosticDomain::CallerUsage,
        // the durable write itself succeeded; the caller's own hook is
        // what failed, so the fault is in caller-supplied code.
        Error::MatrixCommittedButHookFailed { .. } => DiagnosticDomain::CallerUsage,
        // the marker pathname is aliased or is not a regular file, which
        // is a property of the environment the file lives in.
        Error::WriterLockMarkerNotDedicated { .. } => DiagnosticDomain::Environment,
        Error::MatrixLayoutMissing => DiagnosticDomain::LibraryInvariant,
    }
}

/// A one-line first action for an error, chosen by its [`classify_error`] domain
/// (the two lazy-open errors have a hint of their own).
pub fn error_hint(error: &Error) -> &'static str {
    if matches!(
        error,
        Error::LazyOpenMetadataUnavailable { .. } | Error::LazyOpenVerificationRequiresScan
    ) {
        return "no full scan was attempted; explicitly choose a scanning open or lazy_or_scan if appropriate";
    }
    match classify_error(error) {
        DiagnosticDomain::FormatDefinition => "inspect the format declaration and generated schema",
        DiagnosticDomain::CallerUsage => {
            "check the API call, block type, key, dimensions, or commit state"
        }
        DiagnosticDomain::FileData => {
            "the file bytes do not match the supplied format or failed integrity checks"
        }
        DiagnosticDomain::Environment => {
            "check filesystem access, writer locks, and concurrent processes"
        }
        DiagnosticDomain::FeatureGate => {
            "enable the required Cargo feature or disable the policy that needs it"
        }
        DiagnosticDomain::LibraryInvariant => {
            "this suggests an internal invariant failure; minimize the case and report it"
        }
    }
}

fn classify_error_with_hint(error: &Error) -> (DiagnosticDomain, String) {
    (classify_error(error), error_hint(error).to_string())
}

fn uses_zstd_compression(spec: FormatSpec) -> bool {
    let global = matches!(
        spec.compression_policy,
        crate::CompressionPolicy::VariableBlocks(compression)
            if compression.algorithm == crate::CompressionAlgorithm::Zstd
    );
    let block = spec
        .block_compression
        .iter()
        .any(|descriptor| descriptor.compression.algorithm == crate::CompressionAlgorithm::Zstd);
    global || block
}

/// Like [`record_result`], but reports an already-existing target path as a
/// caller-usage failure with a hint instead of a generic environment error.
fn record_create_result<T>(
    report: &mut FormatSelfTestReport,
    name: impl Into<String>,
    result: Result<T>,
) -> Option<T> {
    match result {
        Err(Error::Io(error)) if error.kind() == ErrorKind::AlreadyExists => {
            report.steps.push(SelfTestStepReport::failed(
                name,
                DiagnosticDomain::CallerUsage,
                format!(
                    "target path already exists; the self-test never truncates or deletes pre-existing files: {error}"
                ),
                Some("pass a fresh temporary path that does not exist yet".to_string()),
            ));
            None
        }
        other => record_result(report, name, other),
    }
}

fn record_result<T>(
    report: &mut FormatSelfTestReport,
    name: impl Into<String>,
    result: Result<T>,
) -> Option<T> {
    let name = name.into();
    match result {
        Ok(value) => {
            report.steps.push(SelfTestStepReport::passed(name, "ok"));
            Some(value)
        }
        Err(error) => {
            let (domain, hint) = classify_error_with_hint(&error);
            report.steps.push(SelfTestStepReport::failed(
                name,
                domain,
                error.to_string(),
                Some(hint),
            ));
            None
        }
    }
}

fn run_probe<F>(report: &mut FormatSelfTestReport, name: impl Into<String>, run: F) -> Result<()>
where
    F: FnOnce() -> Result<()>,
{
    let name = name.into();
    match run() {
        Ok(()) => {
            report.steps.push(SelfTestStepReport::passed(name, "ok"));
            Ok(())
        }
        Err(error) => {
            let (mut domain, mut hint) = classify_error_with_hint(&error);
            if matches!(
                error,
                Error::InvalidFormatSpec(
                    "self-test block roundtrip mismatch"
                        | "self-test keyed block roundtrip mismatch"
                        | "self-test matrix cell roundtrip mismatch"
                        | "self-test matrix aux mismatch"
                        | "self-test expected matrix cell to be uncommitted"
                        | "self-test uncommitted matrix read succeeded"
                )
            ) {
                domain = DiagnosticDomain::LibraryInvariant;
                hint = "if this uses a custom codec, verify that codec first; otherwise this is a likely Varlit bug".to_string();
            }
            report.steps.push(SelfTestStepReport::failed(
                name,
                domain,
                error.to_string(),
                Some(hint),
            ));
            Err(error)
        }
    }
}

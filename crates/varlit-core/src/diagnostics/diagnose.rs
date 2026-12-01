// Diagnosing specs and files, and classifying errors with hints.

// Included by `diagnostics.rs`, whose module it shares.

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
    } else if spec.schema_hash != spec.computed_schema_hash() {
        report.push(
            Diagnostic::warning(
                DiagnosticDomain::FormatDefinition,
                "format.schema_hash.literal_mismatch",
                "pinned schema_hash differs from computed_schema_hash()",
            )
            .with_hint("this is allowed except for format-contract compression, but check that the pinned value is intentional"),
        );
    }

    if matches!(
        spec.integrity_policy,
        crate::IntegrityPolicy::Crc32 | crate::IntegrityPolicy::Crc32WithHeader
    ) && !cfg!(feature = "integrity")
    {
        report.push(
            Diagnostic::error(
                DiagnosticDomain::FeatureGate,
                "feature.integrity.disabled",
                "format requests crc32 integrity but the integrity feature is not enabled",
            )
            .with_hint("enable the varlit/integrity feature for this build"),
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

    if spec.has_matrix_blocks() && spec.matrix_dimensions.is_empty() {
        report.push(
            Diagnostic::error(
                DiagnosticDomain::FormatDefinition,
                "matrix.dimensions.empty",
                "matrix blocks require declared dimensions",
            )
            .with_hint("declare dims { ... } in the format or provide matrix descriptors manually"),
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
                return report;
            }
        };
        scanned += 1;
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
                        "record block {} at offset {} failed logical payload validation: {}",
                        entry.block_id, entry.record_offset, error
                    ),
                )
                .with_hint(hint),
            );
        }
    }
    report.push(Diagnostic::info(
        DiagnosticDomain::FileData,
        "file.records.scanned",
        format!("{scanned} append-log records validated"),
    ));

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
        | Error::NoResidentDirectory { .. }
        // Caller usage rather than file data: the file is fine, and so is the
        // directory — they just belong to different generations of it.
        | Error::DirectoryDoesNotDescribeThisFile { .. }
        | Error::LazyOpenVerificationRequiresScan => DiagnosticDomain::CallerUsage,

        Error::StreamingUnsupported => DiagnosticDomain::FeatureGate,

        Error::InvalidBatchOptions { .. } | Error::ScanCancelled { .. } => {
            DiagnosticDomain::CallerUsage
        }

        Error::IntegrityFeatureDisabled | Error::CompressionFeatureDisabled => {
            DiagnosticDomain::FeatureGate
        }

        Error::InvalidFollowCursor(_) | Error::InvalidImmediatePolicy => DiagnosticDomain::CallerUsage,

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
        | Error::InvalidMatrixSidecar
        | Error::MatrixSidecarMismatch(_)
        | Error::MatrixSidecarChecksumMismatch { .. }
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

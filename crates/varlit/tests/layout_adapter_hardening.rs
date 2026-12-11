use std::cell::Cell;
use std::fs;
use std::io::Write;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use varlit::{
    AdapterInputFile, BinaryCursor, Endian, Error, LayoutFieldValue, LayoutReader, LayoutValue,
    LayoutWriter, ReadLimits, SegmentWrite, SegmentWriteStream, varlit_format,
};

varlit_format! {
    pub format LayoutHardeningFormat {
        magic: b"HRDN";
        version: 1;
        limits {
            file_len: 8_589_934_592;
            records: 4_000_000;
            index_bytes: 536_870_912;
            scan_bytes: 8_589_934_592;
            record_payload: 67_108_864;
            logical_payload: 268_435_456;
            materialized_bytes: 1_073_741_824;
            segments: 4_000_000;
            matrix_dimension: 16_000_000;
            matrix_cells: 16_000_000;
            matrix_bitmap: 64_000_000;
            matrix_crc: 128_000_000;
            matrix_metadata: 268_435_456;
            matrix_slot_region: 8_589_934_592;
            mmap: 8_589_934_592;
        }
        endian: little;
        schema_hash: computed;
        preset: none;

        layout {
            segment Data repeat once {
                lead_in Lead {
                    bytes tag = b"DATA";
                    u32 kind;
                    u64 next = finalize(target = segment_end, relative_to = after_lead_in);
                    u64 raw = finalize(target = raw_region_start, relative_to = after_lead_in);
                }

                metadata Metadata;
                raw_region Raw;

                footer Footer {
                    bytes seal = b"DONE";
                    u64 segment_len = finalize(target = segment_end, relative_to = segment_start);
                }
            }
        }
    }
}

#[test]
fn returned_stream_error_rolls_back_and_writer_is_reusable() -> varlit::Result<()> {
    let path = temp_path("rollback", "hard");
    cleanup(&path);
    let fields = data_fields(7);
    let mut writer = LayoutHardeningFormat::create_layout_writer(&path)?;
    let original_len = fs::metadata(&path)?.len();

    let error = writer
        .write_segment_streamed(SegmentWriteStream::new(
            "Data",
            &fields,
            &[],
            |out: &mut dyn Write| {
                out.write_all(b"partial metadata")?;
                Ok(())
            },
            |out: &mut dyn Write| {
                out.write_all(b"partial raw")?;
                Err(Error::AdapterDiagnostic("injected stream error"))
            },
        ))
        .expect_err("injected stream error should be returned");
    assert!(matches!(
        error,
        Error::AdapterDiagnostic("injected stream error")
    ));
    assert_eq!(fs::metadata(&path)?.len(), original_len);

    let info =
        writer.write_segment(SegmentWrite::new("Data", &fields, &[], b"metadata", b"raw"))?;
    assert_eq!(info.segment_start, original_len);
    assert!(matches!(
        writer.write_segment(SegmentWrite::new(
            "Data",
            &fields,
            &[],
            b"second",
            b"segment"
        )),
        Err(Error::LayoutRepeatedOnceSegment { .. })
    ));
    writer.flush()?;
    drop(writer);

    let reader = LayoutHardeningFormat::open_layout_reader(&path)?;
    assert_eq!(reader.segment_count(), 1);
    assert_eq!(
        read_bytes(|o| reader.read_metadata_into(0, o))?,
        b"metadata"
    );
    assert_eq!(read_bytes(|o| reader.read_raw_into(0, o))?, b"raw");
    drop(reader);
    cleanup(&path);
    Ok(())
}

/// A streaming callback may flush the writer it is handed; the flush passes
/// through to the file and the segment is written whole.
#[test]
fn streamed_callbacks_may_flush_their_writer() -> varlit::Result<()> {
    let path = temp_path("stream_flush", "hard");
    cleanup(&path);
    let fields = data_fields(7);
    let mut writer = LayoutHardeningFormat::create_layout_writer(&path)?;
    writer.write_segment_streamed(SegmentWriteStream::new(
        "Data",
        &fields,
        &[],
        |out: &mut dyn Write| {
            out.write_all(b"meta")?;
            out.flush()?;
            out.write_all(b"data")?;
            Ok(())
        },
        |out: &mut dyn Write| {
            out.flush()?;
            out.write_all(b"raw")?;
            out.flush()?;
            Ok(())
        },
    ))?;
    writer.flush()?;
    drop(writer);

    let reader = LayoutHardeningFormat::open_layout_reader(&path)?;
    assert_eq!(
        read_bytes(|o| reader.read_metadata_into(0, o))?,
        b"metadata"
    );
    assert_eq!(read_bytes(|o| reader.read_raw_into(0, o))?, b"raw");
    drop(reader);
    cleanup(&path);
    Ok(())
}

#[test]
fn caller_field_prevalidation_runs_before_callbacks_or_poison() -> varlit::Result<()> {
    let path = temp_path("prevalidation", "hard");
    cleanup(&path);
    let invalid_fields = [LayoutFieldValue::new(
        "kind",
        LayoutValue::Bytes(vec![1, 2, 3, 4]),
    )];
    let metadata_called = Cell::new(false);
    let raw_called = Cell::new(false);
    let mut writer = LayoutHardeningFormat::create_layout_writer(&path)?;
    let original_len = fs::metadata(&path)?.len();

    let result = writer.write_segment_streamed(SegmentWriteStream::new(
        "Data",
        &invalid_fields,
        &[],
        |_out: &mut dyn Write| {
            metadata_called.set(true);
            Ok(())
        },
        |_out: &mut dyn Write| {
            raw_called.set(true);
            Ok(())
        },
    ));
    assert!(matches!(
        result,
        Err(Error::LayoutFieldTypeMismatch("kind"))
    ));
    assert!(!metadata_called.get());
    assert!(!raw_called.get());
    assert_eq!(fs::metadata(&path)?.len(), original_len);

    let fields = data_fields(9);
    writer.write_segment(SegmentWrite::new("Data", &fields, &[], b"", b""))?;
    writer.flush()?;
    drop(writer);
    cleanup(&path);
    Ok(())
}

#[test]
fn callback_panic_leaves_layout_writer_poisoned() -> varlit::Result<()> {
    let path = temp_path("panic_poison", "hard");
    cleanup(&path);
    let fields = data_fields(11);
    let mut writer = LayoutHardeningFormat::create_layout_writer(&path)?;

    let panic = catch_unwind(AssertUnwindSafe(|| {
        let _ = writer.write_segment_streamed(SegmentWriteStream::new(
            "Data",
            &fields,
            &[],
            |out: &mut dyn Write| -> varlit::Result<()> {
                out.write_all(b"partial")?;
                panic!("injected callback panic");
            },
            |_out: &mut dyn Write| Ok(()),
        ));
    }));
    assert!(panic.is_err());

    assert_layout_poisoned(writer.write_segment(SegmentWrite::new(
        "Data",
        &fields,
        &[],
        b"metadata",
        b"raw",
    )));
    assert_layout_poisoned(writer.flush());
    assert_layout_poisoned(writer.sync());
    drop(writer);
    cleanup(&path);
    Ok(())
}

#[test]
fn layout_reader_payloads_stay_bound_to_the_open_object() -> varlit::Result<()> {
    let path = temp_path("snapshot_original", "hard");
    let replacement = temp_path("snapshot_replacement", "hard");
    cleanup(&path);
    cleanup(&replacement);
    write_layout_data(&path, b"old metadata", b"old raw")?;
    write_layout_data(&replacement, b"new metadata", b"new raw")?;

    let old_reader = LayoutHardeningFormat::open_layout_reader(&path)?;
    fs::remove_file(&path)?;
    fs::rename(&replacement, &path)?;

    assert_eq!(
        read_bytes(|o| old_reader.read_metadata_into(0, o))?,
        b"old metadata"
    );
    assert_eq!(read_bytes(|o| old_reader.read_raw_into(0, o))?, b"old raw");
    let new_reader = LayoutHardeningFormat::open_layout_reader(&path)?;
    assert_eq!(
        read_bytes(|o| new_reader.read_metadata_into(0, o))?,
        b"new metadata"
    );
    assert_eq!(read_bytes(|o| new_reader.read_raw_into(0, o))?, b"new raw");

    drop(old_reader);
    drop(new_reader);
    cleanup(&path);
    cleanup(&replacement);
    Ok(())
}

#[test]
fn layout_open_and_region_reads_enforce_runtime_limits() -> varlit::Result<()> {
    let path = temp_path("runtime_limits", "hard");
    cleanup(&path);
    write_layout_data(&path, b"metadata", b"raw")?;
    let file_len = fs::metadata(&path)?.len();
    let spec = LayoutHardeningFormat::spec();

    // A declared `max_file_len` is the longest file an open accepts: one byte
    // short refuses the reader, the writer and the inspection alike, and the
    // exact length admits them.
    let short = ReadLimits::missing().with_max_file_len(file_len - 1);
    assert_limit(
        spec.open_layout_reader_with_limits(&path, short),
        "file length",
    );
    assert_limit(
        spec.open_layout_writer_with_limits(&path, short),
        "file length",
    );
    assert_limit(
        spec.inspect_layout_file_with_limits(&path, short),
        "file length",
    );
    drop(spec.open_layout_reader_with_limits(
        &path,
        ReadLimits::missing().with_max_file_len(file_len),
    )?);
    assert_limit(
        spec.open_layout_reader_with_limits(
            &path,
            ReadLimits::missing().with_max_scan_bytes(file_len - 1),
        ),
        "scan bytes",
    );
    assert_limit(
        spec.open_layout_reader_with_limits(&path, ReadLimits::missing().with_max_segments(0)),
        "segment count",
    );
    let small =
        spec.open_layout_reader_with_limits(&path, ReadLimits::missing().with_max_index_bytes(0))?;
    assert_eq!(read_bytes(|o| small.read_raw_into(0, o))?, b"raw");
    assert_limit(small.segments_into(&mut Vec::new()), "index bytes");

    let reader = spec.open_layout_reader_with_limits(
        &path,
        ReadLimits::missing().with_max_record_payload_len(4),
    )?;
    assert_limit(
        read_bytes(|o| reader.read_metadata_into(0, o)),
        "record payload length",
    );
    assert_eq!(
        read_bytes(|o| reader.read_metadata_range_into(0, 1, 4, o))?,
        b"etad"
    );
    assert_limit(
        read_bytes(|o| reader.read_metadata_range_into(0, 0, 5, o)),
        "record payload length",
    );
    assert_eq!(read_bytes(|o| reader.read_raw_into(0, o))?, b"raw");

    drop(reader);
    cleanup(&path);
    Ok(())
}

#[test]
fn layout_owned_reads_apply_materialization_limit_after_bounded_open() -> varlit::Result<()> {
    let path = temp_path("materialized_read_limit", "hard");
    cleanup(&path);
    let raw = [0x5a; 32];
    write_layout_data(&path, b"metadata", &raw)?;
    let reader = LayoutHardeningFormat::spec().open_layout_reader_with_limits(
        &path,
        ReadLimits::missing().with_max_materialized_bytes(24),
    )?;
    assert_limit(
        read_bytes(|o| reader.read_raw_into(0, o)),
        "materialized bytes",
    );
    assert_eq!(
        read_bytes(|o| reader.read_raw_range_into(0, 0, 24, o))?,
        vec![0x5a; 24]
    );
    drop(reader);
    cleanup(&path);
    Ok(())
}

#[test]
fn layout_writer_limits_fail_before_unbounded_growth_and_roll_back() -> varlit::Result<()> {
    let payload_path = temp_path("writer_payload_limit", "hard");
    let file_path = temp_path("writer_file_limit", "hard");
    let scan_path = temp_path("writer_scan_limit", "hard");
    let index_path = temp_path("writer_index_limit", "hard");
    let segment_path = temp_path("writer_segment_limit", "hard");
    cleanup(&payload_path);
    cleanup(&file_path);
    cleanup(&scan_path);
    cleanup(&index_path);
    cleanup(&segment_path);
    let spec = LayoutHardeningFormat::spec();
    let fields = data_fields(17);

    let mut payload_writer = spec.create_layout_writer_with_limits(
        &payload_path,
        ReadLimits::missing().with_max_record_payload_len(4),
    )?;
    assert_limit(
        payload_writer.write_segment(SegmentWrite::new("Data", &fields, &[], b"12345", b"")),
        "record payload length",
    );
    assert_eq!(fs::metadata(&payload_path)?.len(), 0);
    payload_writer.write_segment(SegmentWrite::new("Data", &fields, &[], b"1234", b"5678"))?;
    drop(payload_writer);

    // A segment that would make the file longer than `max_file_len` is
    // refused before its first byte, and the file stays as it was.
    let mut file_writer = spec.create_layout_writer_with_limits(
        &file_path,
        ReadLimits::missing().with_max_file_len(35),
    )?;
    assert_limit(
        file_writer.write_segment(SegmentWrite::new("Data", &fields, &[], b"", b"")),
        "file length",
    );
    assert_eq!(fs::metadata(&file_path)?.len(), 0);
    drop(file_writer);

    let mut scan_writer = spec.create_layout_writer_with_limits(
        &scan_path,
        ReadLimits::missing().with_max_scan_bytes(35),
    )?;
    assert_limit(
        scan_writer.write_segment(SegmentWrite::new("Data", &fields, &[], b"", b"")),
        "scan bytes",
    );
    assert_eq!(fs::metadata(&scan_path)?.len(), 0);
    drop(scan_writer);

    let mut index_writer = spec.create_layout_writer_with_limits(
        &index_path,
        ReadLimits::missing().with_max_index_bytes(0),
    )?;
    index_writer.write_segment(SegmentWrite::new("Data", &fields, &[], b"", b""))?;
    index_writer.flush()?;
    assert!(fs::metadata(&index_path)?.len() > 0);
    drop(index_writer);

    let mut segment_writer = spec.create_layout_writer_with_limits(
        &segment_path,
        ReadLimits::missing().with_max_segments(0),
    )?;
    assert_limit(
        segment_writer.write_segment(SegmentWrite::new("Data", &fields, &[], b"", b"")),
        "segment count",
    );
    assert_eq!(fs::metadata(&segment_path)?.len(), 0);
    drop(segment_writer);

    cleanup(&payload_path);
    cleanup(&file_path);
    cleanup(&scan_path);
    cleanup(&index_path);
    cleanup(&segment_path);
    Ok(())
}

#[test]
fn ordinary_layout_open_resolves_missing_and_handle_specs_sanitize_trust() -> varlit::Result<()> {
    let path = temp_path("trusted_spec", "hard");
    cleanup(&path);
    write_layout_data(&path, b"metadata", b"raw")?;
    let unbounded = LayoutHardeningFormat::spec().with_read_limits(ReadLimits::trusted_unbounded());

    // `file length` is not a required limit (an undeclared or unbounded one
    // is simply no limit), so `scan bytes` is the first one the refusal names.
    assert!(matches!(
        unbounded.open_layout_reader(&path),
        Err(Error::TrustedUnboundedRequiresExplicitApi {
            resource: "scan bytes"
        })
    ));
    let reader = unbounded.open_layout_reader_trusted_unbounded(&path)?;
    assert_eq!(
        read_bytes(|o| reader.read_metadata_into(0, o))?,
        b"metadata"
    );
    let reader_spec = reader.spec();
    drop(reader);
    assert!(matches!(
        reader_spec.open_layout_reader(&path),
        Err(Error::TrustedUnboundedRequiresExplicitApi {
            resource: "scan bytes"
        })
    ));

    let writer = unbounded.open_layout_writer_trusted_unbounded(&path)?;
    let writer_spec = writer.spec();
    drop(writer);
    assert!(matches!(
        writer_spec.open_layout_writer(&path),
        Err(Error::TrustedUnboundedRequiresExplicitApi {
            resource: "scan bytes"
        })
    ));

    let missing = LayoutHardeningFormat::spec().with_read_limits(ReadLimits::missing());
    let reader = missing.open_layout_reader(&path)?;
    assert_eq!(
        read_bytes(|o| reader.read_metadata_into(0, o))?,
        b"metadata"
    );
    assert_eq!(
        reader.spec().read_limits().max_records,
        varlit::ReadLimit::Finite(u64::MAX)
    );
    let reader = LayoutReader::open(missing, &path)?;
    assert_eq!(
        read_bytes(|o| reader.read_metadata_into(0, o))?,
        b"metadata"
    );

    cleanup(&path);
    Ok(())
}

/// Every `_with_limits` / `_with_resource_limits` / `_trusted_unbounded`
/// variant of the layout entry points behaves like its base form on a valid
/// file, and differs from it only in how the limits combine: `_with_limits`
/// can only tighten what the spec declares, `_with_resource_limits` replaces
/// it, and `_trusted_unbounded` is the only route that accepts an unbounded
/// spec.
#[test]
fn layout_entry_point_variants_open_read_and_combine_limits() -> varlit::Result<()> {
    let path = temp_path("entry_variants", "hard");
    cleanup(&path);
    write_layout_data(&path, b"metadata", b"raw")?;
    let file_len = fs::metadata(&path)?.len();
    let spec = LayoutHardeningFormat::spec();
    let tight = spec.with_read_limits(ReadLimits::missing().with_max_scan_bytes(file_len - 1));
    let roomy = ReadLimits::missing().with_max_scan_bytes(file_len);
    let unbounded = spec.with_read_limits(ReadLimits::trusted_unbounded());

    // Readers through the spec.
    assert_limit(tight.open_layout_reader(&path), "scan bytes");
    assert_limit(
        tight.open_layout_reader_with_limits(&path, roomy),
        "scan bytes",
    );
    let reader = tight.open_layout_reader_with_resource_limits(&path, roomy)?;
    assert_eq!(read_bytes(|o| reader.read_raw_into(0, o))?, b"raw");
    assert_eq!(reader.path(), &*path);
    drop(reader);

    // Readers through `LayoutReader` itself.
    assert_limit(LayoutReader::open(tight, &path), "scan bytes");
    assert_limit(
        LayoutReader::open_with_limits(spec, &path, tight.read_limits()),
        "scan bytes",
    );
    let reader = LayoutReader::open_with_limits(spec, &path, roomy)?;
    assert_eq!(
        read_bytes(|o| reader.read_metadata_into(0, o))?,
        b"metadata"
    );
    let reader = LayoutReader::open_with_resource_limits(tight, &path, roomy)?;
    assert_eq!(
        read_bytes(|o| reader.read_metadata_into(0, o))?,
        b"metadata"
    );
    assert!(matches!(
        LayoutReader::open(unbounded, &path),
        Err(Error::TrustedUnboundedRequiresExplicitApi {
            resource: "scan bytes"
        })
    ));
    let reader = LayoutReader::open_trusted_unbounded(unbounded, &path)?;
    assert_eq!(read_bytes(|o| reader.read_raw_into(0, o))?, b"raw");
    drop(reader);

    // Writers reopened through the spec and through `LayoutWriter`. Each one
    // takes the writer lock, so each is dropped before the next.
    assert_limit(tight.open_layout_writer(&path), "scan bytes");
    let writer = tight.open_layout_writer_with_resource_limits(&path, roomy)?;
    assert_eq!(writer.path(), &*path);
    drop(writer);
    assert_limit(LayoutWriter::open(tight, &path), "scan bytes");
    assert_limit(
        LayoutWriter::open_with_limits(spec, &path, tight.read_limits()),
        "scan bytes",
    );
    drop(LayoutWriter::open_with_limits(spec, &path, roomy)?);
    drop(LayoutWriter::open_with_resource_limits(
        tight, &path, roomy,
    )?);
    assert!(matches!(
        LayoutWriter::open(unbounded, &path),
        Err(Error::TrustedUnboundedRequiresExplicitApi { .. })
    ));
    drop(LayoutWriter::open_trusted_unbounded(unbounded, &path)?);
    // None of the reopens changed the file.
    assert_eq!(fs::metadata(&path)?.len(), file_len);

    // Inspection: one segment, no tail, and the same limit rules.
    assert_limit(tight.inspect_layout_file(&path), "scan bytes");
    assert_limit(
        tight.inspect_layout_file_with_limits(&path, roomy),
        "scan bytes",
    );
    let info = spec.inspect_layout_file_with_limits(&path, roomy)?;
    assert_eq!(info.segments.len(), 1);
    assert_eq!(info.segments[0].raw_len, 3);
    assert_eq!(
        tight.inspect_layout_file_with_resource_limits(&path, roomy)?,
        info
    );
    assert!(matches!(
        unbounded.inspect_layout_file(&path),
        Err(Error::TrustedUnboundedRequiresExplicitApi { .. })
    ));
    assert_eq!(
        unbounded.inspect_layout_file_trusted_unbounded(&path)?,
        info
    );

    assert_limit(tight.inspect_layout_file_report(&path), "scan bytes");
    let report = tight.inspect_layout_file_report_with_resource_limits(&path, roomy)?;
    assert_eq!(report.segments, info.segments);
    assert_eq!(report.tail, None);
    assert!(matches!(
        unbounded.inspect_layout_file_report(&path),
        Err(Error::TrustedUnboundedRequiresExplicitApi { .. })
    ));
    assert_eq!(
        unbounded.inspect_layout_file_report_trusted_unbounded(&path)?,
        report
    );

    cleanup(&path);
    Ok(())
}

/// The create variants make a writer that writes the same file the base
/// create does; the limit they carry is the one later writes are held to.
#[test]
fn layout_create_variants_write_the_same_file_and_keep_their_limits() -> varlit::Result<()> {
    // Kind 7, as `write_layout_data` writes, so the files compare byte for byte.
    let fields = data_fields(7);
    let spec = LayoutHardeningFormat::spec();
    let unbounded = spec.with_read_limits(ReadLimits::trusted_unbounded());
    let small_payload = ReadLimits::missing().with_max_record_payload_len(4);
    let large_payload = ReadLimits::missing().with_max_record_payload_len(1024);

    let baseline = temp_path("create_baseline", "hard");
    cleanup(&baseline);
    write_layout_data(&baseline, b"meta", b"raw")?;
    let expected = fs::read(&baseline)?;

    type Create = fn(&Path) -> varlit::Result<varlit::LayoutWriter>;
    let creates: [(&str, Create); 7] = [
        ("LayoutWriter::create", |p| {
            LayoutWriter::create(LayoutHardeningFormat::spec(), p)
        }),
        ("LayoutWriter::create_with_limits", |p| {
            LayoutWriter::create_with_limits(
                LayoutHardeningFormat::spec(),
                p,
                ReadLimits::missing().with_max_record_payload_len(1024),
            )
        }),
        ("LayoutWriter::create_with_resource_limits", |p| {
            LayoutWriter::create_with_resource_limits(
                LayoutHardeningFormat::spec(),
                p,
                ReadLimits::missing().with_max_record_payload_len(1024),
            )
        }),
        ("LayoutWriter::create_trusted_unbounded", |p| {
            LayoutWriter::create_trusted_unbounded(
                LayoutHardeningFormat::spec().with_read_limits(ReadLimits::trusted_unbounded()),
                p,
            )
        }),
        (
            "FormatSpec::create_layout_writer_with_resource_limits",
            |p| {
                LayoutHardeningFormat::spec().create_layout_writer_with_resource_limits(
                    p,
                    ReadLimits::missing().with_max_record_payload_len(1024),
                )
            },
        ),
        ("FormatSpec::create_layout_writer_trusted_unbounded", |p| {
            LayoutHardeningFormat::spec()
                .with_read_limits(ReadLimits::trusted_unbounded())
                .create_layout_writer_trusted_unbounded(p)
        }),
        ("FormatSpec::create_layout_writer", |p| {
            LayoutHardeningFormat::spec().create_layout_writer(p)
        }),
    ];
    for (name, create) in creates {
        let path = temp_path("create_variant", "hard");
        cleanup(&path);
        let mut writer = create(&path)?;
        assert_eq!(writer.path(), &*path, "{name}");
        writer.write_segment(SegmentWrite::new("Data", &fields, &[], b"meta", b"raw"))?;
        writer.flush()?;
        drop(writer);
        assert_eq!(fs::read(&path)?, expected, "{name} wrote a different file");
        cleanup(&path);
    }

    // The ordinary creates refuse an unbounded spec.
    let path = temp_path("create_refused", "hard");
    cleanup(&path);
    assert!(matches!(
        LayoutWriter::create(unbounded, &path),
        Err(Error::TrustedUnboundedRequiresExplicitApi { .. })
    ));
    // A create-time limit is enforced on the writes that follow, whichever
    // variant carried it; a replacing limit can also loosen the declared one.
    let mut writer = LayoutWriter::create_with_limits(spec, &path, small_payload)?;
    assert_limit(
        writer.write_segment(SegmentWrite::new("Data", &fields, &[], b"12345", b"")),
        "record payload length",
    );
    drop(writer);
    let tight = spec.with_read_limits(small_payload);
    let mut writer = LayoutWriter::create_with_resource_limits(tight, &path, large_payload)?;
    writer.write_segment(SegmentWrite::new("Data", &fields, &[], b"12345", b""))?;
    drop(writer);
    let mut writer = tight.create_layout_writer_with_resource_limits(&path, large_payload)?;
    writer.write_segment(SegmentWrite::new("Data", &fields, &[], b"12345", b""))?;
    drop(writer);

    cleanup(&path);
    cleanup(&baseline);
    Ok(())
}

#[test]
fn array_f64_checks_complete_extent_before_allocation_or_cursor_movement() {
    let bytes = [0; 9];
    let mut cursor = BinaryCursor::new(&bytes, Endian::Little);
    assert_eq!(cursor.u8().expect("prefix byte"), 0);
    assert!(matches!(cursor.array_f64(2), Err(Error::UnexpectedEof)));
    assert_eq!(cursor.position(), 1);

    assert!(matches!(
        cursor.array_f64(usize::MAX),
        Err(Error::LengthOverflow { value: u64::MAX })
    ));
    assert_eq!(cursor.position(), 1);
}

#[test]
fn binary_cursor_materialization_ceiling_rejects_hostile_counts_before_allocation() {
    let bytes = [0; 16];
    let mut cursor = BinaryCursor::with_materialization_limit(&bytes, Endian::Little, 8);
    assert_eq!(cursor.materialization_limit(), 8);
    assert_eq!(cursor.materialization_remaining(), 8);

    assert!(matches!(
        cursor.array_f64(2),
        Err(Error::LimitExceeded {
            resource: "binary cursor materialization",
            actual: 16,
            limit: 8,
        })
    ));
    assert_eq!(cursor.position(), 0);

    assert!(matches!(
        cursor.array_f64(usize::MAX),
        Err(Error::LengthOverflow { value: u64::MAX })
    ));
    assert_eq!(cursor.position(), 0);
    assert_eq!(cursor.materialization_remaining(), 8);
}

#[test]
fn len_prefixed_string_checks_extent_and_ceiling_before_allocation() {
    let over_limit = [4, 0, b't', b'e', b's', b't'];
    let mut cursor = BinaryCursor::with_materialization_limit(&over_limit, Endian::Little, 3);
    assert!(matches!(
        cursor.len_prefixed_string::<u16>(),
        Err(Error::LimitExceeded {
            resource: "binary cursor materialization",
            actual: 4,
            limit: 3,
        })
    ));
    assert_eq!(cursor.position(), 0);

    let truncated = [u8::MAX, u8::MAX];
    let mut cursor =
        BinaryCursor::with_materialization_limit(&truncated, Endian::Little, usize::MAX);
    assert!(matches!(
        cursor.len_prefixed_string::<u16>(),
        Err(Error::UnexpectedEof)
    ));
    assert_eq!(cursor.position(), 0);
}

#[test]
fn adapter_temp_suffix_grammar_is_exact() -> varlit::Result<()> {
    let max = "a".repeat(32);
    for extension in ["bin", ".bin", "a.b", "a-b", "a_b", max.as_str()] {
        let input = AdapterInputFile::from_bytes(extension, b"payload")?;
        let path = input.path().to_path_buf();
        let normalized = extension.strip_prefix('.').unwrap_or(extension);
        let expected_suffix = format!(".{normalized}");
        assert!(
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with(&expected_suffix))
        );
        assert_eq!(fs::read(&path)?, b"payload");
        drop(input);
        assert!(!path.exists());
    }

    let too_long = "a".repeat(33);
    let invalid = [
        "",
        ".",
        "..",
        "..bin",
        "a..b",
        "-ab",
        "ab-",
        "_ab",
        "ab_",
        "a.b.",
        "a/b",
        "a\\b",
        "a:b",
        "a b",
        "a\tb",
        "a#b",
        "a\0b",
        "\u{e9}",
        too_long.as_str(),
    ];
    for extension in invalid {
        match AdapterInputFile::from_bytes(extension, b"payload") {
            Err(Error::InvalidAdapterExtension(actual)) => assert_eq!(actual, extension),
            Err(other) => panic!("unexpected error for {extension:?}: {other:?}"),
            Ok(input) => panic!("invalid extension produced {:?}", input.path()),
        }
    }
    Ok(())
}

#[test]
fn adapter_temp_paths_are_unique_and_hold_independent_bytes() -> varlit::Result<()> {
    let first = AdapterInputFile::from_bytes("bin", b"first")?;
    let second = AdapterInputFile::from_bytes("bin", b"second")?;
    let first_path = first.path().to_path_buf();
    let second_path = second.path().to_path_buf();

    assert_ne!(first_path, second_path);
    assert_eq!(fs::read(&first_path)?, b"first");
    assert_eq!(fs::read(&second_path)?, b"second");
    drop(first);
    assert!(!first_path.exists());
    assert!(second_path.exists());
    drop(second);
    assert!(!second_path.exists());
    Ok(())
}

#[test]
fn adapter_temp_path_lives_until_final_clone_is_dropped() -> varlit::Result<()> {
    let input = AdapterInputFile::from_bytes("dat", b"shared")?;
    let clone = input.clone();
    let path = input.path().to_path_buf();

    drop(input);
    assert!(path.exists());
    assert_eq!(fs::read(&path)?, b"shared");
    drop(clone);
    assert!(!path.exists());
    Ok(())
}

#[test]
fn adapter_caller_path_is_never_removed() -> varlit::Result<()> {
    let path = temp_path("caller_path", "dat");
    cleanup(&path);
    fs::write(&path, b"caller-owned")?;

    let input = AdapterInputFile::from_path(&path);
    let clone = input.clone();
    assert!(!input.is_temporary());
    assert_eq!(input.path(), path.as_path());
    drop(input);
    drop(clone);

    assert_eq!(fs::read(&path)?, b"caller-owned");
    cleanup(&path);
    Ok(())
}

fn data_fields(kind: u32) -> [LayoutFieldValue; 1] {
    [LayoutFieldValue::new("kind", LayoutValue::U32(kind))]
}

fn write_layout_data(path: &Path, metadata: &[u8], raw: &[u8]) -> varlit::Result<()> {
    let fields = data_fields(7);
    let mut writer = LayoutHardeningFormat::create_layout_writer(path)?;
    writer.write_segment(SegmentWrite::new("Data", &fields, &[], metadata, raw))?;
    writer.flush()?;
    Ok(())
}

fn assert_limit<T>(result: varlit::Result<T>, resource: &'static str) {
    assert!(matches!(
        result,
        Err(Error::LimitExceeded {
            resource: actual,
            ..
        }) if actual == resource
    ));
}

#[test]
fn binary_cursor_materialization_budget_is_cumulative() -> varlit::Result<()> {
    let bytes = [1, 0, b'a', 1, 0, b'b'];
    let mut cursor = BinaryCursor::with_materialization_limit(&bytes, Endian::Little, 1);
    assert_eq!(cursor.len_prefixed_string::<u16>()?, "a");
    assert_eq!(cursor.materialization_remaining(), 0);
    assert!(matches!(
        cursor.len_prefixed_string::<u16>(),
        Err(Error::LimitExceeded {
            resource: "binary cursor materialization",
            actual: 2,
            limit: 1,
        })
    ));
    Ok(())
}

fn assert_layout_poisoned<T>(result: varlit::Result<T>) {
    assert!(matches!(result, Err(Error::WriterPoisoned("layout"))));
}

struct TempPath {
    path: PathBuf,
    _dir: tempfile::TempDir,
}

impl std::ops::Deref for TempPath {
    type Target = PathBuf;

    fn deref(&self) -> &PathBuf {
        &self.path
    }
}

impl AsRef<Path> for TempPath {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

fn temp_path(name: &str, extension: &str) -> TempPath {
    static NEXT_PATH: AtomicU64 = AtomicU64::new(0);

    let unique = NEXT_PATH.fetch_add(1, Ordering::Relaxed);
    let dir = tempfile::tempdir().expect("create per-test temp directory");
    let path = dir.path().join(format!(
        "varlit_layout_adapter_hardening_{}_{}_{}.{}",
        std::process::id(),
        name,
        unique,
        extension
    ));
    TempPath { path, _dir: dir }
}

fn cleanup(path: &Path) {
    let _ = fs::remove_file(path);
    let mut lock = path.as_os_str().to_os_string();
    lock.push(".lock");
    let _ = fs::remove_file(PathBuf::from(lock));
}

/// Runs a read that fills a caller's buffer and returns the buffer.
fn read_bytes(fill: impl FnOnce(&mut Vec<u8>) -> varlit::Result<()>) -> varlit::Result<Vec<u8>> {
    let mut out = Vec::new();
    fill(&mut out)?;
    Ok(out)
}

#[test]
fn layout_reads_fill_a_dirty_buffer_exactly() -> varlit::Result<()> {
    let path = temp_path("into_dirty", "hard");
    cleanup(&path);
    write_layout_data(&path, b"metadata", b"raw bytes")?;
    let reader = LayoutHardeningFormat::spec().open_layout_reader(&path)?;
    let mut out = vec![0xee; 64];
    reader.read_metadata_into(0, &mut out)?;
    assert_eq!(out, b"metadata");
    out.resize(64, 0xee);
    reader.read_metadata_range_into(0, 2, 3, &mut out)?;
    assert_eq!(out, b"tad");
    out.resize(64, 0xee);
    reader.read_raw_into(0, &mut out)?;
    assert_eq!(out, b"raw bytes");
    out.resize(64, 0xee);
    reader.read_raw_range_into(0, 4, 5, &mut out)?;
    assert_eq!(out, b"bytes");
    // A range outside the region is refused.
    assert!(reader.read_raw_range_into(0, 5, 5, &mut out).is_err());
    assert!(reader.read_metadata_into(1, &mut out).is_err());
    drop(reader);
    cleanup(&path);
    Ok(())
}

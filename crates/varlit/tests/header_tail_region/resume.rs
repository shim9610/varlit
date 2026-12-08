// Resuming from the header: the chain and sequence a resumed writer continues,
// mapping, open cost, replacement and non-resident and extension blocks.

// Included by `header_tail_region.rs`, whose module it shares.

/// A writer resumed from the header table appends a chain the scan agrees with.
///
/// The point of the tails is to seed `prev_same_block_offset` for the next
/// append. A resume that adopted a wrong tail would produce a chain that is
/// silently short — every link checksums, and only a full walk notices. So this
/// resumes lazily, appends, and then compares the chain against the scan.
#[test]
fn a_writer_resumed_from_the_header_appends_a_chain_the_scan_agrees_with() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("resumed.varlit");
    write_samples(on_spec(), &path, 120)?;

    let (mut writer, source) = varlit::VarlitWriter::open_lazy_with_report(on_spec(), &path)?;
    assert_eq!(source, varlit::LazyOpenSource::HeaderTails);
    for value in 1000..1010 {
        writer.push(&Sample { value })?;
    }
    writer.flush()?;
    drop(writer);

    // The chain, walked from the tail the scan finds, must reach every Sample.
    let scanned = varlit::VarlitFile::open_readonly(on_spec(), &path)?;
    let samples = crate::pages::all_entries!(scanned)
        .iter()
        .filter(|entry| entry.block_id() == Sample::ID)
        .count();
    let walked = scanned.block_chain(Sample::ID)?.count();
    assert_eq!(
        walked, samples,
        "the chain must reach every Sample record, not stop at the resume point",
    );
    assert_eq!(samples, 130);
    Ok(())
}

/// A format that rewrites part of its header at every commit can still be
/// memory-mapped.
///
/// The mapping starts at the append log rather than at byte 0, so the bytes a
/// commit rewrites are outside every reference `MmapPayloads` constructs. What
/// this test can check is that the windows are still right; that no `&[u8]`
/// covers the header is an aliasing property, and ASan is the tool for it.
#[cfg(feature = "mmap")]
#[test]
fn a_header_tails_file_can_still_be_mapped() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("mapped.varlit");
    write_samples(on_spec(), &path, 60)?;

    let file = varlit::VarlitFile::open_readonly(on_spec(), &path)?;
    // SAFETY: nothing else holds this file open for writing for the duration.
    let mapped = unsafe { file.mmap_payloads()? };
    let mut compared = 0;
    for entry in crate::pages::all_entries!(file) {
        if entry.block_id() != Sample::ID {
            continue;
        }
        let mut stored = Vec::new();
        file.read_payload_into(&entry, &mut stored)?;
        assert_eq!(
            mapped.payload_window(&entry)?,
            stored,
            "the mapped window must be the payload the indexed read returns",
        );
        compared += 1;
    }
    assert_eq!(compared, 60);
    Ok(())
}

/// What the route costs at open, in records framed.
///
/// The number that matters is that it does not move with the file. A scan
/// frames every record; this frames the commit marker, whatever follows it, and
/// one record per distinct block id — all three bounded by the *declaration*.
#[cfg(feature = "__test-fault-injection")]
#[test]
fn the_open_cost_does_not_move_with_the_file() -> varlit::Result<()> {
    fn framed<T>(body: impl FnOnce() -> T) -> (T, u64) {
        let before = varlit::VarlitFile::records_framed();
        let value = body();
        (value, varlit::VarlitFile::records_framed() - before)
    }

    let directory = tempfile::tempdir()?;
    let mut costs = Vec::new();
    for records in [200u32, 2_000] {
        let path = directory.path().join(format!("cost-{records}.varlit"));
        write_samples(on_spec(), &path, records)?;

        let (_, scan) = framed(|| {
            varlit::VarlitFile::open_readonly(on_spec(), &path).expect("the scanning open")
        });
        let ((_, source), lazy) = framed(|| {
            varlit::VarlitFile::open_readonly_lazy_with_report(on_spec(), &path)
                .expect("the header route")
        });
        assert_eq!(source, varlit::LazyOpenSource::HeaderTails);
        assert!(
            scan >= u64::from(records),
            "the scan frames every record: {scan} for {records}",
        );
        costs.push(lazy);
    }

    assert_eq!(
        costs[0], costs[1],
        "a ten-fold larger file must frame the same number of records: {costs:?}",
    );
    // Pinned, so a change that starts framing more has to say so here: the
    // commit marker, plus one per distinct block id in the table.
    assert_eq!(
        costs[0], 4,
        "marker + Sample + Note + the marker's own tail"
    );
    Ok(())
}

/// The region needs a commit marker to name, so it needs the policy that
/// produces one.
///
/// Measured before this refusal existed: under `CommitPolicy::None`, five
/// flushes over a hundred records left **both slots at `count = 0`,
/// `generation = 0`** — `commit_durable` refuses a markerless policy outright
/// and `flush` writes a marker only under `marker_on_flush`, so there is never
/// anything for a slot to name. The option would cost its bytes and its schema
/// hash and do nothing, which is the one thing an option here may not do.
#[test]
fn the_region_requires_a_commit_marker_to_name() {
    for policy in [
        varlit::CommitPolicy::None,
        varlit::CommitPolicy::RecordFooter,
    ] {
        let error = on_spec()
            .with_commit_policy(policy)
            .validate()
            .expect_err("a markerless policy never warms the region");
        assert!(
            matches!(
                error,
                varlit::Error::InvalidFormatSpec(
                    "header_tails requires a transaction_marker commit policy"
                )
            ),
            "{policy:?}: {error:?}",
        );
    }
    // Explicit markers are fine: `commit()` writes one, so a commit point
    // exists even though `flush` does not make it.
    on_spec()
        .with_commit_policy(varlit::CommitPolicy::TransactionMarker(
            varlit::TransactionMarkerMode::Explicit,
        ))
        .validate()
        .expect("an explicit marker is still a marker");
}

/// A whole-generation replacement publishes a **cold** region.
///
/// `replace_block` moves every record after the replaced one by a uniform
/// delta, so carrying the table forward would publish offsets that are each
/// wrong by that delta — and wrong in the worst way, since they still frame a
/// real record, just the wrong one. `header_extensions_for_replacement` resets
/// the region for exactly that reason, and until a commit could warm the region
/// there was nothing for the reset to do, so this could not be written.
#[test]
fn a_replacement_publishes_a_cold_region() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("replaced.varlit");
    write_samples(on_spec(), &path, 100)?;

    let slot_len =
        SLOT_HEADER_LEN + (declared_blocks() + RESERVED_ENTRIES) * ENTRY_LEN + SLOT_CRC_LEN;
    let warm_slots = |bytes: &[u8]| -> usize {
        let at = find_region(bytes).expect("the region is in the header");
        (0..SLOTS)
            .map(|slot| slot_fields(bytes, at + BLOCK_FRAMING_LEN + slot * slot_len, slot_len))
            .filter(|fields| fields.checksum_matches && fields.count > 0)
            .count()
    };

    // The premise: the file really carries a warm table before the replacement.
    let before = std::fs::read(&path)?;
    assert!(
        warm_slots(&before) > 0,
        "the fixture must be warm or this test proves nothing",
    );

    // Replace a Note with a longer one, so every later record moves.
    //
    // The index is the ordinal among `Note`'s records — `ReplacementTarget::resolve`
    // resolves it per block type — not a position in the resident index.
    let mut writer = varlit::VarlitWriter::open(on_spec(), &path)?;
    writer.replace_block(
        0,
        &Note {
            body: "a replacement long enough to move every record after it".into(),
        },
    )?;
    drop(writer);

    let after = std::fs::read(&path)?;
    assert_eq!(
        warm_slots(&after),
        0,
        "a published generation must carry a cold region: every offset the old \
         table held moved by the replacement's delta",
    );

    // And the file is still readable, by the route the cold region forces.
    let (file, source) =
        varlit::VarlitFile::open_readonly_lazy_or_scan_with_report(on_spec(), &path)?;
    assert_eq!(source, varlit::LazyOpenSource::FullScan);
    let scanned = varlit::VarlitFile::open_readonly(on_spec(), &path)?;
    for block in [Sample::ID, Note::ID] {
        assert_eq!(
            file.block_tail_offset(block),
            scanned.block_tail_offset(block),
        );
    }
    Ok(())
}

/// An explicit-marker format is allowed, and it works — which is not obvious.
///
/// `validate` permits `TransactionMarker(Explicit)` and one test asserts the
/// declaration is valid, but nothing wrote a file with it. Under Explicit,
/// `flush` does **not** write a commit marker and `commit()` does, while
/// `close_commit_point` — and so the region write — runs on both. So a flush
/// rewrites the slot for a commit point whose marker is older than the records
/// just written, and the question is whether the reader then does something
/// sensible.
///
/// It does, and for a reason worth stating: `commit_offset` comes from
/// `block_tails.tail(COMMIT_BLOCK_ID)`, which is the newest marker in the file
/// whatever the caller last called. So the slot is never internally
/// inconsistent; a flush merely makes it describe a commit point the file has
/// since grown past, and the forward walk catches exactly that.
#[test]
fn an_explicit_marker_format_resumes_from_the_header() -> varlit::Result<()> {
    let spec = on_spec().with_commit_policy(varlit::CommitPolicy::TransactionMarker(
        varlit::TransactionMarkerMode::Explicit,
    ));
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("explicit.varlit");

    let mut writer = spec.create(&path)?;
    for value in 0..40 {
        writer.push(&Sample { value })?;
    }
    writer.commit()?;
    drop(writer);

    // Committed and nothing after it: the table describes the file exactly.
    let (file, source) = varlit::VarlitFile::open_readonly_lazy_or_scan_with_report(spec, &path)?;
    assert_eq!(source, varlit::LazyOpenSource::HeaderTails);
    let scanned = varlit::VarlitFile::open_readonly(spec, &path)?;
    assert_eq!(
        file.block_tail_offset(Sample::ID),
        scanned.block_tail_offset(Sample::ID),
    );
    drop(file);
    drop(scanned);

    // Now append and *flush* without committing. `flush` writes no marker here,
    // so the newest marker is the one before these records — and the forward
    // walk no longer reaches the end of the file.
    let mut writer = varlit::VarlitWriter::open(spec, &path)?;
    for value in 40..60 {
        writer.push(&Sample { value })?;
    }
    writer.flush()?;
    drop(writer);

    let (file, source) = varlit::VarlitFile::open_readonly_lazy_or_scan_with_report(spec, &path)?;
    assert_eq!(
        source,
        varlit::LazyOpenSource::FullScan,
        "records past the last marker must take the table out of use",
    );
    let scanned = varlit::VarlitFile::open_readonly(spec, &path)?;
    assert_eq!(
        file.block_tail_offset(Sample::ID),
        scanned.block_tail_offset(Sample::ID),
        "and the fallback answers what the file actually holds",
    );

    // Commit, and the table is current again.
    drop(file);
    drop(scanned);
    let mut writer = varlit::VarlitWriter::open(spec, &path)?;
    writer.commit()?;
    drop(writer);
    let (_, source) = varlit::VarlitFile::open_readonly_lazy_or_scan_with_report(spec, &path)?;
    assert_eq!(source, varlit::LazyOpenSource::HeaderTails);
    Ok(())
}

/// A lazily opened handle refuses to map, by name.
///
/// `mmap_payloads` maps the *resident* index, and the header route deliberately
/// keeps none. Before this refusal it answered `Ok` with zero entries on a file
/// holding sixty-five records — `is_empty()` true, every window `None`, nothing
/// to distinguish "this handle cannot answer that" from "the file is empty".
/// The caller most likely to hit it is the one this option exists for: someone
/// resuming a very large file cheaply and then mapping it.
#[cfg(feature = "mmap")]
#[test]
fn a_lazily_opened_handle_maps_every_record_by_walking_the_file() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("lazy-map.varlit");
    write_samples(on_spec(), &path, 60)?;

    // The premise: the file is not empty, and the scanning handle maps it.
    let scanned = varlit::VarlitFile::open_readonly(on_spec(), &path)?;
    let records = crate::pages::all_entries!(scanned).len();
    assert!(records > 0);
    let mapped = unsafe { scanned.mmap_payloads()? };
    assert_eq!(mapped.len(), records);
    drop(mapped);
    drop(scanned);

    let (lazy, source) = varlit::VarlitFile::open_readonly_lazy_with_report(on_spec(), &path)?;
    assert_eq!(source, varlit::LazyOpenSource::HeaderTails);
    // SAFETY: nothing else holds this file open for writing.
    // No kept list, so the mapping walks the file; it maps every record the
    // scanning handle did, and never answers "empty".
    let mapped = unsafe { lazy.mmap_payloads()? };
    assert_eq!(mapped.len(), records);
    Ok(())
}

/// A non-resident block's tail reaches the region, and the chain survives a
/// resume.
///
/// This is the combination with the worst failure mode the option permits. A
/// non-resident block's records are reachable **only** through
/// `prev_same_block_offset` — `validate` calls a non-resident block without the
/// chain "a block written into a hole" — so the region is the only thing that
/// tells a lazy open where that chain starts. If the table were built from the
/// resident index instead of from `block_tails`, that entry would simply be
/// absent, a resumed writer would append with `prev_same_block_offset: None`,
/// and every earlier record of the block would become unreachable with every
/// link's checksum intact.
#[test]
fn a_non_resident_blocks_tail_is_in_the_region() -> varlit::Result<()> {
    const NOTES_NON_RESIDENT: &[varlit::BlockResidencyDescriptor] =
        &[varlit::BlockResidencyDescriptor::new(91, false)];
    let spec = on_spec().with_block_residency(NOTES_NON_RESIDENT);

    let directory = tempfile::tempdir()?;
    let path = directory.path().join("non-resident.varlit");
    let mut writer = spec.create(&path)?;
    for value in 0..120u32 {
        writer.push(&Sample { value })?;
        writer.push(&Note {
            body: format!("note {value}"),
        })?;
        if value % 30 == 29 {
            writer.flush()?;
        }
    }
    writer.flush()?;
    drop(writer);

    // The premise: `Note` really is absent from the resident index.
    let scanned = varlit::VarlitFile::open_readonly(spec, &path)?;
    assert!(
        !crate::pages::all_entries!(scanned)
            .iter()
            .any(|entry| entry.block_id() == Note::ID),
        "the fixture must declare Note non-resident or this test proves nothing",
    );
    let scanned_tail = scanned
        .block_tail_offset(Note::ID)
        .expect("the chain still knows where the block ends");
    drop(scanned);

    let (lazy, source) = varlit::VarlitFile::open_readonly_lazy_with_report(spec, &path)?;
    assert_eq!(source, varlit::LazyOpenSource::HeaderTails);
    assert_eq!(
        lazy.block_tail_offset(Note::ID),
        Some(scanned_tail),
        "the region must carry a non-resident block's tail; it is the only route \
         back to that block's records",
    );
    assert_eq!(lazy.block_chain(Note::ID)?.count(), 120);
    drop(lazy);

    // And a writer resumed through the header keeps the chain whole.
    let mut writer = varlit::VarlitWriter::open_lazy(spec, &path)?;
    for value in 1000..1010u32 {
        writer.push(&Note {
            body: format!("resumed {value}"),
        })?;
    }
    writer.flush()?;
    drop(writer);

    let scanned = varlit::VarlitFile::open_readonly(spec, &path)?;
    assert_eq!(
        scanned.block_chain(Note::ID)?.count(),
        130,
        "the resumed appends must extend the chain, not restart it",
    );
    Ok(())
}

/// A format declaring *both* extension blocks, so the published plan's SUM is
/// pinned and not only each term alone.
///
/// `native_file_header_plan_extension_len` adds the file-explicit compression
/// block's length to the region's. `compression.rs` pins the first term with no
/// region present and the test above pins the second with no compression, so an
/// either/or rewrite of that function would leave both green while reporting a
/// header 28 bytes short for a format that declares both — a wrong answer from
/// `effective_layout`, contradicted by the `file_header_len` beside it.
///
/// The 28 is restated rather than imported, like the rest of the geometry here:
/// `FILE_EXPLICIT_COMPRESSION_HEADER_LEN` is private, and a test sharing the
/// writer's constant would agree with a change to it.
#[cfg(feature = "compression-zstd")]
mod both_extension_blocks {
    use super::{
        BLOCK_FRAMING_LEN, ENTRY_LEN, Note, RESERVED_ENTRIES, SLOT_CRC_LEN, SLOT_HEADER_LEN, SLOTS,
        Sample, find_region,
    };
    use varlit::{
        LayoutPlanFieldSource, LayoutPlanFieldType, LayoutPlanLen, LayoutPlanPartKind,
        varlit_format,
    };

    /// `VCHD`'s framed length: it predates the block framing and carries no
    /// length prefix, so this is its magic plus its fixed payload.
    const COMPRESSION_BLOCK_LEN: usize = 4 + (1 + 1 + 1 + 1 + 4 + 8 + 8);

    varlit_format! {
        pub struct BothFormat {
            magic: b"VBOTHEXT";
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
            integrity: crc32;
            index: header_tails;
            commit: transaction_marker(on_flush);
            compression: variable_blocks(
                zstd,
                level = fast,
                header = file_explicit,
                min_len = 32,
                only_if_smaller = true,
                max_len = 1048576,
            );
            blocks: [Sample, Note];
        }
    }

    fn region_len() -> usize {
        let capacity = BothFormat::spec().blocks().len() + RESERVED_ENTRIES;
        BLOCK_FRAMING_LEN + SLOTS * (SLOT_HEADER_LEN + capacity * ENTRY_LEN + SLOT_CRC_LEN)
    }

    #[test]
    fn the_plan_sums_both_extension_blocks() -> varlit::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("both.varlit");
        let mut writer = BothFormat::spec().create(&path)?;
        for value in 0..40u32 {
            writer.push(&Sample { value })?;
            writer.push(&Note {
                body: format!("a body long enough to be worth compressing {value}"),
            })?;
        }
        writer.flush()?;
        drop(writer);

        let bytes = std::fs::read(&path)?;
        // Both blocks are really there, in this order.
        let compression_at = bytes
            .windows(4)
            .position(|window| window == b"VCHD")
            .expect("the format declares file-explicit compression");
        let region_at = find_region(&bytes).expect("and the region");
        assert_eq!(region_at, compression_at + COMPRESSION_BLOCK_LEN);

        let plan = BothFormat::spec().effective_layout();
        let LayoutPlanPartKind::FileHeader(header) = &plan.parts[0].kind else {
            panic!("the native preset publishes a file header part");
        };
        let extensions = header
            .fields
            .iter()
            .find(|field| field.name == "extensions")
            .expect("a plan for a format with extensions has the field");
        assert_eq!(
            extensions.ty,
            LayoutPlanFieldType::Bytes {
                len: LayoutPlanLen::Fixed(
                    (COMPRESSION_BLOCK_LEN + region_len() + super::published_end_len(&bytes))
                        as u64
                )
            },
            "the plan must sum both blocks, not report either alone",
        );
        assert!(matches!(
            extensions.source,
            LayoutPlanFieldSource::Native("file_header_extension_region"),
        ));

        // And the plan's total still lands where the file's header ends.
        let declared =
            u32::from_le_bytes(bytes[region_at + 4..region_at + 8].try_into().unwrap()) as usize;
        let header_end =
            region_at + BLOCK_FRAMING_LEN + declared + super::published_end_len(&bytes);
        let planned: u64 = header
            .fields
            .iter()
            .map(|field| match field.ty {
                LayoutPlanFieldType::U8 => 1,
                LayoutPlanFieldType::U16 => 2,
                LayoutPlanFieldType::U32 => 4,
                LayoutPlanFieldType::U64 => 8,
                LayoutPlanFieldType::Bytes {
                    len: LayoutPlanLen::Fixed(len),
                } => len,
                ref other => panic!("unexpected field type: {other:?}"),
            })
            .sum();
        assert_eq!(planned, header_end as u64);

        // A two-block extension region had never been written; check it opens.
        let (_, source) =
            varlit::VarlitFile::open_readonly_lazy_with_report(BothFormat::spec(), &path)?;
        assert_eq!(source, varlit::LazyOpenSource::HeaderTails);
        Ok(())
    }
}

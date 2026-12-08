// What the declaration fixes: the option off, the schema hash, the DSL keyword,
// the region length, slot warming and framing, required policies and the
// published layout plan.

// Included by `header_tail_region.rs`, whose module it shares.

#[test]
fn the_option_is_inert_when_it_is_off() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let first = directory.path().join("a.varlit");
    let second = directory.path().join("b.varlit");
    write_samples(off_spec(), &first, 200)?;
    write_samples(off_spec(), &second, 200)?;

    assert!(!off_spec().index_policy().header_tails());
    assert_eq!(std::fs::read(&first)?, std::fs::read(&second)?);
    assert!(
        find_region(&std::fs::read(&first)?).is_none(),
        "a file written with the option off carries no region",
    );

    // The schema hash a declaration without this option computes, pinned. The
    // flag occupies a bit that was zero before it existed, so a spec that
    // leaves it off must hash to exactly what it hashed to then; this is the
    // assertion that catches a change to that.
    assert_eq!(off_spec().computed_schema_hash(), OFF_SCHEMA_HASH);
    Ok(())
}

/// Filled in from the first run and pinned; see the test above.
const OFF_SCHEMA_HASH: u64 = 16_450_116_677_799_716_449;

#[test]
fn turning_it_on_changes_the_schema_hash_and_the_file_it_describes() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let off = directory.path().join("off.varlit");
    let on = directory.path().join("on.varlit");
    write_samples(off_spec(), &off, 200)?;
    write_samples(on_spec(), &on, 200)?;

    // The region lives in the header, so `append_log_start` and every record
    // offset after it move. A build that ignored the flag would compute a
    // different append log start and fail somewhere unrelated, which is why
    // this is hashed rather than left to the manifest.
    assert_ne!(
        off_spec().computed_schema_hash(),
        on_spec().computed_schema_hash()
    );

    // And the two are not interchangeable on disk.
    assert!(matches!(
        varlit::VarlitFile::open_readonly(off_spec(), &on),
        Err(varlit::Error::SchemaHashMismatch { .. })
    ));
    assert!(matches!(
        varlit::VarlitFile::open_readonly(on_spec(), &off),
        Err(varlit::Error::SchemaHashMismatch { .. })
    ));
    Ok(())
}

#[test]
fn the_dsl_keyword_produces_the_builder_policy() {
    let dsl = TailFormatOn::spec().index_policy();
    assert!(dsl.header_tails());
    // The keyword turns the chain on with it: a tail offset is an entry point
    // to `prev_same_block_offset`, and without it there is nothing to follow.
    assert!(dsl.block_offset_chain());
    assert_eq!(
        dsl,
        off_spec().index_policy().with_header_tails(true),
        "the keyword and the builder must produce the same policy",
    );
}

#[test]
fn the_region_length_is_fixed_by_the_declaration() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let off = directory.path().join("off.varlit");
    let on = directory.path().join("on.varlit");
    write_samples(off_spec(), &off, 200)?;
    write_samples(on_spec(), &on, 200)?;

    let on_bytes = std::fs::read(&on)?;
    let offset = find_region(&on_bytes).expect("the region is in the header");
    let declared =
        u32::from_le_bytes(on_bytes[offset + 4..offset + 8].try_into().unwrap()) as usize;
    assert_eq!(declared + BLOCK_FRAMING_LEN, expected_region_len());

    // Two files with identical content differ by exactly the region, which is
    // the claim that the region costs a constant and not a rate.
    assert_eq!(
        on_bytes.len() - std::fs::read(&off)?.len(),
        expected_region_len(),
    );
    Ok(())
}

#[test]
fn the_region_starts_cold_and_a_commit_warms_exactly_one_slot() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let capacity = declared_blocks() + RESERVED_ENTRIES;
    let slot_len = SLOT_HEADER_LEN + capacity * ENTRY_LEN + SLOT_CRC_LEN;

    // A file that has never reached a commit point. `flush` writes a marker
    // only when there is uncommitted work, so a writer that pushed nothing
    // leaves the region exactly as create wrote it.
    let cold_path = directory.path().join("cold.varlit");
    drop(on_spec().create(&cold_path)?);
    let cold = std::fs::read(&cold_path)?;
    let cold_at = find_region(&cold).expect("the region is in the header");
    for slot in 0..SLOTS {
        let start = cold_at + BLOCK_FRAMING_LEN + slot * slot_len;
        let fields = slot_fields(&cold, start, slot_len);
        assert_eq!(fields.version, 1);
        assert_eq!(fields.flags, 0, "no flag is set on a cold slot");
        assert_eq!(fields.capacity as usize, capacity);
        assert_eq!(
            fields.count, 0,
            "slot {slot} claims a tail before anything has written one",
        );
        assert_eq!(fields.generation, 0);
        assert_eq!(fields.commit_offset, 0);
        assert!(fields.checksum_matches, "slot {slot}'s checksum covers it");
    }

    // And a file that has committed. Exactly one slot is warm, because a slot
    // records the file as of one commit point and only the newest one can still
    // describe the file that is there.
    let warm_path = directory.path().join("warm.varlit");
    write_samples(on_spec(), &warm_path, 200)?;
    let warm = std::fs::read(&warm_path)?;
    let warm_at = find_region(&warm).expect("the region is in the header");
    let slots: Vec<SlotFields> = (0..SLOTS)
        .map(|slot| {
            slot_fields(
                &warm,
                warm_at + BLOCK_FRAMING_LEN + slot * slot_len,
                slot_len,
            )
        })
        .collect();
    for (index, fields) in slots.iter().enumerate() {
        assert!(
            fields.checksum_matches,
            "slot {index} must checksum whether it is the newest or not",
        );
    }
    let newest = slots
        .iter()
        .max_by_key(|fields| fields.generation)
        .expect("two slots");
    assert!(newest.generation > 0, "a commit advances the generation");
    assert!(newest.count > 0, "a commit writes a table");
    assert!(
        (newest.count as usize) <= capacity,
        "a table never claims more than the capacity fixed at create",
    );
    assert_eq!(newest.flags, 0, "the table fit, so no overflow flag");
    // The one field that makes the table checkable: it must name a real offset
    // inside the file, not zero.
    assert!(
        newest.commit_offset > 0 && (newest.commit_offset as usize) < warm.len(),
        "commit_offset must name a record of this file",
    );
    Ok(())
}

struct SlotFields {
    version: u16,
    flags: u16,
    capacity: u32,
    count: u32,
    generation: u64,
    commit_offset: u64,
    checksum_matches: bool,
}

/// Decodes one slot straight out of the file's bytes.
///
/// Field offsets are written out rather than derived from the writer's
/// constants, for the reason the geometry above is: a test that shares the
/// writer's arithmetic agrees with a change to it, including a wrong one.
fn slot_fields(bytes: &[u8], start: usize, slot_len: usize) -> SlotFields {
    let u16_at =
        |at: usize| u16::from_le_bytes(bytes[start + at..start + at + 2].try_into().unwrap());
    let u32_at =
        |at: usize| u32::from_le_bytes(bytes[start + at..start + at + 4].try_into().unwrap());
    let u64_at =
        |at: usize| u64::from_le_bytes(bytes[start + at..start + at + 8].try_into().unwrap());
    let body_end = start + slot_len - SLOT_CRC_LEN;
    SlotFields {
        version: u16_at(0),
        flags: u16_at(2),
        capacity: u32_at(4),
        count: u32_at(8),
        generation: u64_at(12),
        commit_offset: u64_at(20),
        checksum_matches: u32::from_le_bytes(
            bytes[body_end..body_end + SLOT_CRC_LEN].try_into().unwrap(),
        ) == crc32(&bytes[start..body_end]),
    }
}

/// The contents of this block are the file's to change; its framing is not.
///
/// Every other known header block is compared byte for byte at open, which is
/// what makes a header a fixed description. This one cannot be — its whole
/// purpose is to be rewritten as the file grows — so an open five commits later
/// legitimately sees bytes no spec would produce. That relaxation has to be
/// exactly as wide as it needs to be, so this asserts both halves.
#[test]
fn the_region_contents_may_drift_but_its_framing_may_not() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("drift.varlit");
    write_samples(on_spec(), &path, 200)?;
    let original = std::fs::read(&path)?;
    let offset = find_region(&original).expect("the region is in the header");

    // A payload byte: accepted.
    let mut drifted = original.clone();
    drifted[offset + BLOCK_FRAMING_LEN + 8] ^= 0xFF;
    let drifted_path = directory.path().join("payload.varlit");
    std::fs::write(&drifted_path, &drifted)?;
    varlit::VarlitFile::open_readonly(on_spec(), &drifted_path)
        .expect("a changed region payload is what this option exists to produce");

    // The declared length: refused. Everything derived from `header_len` —
    // `append_log_start` and so every record offset — rides on this number.
    let mut relengthed = original.clone();
    relengthed[offset + 4] = relengthed[offset + 4].wrapping_add(1);
    let relengthed_path = directory.path().join("length.varlit");
    std::fs::write(&relengthed_path, &relengthed)?;
    assert!(
        varlit::VarlitFile::open_readonly(on_spec(), &relengthed_path).is_err(),
        "a region that changed length must not open",
    );

    // The magic: refused. A block this build does not know is skipped, so this
    // reads as "the region this spec requires is missing".
    let mut remagicked = original.clone();
    remagicked[offset + 3] = b'X';
    let remagicked_path = directory.path().join("magic.varlit");
    std::fs::write(&remagicked_path, &remagicked)?;
    assert!(
        varlit::VarlitFile::open_readonly(on_spec(), &remagicked_path).is_err(),
        "a spec that declares the region must not open a file without it",
    );
    Ok(())
}

#[test]
fn the_region_requires_the_chain_it_hands_out_entry_points_to() {
    // `with_header_tails` turns the chain on; putting it back off afterwards
    // is the shape a hand-built policy can take.
    let spec = off_spec().with_index_policy(
        off_spec()
            .index_policy()
            .with_header_tails(true)
            .with_block_offset_chain(false),
    );
    let directory = tempfile::tempdir().expect("tempdir");
    let error = spec
        .create(directory.path().join("refused.varlit"))
        .expect_err("header_tails without the chain is refused");
    assert!(
        matches!(
            error,
            varlit::Error::InvalidFormatSpec("header_tails requires block_offset_chain")
        ),
        "{error:?}",
    );
}

/// The region and a matrix declaration are refused together, deliberately.
///
/// The region needs a checksum, so it needs the policy that provides one.
///
/// The failure mode this guards against is unlike every other structure's: the
/// region is overwritten in place over a live file, and its slot length never
/// changes, so a torn write leaves a region that frames perfectly and names
/// records that are not where it says. Only the per-slot checksum separates
/// that from a good write.
#[test]
fn the_region_requires_a_crc32_integrity_policy() {
    let spec = off_spec()
        .with_integrity_policy(varlit::IntegrityPolicy::None)
        .with_index_policy(off_spec().index_policy().with_header_tails(true));
    let error = spec.validate().expect_err("refused without a checksum");
    assert!(
        matches!(
            error,
            varlit::Error::InvalidFormatSpec("header_tails requires a crc32 integrity policy")
        ),
        "{error:?}",
    );
}

/// The published layout plan must describe the header the writer actually
/// emits, region included.
///
/// `FormatSpec::effective_layout` is where a tool outside this crate learns
/// where the file header ends and the first record begins, and
/// `schema_debug_dump` prints the same plan. The plan derived its extension
/// length from a function that knew only about the compression block, so for a
/// `header_tails` format it omitted the `extensions` field entirely and put the
/// end of the header inside the region — a wrong answer from a public accessor,
/// contradicted by the `file_header_len` sitting beside it in the same returned
/// struct, which is read from the real file.
///
/// The assertion is against the FILE, not against a restatement of the plan's
/// own arithmetic: the previous guard compared the plan with itself and passed.
#[test]
fn the_published_layout_plan_describes_the_header_the_writer_writes() -> varlit::Result<()> {
    use varlit::{LayoutPlanFieldSource, LayoutPlanFieldType, LayoutPlanLen, LayoutPlanPartKind};

    let directory = tempfile::tempdir()?;
    let path = directory.path().join("plan.varlit");
    write_samples(on_spec(), &path, 40)?;
    let bytes = std::fs::read(&path)?;

    let plan = on_spec().effective_layout();
    let LayoutPlanPartKind::FileHeader(header) = &plan.parts[0].kind else {
        panic!("the native preset publishes a file header part");
    };

    let extensions = header
        .fields
        .iter()
        .find(|field| field.name == "extensions")
        .expect("a format declaring the region has an extension field in its plan");
    assert_eq!(
        extensions.ty,
        LayoutPlanFieldType::Bytes {
            len: LayoutPlanLen::Fixed((expected_region_len() + published_end_len(&bytes)) as u64)
        },
    );
    assert!(matches!(
        extensions.source,
        LayoutPlanFieldSource::Native("file_header_extension_region"),
    ));

    // And the sum of the plan's fields is where the first record starts. The
    // region's declared length comes off the file, so this compares the plan
    // against the bytes rather than against the constants above.
    let offset = find_region(&bytes).expect("the region is in the header");
    let declared = u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into().unwrap()) as usize;
    let header_end = offset + BLOCK_FRAMING_LEN + declared + published_end_len(&bytes);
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
            ref other => panic!("unexpected field type in the native file header: {other:?}"),
        })
        .sum();
    assert_eq!(
        planned, header_end as u64,
        "the plan's header length must be where the file's header actually ends",
    );
    Ok(())
}

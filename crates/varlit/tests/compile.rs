/// Whether the caller has asked for the `.stderr`-comparing cases to be skipped.
///
/// A `compile_fail` case compares rustc's *diagnostic prose* against a checked-in
/// snapshot, so a snapshot can only ever match one compiler. rustc renamed one
/// `E0599` phrase — "no function or associated item named" became "no associated
/// function or constant named" — and that alone turned two enforcement fixtures
/// red on CI's moving `stable` while they passed on the pinned MSRV that the
/// snapshots were taken against and that the local gate uses. Blessing the newer
/// wording would simply move the failure onto every developer machine.
///
/// So the snapshots are owned by ONE toolchain: the declared MSRV. The pinned
/// `msrv` CI job runs the whole suite and is where these cases are gated; the
/// moving-`stable` job sets `VARLIT_SKIP_UI_SNAPSHOTS=1` and skips them, because
/// what it exists to catch is a break on a newer compiler, not a reworded
/// diagnostic. Unset by default, so a plain `cargo test` still runs them.
///
/// The sanitizer job sets it for a second, unrelated reason: `trybuild` runs
/// the fixtures by spawning nested cargo builds, and those children inherit
/// `RUSTFLAGS=-Zsanitizer=address` without the `-Zbuild-std` that makes it
/// linkable — every fixture fails on build machinery, not on the contract it
/// pins. A sanitizer has nothing to observe in a compile-time test anyway;
/// the plain-CI jobs run these cases uninstrumented.
///
/// `pass` cases are unaffected — they assert compilation succeeds and compare no
/// text — but they live in the same test function as the `compile_fail` ones,
/// so a skipped test function skips both. The `msrv` job covers them.
fn ui_snapshots_skipped() -> bool {
    match std::env::var("VARLIT_SKIP_UI_SNAPSHOTS") {
        Ok(value) => !value.is_empty() && value != "0",
        Err(_) => false,
    }
}

/// Prints why a UI test function returned without asserting anything, so a green
/// run that skipped them cannot be mistaken for a green run that checked them.
fn note_ui_snapshots_skipped(which: &str) {
    println!(
        "{which}: skipped because VARLIT_SKIP_UI_SNAPSHOTS is set. These cases \
         compare rustc diagnostic text against snapshots taken on the declared \
         MSRV; the pinned `msrv` CI job is where they are gated."
    );
}

/// The two batches of one test function: the fixtures a type check settles,
/// and the fixtures that have to be built.
///
/// They are separate `TestCases` because trybuild runs a batch with no `pass`
/// case as one `cargo check` over all of its fixtures, and a batch that has
/// one as a `cargo build` per fixture.
struct Batches {
    checked: trybuild::TestCases,
    built: trybuild::TestCases,
}

impl Batches {
    fn new() -> Self {
        Self {
            checked: trybuild::TestCases::new(),
            built: trybuild::TestCases::new(),
        }
    }

    /// A fixture whose error a type check reports.
    fn compile_fail(&self, path: &str) {
        self.checked.compile_fail(path);
    }

    /// A fixture whose error is a constant evaluated only when code is
    /// generated: `cargo check` accepts it, so it goes with the fixtures that
    /// are built. The batch must also hold a `pass` case, or trybuild would
    /// only check it.
    fn compile_fail_at_codegen(&self, path: &str) {
        self.built.compile_fail(path);
    }

    fn pass(&self, path: &str) {
        self.built.pass(path);
    }

    /// Runs both batches. A `TestCases` runs when it is dropped and does not
    /// run while its thread is panicking, so the first batch's failure is held
    /// until the second has run too.
    fn run(self) {
        let Self { checked, built } = self;
        let failed =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(checked))).err();
        drop(built);
        if let Some(panic) = failed {
            std::panic::resume_unwind(panic);
        }
    }
}

#[test]
fn macro_compile_contracts() {
    if ui_snapshots_skipped() {
        note_ui_snapshots_skipped("macro_compile_contracts");
        return;
    }
    let tests = Batches::new();
    tests.compile_fail("tests/ui/fail_builtin_codec_constructor.rs");
    tests.compile_fail("tests/ui/fail_stream_handles_deprecated.rs");
    tests.compile_fail("tests/ui/fail_builtin_codec_evidence_reuse.rs");
    tests.compile_fail("tests/ui/fail_ring_bytes_without_ring.rs");
    tests.compile_fail("tests/ui/fail_ring_bytes_out_of_range.rs");
    tests.compile_fail("tests/ui/fail_keyed_storage_too_many_types.rs");
    tests.compile_fail("tests/ui/fail_ring_growth_without_ring.rs");
    tests.compile_fail("tests/ui/fail_finite_key_limit.rs");
    tests.compile_fail("tests/ui/fail_finite_key_hash.rs");
    tests.compile_fail("tests/ui/fail_finite_key_raw_fields.rs");
    tests.pass("tests/ui/pass_basic.rs");
    tests.pass("tests/ui/pass_policies.rs");
    tests.pass("tests/ui/pass_format_dsl.rs");
    tests.pass("tests/ui/pass_matrix_aux.rs");
    // Fault injection re-exports ResidentIndex through enforcement_probe, so
    // rustc names that path in the same !Sync diagnostic. Keep both feature
    // configurations checked; the wrappers include the identical source.
    #[cfg(not(feature = "__test-fault-injection"))]
    {
        tests.compile_fail("tests/ui/fail_share_matrix_reader.rs");
        tests.compile_fail("tests/ui/fail_share_generated_matrix_reader.rs");
    }
    #[cfg(feature = "__test-fault-injection")]
    {
        tests.compile_fail("tests/ui/fail_share_matrix_reader_fault.rs");
        tests.compile_fail("tests/ui/fail_share_generated_matrix_reader_fault.rs");
    }
    tests.pass("tests/ui/pass_layout.rs");
    tests.compile_fail("tests/ui/fail_share_generated_layout_reader.rs");
    tests.pass("tests/ui/pass_macro_hygiene.rs");
    tests.pass("tests/ui/pass_read_limits.rs");
    tests.pass("tests/ui/pass_optional_partial_limits.rs");
    tests.pass("tests/ui/pass_replacement_api.rs");
    tests.pass("tests/ui/pass_packed_bitmap_variable_field.rs");
    // matrix field eligibility is decided by the generated `SLOT_STRIDE`
    // (which resolves `VarlitEncode::WIRE_TYPE`), not by the source spelling, so
    // an alias of a supported scalar compiles.
    tests.pass("tests/ui/pass_matrix_type_alias.rs");
    // Issue #80: the facade path is declared with `crate = …` / `crate: …;`,
    // given at most once, and only as a path.
    tests.pass("tests/ui/pass_crate_path.rs");
    tests.compile_fail("tests/ui/fail_duplicate_crate_path.rs");
    tests.compile_fail("tests/ui/fail_crate_path_not_a_path.rs");
    tests.compile_fail("tests/ui/fail_duplicate_id.rs");
    tests.compile_fail("tests/ui/fail_duplicate_field_id.rs");
    tests.compile_fail("tests/ui/fail_zero_field_id.rs");
    tests.compile_fail("tests/ui/fail_missing_block_id.rs");
    tests.compile_fail("tests/ui/fail_reserved_block_id.rs");
    tests.compile_fail("tests/ui/fail_unsupported_kind.rs");
    tests.compile_fail("tests/ui/fail_unsupported_endian.rs");
    tests.compile_fail("tests/ui/fail_tuple_struct.rs");
    tests.compile_fail("tests/ui/fail_unknown_format_key.rs");
    tests.compile_fail("tests/ui/fail_empty_key.rs");
    tests.compile_fail("tests/ui/fail_invalid_key.rs");
    tests.compile_fail("tests/ui/fail_empty_key_segment.rs");
    tests.compile_fail("tests/ui/fail_duplicate_key.rs");
    tests.compile_fail("tests/ui/fail_missing_key.rs");
    tests.compile_fail("tests/ui/fail_fixed_default.rs");
    tests.compile_fail("tests/ui/fail_inline_empty_key.rs");
    tests.compile_fail_at_codegen("tests/ui/fail_matrix_unbounded_field.rs");
    // a matrix slot needs a stride the compiler knows, and
    // `PackedBitmap` encodes a variable byte string, so it is not a fixed-width
    // matrix field — and neither is an unrelated user type that merely shares
    // its name.
    tests.compile_fail_at_codegen("tests/ui/fail_matrix_packed_bitmap_field.rs");
    tests.compile_fail_at_codegen("tests/ui/fail_matrix_record_ref_field.rs");
    tests.compile_fail("tests/ui/fail_matrix_shadowed_packed_bitmap.rs");
    // the permissive shape check still refuses source forms that can
    // never denote a fixed-stride type.
    tests.compile_fail("tests/ui/fail_matrix_tuple_field.rs");
    // A matrix block is tied to the format's `dims` and its cell commit:
    // each rule that ties them, broken once.
    tests.compile_fail("tests/ui/fail_matrix_format_rules.rs");
    // The arguments of `transaction_marker(...)`, and a transaction limit
    // on a commit that has no transactions.
    tests.compile_fail("tests/ui/fail_transaction_marker_arguments.rs");
    tests.compile_fail("tests/ui/fail_duplicate_format_key.rs");
    // `index: [];` names no index at all; leaving the key out is how a
    // format takes the default.
    tests.compile_fail("tests/ui/fail_empty_index_list.rs");
    tests.compile_fail("tests/ui/fail_generic_derive.rs");
    tests.compile_fail("tests/ui/fail_unknown_limit_key.rs");
    tests.compile_fail("tests/ui/fail_duplicate_limit_key.rs");
    tests.compile_fail("tests/ui/fail_manual_block_fingerprint_mismatch.rs");
    tests.compile_fail("tests/ui/fail_custom_codec_missing_schema_id.rs");
    tests.compile_fail("tests/ui/fail_container_codec_missing_schema_id.rs");
    tests.compile_fail_at_codegen("tests/ui/fail_keyed_contradiction.rs");
    tests.compile_fail_at_codegen("tests/ui/fail_keyed_contradiction_merge.rs");
    tests.run();
}

/// Issue #89: an inline block of `varlit_format!` and `#[derive(VarlitBlock)]`
/// take the same block and field settings, validated the same way.
#[test]
fn declaration_parity_compile_contracts() {
    if ui_snapshots_skipped() {
        note_ui_snapshots_skipped("declaration_parity_compile_contracts");
        return;
    }
    let tests = Batches::new();
    // Every shared setting in both forms and both value spellings, with the
    // resulting blocks compared field by field.
    tests.pass("tests/ui/pass_declaration_parity.rs");
    // Issue #87: `keyed_storage = in_place | log` on a keyed block, inline
    // and derived.
    tests.pass("tests/ui/pass_keyed_storage_logged_type.rs");
    tests.compile_fail("tests/ui/fail_inline_keyed_storage_without_key.rs");
    tests.compile_fail("tests/ui/fail_derive_keyed_storage_without_key.rs");
    tests.compile_fail("tests/ui/fail_inline_keyed_storage_placement.rs");
    tests.compile_fail("tests/ui/fail_derive_keyed_storage_placement.rs");
    tests.compile_fail("tests/ui/fail_inline_keyed_storage_undeclared.rs");
    // `log_storage: linear | region` (experimental): the declaration and
    // what the macro refuses of it.
    tests.pass("tests/ui/pass_log_storage_region.rs");
    tests.compile_fail("tests/ui/fail_log_storage_region_unpinned.rs");
    tests.compile_fail("tests/ui/fail_log_storage_unknown.rs");
    // Field settings on an inline field: the derive's validation.
    tests.compile_fail("tests/ui/fail_inline_duplicate_field_id.rs");
    tests.compile_fail("tests/ui/fail_inline_zero_field_id.rs");
    tests.compile_fail("tests/ui/fail_inline_unknown_field_attribute.rs");
    tests.compile_fail("tests/ui/fail_inline_field_attribute.rs");
    tests.compile_fail("tests/ui/fail_inline_fixed_default_attribute.rs");
    tests.compile_fail("tests/ui/fail_inline_duplicate_default.rs");
    // Block settings on an inline block.
    tests.compile_fail("tests/ui/fail_inline_unsupported_endian.rs");
    tests.compile_fail("tests/ui/fail_inline_duplicate_setting.rs");
    tests.compile_fail("tests/ui/fail_inline_zero_version.rs");
    tests.compile_fail("tests/ui/fail_inline_block_attribute.rs");
    // The inline block's validation on a derive.
    tests.compile_fail("tests/ui/fail_zero_block_version.rs");
    tests.compile_fail("tests/ui/fail_duplicate_block_setting.rs");
    tests.compile_fail("tests/ui/fail_empty_key_list.rs");
    tests.compile_fail("tests/ui/fail_unsupported_bare_endian.rs");
    tests.compile_fail("tests/ui/fail_unsupported_bare_durability.rs");
    tests.run();
}

#[test]
fn high_cardinality_compile_contracts() {
    if ui_snapshots_skipped() {
        note_ui_snapshots_skipped("high_cardinality_compile_contracts");
        return;
    }
    let tests = Batches::new();
    tests.pass("tests/ui/pass_high_cardinality_macro.rs");
    tests.compile_fail("tests/ui/fail_send_stream_cursors.rs");
    tests.compile_fail("tests/ui/fail_share_stream_reader.rs");
    tests.compile_fail("tests/ui/fail_share_generated_readers.rs");
    tests.pass("tests/ui/pass_petabyte_plan_batch.rs");
    tests.compile_fail("tests/ui/fail_key_index_removed.rs");
    tests.compile_fail("tests/ui/fail_keyed_storage_free_space.rs");
    tests.compile_fail("tests/ui/fail_keyed_storage_change_budget.rs");
    tests.compile_fail("tests/ui/fail_petabyte_chain_stream_keyed_batch.rs");
    tests.compile_fail("tests/ui/fail_manual_block_missing_keyedness.rs");
    tests.compile_fail_at_codegen("tests/ui/fail_keyed_contradiction_stream_delete.rs");
    tests.run();
}

/// Round 12's enforcement pass: the proof that the two recurring defect shapes
/// are refused by the compiler rather than by review.
///
/// Every previous round closed one of these classes by *reading* — round 10
/// rewrote 736 lines of `matrix.rs` under the banner of an exhaustive
/// invariant-3 sweep and still shipped `compact_page_index`, which had the
/// exact shape the sweep was hunting, in the file the sweep had rewritten.
/// These fixtures are the part that does not decay: they keep holding for code
/// nobody has written yet, and they fail loudly the day someone relaxes a
/// private field to make an edit easier.
///
/// Gated on `__test-fault-injection` because the enforcement types are
/// crate-private and are exposed to an external crate only through the
/// `#[doc(hidden)]` `varlit_core::enforcement_probe`, which that test-only
/// feature compiles.
#[cfg(feature = "__test-fault-injection")]
#[test]
fn mechanical_enforcement_contracts() {
    if ui_snapshots_skipped() {
        note_ui_snapshots_skipped("mechanical_enforcement_contracts");
        return;
    }
    let tests = trybuild::TestCases::new();
    // SHAPE B: the poison-check witness cannot be forged.
    tests.compile_fail("tests/ui/fail_fabricated_mutation_permit.rs");
    // SHAPE B: a mutation window cannot be opened without the witness.
    tests.compile_fail("tests/ui/fail_unpermitted_mutation_window.rs");
    // SHAPE B the witness names the writer it speaks for, so a
    // permit taken from one writer cannot be spent on another. The in-crate
    // half of the same fix — that a throwaway `PoisonFlag` cannot mint one at
    // all — is gated by tests/enforcement_gates.rs.
    tests.compile_fail("tests/ui/fail_cross_writer_mutation_permit.rs");
    tests.compile_fail("tests/ui/fail_replace_permitted_writer.rs");
    // SHAPE A: the post-append mirror install cannot be reached without its
    // reservation.
    tests.compile_fail("tests/ui/fail_fabricated_index_reservation.rs");
    // a replacement target cannot be addressed without the
    // stored-version refusal that its only constructor performs.
    tests.compile_fail("tests/ui/fail_fabricated_replacement_target.rs");
    // the permission to rewrite an already-indexed record
    // cannot be obtained without dropping the block's keyed-tail map.
    tests.compile_fail("tests/ui/fail_fabricated_record_overwrite.rs");
}

#[cfg(feature = "mmap")]
#[test]
fn mmap_safety_contracts() {
    if ui_snapshots_skipped() {
        note_ui_snapshots_skipped("mmap_safety_contracts");
        return;
    }
    let tests = Batches::new();
    tests.pass("tests/ui/pass_mmap_unsafe.rs");
    tests.compile_fail("tests/ui/fail_mmap_requires_unsafe.rs");
    tests.run();
}

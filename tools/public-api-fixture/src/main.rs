//! Public-API surface fixture: every documented field type must still compile
//! as a derived block field and must still round-trip.
//!
//! # Why this crate exists
//!
//! Round 3 introduced a mandatory non-zero `VarlitEncode::SCHEMA_ID` /
//! `VarlitDecode::SCHEMA_ID` contract and made `#[derive(VarlitBlock)]` reject
//! any field whose codec identity is zero. The built-in public types
//! `ChunkedBytes` and `PackedBitmap` were never given an identity, so the
//! derive macro started rejecting documented public API — and nothing in the
//! test suite noticed, because no test derived a block over the *public*
//! surface as a downstream user does.
//!
//! This crate is that missing gate. It is deliberately outside the workspace
//! (its own `[workspace]` table plus a path dependency, exactly like
//! `tools/rename-fixture`) so it resolves `varlit` the way a real consumer does.
//! It must COMPILE and RUN; CI builds it as its own job.
//!
//! # What is covered
//!
//! The type list is taken from the documentation, not from guesswork:
//!
//! * `docs/custom-codec-guide.md`: "scalars, `bool`, `String`, `Vec<u8>`,
//!   selected typed vectors, fixed arrays, tuples, `Option`, `BTreeMap`, and
//!   `HashMap`".
//! * `docs/spec.md`: `ChunkedBytes` "can be used inside variable fields", and
//!   `ChunkedBytes` and `PackedBitmap` are "both usable as ordinary derived
//!   variable fields". `PackedBitmap` is the LSB-first packed bitmap primitive
//!   and a documented public value type, so it must work as an ordinary derived
//!   *variable* field even though it is deliberately **not** a fixed-width
//!   matrix field.
//! * `docs/spec.md` ("Macro Contract") / `docs/api-reference.md`: fixed,
//!   variable, and matrix block kinds, and the matrix rule that slots are
//!   fixed-width scalar or fixed-array types.
//!
//! * `docs/custom-codec-guide.md` and `docs/api-reference.md` ("References
//!   between storage kinds"): `RecordRef`, `RecordRange`, `KeyRef` and
//!   `MatrixRef` are field types of variable blocks, resolved by the handle.
//!
//! Every codec below is exercised three ways: a compile-time identity
//! assertion, a value round-trip through `encode_to_vec`/`decode_from_slice`,
//! and — for the block kinds a format can store — a real file round-trip
//! through a `varlit_format!` declaration.

#![allow(deprecated)] // exercises the deprecated stream handles

use std::collections::{BTreeMap, HashMap};

use varlit::{
    ChunkedBytes, CompressionLevel, Endian, PackedBitmap, VarlitBlock, VarlitDecode, VarlitEmpty,
    VarlitEncode, decode_from_slice, encode_to_vec, varlit_format,
};

/// Compile-time proof that a codec declares a usable identity.
///
/// This is the exact contract `#[derive(VarlitBlock)]` enforces on every field.
/// Asserting it as an associated const makes the failure a compile error that
/// names the type, which is what a downstream user would see.
struct CodecIdentity<T: VarlitEncode + VarlitDecode>(std::marker::PhantomData<T>);

impl<T: VarlitEncode + VarlitDecode> CodecIdentity<T> {
    const OK: () = {
        assert!(
            <T as VarlitEncode>::SCHEMA_ID != 0,
            "public codec declares no encode identity; derived fields of this type cannot compile"
        );
        assert!(
            <T as VarlitDecode>::SCHEMA_ID != 0,
            "public codec declares no decode identity; derived fields of this type cannot compile"
        );
    };
}

/// Round-trips one value through the public codec entry points and forces the
/// compile-time identity assertion for its type.
fn roundtrip<T>(label: &str, value: T)
where
    T: VarlitEncode + VarlitDecode + PartialEq + std::fmt::Debug,
{
    let () = CodecIdentity::<T>::OK;
    for endian in [Endian::Little, Endian::Big] {
        let encoded = encode_to_vec(&value, endian)
            .unwrap_or_else(|error| panic!("{label}: encode failed: {error}"));
        let decoded: T = decode_from_slice(&encoded, endian)
            .unwrap_or_else(|error| panic!("{label}: decode failed: {error}"));
        assert_eq!(
            decoded, value,
            "{label}: value changed across the roundtrip"
        );
    }
    println!("  codec ok: {label}");
}

// ---------------------------------------------------------------------------
// Derived blocks over the documented field types.
// ---------------------------------------------------------------------------

/// Fixed blocks are positional canonical payloads and cannot omit fields, so
/// every field is required (`docs/spec.md`, "Macro Contract"). Scalars and fixed
/// arrays are the documented shapes for them.
#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "fixed")]
struct FixedScalars {
    flag: bool,
    a_u8: u8,
    a_i8: i8,
    a_u16: u16,
    a_i16: i16,
    a_u32: u32,
    a_i32: i32,
    a_u64: u64,
    a_i64: i64,
    a_u128: u128,
    a_i128: i128,
    a_f32: f32,
    a_f64: f64,
    quad: [u32; 4],
    grid: [[u8; 2]; 3],
}

/// Every container and helper codec the API reference lists as usable in a
/// variable field, in one block.
///
/// The two fields that matter most for the regression this crate exists to
/// catch are `blob: ChunkedBytes` and `mask: PackedBitmap`: both are public,
/// both are documented, and both stopped compiling here when the identity
/// contract landed without identities for them.
#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 2, version = 1, kind = "variable", key = "id")]
struct EveryVariableCodec {
    #[varlit(field_id = 1)]
    id: u64,
    #[varlit(field_id = 2)]
    text: String,
    #[varlit(field_id = 3)]
    bytes: Vec<u8>,
    #[varlit(field_id = 4)]
    bools: Vec<bool>,
    #[varlit(field_id = 5)]
    i8s: Vec<i8>,
    #[varlit(field_id = 6)]
    u16s: Vec<u16>,
    #[varlit(field_id = 7)]
    i16s: Vec<i16>,
    #[varlit(field_id = 8)]
    u32s: Vec<u32>,
    #[varlit(field_id = 9)]
    i32s: Vec<i32>,
    #[varlit(field_id = 10)]
    u64s: Vec<u64>,
    #[varlit(field_id = 11)]
    i64s: Vec<i64>,
    #[varlit(field_id = 12)]
    u128s: Vec<u128>,
    #[varlit(field_id = 13)]
    i128s: Vec<i128>,
    #[varlit(field_id = 14)]
    f32s: Vec<f32>,
    #[varlit(field_id = 15)]
    f64s: Vec<f64>,
    #[varlit(field_id = 16)]
    strings: Vec<String>,
    #[varlit(field_id = 17)]
    fixed_array: [u32; 4],
    #[varlit(field_id = 18)]
    nested_array: [[u8; 2]; 3],
    #[varlit(field_id = 19)]
    pair: (u32, String),
    #[varlit(field_id = 20)]
    triple: (u8, u16, u32),
    #[varlit(field_id = 21)]
    quad_tuple: (u8, u16, u32, u64),
    #[varlit(field_id = 22)]
    maybe_scalar: Option<u32>,
    #[varlit(field_id = 23)]
    maybe_text: Option<String>,
    #[varlit(field_id = 24)]
    ordered_map: BTreeMap<u32, String>,
    #[varlit(field_id = 25)]
    hash_map: HashMap<u64, u32>,
    #[varlit(field_id = 26)]
    blob: ChunkedBytes,
    #[varlit(field_id = 27)]
    mask: PackedBitmap,
    #[varlit(field_id = 28)]
    unit: (),
}

// ---------------------------------------------------------------------------
// The same surface through `varlit_format!`, stored in a real file.
// ---------------------------------------------------------------------------

varlit_format! {
    pub format PublicApiFormat {
        magic: b"PAPI";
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
        extension: "papi";
        dims {
            scan: u32,
            ch: u32,
        }
        commit: cell_bitmap {
            keyspace = [scan, ch];
            categories = [analysis];
        };
        blocks {
            fixed Sample(id = 10, version = 1) {
                a: u32,
                b: f64,
                tag: [u8; 4],
            }

            variable Record(id = 11, version = 1, key = [id]) {
                id: u64,
                name: String,
                payload: Vec<u8>,
                readings: Vec<f64>,
                labels: Vec<String>,
                lookup: BTreeMap<u32, String>,
                optional: Option<u32>,
                blob: ChunkedBytes,
                mask: PackedBitmap,
            }

            // Matrix slots must be fixed-width scalar or fixed-array types
            // (docs/api-reference.md, `matrix_field_is_fixed_width`). A
            // `PackedBitmap` slot is deliberately NOT expressible here: it owns
            // heap storage and has no compile-time stride. The negative case is
            // covered by the workspace trybuild fixtures
            // `fail_matrix_packed_bitmap_field.rs` and
            // `fail_matrix_shadowed_packed_bitmap.rs`.
            matrix Cell(id = 12, dims = [scan, ch], category = analysis) {
                value: u32,
                extra: [u16; 2],
            }
        }
    }
}

fn sample_chunked() -> ChunkedBytes {
    let payload: Vec<u8> = (0..600u32).map(|index| (index % 97) as u8).collect();
    ChunkedBytes::from_zstd_chunks(&payload, 64, CompressionLevel::Fast)
        .expect("ChunkedBytes::from_zstd_chunks is a documented public constructor")
}

fn sample_bitmap() -> PackedBitmap {
    let mut mask = PackedBitmap::new(37).expect("PackedBitmap::new is a documented constructor");
    for ordinal in [0u64, 5, 8, 31, 36] {
        mask.set(ordinal, true).expect("bit ordinal is in range");
    }
    mask
}

fn every_variable_codec() -> EveryVariableCodec {
    let mut ordered_map = BTreeMap::new();
    ordered_map.insert(1u32, "one".to_string());
    ordered_map.insert(2u32, "two".to_string());
    let mut hash_map = HashMap::new();
    hash_map.insert(7u64, 70u32);
    hash_map.insert(9u64, 90u32);
    EveryVariableCodec {
        id: 42,
        text: "public surface".to_string(),
        bytes: vec![1, 2, 3, 4],
        bools: vec![true, false, true],
        i8s: vec![-1, 2, -3],
        u16s: vec![1, 2, 3],
        i16s: vec![-1, 2, -3],
        u32s: vec![1, 2, 3],
        i32s: vec![-1, 2, -3],
        u64s: vec![1, 2, 3],
        i64s: vec![-1, 2, -3],
        u128s: vec![1, 2, 3],
        i128s: vec![-1, 2, -3],
        f32s: vec![1.5, -2.25],
        f64s: vec![1.5, -2.25],
        strings: vec!["a".to_string(), "b".to_string()],
        fixed_array: [1, 2, 3, 4],
        nested_array: [[1, 2], [3, 4], [5, 6]],
        pair: (5, "pair".to_string()),
        triple: (1, 2, 3),
        quad_tuple: (1, 2, 3, 4),
        maybe_scalar: Some(11),
        maybe_text: Some("some".to_string()),
        ordered_map,
        hash_map,
        blob: sample_chunked(),
        mask: sample_bitmap(),
        unit: (),
    }
}

/// Value-level coverage of every documented codec, independent of any block.
fn check_every_public_codec() {
    println!("public codec roundtrips:");
    roundtrip("()", ());
    roundtrip("bool", true);
    roundtrip("u8", 0xABu8);
    roundtrip("i8", -5i8);
    roundtrip("u16", 0xABCDu16);
    roundtrip("i16", -5i16);
    roundtrip("u32", 0xABCD_EF01u32);
    roundtrip("i32", -5i32);
    roundtrip("u64", 0xABCD_EF01_2345_6789u64);
    roundtrip("i64", -5i64);
    roundtrip("u128", u128::MAX / 3);
    roundtrip("i128", -5i128);
    roundtrip("f32", 1.5f32);
    roundtrip("f64", -2.25f64);
    roundtrip("String", "text".to_string());
    roundtrip("Vec<u8>", vec![1u8, 2, 3]);
    roundtrip("Vec<bool>", vec![true, false]);
    roundtrip("Vec<i8>", vec![-1i8, 2]);
    roundtrip("Vec<u16>", vec![1u16, 2]);
    roundtrip("Vec<i16>", vec![-1i16, 2]);
    roundtrip("Vec<u32>", vec![1u32, 2]);
    roundtrip("Vec<i32>", vec![-1i32, 2]);
    roundtrip("Vec<u64>", vec![1u64, 2]);
    roundtrip("Vec<i64>", vec![-1i64, 2]);
    roundtrip("Vec<u128>", vec![1u128, 2]);
    roundtrip("Vec<i128>", vec![-1i128, 2]);
    roundtrip("Vec<f32>", vec![1.5f32, -2.5]);
    roundtrip("Vec<f64>", vec![1.5f64, -2.5]);
    roundtrip("Vec<String>", vec!["a".to_string()]);
    roundtrip("[u32; 4]", [1u32, 2, 3, 4]);
    roundtrip("[[u8; 2]; 3]", [[1u8, 2], [3, 4], [5, 6]]);
    roundtrip("(u32, String)", (1u32, "a".to_string()));
    roundtrip("(u8, u16, u32)", (1u8, 2u16, 3u32));
    roundtrip("(u8, u16, u32, u64)", (1u8, 2u16, 3u32, 4u64));
    roundtrip("Option<u32>::Some", Some(7u32));
    roundtrip("Option<u32>::None", Option::<u32>::None);
    roundtrip("Option<String>", Some("s".to_string()));
    roundtrip(
        "BTreeMap<u32, String>",
        BTreeMap::from([(1u32, "a".to_string()), (2, "b".to_string())]),
    );
    roundtrip("HashMap<u64, u32>", HashMap::from([(1u64, 2u32)]));
    // The two built-ins whose missing identities were the regression.
    roundtrip("ChunkedBytes", sample_chunked());
    roundtrip("PackedBitmap", sample_bitmap());
}

/// Block-level coverage: the derive macro's identity gate runs over every field
/// of these two types, so they compiling at all is the regression test.
fn check_derived_blocks() {
    println!("derived block roundtrips:");
    let fixed = FixedScalars {
        flag: true,
        a_u8: 1,
        a_i8: -1,
        a_u16: 2,
        a_i16: -2,
        a_u32: 3,
        a_i32: -3,
        a_u64: 4,
        a_i64: -4,
        a_u128: 5,
        a_i128: -5,
        a_f32: 1.5,
        a_f64: -2.25,
        quad: [1, 2, 3, 4],
        grid: [[1, 2], [3, 4], [5, 6]],
    };
    let encoded = encode_to_vec(&fixed, Endian::Little).expect("encode fixed block");
    let decoded: FixedScalars = decode_from_slice(&encoded, Endian::Little).expect("decode fixed");
    assert_eq!(decoded, fixed);
    assert_ne!(FixedScalars::SCHEMA_FINGERPRINT, 0);
    println!(
        "  block ok: FixedScalars ({} fields)",
        FixedScalars::FIELDS.len()
    );

    let variable = every_variable_codec();
    let encoded = encode_to_vec(&variable, Endian::Little).expect("encode variable block");
    let decoded: EveryVariableCodec =
        decode_from_slice(&encoded, Endian::Little).expect("decode variable");
    assert_eq!(decoded, variable);
    assert_eq!(
        decoded
            .blob
            .decode_to_vec()
            .expect("decode chunked payload")
            .len(),
        600
    );
    assert!(decoded.mask.get(5).expect("bit in range"));
    assert!(!decoded.mask.get(6).expect("bit in range"));
    assert_ne!(EveryVariableCodec::SCHEMA_FINGERPRINT, 0);
    println!(
        "  block ok: EveryVariableCodec ({} fields)",
        EveryVariableCodec::FIELDS.len()
    );
}

/// File-level coverage: the same public types stored and read back through a
/// generated format, including a matrix block.
fn check_format_roundtrip(dir: &std::path::Path) {
    println!("format file roundtrip:");
    let spec = PublicApiFormat::spec();
    assert_ne!(spec.computed_schema_hash(), 0);
    let path = dir.join("public-api.papi");

    let sample = Sample {
        a: 7,
        b: 2.5,
        tag: [1, 2, 3, 4],
    };
    let record = Record {
        id: 9,
        name: "record".to_string(),
        payload: vec![9, 8, 7],
        readings: vec![1.5, 2.5],
        labels: vec!["x".to_string()],
        lookup: BTreeMap::from([(1u32, "one".to_string())]),
        optional: Some(3),
        blob: sample_chunked(),
        mask: sample_bitmap(),
    };
    let cell = Cell {
        value: 1234,
        extra: [7, 8],
    };

    let key = CellKey { scan: 1, ch: 2 };
    {
        // The generated, format-first surface, which is what the docs put in
        // front of users.
        let mut writer =
            PublicApiFormat::create_writer_with_dims(&path, PublicApiFormatDims { scan: 4, ch: 4 })
                .expect("create matrix-bearing file");
        writer.push_sample(&sample).expect("push fixed block");
        writer.push_record(&record).expect("push variable block");
        writer.write_cell(key, &cell).expect("write matrix cell");
        writer.commit_cell(key).expect("commit matrix cell");
        writer.flush().expect("flush");
        writer.sync().expect("publish confirmed generation");
    }

    // Matrix reads take `&self`, so this binding no longer needs `mut`.
    let reader = PublicApiFormat::open_reader(&path).expect("reopen");
    let native = PublicApiFormat::spec()
        .open_reader(&path)
        .expect("native reader");
    assert!(native.matrix_generation().is_some());
    // Fixed blocks read a page at a time into the caller's buffer.
    let mut samples: Vec<Sample> = Vec::new();
    let mut sample_out = vec![Sample::empty(); 2];
    let mut payload = Vec::new();
    let mut page = reader
        .samples_page(&mut payload, &mut sample_out)
        .expect("fixed collection");
    loop {
        samples.extend_from_slice(&sample_out[..page.filled]);
        match page.next {
            Some(next) => {
                page = reader
                    .samples_page_from(next, &mut payload, &mut sample_out)
                    .expect("read fixed blocks")
            }
            None => break,
        }
    }
    assert_eq!(samples, vec![sample]);
    // A keyed variable block reads back through `KeyedBlockVec`, so both the
    // keyed lookup and the underlying block view are exercised.
    let keyed = reader.records_by_key().expect("variable collection");
    let mut record_out = Record::empty();
    assert!(
        keyed
            .get(&record.id, &mut record_out)
            .expect("keyed lookup")
    );
    assert_eq!(record_out, record);
    let mut records: Vec<Record> = Vec::new();
    let mut record_cursor = keyed.as_blocks().cursor();
    while record_cursor
        .next_into(&mut record_out)
        .expect("read variable blocks")
    {
        records.push(record_out.clone());
    }
    assert_eq!(records, vec![record]);
    let mut cell_out = Cell::empty();
    reader.cell(key, &mut cell_out).expect("read matrix cell");
    assert_eq!(cell_out, cell);
    let mut run = vec![cell.clone()];
    reader
        .cell_run_into(key, &mut run)
        .expect("read matrix run");
    assert_eq!(run[0], cell);
    let mut encoded = vec![0; <Cell as varlit::VarlitMatrixBlock>::SLOT_STRIDE as usize];
    reader
        .cell_run_bytes_into(key, &mut encoded)
        .expect("read encoded matrix run");
    reader
        .cell_column_into(key, &mut run)
        .expect("read matrix column segment");
    assert_eq!(run[0], cell);
    let mut column_encoded = vec![0; encoded.len()];
    reader
        .cell_column_bytes_into(key, &mut column_encoded)
        .expect("read encoded matrix column");
    assert_eq!(encoded, column_encoded);

    println!("  file ok: fixed + variable + matrix blocks round-tripped");
}

varlit_format! {
    pub format ScalableFixture {
        magic: b"SCLF";
        version: 1;
        schema_hash: computed;
        blocks { fixed ScalableItem(id = 1, key = [key]) { key: u64, value: u64 } }
    }
}

/// Reads every `ScalableItem` the stream reader's snapshot holds, returning the
/// values in append order.
fn scalable_values(reader: &ScalableFixtureStreamReader) -> Vec<u64> {
    let mut items = reader.scalable_items_cursor().unwrap();
    let mut item = ScalableItem::empty();
    let mut values = Vec::new();
    while items.next_into(&mut item).unwrap() {
        assert_eq!(item.key, 7);
        values.push(item.value);
    }
    values
}

fn check_scalable_roundtrip(dir: &std::path::Path) {
    let path = dir.join("scalable.varlit");
    let options = varlit::StreamOptions::default();
    let mut writer = ScalableFixture::create_stream_writer(&path, options).unwrap();
    writer
        .push_scalable_item(&ScalableItem { key: 7, value: 1 })
        .unwrap();
    writer.immediate().unwrap();
    let mut reader = ScalableFixture::open_stream_reader(&path, options).unwrap();
    writer
        .push_scalable_item(&ScalableItem { key: 7, value: 2 })
        .unwrap();
    let dirty = ScalableFixture::open_stream_reader(&path, options).unwrap();
    assert_eq!(scalable_values(&dirty), [1]);
    writer.immediate().unwrap();
    assert_eq!(reader.snapshot_status().unwrap().records_behind, 2);
    reader.follow().unwrap();
    assert_eq!(scalable_values(&reader), [1, 2]);
    assert_eq!(reader.snapshot_status().unwrap().records_behind, 0);
    println!("  scalable OK: stream handles, unpublished append, follow, reader-local status");
}

fn main() {
    check_every_public_codec();
    check_derived_blocks();

    let dir =
        std::env::temp_dir().join(format!("varlit-public-api-fixture-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create fixture temp dir");
    let result = std::panic::catch_unwind(|| {
        check_format_roundtrip(&dir);
        check_scalable_roundtrip(&dir);
        references_fixture::check(&dir);
        #[cfg(feature = "experimental-matrix-reuse")]
        experimental_reuse_fixture::check(&dir);
    });
    let cleanup = std::fs::remove_dir_all(&dir);
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
    cleanup.expect("fixture temp dir cleanup");

    println!("public-api fixture OK");
}

/// The typed references as a downstream format declares and resolves them.
mod references_fixture {
    use varlit::{
        KeyRef, MatrixDimensions, MatrixKey, MatrixRef, MatrixRegion, RecordRange, RecordRef,
        VarlitEmpty, VarlitEncode, varlit_format,
    };

    varlit_format! {
        pub format Linked {
            magic: b"PUBREFS1";
            version: 1;
            endian: little;
            schema_hash: computed;
            keyed_storage: in_place;
            blocks {
                variable Topic(id = 1, key = [name]) {
                    name: u64,
                    first: RecordRef<Post>,
                    posts: RecordRange<Post>,
                    parent: Option<KeyRef<Topic>>,
                }
                variable Post(id = 2) { step: u64, text: String, }
            }
        }
    }

    varlit_format! {
        pub format Plane {
            magic: b"PUBREFS2";
            version: 1;
            dims { row: u32, col: u32, }
            commit: cell_bitmap { keyspace = [row, col]; categories = [data]; };
            blocks {
                matrix Cell(id = 1, dims = [row, col], category = data) { value: u64, }
                variable View(id = 2) { cells: MatrixRef<Cell>, }
            }
        }
    }

    pub fn check(dir: &std::path::Path) {
        let () = super::CodecIdentity::<RecordRef<Post>>::OK;
        let () = super::CodecIdentity::<RecordRange<Post>>::OK;
        let () = super::CodecIdentity::<KeyRef<Topic>>::OK;
        let () = super::CodecIdentity::<MatrixRef<Cell>>::OK;
        assert_ne!(
            <RecordRef<Post> as VarlitEncode>::SCHEMA_ID,
            <RecordRange<Post> as VarlitEncode>::SCHEMA_ID
        );

        let path = dir.join("linked.varlit");
        let mut writer = Linked::create_writer(&path).unwrap();
        let mut posts = Vec::new();
        for step in 0..4 {
            let info = writer
                .push_post(&Post {
                    step,
                    text: format!("post {step}"),
                })
                .unwrap();
            posts.push(RecordRef::from_append(&info));
        }
        writer
            .put_topic(&Topic {
                name: 1,
                first: posts[0],
                posts: RecordRange::new(posts[1], posts[3]).unwrap(),
                parent: None,
            })
            .unwrap();
        writer
            .put_topic(&Topic {
                name: 2,
                first: posts[3],
                posts: RecordRange::single(posts[3]),
                parent: Some(KeyRef::new(1)),
            })
            .unwrap();
        writer.sync().unwrap();
        drop(writer);

        let reader = Linked::open_reader(&path).unwrap();
        let file = reader.inner();
        let mut topic = Topic::empty();
        file.read_key_ref(&KeyRef::new(2), &mut topic).unwrap();
        let mut parent = Topic::empty();
        file.read_key_ref(topic.parent.as_ref().unwrap(), &mut parent)
            .unwrap();
        assert_eq!(parent.name, 1);
        let mut post = Post::empty();
        file.read_record_ref(&parent.first, &mut Vec::new(), &mut post)
            .unwrap();
        assert_eq!(post.text, "post 0");
        let mut page = vec![Post::empty(); 2];
        let (mut seen, mut from, mut payload) = (Vec::new(), None, Vec::new());
        loop {
            let got = file
                .read_record_range(&parent.posts, from, &mut payload, &mut page)
                .unwrap();
            seen.extend(page[..got.filled].iter().map(|post| post.step));
            match got.next {
                Some(next) => from = Some(next),
                None => break,
            }
        }
        assert_eq!(seen, vec![1, 2, 3]);
        println!("  references ok: RecordRef, RecordRange, KeyRef");

        let path = dir.join("plane.varlit");
        let mut writer = Plane::spec()
            .create_writer_with_dims(
                &path,
                MatrixDimensions::from_pairs([("row", 2), ("col", 2)]),
            )
            .unwrap();
        for row in 0..2 {
            for col in 0..2 {
                let key = MatrixKey::new(row, col);
                writer
                    .write_matrix_cell(
                        key,
                        &Cell {
                            value: row * 2 + col,
                        },
                    )
                    .unwrap();
                writer.commit_matrix_cell::<Cell>(key).unwrap();
            }
        }
        writer
            .push(&View {
                cells: MatrixRef::new(MatrixRegion::row(1, 0..2)),
            })
            .unwrap();
        writer.sync().unwrap();
        let mut views = vec![View::empty(); 1];
        let mut payload = Vec::new();
        let listed = writer
            .file()
            .blocks::<View>(&mut payload, &mut views)
            .unwrap();
        assert_eq!(listed.filled, 1);
        let mut cells = vec![Cell::empty(); 2];
        let page = writer
            .read_matrix_ref(&views[0].cells, None, &mut cells)
            .unwrap();
        assert_eq!(page.filled, 2);
        assert_eq!((cells[0].value, cells[1].value), (2, 3));
        println!("  references ok: MatrixRef");
    }
}

#[cfg(feature = "experimental-matrix-reuse")]
mod experimental_reuse_fixture {
    use varlit::experimental_matrix::{MatrixOptions, MatrixReader, MatrixWriter};
    use varlit::{MatrixDimensions, MatrixKey, varlit_format};
    varlit_format! {
        pub format Reuse {
            magic:b"PUBREUS1";version:1;endian:little;
            dims {row:u32,col:u32,}
            commit:cell_bitmap {keyspace=[row,col];categories=[data];};
            blocks {matrix Cell(id=1,dims=[row,col],category=data){value:u64,}}
        }
    }
    pub fn check(dir: &std::path::Path) {
        let spec = Reuse::spec().with_growing_matrix_dimension("row", 4096);
        let dims = MatrixDimensions::from_pairs([("row", 4096), ("col", 1)]);
        for reuse in [false, true] {
            let path = dir.join(format!("reuse-{reuse}"));
            let options = MatrixOptions {
                reuse,
                ..MatrixOptions::default()
            };
            let mut w = MatrixWriter::create(spec, &path, dims.clone(), options).unwrap();
            w.put(MatrixKey::new(5000, 0), &Cell { value: 7 }).unwrap();
            w.sync().unwrap();
            let r = w.reader().unwrap();
            let mut out = [Cell { value: 0 }];
            r.read_run_into(MatrixKey::new(5000, 0), &mut out).unwrap();
            assert_eq!(out[0].value, 7);
            drop(w);
            let mut w = MatrixWriter::open(spec, &path, dims.clone(), options).unwrap();
            w.delete::<Cell>(MatrixKey::new(5000, 0)).unwrap();
            w.sync().unwrap();
            let r = MatrixReader::open(spec, &path, dims.clone(), options).unwrap();
            let mut cell_out = Cell { value: 0 };
            assert!(
                r.get::<Cell>(MatrixKey::new(5000, 0), &mut cell_out)
                    .is_err()
            );
        }
    }
}

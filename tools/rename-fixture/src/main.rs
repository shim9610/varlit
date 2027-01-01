//! API2-05 regression fixture: the `varlit` dependency is renamed to `vv` in
//! Cargo.toml and there is deliberately NO `extern crate vv as varlit`
//! workaround anywhere. Each macro is told the facade path with
//! `#[varlit(crate = vv)]` or `crate: vv;`, and every expansion below must
//! reference the facade through it, otherwise this crate fails to compile with
//! E0433 ("cannot find `varlit` in the crate root").
//!
//! Compiling this crate is the regression test; the `main` body additionally
//! round-trips a file so the generated code is exercised, not just
//! type-checked.

#![allow(deprecated)] // exercises the deprecated stream handles

use vv::{VarlitBlock, varlit_format};

// Exercises the derive path, including the `IDENT: ::varlit::__core::…`
// type-ascription shape (const items, typed params) that a colon-run rewrite
// bug once missed.
#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 7, version = 1, kind = "fixed", crate = vv)]
struct Point {
    x: u32,
    y: u32,
}

// Exercises the full varlit_format! expansion (spec construction, block
// registration, generated reader/writer APIs, keyed blocks), including the
// derive it emits for each inline block, which inherits `crate: vv;`.
varlit_format! {
    pub format RenamedFormat {
        crate: vv;
        magic: b"RNMD";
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
        extension: "vrnm";
        index: [scan_on_open, checkpoint_on_flush, block_offset_chain, keyed_offset_chain];
        commit: transaction_marker(on_flush);
        manifest: embedded;
        blocks {
            fixed Cell(id = 1) {
                a: u32,
                b: u32,
            }

            variable Item(id = 2, key = [id]) {
                id: u64,
                name: String,
            }
        }
    }
}

// Issue #80: a matrix block declared inside a format. Its nested
// `derive(VarlitBlock)` must receive the format's `crate: vv;` (as
// `#[varlit(crate = vv)]`); without it the derive's own expansion names
// `::varlit` and this crate fails to compile.
varlit_format! {
    pub format RenamedGrid {
        crate: vv;
        magic: b"RNMG";
        version: 1;
        endian: little;
        dims { row: u32, col: u32, }
        commit: cell_bitmap { keyspace = [row, col]; categories = [data]; };
        blocks { matrix GridCell(id = 3, dims = [row, col], category = data) { value: u64, } }
    }
}

fn main() {
    let spec = RenamedFormat::spec();
    assert!(spec.computed_schema_hash() != 0);
    assert_eq!(Point::ID, 7);

    // Runtime round-trip in a self-cleaning temp directory.
    let dir = std::env::temp_dir().join(format!("varlit-rename-fixture-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let result = std::panic::catch_unwind(|| {
        let grid_path = dir.join("renamed-grid.varlit");
        {
            let mut writer = RenamedGrid::create_writer_with_dims(
                &grid_path,
                RenamedGridDims { row: 2, col: 2 },
            )
            .unwrap();
            writer
                .put_grid_cell(GridCellKey { row: 1, col: 0 }, &GridCell { value: 42 })
                .unwrap();
            writer.sync().unwrap();
        }
        let reader = RenamedGrid::open_reader(&grid_path).unwrap();
        let mut cell = <GridCell as vv::VarlitEmpty>::empty();
        reader
            .grid_cell(GridCellKey { row: 1, col: 0 }, &mut cell)
            .unwrap();
        assert_eq!(cell, GridCell { value: 42 });
        drop(reader);

        let path = dir.join("renamed.vrnm");
        {
            let mut file = vv::VarlitFile::create(spec, &path).unwrap();
            file.push(&Cell { a: 1, b: 2 }).unwrap();
            // API2-05: `Item` is keyed and this format enables
            // `keyed_offset_chain`, so the generic `push` entry point refuses
            // it (`Error::KeyedChainRequiresKeyedApi`). The keyed writer is
            // also the API this fixture is meant to exercise through the
            // renamed facade.
            file.push_keyed(&Item {
                id: 9,
                name: "renamed".to_string(),
            })
            .unwrap();
            file.flush().unwrap();
        }
        let file = vv::VarlitFile::open_readonly(spec, &path).unwrap();
        let mut cells: Vec<Cell> = Vec::new();
        file.decode_blocks_into(&mut cells).unwrap();
        assert_eq!(cells, vec![Cell { a: 1, b: 2 }]);
        let mut items: Vec<Item> = Vec::new();
        file.decode_blocks_into(&mut items).unwrap();
        assert_eq!(
            items,
            vec![Item {
                id: 9,
                name: "renamed".to_string(),
            }]
        );
    });
    let cleanup = std::fs::remove_dir_all(&dir);
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
    cleanup.unwrap();
    println!("renamed-dependency fixture OK");
}

// Check the promoted API through a renamed dependency with default features
// explicitly disabled. These calls are type-checked, not executed by the fixture.
#[allow(dead_code)]
fn default_storage_apis(path: &std::path::Path) -> vv::Result<()> {
    let _ = RenamedFormat::open_stream_reader(path, vv::StreamOptions::default())?;
    let _ = vv::ScanOptions::default();
    Ok(())
}

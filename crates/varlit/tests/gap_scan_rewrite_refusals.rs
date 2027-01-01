//! Replacement and defragment refuse the storage forms they cannot rewrite.
//!
//! Every rewrite here copies records into a new generation, or patches one
//! where it lies. Neither is possible for records that are not laid out the
//! way the copy expects: matrix tiles, keyed-storage pages, a packed log
//! region, a custom physical layout, or records a hash chain covers. Each
//! case asks for the operation on such a file and requires the refusal by
//! name, the file and its directory untouched, and a writer that still works.

use std::path::Path;

use varlit::{
    Error, FormatSpec, KeyedStorage, MatrixDimensions, VarlitBlock, VarlitFile, varlit_format,
};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "fixed")]
struct Tick {
    step: u64,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 2, version = 1, kind = "variable", key = "name")]
struct Setting {
    #[varlit(field_id = 1)]
    name: String,
    #[varlit(field_id = 2)]
    value: u64,
}

/// Every `Tick` the handle shows, in file order.
fn ticks(file: &VarlitFile) -> varlit::Result<Vec<u64>> {
    let mut out = Vec::new();
    let mut page = vec![Tick { step: 0 }; 3];
    let mut payload = Vec::new();
    let mut from = None;
    loop {
        let got = match from {
            None => file.blocks::<Tick>(&mut payload, &mut page)?,
            Some(from) => file.blocks_from::<Tick>(from, &mut payload, &mut page)?,
        };
        out.extend(page[..got.filled].iter().map(|tick| tick.step));
        match got.next {
            Some(next) => from = Some(next),
            None => return Ok(out),
        }
    }
}

/// The names in the file's directory, to notice a temporary file left behind.
fn listing(path: &Path) -> Vec<std::ffi::OsString> {
    let mut names: Vec<_> = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    names.sort();
    names
}

type Operation = fn(&mut VarlitFile) -> varlit::Result<()>;

const REPLACE: Operation = |file| file.replace(0, &Tick { step: 99 }).map(drop);
const REPLACE_FIXED: Operation = |file| file.replace_fixed(0, &Tick { step: 99 }).map(drop);
const REPLACE_BLOCK: Operation = |file| file.replace_block(0, &Tick { step: 99 }).map(drop);
const REPLACE_REWRITE: Operation = |file| file.replace_rewrite(0, &Tick { step: 99 }).map(drop);
const DEFRAGMENT: Operation = |file| file.defragment().map(drop);

/// Runs each operation on `file`, which holds ticks 1 and 2, and requires
/// the named refusal with nothing written. `publish` is how this format makes
/// an append visible.
fn assert_refused(
    mut file: VarlitFile,
    spec: FormatSpec,
    path: &Path,
    publish: Operation,
    cases: &[(&str, Operation, &str)],
) -> varlit::Result<()> {
    file.push(&Tick { step: 1 })?;
    file.push(&Tick { step: 2 })?;
    publish(&mut file)?;
    assert_eq!(ticks(&file)?, [1, 2]);

    for (name, operation, message) in cases {
        let bytes = std::fs::read(path)?;
        let names = listing(path);
        match operation(&mut file) {
            Err(Error::InvalidFormatSpec(actual)) => assert_eq!(actual, *message, "{name}"),
            other => panic!("{name}: {other:?}"),
        }
        assert!(std::fs::read(path)? == bytes, "{name} changed the file");
        assert_eq!(listing(path), names, "{name} left a file behind");
        assert_eq!(ticks(&file)?, [1, 2], "{name}");
    }

    // A refusal is not a failure of the writer: it keeps appending.
    file.push(&Tick { step: 3 })?;
    publish(&mut file)?;
    assert_eq!(ticks(&file)?, [1, 2, 3]);
    drop(file);
    let reopened = VarlitFile::open_readonly(spec, path)?;
    assert_eq!(ticks(&reopened)?, [1, 2, 3]);
    Ok(())
}

const SYNC: Operation = |file| file.sync().map(drop);
const COMMIT: Operation = |file| file.commit().map(drop);
const FLUSH: Operation = |file| file.flush().map(drop);

// A computed schema hash and no other policy: new files get a log region.
varlit_format! {
    struct Region {
        magic: b"GREFREG1";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32;
        blocks: [Tick];
    }
}

#[test]
fn a_log_region_file_refuses_every_replacement() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("region.varlit");
    let spec = Region::spec();
    assert!(spec.log_region_by_default());
    assert_refused(
        VarlitFile::create(spec, &path)?,
        spec,
        &path,
        SYNC,
        &[
            (
                "replace",
                REPLACE,
                "in-place replacement is not supported on a file with a log region",
            ),
            (
                "replace_fixed",
                REPLACE_FIXED,
                "in-place replacement is not supported on a file with a log region",
            ),
            (
                "replace_block",
                REPLACE_BLOCK,
                "replace_block is not supported on a file with a log region",
            ),
            (
                "replace_rewrite",
                REPLACE_REWRITE,
                "native rewrite is not supported on a file with a log region",
            ),
        ],
    )
}

varlit_format! {
    struct Keyed {
        magic: b"GREFKEY1";
        version: 1;
        endian: little;
        integrity: crc32;
        blocks: [Tick, Setting];
    }
}

varlit_format! {
    struct KeyedWithLiveness {
        magic: b"GREFKEY2";
        version: 1;
        endian: little;
        integrity: crc32;
        index: block_offset_chain;
        commit: transaction_marker(on_flush);
        liveness: footer_flags;
        blocks: [Tick, Setting];
    }
}

fn keyed(spec: FormatSpec) -> FormatSpec {
    spec.with_keyed_storage(KeyedStorage::IN_PLACE)
        .with_ring_bytes(1 << 20)
}

#[test]
fn a_keyed_storage_file_refuses_a_copying_replacement() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("keyed.varlit");
    let spec = keyed(Keyed::spec());
    assert_refused(
        VarlitFile::create(spec, &path)?,
        spec,
        &path,
        SYNC,
        &[
            (
                "replace_block",
                REPLACE_BLOCK,
                "replace_block is not supported for keyed storage",
            ),
            (
                "replace_rewrite",
                REPLACE_REWRITE,
                "native rewrite is not supported for keyed storage",
            ),
        ],
    )
}

#[test]
fn a_keyed_storage_file_refuses_defragment() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("keyed-live.varlit");
    let spec = keyed(KeyedWithLiveness::spec());
    assert_refused(
        VarlitFile::create(spec, &path)?,
        spec,
        &path,
        COMMIT,
        &[(
            "defragment",
            DEFRAGMENT,
            "defragment is not supported for keyed storage",
        )],
    )
}

mod matrix {
    use varlit::varlit_format;

    varlit_format! {
        pub format Sim {
            magic: b"GREFMAT1";
            version: 1;
            endian: little;
            schema_hash: computed;
            integrity: crc32_with_header;
            log_storage: linear;
            index: block_offset_chain;
            liveness: footer_flags;
            dims { cell: u32, one: u32, }
            commit: cell_bitmap { keyspace = [cell, one]; categories = [field]; };
            blocks {
                matrix Field(id = 10, dims = [cell, one], category = field, tile = [64, 1]) {
                    rho: f64,
                }
                fixed Tick(id = 1) {
                    step: u64,
                }
            }
        }
    }
}

#[test]
fn a_matrix_file_refuses_every_rewrite_of_its_log() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("matrix.varlit");
    let spec = matrix::Sim::spec();
    let file = spec.create_with_dims(
        &path,
        MatrixDimensions::from_pairs([("cell", 64), ("one", 1)]),
    )?;
    assert_refused(
        file,
        spec,
        &path,
        SYNC,
        &[
            (
                "defragment",
                DEFRAGMENT,
                "defragment is not supported for matrix storage",
            ),
            (
                "replace_fixed",
                REPLACE_FIXED,
                "record generation replacement is not supported for matrix storage",
            ),
            (
                "replace_block",
                REPLACE_BLOCK,
                "replacement is not supported for matrix storage",
            ),
        ],
    )
}

mod custom {
    varlit::varlit_format! {
        pub format Custom {
            magic: b"GRCL"; version: 1; preset: none;
            layout {
                file_header Header { bytes magic = b"GRCL"; u16 kind; }
                segment Data repeat until_eof {
                    lead_in Lead { bytes magic = b"DATA"; u16 kind;
                        i64 next = finalize(target = segment_end, relative_to = after_lead_in);
                        i64 raw = finalize(target = raw_region_start, relative_to = after_lead_in);
                    }
                    metadata Meta; raw_region Raw;
                }
            }
            blocks { fixed Tick(id = 1) { step: u64, } }
        }
    }
}

#[test]
fn a_format_with_a_custom_layout_refuses_replace_block() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("custom.varlit");
    let spec = custom::Custom::spec();
    assert_refused(
        VarlitFile::create(spec, &path)?,
        spec,
        &path,
        FLUSH,
        &[(
            "replace_block",
            REPLACE_BLOCK,
            "replacement is not supported for custom physical layouts",
        )],
    )
}

#[cfg(feature = "hash-chain")]
mod chained {
    use varlit::varlit_format;

    varlit_format! {
        pub format Shaped {
            magic: b"GREFSHA1";
            version: 1;
            endian: little;
            schema_hash: computed;
            integrity: crc32_with_header;
            commit: transaction_marker(on_flush);
            liveness: footer_flags;
            hash_chain: sha256;
            blocks {
                fixed Tick(id = 1) { step: u64, }
            }
        }
    }
}

#[cfg(feature = "hash-chain")]
#[test]
fn a_hash_chained_file_refuses_every_rewrite() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("chained.varlit");
    let spec = chained::Shaped::spec();
    assert_refused(
        VarlitFile::create(spec, &path)?,
        spec,
        &path,
        COMMIT,
        &[
            (
                "defragment",
                DEFRAGMENT,
                "defragment is not supported with a hash chain: it drops and moves records the chain covers",
            ),
            (
                "replace_fixed",
                REPLACE_FIXED,
                "in-place replacement is not supported with a hash chain: it changes records the chain covers",
            ),
            (
                "replace_block",
                REPLACE_BLOCK,
                "replace_block is not supported with a hash chain: it changes a record the chain covers",
            ),
            (
                "replace_rewrite",
                REPLACE_REWRITE,
                "replace_rewrite is not supported with a hash chain: it changes a record the chain covers",
            ),
        ],
    )
}

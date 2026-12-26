# A file with a shared log region

`region.varlit` was written by this tree from the declaration in
[`../../support/log_region_fixture.rs`](../../support/log_region_fixture.rs):
a matrix block and one log block, `log_storage: region`. One sync publishes
every cell and five events; a sixth event is written and never published.
[`../../log_region.rs`](../../log_region.rs) reads it and pins the bytes an
earlier release refuses it by.

Regenerate it only when the declaration or the records change:

```text
VARLIT_WRITE_LOG_REGION_FIXTURE=1 cargo test -p varlit \
    --features integrity,compression-zstd,mmap --test log_region the_fixture \
    -- --ignored
```

## What varlit 0.13.1 answers

The repository cannot run 0.13.1, so this was checked once outside it, with
the program below built against the published `varlit` 0.13.1 crate and the
same declaration without `log_storage` (0.13.1 does not know the key). It
opened this file and two larger ones the same test writes on request
(`VARLIT_WRITE_LOG_REGION_PROBE=<path>`: the `Sim` format of
`log_region.rs` with keyed pages past the first anchor;
`VARLIT_WRITE_LOG_REGION_GROWN=<path>`: this format with a growing `cell`
dimension and a matrix chunk past several anchors). No open changed a byte
of any file.

| Reader | File | Answer |
| --- | --- | --- |
| schema hash pinned, reader and writer | all three | `SchemaHashMismatch { expected: <hash of the undeclared format>, actual: <hash in the file> }` |
| schema hash 0, reader and writer | `region.varlit` | `InvalidCanonicalEncoding("unsupported internal record version")`: the open frames every record of a small file and meets the region's chunk, a storage record of version 8 |
| schema hash 0, reader and writer | the two larger files | `StorageVersionMismatch { storage: "matrix", expected: 3, actual: 4 }`: the open resumes at an anchor past the region's chunk and reads the matrix metadata record |

`Cargo.toml`:

```toml
[package]
name = "old-reader-0-13-1"
version = "0.0.0"
edition = "2024"
publish = false

[dependencies]
varlit = { version = "=0.13.1", features = ["integrity"] }

[workspace]
```

`src/main.rs` (the declaration is that of the support file, without
`log_storage: region;`):

```rust
mod pinned {
    varlit::varlit_format! {
        pub format RegionFixture {
            magic: b"LGRFIXT1";
            version: 1;
            endian: little;
            schema_hash: computed;
            integrity: crc32_with_header;
            ring_bytes: 69_632;
            dims { cell: u32, one: u32, }
            commit: cell_bitmap { keyspace = [cell, one]; categories = [field]; };
            blocks {
                matrix Field(id = 1, dims = [cell, one], category = field, tile = [8, 1]) {
                    rho: f64,
                }
                variable Event(id = 3) {
                    step: u64,
                    what: Vec<u8>,
                }
            }
        }
    }
}

fn show<T>(what: &str, result: varlit::Result<T>) {
    match result {
        Ok(_) => println!("{what}: OPENED"),
        Err(error) => println!("{what}: {error:?}"),
    }
}

fn main() {
    let path = std::path::PathBuf::from(std::env::args().nth(1).expect("the file"));
    let pinned = pinned::RegionFixture::spec();
    let unpinned = pinned.with_schema_hash(0);
    println!("hash of the undeclared format: {:#018x}", pinned.schema_hash());
    show("pinned reader", pinned.open_reader(&path));
    show("pinned writer", pinned.open_writer(&path));
    show("unpinned reader", unpinned.open_reader(&path));
    show("unpinned writer", unpinned.open_writer(&path));
}
```

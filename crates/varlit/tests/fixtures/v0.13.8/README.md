# Files written by varlit 0.13.8

These files were written by the published `varlit` 0.13.8 crate from the
declarations in [`../../support/compat_0_13_8.rs`](../../support/compat_0_13_8.rs).
[`../../compat_0_13_8.rs`](../../compat_0_13_8.rs) reads and continues them
with the current build, and checks that each declaration still computes the
schema hash 0.13.8 computed for it (the generator prints them).
[`../../compat_torn_tails.rs`](../../compat_torn_tails.rs) cuts copies short.

| File | What it holds | Schema hash |
| --- | --- | --- |
| `stream.varlit` | a stream with an anchor every 8 KiB, deletes, and a record after its last sync | `0x833b2d489997420e` |
| `digest.varlit` | a transaction log with an anchor every 4 KiB, open digests, index segments, block and keyed chains, a delete, an editable header region and dead records | `0x9ff91702fd3bddfb` |
| `chunked.varlit` | a big-endian log with index segments, header tails, a sealed header region and a record stored in chunks | `0x7804414dad3b9171` |
| `packed.varlit` | records compressed with zstd, one of them by chunk, and an embedded manifest | `0xcb950b4c80b48439` |
| `grown.holes` | a matrix grown past its declared rows, with single and per-channel commits, aux bytes and log records; its last publication lies in an index (`VIDX`) in an overflow region (`VOVF`) | `0x03d1fa31a6ea0ec3` |

An overflow region is at least 1 MiB long and mostly zeros, so `grown.holes`
is the file without its runs of zeros: `with_holes` in the support file gives
back every byte (1,195,058 of them).

## Which releases write the same bytes

The support file compiles against every release from 0.13.1 to 0.13.8. All
of them were run on it, four times each, and the files compared outside the
bytes that change from run to run (creation nonces and the checksums over
them):

- `stream`, `digest`, `chunked` and `packed` are the same from 0.13.1 to
  0.13.8, so one fixture stands for all of them.
- `grown` is the same from 0.13.3 to 0.13.8 and differs in 0.13.1 and 0.13.2,
  which place the flag and aux pages they stage elsewhere (issue #194). The
  0.13.1 file is in [`../v0.13.1-structures`](../v0.13.1-structures/README.md).

## Regenerating

Regenerate them only when a declaration or the records in that file change.
Put the two files below in `generate/` under this directory (it is not
checked in), then run `cargo run -- ..` there and delete the `*.lock` files
it leaves.

`generate/Cargo.toml`:

```toml
[package]
name = "generate-0-13-8"
version = "0.0.0"
edition = "2024"
publish = false

[dependencies]
varlit = { version = "=0.13.8", features = ["integrity", "compression-zstd"] }

[features]
default = ["compression-zstd"]
compression-zstd = []

[workspace]
```

`generate/src/main.rs`:

```rust
#[path = "../../../../support/compat_0_13_8.rs"]
mod formats;

fn main() -> varlit::Result<()> {
    let out = std::path::PathBuf::from(std::env::args().nth(1).expect("output directory"));
    macro_rules! write {
        ($module:ident) => {{
            let path = out.join(format!("{}.varlit", formats::$module::NAME));
            let _ = std::fs::remove_file(&path);
            formats::$module::write(&path)?;
            println!(
                "{} schema hash {:#018x}",
                formats::$module::NAME,
                formats::$module::spec().schema_hash()
            );
            path
        }};
    }
    write!(stream);
    write!(digest);
    write!(chunked);
    write!(packed);
    // Mostly zeros: kept without them.
    let grown = write!(grown);
    let bytes = std::fs::read(&grown)?;
    std::fs::write(grown.with_extension("holes"), formats::without_holes(&bytes))?;
    std::fs::remove_file(&grown)?;
    Ok(())
}
```

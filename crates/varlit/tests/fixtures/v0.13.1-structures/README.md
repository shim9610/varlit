# Structures written by varlit 0.13.1

These files were written by the published `varlit` 0.13.1 crate from the
declarations in [`../../support/compat_0_13_8.rs`](../../support/compat_0_13_8.rs),
the ones the [0.13.8 files](../v0.13.8/README.md) were written from.
[`../../compat_0_13_8.rs`](../../compat_0_13_8.rs) reads and continues them
with the current build, and checks that each declaration still computes the
schema hash 0.13.1 computed for it (the generator prints them).
[`../../compat_torn_tails.rs`](../../compat_torn_tails.rs) cuts copies of
`mixed.holes` short.

| File | What it holds | Schema hash |
| --- | --- | --- |
| `mixed.holes` | a matrix of layout version 3 and keyed storage (metadata version 7) sharing one ring of version 2, and log records | `0xc6622f8c22ae0def` |
| `grown.holes` | the grown matrix of the 0.13.8 files, whose staged flag and aux pages 0.13.1 and 0.13.2 place elsewhere (issue #194) | `0x03d1fa31a6ea0ec3` |
| `replaced.varlit` | a transaction log committed to after `replace_fixed`; 0.13.1 and 0.13.2 leave a published end older than those commits (issue #197) | `0x785c3e8f38244c83` |

A `.holes` file is the varlit file without its runs of zeros: `with_holes` in
the support file gives back every byte.

0.13.2 writes the same bytes as 0.13.1 for all three, outside those that
change from run to run. 0.13.3 to 0.13.8 write the same `mixed` and another
`grown` and `replaced`.

Regenerate them only when a declaration or the records in that file change.
Put the two files below in `generate/` under this directory (it is not
checked in), then run `cargo run -- ..` there and delete the `*.lock` files
it leaves.

`generate/Cargo.toml`:

```toml
[package]
name = "generate-0-13-1"
version = "0.0.0"
edition = "2024"
publish = false

[dependencies]
varlit = { version = "=0.13.1", features = ["integrity"] }

[features]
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
    write!(replaced);
    // Mostly zeros: kept without them.
    for path in [write!(mixed), write!(grown)] {
        let bytes = std::fs::read(&path)?;
        std::fs::write(path.with_extension("holes"), formats::without_holes(&bytes))?;
        std::fs::remove_file(&path)?;
    }
    Ok(())
}
```

# A keyed-storage file written by varlit 0.13.1

`keyed.varlit` was written by the published `varlit` 0.13.1 crate from the
declaration in [`../../support/compat_0_13_1.rs`](../../support/compat_0_13_1.rs):
a format with `keyed_storage: in_place`, two keyed block types and one
unkeyed. [`../../compat_0_13_1.rs`](../../compat_0_13_1.rs) reads it with the
current build, and checks that the declaration still computes the schema hash
0.13.1 computed for it (`0x5dec76e5770944d4`, which the generator prints).

Regenerate it only when the declaration or the records in that file change.
Put the two files below in `generate/` under this directory (it is not
checked in), then run `cargo run -- ..` there and delete the `*.lock` file it
leaves.

`generate/Cargo.toml`:

```toml
[package]
name = "generate-0-13-1"
version = "0.0.0"
edition = "2024"
publish = false

[dependencies]
varlit = { version = "=0.13.1", features = ["integrity"] }

[workspace]
```

`generate/src/main.rs`:

```rust
#[path = "../../../../support/compat_0_13_1.rs"]
mod formats;

fn main() -> varlit::Result<()> {
    let out = std::path::PathBuf::from(std::env::args().nth(1).expect("output directory"));
    let path = out.join(format!("{}.varlit", formats::NAME));
    let _ = std::fs::remove_file(&path);
    formats::write(&path)?;
    println!("schema hash {:#018x}", formats::Compat::spec().schema_hash());
    Ok(())
}
```

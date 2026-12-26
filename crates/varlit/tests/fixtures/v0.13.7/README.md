# Files written by varlit 0.13.7

These files were written by the published `varlit` 0.13.7 crate from the
declarations in [`../../support/compat_0_13_7.rs`](../../support/compat_0_13_7.rs).
[`../../compat_0_13_7.rs`](../../compat_0_13_7.rs) reads and continues them
with the current build, and checks that each declaration still computes the
schema hash 0.13.7 computed for it (the generator prints them).

| File | What it holds | Schema hash |
| --- | --- | --- |
| `matrix.varlit` | matrix cells in tiles published through the ring, and log records | `0xa6e6151d8fe6077e` |
| `barrier.varlit` | a `single_barrier` transaction log (`VCM2` markers) | `0x5e5dd163d3b848b0` |
| `marker.varlit` | a `transaction_marker(explicit)` log (bare `VCMT` markers) | `0x9bf556ab60642ed9` |

Regenerate them only when a declaration or the records in that file change.
Put the two files below in `generate/` under this directory (it is not
checked in), then run `cargo run -- ..` there and delete the `*.lock` files
it leaves.

`generate/Cargo.toml`:

```toml
[package]
name = "generate-0-13-7"
version = "0.0.0"
edition = "2024"
publish = false

[dependencies]
varlit = { version = "=0.13.7", features = ["integrity"] }

[workspace]
```

`generate/src/main.rs`:

```rust
#[path = "../../../../support/compat_0_13_7.rs"]
mod formats;

fn main() -> varlit::Result<()> {
    let out = std::path::PathBuf::from(std::env::args().nth(1).expect("output directory"));
    macro_rules! write {
        ($($module:ident),*) => {$(
            let path = out.join(format!("{}.varlit", formats::$module::NAME));
            let _ = std::fs::remove_file(&path);
            formats::$module::write(&path)?;
            println!(
                "{} schema hash {:#018x}",
                formats::$module::NAME,
                formats::$module::Compat::spec().schema_hash()
            );
        )*};
    }
    write!(matrix, barrier, marker);
    Ok(())
}
```

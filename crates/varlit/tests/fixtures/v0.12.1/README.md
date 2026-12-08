# Files written by varlit 0.12.1

`plain`, `txn`, `header`, `checkpoint` and `footer` (`.varlit`) were written
by the published `varlit` 0.12.1 crate from the declarations in
[`../../support/compat_0_12_1.rs`](../../support/compat_0_12_1.rs).
[`../../compat_0_12_1.rs`](../../compat_0_12_1.rs) reads them with the
current build.

Regenerate them only when a declaration or the records in that file change.
Put the two files below in `generate/` under this directory (it is not
checked in), then run `cargo run -- ..` there and delete the `*.lock` files
it leaves.

`generate/Cargo.toml`:

```toml
[package]
name = "generate-0-12-1"
version = "0.0.0"
edition = "2024"
publish = false

[dependencies]
varlit = { version = "=0.12.1", features = ["integrity"] }

[features]
default = ["integrity"]
integrity = []

[workspace]
```

`generate/src/main.rs`:

```rust
#[path = "../../../../support/compat_0_12_1.rs"]
mod formats;

fn main() -> varlit::Result<()> {
    let out = std::path::PathBuf::from(std::env::args().nth(1).expect("output directory"));
    macro_rules! write {
        ($module:ident, $long:expr) => {{
            let path = out.join(format!("{}.varlit", formats::$module::NAME));
            let _ = std::fs::remove_file(&path);
            formats::$module::write(&path, $long)?;
        }};
    }
    write!(plain, false);
    #[cfg(feature = "integrity")]
    write!(txn, true);
    #[cfg(feature = "integrity")]
    write!(header, false);
    write!(checkpoint, false);
    write!(footer, false);
    Ok(())
}
```

The other direction was checked by hand at 0.13.0: 0.12.1 refuses each of the
same five files written by 0.13.0, with
`InvalidCanonicalEncoding("native file-header reserved flags must be zero")`.

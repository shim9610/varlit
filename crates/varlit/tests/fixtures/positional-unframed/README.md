# Files written by the unframed positional rule

Both files were written from the declarations in
[`../../codec_nested_variable_blocks.rs`](../../codec_nested_variable_blocks.rs)
by the tree at commit `0b184ae`, the last one before variable blocks in
positional slots were framed. That tree writes the container markers and the
codec bytes of varlit 0.13.x.

- `legacy.varlit` (format `Legacy`, marker `VARVE1`): one `Outer` holding a
  `Vec` of one `Item`, one `TailItem` (a fixed block whose last field is an
  `Item`) and one `Holder`. These are the two positional shapes the old rule
  reads back, because the variable block runs to the end of its slot.
  The test reads them with the current build, appends by the file's own rule
  and checks that the marker stays `VARVE1`.
- `plain.varlit` (format `Plain`, marker `VARVE1`): one `Item`, one `Holder`
  (a variable block as a field of a variable block) and one `Point`. No block
  holds a variable block in a positional slot, so the current build must write
  the same bytes. The test writes the same records and compares the files.

Records written, in order:

```rust
// legacy.varlit
file.push(&Outer { items: vec![item(1)] })?;
file.push(&TailItem { tail: 9, inner: item(2) })?;
file.push(&Holder { item: item(3), n: 4 })?;
// plain.varlit
file.push(&item(1))?;
file.push(&Holder { item: item(2), n: 3 })?;
file.push(&Point { x: 4, y: -5 })?;
```

The same tree, given a file the current build wrote for `Nested` (marker
`VARVF1`), refused it at open with `Err(UnsupportedContainer)`.

Regenerate only if these declarations or records change: check out
`0b184ae`, add a test with the declarations and records above that creates the
two files with `VarlitFile::create` and `sync`, run it, and copy the files
here.

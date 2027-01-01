# Custom Codec Guide

Most block fields can use built-in codecs: scalars, `bool`, `String`,
`Vec<u8>`, selected typed vectors, fixed arrays, tuples, `Option`, `BTreeMap`,
`HashMap`, and the typed references `RecordRef`, `RecordRange`, `KeyRef` and
`MatrixRef`. Add a custom codec when a field type has its own stable wire
meaning.

## Implement Encode And Decode

Implement `VarlitEncode` and `VarlitDecode` for the field type, and
`VarlitEmpty` if the type is a field of a derived or generated block: reads
decode into a value the caller owns, so every field needs a starting value. Use
the provided `Encoder` and `Decoder` methods so bytes stay endian-aware.

```rust
use varlit::{Decoder, Encoder, VarlitDecode, VarlitEmpty, VarlitEncode, WireType};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct TimestampMillis(u64);

impl VarlitEmpty for TimestampMillis {
    fn empty() -> Self {
        Self(0)
    }
}

impl VarlitEncode for TimestampMillis {
    const WIRE_TYPE: WireType = WireType::U64;
    const SCHEMA_ID: u64 = 0x54_53_4d_53_00_00_00_01; // "TSMS" v1

    fn encode_varlit(&self, encoder: &mut Encoder) -> varlit::Result<()> {
        encoder.write_u64(self.0);
        Ok(())
    }
}

impl VarlitDecode for TimestampMillis {
    const WIRE_TYPE: WireType = WireType::U64;
    const SCHEMA_ID: u64 = <TimestampMillis as VarlitEncode>::SCHEMA_ID;

    fn decode_varlit(decoder: &mut Decoder<'_>) -> varlit::Result<Self> {
        Ok(Self(decoder.read_u64()?))
    }
}
```

The type can now be used in derived blocks:

```rust
#[derive(Clone, Debug, PartialEq, varlit::VarlitBlock)]
#[varlit(id = 120, version = 1, kind = "variable", key = "id")]
struct Event {
    #[varlit(field_id = 1)]
    id: u64,
    #[varlit(field_id = 2)]
    created_at: TimestampMillis,
}
```

If the custom type is part of a key, it must also satisfy the key bounds:
`Eq + Hash + Clone + Send + Sync + 'static`.

## Declare A Schema Identity

`SCHEMA_ID` is mandatory in practice: `#[derive(VarlitBlock)]` asserts at compile
time that every field type's `VarlitEncode` and `VarlitDecode` declare a non-zero
`SCHEMA_ID`, and a field whose codec leaves the trait default `0` fails to
compile with a message naming the field. The rule is wire-type agnostic, and
wrapping the codec in `Option`, `Vec`, an array, a map, or a tuple does not
satisfy it: container identities fold their elements, so a missing element
identity propagates outward as "no identity".

The reason is that block fingerprints previously identified a field type by its
source spelling and coarse wire type. Two hand-written codecs spelled the same
and declaring the same wire type could emit different bytes and still compute
the same schema hash. `SCHEMA_ID` is the value that separates them, and derived
blocks fold every field's encode and decode identity into
`SCHEMA_FINGERPRINT`, so identity is transitive through nesting.

Choosing a value:

- Pick something stable and unique to *this* codec — a constant derived from the
  type's fully qualified name plus a revision counter reads well.
- Change it whenever the emitted bytes change in a way readers must notice.
  That is the whole contract: `SCHEMA_ID` changes the computed schema hash, and
  a pinned computed hash then fails closed with `SchemaHashMismatch`.
- Keep the encode and decode values equal unless the two sides genuinely
  describe different wire meanings.
- Never reuse another codec's value to make an old hash keep matching.

Every built-in codec already declares one, so this is a rule about *your* types,
not a gap you have to work around. Scalars declare leaf identities; containers —
`Option`, `Vec`, arrays, tuples, `BTreeMap`, `HashMap` — fold their elements'
identities together with a tag and arity; and the two value-level helpers do the
same: `ChunkedBytes` folds the `chunked_bytes` tag, its container-format version,
and `Vec<u8>`'s identity, and `PackedBitmap` folds the `packed_bitmap` tag with
the `u64` bit length and `Vec<u8>` payload it emits. Both are const expressions
over compile-time constants, so they are stable across builds and platforms, and
both work as ordinary derived variable fields. The reference types
(`RecordRef`, `RecordRange`, `KeyRef`, `MatrixRef`) fold a tag, the identities
of what they emit, and their target block's id and version
([references](api-reference.md#references-between-storage-kinds)).

Note the version component in `ChunkedBytes`: folding the container-format
version into the identity means bumping that version changes the identity rather
than silently reusing it. That is a good pattern to copy for any codec whose
framing carries its own version.

Enum-like values should use this same explicit pattern. Pick a stable
integer or string representation, reject unknown discriminants unless they are
part of the format contract, and bump the block or field-level semantic version
when the meaning changes.

## Charge Every Owned Allocation (mandatory)

A decoder that allocates *anything whose size comes from the input* must charge
those bytes to the materialization budget with
`Decoder::charge_materialization`, **before** it reserves or allocates them.

This is an obligation on you, not a guarantee the library can enforce.
`VarlitDecode` is a plain trait: nothing in it can force a custom implementation
to call `charge_materialization`, so a custom codec that skips the call
allocates outside every configured `ReadLimits` ceiling. Custom codecs are
trusted format-author code — the same trust level as the format declaration
itself — so this is a rule you follow, not a sandbox that contains you. Every
built-in codec already follows it; treat that as the standard your codec is
held to, not as a safety net that also covers yours.

The order matters as much as the call. Charging *after* the allocation makes
the limit a report rather than a ceiling: the memory is already taken by the
time the refusal is returned. The sequence is always

1. read the length or count;
2. reject an extent the remaining input cannot possibly contain;
3. `charge_materialization(bytes, "resource name")?`;
4. `try_reserve_exact` / allocate;
5. fill.

Charge the bytes the *program* will own, not the bytes on the wire. For a
`Vec<f64>` decoded from eight bytes per element those happen to match; for a
`Vec<u32>` decoded from a one-byte-per-element compact encoding they do not,
and the resident cost is what a limit exists to bound.

```rust
use std::mem::size_of;

use varlit::{Decoder, Encoder, Error, VarlitDecode, VarlitEncode, WireType};

#[derive(Clone, Debug, PartialEq)]
struct Samples(Vec<f64>);

impl VarlitEncode for Samples {
    const WIRE_TYPE: WireType = WireType::Bytes;
    const SCHEMA_ID: u64 = 0x53_41_4d_50_00_00_00_01; // "SAMP" v1

    fn encode_varlit(&self, encoder: &mut Encoder) -> varlit::Result<()> {
        encoder.write_u64(self.0.len() as u64);
        for value in &self.0 {
            encoder.write_u64(value.to_bits());
        }
        Ok(())
    }
}

impl VarlitDecode for Samples {
    const WIRE_TYPE: WireType = WireType::Bytes;
    const SCHEMA_ID: u64 = <Samples as VarlitEncode>::SCHEMA_ID;

    fn decode_varlit(decoder: &mut Decoder<'_>) -> varlit::Result<Self> {
        // 1. The count is attacker-controlled input, so nothing is sized from
        //    it until it has been validated.
        let count = decoder.read_len()?;
        // 2. A count the input cannot back is malformed, not an allocation
        //    request. This check alone caps `count` at the payload length.
        let wire_bytes = count
            .checked_mul(8)
            .ok_or(Error::LengthOverflow { value: u64::MAX })?;
        if wire_bytes > decoder.remaining() {
            return Err(Error::UnexpectedEof);
        }
        // 3. Charge the RESIDENT cost before taking it. A refusal here returns
        //    `Error::LimitExceeded` with nothing allocated.
        let owned_bytes = (count as u64)
            .checked_mul(size_of::<f64>() as u64)
            .ok_or(Error::ResourceArithmeticOverflow { resource: "samples" })?;
        decoder.charge_materialization(owned_bytes, "samples")?;
        // 4. Only now is the memory taken, and even then fallibly.
        let mut values = Vec::new();
        values
            .try_reserve_exact(count)
            .map_err(|_| Error::AllocationFailed {
                resource: "samples",
                requested: owned_bytes,
            })?;
        // 5. Fill.
        for _ in 0..count {
            values.push(f64::from_bits(decoder.read_u64()?));
        }
        Ok(Self(values))
    }
}

impl varlit::VarlitEmpty for Samples {
    fn empty() -> Self {
        Self(Vec::new())
    }
}
```

### Reuse an owned value's storage

Reads decode into a value the caller keeps (`get(&key, &mut out)`,
`next_into(&mut out)`, paged `blocks`). The default
`VarlitDecode::decode_varlit_into(out, decoder)` decodes a fresh value and
assigns it. A codec that owns heap storage can override it to refill `out` in
place, so a reused value stops allocating once it has held its largest record.
The override must accept exactly the bytes `decode_varlit` accepts, charge the
same materialization budget, and leave `out` equal to what `decode_varlit`
would return; on error `out` must stay a valid value, though its contents are
unspecified.

### Test allocation accounting with a negative control

A codec that charges correctly and one that does not are indistinguishable on
well-formed input: both round-trip. The difference is only visible when the
budget is smaller than the value, so write that case explicitly. Give the
decoder a materialization limit below the owned size and require a typed
refusal:

```rust
#[test]
fn samples_refuse_to_materialize_past_the_budget() {
    let bytes = varlit::encode_to_vec(&Samples(vec![1.0; 64]), varlit::Endian::Little)
        .expect("encode");

    // 512 owned bytes are needed; 256 are offered.
    let refused = Decoder::decode_from_slice_limited::<Samples>(
        &bytes,
        varlit::Endian::Little,
        256,
    );
    assert!(
        matches!(
            refused,
            Err(Error::LimitExceeded { resource: "samples", limit: 256, .. })
        ),
        "an uncharged codec returns Ok here: {refused:?}"
    );

    // The control: the same input inside its budget must still decode, so the
    // test cannot pass because the codec is simply broken.
    Decoder::decode_from_slice_limited::<Samples>(&bytes, varlit::Endian::Little, 512)
        .expect("the value fits its own budget");
}
```

Delete the `charge_materialization` line and the first assertion fails with
`Ok(..)`. This regression detects the omitted charge for the tested value and
limit. It does not establish correct allocation accounting for every value or
branch of a custom codec.

## Codec Rules

- Make encoding canonical: the same value should produce the same bytes.
- Declare `SCHEMA_ID` on both impls, and revise it whenever the bytes change.
- Honor `encoder.endian()` and `decoder.endian()` for multibyte numbers.
- Return `UnexpectedEof`, `LengthOverflow`, or another `varlit::Error` instead
  of panicking on malformed input.
- Keep decode strict enough that invalid bytes do not silently become valid
  business values.
- Charge every input-sized owned allocation with
  `Decoder::charge_materialization` *before* reserving it, and cover it with a
  negative self-test — see "Charge Every Owned Allocation" above.
- Avoid embedding Rust memory layout unless using the explicit zero-copy API.
- For map-like custom types, sort keys before encoding if insertion order is
  not semantically meaningful.

For variable blocks, the derive macro wraps each field payload with field id,
wire type, and length. Unknown field ids with known wire types are skipped.
Unknown wire type values are malformed data.

## Fallible ownership in custom codecs

The 0.13.0 [fallible ownership helpers](api-reference.md#fallible-ownership)
can be used by custom codecs, but do not replace decoder budget accounting.
`TryClone` implementations must use fallible allocation for newly owned fields,
clean up partial output and preserve their source on refusal. Existing `Clone`
does not inherit that contract. Read-check selection also does not disable a
custom codec's required bounds or Rust value-validity checks.

## Raw Mmap And Zero-Copy

Custom codecs are still owned canonical decoding. Raw zero-copy is a separate
unsafe opt-in behind the `zero-copy` feature, which implies `mmap`.

Use `VarlitRawFixedBlock` only for fixed blocks where every payload is a valid
instance of the Rust type in raw memory layout, with matching endian, exact
`size_of::<T>()`, and valid alignment. Variable blocks are not zero-copy
eligible in the first scaffold.

```rust
#[cfg(feature = "zero-copy")]
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    varlit::VarlitBlock,
    varlit::zerocopy::FromBytes,
    varlit::zerocopy::Immutable,
    varlit::zerocopy::KnownLayout,
)]
#[repr(C)]
#[varlit(id = 121, version = 1, kind = "fixed")]
struct RawPoint {
    x: varlit::zerocopy::byteorder::U32<varlit::zerocopy::byteorder::LittleEndian>,
    y: varlit::zerocopy::byteorder::U32<varlit::zerocopy::byteorder::LittleEndian>,
}

#[cfg(feature = "zero-copy")]
unsafe impl varlit::VarlitRawFixedBlock for RawPoint {
    // The fields hold little-endian bytes on every host.
    const RAW_ENDIAN: varlit::Endian = varlit::Endian::Little;
}
```

`zerocopy::byteorder` numbers have alignment 1, so a view of `RawPoint` is
taken wherever its payload lies, and they state their byte order, so it reads
the same on every host (`point.x.get()`). They are stored exactly as the plain
`u32` they hold: switching a field between the two changes neither the file
nor the schema.

`RAW_ENDIAN` is a promise about the bytes of `Self`, and the library compares
it with the file's byte order. A type of plain `u32` fields holds the host's
order, so it declares `Endian::NATIVE`: on a host whose order is the file's the
view opens, and on any other it is refused with `ZeroCopyEndianMismatch`
(declaring a fixed order for plain fields would pass the check on a big-endian
host and read swapped values). Plain fields also need the payload aligned for
them, which a record's payload or a matrix slot generally is not, so their
views are often refused with `ZeroCopyAlignmentMismatch` on any host;
`raw_fixed_or_decode` then returns the value, copied out of the misaligned
bytes.

Default typed reads do not use this path. Callers opt in through unsafe raw
access:

```rust
// SAFETY: every handle and process keeps the backing file immutable and valid
// until `mmap` is dropped.
let mmap = unsafe { file.mmap_payloads()? };
let point = unsafe { mmap.raw_fixed::<RawPoint>(index) }?;

// Or: the view where it can be taken, the value where it is refused for byte
// order (decoded, converting it) or alignment (copied out).
let mut scratch = Vec::new();
if let Some(point) = unsafe { mmap.raw_fixed_or_decode::<RawPoint>(index, &mut scratch) }? {
    if point.is_fallback() {
        // decoded, not viewed: correct, but not zero-copy
    }
    let x = point.x;
}
```

`mmap_payloads`, `mmap_payload_window` and `mmap_payload_range` refuse a file
whose log is a shared region with `InvalidFormatSpec`: a record of the region
is not one run of the file's bytes. A new file gets such a region by default
where its format can hold one, so a format whose records are read through raw
views declares `log_storage: linear;`
([log storage](format-author-guide.md#the-same-declarations-inline-and-derived)).

The mapping constructor requires backing-file immutability for the mapping's
entire lifetime. The raw view has an additional representation contract for the
returned reference lifetime.

## Performance Check

Run the ignored smoke tests when a codec affects large field payloads, map
sorting, allocation behavior, mmap payload windows, or zero-copy reads:

```powershell
cargo test -p varlit --test perf_smoke -- --ignored --nocapture
cargo test -p varlit --features mmap --test perf_smoke -- --ignored --nocapture
cargo test -p varlit --features mmap,zero-copy --test perf_smoke -- --ignored --nocapture
```

Also add focused roundtrip and byte-stability tests for custom codecs whose
canonical representation matters.

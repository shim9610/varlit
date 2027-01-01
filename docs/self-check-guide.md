# Varlit Self-Check Guide

This guide is for application developers who need to decide whether a failure is
caused by a Varlit library bug, a bad format declaration, a wrong API call, a
feature flag mismatch, or damaged file bytes.

## Repository verification

See the [verification guide](verification.md) for native tests, public API
contracts, Kani, Loom, dependency checks and exact recorded CI results. The
read-validation, range-streaming and fallible-ownership APIs are available in
[0.13.0](api-changes.md#0130).

For the repository's portable memory-safety gate, install the qualified Miri
toolchain and run:

```sh
rustup toolchain install nightly-2026-10-12 --profile minimal --component miri
python3 scripts/check_miri.py
python3 scripts/check_miri.py --test fallible_ownership --output target/miri-report/ownership
# The same unsafe modules on a 32-bit and a big-endian target (CI runs both):
python3 scripts/check_miri.py --target i686-unknown-linux-gnu --output target/miri-report/i686
python3 scripts/check_miri.py --target s390x-unknown-linux-gnu --output target/miri-report/s390x
```

CI also runs the byte-order-sensitive safe code under big-endian Miri with
`--prefix` selections; `.github/workflows/sanitizers.yml` lists them.

The three crates deny `unsafe_code`, and `scripts/miri-scope.json` names every
file that allows it. Miri interprets the unit tests of the three modules whose
unsafe code it can execute (raw vector fills in `codec/raw_fill.rs`, raw
allocation in `fallible.rs`, the tile reader lock); for every other file the
manifest gives the reason Miri cannot (foreign calls, memory mapping,
Windows-only code) and what covers it instead. The gate refuses to run when the
sources and the manifest disagree, so `unsafe` added anywhere else fails it.
It records its toolchain, exact selected tests and complete output in
`target/miri-report/`. Tests of modules without `unsafe` are not interpreted:
safe Rust cannot cause undefined behaviour by itself. Miri does not establish
filesystem durability or cover the mmap/Windows surface; native tests and ASan
do. Default alias and validity checks remain enabled.
CI also runs the six `codec_array_allocation` integration tests under the same
interpreter, covering partial drops, array framing and the custom-codec path.

### Fuzzing

The fuzz targets live in the separate `fuzz/` workspace. CI's smoke run does
the following, on a nightly toolchain with `cargo-fuzz` 0.13.2:

```sh
cd fuzz
# Optional: start from the committed seed corpus.
for archive in seed-corpus/*.tar.zst; do zstd -dc "$archive" | tar -xf - --skip-old-files; done
cargo run --locked --example generate_corpus
cargo run --locked --example generate_matrix_reuse_corpus
cargo fuzz list
cargo fuzz run <target> -- -max_total_time=90 -rss_limit_mb=4096
```

A crash leaves its input under `fuzz/artifacts/<target>/`; replay it with
`cargo fuzz run <target> fuzz/artifacts/<target>/<file>`. `cargo test --locked
--lib` inside `fuzz/` runs the deterministic regressions kept from earlier
findings.

## Static Format Diagnostics

Run diagnostics before creating long-lived files:

```rust
let report = AppFormat::diagnostics();
assert!(report.passed(), "{report:#?}");
println!("computed schema hash: {:#018x}", report.computed_schema_hash);
```

`FormatSpec::diagnostics()` checks the static registry, schema hash state,
matrix declarations, and required feature gates. Each diagnostic has:

- `severity`: `Info`, `Warning`, or `Error`
- `domain`: where to look first
- `code`: stable machine-readable category
- `message` and optional `hint`

The codes of `diagnostics()`, `diagnose_file`, the strict self-test and
`check_file` are listed in the
[API reference](api-reference.md#diagnostic-and-check-codes).

## File Diagnostics

Use file diagnostics when a real file fails to open or read:

```rust
let report = AppFormat::diagnose_file("data.varlit");
for item in &report.items {
    eprintln!("{:?} {:?} {}: {}", item.severity, item.domain, item.code, item.message);
}
```

This opens the file read-only, reads logical payload bytes for records in the
resident directory under the format's ordinary read policy, checks the
compression feature gate (integrity checking is always compiled in since
0.14, so no CRC feature gate remains), compares embedded manifests when
present, and reports
matrix recovery findings. For a format with a shared log region
(`log_storage: region`, or the default for a format that can hold one) it reports the region, walks the
region's records, and names damage in the region by its part
([codes](api-reference.md#a-file-with-a-shared-log-region)). It does not decode application types or certify
coverage of all records. Use the [application qualification template](#application-qualification-template)
for registered typed decoding and explicit coverage results.

## End-To-End Self Test

Self-tests create a disposable Varlit file, write caller-provided sample values,
reopen it read-only, and verify that the generated/runtime APIs roundtrip those
values:

```rust
let report = AppFormat::self_test("self-check.varlit")
    .with_block(Point { x: 1, y: 2 })
    .with_keyed_block(User { id: 7, name: "Ada".into(), flags: 0 })
    .cleanup(true)
    .run();

assert!(report.passed(), "{report:#?}");
```

For matrix formats:

```rust
let report = MatrixFormat::self_test("matrix-check.varlit")
    .with_dims(MatrixDimensions::from_pairs([("scan", 2), ("ch", 2)]))
    .with_matrix_cell(MatrixKey::new(0, 0), Cell { value: 9 })
    .with_uncommitted_matrix_cell(MatrixKey::new(1, 1), Cell { value: 11 })
    .with_matrix_aux("scratch", 0, [1, 2, 3, 4])
    .cleanup(true)
    .run();
```

Use a temporary path. The self-test is non-destructive: it creates the target
with exclusive create (`create_new` for append formats,
`create_new_with_dims` for matrix formats) and never truncates or deletes a
pre-existing file. The matrix path holds the one exclusively created,
lock-bound handle from the claim through matrix initialization, so there is no
window in which the claimed pathname is re-opened. A pre-existing path is
reported as a failed step in the `CallerUsage` domain (message: "target path
already exists; the self-test never truncates or deletes pre-existing files",
backed by an `AlreadyExists` I/O error) — for append formats at the
`create file` step, for matrix formats at the `create matrix file` step —
before any modification. `cleanup(true)` only ever removes files the run
itself created (the created native file and its `.lock`), verified by
identity: the native file is deleted only while the pathname still resolves to
the file object this run created, and the marker only after re-acquiring it
through the standard writer-lock protocol. A file or marker swapped in by
another process survives cleanup.

Cleanup that cannot complete now says so (F-08). Removing the run's own
`.lock` marker requires re-acquiring it through the writer-lock protocol and
capturing its object identity; either can fail, and both used to return
silently, so a run could report `passed = true` with zero cleanup failures
while a live marker survived and the *next* run was refused by it. Each failure
is now pushed as a failed `cleanup` step in the `Environment` domain, naming
the marker path and advising that it be removed by hand. The marker itself is
still deliberately preserved in both cases: being unable to prove the marker is
ours is exactly the reason not to delete it. `ObjectRemoval::NotOwned` remains
a clean outcome for the same reason — the name resolves to something this run
did not create — so a marker replaced by another process still ends the run
without a cleanup failure.

`WriterLock::drop` still discards a marker-clear error, because `Drop` cannot
report. The consequence is no longer invisible — the next run's re-acquisition
fails loudly — but a caller that never runs the self-test still gets no signal
from that path.

## Application qualification template

No Kani, Lean or compiler plugin is required in an application. Add `tempfile`
as a development dependency, then adapt the runnable
[`check_format` example](../crates/varlit/examples/check_format.rs) to your
actual `varlit_format!` declaration. In this repository, run:

```sh
cargo run --locked -p varlit --example check_format
```

In your application's `tests/format_check.rs`, provide at least one value for
every declared block. Use boundary values and representative nested data as
additional samples:

```rust
#[test]
fn application_format_roundtrips() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let samples = AppFormat::self_test(directory.path().join("samples.varlit"))
        .with_block(Point { x: u64::MAX, y: i64::MIN })
        .with_keyed_block(Reading { station: 42, samples: vec![0, 1, u64::MAX] })
        .cleanup(true)
        .run_strict();
    assert!(samples.passed(), "{samples:#?}");
    Ok(())
}
```

Run `cargo test --test format_check` in that project and in its CI.
`run_strict()` requires a value roundtrip sample for every declared block,
strict read checks, no unresolved format warnings and no skipped steps. A missing
sample names the block ID and fails before any file is created. Uncommitted-cell
and auxiliary-byte probes do not replace value samples. Existing `run()` keeps
its permissive behavior. Matrix samples use `with_dims` and
`with_matrix_cell`; they test the supplied cells, not every matrix coordinate.

### Inspect an API-produced artifact

After explicitly publishing writes and closing the writer, inspect the actual
output with the same format:

```rust
let report = AppFormat::check_file("output.varlit")?;
for condition in report.checks() {
    println!("{} {:?} block={:?} offset={:?}: {} {:?}",
        condition.code, condition.status, condition.block_id, condition.offset,
        condition.message, condition.error);
}
assert!(report.passed(), "{report:#?}");
```

`passed()` holds for a file whose every byte the check can account for: a
format with `log_storage: linear` and neither matrix nor keyed storage. A
file with a log region (what a new file of a format with log blocks and a
computed schema hash gets by default), a matrix or keyed storage reports
`file.published_extent` as `Unverified`, so `passed()` is `false` for it
however sound the file is. For such a file, require that nothing is
`Violated` and that the extent is the only condition left `Unverified`:

```rust
use varlit::FileCheckStatus;

for condition in report.checks() {
    let unverified_extent = condition.code == "file.published_extent"
        && condition.status == FileCheckStatus::Unverified;
    assert!(
        unverified_extent
            || matches!(
                condition.status,
                FileCheckStatus::Passed | FileCheckStatus::NotApplicable
            ),
        "{condition:#?}"
    );
}
```

The [`check_format` example](../crates/varlit/examples/check_format.rs) does
this.

The macro registers every declared block type automatically, including
user-derived types. This read-only check validates native structure, schema
pinning, embedded manifest identity when present, stored cyclic redundancy
checks (CRCs), complete typed payload decoding and keyed predecessor identity.
It includes nonresident records and typed tombstone keys, including
delete/reinsert chains. An ordinary trusted-read policy cannot disable these
explicit checks. Physical bytes beyond the inspected publication prevent
a pass. No writer lock is acquired, removed or repaired.

| Status | Meaning |
| --- | --- |
| `Passed` | This condition completed for the inspected bytes |
| `Violated` | A required condition failed; inspect the error and location |
| `Unverified` | Coverage or prerequisites are missing, or inspection was refused/interrupted |
| `NotApplicable` | The format does not require this condition, such as a data CRC it does not store |

`passed()` requires every condition to be `Passed` or `NotApplicable`.
No observed records for a declared type, disabled/mismatched computed schema
pinning, an existing writer marker, or insufficient resource limits cannot
silently pass. Use a fixture containing every block to qualify the whole
format; an incomplete fixture is not thereby a corrupt file. To inspect
legitimate larger records, supply finite limits with
`AppFormat::check_file_with_resource_limits(path, limits)`.

Full matrix-cell payload coverage and custom physical-layout payload mappings
currently report `Unverified`. The disk-index companion condition always
reports `NotApplicable`, because no block declares a disk index.
Merge-operation keys and envelopes are inspected, but their separate operation
codecs are not registered and therefore also prevent a pass. Custom
physical layout headers and segment structure are still inspected. The checker
does not inspect application-owned companion files. Stream files have none; a
`.vks` left by an earlier release is ignored.

The file and its companions must remain unchanged throughout inspection; marker
absence alone cannot establish this. Custom codec/key callbacks must terminate,
respect Rust safety and avoid modifying the inspected files. Catchable callback
panics produce `Unverified`; aborts and nonterminating callbacks cannot be
recovered by this API. Read `report.preconditions()` with the results.

These are explicit, potentially full-file checks, outside ordinary reads and
appends. Work includes the native structural/CRC walks and typed decoding;
scratch is reused between records, while decoded values and custom keys use
their normal codec allocation contracts. No constant-time or total process-memory
bound is implied. A sample pass establishes only those sample roundtrips; an
artifact pass applies only to that inspection under its listed preconditions.
Neither is a formal proof for all values, future mutations or crash durability.

## Resource-Limit Failures

Resource errors are policy results, not automatically library defects:

| Error | Meaning | First action |
| --- | --- | --- |
| `MissingResourceLimit` | A low-level or explicitly unresolved policy reached an operation that requires a resolved value. Ordinary generated open/create APIs resolve standard runtime defaults automatically. | Report this if it occurs through an ordinary generated API; otherwise resolve the `FormatSpec` or use a generated runtime-policy method. |
| `TrustedUnboundedRequiresExplicitApi` | An ordinary API received a trusted-unbounded field. | Use finite limits for untrusted data; use the visibly named trusted API only for controlled input. |
| `LimitExceeded` | A decoded claim or operation exceeded a selected runtime ceiling before the large read/allocation. | Verify the file claim, then raise the call-time resource policy only if the dataset is legitimate. |
| `ResourceArithmeticOverflow` | A claimed range/product cannot be represented safely. | Treat the file as invalid; do not retry with a larger limit. |
| `AllocationFailed` | A checked reservation failed even though the numeric ceiling allowed it. | Reduce the operation/dataset or available-memory pressure. |

When reporting a suspected Varlit bug, include the selected `ReadLimits`, the
failing API, and whether the input was opened through an ordinary or explicitly
trusted method. This distinguishes a format-policy mistake from an allocation
or validation ordering defect.

## External Compatibility Harnesses

When custom physical layout behavior is in question, run the optional Python
harnesses to compare Varlit output with established readers and writers:

The harness requirements need Python 3.12 or newer because they use NumPy 2.5.

```powershell
python -m venv .venv-tdms
.\.venv-tdms\Scripts\python.exe -m pip install -r scripts\requirements-tdms-harness.txt
.\.venv-tdms\Scripts\python.exe scripts\verify_tdms_with_nptdms.py
.\.venv-tdms\Scripts\python.exe scripts\verify_nptdms_multichannel_with_varlit.py
.\.venv-tdms\Scripts\python.exe scripts\verify_bmp_with_pillow.py
```

The TDMS harnesses check Varlit-authored example files against `npTDMS` and
`npTDMS`-authored scalar type matrix files against a Varlit-based example
adapter. The tested TDMS cases include signed/unsigned integer widths,
single/double floats, booleans, strings, timestamps, complex single/double
floats, changed raw-data-index segments, `same-as-previous` raw-index reuse,
mixed objects in one segment, and Varlit append into an npTDMS-authored file.
The Varlit-authored direction also covers npTDMS-readable
`SingleFloatWithUnit`/`DoubleFloatWithUnit` channel type ids; the reverse
npTDMS-authored direction omits those two because npTDMS 1.11.0 does not author
them correctly through its normal `ChannelObject` writer path. The BMP harness
checks a non-TDMS layout in both directions with Pillow.

For TDMS-style work, the repository contains adapter interoperability examples
and tests, not a Varlit-provided TDMS reader/writer. Varlit owns the generic
physical-layout
capabilities — declaring headers, lead-ins, metadata and raw regions and footers,
validating literal and caller fields, finalized offsets and segment bounds,
appending complete segments, and exposing offsets, lengths, byte ranges and
tolerant scan reports. An external TDMS adapter owns TDMS semantics: object
paths, raw-data-index grammar, property typing, timestamp conversion, waveform
time tracks, scaling, DAQmx raw scalers, interleaving, and any export. Use that
split to decide whether a failure belongs to Varlit's generic API or to
caller-owned TDMS semantics. A quick rule:

- If strict layout open succeeds, `inspect_layout_file_report` is complete, and
  the adapter can read the required metadata/raw byte ranges, failures in TDMS
  object paths, property typing, scaling, timestamps, channel slicing, or export
  are caller/adapter issues.
- If a valid external physical layout cannot be declared, cannot stream or read
  required byte ranges, or cannot report a truncated tail before TDMS semantics
  run, treat it as a Varlit API limitation.

## Domain Meaning

- `FormatDefinition`: the declared schema or policy is suspicious.
- `CallerUsage`: API call, dimensions, key, block type, commit state, or sample
  setup is wrong.
- `FeatureGate`: enable the required Cargo feature, such as
  `compression-zstd`.
- `FileData`: the bytes on disk do not match the supplied static format or
  failed integrity/decode checks.
- `Environment`: filesystem permissions, writer lock, or concurrent process
  issue.
- `LibraryInvariant`: a self-test roundtrip mismatch after successful write and
  read. First check custom codecs; if those are simple/correct, minimize and
  report as a likely Varlit bug.

## Practical Rule

If `diagnostics()` passes and a self-test using your actual generated format and
sample values passes, but your application path still fails, start by checking
caller-owned policy: dimensions, key construction, commit timing, sidecar
generation, migration functions, and custom codec semantics.

## Scalable I/O validation

The repository supplies explicit validation runners; ordinary unit-test success
is not evidence that their ignored, large-file or timed workloads ran. On Linux,
use Python 3 and the repository's Rust toolchain:

```sh
python3 scripts/qualify_scalable.py --profile qualification --epochs 256 --kill-cycles 128 --output /path/to/new-qualification
cargo build --locked --release -p varlit --example scalable_load --example matrix_soak
python3 scripts/load_scalable.py --suite large --only raw-20g --only stream-20g --only stream-r8-20g --output /path/to/new-report --data-root /path/to/new-data
```

Qualification checks model histories, independent reader snapshots, stream
writer process-kill recovery with a live reader kept across each crash, and a
redb oracle for the page tree of the private scratch index. Real-file
runs write, verify and delete owned payload files; sparse addressability probes
are separate and do not measure storage bandwidth. Use each runner's `--help`
for workload sizes, timeouts and comparison options.

In a stream case with readers (`stream-r4-20g`, `stream-r8-20g`), the readers
open once the base epochs are published and read repeatedly until the writer
finishes. This measures saturation behavior, with variable total read work.
Record CPU quota/throttling before attributing a wall-time difference to the
library.

Compare reports with `python3 scripts/compare_load.py --before before/report.json
--after after/report.json`; repeat each flag for separate alternating runs.
Each side needs at least three samples. The comparator rejects unequal work,
snapshot traces, CPU quotas or workload settings. By default it fails a greater
than 5% increase in median completion time, CPU time or bytes written, or in
maximum observed process RSS. Decide the tolerance before measuring; do not
raise it or discard slow samples to obtain a pass. This local gate does not
replace latency-distribution review or account for every source of host noise.

For continuous testing, first inspect the space requirement without running:

```sh
python3 scripts/endurance.py --mode matrix --hours 24 --output /path/to/new-matrix-report --data-root /path/to/new-matrix-data --plan
python3 scripts/endurance.py --mode io --hours 24 --file-gib 20 --output /path/to/new-io-report --data-root /path/to/new-io-data --plan
```

Remove `--plan` to execute; use `--hours 72` for a longer run. Run matrix and I/O
campaigns sequentially. Output and data directories must be new, outside the
checkout, with existing parents. Keep source and binaries unchanged throughout.
Matrix mode retains pinned and following readers during mutation; I/O mode
rotates the `raw-20g`, `stream-20g` and `stream-r8-20g`
cases, with full
payload verification and cleanup each cycle. The requested duration is a lower
bound: I/O finishes the current case before stopping.

Monitor the top-level `report.json` (`status`, `phase`, `heartbeat_utc`, `cycles`).
Success requires exit code zero, `status: passed`, `cleanup_verified: true` and
all cycles passing. Preserve failed reports and data; do not automatically retry
or reduce workload size. SIGINT/SIGTERM to the top-level runner requests orderly
shutdown; SIGKILL or machine termination cannot guarantee cleanup.

These checks do not simulate power loss or establish Windows runtime behavior.
The default matrix hot set is 256 MiB and may fit entirely in RAM; it does not
prove performance for a working set larger than available memory. Stream
process-kill tests do not cover every ENOSPC boundary.

## Native platform I/O checks

Run the same focused gate used by CI on Linux, Windows and macOS:

```sh
python scripts/check_platform_io.py --output target/platform-io
```

It tests temporary directory spills, unpublished and torn matrix publications,
matrix checkpoints, bounded record and matrix-cell mappings, keyed
predecessors, an external merge and independent readers.
Each named test must run exactly once and pass the test runner's temporary-file
cleanup check. A missing or filtered-out test fails the gate. Commands run
sequentially; each has a 15-minute timeout including initial compilation.

`summary.json` records the OS, architecture, compiler, source HEAD, whether the
checkout is dirty, exit statuses and durations. Individual logs are kept beside
it, including failures. CI preserves those files as `platform-io-<runner>`
artifacts for 14 days. A dirty local tree is not identified by HEAD alone.

These are correctness checks on the runner's filesystem. They do not establish
sustained throughput, long-duration reliability, every filesystem's semantics,
or power-loss durability. Default and all-feature workspace tests also run on
all three operating systems; the feature-specific Clippy matrix runs on Linux
and Windows. The pinned MSRV job retains the compiler diagnostic snapshot tests.


## Experimental matrix reuse

With `experimental-matrix-reuse` enabled, run its bounded model, reader/writer,
space-growth, page-boundary, bounded-cache and cross-process regressions:

```sh
cargo test -p varlit --features experimental-matrix-reuse,__test-fault-injection --test experimental_matrix_reuse
```

An explicitly requested longer local load check uses 4,096-row chunks, eight
independent readers, 4 KiB page reuse, repeated publications and a fixed primary-size assertion:

```sh
VARLIT_REUSE_SOAK_SECONDS=60 cargo test --release -p varlit --features experimental-matrix-reuse --test experimental_matrix_reuse reuse_load_campaign -- --ignored --nocapture
```

Set `VARLIT_REUSE_SOAK_ROOT` to an existing directory on the filesystem to
measure. Set `VARLIT_REUSE_SOAK_ROWS` to 1–1,048,576 rows (default 8,192)
to vary the range size; each reader verifies the complete range. The test creates
and removes its own temporary child directory. An unset
root uses the OS temporary directory, which may be memory-backed. This test is
not a power-loss simulator or a qualification claim; see the
[experimental contract](experimental-matrix-reuse.md).

use std::fs;
use std::path::Path;

use varlit::{Endian, LayoutFieldValue, LayoutValue, SegmentWrite, encode_to_vec};
use varlit_fuzz::{
    FuzzCell, FuzzCellKey, FuzzLayoutFormat, FuzzMatrixFormat, FuzzMatrixFormatDims,
    FuzzNativeFormat, FuzzPoint, FuzzRecord,
};

fn main() -> varlit::Result<()> {
    let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("corpus");
    let scratch = std::env::temp_dir().join(format!("varlit-fuzz-seeds-{}", std::process::id()));
    fs::create_dir_all(&scratch)?;

    generate_native(&corpus, &scratch)?;
    generate_codec(&corpus)?;
    generate_layout(&corpus, &scratch)?;
    generate_matrix(&corpus, &scratch)?;
    generate_streams(&corpus)?;
    generate_damage(&corpus)?;
    generate_append_log(&corpus)?;
    generate_features(&corpus)?;
    fs::remove_dir_all(&scratch)?;
    Ok(())
}

fn generate_native(corpus: &Path, scratch: &Path) -> varlit::Result<()> {
    let output = corpus.join("native_arbitrary");
    fs::create_dir_all(&output)?;
    let path = scratch.join("native.varlit");
    let mut writer = FuzzNativeFormat::create_writer(&path)?;
    writer.push_fuzz_point(&FuzzPoint { x: 7, y: -11 })?;
    writer.push_fuzz_record(&FuzzRecord {
        id: 42,
        name: "seed".to_owned(),
        payload: vec![0xA5; 128],
        values: vec![-1, 0, 1],
    })?;
    writer.flush()?;
    writer.sync()?;
    drop(writer);
    fs::copy(&path, output.join("valid-native.varlit"))?;
    // A valid container with damaged payload CRC reaches the on-demand read
    // paths immediately. Random bytes almost always stop at the file header.
    let reader = FuzzNativeFormat::open_reader(&path)?.into_inner();
    let mut entries = vec![varlit::RecordIndexEntry::EMPTY; 64];
    let page = reader.index_entries(&mut entries)?;
    let payload_offset = entries[..page.filled]
        .iter()
        .find(|entry| entry.block_id() == 1)
        .expect("the native seed contains FuzzPoint")
        .payload_offset();
    let mut damaged = fs::read(&path)?;
    damaged[payload_offset as usize] ^= 0x40;
    fs::write(output.join("invalid-payload-crc.varlit"), damaged)?;
    Ok(())
}

fn generate_codec(corpus: &Path) -> varlit::Result<()> {
    let output = corpus.join("codec_arbitrary");
    fs::create_dir_all(&output)?;
    let point = encode_to_vec(&FuzzPoint { x: 1, y: -2 }, Endian::Little)?;
    let record = encode_to_vec(
        &FuzzRecord {
            id: 3,
            name: "codec".to_owned(),
            payload: vec![1, 2, 3, 4],
            values: vec![5, 6],
        },
        Endian::Little,
    )?;
    let chunks = varlit::ChunkedBytes::from_zstd_chunks(
        &vec![7; 1048576],
        65536,
        varlit::CompressionLevel::Fast,
    )?;
    fs::write(output.join("zstd-chunks"), prefixed(15, chunks.encoded()))?;
    let mut inflated = vec![0; 48];
    inflated[..8].copy_from_slice(b"VCHK\x01\x00\x01\x00");
    inflated[8..16].copy_from_slice(&4194304u64.to_le_bytes());
    inflated[16..24].copy_from_slice(&4194304u64.to_le_bytes());
    inflated[24..28].copy_from_slice(&1u32.to_le_bytes());
    inflated[32..36].copy_from_slice(&4194304u32.to_le_bytes());
    inflated[36..40].copy_from_slice(&13u32.to_le_bytes());
    inflated.extend_from_slice(&[0x28, 0xb5, 0x2f, 0xfd, 0xa0, 0, 0, 0x40, 0, 9, 0, 0, 7]);
    fs::write(output.join("inflated-zstd-size"), prefixed(15, &inflated))?;
    fs::write(output.join("point"), prefixed(0, &point))?;
    fs::write(output.join("record"), prefixed(1, &record))?;
    fs::write(
        output.join("hostile-zero-map"),
        prefixed(8, &u64::MAX.to_le_bytes()),
    )?;
    Ok(())
}

fn generate_layout(corpus: &Path, scratch: &Path) -> varlit::Result<()> {
    let output = corpus.join("layout_arbitrary");
    fs::create_dir_all(&output)?;
    let path = scratch.join("layout.bin");
    let fields = [LayoutFieldValue::new("kind", LayoutValue::U32(7))];
    let mut writer = FuzzLayoutFormat::create_layout_writer(&path)?;
    writer.write_segment(SegmentWrite::new(
        "Data",
        &fields,
        &[],
        b"metadata",
        b"raw-payload",
    ))?;
    writer.flush()?;
    writer.sync()?;
    drop(writer);
    fs::copy(path, output.join("valid-layout.bin"))?;
    Ok(())
}

fn generate_matrix(corpus: &Path, scratch: &Path) -> varlit::Result<()> {
    let output = corpus.join("matrix_arbitrary");
    fs::create_dir_all(&output)?;
    let matrix = scratch.join("matrix.varlit");
    let mut writer = FuzzMatrixFormat::create_writer_with_dims(
        &matrix,
        FuzzMatrixFormatDims { row: 2, column: 2 },
    )?;
    let key = FuzzCellKey { row: 0, column: 0 };
    writer.write_fuzz_cell(key, &FuzzCell { value: 99 })?;
    writer.commit_fuzz_cell(key)?;
    writer.write_scratch_aux(0, b"seed")?;
    writer.flush()?;
    writer.sync()?;
    drop(writer);

    let matrix_bytes = fs::read(matrix)?;
    let mut envelope = Vec::with_capacity(4 + matrix_bytes.len());
    envelope.extend_from_slice(&(matrix_bytes.len() as u32).to_le_bytes());
    envelope.extend_from_slice(&matrix_bytes);
    fs::write(output.join("valid-matrix-envelope"), envelope)?;
    Ok(())
}

fn generate_streams(corpus: &Path) -> varlit::Result<()> {
    let damage = corpus.join("stream_damage");
    fs::create_dir_all(&damage)?;
    // Undamaged, populated and synced several times.
    fs::write(damage.join("undamaged-populated"), [0x80, 9])?;
    // One published-end slot torn; both slots gone with markers to verify.
    fs::write(damage.join("one-slot-torn"), [0x01, 9, 0, 3, 0x20])?;
    fs::write(
        damage.join("both-slots-gone"),
        [0x41, 9, 0, 0, 0xFF, 0, 24, 0xFF],
    )?;
    // The unsynced tail damaged before recovery cuts it.
    fs::write(damage.join("unsynced-tail"), [0x02, 5, 0, 1, 0x55])?;
    // Anywhere in the file.
    fs::write(
        damage.join("anywhere"),
        [0x00, 13, 0, 0x40, 0xA5, 1, 0, 0xFF],
    )?;

    let machine = corpus.join("stream_state_machine");
    fs::create_dir_all(&machine)?;
    fs::write(machine.join("empty"), [])?;
    write_operations(
        &machine.join("populated-unique-synced"),
        &[
            [0, 0, 1, 0],
            [1, 1, 10, 4],
            [1, 2, 20, 4],
            [4, 3, 30, 0],
            [5, 0, 0, 0],
        ],
    )?;
    write_operations(
        &machine.join("repeated-delete-multiple-batches-mixed"),
        &[
            [7, 0, 10, 7],
            [8, 0, 20, 7],
            [1, 3, 30, 8],
            [1, 3, 31, 8],
            [2, 3, 0, 0],
            [3, 3, 0, 0],
            [0, 0, 40, 0],
            [4, 4, 50, 0],
            [5, 0, 0, 0],
        ],
    )?;
    write_operations(
        &machine.join("populated-unsynced"),
        &[[1, 1, 1, 8], [0, 0, 2, 0], [3, 0, 0, 0]],
    )?;
    Ok(())
}

/// Seeds for the targets that build a valid file themselves and damage it:
/// one per damage mode, and the undamaged case.
fn generate_append_log(corpus: &Path) -> varlit::Result<()> {
    use varlit_fuzz::append_log_seeds::{FOUND, histories};
    let root = corpus.join("append_log_faults");
    fs::create_dir_all(&root)?;
    for (name, input) in histories() {
        fs::write(root.join(name), input)?;
    }
    for (name, input) in FOUND {
        fs::write(root.join(name), input)?;
    }
    Ok(())
}

fn generate_features(corpus: &Path) -> varlit::Result<()> {
    for (target, seeds) in [
        ("feature_damage", varlit_fuzz::feature_damage::seeds()),
        ("lock_marker", varlit_fuzz::lock_marker::seeds()),
        ("record_replacement", varlit_fuzz::replacement::seeds()),
        ("layout_write", varlit_fuzz::layout_write::seeds()),
        ("keyed_merge", varlit_fuzz::merge::seeds()),
    ] {
        let output = corpus.join(target);
        fs::create_dir_all(&output)?;
        for (name, input) in seeds {
            fs::write(output.join(name), input)?;
        }
    }
    Ok(())
}

fn generate_damage(corpus: &Path) -> varlit::Result<()> {
    // Every batch operation of the keyed model, a reader and a reopen among
    // them.
    let model = corpus.join("keyed_storage_model");
    fs::create_dir_all(&model)?;
    for seed in (0..=255u8).step_by(16) {
        let history = [
            15, seed, 23, seed, 31, seed, 6, 0, 4, 0, 6, 0, 31, seed, 5, 0,
        ];
        fs::write(model.join(format!("batches-{seed:03}")), history)?;
    }
    let keyed = corpus.join("keyed_storage_corrupt");
    fs::create_dir_all(&keyed)?;
    // Undamaged; an overwrite, bit flips and a cut, each in the middle.
    fs::write(keyed.join("undamaged"), [0u8])?;
    fs::write(
        keyed.join("overwrite"),
        [0u8, 0x00, 0x80, 0xff, 0x00, 0x13, 0x37],
    )?;
    fs::write(keyed.join("flips"), [1u8, 0x00, 0x40, 3, 0x00, 0xc0, 5])?;
    fs::write(keyed.join("cut"), [2u8, 0x00, 0xa0])?;
    // An overflow page's link to the next (at byte 24) pointed at the page
    // itself and at another page, and an overwrite with the page checksums
    // put right afterwards.
    fs::write(
        keyed.join("links"),
        [3u8, 0, 6, 0, 0, 1, 6, 2, 0, 2, 2, 2, 1, 3, 8, 3, 2],
    )?;
    fs::write(
        keyed.join("resealed-overwrite"),
        [0x80u8, 0x00, 0x80, 0xff, 0x00, 0x13, 0x37],
    )?;

    let matrix = corpus.join("matrix_damage");
    fs::create_dir_all(&matrix)?;
    fs::write(matrix.join("undamaged"), [0u8])?;
    fs::write(
        matrix.join("overwrite"),
        [0u8, 0x00, 0x80, 0xff, 0x00, 0x13, 0x37],
    )?;
    fs::write(matrix.join("flips"), [1u8, 0x00, 0x40, 3, 0x00, 0xc0, 5])?;
    fs::write(matrix.join("cut"), [2u8, 0x00, 0xa0])?;
    // An index page's link to the next leaf (at byte 8) pointed at the page
    // itself and at another page, and a first entry moved a little.
    fs::write(
        matrix.join("links"),
        [3u8, 0, 2, 0, 0, 1, 2, 2, 0, 0, 6, 0, 1, 1, 8, 1, 2],
    )?;
    fs::write(
        matrix.join("resealed-flips"),
        [0x81u8, 0x00, 0x40, 3, 0x00, 0xc0, 5],
    )?;

    let published = corpus.join("published_end_damage");
    fs::create_dir_all(&published)?;
    // Three commits; the slots overwritten, an unpublished and a published
    // tail, and a cut.
    fs::write(
        published.join("slots"),
        [2u8, 0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0],
    )?;
    fs::write(
        published.join("unpublished-tail"),
        [2u8 | 1 << 3, 0x56, 0x52, 0x45, 0x43],
    )?;
    fs::write(
        published.join("published-tail"),
        [2u8 | 2 << 3, 0x56, 0x52, 0x45, 0x43],
    )?;
    fs::write(published.join("cut"), [2u8 | 3 << 3, 0x90])?;

    // A file with a shared log region: one input per kind of damage, and
    // the committed fixture as a whole file with mutations of it.
    let region = corpus.join("log_region_damage");
    fs::create_dir_all(&region)?;
    for (name, input) in varlit_fuzz::log_region::seeds()? {
        fs::write(region.join(name), input)?;
    }
    Ok(())
}

fn write_operations(path: &Path, operations: &[[u8; 4]]) -> varlit::Result<()> {
    let bytes: Vec<_> = operations.iter().flatten().copied().collect();
    fs::write(path, bytes)?;
    Ok(())
}

fn prefixed(selector: u8, payload: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(1 + payload.len());
    bytes.push(selector);
    bytes.extend_from_slice(payload);
    bytes
}

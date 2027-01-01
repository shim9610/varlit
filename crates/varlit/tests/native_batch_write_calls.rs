//! How many writes a native batch push asks the kernel for: about one per
//! buffer of records, not one per record. One test per binary: the count
//! comes from this process's `/proc/self/io`, which every thread shares.
#![cfg(target_os = "linux")]

use varlit::{VarlitFile, varlit_format};

varlit_format! {
    pub format Log {
        magic: b"NBATCHWC"; version: 1; endian: little; integrity: crc32;
        index: block_offset_chain;
        blocks {
            variable Line(id = 1) { at: u64, body: Vec<u8>, }
        }
    }
}

fn write_calls() -> u64 {
    let io = std::fs::read_to_string("/proc/self/io").expect("/proc/self/io");
    io.lines()
        .find_map(|line| line.strip_prefix("syscw: "))
        .and_then(|v| v.trim().parse().ok())
        .expect("syscw")
}

#[test]
fn a_batch_issues_a_write_per_buffer_not_per_record() -> varlit::Result<()> {
    let directory = tempfile::tempdir()?;
    let lines: Vec<Line> = (0..50_000)
        .map(|at| Line {
            at,
            body: vec![at as u8; 20],
        })
        .collect();

    // One by one: a write per record.
    let mut file: VarlitFile = Log::spec().create(directory.path().join("single"))?;
    file.push(&lines[0])?;
    let before = write_calls();
    for line in &lines {
        file.push(line)?;
    }
    let single = write_calls() - before;
    let bytes = std::fs::metadata(directory.path().join("single"))?.len();
    drop(file);
    assert!(single >= lines.len() as u64, "{single} writes");

    for buffer_len in [64 * 1024usize, 1 << 20, 4 << 20] {
        let path = directory.path().join(format!("batch-{buffer_len}"));
        let mut file: VarlitFile = Log::spec().create(&path)?;
        file.push(&lines[0])?;
        let mut buffer = vec![0u8; buffer_len];
        let before = write_calls();
        let info = file.push_batch::<Line, _>(&lines, &mut buffer)?;
        let batch = write_calls() - before;
        // Every full buffer is one write; an anchor inside a buffer splits
        // it into the bytes before, the anchor and the bytes after.
        let buffers = bytes.div_ceil(buffer_len as u64);
        let anchors = bytes / (4 << 20) + 1;
        assert_eq!(info.records, lines.len() as u64);
        // Whole records only, so the last bytes of a buffer may stay unused.
        assert!(
            (buffers..=buffers + 1).contains(&info.write_calls),
            "buffer of {buffer_len}: {} chunks for {buffers} buffers",
            info.write_calls
        );
        assert!(
            batch >= buffers && batch <= buffers + 1 + 2 * anchors,
            "buffer of {buffer_len}: {batch} writes for {buffers} buffers"
        );
        drop(file);
        assert!(std::fs::read(&path)? == std::fs::read(directory.path().join("single"))?);
    }
    Ok(())
}

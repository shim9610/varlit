use varlit::{Error, IntegrityPolicy, MatrixDimensions, MatrixKey, ReadLimits, varlit_format};

varlit_format! {
    pub format Bulk {
        magic: b"MATRUN01"; version: 1; endian: little;
        dims { row: u32, col: u32, }
        commit: cell_bitmap { keyspace = [row, col]; categories = [data]; };
        blocks { matrix Cell(id = 1, dims = [row, col], category = data) { value: u64, } }
    }
}
varlit_format! {
    pub format Columns {
        magic: b"MATCOL01"; version: 1; endian: little;
        dims { col: u32, row: u32, }
        commit: cell_bitmap { keyspace = [col, row]; categories = [data]; };
        blocks { matrix Column(id = 1, dims = [col, row], category = data) { value: u64, } }
    }
}
fn policies() -> Vec<IntegrityPolicy> {
    vec![IntegrityPolicy::None, IntegrityPolicy::Crc32]
}
fn key(i: u64, width: u64) -> MatrixKey {
    MatrixKey::new(i / width, i % width)
}
fn spec(crc: IntegrityPolicy, growing: bool) -> varlit::FormatSpec {
    let spec = Bulk::spec()
        .with_integrity_policy(crc)
        .with_resource_limits(ReadLimits::STANDARD);
    if growing {
        spec.with_growing_matrix_dimension("row", 7)
    } else {
        spec
    }
}

#[test]
fn runs_cross_rows_chunks_and_bitmap_pages_with_no_cache() -> varlit::Result<()> {
    for crc in policies() {
        for growing in [false, true] {
            let dir = tempfile::tempdir()?;
            let path = dir.path().join("run");
            let spec = spec(crc, growing);
            let width = 13;
            let count = width * 2600;
            let mut w = spec.create_writer_with_dims(
                &path,
                MatrixDimensions::from_pairs([
                    ("row", if growing { 7 } else { 2600 }),
                    ("col", width),
                ]),
            )?;
            for i in 0..count {
                w.write_matrix_cell(key(i, width), &Cell { value: i })?;
                w.commit_matrix_cell::<Cell>(key(i, width))?;
            }
            // Writer reads include its current open chunk, without publishing it.
            let mut end = vec![Cell { value: 0 }; 20];
            w.read_matrix_run_into(key(count - 20, width), &mut end)?;
            assert_eq!(
                end.iter().map(|x| x.value).collect::<Vec<_>>(),
                (count - 20..count).collect::<Vec<_>>()
            );
            w.sync()?;
            let r = spec.open_reader(&path)?;
            let mut out = vec![Cell { value: 0 }; count as usize - 11];
            r.read_matrix_run_into(key(9, width), &mut out)?;
            for (i, v) in out.iter().enumerate() {
                assert_eq!(v.value, i as u64 + 9);
            }
            let mut bytes = vec![0; out.len() * 8];
            r.read_matrix_run_bytes_into::<Cell>(key(9, width), &mut bytes)?;
            for (i, b) in bytes.as_chunks::<8>().0.iter().enumerate() {
                assert_eq!(u64::from_le_bytes(*b), i as u64 + 9);
            }
            let mut row = vec![Cell { value: 0 }; width as usize];
            r.read_matrix_row_into(8, &mut row)?;
            assert_eq!(row[12].value, 8 * width + 12);
            assert!(r.read_matrix_row_into(8, &mut row[..12]).is_err());
            assert!(
                r.read_matrix_run_bytes_into::<Cell>(key(0, width), &mut [0; 7])
                    .is_err()
            );
            assert!(
                r.read_matrix_run_into(MatrixKey::new(u64::MAX, 0), &mut row)
                    .is_err()
            );
            assert!(
                r.read_matrix_run_into(MatrixKey::new(0, width), &mut row)
                    .is_err()
            );
            if !growing {
                assert!(
                    r.read_matrix_run_into(key(count - 1, width), &mut row)
                        .is_err()
                );
            }
        }
    }
    Ok(())
}

#[test]
fn bulk_reads_keep_old_generation_and_reject_a_missing_middle_cell() -> varlit::Result<()> {
    for growing in [false, true] {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("snapshot");
        let spec = spec(IntegrityPolicy::None, growing);
        let mut w = spec.create_writer_with_dims(
            &path,
            MatrixDimensions::from_pairs([("row", if growing { 7 } else { 20 }), ("col", 3)]),
        )?;
        for i in 0..60 {
            w.write_matrix_cell(key(i, 3), &Cell { value: i })?;
            w.commit_matrix_cell::<Cell>(key(i, 3))?;
        }
        w.sync()?;
        let held = spec.open_reader(&path)?;
        let mut follow = spec.open_reader(&path)?;
        for i in 0..60 {
            w.write_matrix_cell(key(i, 3), &Cell { value: 1000 + i })?;
            w.commit_matrix_cell::<Cell>(key(i, 3))?;
        }
        let dirty = spec.open_reader(&path)?;
        let mut out = vec![Cell { value: 0 }; 60];
        dirty.read_matrix_run_into(key(0, 3), &mut out)?;
        assert_eq!(out[59].value, 59);
        w.sync()?;
        follow.follow()?;
        follow.read_matrix_run_into(key(0, 3), &mut out)?;
        assert_eq!(out[59].value, 1059);
        held.read_matrix_run_into(key(0, 3), &mut out)?;
        assert_eq!(out[59].value, 59);
        w.clear_matrix_cell::<Cell>(key(30, 3))?;
        w.sync()?;
        follow.follow()?;
        assert!(matches!(
            follow.read_matrix_run_into(key(0, 3), &mut out),
            Err(Error::MatrixNotCommitted)
        ));
        held.read_matrix_run_into(key(0, 3), &mut out)?;
        assert_eq!(out[30].value, 30);
        if !growing {
            follow.follow()?;
            assert!(matches!(
                follow.read_matrix_run_into(key(0, 3), &mut out),
                Err(Error::MatrixNotCommitted)
            ));
        }
    }
    Ok(())
}

#[test]
fn declaration_order_selects_contiguous_columns_and_generated_run_methods() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("columns");
    let mut w = Columns::create_writer_with_dims(&path, ColumnsDims { col: 3, row: 5 })?;
    for col in 0..3 {
        for row in 0..5 {
            let k = ColumnKey { col, row };
            w.write_column(
                k,
                &Column {
                    value: 100 * col + row,
                },
            )?;
            w.commit_column(k)?;
        }
    }
    w.sync()?;
    let r = Columns::open_reader(&path)?;
    let mut out = vec![Column { value: 0 }; 5];
    r.column_row_into(1, &mut out)?;
    assert_eq!(
        out.iter().map(|x| x.value).collect::<Vec<_>>(),
        [100, 101, 102, 103, 104]
    );
    r.column_run_into(ColumnKey { col: 1, row: 3 }, &mut out)?;
    assert_eq!(
        out.iter().map(|x| x.value).collect::<Vec<_>>(),
        [103, 104, 200, 201, 202]
    );
    let mut bytes = [0; 40];
    r.column_run_bytes_into(ColumnKey { col: 0, row: 0 }, &mut bytes)?;
    assert_eq!(u64::from_le_bytes(bytes[32..40].try_into().unwrap()), 4);
    fn via_trait(r: &impl ColumnsRead, out: &mut [Column]) -> varlit::Result<()> {
        r.column_run_into(ColumnKey { col: 0, row: 0 }, out)
    }
    via_trait(&r, &mut out)?;
    let mut across = vec![Column { value: 0 }; 3];
    r.column_column_into(ColumnKey { col: 0, row: 2 }, &mut across)?;
    assert_eq!(
        across.iter().map(|v| v.value).collect::<Vec<_>>(),
        [2, 102, 202]
    );
    fn opposite_via_trait(
        r: &impl ColumnsRead,
        out: &mut [Column],
        raw: &mut [u8],
    ) -> varlit::Result<()> {
        r.column_column_into(ColumnKey { col: 0, row: 2 }, out)?;
        r.column_column_bytes_into(ColumnKey { col: 0, row: 2 }, raw)
    }
    let mut raw = [0; 24];
    opposite_via_trait(&r, &mut across, &mut raw)?;
    assert_eq!(u64::from_le_bytes(raw[16..].try_into().unwrap()), 202);
    Ok(())
}

#[test]
fn corrupted_chunk_cell_is_not_returned_by_bulk_read() -> varlit::Result<()> {
    use std::io::{Seek, SeekFrom, Write};
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("corrupt");
    let spec = spec(IntegrityPolicy::Crc32, true);
    let marker = 0x7142_8394_a5b6_c7d8u64;
    let mut w = spec.create_writer_with_dims(
        &path,
        MatrixDimensions::from_pairs([("row", 7), ("col", 3)]),
    )?;
    for i in 21..24 {
        w.write_matrix_cell(key(i, 3), &Cell { value: marker + i })?;
        w.commit_matrix_cell::<Cell>(key(i, 3))?;
    }
    w.sync()?;
    drop(w);
    let bytes = std::fs::read(&path)?;
    let needle = (marker + 22).to_le_bytes();
    let at = bytes.windows(8).position(|x| x == needle).unwrap();
    let mut f = std::fs::OpenOptions::new().write(true).open(&path)?;
    f.seek(SeekFrom::Start(at as u64))?;
    f.write_all(&[0])?;
    drop(f);
    let r = spec.open_reader(&path)?;
    let mut one = [Cell { value: 0 }];
    assert!(matches!(
        r.read_matrix_column_into(MatrixKey::new(7, 1), &mut one),
        Err(Error::MatrixChecksumMismatch { .. })
    ));
    r.read_matrix_column_into(MatrixKey::new(7, 0), &mut one)?;
    let mut out = vec![Cell { value: 0 }; 3];
    assert!(matches!(
        r.read_matrix_run_into(key(21, 3), &mut out),
        Err(Error::MatrixChecksumMismatch { .. })
    ));
    Ok(())
}

#[test]
fn typed_run_budget_is_checked_before_output_changes() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("budget");
    let base = spec(IntegrityPolicy::None, false);
    let mut w = base.create_writer_with_dims(
        &path,
        MatrixDimensions::from_pairs([("row", 1), ("col", 128)]),
    )?;
    for i in 0..128 {
        w.write_matrix_cell(key(i, 128), &Cell { value: i })?;
        w.commit_matrix_cell::<Cell>(key(i, 128))?;
    }
    w.sync()?;
    let limited = base.with_resource_limits(ReadLimits::STANDARD.with_max_materialized_bytes(1024));
    let r = limited.open_reader(&path)?;
    let mut out = vec![Cell { value: u64::MAX }; 128];
    assert!(r.read_matrix_run_into(key(0, 128), &mut out).is_err());
    assert!(out.iter().all(|x| x.value == u64::MAX));
    // Bytes need only the supplied output; typed runs additionally need decode scratch.
    let mut raw = vec![0; 1024];
    r.read_matrix_run_bytes_into::<Cell>(key(0, 128), &mut raw)?;
    let r = base
        .with_resource_limits(ReadLimits::STANDARD.with_max_materialized_bytes(2048))
        .open_reader(&path)?;
    r.read_matrix_run_into(key(0, 128), &mut out)?;
    assert_eq!(out[127].value, 127);
    Ok(())
}

#[test]
fn sparse_columns_cross_batches_and_chunks_without_requiring_gap_cells() -> varlit::Result<()> {
    for crc in policies() {
        for growing in [false, true] {
            for width in [5, 37] {
                let dir = tempfile::tempdir()?;
                let path = dir.path().join("sparse-columns");
                let spec = spec(crc, growing);
                let mut w = spec.create_writer_with_dims(
                    &path,
                    MatrixDimensions::from_pairs([
                        ("row", if growing { 7 } else { 1060 }),
                        ("col", width),
                    ]),
                )?;
                for row in 0..1060 {
                    let key = MatrixKey::new(row, 2);
                    w.write_matrix_cell(
                        key,
                        &Cell {
                            value: row * width + 2,
                        },
                    )?;
                    w.commit_matrix_cell::<Cell>(key)?;
                }
                let mut tail = vec![Cell { value: 0 }; 17];
                w.read_matrix_column_into(MatrixKey::new(1043, 2), &mut tail)?;
                assert_eq!(tail[16].value, 1059 * width + 2);
                w.sync()?;
                let r = spec.open_reader(&path)?;
                let mut out = vec![Cell { value: 0 }; 1051];
                r.read_matrix_column_into(MatrixKey::new(3, 2), &mut out)?;
                for (i, v) in out.iter().enumerate() {
                    assert_eq!(v.value, (i as u64 + 3) * width + 2);
                }
                let mut raw = vec![0; out.len() * 8];
                r.read_matrix_column_bytes_into::<Cell>(MatrixKey::new(3, 2), &mut raw)?;
                for (v, b) in out.iter().zip(raw.as_chunks::<8>().0.iter()) {
                    assert_eq!(v.value, u64::from_le_bytes(*b));
                }
                assert!(matches!(
                    r.read_matrix_column_into(MatrixKey::new(3, 1), &mut out[..2]),
                    Err(Error::MatrixNotCommitted)
                ));
                let mut sentinel = vec![Cell { value: u64::MAX }; 2];
                assert!(
                    r.read_matrix_column_into(MatrixKey::new(u64::MAX, 2), &mut sentinel)
                        .is_err()
                );
                assert!(
                    r.read_matrix_column_into(MatrixKey::new(0, width), &mut sentinel)
                        .is_err()
                );
                if !growing {
                    assert!(
                        r.read_matrix_column_into(MatrixKey::new(1059, 2), &mut sentinel)
                            .is_err()
                    );
                }
                assert!(sentinel.iter().all(|x| x.value == u64::MAX));
                assert!(
                    r.read_matrix_column_bytes_into::<Cell>(MatrixKey::new(0, 2), &mut [0; 7])
                        .is_err()
                );
                r.read_matrix_column_into::<Cell>(MatrixKey::new(u64::MAX, u64::MAX), &mut [])?;
            }
        }
    }
    Ok(())
}

#[test]
fn column_snapshots_follow_deletes_and_budget_refusals() -> varlit::Result<()> {
    for growing in [false, true] {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("column-follow");
        let base = spec(IntegrityPolicy::None, growing);
        let mut w = base.create_writer_with_dims(
            &path,
            MatrixDimensions::from_pairs([("row", if growing { 7 } else { 128 }), ("col", 3)]),
        )?;
        for row in 0..128 {
            let k = MatrixKey::new(row, 1);
            w.write_matrix_cell(k, &Cell { value: row })?;
            w.commit_matrix_cell::<Cell>(k)?;
        }
        w.sync()?;
        let held = base.open_reader(&path)?;
        let mut follow = base.open_reader(&path)?;
        for row in 0..128 {
            let k = MatrixKey::new(row, 1);
            w.write_matrix_cell(k, &Cell { value: row + 1000 })?;
            w.commit_matrix_cell::<Cell>(k)?;
        }
        let dirty = base.open_reader(&path)?;
        let mut out = vec![Cell { value: 0 }; 128];
        dirty.read_matrix_column_into(MatrixKey::new(0, 1), &mut out)?;
        assert_eq!(out[127].value, 127);
        w.sync()?;
        follow.follow()?;
        follow.read_matrix_column_into(MatrixKey::new(0, 1), &mut out)?;
        assert_eq!(out[127].value, 1127);
        held.read_matrix_column_into(MatrixKey::new(0, 1), &mut out)?;
        assert_eq!(out[127].value, 127);
        let limited = base
            .with_resource_limits(ReadLimits::STANDARD.with_max_materialized_bytes(1024))
            .open_reader(&path)?;
        out.fill(Cell { value: u64::MAX });
        assert!(matches!(
            limited.read_matrix_column_into(MatrixKey::new(0, 1), &mut out),
            Err(Error::LimitExceeded { .. })
        ));
        assert!(out.iter().all(|v| v.value == u64::MAX));
        let mut raw = vec![0; 1024];
        limited.read_matrix_column_bytes_into::<Cell>(MatrixKey::new(0, 1), &mut raw)?;
        assert_eq!(u64::from_le_bytes(raw[1016..].try_into().unwrap()), 1127);
        w.clear_matrix_cell::<Cell>(MatrixKey::new(64, 1))?;
        w.sync()?;
        follow.follow()?;
        assert!(matches!(
            follow.read_matrix_column_into(MatrixKey::new(0, 1), &mut out),
            Err(Error::MatrixNotCommitted)
        ));
        held.read_matrix_column_into(MatrixKey::new(0, 1), &mut out)?;
        if !growing {
            follow.follow()?;
            assert!(matches!(
                follow.read_matrix_column_into(MatrixKey::new(0, 1), &mut out),
                Err(Error::MatrixNotCommitted)
            ));
            held.read_matrix_column_into(MatrixKey::new(0, 1), &mut out)?;
        }
    }
    Ok(())
}

/// A run written in one call reads back like cells written and committed one
/// by one: from a start inside a row, across rows, tile rows and tiles
/// (8-byte cells: 64 x 128 default tiles over a 200-wide keyspace), over
/// cells already written, on a fixed and a growing keyspace, before and
/// after publication.
#[test]
fn a_written_run_matches_cells_written_one_by_one() -> varlit::Result<()> {
    for growing in [false, true] {
        let dir = tempfile::tempdir()?;
        let width = 200u64;
        let rows = 300u64;
        let dims =
            MatrixDimensions::from_pairs([("row", if growing { 7 } else { rows }), ("col", width)]);
        let spec = spec(IntegrityPolicy::None, growing);
        let mut by_run = spec.create_writer_with_dims(dir.path().join("run"), dims.clone())?;
        let mut by_cell = spec.create_writer_with_dims(dir.path().join("cell"), dims)?;
        // Some cells first, which the run then overwrites.
        for i in [5u64, 250, 9_999] {
            for w in [&mut by_run, &mut by_cell] {
                w.write_matrix_cell(key(i, width), &Cell { value: 1 })?;
                w.commit_matrix_cell::<Cell>(key(i, width))?;
            }
        }
        let (first, count) = (37u64, 40_000u64);
        let mut payloads = Vec::new();
        for i in first..first + count {
            payloads.extend_from_slice(&(i * 3).to_le_bytes());
            by_cell.write_matrix_cell(key(i, width), &Cell { value: i * 3 })?;
            by_cell.commit_matrix_cell::<Cell>(key(i, width))?;
        }
        by_run.write_matrix_run_bytes::<Cell>(key(first, width), &payloads)?;
        let check = |w: &varlit::VarlitWriter| -> varlit::Result<()> {
            let mut run = vec![0u8; count as usize * 8];
            w.read_matrix_run_bytes_into::<Cell>(key(first, width), &mut run)?;
            assert_eq!(run, payloads);
            let mut one = Cell { value: 0 };
            w.read_matrix_cell(key(5, width), &mut one)?;
            assert_eq!(one.value, 1);
            Ok(())
        };
        check(&by_run)?;
        by_run.sync()?;
        by_cell.sync()?;
        check(&by_run)?;
        drop(by_run);
        drop(by_cell);
        let run = spec.open_reader(dir.path().join("run"))?;
        let cell = spec.open_reader(dir.path().join("cell"))?;
        let total = first + count + 100;
        // Uncommitted cells read as errors: compare cell by cell.
        for i in 0..total {
            let (mut x, mut y) = (Cell { value: 0 }, Cell { value: 0 });
            let rx = run
                .read_matrix_cell(key(i, width), &mut x)
                .map(|()| x.value);
            let ry = cell
                .read_matrix_cell(key(i, width), &mut y)
                .map(|()| y.value);
            assert_eq!(rx.ok(), ry.ok(), "cell {i}");
        }
    }
    Ok(())
}

/// Typed batches store what cells put one by one store: a run from a start
/// inside a row across rows and tiles, and scattered keys in which some
/// follow one another, some stand alone and one repeats, on a fixed and a
/// growing keyspace.
#[test]
fn typed_batches_match_cells_put_one_by_one() -> varlit::Result<()> {
    for growing in [false, true] {
        let dir = tempfile::tempdir()?;
        let width = 200u64;
        let dims =
            MatrixDimensions::from_pairs([("row", if growing { 7 } else { 300 }), ("col", width)]);
        let spec = spec(IntegrityPolicy::None, growing);
        let mut batched = spec.create_writer_with_dims(dir.path().join("batch"), dims.clone())?;
        let mut single = spec.create_writer_with_dims(dir.path().join("cell"), dims)?;

        let (first, count) = (37u64, 30_000u64);
        let run: Vec<Cell> = (first..first + count)
            .map(|i| Cell { value: i * 3 })
            .collect();
        batched.put_matrix_run(key(first, width), &run)?;
        batched.put_matrix_run::<Cell>(key(first, width), &[])?;
        for (i, cell) in (first..).zip(&run) {
            single.put_matrix_cell(key(i, width), cell)?;
        }

        // Scattered: a stretch of consecutive keys, lone keys, a key given
        // twice (the later value stays) and keys over the run above.
        let mut at: Vec<u64> = (40_000..40_300).collect();
        at.extend([50_001, 7, 50_003, 45, 45, 59_999]);
        at.extend(41_000..41_020);
        let keys: Vec<MatrixKey> = at.iter().map(|i| key(*i, width)).collect();
        let values: Vec<Cell> = (0..at.len() as u64)
            .map(|n| Cell {
                value: 1_000_000 + n,
            })
            .collect();
        batched.put_matrix_cells(&keys, &values)?;
        for (k, v) in keys.iter().zip(&values) {
            single.put_matrix_cell(*k, v)?;
        }
        batched.sync()?;
        single.sync()?;
        drop(batched);
        drop(single);
        let a = spec.open_reader(dir.path().join("batch"))?;
        let b = spec.open_reader(dir.path().join("cell"))?;
        for i in 0..60_100u64 {
            let (mut x, mut y) = (Cell { value: 0 }, Cell { value: 0 });
            let rx = a.read_matrix_cell(key(i, width), &mut x).map(|()| x.value);
            let ry = b.read_matrix_cell(key(i, width), &mut y).map(|()| y.value);
            assert_eq!(rx.ok(), ry.ok(), "cell {i}");
        }
    }
    Ok(())
}

/// A typed batch with a key outside the keyspace, or with keys and values of
/// different counts, changes nothing and leaves the writer usable.
#[test]
fn a_typed_batch_is_checked_before_anything_is_staged() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut w = spec(IntegrityPolicy::None, false).create_writer_with_dims(
        dir.path().join("batch"),
        MatrixDimensions::from_pairs([("row", 4), ("col", 10)]),
    )?;
    let cells: Vec<Cell> = (0..6).map(|_| Cell { value: 9 }).collect();
    assert!(w.put_matrix_run(key(35, 10), &cells).is_err());
    assert!(
        w.put_matrix_run(MatrixKey::new(u64::MAX, 9), &cells)
            .is_err()
    );
    let keys = [key(1, 10), key(2, 10), key(40, 10)];
    assert!(w.put_matrix_cells(&keys, &cells[..3]).is_err());
    assert!(matches!(
        w.put_matrix_cells(&keys[..2], &cells[..3]),
        Err(Error::MatrixSizeMismatch { .. })
    ));
    let mut one = Cell { value: 0 };
    for i in [1u64, 2, 35, 39] {
        assert!(
            w.read_matrix_cell(key(i, 10), &mut one).is_err(),
            "cell {i}"
        );
    }
    w.put_matrix_cells(&keys[..2], &cells[..2])?;
    w.read_matrix_cell(key(2, 10), &mut one)?;
    assert_eq!(one.value, 9);
    Ok(())
}

/// A run that does not hold whole cells, or that runs past the keyspace, is
/// refused before anything is written.
#[test]
fn a_run_must_hold_whole_cells_inside_the_keyspace() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut w = spec(IntegrityPolicy::None, false).create_writer_with_dims(
        dir.path().join("run"),
        MatrixDimensions::from_pairs([("row", 4), ("col", 10)]),
    )?;
    assert!(matches!(
        w.write_matrix_run_bytes::<Cell>(key(0, 10), &[0u8; 12]),
        Err(Error::MatrixSizeMismatch { .. })
    ));
    assert!(
        w.write_matrix_run_bytes::<Cell>(key(35, 10), &[0u8; 8 * 6])
            .is_err()
    );
    let mut one = Cell { value: 0 };
    assert!(w.read_matrix_cell(key(35, 10), &mut one).is_err());
    Ok(())
}

/// A run starting at the top of the key range is refused: its end is
/// computed from the caller's key and length and must not wrap.
#[test]
fn a_run_whose_end_overflows_is_refused_not_wrapped() -> varlit::Result<()> {
    for growing in [false, true] {
        let dir = tempfile::tempdir()?;
        let mut w = spec(IntegrityPolicy::None, growing).create_writer_with_dims(
            dir.path().join("run"),
            MatrixDimensions::from_pairs([("row", if growing { 7 } else { 4 }), ("col", 10)]),
        )?;
        for start in [
            MatrixKey::new(u64::MAX / 10, 5),
            MatrixKey::new(u64::MAX / 10, 9),
            MatrixKey::new(0, u64::MAX),
            MatrixKey::new(u64::MAX, u64::MAX),
        ] {
            // A key outside the block is that error. A row of a growing
            // dimension is inside it, however far: its position overflows.
            let far_row = growing && start.col() < 10;
            for (what, result) in [
                (
                    "write",
                    w.write_matrix_run_bytes::<Cell>(start, &[0u8; 8 * 16]),
                ),
                (
                    "read",
                    w.read_matrix_run_bytes_into::<Cell>(start, &mut [0u8; 8 * 16]),
                ),
            ] {
                match result {
                    Err(Error::InvalidMatrixLayout) if far_row => {}
                    Err(Error::MatrixKeyOutOfBounds { scan, ch }) if !far_row => {
                        assert_eq!((scan, ch), (start.row(), start.col()));
                    }
                    other => panic!("{what} at {start:?}, growing {growing}: {other:?}"),
                }
            }
        }
    }
    Ok(())
}

/// A matrix of 300 x 200 cells of [`Cell`]: several tiles each way.
fn ordered_writer(path: &std::path::Path, growing: bool) -> varlit::Result<varlit::VarlitWriter> {
    sized_writer(path, growing, 300)
}

/// A matrix of `rows` x 200 cells of [`Cell`], in tiles of 64 x 64.
fn sized_writer(
    path: &std::path::Path,
    growing: bool,
    rows: u64,
) -> varlit::Result<varlit::VarlitWriter> {
    spec(IntegrityPolicy::None, growing).create_writer_with_dims(
        path,
        MatrixDimensions::from_pairs([("row", if growing { 7 } else { rows }), ("col", 200)]),
    )
}

/// The rows of the matrix the batch property runs on: three tiles down and
/// four across, so a batch still spans several tiles each way.
const BATCH_ROWS: u64 = 130;
const BATCH_CELLS: u64 = BATCH_ROWS * 200;

/// The first `cells` cells of the two files read the same, committed or not.
fn same_cells(
    a: &std::path::Path,
    b: &std::path::Path,
    growing: bool,
    cells: u64,
) -> varlit::Result<()> {
    let spec = spec(IntegrityPolicy::None, growing);
    let a = spec.open_reader(a)?;
    let b = spec.open_reader(b)?;
    for i in 0..cells {
        let (mut x, mut y) = (Cell { value: 0 }, Cell { value: 0 });
        let rx = a.read_matrix_cell(key(i, 200), &mut x).map(|()| x.value);
        let ry = b.read_matrix_cell(key(i, 200), &mut y).map(|()| y.value);
        assert_eq!(rx.ok(), ry.ok(), "cell {i}");
    }
    Ok(())
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(12))]

    /// Batches put in tile order, 4096 keys at a time, store what the same
    /// cells put one by one store: keys in any order over several tiles,
    /// clustered and repeated (a repeat inside a chunk and across a chunk's
    /// boundary keeps its later value), on tiles new in the batch and on
    /// tiles already published.
    #[test]
    fn ordered_cell_batches_store_what_single_puts_store(
        growing in proptest::bool::ANY,
        batches in proptest::collection::vec(
            proptest::collection::vec(
                proptest::prop_oneof![0u64..BATCH_CELLS, 20_000u64..20_400, 7u64..9],
                0..9_000,
            ),
            1..4,
        ),
    ) {
        let dir = tempfile::tempdir().unwrap();
        let (one, many) = (dir.path().join("one"), dir.path().join("many"));
        let mut by_one = sized_writer(&one, growing, BATCH_ROWS).unwrap();
        let mut by_batch = sized_writer(&many, growing, BATCH_ROWS).unwrap();
        for (n, at) in batches.iter().enumerate() {
            let keys: Vec<MatrixKey> = at.iter().map(|i| key(*i, 200)).collect();
            let values: Vec<Cell> = (0..at.len() as u64)
                .map(|v| Cell { value: ((n as u64) << 32) | v })
                .collect();
            for (k, v) in keys.iter().zip(&values) {
                by_one.put_matrix_cell(*k, v).unwrap();
            }
            by_batch.put_matrix_cells(&keys, &values).unwrap();
            by_one.sync().unwrap();
            by_batch.sync().unwrap();
        }
        drop(by_one);
        drop(by_batch);
        same_cells(&many, &one, growing, BATCH_CELLS).unwrap();
    }
}

/// A cell repeated on both sides of a chunk's boundary (keys 4095 and 4096
/// of the batch) and inside one chunk keeps the value given last.
#[test]
fn a_cell_repeated_across_chunks_keeps_its_last_value() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut w = ordered_writer(&dir.path().join("cells"), false)?;
    let mut at: Vec<u64> = (0..9000).map(|i| (i * 7919) % 50_000).collect();
    at[4095] = 123;
    at[4096] = 123;
    at[10] = 456;
    at[4000] = 456;
    at[8999] = 123;
    let keys: Vec<MatrixKey> = at.iter().map(|i| key(*i, 200)).collect();
    let values: Vec<Cell> = (0..at.len() as u64).map(|value| Cell { value }).collect();
    w.put_matrix_cells(&keys, &values)?;
    let mut one = Cell { value: 0 };
    w.read_matrix_cell(key(123, 200), &mut one)?;
    assert_eq!(one.value, 8999);
    w.read_matrix_cell(key(456, 200), &mut one)?;
    assert_eq!(one.value, 4000);
    Ok(())
}

/// A batch whose only bad key is in its last chunk changes nothing.
#[test]
fn a_bad_key_in_the_last_chunk_stages_nothing() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut w = ordered_writer(&dir.path().join("cells"), false)?;
    let mut keys: Vec<MatrixKey> = (0..9000).map(|i| key(i, 200)).collect();
    keys[8999] = MatrixKey::new(300, 0);
    let values: Vec<Cell> = (0..9000).map(|value| Cell { value }).collect();
    assert!(matches!(
        w.put_matrix_cells(&keys, &values),
        Err(Error::MatrixKeyOutOfBounds { scan: 300, ch: 0 })
    ));
    let mut one = Cell { value: 0 };
    for i in [0u64, 4095, 4096, 8998] {
        assert!(
            matches!(
                w.read_matrix_cell(key(i, 200), &mut one),
                Err(Error::MatrixNotCommitted)
            ),
            "cell {i}"
        );
    }
    Ok(())
}

/// An I/O failure part way through a batch, at any of its writes, leaves a
/// file that opens and in which every cell holds its old value or its new
/// one.
#[cfg(feature = "__test-fault-injection")]
#[test]
fn a_cell_batch_that_fails_part_way_leaves_old_or_new_values() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let template = dir.path().join("template");
    let cells = 60_000u64;
    {
        let mut w = ordered_writer(&template, false)?;
        let values: Vec<Cell> = (0..cells).map(|value| Cell { value }).collect();
        w.put_matrix_run(key(0, 200), &values)?;
        w.sync()?;
    }
    let bytes = std::fs::read(&template)?;
    let at: Vec<u64> = (0..6000).map(|i| (i * 7919) % cells).collect();
    let keys: Vec<MatrixKey> = at.iter().map(|i| key(*i, 200)).collect();
    let values: Vec<Cell> = at
        .iter()
        .map(|i| Cell {
            value: i + 1_000_000,
        })
        .collect();
    let (mut failures, mut after) = (0, 0);
    let mut read = vec![Cell { value: 0 }; cells as usize];
    loop {
        let path = dir.path().join(format!("fail-{after}"));
        std::fs::write(&path, &bytes)?;
        let stored = {
            let mut w = spec(IntegrityPolicy::None, false).open_writer(&path)?;
            varlit::VarlitFile::inject_in_place_write_failure(Some(after));
            let result = w.put_matrix_cells(&keys, &values).and_then(|()| w.sync());
            varlit::VarlitFile::inject_in_place_write_failure(None);
            result.is_ok()
        };
        let r = spec(IntegrityPolicy::None, false).open_reader(&path)?;
        // Every cell was committed by the template, so one run reads them all.
        r.read_matrix_run_into(key(0, 200), &mut read)?;
        for (i, one) in (0..cells).zip(&read) {
            assert!(
                one.value == i || one.value == i + 1_000_000,
                "after {after} writes, cell {i}: {}",
                one.value
            );
        }
        drop(r);
        std::fs::remove_file(&path)?;
        if stored {
            break;
        }
        failures += 1;
        after += 1 + after / 8;
        assert!(after < 1_000_000, "the batch never completed");
    }
    assert!(failures > 10, "{failures} failed");
    Ok(())
}

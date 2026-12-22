// A reader's scan that a writer's recovery cuts short.

/// A reader frames up to the length it measured. A writer's recovery cutting
/// the uncommitted tail below that length while the scan runs made the read
/// that crossed the new end fail with `Io(UnexpectedEof)`, from `follow()` and
/// from opens. The scan now ends where the file ends, as one started after the
/// cut would; a writer's scan, which no recovery runs under, still fails.
#[test]
fn a_reader_scan_ends_where_a_cut_file_now_ends() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("cut.varlit");
    let spec = replace_test_spec()
        .with_index_policy(IndexPolicy::new(true, true, true, false))
        .with_commit_policy(CommitPolicy::TransactionMarker(
            crate::TransactionMarkerMode::Explicit,
        ));
    let mut writer = VarlitFile::create(spec, &path)?;
    for value in 0..3 {
        writer.push(&ReplaceTestBlock { value })?;
    }
    writer.commit()?;
    let committed = std::fs::metadata(&path)?.len();
    for value in 3..6 {
        writer.push(&ReplaceTestBlock { value })?;
    }
    writer.flush()?;
    // What a crashed writer leaves: the commit, then records no marker covers.
    let crashed = std::fs::read(&path)?;
    drop(writer);
    std::fs::write(&path, &crashed)?;
    let measured = crashed.len() as u64;
    assert!(measured > committed, "the tail reached the file");

    let scan = |intent: ScanIntent, until: Option<u64>| -> Result<(usize, u64)> {
        let mut file =
            crate::primary_file::PrimaryFile::new(OpenOptions::new().read(true).open(&path)?, None);
        let (header_len, _) = read_file_header_parts(spec, &mut file)?;
        let mut entries = Vec::new();
        let end = match until {
            Some(end) => end,
            None => file.len()?,
        };
        let scanned = scan_records_range_at_len(
            spec,
            &mut file,
            header_len,
            header_len,
            None,
            intent,
            &mut entries,
            end,
        )?;
        Ok((entries.len(), scanned.physical_end(header_len)))
    };
    let before_the_cut = scan(ScanIntent::ReadOnly, None)?;

    // The recovery cuts the tail after the reader measured the file.
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)?
        .set_len(committed)?;
    let after_the_cut = scan(ScanIntent::ReadOnly, None)?;
    assert_eq!(
        after_the_cut, before_the_cut,
        "only uncommitted records were cut"
    );
    assert_eq!(scan(ScanIntent::ReadOnly, Some(measured))?, after_the_cut);
    assert_eq!(scan(ScanIntent::Follow, Some(measured))?, after_the_cut);
    let writer_error = scan(ScanIntent::Writer, Some(measured))
        .expect_err("a writer's scan does not race a recovery");
    assert!(
        matches!(&writer_error, Error::Io(io) if io.kind() == std::io::ErrorKind::UnexpectedEof),
        "expected the read past the end to fail, got {writer_error:?}",
    );
    Ok(())
}

// What an open or a failed append drops is durably gone before anything is
// written over it.

fn marker_spec() -> FormatSpec {
    replace_test_spec()
        .with_commit_policy(CommitPolicy::TransactionMarker(
            crate::TransactionMarkerMode::Explicit,
        ))
        .with_computed_schema_hash()
}

/// A record appended over a dropped tail can reach the disk before the
/// file's new length does. A power loss then left the rest of the dropped
/// bytes after that record, and every writer refused the file.
#[test]
fn a_writer_syncs_the_uncommitted_tail_it_cuts() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("cut.varlit");
    let mut writer = VarlitFile::create(marker_spec(), &path)?;
    writer.push(&ReplaceTestBlock { value: 0 })?;
    writer.commit_durable()?;
    let committed = std::fs::metadata(&path)?.len();
    for value in 1..9 {
        writer.push(&ReplaceTestBlock { value })?;
    }
    writer.flush()?;
    drop(writer);
    assert!(std::fs::metadata(&path)?.len() > committed);

    crate::durability::take_synced_lengths();
    drop(VarlitFile::open(marker_spec(), &path)?);
    assert_eq!(
        crate::durability::take_synced_lengths().first(),
        Some(&committed)
    );
    // Nothing to cut: the open pays no sync.
    drop(VarlitFile::open(marker_spec(), &path)?);
    assert!(crate::durability::take_synced_lengths().is_empty());
    Ok(())
}

/// The same for a torn record that `recovery: truncate_tail` cuts.
#[test]
fn recovery_syncs_the_torn_record_it_cuts() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("torn.varlit");
    let spec = replace_test_spec().with_recovery_policy(crate::RecoveryPolicy::TruncateTail);
    let mut writer = VarlitFile::create(spec, &path)?;
    writer.push(&ReplaceTestBlock { value: 0 })?;
    writer.flush()?;
    let whole = std::fs::metadata(&path)?.len();
    writer.push(&ReplaceTestBlock { value: 1 })?;
    writer.flush()?;
    drop(writer);
    let torn = std::fs::OpenOptions::new().write(true).open(&path)?;
    torn.set_len(std::fs::metadata(&path)?.len() - 1)?;

    crate::durability::take_synced_lengths();
    drop(VarlitFile::open_recover(spec, &path)?);
    assert_eq!(std::fs::metadata(&path)?.len(), whole);
    assert_eq!(crate::durability::take_synced_lengths(), [whole]);
    Ok(())
}

/// The same for the part of a record a failed append had written.
#[test]
fn a_failed_append_syncs_the_bytes_it_drops() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("failed.varlit");
    let mut writer = VarlitFile::create(replace_test_spec(), &path)?;
    writer.push(&ReplaceTestBlock { value: 0 })?;
    writer.flush()?;
    let whole = std::fs::metadata(&path)?.len();
    crate::durability::take_synced_lengths();
    inject_write_fault(WriteFault::AppendAfterHeader);
    assert!(writer.push(&ReplaceTestBlock { value: 1 }).is_err());
    assert_eq!(crate::durability::take_synced_lengths(), [whole]);
    writer.push(&ReplaceTestBlock { value: 2 })?;
    Ok(())
}

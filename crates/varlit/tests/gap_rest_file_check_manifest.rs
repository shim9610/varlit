//! `check_file` verdicts about the embedded manifest and schema pinning: a
//! manifest that matches the supplied format passes, one that differs or is
//! missing does not, and a hand-written schema hash is not reported as a pin
//! on the computed schema.

use std::path::Path;

use varlit::{
    Error, FileCheck, FileCheckReport, FileCheckStatus, VarlitBlock, VarlitFile, varlit_format,
};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "fixed")]
struct Point {
    x: u64,
    y: i64,
}

varlit_format! {
    struct Pinned {
        magic: b"MANICHEK";
        version: 1;
        endian: little;
        schema_hash: computed;
        manifest: embedded;
        blocks: [Point];
    }
}

// The same declaration with schema comparison switched off: it opens a file
// of `Pinned`, whose manifest names a hash this spec does not carry.
varlit_format! {
    struct Unpinned {
        magic: b"MANICHEK";
        version: 1;
        endian: little;
        schema_hash: 0;
        manifest: embedded;
        blocks: [Point];
    }
}

varlit_format! {
    struct LiteralWithManifest {
        magic: b"MANILITR";
        version: 1;
        endian: little;
        schema_hash: 77;
        manifest: embedded;
        blocks: [Point];
    }
}

varlit_format! {
    struct LiteralBare {
        magic: b"MANILITR";
        version: 1;
        endian: little;
        schema_hash: 77;
        blocks: [Point];
    }
}

fn write(spec: varlit::FormatSpec, path: &Path) -> varlit::Result<()> {
    let mut file = VarlitFile::create(spec, path)?;
    file.push(&Point { x: 1, y: -1 })?;
    file.sync()?;
    Ok(())
}

fn check<'a>(report: &'a FileCheckReport, code: &str) -> &'a FileCheck {
    report
        .checks()
        .iter()
        .find(|check| check.code == code)
        .unwrap_or_else(|| panic!("no {code} check in {report:#?}"))
}

#[test]
fn a_manifest_that_matches_the_supplied_format_passes() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("pinned.vl");
    write(Pinned::spec(), &path)?;
    let before = std::fs::read(&path)?;
    let report = Pinned::check_file(&path)?;
    assert!(report.passed(), "{report:#?}");
    assert_eq!(
        check(&report, "file.manifest").status,
        FileCheckStatus::Passed
    );
    assert_eq!(
        check(&report, "schema.pinned").status,
        FileCheckStatus::Passed
    );
    assert_eq!(std::fs::read(&path)?, before);
    Ok(())
}

#[test]
fn a_manifest_that_names_another_schema_hash_is_a_violation() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("differs.vl");
    write(Pinned::spec(), &path)?;
    let before = std::fs::read(&path)?;
    let report = Unpinned::check_file(&path)?;
    assert!(!report.passed(), "{report:#?}");
    // The file itself opens: only the manifest and the pin are at fault.
    assert_eq!(
        check(&report, "file.structure").status,
        FileCheckStatus::Passed
    );
    let manifest = check(&report, "file.manifest");
    assert_eq!(manifest.status, FileCheckStatus::Violated, "{manifest:?}");
    assert!(
        matches!(
            manifest.error,
            Some(Error::InvalidCanonicalEncoding(
                "embedded manifest differs from supplied schema"
            ))
        ),
        "{manifest:?}"
    );
    let pinned = check(&report, "schema.pinned");
    assert_eq!(pinned.status, FileCheckStatus::Unverified);
    assert_eq!(
        pinned.message,
        "schema pinning is disabled; use schema_hash: computed"
    );
    assert_eq!(std::fs::read(&path)?, before);
    Ok(())
}

#[test]
fn a_required_manifest_that_the_file_lacks_is_not_a_pass() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("missing.vl");
    write(LiteralBare::spec(), &path)?;
    let before = std::fs::read(&path)?;

    // The format that wrote it requires none.
    let report = LiteralBare::check_file(&path)?;
    assert_eq!(
        check(&report, "file.manifest").status,
        FileCheckStatus::NotApplicable
    );

    let report = LiteralWithManifest::check_file(&path)?;
    assert!(!report.passed(), "{report:#?}");
    assert_eq!(
        check(&report, "file.structure").status,
        FileCheckStatus::Passed
    );
    let manifest = check(&report, "file.manifest");
    assert_eq!(manifest.status, FileCheckStatus::Unverified, "{manifest:?}");
    assert_eq!(manifest.message, "required embedded manifest is missing");
    assert_eq!(std::fs::read(&path)?, before);
    Ok(())
}

#[test]
fn a_hand_written_schema_hash_is_not_reported_as_pinned() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("literal.vl");
    write(LiteralWithManifest::spec(), &path)?;
    let report = LiteralWithManifest::check_file(&path)?;
    assert!(!report.passed(), "{report:#?}");
    // The manifest stores the same literal, so it matches the format.
    assert_eq!(
        check(&report, "file.manifest").status,
        FileCheckStatus::Passed
    );
    let pinned = check(&report, "schema.pinned");
    assert_eq!(pinned.status, FileCheckStatus::Unverified);
    assert_eq!(
        pinned.message,
        "literal schema hash differs from computed schema identity"
    );
    Ok(())
}

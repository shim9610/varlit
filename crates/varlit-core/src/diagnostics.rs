use std::collections::HashMap;
use std::ffi::OsString;
use std::fmt::Debug;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use crate::{
    Error, FormatSpec, MatrixCellStatus, MatrixDimensions, MatrixKey, Result, VarlitBlock,
    VarlitFile, VarlitKeyedBlock, VarlitMatrixBlock, collections::MaterializationBudget,
};

/// How serious a [`Diagnostic`] is. A [`FormatDiagnostics`] report passes when it
/// holds no `Error`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DiagnosticSeverity {
    Info,
    Warning,
    Error,
}

/// The part of the system a diagnostic or an error points at. [`classify_error`]
/// maps an [`Error`] to one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DiagnosticDomain {
    FormatDefinition,
    CallerUsage,
    FileData,
    Environment,
    FeatureGate,
    LibraryInvariant,
}

/// One finding of a diagnostics report: its severity, its domain, a stable `code`, a
/// message and an optional hint.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Diagnostic {
    pub severity: DiagnosticSeverity,
    pub domain: DiagnosticDomain,
    pub code: &'static str,
    pub message: String,
    pub hint: Option<String>,
}

impl Diagnostic {
    /// Creates an informational finding with no hint.
    pub fn info(domain: DiagnosticDomain, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            severity: DiagnosticSeverity::Info,
            domain,
            code,
            message: message.into(),
            hint: None,
        }
    }

    /// Creates a warning with no hint.
    pub fn warning(
        domain: DiagnosticDomain,
        code: &'static str,
        message: impl Into<String>,
    ) -> Self {
        Self {
            severity: DiagnosticSeverity::Warning,
            domain,
            code,
            message: message.into(),
            hint: None,
        }
    }

    /// Creates an error finding with no hint.
    pub fn error(domain: DiagnosticDomain, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            severity: DiagnosticSeverity::Error,
            domain,
            code,
            message: message.into(),
            hint: None,
        }
    }

    /// Sets the hint text and returns the finding.
    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }
}

/// The report of [`diagnose_spec`] or [`diagnose_file`]: the findings in the order
/// they were made, and the schema hash computed from the format.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct FormatDiagnostics {
    pub subject: String,
    pub computed_schema_hash: u64,
    pub items: Vec<Diagnostic>,
}

impl FormatDiagnostics {
    /// Creates a report with no findings for `subject`, recording the schema hash computed from
    /// `spec`.
    pub fn new(subject: impl Into<String>, spec: FormatSpec) -> Self {
        Self {
            subject: subject.into(),
            computed_schema_hash: spec.computed_schema_hash(),
            items: Vec::new(),
        }
    }

    /// Returns `true` when no finding has error severity.
    pub fn passed(&self) -> bool {
        !self
            .items
            .iter()
            .any(|item| item.severity == DiagnosticSeverity::Error)
    }

    /// Returns the findings with warning severity.
    pub fn warnings(&self) -> impl Iterator<Item = &Diagnostic> {
        self.items
            .iter()
            .filter(|item| item.severity == DiagnosticSeverity::Warning)
    }

    /// Returns the findings with error severity.
    pub fn errors(&self) -> impl Iterator<Item = &Diagnostic> {
        self.items
            .iter()
            .filter(|item| item.severity == DiagnosticSeverity::Error)
    }

    fn push(&mut self, diagnostic: Diagnostic) {
        self.items.push(diagnostic);
    }
}

/// The outcome of one self-test step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SelfTestStepStatus {
    Passed,
    Failed,
    Skipped,
}

/// One step of a [`FormatSelfTest`] run: its name, status and message and, for a
/// failed or skipped step, the domain and an optional hint.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct SelfTestStepReport {
    pub name: String,
    pub status: SelfTestStepStatus,
    pub domain: Option<DiagnosticDomain>,
    pub message: String,
    pub hint: Option<String>,
}

impl SelfTestStepReport {
    fn passed(name: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            status: SelfTestStepStatus::Passed,
            domain: None,
            message: message.into(),
            hint: None,
        }
    }

    fn skipped(name: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            status: SelfTestStepStatus::Skipped,
            domain: Some(DiagnosticDomain::CallerUsage),
            message: message.into(),
            hint: None,
        }
    }

    fn failed(
        name: impl Into<String>,
        domain: DiagnosticDomain,
        message: impl Into<String>,
        hint: Option<String>,
    ) -> Self {
        Self {
            name: name.into(),
            status: SelfTestStepStatus::Failed,
            domain: Some(domain),
            message: message.into(),
            hint,
        }
    }
}

/// The result of a [`FormatSelfTest`] run: the format diagnostics and the steps.
/// [`Self::passed`] requires diagnostics without an error and no failed step.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct FormatSelfTestReport {
    pub diagnostics: FormatDiagnostics,
    pub steps: Vec<SelfTestStepReport>,
}

impl FormatSelfTestReport {
    /// Returns `true` when the diagnostics hold no error and no step failed.
    pub fn passed(&self) -> bool {
        self.diagnostics.passed()
            && self
                .steps
                .iter()
                .all(|step| step.status != SelfTestStepStatus::Failed)
    }

    /// Returns the steps that failed.
    pub fn failures(&self) -> impl Iterator<Item = &SelfTestStepReport> {
        self.steps
            .iter()
            .filter(|step| step.status == SelfTestStepStatus::Failed)
    }
}

type Probe = Box<dyn Fn(&mut VarlitFile) -> Result<()> + 'static>;

struct SelfTestCase {
    value_block: Option<u32>,
    name: String,
    write: Option<Probe>,
    read: Option<Probe>,
}

/// Builder of an end-to-end self-test: the run creates a new file at the path, writes
/// the supplied samples, reads them back and compares. A path that already exists is
/// reported as a failed step and is neither truncated nor deleted.
pub struct FormatSelfTest {
    spec: FormatSpec,
    path: PathBuf,
    dims: Option<MatrixDimensions>,
    cleanup: bool,
    cases: Vec<SelfTestCase>,
    block_ordinals: HashMap<u32, usize>,
}

impl FormatSelfTest {
    /// Creates a self-test of `spec` that will create its file at `path`, with no samples, no
    /// matrix dimensions and cleanup disabled.
    pub fn new<P: AsRef<Path>>(spec: FormatSpec, path: P) -> Self {
        Self {
            spec,
            path: path.as_ref().to_path_buf(),
            dims: None,
            cleanup: false,
            cases: Vec::new(),
            block_ordinals: HashMap::new(),
        }
    }

    /// Sets the matrix dimensions for the created file. A format with matrix blocks needs them;
    /// without them the run reports a failed step.
    pub fn with_dims(mut self, dims: MatrixDimensions) -> Self {
        self.dims = Some(dims);
        self
    }

    /// Sets whether the run removes the files it created when it ends. Disabled by default.
    pub fn cleanup(mut self, enabled: bool) -> Self {
        self.cleanup = enabled;
        self
    }

    /// Adds a sample record of block `T`: the run appends it, reads it back and compares.
    pub fn with_block<T>(mut self, value: T) -> Self
    where
        T: VarlitBlock + Clone + PartialEq + Debug + 'static,
    {
        let ordinal = *self.block_ordinals.entry(T::ID).or_insert(0);
        *self.block_ordinals.entry(T::ID).or_insert(0) += 1;
        let write_value = value.clone();
        let expected = value;
        self.cases.push(SelfTestCase {
            value_block: Some(T::ID),
            name: format!("block {} ordinal {}", T::ID, ordinal),
            write: Some(Box::new(move |file| {
                file.push(&write_value)?;
                Ok(())
            })),
            read: Some(Box::new(move |file| {
                // One-slot pages, walked to the `ordinal`-th record of `T`.
                let mut slot = [expected.clone()];
                let mut payload = Vec::new();
                let mut page = file.blocks::<T>(&mut payload, &mut slot)?;
                let mut seen = 0usize;
                let found = loop {
                    if page.filled == 1 {
                        if seen == ordinal {
                            break true;
                        }
                        seen += 1;
                    }
                    match page.next {
                        Some(next) => {
                            page = file.blocks_from::<T>(next, &mut payload, &mut slot)?
                        }
                        None => break false,
                    }
                };
                let [actual] = slot;
                if found && actual == expected {
                    Ok(())
                } else {
                    Err(Error::InvalidFormatSpec(
                        "self-test block roundtrip mismatch",
                    ))
                }
            })),
        });
        self
    }

    /// Adds a sample record of keyed block `T`: the run writes it, reads it back and compares.
    pub fn with_keyed_block<T>(mut self, value: T) -> Self
    where
        T: VarlitKeyedBlock + Clone + PartialEq + Debug + 'static,
        T::Key: Debug,
    {
        // compile-time keyedness contract; the self-test write/read
        // closures below rely on `T` being genuinely keyed.
        let () = crate::traits::KeyedBlockContract::<T>::OK;
        let key = value.key();
        let write_value = value.clone();
        let expected = value;
        self.cases.push(SelfTestCase {
            value_block: Some(T::ID),
            name: format!("keyed block {} key {:?}", T::ID, key),
            write: Some(Box::new(move |file| {
                // A block the format places in keyed storage is written
                // there; any other keyed self-test write goes through the
                // maintaining keyed path, so a keyed-chaining format is
                // exercised with a real predecessor chain rather than a
                // truncated one.
                if file.spec().keyed_block_in_place(T::ID) {
                    file.put_keyed(&write_value)?;
                } else {
                    file.push_keyed(&write_value)?;
                }
                Ok(())
            })),
            read: Some(Box::new(move |file| {
                let mut actual = expected.clone();
                let found = if file.spec().keyed_block_in_place(T::ID) {
                    file.get_keyed(&key, &mut actual)?
                } else {
                    file.keyed_blocks::<T>()?.get(&key, &mut actual)?
                };
                if found && actual == expected {
                    Ok(())
                } else {
                    Err(Error::InvalidFormatSpec(
                        "self-test keyed block roundtrip mismatch",
                    ))
                }
            })),
        });
        self
    }

    /// Adds a sample matrix cell: the run writes `value` at `key`, commits the cell, reads it
    /// back and compares.
    pub fn with_matrix_cell<T>(mut self, key: MatrixKey, value: T) -> Self
    where
        T: VarlitMatrixBlock + Clone + PartialEq + Debug + 'static,
    {
        let write_value = value.clone();
        let expected = value;
        self.cases.push(SelfTestCase {
            value_block: Some(T::ID),
            name: format!("matrix block {} key {:?}", T::ID, key),
            write: Some(Box::new(move |file| {
                file.write_matrix_cell(key, &write_value)?;
                file.commit_matrix_cell::<T>(key)?;
                Ok(())
            })),
            read: Some(Box::new(move |file| {
                let status = file.matrix_cell_status::<T>(key)?;
                if status != MatrixCellStatus::Committed {
                    return Err(Error::MatrixNotCommitted);
                }
                let mut actual = expected.clone();
                file.read_matrix_cell::<T>(key, &mut actual)?;
                if actual == expected {
                    Ok(())
                } else {
                    Err(Error::InvalidFormatSpec(
                        "self-test matrix cell roundtrip mismatch",
                    ))
                }
            })),
        });
        self
    }

    /// Adds a matrix cell that is written at `key` but not committed: the run checks that its
    /// status is not committed and that reading it fails with [`Error::MatrixNotCommitted`].
    pub fn with_uncommitted_matrix_cell<T>(mut self, key: MatrixKey, value: T) -> Self
    where
        T: VarlitMatrixBlock + Clone + Debug + 'static,
    {
        let read_value = value.clone();
        self.cases.push(SelfTestCase {
            value_block: None,
            name: format!("uncommitted matrix block {} key {:?}", T::ID, key),
            write: Some(Box::new(move |file| {
                file.write_matrix_cell(key, &value)?;
                Ok(())
            })),
            read: Some(Box::new(move |file| {
                let status = file.matrix_cell_status::<T>(key)?;
                if status != MatrixCellStatus::NotCommitted {
                    return Err(Error::InvalidFormatSpec(
                        "self-test expected matrix cell to be uncommitted",
                    ));
                }
                let mut out = read_value.clone();
                match file.read_matrix_cell::<T>(key, &mut out) {
                    Err(Error::MatrixNotCommitted) => Ok(()),
                    Ok(_) => Err(Error::InvalidFormatSpec(
                        "self-test uncommitted matrix read succeeded",
                    )),
                    Err(error) => Err(error),
                }
            })),
        });
        self
    }

    /// Adds a write of `payload` at `offset` of the matrix auxiliary region `name`: the run
    /// reads the range back and compares.
    pub fn with_matrix_aux(
        mut self,
        name: impl Into<String>,
        offset: u64,
        payload: impl Into<Vec<u8>>,
    ) -> Self {
        let name = name.into();
        let write_name = name.clone();
        let read_name = name.clone();
        let payload = payload.into();
        let expected = payload.clone();
        self.cases.push(SelfTestCase {
            value_block: None,
            name: format!(
                "matrix aux {name} range {offset}..{}",
                offset + payload.len() as u64
            ),
            write: Some(Box::new(move |file| {
                file.write_matrix_aux(&write_name, offset, &payload)
            })),
            read: Some(Box::new(move |file| {
                let mut actual = file.lend_record_scratch();
                file.read_matrix_aux_into(&read_name, offset, expected.len() as u64, &mut actual)?;
                if *actual == expected {
                    Ok(())
                } else {
                    Err(Error::InvalidFormatSpec("self-test matrix aux mismatch"))
                }
            })),
        });
        self
    }

    /// Runs the self-test and returns its report. Failures are reported as steps, not as an
    /// error. See [`Self::run_strict`] for the stricter form.
    pub fn run(self) -> FormatSelfTestReport {
        self.run_inner(false)
    }

    /// Requires a value sample for every declared block, strict read checks,
    /// no format warnings, and no skipped steps. This qualifies the supplied
    /// samples; it does not prove the codecs for every possible input value.
    pub fn run_strict(mut self) -> FormatSelfTestReport {
        if self.spec.validate().is_ok() {
            self.spec = self.spec.with_strict_read_validation();
        }
        let mut report = self.run_inner(true);
        if report
            .steps
            .iter()
            .any(|step| step.status == SelfTestStepStatus::Skipped)
        {
            report.steps.push(SelfTestStepReport::failed(
                "coverage.skipped",
                DiagnosticDomain::CallerUsage,
                "required self-test steps were skipped",
                None,
            ));
        }
        report
    }

    fn run_inner(self, strict: bool) -> FormatSelfTestReport {
        let mut report = FormatSelfTestReport {
            diagnostics: diagnose_spec(self.spec),
            steps: Vec::new(),
        };
        if strict {
            for block in self.spec.blocks {
                if !self
                    .cases
                    .iter()
                    .any(|case| case.value_block == Some(block.id))
                {
                    report.steps.push(SelfTestStepReport::failed(
                        format!("coverage.block.{}", block.id), DiagnosticDomain::CallerUsage,
                        format!("no value roundtrip sample supplied for declared block {} ({})", block.id, block.name),
                        Some("register with_block, with_keyed_block or with_matrix_cell for this type".to_string()),
                    ));
                }
            }
            if self.spec.blocks.is_empty() || report.diagnostics.warnings().next().is_some() {
                report.steps.push(SelfTestStepReport::failed(
                    "coverage.format", DiagnosticDomain::FormatDefinition,
                    "strict qualification requires a nonempty registry and no unresolved format warnings",
                    Some("inspect report.diagnostics before running the I/O probes".to_string()),
                ));
            }
            if report.failures().next().is_some() {
                return report;
            }
        }
        if !report.diagnostics.passed() {
            report.steps.push(SelfTestStepReport::skipped(
                "create",
                "format diagnostics has errors; fix the spec before running IO probes",
            ));
            return report;
        }

        // The self-test must never truncate or delete a
        // pre-existing caller file. Both paths rely on atomic
        // exclusive-create constructors that keep the exclusively created
        // handle locked from the claim through complete initialization, so
        // there is no window in which the claimed pathname is re-opened by
        // name and a concurrent swap could redirect a truncating constructor.
        // Cleanup below only ever removes objects this run proved it created.
        let mut writer = if self.spec.has_matrix_blocks() {
            let Some(dims) = self.dims.clone() else {
                report.steps.push(SelfTestStepReport::failed(
                    "create matrix file",
                    DiagnosticDomain::CallerUsage,
                    "matrix dimensions were not supplied to the self-test",
                    Some("call .with_dims(MatrixDimensions::from_pairs(...))".to_string()),
                ));
                return report;
            };
            let created = record_create_result(
                &mut report,
                "create matrix file",
                VarlitFile::create_new_with_dims(self.spec, &self.path, dims),
            );
            let Some(writer) = created else {
                // Creation failed without leaving a handle that proves what
                // now sits at the pathname, so the target is left untouched;
                // only the marker the failed claim may have created is tidied
                // through the identity-checked protocol.
                remove_unowned_lock_marker(&mut report, &self.path);
                return report;
            };
            writer
        } else {
            let created = record_create_result(
                &mut report,
                "create file",
                VarlitFile::create_new(self.spec, &self.path),
            );
            let Some(writer) = created else {
                // Creation failed without proving ownership of the path, so
                // the target is left untouched; only the marker the failed
                // claim may have created is tidied through the
                // identity-checked protocol.
                remove_unowned_lock_marker(&mut report, &self.path);
                return report;
            };
            writer
        };
        // remember which file object this run created so cleanup can
        // refuse to delete a file another process has since swapped in at the
        // same pathname. If the identity cannot be captured, cleanup skips
        // the native file rather than guessing.
        //
        // Remembering the identity *bytes* is not enough: they are an inode
        // number on Unix, and an inode number freed by an interposing unlink is
        // handed straight back to the impostor's create, so cleanup's check
        // would compare equal against a file this run never made. The run
        // therefore holds a read-only handle on the created object from here
        // until cleanup, which pins the identity to it. Opening that handle
        // here is race-free because `writer` still holds the object open, so
        // the identity it reports cannot yet have been recycled: if the
        // pathname already names something else, `open_verified` refuses and
        // cleanup skips the native file exactly as an uncapturable identity
        // makes it skip.
        let created = writer.native_object_identity().ok().and_then(|identity| {
            crate::file::PinnedObject::open_verified(&self.path, &identity).ok()
        });

        let mut write_failed = false;
        for case in &self.cases {
            if let Some(write) = &case.write {
                let name = format!("write {}", case.name);
                if run_probe(&mut report, name, || write(&mut writer)).is_err() {
                    write_failed = true;
                }
            }
        }

        if !write_failed {
            run_probe(&mut report, "flush", || writer.flush().map(|_| ())).ok();
            run_probe(&mut report, "sync", || writer.sync().map(|_| ())).ok();
        }
        drop(writer);

        if write_failed {
            if self.cleanup {
                cleanup_run_artifacts(&mut report, &self.path, created);
            }
            return report;
        }

        let mut reader = record_result(
            &mut report,
            "open readonly",
            VarlitFile::open_readonly(self.spec, &self.path),
        );
        let Some(mut reader) = reader.take() else {
            if self.cleanup {
                cleanup_run_artifacts(&mut report, &self.path, created);
            }
            return report;
        };

        for case in &self.cases {
            if let Some(read) = &case.read {
                let name = format!("read {}", case.name);
                run_probe(&mut report, name, || read(&mut reader)).ok();
            }
        }

        if self.cleanup {
            drop(reader);
            cleanup_run_artifacts(&mut report, &self.path, created);
        }
        report
    }
}

#[cfg(test)]
mod tests;

include!("diagnostics/diagnose.rs");
include!("diagnostics/cleanup.rs");

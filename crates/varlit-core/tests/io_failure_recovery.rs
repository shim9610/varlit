//! Real kernel short writes, isolated in a child so file-size/signal limits
//! cannot affect other tests. This is not a simulated power failure.
//!
//! Linux and macOS: both stop a write at `RLIMIT_FSIZE` after the prefix
//! that fits and fail the next with `EFBIG` once `SIGXFSZ` is ignored.
//! Windows has no per-process file-size limit.
#![cfg(any(target_os = "linux", target_os = "macos"))]
#![allow(deprecated)] // exercises the deprecated stream handles

use std::{
    fs,
    io::Write,
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use varlit_core::*;

#[derive(Debug, Clone, PartialEq)]
struct Record {
    id: u64,
    bytes: [u8; 8192],
}
impl VarlitEncode for Record {
    const WIRE_TYPE: WireType = WireType::Bytes;
    fn encode_varlit(&self, e: &mut Encoder) -> Result<()> {
        e.write_u64(self.id);
        e.write_all(&self.bytes);
        Ok(())
    }
}
impl VarlitDecode for Record {
    const WIRE_TYPE: WireType = WireType::Bytes;
    fn decode_varlit(d: &mut Decoder<'_>) -> Result<Self> {
        Ok(Self {
            id: d.read_u64()?,
            bytes: d.read_exact(8192)?.try_into().unwrap(),
        })
    }
}
impl VarlitBlock for Record {
    const ID: u32 = 1;
    const VERSION: u16 = 1;
    const KIND: BlockKind = BlockKind::Fixed;
    const ENDIAN: Option<Endian> = None;
    const IS_KEYED: bool = false;
    const SCHEMA_FINGERPRINT: u64 = 1;
}
fn spec(footer: bool) -> FormatSpec {
    FormatSpec::new(
        b"IOFAIL",
        1,
        Endian::Little,
        0,
        if footer {
            IndexPolicy::BlockOffsetChain
        } else {
            IndexPolicy::ScanOnOpen
        },
        IntegrityPolicy::Crc32WithHeader,
        RecoveryPolicy::Strict,
        ManifestPolicy::None,
        const { &[BlockDescriptor::new(1, "Record", 1, BlockKind::Fixed, &[])] },
    )
    .with_block_identities(&[Record::IDENTITY])
    .with_commit_policy(if footer {
        CommitPolicy::RecordFooter
    } else {
        CommitPolicy::None
    })
    // These trials cut the append log's own writes; a log-only format
    // gets a log region by default since 0.14, written at `sync`.
    .with_log_storage(LogStorage::Linear)
    .with_computed_schema_hash()
}

struct FileLimit(libc::rlimit);
impl FileLimit {
    fn set(bytes: u64) -> Self {
        let mut previous = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: valid pointers; only this explicitly isolated test child
        // changes its soft limit. The hard limit is never changed.
        assert_eq!(
            unsafe { libc::getrlimit(libc::RLIMIT_FSIZE, &mut previous) },
            0
        );
        #[allow(clippy::useless_conversion)] // rlim_t differs across targets.
        let soft_limit = bytes.try_into().expect("test limit fits rlim_t");
        let next = libc::rlimit {
            rlim_cur: soft_limit,
            ..previous
        };
        assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_FSIZE, &next) }, 0);
        Self(previous)
    }
}
impl Drop for FileLimit {
    fn drop(&mut self) {
        // SAFETY: restore the child process's saved soft limit.
        assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_FSIZE, &self.0) }, 0);
    }
}

#[test]
fn partial_kernel_writes_preserve_retry_and_reopen() {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "kernel_failure_child",
            "--ignored",
            "--nocapture",
        ])
        .env("VARLIT_KERNEL_FAILURE_CHILD", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if child.try_wait().unwrap().is_some() {
            break;
        }
        if Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("kernel failure child timed out");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "child failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("kernel short-write recovery trials=28")
    );
    println!("kernel short-write recovery trials=28");
}

#[test]
#[ignore = "isolated child; invoked by partial_kernel_writes_preserve_retry_and_reopen"]
fn kernel_failure_child() -> Result<()> {
    assert_eq!(std::env::var("VARLIT_KERNEL_FAILURE_CHILD").unwrap(), "1");
    // SAFETY: ignore SIGXFSZ only in the disposable child. write then returns
    // EFBIG, permitting verification of the library's ordinary error path.
    assert_ne!(
        unsafe { libc::signal(libc::SIGXFSZ, libc::SIG_IGN) },
        libc::SIG_ERR
    );
    let dir = tempfile::tempdir()?;
    // Prove the mechanism really writes a prefix before returning an error.
    let probe = dir.path().join("probe");
    let mut file = fs::File::create(&probe)?;
    {
        let _limit = FileLimit::set(7);
        assert_eq!(
            file.write_all(&[0; 16]).unwrap_err().raw_os_error(),
            Some(libc::EFBIG)
        );
    }
    assert_eq!(fs::metadata(&probe)?.len(), 7);
    let mut trials = 0;
    for footer in [false, true] {
        for stream in [false, true] {
            let path = dir.path().join(format!("{footer}-{stream}.varlit"));
            let spec = spec(footer);
            let value = |id| Record {
                id,
                bytes: [id as u8; 8192],
            };
            let mut resident = (!stream)
                .then(|| VarlitFile::create(spec, &path))
                .transpose()?;
            let mut streaming = stream
                .then(|| VarlitStreamWriter::create(spec, &path, StreamOptions::default()))
                .transpose()?;
            let record_len;
            {
                let mut push = |record: &Record| -> Result<()> {
                    if let Some(w) = &mut resident {
                        w.push_info(record)?;
                    } else {
                        streaming
                            .as_mut()
                            .unwrap()
                            .push_iter::<Record, _>([record], BatchOptions::default())
                            .map_err(|e| e.source)?;
                    }
                    Ok(())
                };
                for id in 0..63 {
                    push(&value(id))?;
                }
                let before_last = fs::metadata(&path)?.len();
                push(&value(63))?;
                record_len = fs::metadata(&path)?.len() - before_last;
            }
            if let Some(w) = &mut resident {
                w.sync()?;
            } else {
                streaming.as_mut().unwrap().sync()?;
            }
            let mut expected: Vec<_> = (0..64).map(value).collect();
            // Boundaries inside header, payload and footer; each retry uses
            // the same writer, and a fresh reader checks all previous values.
            for cut in [0, 1, 31, 32, record_len / 2, record_len - 8, record_len - 1] {
                let before = fs::read(&path)?;
                let record = value(expected.len() as u64);
                let failed = {
                    let _limit = FileLimit::set(before.len() as u64 + cut);
                    if let Some(w) = &mut resident {
                        w.push_info(&record).map(|_| ())
                    } else {
                        streaming
                            .as_mut()
                            .unwrap()
                            .push_iter::<Record, _>([&record], BatchOptions::default())
                            .map(|_| ())
                            .map_err(|e| e.source)
                    }
                };
                assert!(
                    matches!(failed, Err(Error::Io(ref e)) if e.raw_os_error()==Some(libc::EFBIG)),
                    "stream={stream}, footer={footer}, cut={cut}: kernel short write must return Io(EFBIG), got {failed:?}"
                );
                assert!(
                    fs::read(&path)? == before,
                    "failed write changed confirmed bytes"
                );
                if let Some(w) = &mut resident {
                    w.push_info(&record)?;
                    w.sync()?;
                } else {
                    let w = streaming.as_mut().unwrap();
                    w.push_info(&record)?;
                    w.sync()?;
                }
                expected.push(record);
                let reader = VarlitFile::open_readonly(spec, &path)?;
                let mut actual = Vec::new();
                reader.decode_blocks_into::<Record>(&mut actual)?;
                assert!(
                    actual == expected,
                    "reopen disagreed after {stream}/{footer}/{cut}"
                );
                trials += 1;
            }
        }
    }
    // A log region (the default for a new log-only file) writes at `sync`
    // and grows by whole chunks: a push that needs a chunk the kernel
    // refuses must fail with nothing appended, leave the published records
    // and the staged ones intact, and let the same writer go on.
    let path = dir.path().join("region.varlit");
    let region_spec = spec(false)
        .with_log_storage(LogStorage::Region)
        .with_computed_schema_hash();
    let mut writer = VarlitFile::create(region_spec, &path)?;
    let value = |id| Record {
        id,
        bytes: [id as u8; 8192],
    };
    let mut published: Vec<Record> = Vec::new();
    let mut region_trials = 0;
    for cut in [0, 1, 4096, 65536] {
        let len = fs::metadata(&path)?.len();
        let mut staged = Vec::new();
        let failed = {
            let _limit = FileLimit::set(len + cut);
            loop {
                assert!(
                    staged.len() < 1024,
                    "cut={cut}: the region never needed a chunk"
                );
                let record = value((published.len() + staged.len()) as u64);
                match writer.push_info(&record) {
                    Ok(_) => staged.push(record),
                    Err(error) => break error,
                }
            }
        };
        assert!(
            matches!(failed, Error::Io(ref e) if e.raw_os_error() == Some(libc::EFBIG)),
            "region cut={cut}: a refused chunk must return Io(EFBIG), got {failed:?}"
        );
        assert_eq!(
            fs::metadata(&path)?.len(),
            len,
            "a refused chunk appended bytes"
        );
        let mut actual = Vec::new();
        VarlitFile::open_readonly(region_spec, &path)?.decode_blocks_into::<Record>(&mut actual)?;
        assert!(
            actual == published,
            "region cut={cut}: published records changed"
        );
        // The same writer publishes what it staged before the refusal,
        // then the refused record.
        writer.sync()?;
        published.extend(staged);
        let record = value(published.len() as u64);
        writer.push_info(&record)?;
        writer.sync()?;
        published.push(record);
        let mut actual = Vec::new();
        VarlitFile::open_readonly(region_spec, &path)?.decode_blocks_into::<Record>(&mut actual)?;
        assert!(
            actual == published,
            "region cut={cut}: reopen disagreed after the retry"
        );
        region_trials += 1;
    }
    assert_eq!(region_trials, 4);
    println!("kernel short-write region trials={region_trials}");
    // Exercise the positional mutable-word write too: no write and each
    // possible short prefix must report the kernel error, then permit retry.
    for cut in 0..4 {
        let path = dir.path().join(format!("mutable-{cut}.varlit"));
        let spec = spec(true)
            .with_commit_policy(CommitPolicy::TransactionMarker(
                TransactionMarkerMode::OnFlush,
            ))
            .with_liveness_policy(LivenessPolicy::FooterFlags)
            .with_computed_schema_hash();
        let mut writer = VarlitFile::create(spec, &path)?;
        let value = Record {
            id: 0,
            bytes: [13; 8192],
        };
        let entry = writer.push_info(&value)?;
        writer.flush()?;
        let before = fs::read(&path)?;
        let word = entry.footer_offset.expect("footer") + 28;
        let failed = {
            let _limit = FileLimit::set(word + cut);
            writer.mark_record_dead(entry.record_offset)
        };
        assert!(matches!(failed, Err(Error::Io(ref e)) if e.raw_os_error() == Some(libc::EFBIG)));
        let after = fs::read(&path)?;
        assert_eq!(&after[..word as usize], &before[..word as usize]);
        assert_eq!(&after[word as usize + 4..], &before[word as usize + 4..]);
        writer.mark_record_dead(entry.record_offset)?;
        writer.flush()?;
        drop(writer);
        let reader = VarlitFile::open_readonly(spec, &path)?;
        assert!(reader.record_is_dead(entry.record_offset)?);
        let mut actual = Vec::new();
        reader.decode_blocks_into::<Record>(&mut actual)?;
        assert_eq!(actual, vec![value]);
    }
    // Refuse an incomplete temporary boundary-directory spill before the
    // source record is touched, then resume the same proof on the same handle.
    for cut in [0, 7, 31] {
        let path = dir.path().join(format!("boundary-spill-{cut}.varlit"));
        let spec = spec(true)
            .with_commit_policy(CommitPolicy::TransactionMarker(
                TransactionMarkerMode::OnFlush,
            ))
            .with_liveness_policy(LivenessPolicy::FooterFlags)
            .with_index_policy(IndexPolicy::BlockOffsetChain.with_open_digest_on_flush(true))
            .with_resource_limits(ReadLimits::STANDARD.with_max_index_bytes(128))
            .with_computed_schema_hash();
        let mut writer = VarlitFile::create(spec, &path)?;
        let mut offsets = Vec::new();
        for id in 0..32 {
            offsets.push(
                writer
                    .push_info(&Record {
                        id,
                        bytes: [13; 8192],
                    })?
                    .record_offset,
            );
        }
        writer.flush()?;
        drop(writer);
        let (mut writer, source) = VarlitFile::open_lazy_with_report(spec, &path)?;
        assert_eq!(source, LazyOpenSource::Digest);
        let before = fs::read(&path)?;
        #[cfg(feature = "__test-fault-injection")]
        VarlitFile::take_record_entry_faults();
        let failed = {
            let _limit = FileLimit::set(cut);
            writer.mark_record_dead(offsets[31])
        };
        assert!(matches!(failed, Err(Error::Io(ref e)) if e.raw_os_error() == Some(libc::EFBIG)));
        #[cfg(feature = "__test-fault-injection")]
        assert!(
            VarlitFile::take_record_entry_faults() < 32,
            "failure must precede the source mutation"
        );
        assert_eq!(fs::read(&path)?, before);
        for &offset in offsets.iter().rev() {
            writer.mark_record_dead(offset)?;
        }
        drop(writer);
        let reopened = VarlitFile::open_readonly(spec, &path)?;
        for offset in offsets {
            assert!(reopened.record_is_dead(offset)?);
        }
    }
    println!("boundary-spill short-write recovery trials=3");
    println!("mutable-word short-write recovery trials=4");
    assert_eq!(trials, 28);
    println!("kernel short-write recovery trials={trials}");
    Ok(())
}

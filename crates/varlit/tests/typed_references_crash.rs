//! References written with the records they name stay whole across a
//! killed writer (#86, `docs/design/typed-references.md`, "Crash
//! consistency"). In a file whose log is a region, a keyed record and the
//! log records it names are published by one `sync`, so every reference a
//! reader finds resolves. In an append-log file they are published apart:
//! a reference may then be refused, but it never reads another record.

macro_rules! suite {
    ($module:ident, $magic:literal, $child:literal, $linear:literal, $audit:tt) => {
    #[allow(dead_code)] // the generated API this file does not use
    mod $module {
        use varlit::{
            CommitPolicy, Error, FormatSpec, LogStorage, RecordRange, RecordRef,
            TransactionMarkerMode, VarlitEmpty, varlit_format,
        };

        varlit_format! {
            pub format Crash {
                magic: $magic;
                version: 1;
                endian: little;
                schema_hash: computed;
                integrity: crc32_with_header;
                keyed_storage: in_place;
                blocks {
                    variable Index(id = 1, key = [slot]) {
                        slot: u64,
                        step: u64,
                        event: RecordRef<Event>,
                        events: RecordRange<Event>,
                        audit: RecordRef<Audit>,
                    }
                    variable Event(id = 2) {
                        step: u64,
                        what: Vec<u8>,
                    }
                    variable Audit $audit {
                        step: u64,
                    }
                }
            }
        }

        const SLOTS: u64 = 8;
        const CRASH_CHILD: &str = $child;
        const LINEAR: bool = $linear;
        /// How many times the parent kills the writer.
        const KILLS: u64 = 8;

        fn spec(linear: bool) -> FormatSpec {
            if linear {
                // Without a log region nothing records where the log ends. A
                // marker per `sync` does: an open stops at the newest one,
                // where with no commit policy (or a record footer alone) it
                // refuses a torn record as `CorruptTail`.
                Crash::spec()
                    .with_log_storage(LogStorage::Linear)
                    .with_commit_policy(CommitPolicy::TransactionMarker(
                        TransactionMarkerMode::OnFlush,
                    ))
            } else {
                Crash::spec()
            }
        }

        fn event(step: u64) -> Event {
            let len = if step % 16 == 5 {
                70_000
            } else {
                (step as usize * 977) % 3000
            };
            Event {
                step,
                what: (0..len).map(|at| (step as usize + at) as u8).collect(),
            }
        }

        /// The first event, which every index record's range starts at.
        fn first_event(file: &varlit::VarlitFile) -> varlit::Result<RecordRef<Event>> {
            let mut entries = Vec::new();
            file.index_entries_into(&mut entries)?;
            let entry = entries
                .iter()
                .find(|entry| entry.block_id() == 2)
                .ok_or(Error::DanglingReference { block_id: 2 })?;
            Ok(RecordRef::from_parts(entry.record_offset(), entry.sequence()))
        }

        /// Writes step `step`: an event, an audit, and an index record naming
        /// them and every event so far. One `sync` publishes it; in the
        /// append-log file a marker commits the log first.
        fn step(
            writer: &mut varlit::VarlitWriter,
            first: Option<RecordRef<Event>>,
            step: u64,
        ) -> varlit::Result<RecordRef<Event>> {
            let event_ref = RecordRef::from_append(&writer.push_info(&event(step))?);
            let audit = RecordRef::from_append(&writer.push_info(&Audit { step })?);
            let first = first.unwrap_or(event_ref);
            writer.put_keyed(&Index {
                slot: step % SLOTS,
                step,
                event: event_ref,
                events: RecordRange::new(first, event_ref)?,
                audit,
            })?;
            if LINEAR {
                // The marker commits the log; `sync` then publishes the keyed
                // record. A crash between the two is the case this file allows.
                writer.commit_durable()?;
            }
            writer.sync()?;
            Ok(first)
        }

        /// What resolving every index record's references gives: how many resolved
        /// whole, and how many were refused as dangling. A reference that reads a
        /// record other than the one it was made for fails the test.
        fn resolve_all(file: &varlit::VarlitFile, context: &str) -> varlit::Result<(u64, u64)> {
            let (mut whole, mut dangling) = (0, 0);
            let mut index = Index::empty();
            let mut got = Event::empty();
            let mut audit = Audit::empty();
            let mut scratch = Vec::new();
            let mut page = vec![Event::empty(); 5];
            for slot in 0..SLOTS {
                if !file.get_keyed(&slot, &mut index)? {
                    continue;
                }
                let mut refused = false;
                match file.read_record_ref(&index.event, &mut scratch, &mut got) {
                    Ok(()) => assert!(got == event(index.step), "{context}: slot {slot}"),
                    Err(Error::DanglingReference { block_id: 2 }) => refused = true,
                    Err(error) => return Err(error),
                }
                match file.read_record_ref(&index.audit, &mut scratch, &mut audit) {
                    Ok(()) => assert_eq!(audit.step, index.step, "{context}: slot {slot}"),
                    Err(Error::DanglingReference { block_id: 3 }) => refused = true,
                    Err(error) => return Err(error),
                }
                let (mut seen, mut from) = (0u64, None);
                loop {
                    match file.read_record_range(&index.events, from, &mut scratch, &mut page) {
                        Ok(got) => {
                            for event_got in &page[..got.filled] {
                                assert!(
                                    *event_got == event(seen),
                                    "{context}: slot {slot} step {} range event {seen} got step {} len {}",
                                    index.step,
                                    event_got.step,
                                    event_got.what.len()
                                );
                                seen += 1;
                            }
                            match got.next {
                                Some(next) => from = Some(next),
                                None => {
                                    assert_eq!(seen, index.step + 1, "{context}: slot {slot}");
                                    break;
                                }
                            }
                        }
                        Err(Error::DanglingReference { block_id: 2 }) => {
                            refused = true;
                            break;
                        }
                        Err(error) => return Err(error),
                    }
                }
                if refused {
                    dangling += 1;
                } else {
                    whole += 1;
                }
            }
            Ok((whole, dangling))
        }

        /// The newest step an index record names.
        fn newest_step(file: &varlit::VarlitFile) -> varlit::Result<u64> {
            let mut index = Index::empty();
            let mut newest = 0;
            for slot in 0..SLOTS {
                if file.get_keyed(&slot, &mut index)? {
                    newest = newest.max(index.step);
                }
            }
            Ok(newest)
        }

        /// The newest step an event in the log names. In an append-log file an
        /// event can outlive the index record that named it, since the two are
        /// published apart; a writer that went by the index alone would then
        /// append a second event for the same step.
        fn newest_event_step(file: &varlit::VarlitFile) -> varlit::Result<u64> {
            let mut entries = Vec::new();
            file.index_entries_into(&mut entries)?;
            let Some(entry) = entries.iter().rev().find(|entry| entry.block_id() == 2) else {
                return Ok(0);
            };
            let mut scratch = Vec::new();
            let mut newest = Event::empty();
            file.read_record_ref(
                &RecordRef::<Event>::from_parts(entry.record_offset(), entry.sequence()),
                &mut scratch,
                &mut newest,
            )?;
            Ok(newest.step)
        }

        fn acked(path: &std::path::Path) -> u64 {
            std::fs::read(path)
                .ok()
                .and_then(|bytes| {
                    bytes
                        .get(..8)
                        .map(|b| u64::from_le_bytes(b.try_into().unwrap()))
                })
                .unwrap_or(0)
        }

        /// The writer the parent tests kill, run by them with `--ignored`.
        #[test]
        #[ignore = "subprocess entry point; run by the killed-writer tests"]
        fn crash_child_writes_steps_until_killed() -> varlit::Result<()> {
            let Some(path) = std::env::var_os(CRASH_CHILD) else {
                return Ok(());
            };
            let linear = LINEAR;
            let path = std::path::PathBuf::from(path);
            let ack = path.with_extension("ack");
            let mut writer = spec(linear)
                .open_writer_with_lock_policy(&path, varlit::WriterLockBreakPolicy::BreakIfProcessAbsent)?;
            let first = Some(first_event(writer.file())?);
            // The step the recovering writer shows, which a reader opened before
            // it may show one behind; and past any event whose index record was lost.
            let mut at = newest_step(writer.file())?.max(newest_event_step(writer.file())?);
            loop {
                at += 1;
                step(&mut writer, first, at)?;
                let staged = ack.with_extension("ack-next");
                std::fs::write(&staged, at.to_le_bytes())?;
                std::fs::rename(&staged, &ack)?;
            }
        }

        /// Kills a writer of `spec(linear)` `KILLS` times and resolves every reference
        /// after each kill; returns how many references were refused in all.
        fn kill_and_resolve(linear: bool) -> varlit::Result<u64> {
            let dir = tempfile::tempdir()?;
            let path = dir.path().join("killed");
            let ack = path.with_extension("ack");
            {
                let mut writer = spec(linear).create_writer(&path)?;
                step(&mut writer, None, 0)?;
            }
            let (mut last, mut refused) = (0, 0);
            for attempt in 0..KILLS {
                let mut child = std::process::Command::new(std::env::current_exe()?)
                    .args([
                        "--exact",
                        concat!(stringify!($module), "::crash_child_writes_steps_until_killed"),
                        "--ignored",
                        "--test-threads=1",
                    ])
                    .env(CRASH_CHILD, &path)
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()?;
                let started = std::time::Instant::now();
                while acked(&ack) <= last {
                    assert!(
                        started.elapsed() < std::time::Duration::from_secs(60),
                        "attempt {attempt}: the child wrote no step in 60 s"
                    );
                    assert!(
                        child.try_wait()?.is_none(),
                        "attempt {attempt}: the child exited"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                std::thread::sleep(std::time::Duration::from_millis((attempt * 37) % 50));
                child.kill()?;
                child.wait()?;
                let context = format!("attempt {attempt}");
                let reader = spec(linear).open_reader(&path)?;
                let (whole, dangling) = resolve_all(reader.file(), &context)?;
                assert!(whole + dangling > 0, "{context}");
                refused += dangling;
                let seen = newest_step(reader.file())?;
                let acknowledged = acked(&ack);
                assert!(
                    linear || seen == acknowledged || seen == acknowledged + 1,
                    "{context}: the file shows step {seen}, the writer acknowledged {acknowledged}"
                );
                last = acknowledged.max(seen);
            }
            assert!(last >= KILLS, "{last} steps over {KILLS} kills");
            Ok(refused)
        }

        #[test]
        fn every_reference_resolves_or_is_refused_after_a_killed_writer() -> varlit::Result<()> {
            if std::env::var_os(CRASH_CHILD).is_some() {
                return Ok(());
            }
            let refused = kill_and_resolve(LINEAR)?;
            if LINEAR {
                // Refusals are allowed here, and counted; misreads fail inside.
                eprintln!("append-log file: {refused} references refused over {KILLS} kills");
            } else {
                assert_eq!(refused, 0);
            }
            Ok(())
        }
    }
    };
}

suite!(
    region,
    b"TYPREFCR",
    "VARLIT_TYPED_REFERENCES_CRASH_REGION",
    false,
    (id = 3, log_region = own)
);
// The append log cannot hold a region of a block's own.
suite!(
    linear,
    b"TYPREFCL",
    "VARLIT_TYPED_REFERENCES_CRASH_LINEAR",
    true,
    (id = 3)
);

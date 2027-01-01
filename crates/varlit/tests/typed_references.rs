//! Typed references between storage kinds (#86,
//! `docs/design/typed-references.md`): a block field that names a log
//! record, a span of log records, a key in keyed storage or a region of a
//! matrix block, resolved by the handle with a check of what it names.

use varlit::*;

varlit_format! {
    pub format Refs {
        magic: b"TYPREF01";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        keyed_storage: in_place;
        blocks {
            variable Index(id = 1, key = [name]) {
                name: u64,
                first: RecordRef<Event>,
                events: RecordRange<Event>,
                audits: RecordRange<Audit>,
                note: Option<RecordRef<Note>>,
                peer: KeyRef<Index>,
            }
            variable Event(id = 2) {
                step: u64,
                body: Vec<u8>,
            }
            variable Audit(id = 3, log_region = own) {
                step: u64,
            }
            variable Note(id = 4) {
                step: u64,
                about: RecordRef<Note>,
            }
            variable History(id = 5, key = [name], keyed_storage = log) {
                name: u64,
                step: u64,
            }
        }
    }
}

varlit_format! {
    pub format Grid {
        magic: b"TYPREFMX";
        version: 1;
        dims { scan: u32, ch: u32, }
        commit: cell_bitmap { keyspace = [scan, ch]; categories = [data]; };
        blocks {
            matrix Cell(id = 1, dims = [scan, ch], category = data) { value: u64, }
            variable Pointer(id = 2) { cells: MatrixRef<Cell>, }
        }
    }
}

/// An append-log format, whose rewrites move records and renumber them.
mod plain {
    use varlit::*;

    varlit_format! {
        pub format Plain {
            magic: b"TYPREFLN";
            version: 1;
            endian: little;
            log_storage: linear;
            blocks {
                variable Event(id = 2) {
                    step: u64,
                    body: Vec<u8>,
                }
            }
        }
    }

    pub fn event(step: u64) -> Event {
        Event {
            step,
            body: vec![step as u8; (step % 5 * 30) as usize],
        }
    }
}

fn event(step: u64) -> Event {
    Event {
        step,
        body: vec![step as u8; (step % 5 * 30) as usize],
    }
}

/// Every record a range names, page by page through a buffer of `page`.
fn range_steps<T: VarlitBlock + VarlitEmpty + Clone>(
    file: &VarlitFile,
    range: &RecordRange<T>,
    page: usize,
    step: impl Fn(&T) -> u64,
) -> Result<Vec<u64>> {
    let mut out = vec![T::empty(); page];
    let mut payload = Vec::new();
    let (mut seen, mut from) = (Vec::new(), None);
    loop {
        let got = file.read_record_range(range, from, &mut payload, &mut out)?;
        seen.extend(out[..got.filled].iter().map(&step));
        match got.next {
            Some(next) => from = Some(next),
            None => return Ok(seen),
        }
    }
}

struct Written {
    events: Vec<RecordRef<Event>>,
    audits: Vec<RecordRef<Audit>>,
    notes: Vec<RecordRef<Note>>,
}

/// Steps 0 to 9: an event each, an audit every other step and a note every
/// third, then two index records naming them. One `sync`.
fn write(writer: &mut RefsWriter) -> Result<Written> {
    let mut written = Written {
        events: Vec::new(),
        audits: Vec::new(),
        notes: Vec::new(),
    };
    for step in 0..10 {
        written
            .events
            .push(RecordRef::from_append(&writer.push_event(&event(step))?));
        if step % 2 == 0 {
            written
                .audits
                .push(RecordRef::from_append(&writer.push_audit(&Audit { step })?));
        }
        if step % 3 == 0 {
            let about = written.notes.last().copied().unwrap_or(RecordRef::null());
            written.notes.push(RecordRef::from_append(
                &writer.push_note(&Note { step, about })?,
            ));
        }
    }
    let audits = RecordRange::new(written.audits[1], written.audits[3])?;
    writer.put_index(&Index {
        name: 1,
        first: written.events[0],
        events: RecordRange::new(written.events[2], written.events[8])?,
        audits,
        note: Some(written.notes[2]),
        peer: KeyRef::new(2),
    })?;
    writer.put_index(&Index {
        name: 2,
        first: written.events[9],
        events: RecordRange::single(written.events[9]),
        audits,
        note: None,
        peer: KeyRef::new(1),
    })?;
    writer.sync()?;
    Ok(written)
}

#[test]
fn references_round_trip_and_resolve_in_a_region_file() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("refs.varlit");
    let mut writer = Refs::create_writer(&path)?;
    assert_eq!(writer.inner().spec().log_storage(), LogStorage::Region);
    let written = write(&mut writer)?;
    drop(writer);

    let reader = Refs::open_reader(&path)?;
    let file = reader.inner().file();
    let mut index = Index::empty();
    assert!(file.get_keyed(&1u64, &mut index)?);
    assert_eq!(index.first, written.events[0]);
    assert_eq!(index.note, Some(written.notes[2]));

    // One record, decoded into the caller's value.
    let mut scratch = Vec::new();
    let mut got = Event::empty();
    file.read_record_ref(&index.first, &mut scratch, &mut got)?;
    assert_eq!(got, event(0));
    let mut note = Note::empty();
    file.read_record_ref(&index.note.unwrap(), &mut scratch, &mut note)?;
    assert_eq!(note.step, 6);
    // A reference held by a log record, to a record before it.
    let about = note.about;
    file.read_record_ref(&about, &mut scratch, &mut note)?;
    assert_eq!(note.step, 3);

    // A range in the shared region skips the other blocks' records, and
    // streams through a buffer smaller than it.
    for page in [1, 3, 7, 16] {
        assert_eq!(
            range_steps(file, &index.events, page, |event| event.step)?,
            (2..=8).collect::<Vec<_>>(),
            "page {page}"
        );
        assert_eq!(
            range_steps(file, &index.audits, page, |audit| audit.step)?,
            vec![2, 4, 6],
            "page {page}"
        );
    }

    // A key, through its own block and the other index record.
    let mut peer = Index::empty();
    reader.inner().read_key_ref(&index.peer, &mut peer)?;
    assert_eq!(peer.name, 2);
    assert_eq!(
        range_steps(file, &peer.events, 4, |event| event.step)?,
        vec![9]
    );
    let back = peer.peer.clone();
    reader.inner().read_key_ref(&back, &mut peer)?;
    assert_eq!(peer.name, 1);
    Ok(())
}

#[test]
fn a_reference_that_names_something_else_is_refused() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("refs.varlit");
    let mut writer = Refs::create_writer(&path)?;
    let written = write(&mut writer)?;
    let file = writer.inner().file();
    let mut scratch = Vec::new();
    let mut got = Event::empty();

    // A note's record read as an event.
    let note = written.notes[1];
    let wrong = RecordRef::<Event>::from_parts(note.offset(), note.sequence());
    assert!(matches!(
        file.read_record_ref(&wrong, &mut scratch, &mut got),
        Err(Error::ReferenceTypeMismatch {
            expected: 2,
            found: 4
        })
    ));
    // An audit lives in its own region; an event reference into it names
    // an audit record.
    let audit = written.audits[0];
    let wrong = RecordRef::<Event>::from_parts(audit.offset(), audit.sequence());
    assert!(matches!(
        file.read_record_ref(&wrong, &mut scratch, &mut got),
        Err(Error::ReferenceTypeMismatch {
            expected: 2,
            found: 3
        })
    ));

    let dangling = |reference: RecordRef<Event>| {
        let mut scratch = Vec::new();
        let mut got = Event::empty();
        matches!(
            file.read_record_ref(&reference, &mut scratch, &mut got),
            Err(Error::DanglingReference { block_id: 2 })
        )
    };
    let real = written.events[4];
    // Another sequence at the right offset.
    assert!(dangling(RecordRef::from_parts(
        real.offset(),
        real.sequence() + 1
    )));
    // Inside a record, past what the handle shows, and null.
    assert!(dangling(RecordRef::from_parts(
        real.offset() + 3,
        real.sequence()
    )));
    assert!(dangling(RecordRef::from_parts(
        real.offset() + (1 << 40),
        0
    )));
    assert!(dangling(RecordRef::null()));
    // In a region the file does not have.
    assert!(dangling(RecordRef::from_parts(5 << 56, 0)));

    // A range whose ends are out of order, or in two regions.
    assert!(matches!(
        RecordRange::new(written.events[5], written.events[2]),
        Err(Error::InvalidReference(_))
    ));
    assert!(matches!(
        RecordRange::new(
            written.events[2],
            RecordRef::from_parts(1 << 56 | written.events[5].offset(), 0)
        ),
        Err(Error::InvalidReference(_))
    ));
    assert!(matches!(
        RecordRange::new(written.events[2], RecordRef::null()),
        Err(Error::InvalidReference(_))
    ));
    // A range whose end names nothing, and a cursor of another range.
    let range = RecordRange::new(
        written.events[2],
        RecordRef::from_parts(written.events[5].offset(), 0),
    )?;
    let mut out = vec![Event::empty(); 2];
    let mut payload = Vec::new();
    assert!(matches!(
        file.read_record_range(&range, None, &mut payload, &mut out),
        Err(Error::DanglingReference { block_id: 2 })
    ));
    let late = RecordRange::new(written.events[6], written.events[9])?;
    let page = file.read_record_range(&late, None, &mut payload, &mut out)?;
    let early = RecordRange::new(written.events[1], written.events[4])?;
    assert!(matches!(
        file.read_record_range(&early, page.next, &mut payload, &mut out),
        Err(Error::InvalidFollowCursor(_))
    ));
    assert!(matches!(
        file.read_record_range(&early, None, &mut payload, &mut []),
        Err(Error::BufferTooSmall { .. })
    ));

    // A removed key, and a key of a block kept in the log.
    let mut index = Index::empty();
    assert!(writer.remove_index(&2)?);
    let file = writer.inner().file();
    assert!(matches!(
        file.read_key_ref(&KeyRef::<Index>::new(2), &mut index),
        Err(Error::DanglingReference { block_id: 1 })
    ));
    writer.push_history(&History { name: 7, step: 1 })?;
    let mut history = History::empty();
    assert!(matches!(
        writer
            .inner()
            .file()
            .read_key_ref(&KeyRef::<History>::new(7), &mut history),
        Err(Error::InvalidFormatSpec(
            "the block is placed in the append log, not in keyed storage"
        ))
    ));
    Ok(())
}

#[test]
fn a_reference_to_a_block_outside_the_format_is_refused() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("plain.varlit");
    let mut writer = plain::Plain::create_writer(&path)?;
    let info = writer.push_event(&plain::event(1))?;
    writer.sync()?;
    let mut scratch = Vec::new();
    let mut note = Note::empty();
    // `Note` is a block of `Refs`; `Plain` declares none with its id.
    assert!(matches!(
        writer.inner().file().read_record_ref(
            &RecordRef::<Note>::from_parts(info.record_offset, info.sequence),
            &mut scratch,
            &mut note
        ),
        Err(Error::UnregisteredBlock(4))
    ));
    Ok(())
}

#[test]
fn a_rewrite_of_an_append_log_file_leaves_old_references_dangling() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("plain.varlit");
    let mut writer = plain::Plain::create_writer(&path)?;
    assert_eq!(writer.inner().spec().log_storage(), LogStorage::Linear);
    let refs: Vec<RecordRef<plain::Event>> = (0..4)
        .map(|step| {
            Ok(RecordRef::from_append(
                &writer.push_event(&plain::event(step))?,
            ))
        })
        .collect::<Result<_>>()?;
    writer.sync()?;
    let mut scratch = Vec::new();
    let mut got = plain::Event::empty();
    for (step, reference) in refs.iter().enumerate() {
        writer
            .inner()
            .file()
            .read_record_ref(reference, &mut scratch, &mut got)?;
        assert_eq!(got, plain::event(step as u64));
    }
    // A replacement that keeps the record's sequence keeps the reference:
    // it names the record, which now holds the new value.
    writer.replace_event(
        1,
        &plain::Event {
            step: 100,
            body: plain::event(1).body,
        },
    )?;
    writer.sync()?;
    writer
        .inner()
        .file()
        .read_record_ref(&refs[1], &mut scratch, &mut got)?;
    assert_eq!(got.step, 100);
    // A rewrite gives the record a new sequence, at the same offset since
    // the size is the same, and the old reference no longer names it.
    writer.inner_mut().replace_rewrite(
        1,
        &plain::Event {
            step: 200,
            body: plain::event(1).body,
        },
    )?;
    writer.sync()?;
    let file = writer.inner().file();
    let entry = file.record_entry_at(refs[1].offset())?;
    assert_eq!(entry.block_id(), plain::Event::ID);
    assert_ne!(entry.sequence(), refs[1].sequence());
    assert!(matches!(
        file.read_record_ref(&refs[1], &mut scratch, &mut got),
        Err(Error::DanglingReference { block_id: 2 })
    ));
    let fresh = RecordRef::<plain::Event>::from_parts(entry.record_offset(), entry.sequence());
    file.read_record_ref(&fresh, &mut scratch, &mut got)?;
    assert_eq!(got.step, 200);
    // The records the rewrite did not replace kept their offsets and
    // sequences here, so their references still resolve.
    for step in [0, 2, 3] {
        file.read_record_ref(&refs[step], &mut scratch, &mut got)?;
        assert_eq!(got, plain::event(step as u64), "step {step}");
    }
    // A range checks its ends, and holds what is between them now.
    let range = RecordRange::new(refs[0], refs[3])?;
    assert_eq!(
        range_steps(file, &range, 3, |event| event.step)?,
        vec![0, 200, 2, 3]
    );
    let range = RecordRange::new(refs[1], refs[3])?;
    let mut out = vec![plain::Event::empty(); 2];
    let mut payload = Vec::new();
    assert!(matches!(
        file.read_record_range(&range, None, &mut payload, &mut out),
        Err(Error::DanglingReference { block_id: 2 })
    ));
    Ok(())
}

#[test]
fn a_matrix_reference_reads_its_region() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("grid.varlit");
    let mut writer = Grid::spec().create_writer_with_dims(
        &path,
        MatrixDimensions::from_pairs([("scan", 8), ("ch", 4)]),
    )?;
    for scan in 0..8 {
        for ch in 0..4 {
            let key = MatrixKey::new(scan, ch);
            writer.write_matrix_cell(
                key,
                &Cell {
                    value: scan * 10 + ch,
                },
            )?;
            writer.commit_matrix_cell::<Cell>(key)?;
        }
    }
    let cells = MatrixRef::<Cell>::new(MatrixRegion::new(2..5, 1..3));
    writer.push(&Pointer { cells })?;
    writer.sync()?;
    drop(writer);

    let reader = Grid::spec().open_reader(&path)?;
    let mut pointers = vec![Pointer::empty(); 1];
    let mut payload = Vec::new();
    let page = reader.blocks::<Pointer>(&mut payload, &mut pointers)?;
    assert_eq!(page.filled, 1);
    assert_eq!(pointers[0].cells, cells);
    let mut out = vec![Cell::empty(); 4];
    let mut seen = Vec::new();
    let mut from = None;
    loop {
        let page = reader.read_matrix_ref(&pointers[0].cells, from, &mut out)?;
        seen.extend(out[..page.filled].iter().map(|cell| cell.value));
        match page.next {
            Some(next) => from = Some(next),
            None => break,
        }
    }
    assert_eq!(seen, vec![21, 22, 31, 32, 41, 42]);

    let outside = MatrixRef::<Cell>::new(MatrixRegion::new(6..9, 0..1));
    assert!(matches!(
        reader.read_matrix_ref(&outside, None, &mut out),
        Err(Error::MatrixKeyOutOfBounds { .. })
    ));
    assert!(matches!(
        reader.read_matrix_ref(&MatrixRef::<Cell>::empty(), None, &mut out),
        Err(Error::MatrixKeyOutOfBounds { .. })
    ));
    let other = MatrixRef::<Cell>::new(MatrixRegion::new(0..8, 0..4));
    let page = reader.read_matrix_ref(&other, None, &mut out)?;
    assert!(matches!(
        reader.read_matrix_ref(&cells, page.next, &mut out),
        Err(Error::InvalidFollowCursor(_))
    ));
    Ok(())
}

#[test]
fn references_carry_their_target_in_the_schema() {
    // The identity names the target block, so a reference to another
    // block is another field type.
    assert_ne!(
        <RecordRef<Event> as VarlitEncode>::SCHEMA_ID,
        <RecordRef<Note> as VarlitEncode>::SCHEMA_ID
    );
    assert_ne!(
        <RecordRef<Event> as VarlitEncode>::SCHEMA_ID,
        <RecordRange<Event> as VarlitEncode>::SCHEMA_ID
    );
    assert_ne!(
        <KeyRef<Index> as VarlitEncode>::SCHEMA_ID,
        <KeyRef<History> as VarlitEncode>::SCHEMA_ID
    );
    for id in [
        <RecordRef<Event> as VarlitEncode>::SCHEMA_ID,
        <RecordRange<Event> as VarlitDecode>::SCHEMA_ID,
        <KeyRef<Index> as VarlitDecode>::SCHEMA_ID,
        <MatrixRef<Cell> as VarlitEncode>::SCHEMA_ID,
    ] {
        assert_ne!(id, 0);
    }
    assert_eq!(
        <RecordRef<Event> as VarlitEncode>::WIRE_TYPE,
        WireType::Bytes
    );
}

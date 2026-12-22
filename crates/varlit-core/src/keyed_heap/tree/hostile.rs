// Unit tests over pages no writer wrote.

// Included by `tree.rs`, whose module it shares.

#[cfg(test)]
mod hostile {
    //! Pages no writer wrote, with checksums that hold: every walk over
    //! them ends, in an error where the pages make no tree.

    use super::*;
    use crate::matrix_tiles::RecordKind;
    use crate::matrix_tiles::store::TileStore;
    use crate::matrix_tiles::store::memory::MemStore;

    /// The file as it is, with no ring over it.
    struct Plain;

    impl super::super::lookup::View for Plain {
        fn read(&mut self, source: &dyn TileSource, at: u64, buf: &mut [u8]) -> Result<()> {
            source.read_at(at, buf)
        }
    }

    const PAGE: u64 = NODE_BYTES as u64;

    /// A store with `pages` zeroed pages, and the offset of the first.
    fn pages(pages: u64) -> (MemStore, u64) {
        let mut store = MemStore::new();
        let base = store
            .append_zeroed(RecordKind::KeyedMeta, &[], pages * PAGE)
            .unwrap();
        (store, base)
    }

    fn put_overflow(store: &mut MemStore, at: u64, used: u64, next: u64) {
        let mut page = [0u8; NODE_BYTES];
        page[16..20].copy_from_slice(OVERFLOW_MAGIC);
        page[20..22].copy_from_slice(&u16::try_from(used).unwrap().to_le_bytes());
        page[24..32].copy_from_slice(&next.to_le_bytes());
        seal(&mut page, at, false);
        store.write_at(at, &page).unwrap();
    }

    /// A tree page of `kind` whose `count` cells all name `child`.
    fn put_node(store: &mut MemStore, at: u64, kind: node::Kind, count: usize, child: u64) {
        let mut page = [0u8; NODE_BYTES];
        let mut scratch = [0u8; NODE_BYTES];
        node::init(&mut page, kind);
        for index in 0..count {
            let mut cell = [0u8; 11];
            cell[..8].copy_from_slice(&child.to_le_bytes());
            cell[9] = 1;
            cell[10] = u8::try_from(index).unwrap();
            assert!(node::insert(&mut page, index, &cell, &mut scratch).unwrap());
        }
        seal(&mut page, at, false);
        store.write_at(at, &page).unwrap();
    }

    #[test]
    fn an_overflow_chain_that_loops_ends_in_an_error() {
        let (mut store, base) = pages(4);
        put_overflow(&mut store, base, OVERFLOW_DATA, base);
        let mut view = Plain;
        let mut ctx = Ctx::new(&mut view, &store, false);
        // A range the file holds is read, round the loop, and ends.
        let mut short = vec![0u8; 3 * NODE_BYTES];
        read_overflow(&mut ctx, base, UNCHECKED, 0, &mut short).unwrap();
        // A range longer than the file is refused before a page is read.
        let mut long = vec![0u8; 2 << 20];
        assert!(read_overflow(&mut ctx, base, UNCHECKED, 0, &mut long).is_err());
        assert!(read_overflow(&mut ctx, base, UNCHECKED, u64::MAX - 8, &mut short).is_err());
        assert!(read_overflow(&mut ctx, base, UNCHECKED, 1 << 40, &mut short[..16]).is_err());
    }

    #[test]
    fn a_short_page_inside_an_overflow_chain_is_refused() {
        let (mut store, base) = pages(4);
        put_overflow(&mut store, base, 100, base);
        let mut view = Plain;
        let mut ctx = Ctx::new(&mut view, &store, false);
        let mut buf = vec![0u8; 100];
        read_overflow(&mut ctx, base, UNCHECKED, 0, &mut buf).unwrap();
        let mut more = vec![0u8; 101];
        assert!(read_overflow(&mut ctx, base, UNCHECKED, 0, &mut more).is_err());
        assert!(read_overflow(&mut ctx, base, UNCHECKED, 5000, &mut buf).is_err());
    }

    /// A leaf cell at `at` whose record of `value_len` bytes (no key)
    /// keeps `local` bytes of zeroes in the page returned and the rest in
    /// the chain from `overflow`.
    fn held_cell(at: u64, local: usize, value_len: u64, overflow: u64) -> ([u8; NODE_BYTES], Body) {
        let body = Body {
            child: 0,
            key: KeyLoc {
                at: at + 64,
                local: local as u64,
                len: 0,
                overflow,
                bound: UNCHECKED,
            },
            value_len,
        };
        ([0u8; NODE_BYTES], body)
    }

    /// A value read in parts walks its chain once, whatever the parts: a
    /// walk resumed inside a page, at a page's end and past a page.
    #[test]
    fn a_chain_walk_keeps_its_place_between_reads() {
        let (mut store, base) = pages(4);
        for index in 0..3u64 {
            let at = base + index * PAGE;
            let (used, next) = if index == 2 {
                (500, NO_PAGE)
            } else {
                (OVERFLOW_DATA, at + PAGE)
            };
            put_overflow(&mut store, at, used, next);
            let fill = [u8::try_from(index + 1).unwrap(); NODE_BYTES - OVERFLOW_AT];
            store
                .write_at(at + OVERFLOW_AT as u64, &fill[..used as usize])
                .unwrap();
            let mut page = [0u8; NODE_BYTES];
            store.read_at(at, &mut page).unwrap();
            seal(&mut page, at, false);
            store.write_at(at, &page).unwrap();
        }
        let total = 2 * OVERFLOW_DATA + 500;
        let expected: Vec<u8> = (0..total)
            .map(|at| u8::try_from(at / OVERFLOW_DATA + 1).unwrap())
            .collect();
        let data = OVERFLOW_DATA as usize;
        for step in [1, 7, data - 1, data, data + 1, 2 * data, 3 * data] {
            for start in [0, 1, data - 1, data, data + 1, 2 * data + 499] {
                let mut view = Plain;
                let mut ctx = Ctx::new(&mut view, &store, false);
                let mut chain = Chain::new(base, UNCHECKED, true);
                let mut held = [0u8; NODE_BYTES];
                let mut at = start;
                let mut buf = vec![0u8; step];
                while at < expected.len() {
                    let n = step.min(expected.len() - at);
                    chain
                        .read(&mut ctx, at as u64, &mut buf[..n], &mut held)
                        .unwrap();
                    assert!(
                        buf[..n] == expected[at..at + n],
                        "{start} by {step} at {at}"
                    );
                    at += n;
                }
                // Past the chain's end, and back before the walk's place.
                assert!(
                    chain
                        .read(&mut ctx, total, &mut buf[..1], &mut held)
                        .is_err()
                );
                if start >= data && step >= data {
                    assert!(chain.read(&mut ctx, 0, &mut buf[..1], &mut held).is_err());
                }
            }
        }
        // The same bytes as a value in parts, from the cell that heads it.
        let (page, body) = held_cell(base, 0, total, base);
        let mut view = Plain;
        let mut ctx = Ctx::new(&mut view, &store, false);
        let mut out = Vec::new();
        let mut buf = [0u8; 1000];
        value_parts(
            &mut ctx,
            &page,
            base,
            &body,
            5,
            &mut buf,
            &mut |len, at, part| {
                assert_eq!((len, at), (total, 5 + out.len() as u64));
                out.extend_from_slice(part);
                Ok(true)
            },
        )
        .unwrap();
        assert!(out == expected[5..]);
    }

    /// A value read in parts over a chain that loops, or whose pages end
    /// before the value does, ends in an error: after no more pages than
    /// the value has, and also when the damage is in a page before the
    /// part asked for.
    #[test]
    fn a_value_in_parts_over_a_damaged_chain_ends_in_an_error() {
        let (mut store, base) = pages(4);
        put_overflow(&mut store, base, OVERFLOW_DATA, base);
        let mut buf = [0u8; 3000];
        let mut read = |store: &MemStore, value_len: u64, from: u64| -> Result<u64> {
            let (page, body) = held_cell(base, 0, value_len, base);
            let mut view = Plain;
            let mut ctx = Ctx::new(&mut view, store, false);
            let mut parts = 0u64;
            value_parts(
                &mut ctx,
                &page,
                base,
                &body,
                from,
                &mut buf,
                &mut |_, _, _| {
                    parts += 1;
                    Ok(true)
                },
            )?;
            Ok(parts)
        };
        // A loop is as many full pages as the value asks for, while the
        // file could hold the value.
        assert_eq!(read(&store, 2 * OVERFLOW_DATA, 0).unwrap(), 3);
        assert!(read(&store, 2 << 20, 0).is_err());
        assert!(read(&store, 2 << 20, (2 << 20) - 1).is_err());
        assert!(read(&store, u64::MAX, u64::MAX - 1).is_err());
        // A page that is not full before the value's end, read or passed.
        put_overflow(&mut store, base, 100, base + PAGE);
        put_overflow(&mut store, base + PAGE, OVERFLOW_DATA, NO_PAGE);
        assert_eq!(read(&store, 100, 0).unwrap(), 1);
        assert!(read(&store, 101, 0).is_err());
        assert!(read(&store, 5000, 4500).is_err());
        // A chain that ends before the value does.
        put_overflow(&mut store, base, OVERFLOW_DATA, NO_PAGE);
        assert!(read(&store, OVERFLOW_DATA + 1, 0).is_err());
        assert!(read(&store, OVERFLOW_DATA + 1, OVERFLOW_DATA).is_err());
        // A page before the part whose checksum does not hold is refused
        // by a view that checks whole pages, as the handles' views do.
        put_overflow(&mut store, base, OVERFLOW_DATA, base + PAGE);
        let mut damaged = [0u8; 1];
        store.read_at(base + 2000, &mut damaged).unwrap();
        store.write_at(base + 2000, &[damaged[0] ^ 1]).unwrap();
        struct Checked;
        impl super::super::lookup::View for Checked {
            fn read(&mut self, source: &dyn TileSource, at: u64, buf: &mut [u8]) -> Result<()> {
                source.read_at(at, buf)?;
                if buf.len() == NODE_BYTES {
                    check(buf, at, false)?;
                }
                Ok(())
            }
        }
        let (page, body) = held_cell(base, 0, OVERFLOW_DATA + 10, base);
        let mut view = Checked;
        let mut ctx = Ctx::new(&mut view, &store, false);
        let last = value_parts(
            &mut ctx,
            &page,
            base,
            &body,
            OVERFLOW_DATA,
            &mut buf,
            &mut |_, _, _| Ok(true),
        );
        assert!(last.is_err());
    }

    /// Interior pages that share one child make a "tree" with far more
    /// leaves than the file has pages; each leaf is empty, so the visitor
    /// is never asked whether to stop.
    #[test]
    fn a_scan_of_pages_that_share_children_ends_in_an_error() {
        let (mut store, base) = pages(3);
        let (root, inner, leaf) = (base, base + PAGE, base + 2 * PAGE);
        // The same three pages as a tree of one leaf are scanned to the end.
        put_node(&mut store, root, node::Kind::Interior, 1, inner);
        put_node(&mut store, inner, node::Kind::Interior, 1, leaf);
        put_node(&mut store, leaf, node::Kind::Leaf, 0, 0);
        {
            let mut view = Plain;
            let mut ctx = Ctx::new(&mut view, &store, false);
            let mut page = [0u8; NODE_BYTES];
            let cursor = seek(&mut ctx, (root, 3), None, &mut page).unwrap();
            scan(&mut ctx, cursor, &mut page, &mut |_, _, _, _| Ok(true)).unwrap();
        }
        put_node(&mut store, root, node::Kind::Interior, 100, inner);
        put_node(&mut store, inner, node::Kind::Interior, 100, leaf);
        put_node(&mut store, leaf, node::Kind::Leaf, 0, 0);
        let mut view = Plain;
        let mut ctx = Ctx::new(&mut view, &store, false);
        let mut page = [0u8; NODE_BYTES];
        let cursor = seek(&mut ctx, (root, 3), None, &mut page).unwrap();
        let mut entered = 0u64;
        let result = scan(&mut ctx, cursor, &mut page, &mut |_, _, _, _| {
            entered += 1;
            Ok(true)
        });
        assert!(result.is_err());
        assert_eq!(entered, 0);
    }

    /// An interior page that is its own child at every level.
    #[test]
    fn a_scan_of_a_page_that_is_its_own_child_ends_in_an_error() {
        let (mut store, base) = pages(2);
        put_node(&mut store, base, node::Kind::Interior, 100, base);
        let mut view = Plain;
        let mut ctx = Ctx::new(&mut view, &store, false);
        let mut page = [0u8; NODE_BYTES];
        assert!(seek(&mut ctx, (base, MAX_HEIGHT as u64), None, &mut page).is_err());
    }

    #[test]
    fn scan_fuel_is_the_pages_of_the_file() {
        assert_eq!(scan_fuel(0), 0);
        assert_eq!(scan_fuel(PAGE - 1), 0);
        assert_eq!(scan_fuel(3 * PAGE + 5), 3);
        let mut fuel = 2;
        take_leaf(&mut fuel).unwrap();
        take_leaf(&mut fuel).unwrap();
        assert!(take_leaf(&mut fuel).is_none());
        assert_eq!(chain_pages(0), 0);
        assert_eq!(chain_pages(1), 1);
        assert_eq!(chain_pages(OVERFLOW_DATA), 1);
        assert_eq!(chain_pages(OVERFLOW_DATA + 1), 2);
    }
}

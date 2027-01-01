// The page-reusing writer behind MatrixWriter.

// Included by `experimental_matrix.rs`, whose module it shares.

impl ReuseWriter {
    fn next(&self) -> Result<u64> {
        self.head
            .generation
            .checked_add(1)
            .filter(|next| *next < u64::MAX)
            .ok_or_else(|| invalid("generation exhausted"))
    }
    fn flush_page(&mut self, id: u64, c: &mut OpenPage) -> Result<()> {
        if !c.dirty {
            return Ok(());
        }
        let generation = self.next()?;
        let at = self.geometry.stage_at(id)?;
        self.log_page(id, c)?;
        write_at(&self.stage, add(at, SLOT_HEADER)?, &c.bytes)?;
        write_at(&self.stage, at, &slot_header(id, generation, &c.bytes))?;
        c.logged = true;
        c.dirty = false;
        Ok(())
    }
    fn log_page(&mut self, id: u64, c: &mut OpenPage) -> Result<()> {
        if !c.logged {
            let (target, original) = c
                .target
                .ok_or_else(|| invalid("unlogged page lacks original header"))?;
            let mut entry = [0; crate::width::small(JOURNAL_ENTRY)];
            put(&mut entry, 0, id);
            put(&mut entry, 8, target);
            entry[16..80].copy_from_slice(&original);
            seal(&mut entry);
            write_at(
                &self.journal,
                add(PAGE, mul(self.count, JOURNAL_ENTRY)?)?,
                &entry,
            )?;
            self.count = add(self.count, 1)?;
        }
        c.logged = true;
        Ok(())
    }
    fn flush_pages(&mut self) -> Result<()> {
        self.flush_bitmap_window()?;
        for hot in &mut self.hot {
            if let Some((id, page)) = hot.take() {
                self.pages.insert(id, page);
            }
        }
        if !self.pages.values().any(|c| c.dirty) {
            return Ok(());
        }
        let mut pages = std::mem::take(&mut self.pages);
        let result = (|| {
            // Contiguous dirty pages share a stage write. The primary retains
            // per-page publication/retirement headers for independent reuse.
            let per_run = self.geometry.stage_bytes / self.geometry.stride;
            let mut buffer = alloc(mul(per_run, self.geometry.stride)?)?;
            let mut first = 0;
            let mut count = 0;
            for (&id, c) in &mut pages {
                if !c.dirty {
                    continue;
                }
                if count > 0 && (id != first + count || count == per_run) {
                    write_at(
                        &self.stage,
                        self.geometry.stage_at(first)?,
                        &buffer[..crate::width::index(count * self.geometry.stride)?],
                    )?;
                    count = 0;
                }
                if count == 0 {
                    first = id;
                }
                // Logging is independent from stage layout and remains one entry
                // per dirty page even if a page was evicted/reloaded repeatedly.
                self.log_page(id, c)?;
                let offset = crate::width::index(count * self.geometry.stride)?;
                buffer[offset..offset + crate::width::small(SLOT_HEADER)]
                    .copy_from_slice(&slot_header(id, self.next()?, &c.bytes));
                buffer[offset + crate::width::small(SLOT_HEADER)
                    ..offset + crate::width::index(self.geometry.stride)?]
                    .copy_from_slice(&c.bytes);
                count += 1;
                c.dirty = false;
            }
            if count > 0 {
                write_at(
                    &self.stage,
                    self.geometry.stage_at(first)?,
                    &buffer[..crate::width::index(count * self.geometry.stride)?],
                )?;
            }
            Ok(())
        })();
        self.pages = pages;
        result
    }
    /// Materialize a page without admitting it to the mutable data cache.
    fn uncached_page(&self, id: u64) -> Result<OpenPage> {
        let at = self.geometry.stage_at(id)?;
        let (bytes, logged, target) =
            if let Some((generation, crc, _)) = read_slot(&self.stage, at, id)? {
                if generation != self.next()? {
                    return Err(invalid("staging generation"));
                }
                let mut bytes = alloc(self.geometry.bytes)?;
                read_at(&self.stage, add(at, SLOT_HEADER)?, &mut bytes)?;
                if crc32fast::hash(&bytes) != crc {
                    return Err(invalid("staging checksum"));
                }
                (bytes, true, None)
            } else {
                let (bytes, target) = payload(&self.file, &self.geometry, self.head, id)?;
                (bytes, false, Some(target))
            };
        Ok(OpenPage {
            bytes,
            target,
            logged,
            dirty: false,
        })
    }
    fn flush_bitmap_window(&mut self) -> Result<()> {
        let Some(window) = self.bitmap_window.as_ref() else {
            return Ok(());
        };
        if !window.dirty {
            return Ok(());
        }
        let poisoned = self.poisoned;
        self.poisoned = true;
        let id = window.page;
        let mut page = self.uncached_page(id)?;
        let window = self.bitmap_window.as_ref().unwrap();
        page.bytes[window.start..window.start + window.bytes.len()].copy_from_slice(&window.bytes);
        page.dirty = true;
        self.flush_page(id, &mut page)?;
        self.bitmap_window.as_mut().unwrap().dirty = false;
        self.poisoned = poisoned;
        Ok(())
    }
    fn update_bitmap(&mut self, id: u64, local: usize, bit: u8, present: bool) -> Result<()> {
        if self.geometry.cache_capacity > 1 {
            let page = self.load(id)?;
            let old = page.bytes[local];
            let new = if present { old | bit } else { old & !bit };
            page.bytes[local] = new;
            page.dirty |= old != new;
            return Ok(());
        }
        let start = local / BITMAP_WINDOW * BITMAP_WINDOW;
        if !self
            .bitmap_window
            .as_ref()
            .is_some_and(|w| w.page == id && w.start == start)
        {
            self.flush_bitmap_window()?;
            let poisoned = self.poisoned;
            self.poisoned = true;
            let page = self.uncached_page(id)?;
            let mut bytes = match self.bitmap_window.take() {
                Some(w) => w.bytes,
                None => alloc(BITMAP_WINDOW as u64)?,
            };
            bytes.copy_from_slice(&page.bytes[start..start + BITMAP_WINDOW]);
            self.bitmap_window = Some(BitmapWindow {
                page: id,
                start,
                bytes,
                dirty: false,
            });
            self.poisoned = poisoned;
        }
        let window = self.bitmap_window.as_mut().unwrap();
        let old = window.bytes[local - start];
        let new = if present { old | bit } else { old & !bit };
        window.bytes[local - start] = new;
        window.dirty |= old != new;
        Ok(())
    }
    fn load(&mut self, id: u64) -> Result<&mut OpenPage> {
        if self.poisoned {
            return Err(MatrixReuseError::Poisoned);
        }
        // A sequential cell stream alternates between its data and bitmap page.
        // Keep those two owner-local pages directly accessible, avoiding tree
        // lookups for every cell. Both count toward the same bounded cache.
        if let Some(index) = self
            .hot
            .iter()
            .position(|p| p.as_ref().is_some_and(|p| p.0 == id))
        {
            self.hot_last = index;
            return Ok(&mut self.hot[index].as_mut().unwrap().1);
        }
        let index = self
            .hot
            .iter()
            .position(Option::is_none)
            .unwrap_or(1 - self.hot_last);
        if let Some((old_id, page)) = self.hot[index].take() {
            self.pages.insert(old_id, page);
        }
        let page = if let Some(page) = self.pages.remove(&id) {
            page
        } else {
            self.poisoned = true;
            let count = self.pages.len() + self.hot.iter().filter(|p| p.is_some()).count();
            if count as u64 >= self.geometry.cache_capacity {
                let old_id = self.eviction.pop_front().unwrap();
                let mut old = if let Some(page) = self.pages.remove(&old_id) {
                    page
                } else {
                    let old_index = self
                        .hot
                        .iter()
                        .position(|p| p.as_ref().is_some_and(|p| p.0 == old_id))
                        .unwrap();
                    self.hot[old_index].take().unwrap().1
                };
                self.flush_page(old_id, &mut old)?;
            }
            let page = self.uncached_page(id)?;
            self.eviction.push_back(id);
            self.poisoned = false;
            page
        };
        self.hot[index] = Some((id, page));
        self.hot_last = index;
        Ok(&mut self.hot[index].as_mut().unwrap().1)
    }
    fn put<T: VarlitMatrixBlock>(&mut self, key: MatrixKey, value: &T) -> Result<()> {
        if self.poisoned {
            return Err(MatrixReuseError::Poisoned);
        }
        let b = self.geometry.block::<T>()?.clone();
        let (chunk, cell) = self.geometry.locate(&b, key)?;
        let row_end = add(key.scan, 1)?;
        let base = mul(chunk, self.geometry.chunk_bytes)?;
        let start = add(base, add(b.slots, mul(cell, b.stride)?)?)?;
        let last = add(start, b.stride - 1)? / self.geometry.bytes;
        self.geometry.spec.read_limits.check(
            ReadLimitKey::FileLen,
            add(self.geometry.at(last, 1)?, self.geometry.stride)?,
        )?;
        let encoded = crate::codec::encode_to_vec_limited(
            value,
            T::ENDIAN.unwrap_or(self.geometry.spec.endian),
            add(b.stride, 1)?,
            "experimental matrix cell",
            false,
        )?;
        if encoded.len() as u64 != b.stride {
            return Err(invalid("cell encoding length"));
        }
        let mut offset = start;
        let mut rest = encoded.as_slice();
        while !rest.is_empty() {
            let page_bytes = self.geometry.bytes;
            let local = crate::width::index(offset % page_bytes)?;
            let take = rest.len().min(crate::width::index(page_bytes)? - local);
            let page = self.load(offset / page_bytes)?;
            if page.bytes[local..local + take] != rest[..take] {
                page.bytes[local..local + take].copy_from_slice(&rest[..take]);
                page.dirty = true;
            }
            offset += take as u64;
            rest = &rest[take..];
        }
        let bitmap = add(base, add(b.bitmap, cell / 8)?)?;
        let local = crate::width::index(bitmap % self.geometry.bytes)?;
        self.update_bitmap(bitmap / self.geometry.bytes, local, 1 << (cell % 8), true)?;
        self.rows = self.rows.max(row_end);
        Ok(())
    }
    fn delete<T: VarlitMatrixBlock>(&mut self, key: MatrixKey) -> Result<()> {
        if self.poisoned {
            return Err(MatrixReuseError::Poisoned);
        }
        let b = self.geometry.block::<T>()?.clone();
        let (chunk, cell) = self.geometry.locate(&b, key)?;
        if key.scan >= self.rows {
            return Err(MatrixReuseError::Missing);
        }
        let at = add(
            mul(chunk, self.geometry.chunk_bytes)?,
            add(b.bitmap, cell / 8)?,
        )?;
        let local = crate::width::index(at % self.geometry.bytes)?;
        self.update_bitmap(at / self.geometry.bytes, local, 1 << (cell % 8), false)?;
        Ok(())
    }
    fn entry(&self, i: u64) -> Result<(u64, u64, [u8; 64])> {
        let mut b = [0; crate::width::small(JOURNAL_ENTRY)];
        read_at(&self.journal, add(PAGE, mul(i, JOURNAL_ENTRY)?)?, &mut b)?;
        if !valid(&b) || u64_at(&b, 8) > 1 {
            return Err(invalid("recovery entry checksum or slot"));
        }
        let old: [u8; 64] = b[16..80].try_into().unwrap();
        if old.iter().any(|b| *b != 0)
            && (!valid(&old) || &old[..8] != SLOT_MAGIC || u64_at(&old, 16) != u64_at(&b, 0))
        {
            return Err(invalid("recovery original header"));
        }
        Ok((u64_at(&b, 0), u64_at(&b, 8), old))
    }
    fn reset(&mut self) -> Result<()> {
        // The complete old intent stays durable until every rollback write (or
        // the new publication) is durable. A reset never precedes that barrier.
        write_at(&self.journal, 0, &sidecar_header(self.creation_id))?;
        crate::durability::sync_all(&self.journal, self.geometry.spec.device_flush)?;
        self.journal.set_len(PAGE)?;
        self.stage.set_len(PAGE)?;
        self.count = 0;
        self.bitmap_window = None;
        for c in self.pages.values_mut() {
            c.logged = false;
            c.dirty = false;
        }
        Ok(())
    }
    fn recover(&mut self) -> Result<()> {
        let mut b = [0; crate::width::small(PAGE)];
        read_at(&self.journal, 0, &mut b)?;
        if b[..8] == *MAGIC {
            sidecar(&self.journal, self.creation_id)?;
            self.reset()?;
            return Ok(());
        }
        if &b[..8] != INTENT_MAGIC || b[8..24] != self.creation_id || !valid(&b) {
            return Err(invalid("recovery intent is corrupt; file left untouched"));
        }
        let base = u64_at(&b, 24);
        let generation = u64_at(&b, 32);
        let count = u64_at(&b, 40);
        if generation != add(base, 1)?
            || self.head.generation != base && self.head.generation != generation
            || self.journal.metadata()?.len() != add(PAGE, mul(count, JOURNAL_ENTRY)?)?
        {
            return Err(invalid("recovery intent extent or generation"));
        }
        // Validate the full journal before the first repair. No unbounded map.
        for i in 0..count {
            let (id, slot, old) = self.entry(i)?;
            self.geometry.at(id, slot)?;
            if old.iter().any(|b| *b != 0) && u64_at(&old, 8) > base {
                return Err(invalid("recovery original generation"));
            }
        }
        if self.head.generation == base {
            for i in 0..count {
                let (id, slot, old) = self.entry(i)?;
                let at = self.geometry.at(id, slot)?;
                // The journal names only the slot that was inactive at `base`.
                if at < self.file.metadata()?.len() {
                    let mut discarded = [0; crate::width::small(SLOT_HEADER)];
                    if old.iter().any(|b| *b != 0) {
                        discarded = slot_header(id, 0, &[]);
                        put(&mut discarded, 32, base);
                        seal(&mut discarded);
                    }
                    write_at(&self.file, at, &discarded)?;
                }
                let old_at = self.geometry.at(id, 1 - slot)?;
                if old_at < self.file.metadata()?.len() {
                    write_at(&self.file, old_at, &old)?;
                }
            }
        } else {
            // The head reads as published, but the barrier over it may have
            // failed: storage can still hold the one before, and a barrier
            // alone would not write it again.
            write_at(
                &self.file,
                PAGE * (1 + generation % 2),
                &head_bytes(self.head, self.creation_id),
            )?;
        }
        crate::durability::sync_all(&self.file, self.geometry.spec.device_flush)?;
        self.reset()
    }
    fn publish(&mut self) -> Result<()> {
        self.flush_pages()?;
        if self.count == 0 {
            return Ok(());
        }
        let next = self.next()?;
        let mut intent = [0; crate::width::small(PAGE)];
        intent[..8].copy_from_slice(INTENT_MAGIC);
        intent[8..24].copy_from_slice(&self.creation_id);
        put(&mut intent, 24, self.head.generation);
        put(&mut intent, 32, next);
        put(&mut intent, 40, self.count);
        seal(&mut intent);
        write_at(&self.journal, 0, &intent)?;
        crate::durability::sync_all(&self.journal, self.geometry.spec.device_flush)?;
        fault("matrix_reuse.intent_durable")?;
        let mut buffer = alloc(self.geometry.bytes)?;
        for i in 0..self.count {
            let (id, slot, old) = self.entry(i)?;
            if let Some(page) = self.pages.get(&id) {
                buffer.copy_from_slice(&page.bytes);
            } else {
                let stage_at = self.geometry.stage_at(id)?;
                let (generation, crc, _) = read_slot(&self.stage, stage_at, id)?
                    .ok_or_else(|| invalid("staging slot missing"))?;
                if generation != next {
                    return Err(invalid("staging generation"));
                }
                read_at(&self.stage, add(stage_at, SLOT_HEADER)?, &mut buffer)?;
                if crc32fast::hash(&buffer) != crc {
                    return Err(invalid("staging checksum"));
                }
            }
            let at = self.geometry.at(id, slot)?;
            // Current confirmed payload remains in the other slot. Old readers
            // that still refer to this one must fail the generation recheck.
            write_at(&self.file, add(at, SLOT_HEADER)?, &buffer)?;
            fault("matrix_reuse.payload_written")?;
            let new_header = slot_header(id, next, &buffer);
            write_at(&self.file, at, &new_header)?;
            if let Some(page) = self.pages.get_mut(&id) {
                page.target = Some((1 - slot, new_header));
            }
            fault("matrix_reuse.slot_written")?;
            // A retirement fence prevents a lost/zeroed newest header from
            // silently reviving the previous value. Its exact old bytes are
            // protected by the durable undo journal, including first allocation.
            let mut retired = if old.iter().all(|b| *b == 0) {
                slot_header(id, 0, &[])
            } else {
                old
            };
            put(&mut retired, 32, next);
            seal(&mut retired);
            let old_at = self.geometry.at(id, 1 - slot)?;
            write_at(&self.file, old_at, &retired[..40])?;
            fault("matrix_reuse.retirement_prefix")?;
            write_at(&self.file, old_at + 40, &retired[40..])?;
            fault("matrix_reuse.retirement_written")?;
        }
        crate::durability::sync_all(&self.file, self.geometry.spec.device_flush)?;
        fault("matrix_reuse.data_durable")?;
        let head = Head {
            generation: next,
            rows: self.rows,
            end: self.file.metadata()?.len(),
        };
        self.publishing = Some(next);
        let head_bytes = head_bytes(head, self.creation_id);
        let head_at = PAGE * (1 + next % 2);
        write_at(&self.file, head_at, &head_bytes[..64])?;
        fault("matrix_reuse.head_prefix")?;
        write_at(&self.file, head_at + 64, &head_bytes[64..])?;
        fault("matrix_reuse.head_written")?;
        crate::durability::sync_all(&self.file, self.geometry.spec.device_flush)?;
        self.head = head;
        fault("matrix_reuse.head_durable")?;
        self.notify.store(next, Ordering::Release);
        self.reset()?;
        fault("matrix_reuse.reset")?;
        Ok(())
    }
}

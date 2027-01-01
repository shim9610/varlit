// Applying a batch of changes: rewriting each affected node once.

// Included by `tree.rs`, whose module it shares.

#[cfg(test)]
/// Rewrites each affected node once per batch, retaining unchanged subtrees.
pub(super) fn apply(
    file: &File,
    reader: &Reader,
    root: Root,
    updates: &BTreeMap<Vec<u8>, [u8; LATEST_LEN]>,
) -> ScratchResult<Root> {
    apply_with_limit(file, reader, root, updates.iter(), None, None)
}

#[cfg(test)]
/// [`apply`] for a reuse-format tree: pages come from, and are freed to,
/// `alloc`.
pub(super) fn apply_reusing(
    file: &File,
    reader: &Reader,
    root: Root,
    updates: &BTreeMap<Vec<u8>, [u8; LATEST_LEN]>,
    alloc: &mut PageAlloc,
) -> ScratchResult<Root> {
    apply_with_limit(file, reader, root, updates.iter(), None, Some(alloc))
}

pub(super) fn apply_with_limit<'a>(
    file: &File,
    reader: &Reader,
    root: Root,
    updates: impl ExactSizeIterator<Item = (&'a Vec<u8>, &'a [u8; LATEST_LEN])>,
    maximum: Option<u64>,
    alloc: Option<&mut PageAlloc>,
) -> ScratchResult<Root> {
    if updates.len() == 0 {
        return Ok(root);
    }
    if (reader.format == PageFormat::Reuse) != alloc.is_some() {
        return Err(corrupt("index page format and allocator disagree"));
    }
    let mut writer = Writer {
        file,
        reader,
        end: file.metadata()?.len().max(PAGE as u64),
        maximum,
        alloc,
    };
    let mut sorted = Vec::new();
    sorted.try_reserve_exact(updates.len()).map_err(oom)?;
    sorted.extend(updates);
    let updates = sorted;
    let height = if root.offset == 0 {
        0
    } else {
        reader.node(root)?.height
    };
    let mut branches = writer.update(root, height, &updates)?;
    let mut level = height;
    while branches.len() > 1 {
        level = level
            .checked_add(1)
            .filter(|h| *h <= 31)
            .ok_or_else(|| corrupt("index height exhausted"))?;
        branches = writer.nodes(level, branches)?;
    }
    Ok(branches[0].child())
}

struct Writer<'a> {
    file: &'a File,
    reader: &'a Reader,
    end: u64,
    maximum: Option<u64>,
    alloc: Option<&'a mut PageAlloc>,
}

impl Writer<'_> {
    fn append(&mut self, bytes: &[u8]) -> ScratchResult<u64> {
        let start = self.end;
        self.end = start
            .checked_add(bytes.len() as u64)
            .ok_or_else(|| corrupt("index file size overflow"))?;
        crate::spill_file::check_extent(self.maximum, self.end)?;
        write_at(self.file, start, bytes)?;
        Ok(start)
    }
    fn key(&mut self, bytes: &[u8]) -> ScratchResult<Key> {
        if bytes.is_empty() || bytes.len() > self.reader.max_key || bytes.len() > u32::MAX as usize
        {
            return Err(corrupt("invalid index update key"));
        }
        let mut prefix = [0; 16];
        prefix[..bytes.len().min(16)].copy_from_slice(&bytes[..bytes.len().min(16)]);
        let offset = if bytes.len() > 16 {
            let offset = self.append(bytes)?;
            self.append(&crc32fast::hash(bytes).to_le_bytes())?;
            offset
        } else {
            0
        };
        Ok(Key {
            offset,
            len: bytes.len(),
            prefix,
            decoded: None,
        })
    }
    /// Writes one page into a reusable page if the allocator has one, else
    /// at the end of the file.
    fn page(&mut self, bytes: &[u8; PAGE]) -> ScratchResult<u64> {
        if let Some(offset) = self.alloc.as_deref_mut().and_then(PageAlloc::take) {
            write_at(self.file, offset, bytes)?;
            return Ok(offset);
        }
        self.append(bytes)
    }
    fn nodes(&mut self, height: u8, entries: Vec<Entry>) -> ScratchResult<Vec<Entry>> {
        let format = self.reader.format;
        let birth = self.alloc.as_ref().map_or(0, |alloc| alloc.building);
        let mut output = Vec::new();
        output
            .try_reserve_exact(entries.len().div_ceil(fanout(format, height)))
            .map_err(oom)?;
        for chunk in entries.chunks(fanout(format, height)) {
            let mut bytes = [0; PAGE];
            bytes[..8].copy_from_slice(match format {
                PageFormat::Append => MAGIC,
                PageFormat::Reuse => MAGIC_REUSE,
            });
            bytes[8] = height;
            bytes[10..12].copy_from_slice(&crate::width::field16(chunk.len())?.to_le_bytes());
            bytes[20..28].copy_from_slice(&birth.to_le_bytes());
            let mut count = 0u64;
            for (entry, into) in chunk
                .iter()
                .zip(bytes[HEADER..].chunks_exact_mut(entry_size(format, height)))
            {
                into[..8].copy_from_slice(&entry.key.offset.to_le_bytes());
                into[8..12].copy_from_slice(&crate::width::field32(entry.key.len)?.to_le_bytes());
                into[12..28].copy_from_slice(&entry.key.prefix);
                let value_len = into.len() - 28;
                into[28..].copy_from_slice(&entry.value[..value_len]);
                count = count
                    .checked_add(if height == 0 { 1 } else { entry.child().count })
                    .ok_or_else(|| corrupt("index count overflow"))?;
            }
            let checksum = crc32fast::hash(&bytes);
            bytes[16..20].copy_from_slice(&checksum.to_le_bytes());
            let offset = self.page(&bytes)?;
            output.push(Entry::branch(
                chunk[0].key.clone(),
                Root {
                    offset,
                    count,
                    birth,
                },
            ));
        }
        Ok(output)
    }
    fn update(
        &mut self,
        root: Root,
        height: u8,
        updates: &[(&Vec<u8>, &[u8; LATEST_LEN])],
    ) -> ScratchResult<Vec<Entry>> {
        let node = if root.offset == 0 {
            None
        } else {
            Some(self.reader.node(root)?)
        };
        if node.as_ref().is_some_and(|n| n.height != height) {
            return Err(corrupt("index height mismatch"));
        }
        let entries = node.as_ref().map_or(&[][..], |n| n.entries.as_slice());
        let packed = node.as_ref().map_or(&[][..], |n| n.key_bytes.as_slice());
        let mut output = Vec::new();
        output
            .try_reserve(entries.len().saturating_add(updates.len()))
            .map_err(oom)?;
        if height == 0 {
            let mut old = 0;
            for (key, value) in updates {
                while old < entries.len()
                    && self.reader.compare(&entries[old].key, key, packed)?.is_lt()
                {
                    output.push(entries[old].clone());
                    old += 1;
                }
                let stored_key = if old < entries.len()
                    && self.reader.compare(&entries[old].key, key, packed)?.is_eq()
                {
                    let k = entries[old].key.clone();
                    old += 1;
                    k
                } else {
                    self.key(key)?
                };
                output.push(Entry {
                    key: stored_key,
                    value: **value,
                });
            }
            output.extend_from_slice(&entries[old..]);
        } else {
            let mut consumed = 0;
            for (i, entry) in entries.iter().enumerate() {
                let begin = consumed;
                while consumed < updates.len()
                    && (i + 1 == entries.len()
                        || self
                            .reader
                            .compare(&entries[i + 1].key, updates[consumed].0, packed)?
                            .is_gt())
                {
                    consumed += 1;
                }
                if begin == consumed {
                    output.push(entry.clone());
                } else {
                    let children =
                        self.update(entry.child(), height - 1, &updates[begin..consumed])?;
                    output.try_reserve(children.len()).map_err(oom)?;
                    output.extend(children);
                }
            }
            if consumed != updates.len() {
                return Err(corrupt("unapplied index updates"));
            }
        }
        // The node is rewritten whole, so its page is free once this batch's
        // root replaces the one that reached it.
        if root.offset != 0
            && let Some(alloc) = self.alloc.as_deref_mut()
        {
            alloc.free(root.offset, root.birth)?;
        }
        self.nodes(height, output)
    }
}

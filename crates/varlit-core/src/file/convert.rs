// Copying a stream file into a native file.

// Included by `file.rs`, whose module it shares.

/// What [`VarlitFile::convert_from_stream`] copied.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ConvertReport {
    /// User block records copied.
    pub records: u64,
    /// Delete records (tombstones) copied.
    pub tombstones: u64,
    /// Stream-only internal records left out: sync markers and the creation
    /// nonce. The new file writes its own.
    pub skipped: u64,
}

/// Records copied between two commits of the new file.
const CONVERT_COMMIT_RECORDS: u64 = 16_384;
/// Logical bytes copied between two commits of the new file.
const CONVERT_COMMIT_BYTES: u64 = 4 << 20;

impl VarlitFile {
    /// Copies the confirmed records of a stream file into a new native file.
    ///
    /// `source` is read through a stream reader of `source_spec`: every
    /// record up to the confirmed end, in order. `target` is created with
    /// `target_spec` and must not exist. The target format must declare every
    /// block of the source with the same id, version, kind, keyedness, codec
    /// fingerprint and resolved byte order; it may change the commit policy,
    /// integrity, compression and limits. Use a `transaction_marker` policy
    /// to keep what the stream's sync markers gave readers: a reader of the
    /// new file sees whole commits only.
    ///
    /// Each record's logical bytes are read into `payload` and appended
    /// through the target's write path, so compression and chunking follow
    /// the target format. Sync markers and the creation nonce are left out.
    /// The new file is committed every 16,384 records or 4 MiB, and made
    /// durable at the end (`commit_durable`, or `sync` without commit
    /// markers). If the copy fails, the target is left behind incomplete;
    /// remove it and convert again.
    ///
    /// Refused: a target with `keyed_offset_chain` when the source holds
    /// keyed records or tombstones (the stream file stores no links to copy),
    /// a target that places a source keyed block in keyed storage, and any
    /// record of a block the source format does not declare.
    pub fn convert_from_stream(
        source_spec: FormatSpec,
        source: impl AsRef<Path>,
        target_spec: FormatSpec,
        target: impl AsRef<Path>,
        payload: &mut Vec<u8>,
    ) -> Result<ConvertReport> {
        // The one supported use left: reading a file to convert it.
        #[allow(deprecated)]
        let reader =
            crate::VarlitStreamReader::open(source_spec, source, crate::StreamOptions::default())?;
        let source_spec = reader.spec();
        check_convert_blocks(source_spec, target_spec)?;
        // Payloads are copied as they are, so the target keeps the source's
        // positional rule (`crate::format::PositionalRule`) and its marker.
        let mut target = Self::create_new(
            target_spec.with_legacy_positional(source_spec.legacy_positional()),
            target,
        )?;
        let snapshot = reader.confirmed_snapshot();
        let mut scanner =
            NativeStreamScanner::from_snapshot_framing_only(source_spec, snapshot.clone())?;
        let marked = target_spec.commit_policy.is_transaction_marker();
        let mut report = ConvertReport::default();
        let (mut pending_records, mut pending_bytes) = (0u64, 0u64);
        while let Some(entry) = scanner.next_entry()? {
            match entry.block_id {
                crate::sync_marker::SYNC_BLOCK_ID | CREATION_NONCE_BLOCK_ID => {
                    report.skipped += 1;
                    continue;
                }
                TOMBSTONE_BLOCK_ID => {
                    if target_spec.index_policy.keyed_offset_chain {
                        return Err(Error::KeyedChainRequiresKeyedApi {
                            block_id: TOMBSTONE_BLOCK_ID,
                        });
                    }
                    entry.read_logical_payload_snapshot_into(source_spec, snapshot, payload)?;
                    target.check_write()?;
                    target.ensure_write()?.write_record_with_prev_key(
                        TOMBSTONE_BLOCK_ID,
                        entry.block_version,
                        RECORD_FLAG_INTERNAL,
                        0,
                        payload,
                        None,
                    )?;
                    report.tombstones += 1;
                }
                id => {
                    let block = source_spec.block(id).ok_or(Error::UnregisteredBlock(id))?;
                    if block.version != entry.block_version {
                        return Err(Error::BlockVersionMismatch {
                            block_id: id,
                            expected: block.version,
                            actual: entry.block_version,
                        });
                    }
                    let keyed = block_identity(source_spec, id).is_some_and(|i| i.is_keyed());
                    if keyed && target_spec.index_policy.keyed_offset_chain {
                        return Err(Error::KeyedChainRequiresKeyedApi { block_id: id });
                    }
                    if keyed && target_spec.keyed_block_in_place(id) {
                        return Err(Error::KeyedStorageRequiresPut { block_id: id });
                    }
                    entry.read_logical_payload_snapshot_into(source_spec, snapshot, payload)?;
                    target.append_logical_record(id, block.version, block.kind, payload)?;
                    report.records += 1;
                }
            }
            pending_records += 1;
            pending_bytes = pending_bytes.saturating_add(payload.len() as u64);
            if pending_records >= CONVERT_COMMIT_RECORDS || pending_bytes >= CONVERT_COMMIT_BYTES {
                if marked {
                    target.commit()?;
                } else {
                    target.flush()?;
                }
                (pending_records, pending_bytes) = (0, 0);
            }
        }
        if marked {
            target.commit_durable()?;
        } else {
            target.sync()?;
        }
        target.close()?;
        Ok(report)
    }

    /// Appends one record whose logical bytes are already encoded, through
    /// the same path a typed push takes after encoding.
    fn append_logical_record(
        &mut self,
        block_id: u32,
        block_version: u16,
        kind: BlockKind,
        logical: &[u8],
    ) -> Result<AppendInfo> {
        self.check_write()?;
        let len =
            u64::try_from(logical.len()).map_err(|_| Error::LengthOverflow { value: u64::MAX })?;
        self.spec
            .read_limits
            .check(ReadLimitKey::LogicalPayloadLen, len)?;
        let room = if kind == BlockKind::Variable {
            record_chunks::plain_prefix_room(
                self.spec
                    .read_limits
                    .require(ReadLimitKey::LogicalPayloadLen)?
                    .unwrap_or(u64::MAX),
            )
            .unwrap_or(0)
        } else {
            0
        };
        // The writer's own buffer, taken and put back on every path.
        let mut buffer = std::mem::take(&mut self.record_buffer);
        let result = (|| {
            keep_room(&mut buffer, room)?;
            buffer
                .try_reserve(logical.len())
                .map_err(|_| Error::AllocationFailed {
                    resource: "record payload",
                    requested: len,
                })?;
            buffer.extend_from_slice(logical);
            self.ensure_write()?.write_user_record(
                block_id,
                block_version,
                kind,
                &mut buffer,
                room,
                None,
            )
        })();
        self.record_buffer = buffer;
        result
    }
}

fn block_identity(spec: FormatSpec, id: u32) -> Option<&'static crate::BlockIdentity> {
    spec.block_identities()
        .iter()
        .find(|identity| identity.id() == id)
}

/// The target must decode every source block's bytes as the source does.
fn check_convert_blocks(source: FormatSpec, target: FormatSpec) -> Result<()> {
    for block in source.blocks {
        let Some(other) = target.block(block.id) else {
            return Err(Error::InvalidFormatSpec(
                "the target format does not declare a block of the source",
            ));
        };
        if other.version != block.version || other.kind != block.kind {
            return Err(Error::InvalidFormatSpec(
                "a target block differs from the source block in version or kind",
            ));
        }
        let (a, b) = (
            block_identity(source, block.id),
            block_identity(target, block.id),
        );
        let same = match (a, b) {
            (Some(a), Some(b)) => {
                a.is_keyed() == b.is_keyed()
                    && a.fingerprint() == b.fingerprint()
                    && a.endian().unwrap_or(source.endian) == b.endian().unwrap_or(target.endian)
            }
            (None, None) => source.endian == target.endian,
            _ => false,
        };
        if !same {
            return Err(Error::InvalidFormatSpec(
                "a target block differs from the source block in keyedness, codec or byte order",
            ));
        }
    }
    Ok(())
}

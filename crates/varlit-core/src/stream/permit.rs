// Appends through the stream's mutation permit.

// Included by `stream.rs`, whose module it shares.

impl StreamMutationPermit<'_> {
    /// Publishes a prepared chunk and folds it into `written`.
    ///
    /// The summary arithmetic runs *before* the native write and the only step
    /// after publication is an infallible assignment, so `written` describes
    /// every record that reached the file on every path out of this call.
    ///
    /// `permit` is consumed: this is a mutating entry point reachable from
    /// another module, so the poison check ran for *this* chunk. See
    /// [`writer_permit`].
    pub(crate) fn append_prepared_chunk_summarized(
        &mut self,
        bytes: &[u8],
        records: &[(u32, AppendInfo)],
        written: &mut BatchAppendInfo,
    ) -> Result<()> {
        self.check()?;
        if records.is_empty() {
            return Ok(());
        }
        let byte_len =
            u64::try_from(bytes.len()).map_err(|_| Error::LengthOverflow { value: u64::MAX })?;
        // `append_prepared_chunk` requires the chunk to begin at the native
        // EOF and lands it contiguously, so this is the post-write EOF.
        let end_offset =
            self.snapshot
                .len()
                .checked_add(byte_len)
                .ok_or(Error::ResourceArithmeticOverflow {
                    resource: "file length",
                })?;
        let next = next_batch_summary(written, records, end_offset)?;
        self.append_prepared_chunk(bytes, records)?;
        *written = next;
        Ok(())
    }
    fn append_prepared(
        &mut self,
        block_id: u32,
        record: PreparedStreamRecord,
    ) -> Result<AppendInfo> {
        self.check()?;
        let info = record.info;
        self.append_prepared_chunk(&record.bytes, &[(block_id, info)])?;
        Ok(info)
    }
    /// Appends a prepared chunk at the native EOF, which is the authoritative
    /// commit point for every record it names.
    ///
    /// `permit` is consumed rather than borrowed: this method is the mutating
    /// entry point `indexed.rs` reaches for single-record puts and deletes, and
    ///  was that it performed the mutation without consulting the stream's
    /// poison flag at all. The witness cannot be produced without that check.
    /// See [`writer_permit`].
    pub(crate) fn append_prepared_chunk(
        &mut self,
        bytes: &[u8],
        records: &[(u32, AppendInfo)],
    ) -> Result<()> {
        self.check()?;
        if records.is_empty() {
            return Ok(());
        }
        let record_delta =
            u64::try_from(records.len()).map_err(|_| Error::ResourceArithmeticOverflow {
                resource: "record count",
            })?;
        let next_count = self.record_count.checked_add(record_delta).ok_or(
            Error::ResourceArithmeticOverflow {
                resource: "record count",
            },
        )?;
        let eof = self.snapshot.len();
        if records[0].1.record_offset != eof {
            return Err(Error::InvalidCanonicalEncoding(
                "prepared batch does not begin at native eof",
            ));
        }
        let byte_len =
            u64::try_from(bytes.len()).map_err(|_| Error::LengthOverflow { value: u64::MAX })?;
        let new_eof = eof
            .checked_add(byte_len)
            .ok_or(Error::ResourceArithmeticOverflow {
                resource: "file length",
            })?;
        // Not shadowed, and that is a measurement rather than an oversight.
        // Skipping this seek on the reasoning that the previous write left the
        // offset at `eof` was wrong on every append of a 200-record run, by
        // exactly 16 bytes each time: this handle is not the only writer to the
        // native file, and the other one does not move this handle's offset.
        // The records landed 16 bytes early and the file came out short.
        // Round 12, : an armed fault makes the write fail *and* its
        // rollback fail, which is the pair that poisons the writer below.
        // Nothing is written and nothing is truncated, so the file is exactly
        // what a real rolled-back write leaves behind.
        // Before the first byte: the writer never leaves a file its own
        // limits refuse to open.
        let marker = records
            .iter()
            .all(|(block_id, _)| *block_id == crate::sync_marker::SYNC_BLOCK_ID);
        crate::file::admit_stream_append_end(self.spec, marker, new_eof)?;
        let injected_rollback_failure = take_injected_append_rollback_failure();
        let write = if injected_rollback_failure {
            Err(std::io::Error::other(
                "injected native append chunk write failure",
            ))
        } else {
            crate::scalable_fault_point("append.native_chunk_write");
            // Positional and logical: an anchor the chunk reaches is written
            // around it, describing the record that spans it.
            let write = self
                .file
                .write_all_at(
                    eof,
                    bytes,
                    &mut ChunkAnchors {
                        records,
                        end: new_eof,
                        tails: &self.block_tails,
                        record_count: self.record_count,
                        spanning: None,
                    },
                )
                .map_err(crate::Error::into_io);
            crate::scalable_fault_point("append.native_chunk_write");
            write
        };
        if let Err(error) = write {
            let (truncate_result, seek_result) = if injected_rollback_failure {
                (
                    Err(std::io::Error::other(
                        "injected native append rollback truncate failure",
                    )),
                    Err(std::io::Error::other(
                        "injected native append rollback seek failure",
                    )),
                )
            } else {
                (self.file.set_len(eof), Ok(eof))
            };
            if let Some(source) = truncate_result.err().or_else(|| seek_result.err()) {
                self.poison.poison();
                return Err(Error::WriteRollbackFailed {
                    operation: "append stream record",
                    source,
                });
            }
            return Err(error.into());
        }
        // The write returned `Ok`, which is proof the file reaches `new_eof` —
        // the fact `with_len`'s `fstat` was issued to learn.
        self.snapshot = match self
            .snapshot
            .with_written_len(WrittenThrough::after_write(new_eof))
        {
            Ok(snapshot) => snapshot,
            Err(error) => {
                let truncate_result = self.file.set_len(eof);
                if let Some(source) = truncate_result.err() {
                    self.poison.poison();
                    return Err(Error::WriteRollbackFailed {
                        operation: "append stream record",
                        source,
                    });
                }
                return Err(error);
            }
        };
        if let Some(chain) = self.sync_chain.as_mut() {
            chain.extend_chunk(eof, bytes, records);
        }
        let last_sequence = records.last().expect("non-empty prepared chunk").1.sequence;
        self.sequence = last_sequence.checked_add(1);
        self.record_count = next_count;
        for (block_id, info) in records {
            set_tail(
                &mut self.block_tails,
                *block_id,
                info.record_offset,
                info.sequence,
            );
        }
        self.immediate_state.advance(records.len() as u64, byte_len);
        Ok(())
    }
}

// Scanning layout segments

// Included by `layout.rs`, whose module it shares.

/// Scans share framing and explicit work limits. Their memory charges differ:
/// counting keeps no index, and reader directories spill when their buffer fills.
trait LayoutScanSink {
    /// Segments accepted so far, which is the count both limit checks are
    /// expressed against.
    fn accepted(&self) -> usize;

    /// Charges one more segment against the read limits, returning the new
    /// index-byte total. Must not be applied unless the segment is then
    /// accepted.
    fn reserve(
        &mut self,
        spec: FormatSpec,
        descriptor: SegmentDescriptor,
        index_bytes: u64,
    ) -> Result<u64>;

    fn accept(&mut self, dispatch_index: usize, info: LayoutSegmentInfo) -> Result<()>;
}

/// Keeps nothing but the tally. What `LayoutWriter::open` needs: it discarded
/// the whole `Vec` immediately after deriving the per-name counts from it, so
/// its peak was `O(segments)` for a result that is `O(declared segment kinds)`.
struct CountSegments(usize);

impl LayoutScanSink for CountSegments {
    fn accepted(&self) -> usize {
        self.0
    }

    fn reserve(
        &mut self,
        spec: FormatSpec,
        _descriptor: SegmentDescriptor,
        index_bytes: u64,
    ) -> Result<u64> {
        spec.read_limits
            .check(ReadLimitKey::Segments, self.0 as u64 + 1)?;
        Ok(index_bytes)
    }

    fn accept(&mut self, _dispatch_index: usize, _info: LayoutSegmentInfo) -> Result<()> {
        self.0 += 1;
        Ok(())
    }
}

/// Keeps only where each segment starts and which kind it is. What
/// `LayoutReader::open` needs now: the info itself is rebuilt from the file
/// when a caller asks for it.
///
/// This replaced `RetainSegments`, which kept every `LayoutSegmentInfo` and was
/// the layout family's version of the resident record index. `CountSegments`
/// below is unchanged — the writer never wanted the infos either.
struct RetainSlots(crate::spill_rows::SpillRows<12>);

impl LayoutScanSink for RetainSlots {
    fn accepted(&self) -> usize {
        self.0.len()
    }

    fn reserve(
        &mut self,
        spec: FormatSpec,
        descriptor: SegmentDescriptor,
        index_bytes: u64,
    ) -> Result<u64> {
        let _ = descriptor;
        spec.read_limits
            .check(ReadLimitKey::Segments, self.0.len() as u64 + 1)?;
        Ok(index_bytes)
    }

    fn accept(&mut self, dispatch_index: usize, info: LayoutSegmentInfo) -> Result<()> {
        self.0.push(
            SegmentSlot {
                segment_start: info.segment_start,
                dispatch_index: u32::try_from(dispatch_index).map_err(|_| {
                    Error::LengthOverflow {
                        value: dispatch_index as u64,
                    }
                })?,
            }
            .encode(),
        )?;
        Ok(())
    }
}

/// The walk, keeping the directory only.
fn scan_layout_segment_slots(
    spec: FormatSpec,
    snapshot: &SnapshotFile,
    start_offset: u64,
    initial_index_bytes: u64,
) -> Result<crate::spill_rows::SpillRows<12>> {
    let budget = spec
        .read_limits
        .require(ReadLimitKey::IndexBytes)?
        .unwrap_or(2 * 1024 * 1024)
        .saturating_sub(initial_index_bytes)
        .min(2 * 1024 * 1024);
    let mut sink = RetainSlots(crate::spill_rows::SpillRows::new(budget as usize));
    scan_layout_segments_into(spec, snapshot, start_offset, initial_index_bytes, &mut sink)?;
    Ok(sink.0)
}

/// The layout segment walk. Returns the per-name counts it maintains as it goes
/// and the final index-byte total; what happens to each `LayoutSegmentInfo` is
/// the sink's business.
fn scan_layout_segments_into<S: LayoutScanSink>(
    spec: FormatSpec,
    snapshot: &SnapshotFile,
    start_offset: u64,
    initial_index_bytes: u64,
    sink: &mut S,
) -> Result<(Vec<SegmentCount>, u64)> {
    let dispatch = segment_dispatch_table(spec)?;
    let file_len = snapshot.len();
    spec.read_limits
        .check(ReadLimitKey::ScanBytes, start_offset)?;
    spec.read_limits
        .check(ReadLimitKey::IndexBytes, initial_index_bytes)?;
    let mut offset = start_offset;
    let mut index_bytes = initial_index_bytes;
    let mut segment_counts = initial_segment_counts(spec)?;
    let mut cursor = snapshot.cursor_at(start_offset)?;
    while offset < file_len {
        spec.read_limits
            .check(ReadLimitKey::Segments, sink.accepted() as u64 + 1)?;
        let dispatch_index =
            select_segment_descriptor(spec, &dispatch, &mut cursor, offset, file_len)?;
        let descriptor = dispatch[dispatch_index].descriptor;
        if descriptor.repeat == SegmentRepeat::Once
            && segment_counts
                .iter()
                .any(|count| count.name == descriptor.name && count.count > 0)
        {
            return Err(Error::LayoutRepeatedOnceSegment {
                segment: descriptor.name.to_string(),
                offset,
            });
        }
        let next_index_bytes = sink.reserve(spec, descriptor, index_bytes)?;
        let info = read_layout_segment_at(spec, &mut cursor, descriptor, offset, file_len)
            .map_err(|failure| failure.error)?;
        if info.segment_end <= offset {
            return Err(Error::LayoutInvalidSegmentBounds { offset });
        }
        offset = info.segment_end;
        increment_segment_count(&mut segment_counts, descriptor.name)?;
        sink.accept(dispatch_index, info)?;
        index_bytes = next_index_bytes;
    }
    if offset != file_len {
        return Err(Error::LayoutInvalidSegmentBounds { offset });
    }
    Ok((segment_counts, index_bytes))
}

/// The same walk, retaining nothing. The counts are maintained by the walk
/// itself, so deriving them no longer requires the segments to still exist.
fn scan_layout_segment_counts(
    spec: FormatSpec,
    snapshot: &SnapshotFile,
    start_offset: u64,
    initial_index_bytes: u64,
) -> Result<(Vec<SegmentCount>, u64)> {
    let mut sink = CountSegments(0);
    scan_layout_segments_into(spec, snapshot, start_offset, initial_index_bytes, &mut sink)
}

fn scan_layout_segments_report(
    spec: FormatSpec,
    snapshot: &SnapshotFile,
    start_offset: u64,
    initial_index_bytes: u64,
) -> Result<(Vec<LayoutSegmentInfo>, Option<LayoutTailInfo>)> {
    let dispatch = segment_dispatch_table(spec)?;
    let file_len = snapshot.len();
    spec.read_limits
        .check(ReadLimitKey::ScanBytes, start_offset)?;
    spec.read_limits
        .check(ReadLimitKey::IndexBytes, initial_index_bytes)?;
    let mut offset = start_offset;
    let mut index_bytes = initial_index_bytes;
    let mut segments = Vec::new();
    let mut segment_counts = initial_segment_counts(spec)?;
    let mut cursor = snapshot.cursor_at(start_offset)?;
    while offset < file_len {
        check_pending_layout_segment_limits(spec, &dispatch, segments.len(), index_bytes)?;
        let dispatch_index =
            match select_segment_descriptor(spec, &dispatch, &mut cursor, offset, file_len) {
                Ok(index) => index,
                Err(error) => {
                    if let Some(tail) = layout_tail_info(&error, offset, file_len) {
                        return Ok((segments, Some(tail)));
                    }
                    return Err(error);
                }
            };
        let descriptor = dispatch[dispatch_index].descriptor;
        if descriptor.repeat == SegmentRepeat::Once
            && segment_counts
                .iter()
                .any(|count| count.name == descriptor.name && count.count > 0)
        {
            return Err(Error::LayoutRepeatedOnceSegment {
                segment: descriptor.name.to_string(),
                offset,
            });
        }
        let next_index_bytes =
            reserve_layout_segment(spec, &mut segments, descriptor, index_bytes)?;
        let info = match read_layout_segment_at(spec, &mut cursor, descriptor, offset, file_len) {
            Ok(info) => info,
            Err(failure) if failure.recoverable_tail => {
                return Ok((
                    segments,
                    Some(LayoutTailInfo {
                        offset,
                        file_len,
                        kind: LayoutTailKind::InvalidSegmentBounds,
                    }),
                ));
            }
            Err(failure) => {
                if let Some(tail) = layout_tail_info(&failure.error, offset, file_len) {
                    return Ok((segments, Some(tail)));
                }
                return Err(failure.error);
            }
        };
        if info.segment_end <= offset {
            return Err(Error::LayoutInvalidSegmentBounds { offset });
        }
        offset = info.segment_end;
        increment_segment_count(&mut segment_counts, descriptor.name)?;
        segments.push(info);
        index_bytes = next_index_bytes;
    }
    Ok((segments, None))
}

fn check_pending_layout_segment_limits(
    spec: FormatSpec,
    dispatch: &[SegmentDispatch],
    segment_count: usize,
    index_bytes: u64,
) -> Result<()> {
    let prospective_count = u64::try_from(segment_count)
        .map_err(|_| Error::LengthOverflow { value: u64::MAX })?
        .checked_add(1)
        .ok_or(Error::ResourceArithmeticOverflow {
            resource: "layout segment count",
        })?;
    spec.read_limits
        .check(ReadLimitKey::Segments, prospective_count)?;

    let minimum_entry_bytes = dispatch
        .iter()
        .map(|candidate| layout_segment_resident_bytes(candidate.descriptor))
        .try_fold(None, |minimum, bytes| {
            let bytes = bytes?;
            Ok::<_, Error>(Some(
                minimum.map_or(bytes, |current: u64| current.min(bytes)),
            ))
        })?
        .ok_or(Error::InvalidFormatSpec("missing layout segment"))?;
    let minimum_index_bytes =
        index_bytes
            .checked_add(minimum_entry_bytes)
            .ok_or(Error::ResourceArithmeticOverflow {
                resource: "layout index bytes",
            })?;
    spec.read_limits
        .check(ReadLimitKey::IndexBytes, minimum_index_bytes)?;
    Ok(())
}

/// Charges one more accepted segment against `Segments` and `IndexBytes`,
/// returning the new index-byte total.
///
/// Split out of [`reserve_layout_segment`] so that a scan which retains nothing
/// still performs exactly these checks, in this order, with these values: a
/// counting scan must refuse the same file at the same segment with the same
/// error as a retaining one, and that is a property of sharing the code rather
/// than of two copies agreeing.
fn charge_layout_segment(
    spec: FormatSpec,
    accepted: usize,
    descriptor: SegmentDescriptor,
    index_bytes: u64,
) -> Result<u64> {
    let segment_count = u64::try_from(accepted)
        .map_err(|_| Error::LengthOverflow { value: u64::MAX })?
        .checked_add(1)
        .ok_or(Error::ResourceArithmeticOverflow {
            resource: "layout segment count",
        })?;
    spec.read_limits
        .check(ReadLimitKey::Segments, segment_count)?;
    let entry_bytes = layout_segment_resident_bytes(descriptor)?;
    let next_index_bytes =
        index_bytes
            .checked_add(entry_bytes)
            .ok_or(Error::ResourceArithmeticOverflow {
                resource: "layout index bytes",
            })?;
    spec.read_limits
        .check(ReadLimitKey::IndexBytes, next_index_bytes)?;
    Ok(next_index_bytes)
}

fn reserve_layout_segment(
    spec: FormatSpec,
    segments: &mut Vec<LayoutSegmentInfo>,
    descriptor: SegmentDescriptor,
    index_bytes: u64,
) -> Result<u64> {
    let next_index_bytes = charge_layout_segment(spec, segments.len(), descriptor, index_bytes)?;
    segments
        .try_reserve(1)
        .map_err(|_| Error::AllocationFailed {
            resource: "layout segment index",
            requested: next_index_bytes,
        })?;
    Ok(next_index_bytes)
}

fn increment_segment_count(counts: &mut [SegmentCount], name: &'static str) -> Result<()> {
    let count = counts
        .iter_mut()
        .find(|count| count.name == name)
        .ok_or(Error::InvalidFormatSpec("layout segment count is missing"))?;
    count.count = count
        .count
        .checked_add(1)
        .ok_or(Error::ResourceArithmeticOverflow {
            resource: "layout segment count",
        })?;
    Ok(())
}

fn layout_segment_resident_bytes(descriptor: SegmentDescriptor) -> Result<u64> {
    let base = u64::try_from(size_of::<LayoutSegmentInfo>())
        .map_err(|_| Error::LengthOverflow { value: u64::MAX })?;
    let lead_in = layout_fields_resident_bytes(descriptor.lead_in.fields)?;
    let footer = descriptor
        .footer
        .map(|footer| layout_fields_resident_bytes(footer.fields))
        .unwrap_or(Ok(0))?;
    base.checked_add(lead_in)
        .and_then(|bytes| bytes.checked_add(footer))
        .ok_or(Error::ResourceArithmeticOverflow {
            resource: "layout index bytes",
        })
}

fn layout_fields_resident_bytes(descriptors: &[LayoutFieldDescriptor]) -> Result<u64> {
    let field_size = u64::try_from(size_of::<LayoutFieldValue>())
        .map_err(|_| Error::LengthOverflow { value: u64::MAX })?;
    let field_count =
        u64::try_from(descriptors.len()).map_err(|_| Error::LengthOverflow { value: u64::MAX })?;
    let values = field_count
        .checked_mul(field_size)
        .ok_or(Error::ResourceArithmeticOverflow {
            resource: "layout index bytes",
        })?;
    descriptors.iter().try_fold(values, |bytes, descriptor| {
        let owned_bytes = match descriptor.ty {
            LayoutFieldType::Bytes { len } => len,
            _ => 0,
        };
        bytes
            .checked_add(owned_bytes)
            .ok_or(Error::ResourceArithmeticOverflow {
                resource: "layout index bytes",
            })
    })
}

fn layout_tail_info(error: &Error, default_offset: u64, file_len: u64) -> Option<LayoutTailInfo> {
    let (offset, kind) = match error {
        Error::LayoutTruncatedHeader { offset } => (*offset, LayoutTailKind::TruncatedHeader),
        Error::LayoutTruncatedLeadIn { offset } => (*offset, LayoutTailKind::TruncatedLeadIn),
        _ => return None,
    };
    Some(LayoutTailInfo {
        offset: if offset == 0 { default_offset } else { offset },
        file_len,
        kind,
    })
}

fn segment_dispatch_table(spec: FormatSpec) -> Result<Vec<SegmentDispatch>> {
    segment_descriptors(spec)?
        .into_iter()
        .map(|descriptor| {
            Ok(SegmentDispatch {
                descriptor,
                key: segment_dispatch_key(descriptor, spec.endian)?,
                lead_in_len: descriptor_lead_in_len(descriptor)?,
            })
        })
        .collect()
}

fn select_segment_descriptor(
    spec: FormatSpec,
    dispatch: &[SegmentDispatch],
    cursor: &mut SnapshotCursor,
    offset: u64,
    file_len: u64,
) -> Result<usize> {
    if dispatch.len() == 1 {
        let lead_in_len = dispatch[0].lead_in_len;
        check_layout_scan_extent(spec, offset, lead_in_len)?;
        if file_len - offset < lead_in_len {
            return Err(Error::LayoutTruncatedLeadIn { offset });
        }
        return Ok(0);
    }

    let mut matches = Vec::new();
    matches
        .try_reserve_exact(dispatch.len())
        .map_err(|_| Error::AllocationFailed {
            resource: "layout segment dispatch",
            requested: u64::try_from(dispatch.len()).unwrap_or(u64::MAX),
        })?;
    let mut fallback = None;
    let mut saw_truncated = false;
    for (index, candidate) in dispatch.iter().enumerate() {
        if let Some(key) = &candidate.key {
            let key_len =
                u64::try_from(key.len()).map_err(|_| Error::LengthOverflow { value: u64::MAX })?;
            check_layout_scan_extent(spec, offset, key_len)?;
            if file_len - offset < key_len {
                saw_truncated = true;
                continue;
            }
            if bytes_at(cursor, offset, key.len())? == *key {
                check_layout_scan_extent(spec, offset, candidate.lead_in_len)?;
                if file_len - offset < candidate.lead_in_len {
                    return Err(Error::LayoutTruncatedLeadIn { offset });
                }
                matches.push(index);
            }
        } else {
            if fallback.is_some() {
                return Err(Error::InvalidFormatSpec(
                    "layout has multiple fallback segment descriptors",
                ));
            }
            fallback = Some(index);
        }
    }

    match matches.len() {
        1 => Ok(matches[0]),
        n if n > 1 => Err(Error::LayoutAmbiguousSegment { offset }),
        _ => {
            if let Some(index) = fallback {
                check_layout_scan_extent(spec, offset, dispatch[index].lead_in_len)?;
                if file_len - offset < dispatch[index].lead_in_len {
                    return Err(Error::LayoutTruncatedLeadIn { offset });
                }
                Ok(index)
            } else if saw_truncated {
                Err(Error::LayoutTruncatedLeadIn { offset })
            } else {
                Err(Error::LayoutNoMatchingSegment { offset })
            }
        }
    }
}

fn check_layout_scan_extent(spec: FormatSpec, offset: u64, len: u64) -> Result<u64> {
    let end = offset
        .checked_add(len)
        .ok_or(Error::ResourceArithmeticOverflow {
            resource: "layout scan bytes",
        })?;
    spec.read_limits.check(ReadLimitKey::ScanBytes, end)?;
    Ok(end)
}

fn bytes_at(cursor: &mut SnapshotCursor, offset: u64, len: usize) -> Result<Vec<u8>> {
    let len = u64::try_from(len).map_err(|_| Error::LengthOverflow { value: u64::MAX })?;
    cursor.read_vec_at(offset, len, len, "layout dispatch key")
}

fn segment_dispatch_key(
    descriptor: SegmentDescriptor,
    format_endian: Endian,
) -> Result<Option<Vec<u8>>> {
    let mut key = Vec::new();
    for field in descriptor.lead_in.fields {
        let value = match field.source {
            LayoutFieldSource::LiteralBytes(bytes) => LayoutValue::Bytes(bytes.to_vec()),
            LayoutFieldSource::LiteralU64(value) => {
                normalize_layout_value(*field, &LayoutValue::U64(value))?
            }
            LayoutFieldSource::LiteralI64(value) => {
                normalize_layout_value(*field, &LayoutValue::I64(value))?
            }
            LayoutFieldSource::Caller | LayoutFieldSource::Finalize(_) => break,
        };
        write_layout_value(&mut key, *field, &value, format_endian)?;
    }
    Ok((!key.is_empty()).then_some(key))
}

pub(crate) fn validate_layout_segment_dispatch(spec: FormatSpec) -> Result<()> {
    let dispatch = segment_dispatch_table(spec)?;
    let mut fallback_count = 0usize;
    for (index, candidate) in dispatch.iter().enumerate() {
        if candidate.key.is_none() {
            fallback_count += 1;
        }
        for other in &dispatch[(index + 1)..] {
            if candidate.descriptor.name == other.descriptor.name {
                return Err(Error::InvalidFormatSpec("duplicate layout segment name"));
            }
            if dispatch_keys_overlap(candidate.key.as_deref(), other.key.as_deref()) {
                return Err(Error::InvalidFormatSpec(
                    "layout segment dispatch keys are ambiguous",
                ));
            }
        }
    }
    if fallback_count > 1 {
        return Err(Error::InvalidFormatSpec(
            "layout has multiple fallback segment descriptors",
        ));
    }
    Ok(())
}

fn dispatch_keys_overlap(left: Option<&[u8]>, right: Option<&[u8]>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => left.starts_with(right) || right.starts_with(left),
        (None, None) => true,
        _ => false,
    }
}

// The lock marker's body: writing, clearing, reading and parsing it.

// Included by `locks.rs`, whose module it shares.

fn write_writer_lock_body(file: &mut File, info: &WriterLockInfo, leased: bool) -> Result<()> {
    let target = info.target_path.to_string_lossy();
    let sign = if leased { "+" } else { "" };
    file.set_len(0)?;
    file.seek(SeekFrom::Start(0))?;
    file.write_all(
        format!(
            "{WRITER_LOCK_MAGIC}\npid={sign}{}\ncreated_unix_ms={}\ntarget={target}\n",
            info.process_id, info.created_unix_ms
        )
        .as_bytes(),
    )?;
    file.flush()?;
    Ok(())
}
pub(super) fn write_writer_lock_info(
    file: &mut File,
    info: &WriterLockInfo,
) -> Result<Option<SystemTime>> {
    let previous = file.metadata()?.modified().ok();
    // Withdraw the old capability before trying to establish the next lease.
    write_writer_lock_body(file, info, false)?;
    #[cfg(not(miri))]
    if let Some(previous) = previous {
        write_writer_lock_body(file, info, true)?;
        // Read back every candidate; the filesystem may round timestamps.
        for nanos in [1, 1_000, 1_000_000, 1_000_000_000, 2_000_000_000] {
            let Some(next) = previous.checked_add(Duration::from_nanos(nanos)) else {
                break;
            };
            if file.set_modified(next).is_err() {
                break;
            }
            if let Some(at) = file.metadata().ok().and_then(|m| m.modified().ok())
                && at > previous
            {
                return Ok(Some(at));
            }
        }
        // Filesystems/permissions without an observable lease keep working;
        // only the speculative cross-call acceleration is unavailable.
        write_writer_lock_body(file, info, false)?;
    }
    #[cfg(miri)]
    let _ = previous;
    Ok(None)
}

fn clear_writer_lock_info_at(file: &mut File, modified: Option<SystemTime>) -> Result<()> {
    file.set_len(0)?;
    file.seek(SeekFrom::Start(0))?;
    file.flush()?;
    if let Some(modified) = modified {
        file.set_modified(modified)?;
    }
    Ok(())
}

/// Clears the marker's content and *proves* it is gone, removing the marker
/// object if it is not.
///
/// The next acquisition decides from one observation only -
/// `file.metadata()?.len() != 0` in [`WriterLock::acquire_with_policy`] - and
/// under the default `WriterLockBreakPolicy::Refuse` a non-zero length is
/// `Error::WriterLockHeld` without the content ever being read. So a release
/// whose truncation silently did not take does not merely lose a diagnostic: it
/// leaves the file unopenable by the default policy until someone runs
/// `clear_stale_writer_lock`. Checking the length afterwards is what makes the
/// truncation's success a fact rather than an assumption.
///
/// When the length is still non-zero the marker object is removed instead.
/// That is safe precisely here and only here: the caller still holds the
/// marker's own OS lock, so no acquisition can be part-way through reading it,
/// and a caller that is releasing has no writer role left for the marker to
/// describe. Removal is a fallback, not the normal path - a marker file that
/// truncates correctly is left in place, zero length, exactly as before - so
/// nothing that depends on the marker surviving normal use changes.
fn clear_and_verify_writer_lock_marker(
    file: &mut File,
    path: &Path,
    modified: Option<SystemTime>,
) -> Result<()> {
    let cleared = clear_writer_lock_info_at(file, modified);
    // `u64::MAX` for an unreadable length: unprovable is treated as non-empty,
    // never as empty.
    let observed = file
        .metadata()
        .map(|metadata| metadata.len())
        .unwrap_or(u64::MAX);
    if observed == 0 && cleared.is_ok() {
        return Ok(());
    }
    remove_file(path)?;
    // The removal made the marker inert, which is what the next acquisition
    // reads; report the truncation failure only if it did not already succeed.
    cleared
}

pub(super) fn read_writer_lock_info(target_path: &Path) -> Result<Option<WriterLockInfo>> {
    let path = lock_path(target_path);
    let mut file =
        match crate::primary_file::open_data_file(std::fs::OpenOptions::new().read(true), &path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(Error::WriterLockMalformed(path.display().to_string())),
        };
    read_writer_lock_info_file(&path, &mut file)
}

pub(super) fn read_writer_lock_info_file(
    path: &Path,
    file: &mut File,
) -> Result<Option<WriterLockInfo>> {
    let len = file
        .metadata()
        .map_err(|_| Error::WriterLockMalformed(path.display().to_string()))?
        .len();
    if len == 0 {
        return Ok(None);
    }
    if len > WRITER_LOCK_MAX_LEN {
        return Err(Error::WriterLockMalformed(path.display().to_string()));
    }
    let capacity =
        usize::try_from(len).map_err(|_| Error::WriterLockMalformed(path.display().to_string()))?;
    let mut contents = String::new();
    contents
        .try_reserve_exact(capacity)
        .map_err(|_| Error::AllocationFailed {
            resource: "writer lock metadata",
            requested: len,
        })?;
    file.seek(SeekFrom::Start(0))
        .map_err(|_| Error::WriterLockMalformed(path.display().to_string()))?;
    file.take(WRITER_LOCK_MAX_LEN.saturating_add(1))
        .read_to_string(&mut contents)
        .map_err(|_| Error::WriterLockMalformed(path.display().to_string()))?;
    if contents.len() as u64 > WRITER_LOCK_MAX_LEN {
        return Err(Error::WriterLockMalformed(path.display().to_string()));
    }
    parse_writer_lock_info(path, &contents).map(Some)
}

/// Whether a marker that failed to parse is a varlit marker whose write was
/// cut short.
///
/// The marker is written by truncating it and then writing
/// `MAGIC\npid=[+]N\ncreated_unix_ms=N\ntarget=PATH\n` in one write. A crash
/// inside that write leaves a leading part of those bytes, possibly followed by
/// zero bytes where the length reached the disk before the data did. Only that
/// shape qualifies: foreign or edited content is not recognised, so a policy
/// never removes a marker it did not write.
pub(super) fn marker_is_interrupted_write(file: &File) -> bool {
    let Ok(metadata) = file.metadata() else {
        return false;
    };
    let len = metadata.len();
    if len == 0 || len > WRITER_LOCK_MAX_LEN {
        return false;
    }
    let mut scan = InterruptedMarkerScan::default();
    let mut tail = ZeroPrefixedMarkerTail::default();
    let (mut head_alive, mut tail_alive) = (true, true);
    let mut buffer = [0u8; 512];
    let mut offset = 0u64;
    while offset < len {
        let n = match crate::snapshot::read_at(file, &mut buffer, offset) {
            Ok(0) | Err(_) => return false,
            Ok(n) => n,
        };
        // `len` is at most WRITER_LOCK_MAX_LEN, so the remainder fits.
        let n = n.min(usize::try_from(len - offset).unwrap_or(usize::MAX));
        for byte in &buffer[..n] {
            head_alive = head_alive && scan.step(*byte);
            tail_alive = tail_alive && tail.step(*byte);
            if !head_alive && !tail_alive {
                return false;
            }
        }
        offset += n as u64;
    }
    (head_alive && scan.is_cut_short()) || (tail_alive && tail.is_marker_tail())
}

/// The other half of a torn marker write: zero bytes where its beginning
/// never reached the disk, then the rest of a marker, exactly as written.
///
/// Read line by line. The bytes before the first newline are the end of the
/// line the zeros cut into, and every line after it is whole: they must be
/// the marker's remaining lines in order, the last one being `target=` and
/// the file ending on its newline. Nothing but this shape is accepted, so a
/// file of other content is still reported as malformed.
pub(super) struct ZeroPrefixedMarkerTail {
    zeros: usize,
    /// The bytes after the zeros and before the first newline, while they
    /// fit: a cut line other than `target=` is at most this long.
    head: [u8; Self::HEAD_MAX],
    head_len: usize,
    head_overflow: bool,
    in_head: bool,
    /// The newline after the head was read, also when the head was empty.
    head_done: bool,
    /// The whole line being read: which one it is, and how far it got.
    line: Option<usize>,
    line_len: usize,
    line_digits: usize,
    line_sign: bool,
    /// The index of the first whole line, and of the last one completed.
    first_line: Option<usize>,
    last_line: Option<usize>,
    ended_on_newline: bool,
}

impl Default for ZeroPrefixedMarkerTail {
    fn default() -> Self {
        Self {
            zeros: 0,
            head: [0; Self::HEAD_MAX],
            head_len: 0,
            head_overflow: false,
            in_head: false,
            head_done: false,
            line: None,
            line_len: 0,
            line_digits: 0,
            line_sign: false,
            first_line: None,
            last_line: None,
            ended_on_newline: false,
        }
    }
}

impl ZeroPrefixedMarkerTail {
    const HEAD_MAX: usize = 40;
    const LINES: [&'static [u8]; 4] = [b"varve-lock-v1", b"pid=", b"created_unix_ms=", b"target="];

    pub(super) fn step(&mut self, byte: u8) -> bool {
        if !self.in_head && !self.head_done {
            if byte == 0 {
                self.zeros += 1;
                return true;
            }
            if self.zeros == 0 {
                return false;
            }
            self.in_head = true;
        }
        if byte == 0 {
            return false;
        }
        self.ended_on_newline = byte == b'\n';
        if self.in_head {
            if byte == b'\n' {
                self.in_head = false;
                self.head_done = true;
                return true;
            }
            if self.head_len < Self::HEAD_MAX {
                self.head[self.head_len] = byte;
                self.head_len += 1;
            } else {
                self.head_overflow = true;
            }
            return true;
        }
        if byte == b'\n' {
            let Some(index) = self.line.take() else {
                return false;
            };
            if !self.line_is_whole(index) {
                return false;
            }
            match self.last_line {
                None => self.first_line = Some(index),
                Some(previous) if previous + 1 == index => {}
                Some(_) => return false,
            }
            self.last_line = Some(index);
            self.line_len = 0;
            self.line_digits = 0;
            self.line_sign = false;
            return true;
        }
        if self.last_line == Some(Self::LINES.len() - 1) {
            return false;
        }
        let index = match self.line {
            Some(index) => index,
            None => {
                let Some(index) = Self::LINES.iter().position(|line| line[0] == byte) else {
                    return false;
                };
                self.line = Some(index);
                index
            }
        };
        let literal = Self::LINES[index];
        if self.line_len < literal.len() {
            if byte != literal[self.line_len] {
                return false;
            }
            self.line_len += 1;
            return true;
        }
        self.line_len += 1;
        match index {
            0 => false,
            1 if byte == b'+' && self.line_digits == 0 && !self.line_sign => {
                self.line_sign = true;
                true
            }
            1 | 2 => {
                self.line_digits += 1;
                byte.is_ascii_digit()
                    && self.line_digits <= InterruptedMarkerScan::MAX_DIGITS[index - 1]
            }
            _ => true,
        }
    }

    fn line_is_whole(&self, index: usize) -> bool {
        let literal = Self::LINES[index].len();
        match index {
            0 => self.line_len == literal,
            1 | 2 => self.line_digits > 0,
            _ => self.line_len > literal,
        }
    }

    /// Whether the bytes read are zeros and then the end of a marker.
    pub(super) fn is_marker_tail(&self) -> bool {
        if self.zeros == 0 || !self.ended_on_newline || self.in_head || self.line.is_some() {
            return false;
        }
        let cut = match (self.first_line, self.last_line) {
            (None, None) => Self::LINES.len() - 1,
            (Some(first), Some(last)) if last == Self::LINES.len() - 1 && first > 0 => first - 1,
            _ => return false,
        };
        if cut == Self::LINES.len() - 1 {
            // Any text without a newline ends some `target=` line.
            return true;
        }
        if self.head_overflow {
            return false;
        }
        let head = &self.head[..self.head_len];
        let literal = Self::LINES[cut];
        if cut == 0 {
            return literal.ends_with(head);
        }
        let digits = head
            .iter()
            .rev()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        let rest = &head[..head.len() - digits];
        if digits > InterruptedMarkerScan::MAX_DIGITS[cut - 1] {
            return false;
        }
        if rest.is_empty() {
            return true;
        }
        if digits == 0 {
            return false;
        }
        match rest.split_last() {
            Some((b'+', before)) if cut == 1 => literal.ends_with(before),
            _ => literal.ends_with(rest),
        }
    }
}

/// The marker grammar, one byte at a time, accepting any leading part of it
/// followed by zero bytes.
#[derive(Default)]
pub(super) struct InterruptedMarkerScan {
    field: usize,
    position: usize,
    digits: usize,
    zeros: bool,
    complete: bool,
}

impl InterruptedMarkerScan {
    const LITERALS: [&'static [u8]; 3] = [b"varve-lock-v1\npid=", b"created_unix_ms=", b"target="];
    const MAX_DIGITS: [usize; 2] = [10, 20];

    pub(super) fn step(&mut self, byte: u8) -> bool {
        if self.zeros || byte == 0 {
            self.zeros = true;
            return byte == 0;
        }
        if self.complete {
            return false;
        }
        let literal = Self::LITERALS[self.field];
        if self.position < literal.len() {
            if byte != literal[self.position] {
                return false;
            }
            self.position += 1;
            return true;
        }
        if byte == b'\n' {
            if self.digits == 0 {
                return false;
            }
            self.field += 1;
            self.position = 0;
            self.digits = 0;
            if self.field == Self::LITERALS.len() {
                self.complete = true;
            }
            return true;
        }
        if self.field == 2 {
            self.digits += 1;
            return true;
        }
        // An optional `+` marks a leased pid; it comes before any digit.
        if self.field == 0 && byte == b'+' && self.digits == 0 && !self.leased_sign_seen() {
            self.position += 1;
            return true;
        }
        if !byte.is_ascii_digit() || self.digits == Self::MAX_DIGITS[self.field] {
            return false;
        }
        self.digits += 1;
        true
    }

    fn leased_sign_seen(&self) -> bool {
        self.position > Self::LITERALS[0].len()
    }

    /// A complete marker parses, so one that reaches here and failed to parse
    /// was cut short only if it is incomplete.
    pub(super) fn is_cut_short(&self) -> bool {
        !self.complete
    }
}

pub(super) fn parse_writer_lock_info(path: &Path, contents: &str) -> Result<WriterLockInfo> {
    let mut lines = contents.lines();
    if lines.next() != Some(WRITER_LOCK_MAGIC) {
        return Err(Error::WriterLockMalformed(path.display().to_string()));
    }
    let mut process_id = None;
    let mut created_unix_ms = None;
    let mut target_path = None;
    for line in lines {
        let Some((key, value)) = line.split_once('=') else {
            return Err(Error::WriterLockMalformed(path.display().to_string()));
        };
        match key {
            "pid" => {
                process_id = Some(
                    value
                        .parse::<u32>()
                        .map_err(|_| Error::WriterLockMalformed(path.display().to_string()))?,
                );
            }
            "created_unix_ms" => {
                created_unix_ms = Some(
                    value
                        .parse::<u64>()
                        .map_err(|_| Error::WriterLockMalformed(path.display().to_string()))?,
                );
            }
            "target" => {
                if value.is_empty() {
                    return Err(Error::WriterLockMalformed(path.display().to_string()));
                }
                target_path = Some(PathBuf::from(value));
            }
            _ => return Err(Error::WriterLockMalformed(path.display().to_string())),
        }
    }
    Ok(WriterLockInfo {
        path: path.to_path_buf(),
        target_path: target_path
            .ok_or_else(|| Error::WriterLockMalformed(path.display().to_string()))?,
        process_id: process_id
            .ok_or_else(|| Error::WriterLockMalformed(path.display().to_string()))?,
        created_unix_ms: created_unix_ms
            .ok_or_else(|| Error::WriterLockMalformed(path.display().to_string()))?,
    })
}

pub(super) fn should_break_writer_lock(
    info: &WriterLockInfo,
    policy: WriterLockBreakPolicy,
) -> bool {
    match policy {
        WriterLockBreakPolicy::Refuse => false,
        WriterLockBreakPolicy::BreakIfProcessAbsent => process_is_absent(info.process_id),
        WriterLockBreakPolicy::BreakIfOlderThan(age) => lock_is_older_than(info, age),
        WriterLockBreakPolicy::BreakIfProcessAbsentAndOlderThan(age) => {
            process_is_absent(info.process_id) && lock_is_older_than(info, age)
        }
    }
}

pub(super) fn lock_is_older_than(info: &WriterLockInfo, age: Duration) -> bool {
    let now = unix_time_ms();
    now.saturating_sub(info.created_unix_ms) as u128 >= age.as_millis()
}

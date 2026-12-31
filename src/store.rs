//! JSONL history store: entries are appended as JSON lines, reads and writes
//! are protected by flock, and entry IDs are `offset-base36` + a persistent
//! sequence number so a `get` can seek directly instead of scanning the file.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Largest single JSON line we will read or write, in bytes.
pub(crate) const MAX_JSON_LINE_SIZE: usize = 4 * 1024 * 1024;
pub(crate) const MAX_JSON_LINE_SIZE_U64: u64 = MAX_JSON_LINE_SIZE as u64;

/// Buffer size for line-oriented file reads (`read_all`, `import_history`).
pub(crate) const READ_BUF_CAP: usize = 64 * 1024;

/// Chunk size for backward line scans.
const SCAN_CHUNK: usize = 32 * 1024;
const SCAN_CHUNK_U64: u64 = SCAN_CHUNK as u64;

/// A single stored entry (`{"t":..,"d":..,"x":..,"c":..,"m":..}`, `m` omitted
/// when 0). Identity lives on `StoredLine`, not here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    #[serde(rename = "t")]
    pub t: i64,
    #[serde(rename = "d")]
    pub d: String,
    #[serde(rename = "x")]
    pub x: i64,
    #[serde(rename = "c")]
    pub c: String,
    #[serde(rename = "m", skip_serializing_if = "is_zero", default)]
    pub m: i64,
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if requires &T"
)]
fn is_zero(v: &i64) -> bool {
    *v == 0
}

/// The mode with group and other stripped, or `None` when it is already
/// owner-only. Both stores hold pasted secrets, so both mask the same bits.
pub(crate) fn owner_only(mode: u32) -> Option<u32> {
    (mode & 0o077 != 0).then_some(mode & !0o077)
}

/// On-disk line, read side. Not `#[serde(flatten)]` over `Entry` — that
/// forces `serde_json`'s slower buffered path on every row.
#[derive(Deserialize)]
struct StoredLine {
    #[serde(rename = "i", default)]
    i: u64,
    #[serde(rename = "t")]
    t: i64,
    #[serde(rename = "d")]
    d: String,
    #[serde(rename = "x")]
    x: i64,
    #[serde(rename = "c")]
    c: String,
    #[serde(rename = "m", default)]
    m: i64,
}

impl StoredLine {
    fn into_parts(self) -> (u64, Entry) {
        let StoredLine { i, t, d, x, c, m } = self;
        (i, Entry { t, d, x, c, m })
    }
}

/// Write side of the same line, borrowing `Entry`'s fields instead of
/// cloning them — `write_all` re-encodes every surviving row on a delete.
#[derive(Serialize)]
struct StoredLineRef<'a> {
    #[serde(rename = "i")]
    i: u64,
    #[serde(rename = "t")]
    t: i64,
    #[serde(rename = "d")]
    d: &'a str,
    #[serde(rename = "x")]
    x: i64,
    #[serde(rename = "c")]
    c: &'a str,
    #[serde(rename = "m", skip_serializing_if = "is_zero")]
    m: i64,
}

impl<'a> StoredLineRef<'a> {
    fn new(i: u64, entry: &'a Entry) -> Self {
        let Entry { t, d, x, c, m } = entry;
        StoredLineRef {
            i,
            t: *t,
            d,
            x: *x,
            c,
            m: *m,
        }
    }
}

/// An entry plus the ID the fzf picker sees, and how many consecutive
/// repeats it stands for (1 outside the dedupe view).
#[derive(Debug, Clone)]
pub struct Row {
    pub entry: Entry,
    pub id: String,
    pub count: usize,
}

/// What the picker asks for. `None` means unrestricted; `uniq` collapses
/// consecutive repeats to their newest entry.
#[derive(Debug, Default, Clone)]
pub struct Query {
    pub dir: Option<String>,
    pub limit: Option<usize>,
    pub uniq: bool,
}

struct StoredRow {
    entry: Entry,
    id: String,
    offset: u64,
    i: u64,
    count: usize,
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("{0}")]
    Io(#[from] io::Error),
    #[error("{0}")]
    Json(#[from] serde_json::Error),
    #[error("entry not found")]
    EntryNotFound,
    #[error("{0}")]
    Message(String),
}

pub struct Store {
    path: PathBuf,
}

impl Store {
    pub fn new(path: PathBuf) -> Self {
        Store { path }
    }

    /// Appends entries under an exclusive lock, each assigned a fresh
    /// sequence number; rolls the data file back to its original size on failure.
    pub fn append(&self, entries: &[Entry]) -> Result<(), StoreError> {
        if entries.is_empty() {
            return Ok(());
        }

        self.with_lock(LockMode::Ex, || {
            let mut f = OpenOptions::new()
                .create(true)
                .append(true)
                .read(true)
                .mode(0o600)
                .open(&self.path)?;
            let meta = f.metadata()?;
            let original_size = meta.len();
            // `.mode()` applies only when creating; an existing file keeps its
            // own bits.
            if let Some(m) = owner_only(meta.permissions().mode()) {
                f.set_permissions(fs::Permissions::from_mode(m))?;
            }

            let start = self.read_seq(&mut f, original_size)?;
            let mut encoded = Vec::with_capacity(entries.len());
            for (idx, entry) in entries.iter().enumerate() {
                let seq = checked_add_usize(start, idx + 1)?;
                encoded.push(encode_line(seq, entry)?);
            }
            let next_seq = checked_add_usize(start, entries.len())?;
            // Deliberately before the data write: a rolled-back append leaves
            // a gap in the sequence, which is harmless, but a reused id is not.
            self.write_seq(next_seq)?;

            let result = (|| -> Result<(), StoreError> {
                if original_size > 0 {
                    // content_end == size means the file does not end in a
                    // newline, so this append would glue onto the last line.
                    if content_end(&mut f, original_size)? == original_size {
                        let trailing = trailing_line_size(&mut f, original_size)?;
                        if trailing >= MAX_JSON_LINE_SIZE_U64 {
                            return Err(StoreError::Message(format!(
                                "cannot append newline to trailing line of at least {trailing} bytes; limit is {MAX_JSON_LINE_SIZE}"
                            )));
                        }
                        f.write_all(b"\n")?;
                    }
                }
                for line in &encoded {
                    f.write_all(line)?;
                }
                Ok(())
            })();
            if result.is_err() {
                // Roll the file back to its original size; a partially written
                // line must never be left behind.
                if f.set_len(original_size).is_err() {
                    let _ = OpenOptions::new()
                        .write(true)
                        .open(&self.path)
                        .and_then(|g| g.set_len(original_size));
                }
            }
            result
        })
    }

    /// Every row in file order, locked. Only tests need this shape — they
    /// assert on stored layout, where `query`'s time ordering would obscure it.
    #[cfg(test)]
    pub fn list(&self) -> Result<Vec<Row>, StoreError> {
        let rows = self.with_lock(LockMode::Sh, || self.read_all())?;
        Ok(rows
            .into_iter()
            .map(|r| Row {
                entry: r.entry,
                id: r.id,
                count: r.count,
            })
            .collect())
    }

    /// Rows for the picker, newest first. A limit selects by file position and
    /// only then sorts by time; they differ only inside imported history.
    pub fn query(&self, q: &Query) -> Result<Vec<Row>, StoreError> {
        let dir = q.dir.as_deref();
        // `read_tail` with `uniq` already returns rows sorted newest-first and
        // folded; every other path returns file-order rows needing both.
        let presorted = q.uniq && q.limit.is_some();
        let mut rows = self.with_lock(LockMode::Sh, || match q.limit {
            None => self.read_rows(0, dir, None),
            Some(want) => self.read_tail(want, dir, q.uniq),
        })?;
        if !presorted {
            // Interleaved imports can disagree with file order; stable sort
            // preserves order among same-timestamp rows.
            rows.sort_by_key(|r| r.entry.t);
            rows.reverse();
            if q.uniq {
                fold_runs(&mut rows);
            }
        }
        if let Some(want) = q.limit {
            rows.truncate(want);
        }
        Ok(rows
            .into_iter()
            .map(|r| Row {
                entry: r.entry,
                id: r.id,
                count: r.count,
            })
            .collect())
    }

    /// Reads back far enough to yield `want` matching rows, widening the
    /// window for a sparse `dir` filter or, with `uniq`, for folded shrinkage
    /// and ensuring the oldest returned row's run count is not truncated.
    fn read_tail(
        &self,
        want: usize,
        dir: Option<&str>,
        uniq: bool,
    ) -> Result<Vec<StoredRow>, StoreError> {
        if want == 0 {
            return Ok(Vec::new());
        }
        let Some(mut f) = self.open_data()? else {
            return Ok(Vec::new());
        };
        let size = f.metadata()?.len();

        // Start one past `want` in dedupe mode so a distinct tail finishes on
        // the first pass instead of guaranteeing a wasted widen.
        let mut window = if uniq { want.saturating_add(1) } else { want };
        loop {
            let (from, hit_start) = nth_line_start_from_end(&mut f, size, window)?;
            let rows = self.read_window(&mut f, from, dir, want, uniq)?;
            // In dedupe mode, require one row past `want` (or EOF/BOF) so the
            // oldest returned row's consecutive run has finished folding.
            let enough = if uniq {
                rows.len() > want
            } else {
                rows.len() >= want
            };
            if enough || hit_start {
                return Ok(rows);
            }
            // Quadrupling keeps the re-read count logarithmic; the discarded
            // work stays a constant factor of what the answer costs.
            window = match window.checked_mul(4) {
                Some(w) => w,
                None => return self.read_window(&mut f, 0, dir, want, uniq),
            };
        }
    }

    /// Reads `from`..EOF filtered by `dir`; with `uniq`, sorts newest-first
    /// and folds consecutive repeats, counting each run.
    fn read_window(
        &self,
        f: &mut File,
        from: u64,
        dir: Option<&str>,
        want: usize,
        uniq: bool,
    ) -> Result<Vec<StoredRow>, StoreError> {
        let mut rows = self.rows_from(f, from, dir, if uniq { None } else { Some(want) })?;
        if uniq {
            rows.sort_by_key(|r| r.entry.t);
            rows.reverse();
            fold_runs(&mut rows);
        }
        Ok(rows)
    }

    pub fn get(&self, id: &str) -> Result<Entry, StoreError> {
        let Some((offset, i)) = parse_id(id) else {
            return Err(StoreError::EntryNotFound);
        };
        // Fast path: seek straight to the recorded offset without any lock.
        // Verification rejects torn reads before the locked fallback below.
        if let Some(entry) = self.get_at(offset, i)? {
            return Ok(entry);
        }

        let rows = self.with_lock(LockMode::Sh, || self.read_all())?;
        match find_by_seq(&rows, i) {
            Some(idx) => Ok(rows[idx].entry.clone()),
            None => Err(StoreError::EntryNotFound),
        }
    }

    /// Deletes an entry by ID, or every entry with the same command when
    /// `all` is set. Unknown IDs are a no-op.
    pub fn delete(&self, id: &str, all: bool) -> Result<(), StoreError> {
        let Some((offset, i)) = parse_id(id) else {
            return Ok(());
        };

        self.with_lock(LockMode::Ex, || {
            let rows = self.read_all()?;
            // Both arms name the same row (i is unique); the first only
            // avoids a reverse scan while the offset is still current.
            let target = rows
                .iter()
                .position(|row| row.offset == offset && row.i == i)
                .or_else(|| find_by_seq(&rows, i));
            let Some(target) = target else {
                return Ok(());
            };

            let target_cmd = rows[target].entry.c.clone();
            let mut kept: Vec<(u64, Entry)> = Vec::with_capacity(rows.len().saturating_sub(1));
            for (idx, row) in rows.into_iter().enumerate() {
                if all {
                    if row.entry.c != target_cmd {
                        kept.push((row.i, row.entry));
                    }
                    continue;
                }
                if idx != target {
                    kept.push((row.i, row.entry));
                }
            }
            self.write_all(&kept)
        })
    }

    /// Direct seek-read of the line at `offset`, verifying its sequence
    /// number. Returns `Ok(None)` when the read is absent or doesn't match.
    fn get_at(&self, offset: u64, want_i: u64) -> Result<Option<Entry>, StoreError> {
        // Offsets above i64::MAX cannot exist on POSIX off_t and would make
        // seek fail with EINVAL instead of returning EntryNotFound.
        if offset > i64::MAX as u64 {
            return Ok(None);
        }
        let Some(mut f) = self.open_data()? else {
            return Ok(None);
        };
        f.seek(SeekFrom::Start(offset))?;

        let mut line = Vec::new();
        BufReader::new(f.take(MAX_JSON_LINE_SIZE_U64 + 1)).read_until(b'\n', &mut line)?;
        if line.is_empty() || line.len() > MAX_JSON_LINE_SIZE {
            return Ok(None);
        }
        let Ok((i, entry)) = decode_line(&line) else {
            return Ok(None);
        };
        if entry.c.is_empty() || i != want_i {
            return Ok(None);
        }
        Ok(Some(entry))
    }

    /// Reads every row. Callers must hold a lock; `delete` holds the exclusive
    /// lock and relocking it from within would deadlock.
    fn read_all(&self) -> Result<Vec<StoredRow>, StoreError> {
        self.read_rows(0, None, None)
    }

    /// Reads `from`..EOF; `from` MUST be a line start or every line is garbage.
    /// Filtering here, not in the caller, lets `query` stop short of the file.
    fn read_rows(
        &self,
        from: u64,
        dir: Option<&str>,
        keep_last: Option<usize>,
    ) -> Result<Vec<StoredRow>, StoreError> {
        let Some(mut f) = self.open_data()? else {
            return Ok(Vec::new());
        };
        self.rows_from(&mut f, from, dir, keep_last)
    }

    /// `read_rows` against a handle the caller already has, so the limited
    /// path opens the file once instead of once per widening pass.
    fn rows_from(
        &self,
        f: &mut File,
        from: u64,
        dir: Option<&str>,
        keep_last: Option<usize>,
    ) -> Result<Vec<StoredRow>, StoreError> {
        f.seek(SeekFrom::Start(from))?;

        let mut reader = BufReader::with_capacity(READ_BUF_CAP, f);
        let mut rows: Vec<StoredRow> = Vec::new();
        // Absolute, not relative to `from`: ids embed this offset and `get`
        // seeks straight to it.
        let mut offset = from;
        let mut line = Vec::new();
        loop {
            line.clear();
            let n = reader.read_until(b'\n', &mut line)?;
            if n == 0 {
                break;
            }
            let at = || format!("read {} at offset {offset}", self.path.display());
            if line.len() > MAX_JSON_LINE_SIZE {
                return Err(StoreError::Message(format!(
                    "{}: encoded JSON line is {} bytes; limit is {MAX_JSON_LINE_SIZE}",
                    at(),
                    line.len()
                )));
            }
            let (i, entry) =
                decode_line(&line).map_err(|e| StoreError::Message(format!("{}: {e}", at())))?;
            if entry.c.is_empty() {
                return Err(StoreError::Message(format!("{}: empty command", at())));
            }
            if dir.is_none_or(|d| entry.d == d) {
                rows.push(StoredRow {
                    id: make_id(offset, i),
                    entry,
                    offset,
                    i,
                    count: 1,
                });
            }
            offset = checked_add_usize(offset, line.len())?;
        }
        // The window `query` picked can overshoot; the newest are wanted.
        if let Some(n) = keep_last {
            if rows.len() > n {
                rows.drain(..rows.len() - n);
            }
        }
        Ok(rows)
    }

    /// Atomically rewrites the whole file: write a temp file, fsync it, rename
    /// it over the real path, then fsync the directory. Each row keeps the
    /// sequence number it already had — a rewrite must never reassign ids.
    fn write_all(&self, rows: &[(u64, Entry)]) -> Result<(), StoreError> {
        let tmp_path = PathBuf::from(format!("{}.tmp", self.path.display()));
        let mut f = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp_path)?;
        f.set_permissions(fs::Permissions::from_mode(0o600))?;

        let result = (|| -> Result<(), StoreError> {
            {
                let mut w = BufWriter::new(&mut f);
                for (i, entry) in rows {
                    w.write_all(&encode_line(*i, entry)?)?;
                }
                w.flush()?;
            }
            // Renaming without syncing the file and directory can expose empty
            // or stale history after a crash.
            f.sync_all()?;
            Ok(())
        })();

        if let Err(e) = result {
            drop(f);
            let _ = fs::remove_file(&tmp_path);
            return Err(e);
        }
        drop(f);
        if let Err(e) = fs::rename(&tmp_path, &self.path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(e.into());
        }

        let dir = self.path.parent().filter(|p| !p.as_os_str().is_empty());
        if let Some(dir) = dir {
            let d = File::open(dir)?;
            d.sync_all()?;
        }
        Ok(())
    }

    /// Opens the data file, or `None` when it does not exist. An absent store
    /// reads as empty everywhere, never as an error.
    fn open_data(&self) -> Result<Option<File>, StoreError> {
        match File::open(&self.path) {
            Ok(f) => Ok(Some(f)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    fn seq_path(&self) -> PathBuf {
        PathBuf::from(format!("{}.seq", self.path.display()))
    }

    /// Last sequence number assigned. Missing/corrupt/negative sidecar
    /// recovers from `f`'s last line instead of reissuing ids in use.
    fn read_seq(&self, f: &mut File, size: u64) -> Result<u64, StoreError> {
        match fs::read_to_string(self.seq_path()) {
            Ok(s) => {
                if let Ok(n) = s.trim().parse::<u64>() {
                    return Ok(n);
                }
            }
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
            Err(_) => {}
        }
        match read_last_line(f, size)? {
            None => Ok(0),
            Some(line) => {
                let (i, _) = decode_line(&line).map_err(|e| {
                    StoreError::Message(format!(
                        "recovering sequence counter from {}: {e}",
                        self.path.display()
                    ))
                })?;
                Ok(i)
            }
        }
    }

    /// Atomically updates the `.seq` sidecar via temp file + rename.
    fn write_seq(&self, next: u64) -> Result<(), StoreError> {
        let seq_path = self.seq_path();
        let tmp_path = PathBuf::from(format!("{}.tmp", seq_path.display()));
        let open_new = || {
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&tmp_path)
        };
        let mut f = match open_new() {
            // Protected by LockMode::Ex; a leftover is from a crash mid-write.
            // create_new refuses to follow a pre-existing symlink.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                fs::remove_file(&tmp_path)?;
                open_new()?
            }
            other => other?,
        };
        let res = f.write_all(next.to_string().as_bytes());
        drop(f);
        if let Err(e) = res.and_then(|()| fs::rename(&tmp_path, &seq_path)) {
            let _ = fs::remove_file(&tmp_path);
            return Err(e.into());
        }
        Ok(())
    }

    fn with_lock<T>(
        &self,
        mode: LockMode,
        f: impl FnOnce() -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        if let Some(parent) = self.path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let lock_path = PathBuf::from(format!("{}.lock", self.path.display()));
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(&lock_path)?;
        match mode {
            LockMode::Sh => lock.lock_shared()?,
            LockMode::Ex => lock.lock()?,
        }
        let result = f();
        let _ = lock.unlock();
        result
    }
}

#[derive(Clone, Copy)]
enum LockMode {
    Sh,
    Ex,
}

fn checked_add_usize(base: u64, delta: usize) -> Result<u64, StoreError> {
    u64::try_from(delta)
        .ok()
        .and_then(|d| base.checked_add(d))
        .ok_or_else(|| StoreError::Message("sequence or offset overflow".to_string()))
}

/// Size in bytes of the final line (not counting its trailing newline), or of
/// the whole file when it has no newline at all.
fn trailing_line_size(f: &mut File, size: u64) -> io::Result<u64> {
    let mut buf = vec![0u8; SCAN_CHUNK];
    let mut total: u64 = 0;
    let mut end = size;
    while end > 0 {
        let start = end.saturating_sub(SCAN_CHUNK_U64);
        let n = usize::try_from(end - start).expect("chunk length fits in usize");
        f.seek(SeekFrom::Start(start))?;
        f.read_exact(&mut buf[..n])?;
        if let Some(i) = buf[..n].iter().rposition(|&b| b == b'\n') {
            let tail = u64::try_from(n - i - 1).expect("tail length fits in u64");
            return Ok(total + tail);
        }
        total += u64::try_from(n).expect("chunk length fits in u64");
        if total >= MAX_JSON_LINE_SIZE_U64 {
            return Ok(total);
        }
        end = start;
    }
    Ok(total)
}

/// End of the file's content, i.e. `size` minus a single trailing newline.
/// A file not ending in one still ends a line at `size`.
fn content_end(f: &mut File, size: u64) -> io::Result<u64> {
    if size == 0 {
        return Ok(0);
    }
    let mut last = [0u8; 1];
    f.seek(SeekFrom::Start(size - 1))?;
    f.read_exact(&mut last)?;
    Ok(if last[0] == b'\n' { size - 1 } else { size })
}

/// Start offset of the `n`-th line counting back from the end (`n` = 1 is the
/// last line), plus whether the scan ran out of file before finding `n` lines.
fn nth_line_start_from_end(f: &mut File, size: u64, n: usize) -> io::Result<(u64, bool)> {
    let end = content_end(f, size)?;
    if end == 0 || n == 0 {
        return Ok((0, true));
    }

    let mut buf = vec![0u8; SCAN_CHUNK];
    let mut seen = 0usize;
    let mut scan = end;
    while scan > 0 {
        let start = scan.saturating_sub(SCAN_CHUNK_U64);
        let len = usize::try_from(scan - start).expect("chunk length fits in usize");
        f.seek(SeekFrom::Start(start))?;
        f.read_exact(&mut buf[..len])?;
        let mut cur = len;
        while let Some(i) = buf[..cur].iter().rposition(|&b| b == b'\n') {
            seen += 1;
            if seen == n {
                let offset = u64::try_from(i + 1).expect("offset fits in u64");
                return Ok((start + offset, false));
            }
            cur = i;
        }
        scan = start;
    }
    Ok((0, true))
}

/// Last complete line (trailing newline stripped), or `None` if empty. Only
/// used for `.seq` recovery — its backward scan never runs on the hot path.
fn read_last_line(f: &mut File, size: u64) -> io::Result<Option<Vec<u8>>> {
    if size == 0 {
        return Ok(None);
    }
    let (line_start, _) = nth_line_start_from_end(f, size, 1)?;
    let len = usize::try_from(size - line_start)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "last line exceeds memory"))?;
    let mut line = vec![0u8; len];
    f.seek(SeekFrom::Start(line_start))?;
    f.read_exact(&mut line)?;
    if line.last() == Some(&b'\n') {
        line.pop();
    }
    Ok(Some(line))
}

/// Folds each run of same-command rows into its newest, counting the run.
/// The caller must pass rows sorted newest-first.
fn fold_runs(rows: &mut Vec<StoredRow>) {
    if rows.len() <= 1 {
        return;
    }
    let mut w = 0;
    for r in 1..rows.len() {
        if rows[w].entry.c == rows[r].entry.c {
            rows[w].count += 1;
        } else {
            w += 1;
            if w != r {
                rows.swap(w, r);
            }
        }
    }
    rows.truncate(w + 1);
}

fn encode_line(i: u64, entry: &Entry) -> Result<Vec<u8>, StoreError> {
    if entry.c.is_empty() {
        return Err(StoreError::Message("empty command".to_string()));
    }
    let mut encoded = serde_json::to_vec(&StoredLineRef::new(i, entry))?;
    encoded.push(b'\n');
    if encoded.len() > MAX_JSON_LINE_SIZE {
        return Err(StoreError::Message(format!(
            "encoded JSON line for entry {i} is {} bytes; limit is {MAX_JSON_LINE_SIZE}",
            encoded.len()
        )));
    }
    Ok(encoded)
}

fn decode_line(bytes: &[u8]) -> Result<(u64, Entry), serde_json::Error> {
    let line: StoredLine = serde_json::from_slice(bytes)?;
    Ok(line.into_parts())
}

fn make_id(offset: u64, i: u64) -> String {
    format!("{}-{}", radix36(offset), radix36(i))
}

/// Index of the newest row with sequence number `i`. Only reached when the
/// offset in an ID has gone stale (a delete shifted it); `i` never changes,
/// so it's the only thing left to search on.
fn find_by_seq(rows: &[StoredRow], i: u64) -> Option<usize> {
    rows.iter().rposition(|row| row.i == i)
}

fn radix36(mut n: u64) -> String {
    if n == 0 {
        return "0".to_string();
    }
    let digits = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut buf = Vec::new();
    while n > 0 {
        let idx = usize::try_from(n % 36).expect("remainder mod 36 fits in usize");
        buf.push(digits[idx]);
        n /= 36;
    }
    buf.reverse();
    buf.into_iter().map(char::from).collect()
}

/// Parses `offset36-i36` into its parts. Requires lowercase/uppercase ASCII
/// base-36 digits with no sign prefix, returning `None` for malformed IDs.
fn parse_id(id: &str) -> Option<(u64, u64)> {
    let (offset_text, i_text) = id.split_once('-')?;
    let is_b36 = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric());
    if !is_b36(offset_text) || !is_b36(i_text) {
        return None;
    }
    let offset = u64::from_str_radix(offset_text, 36).ok()?;
    let i = u64::from_str_radix(i_text, 36).ok()?;
    Some((offset, i))
}

#[cfg(test)]
mod tests;

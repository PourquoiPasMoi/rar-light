use std::cell::RefCell;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

// ---------- progress / cancellation ----------

pub type EmitFn = Box<dyn Fn(u64, u64, &str) + Send + Sync>;

pub struct Progress {
    total: AtomicU64,
    done: AtomicU64,
    cancel: Arc<AtomicBool>,
    emit: EmitFn,
    last: Mutex<(Instant, String)>,
}

impl Progress {
    pub fn new(cancel: Arc<AtomicBool>, emit: EmitFn) -> Self {
        Self {
            total: AtomicU64::new(0),
            done: AtomicU64::new(0),
            cancel,
            emit,
            last: Mutex::new((Instant::now() - Duration::from_secs(1), String::new())),
        }
    }

    pub fn silent() -> Self {
        Self::new(Arc::new(AtomicBool::new(false)), Box::new(|_, _, _| {}))
    }

    pub fn set_total(&self, total: u64) {
        self.total.store(total, Ordering::Relaxed);
    }

    pub fn current(&self, name: &str) {
        let mut last = self.last.lock().unwrap();
        last.1 = name.to_string();
        drop(last);
        self.maybe_emit(true);
    }

    pub fn add(&self, n: u64) {
        self.done.fetch_add(n, Ordering::Relaxed);
        self.maybe_emit(false);
    }

    fn maybe_emit(&self, force: bool) {
        let mut last = self.last.lock().unwrap();
        if force || last.0.elapsed() >= Duration::from_millis(80) {
            last.0 = Instant::now();
            (self.emit)(self.done.load(Ordering::Relaxed), self.total.load(Ordering::Relaxed), &last.1);
        }
    }

    pub fn finish(&self) {
        let t = self.total.load(Ordering::Relaxed);
        let name = self.last.lock().unwrap().1.clone();
        (self.emit)(t.max(self.done.load(Ordering::Relaxed)), t, &name);
    }

    pub fn check(&self) -> io::Result<()> {
        if self.cancel.load(Ordering::Relaxed) {
            Err(io::Error::other(CancelMarker))
        } else {
            Ok(())
        }
    }
}

#[derive(Debug)]
struct CancelMarker;
impl std::fmt::Display for CancelMarker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("cancelled")
    }
}
impl std::error::Error for CancelMarker {}

pub fn is_cancel(e: &io::Error) -> bool {
    e.get_ref().map(|i| i.is::<CancelMarker>()).unwrap_or(false)
}

/// Counts bytes read into the progress and checks for cancellation.
pub struct ProgressReader<'a, R> {
    inner: R,
    progress: &'a Progress,
}

impl<'a, R: Read> ProgressReader<'a, R> {
    pub fn new(inner: R, progress: &'a Progress) -> Self {
        Self { inner, progress }
    }
}

impl<R: Read> Read for ProgressReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.progress.check()?;
        let n = self.inner.read(buf)?;
        self.progress.add(n as u64);
        Ok(n)
    }
}

// ---------- input: a file, or a split set (.001, .002, ...) ----------

pub trait ReadSeek: Read + io::Seek + Send {}
impl<T: Read + io::Seek + Send> ReadSeek for T {}

/// Parts of a byte-split archive ("name.7z.001", "name.7z.002", ...), or
/// None if `path` isn't the first part of one.
pub fn split_parts(path: &Path) -> Option<Vec<PathBuf>> {
    let name = path.file_name()?.to_string_lossy().into_owned();
    let (base, num) = name.rsplit_once('.')?;
    if num.len() < 3 || !num.chars().all(|c| c.is_ascii_digit()) || num.parse::<u32>().ok()? != 1 {
        return None;
    }
    let width = num.len();
    let dir = path.parent().unwrap_or(Path::new(""));
    let parts: Vec<PathBuf> = (1..)
        .map(|i| dir.join(format!("{base}.{i:0width$}")))
        .take_while(|p| p.is_file())
        .collect();
    Some(parts)
}

/// Read+Seek over several files laid end to end.
pub struct MultiFile {
    files: Vec<(File, u64)>, // (file, start offset)
    len: u64,
    pos: u64,
}

impl MultiFile {
    pub fn open(paths: &[PathBuf]) -> io::Result<Self> {
        let mut files = Vec::new();
        let mut off = 0;
        for p in paths {
            let f = File::open(p)?;
            let l = f.metadata()?.len();
            files.push((f, off));
            off += l;
        }
        Ok(Self { files, len: off, pos: 0 })
    }
}

impl Read for MultiFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        use io::Seek;
        if self.pos >= self.len || buf.is_empty() {
            return Ok(0);
        }
        let idx = self.files.partition_point(|(_, start)| *start <= self.pos) - 1;
        let end = self.files.get(idx + 1).map(|f| f.1).unwrap_or(self.len);
        let (f, start) = &mut self.files[idx];
        f.seek(io::SeekFrom::Start(self.pos - *start))?;
        let want = buf.len().min((end - self.pos) as usize);
        let n = f.read(&mut buf[..want])?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl io::Seek for MultiFile {
    fn seek(&mut self, to: io::SeekFrom) -> io::Result<u64> {
        let p = match to {
            io::SeekFrom::Start(p) => p as i128,
            io::SeekFrom::End(d) => self.len as i128 + d as i128,
            io::SeekFrom::Current(d) => self.pos as i128 + d as i128,
        };
        if p < 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "seek before start"));
        }
        self.pos = p as u64;
        Ok(self.pos)
    }
}

/// Open an archive's bytes, joining split parts transparently.
pub fn open_source(path: &Path) -> io::Result<Box<dyn ReadSeek>> {
    match split_parts(path) {
        Some(parts) if parts.len() > 1 => {
            Ok(Box::new(io::BufReader::with_capacity(256 * 1024, MultiFile::open(&parts)?)))
        }
        _ => Ok(Box::new(io::BufReader::with_capacity(256 * 1024, File::open(path)?))),
    }
}

/// Total size on disk of the archive (all parts).
pub fn archive_disk_size(path: &Path) -> u64 {
    match split_parts(path) {
        Some(parts) if parts.len() > 1 => {
            parts.iter().filter_map(|p| p.metadata().ok()).map(|m| m.len()).sum()
        }
        _ => path.metadata().map(|m| m.len()).unwrap_or(0),
    }
}

// ---------- output ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Overwrite {
    #[default]
    Replace,
    Skip,
    /// Keep both: write "name (1).ext".
    Rename,
}

/// Where extracted bytes go. Thread-local so every backend shares one code
/// path for extract, test (sink) and preview (memory).
enum OutMode {
    Files,
    Sink,
    Memory { limit: usize, buf: Vec<u8> },
}

thread_local! {
    static OUT: RefCell<OutMode> = const { RefCell::new(OutMode::Files) };
}

pub fn with_sink<T>(f: impl FnOnce() -> T) -> T {
    OUT.with(|o| *o.borrow_mut() = OutMode::Sink);
    let r = f();
    OUT.with(|o| *o.borrow_mut() = OutMode::Files);
    r
}

/// Run `f` capturing the first written entry into memory (up to `limit`).
pub fn with_memory<T>(limit: usize, f: impl FnOnce() -> T) -> (T, Vec<u8>) {
    OUT.with(|o| *o.borrow_mut() = OutMode::Memory { limit, buf: Vec::new() });
    let r = f();
    let buf = OUT.with(|o| match std::mem::replace(&mut *o.borrow_mut(), OutMode::Files) {
        OutMode::Memory { buf, .. } => buf,
        _ => Vec::new(),
    });
    (r, buf)
}

pub fn sink_mode() -> bool {
    OUT.with(|o| !matches!(*o.borrow(), OutMode::Files))
}

/// Memory mode limit, if capturing.
pub fn memory_limit() -> Option<usize> {
    OUT.with(|o| match &*o.borrow() {
        OutMode::Memory { limit, .. } => Some(*limit),
        _ => None,
    })
}

fn store_memory(mut data: Vec<u8>) {
    OUT.with(|o| {
        if let OutMode::Memory { limit, buf } = &mut *o.borrow_mut() {
            data.truncate(*limit);
            *buf = data;
        }
    });
}

/// For backends that can only produce a whole buffer (RAR): hand it over and
/// stop the extraction.
pub fn deliver_memory(data: Vec<u8>) -> io::Error {
    store_memory(data);
    io::Error::other(StopMarker)
}

#[derive(Debug)]
struct StopMarker;
impl std::fmt::Display for StopMarker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("stop")
    }
}
impl std::error::Error for StopMarker {}

pub fn is_stop(e: &io::Error) -> bool {
    e.get_ref().map(|i| i.is::<StopMarker>()).unwrap_or(false)
}

pub fn make_dir(path: &Path) -> io::Result<()> {
    if sink_mode() {
        return Ok(());
    }
    fs::create_dir_all(path)
}

/// "file.txt" -> "file (1).txt", first name that doesn't exist yet.
pub fn unique_name(target: &Path) -> PathBuf {
    let stem = target.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = target.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    let parent = target.parent().unwrap_or(Path::new(""));
    (1..).map(|i| parent.join(format!("{stem} ({i}){ext}"))).find(|p| !p.exists()).unwrap()
}

/// Resolve the final path under the overwrite policy; None = skip.
pub fn resolve_target(target: &Path, mode: Overwrite) -> Option<PathBuf> {
    if !target.exists() {
        return Some(target.to_path_buf());
    }
    match mode {
        Overwrite::Replace => Some(target.to_path_buf()),
        Overwrite::Skip => None,
        Overwrite::Rename => Some(unique_name(target)),
    }
}

/// Stream `reader` into `target`. Returns false if skipped.
pub fn write_entry<R: Read>(
    mut reader: R,
    target: &Path,
    overwrite: Overwrite,
    mtime: Option<i64>,
    progress: &Progress,
) -> io::Result<bool> {
    let mut reader = ProgressReader::new(&mut reader, progress);
    if let Some(limit) = memory_limit() {
        let mut buf = Vec::new();
        (&mut reader).take(limit as u64).read_to_end(&mut buf)?;
        store_memory(buf);
        return Err(io::Error::other(StopMarker));
    }
    if sink_mode() {
        io::copy(&mut reader, &mut io::sink())?;
        return Ok(true);
    }
    let Some(target) = resolve_target(target, overwrite) else {
        io::copy(&mut reader, &mut io::sink())?;
        return Ok(false);
    };
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let file = File::create(&target)?;
    let mut out = io::BufWriter::with_capacity(256 * 1024, file);
    let res = io::copy(&mut reader, &mut out).and_then(|_| out.flush());
    if let Err(e) = res {
        drop(out);
        let _ = fs::remove_file(&target);
        return Err(e);
    }
    if let Some(t) = mtime {
        set_mtime(out.get_ref(), t);
    }
    Ok(true)
}

pub fn set_mtime(file: &File, unix: i64) {
    if unix > 0 {
        let _ = file.set_modified(UNIX_EPOCH + Duration::from_secs(unix as u64));
    }
}

/// Join an archive-internal path onto `dest`, refusing anything that could
/// escape it (`..`, absolute paths, drive letters, ADS) and replacing
/// characters Windows does not allow in names.
pub fn safe_join(dest: &Path, rel: &str) -> Option<PathBuf> {
    let mut out = dest.to_path_buf();
    let mut any = false;
    for part in rel.split(['/', '\\']) {
        match part {
            "" | "." => continue,
            ".." => return None,
            _ => {}
        }
        let clean: String = part
            .chars()
            .map(|c| if matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') || (c as u32) < 32 { '_' } else { c })
            .collect();
        let clean = clean.trim_end_matches([' ', '.']);
        if clean.is_empty() {
            continue;
        }
        out.push(clean);
        any = true;
    }
    any.then_some(out)
}

pub fn norm_path(p: &str) -> String {
    p.replace('\\', "/").trim_start_matches('/').to_string()
}

// ---------- time conversions ----------

pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

pub fn civil_to_unix(y: i64, mo: i64, d: i64, h: i64, mi: i64, s: i64) -> i64 {
    days_from_civil(y, mo, d) * 86400 + h * 3600 + mi * 60 + s
}

/// Unix seconds -> (y, m, d, h, mi, s), UTC.
pub fn unix_to_civil(t: i64) -> (i64, i64, i64, i64, i64, i64) {
    let days = t.div_euclid(86400);
    let secs = t.rem_euclid(86400);
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d, secs / 3600, secs % 3600 / 60, secs % 60)
}

/// MS-DOS packed date/time (local time; treated as-is).
pub fn dos_to_unix(dt: u32) -> Option<i64> {
    if dt == 0 {
        return None;
    }
    let time = dt & 0xFFFF;
    let date = dt >> 16;
    Some(civil_to_unix(
        ((date >> 9) & 0x7F) as i64 + 1980,
        ((date >> 5) & 0x0F).max(1) as i64,
        (date & 0x1F).max(1) as i64,
        ((time >> 11) & 0x1F) as i64,
        ((time >> 5) & 0x3F) as i64,
        ((time & 0x1F) * 2) as i64,
    ))
}

/// Seconds to add to UTC to get local wall-clock time (current bias).
pub fn local_offset_secs() -> i64 {
    static OFFSET: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    *OFFSET.get_or_init(|| {
        #[cfg(windows)]
        unsafe {
            use windows_sys::Win32::Foundation::FILETIME;
            use windows_sys::Win32::Storage::FileSystem::FileTimeToLocalFileTime;
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
            let ft = (now + 11_644_473_600) * 10_000_000;
            let utc = FILETIME { dwLowDateTime: ft as u32, dwHighDateTime: (ft >> 32) as u32 };
            let mut local = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
            if FileTimeToLocalFileTime(&utc, &mut local) != 0 {
                let l = ((local.dwHighDateTime as u64) << 32) | local.dwLowDateTime as u64;
                return (l as i64 - ft as i64) / 10_000_000;
            }
            0
        }
        #[cfg(not(windows))]
        0
    })
}

/// DOS timestamps are local wall-clock time; convert to real unix time.
pub fn dos_local_to_unix(dt: u32) -> Option<i64> {
    dos_to_unix(dt).map(|t| t - local_offset_secs())
}

/// Windows FILETIME (100ns since 1601) -> unix seconds.
pub fn filetime_to_unix(ft: u64) -> Option<i64> {
    (ft != 0).then(|| (ft / 10_000_000) as i64 - 11_644_473_600)
}

pub fn system_time_to_unix(t: SystemTime) -> Option<i64> {
    t.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_join_blocks_escape() {
        let d = Path::new("C:\\out");
        assert!(safe_join(d, "../evil").is_none());
        assert!(safe_join(d, "a/../../evil").is_none());
        assert_eq!(safe_join(d, "/abs/x").unwrap(), Path::new("C:\\out\\abs\\x"));
        assert_eq!(safe_join(d, "C:/win").unwrap(), Path::new("C:\\out\\C_\\win"));
        assert_eq!(safe_join(d, "f.txt:ads").unwrap(), Path::new("C:\\out\\f.txt_ads"));
    }

    #[test]
    fn civil_roundtrip() {
        for t in [0i64, 951782400, 1700000000, 4102444800] {
            let (y, m, d, h, mi, s) = unix_to_civil(t);
            assert_eq!(civil_to_unix(y, m, d, h, mi, s), t);
        }
    }
}

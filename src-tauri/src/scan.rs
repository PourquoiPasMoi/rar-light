//! Finds every archive on the PC's drives, for the start screen.
//!
//! Many threads walk the folder tree at once with FindFirstFileExW
//! (FindExInfoBasic + FIND_FIRST_EX_LARGE_FETCH: names, sizes and dates come
//! straight from the directory listing, no per-file calls). No admin rights
//! are needed. Results stream to the UI in small batches and are cached so the
//! next start shows them instantly.

use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Extensions listed in the library. Disk images, installers' .cab files and
/// Java/Android packages are left out: they are rarely what people look for
/// and would bury the real archives.
const EXTS: &[&str] = &["rar", "zip", "7z", "tar", "gz", "tgz", "bz2", "tbz2", "xz", "txz", "zst", "tzst", "001", "cbz", "cbr"];

/// Folder names never entered: system areas, caches and dependency trees.
const SKIP_ANYWHERE: &[&str] = &[
    "$recycle.bin",
    "system volume information",
    "$winreagent",
    "$windows.~bt",
    "$windows.~ws",
    "windowsapps",
    "node_modules",
    ".git",
    ".cargo",
    ".rustup",
    "winsxs",
];
/// Skipped only right under a drive root.
const SKIP_AT_ROOT: &[&str] = &["windows", "recovery", "config.msi", "msocache", "perflogs"];

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Found {
    pub path: String,
    pub size: u64,
    /// Unix seconds.
    pub modified: i64,
}

#[derive(Serialize, Clone, Debug)]
pub struct Drive {
    pub root: String,
    pub label: String,
    pub kind: String, // "fixed" | "removable"
    pub total: u64,
    pub free: u64,
}

#[derive(Serialize, Deserialize, Default)]
pub struct Library {
    pub scanned_at: i64,
    pub roots: Vec<String>,
    pub items: Vec<Found>,
    pub files_seen: u64,
    pub seconds: f64,
    /// Read from the NTFS file table (admin) rather than by walking folders.
    #[serde(default)]
    pub fast: bool,
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

#[cfg(windows)]
pub fn drives() -> Vec<Drive> {
    use windows_sys::Win32::Storage::FileSystem::*;
    let mask = unsafe { GetLogicalDrives() };
    let mut out = Vec::new();
    for i in 0..26u32 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let root = format!("{}:\\", (b'A' + i as u8) as char);
        let w = wide(&root);
        let kind = match unsafe { GetDriveTypeW(w.as_ptr()) } {
            2 => "removable",
            3 => "fixed",
            _ => continue, // network, optical, RAM disks
        };
        let mut label = vec![0u16; 261];
        let ok = unsafe {
            GetVolumeInformationW(
                w.as_ptr(),
                label.as_mut_ptr(),
                label.len() as u32,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                0,
            )
        };
        if ok == 0 {
            continue; // empty card reader slot and similar
        }
        let end = label.iter().position(|c| *c == 0).unwrap_or(0);
        let (mut free, mut total, mut _all_free) = (0u64, 0u64, 0u64);
        unsafe { GetDiskFreeSpaceExW(w.as_ptr(), &mut free, &mut total, &mut _all_free) };
        out.push(Drive { root, label: String::from_utf16_lossy(&label[..end]), kind: kind.into(), total, free });
    }
    out
}

#[cfg(not(windows))]
pub fn drives() -> Vec<Drive> {
    vec![Drive { root: "/".into(), label: String::new(), kind: "fixed".into(), total: 0, free: 0 }]
}

fn wanted(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let Some((stem, ext)) = lower.rsplit_once('.') else { return false };
    if !EXTS.contains(&ext) {
        return false;
    }
    // Volume sets: list only the first part.
    if ext == "rar" {
        if let Some((_, part)) = stem.rsplit_once(".part") {
            if !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()) {
                return part.trim_start_matches('0') == "1";
            }
        }
    }
    true
}

fn skip_dir(name: &str, at_root: bool) -> bool {
    let lower = name.to_ascii_lowercase();
    SKIP_ANYWHERE.contains(&lower.as_str()) || (at_root && SKIP_AT_ROOT.contains(&lower.as_str()))
}

pub struct Progress {
    pub dirs: AtomicU64,
    pub files: AtomicU64,
    pub found: Mutex<Vec<Found>>,
}

/// List one folder: subfolders go back to `queue`, matching files to `found`.
#[cfg(windows)]
fn list_dir(dir: &Path, at_root: bool, queue: &mut Vec<(PathBuf, bool)>, prog: &Progress) {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::*;
    let pattern = {
        let s = dir.to_string_lossy();
        let base = if s.starts_with(r"\\?\") { s.into_owned() } else { format!(r"\\?\{s}") };
        format!("{}\\*", base.trim_end_matches('\\'))
    };
    let w = wide(&pattern);
    let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
    let h = unsafe {
        FindFirstFileExW(
            w.as_ptr(),
            FindExInfoBasic,
            &mut data as *mut _ as *mut _,
            FindExSearchNameMatch,
            std::ptr::null(),
            FIND_FIRST_EX_LARGE_FETCH,
        )
    };
    if h == INVALID_HANDLE_VALUE {
        return; // no access, gone, etc.
    }
    prog.dirs.fetch_add(1, Ordering::Relaxed);
    let mut files = 0u64;
    let mut hits = Vec::new();
    loop {
        let len = data.cFileName.iter().position(|c| *c == 0).unwrap_or(data.cFileName.len());
        let name = String::from_utf16_lossy(&data.cFileName[..len]);
        let attrs = data.dwFileAttributes;
        if name != "." && name != ".." && attrs & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
            if attrs & FILE_ATTRIBUTE_DIRECTORY != 0 {
                if !skip_dir(&name, at_root) {
                    queue.push((dir.join(&name), false));
                }
            } else {
                files += 1;
                if wanted(&name) {
                    let size = ((data.nFileSizeHigh as u64) << 32) | data.nFileSizeLow as u64;
                    let ft = ((data.ftLastWriteTime.dwHighDateTime as u64) << 32) | data.ftLastWriteTime.dwLowDateTime as u64;
                    let modified = (ft / 10_000_000) as i64 - 11_644_473_600;
                    let path = dir.join(&name).to_string_lossy().trim_start_matches(r"\\?\").to_string();
                    hits.push(Found { path, size, modified });
                }
            }
        }
        if unsafe { FindNextFileW(h, &mut data) } == 0 {
            break;
        }
    }
    unsafe { FindClose(h) };
    prog.files.fetch_add(files, Ordering::Relaxed);
    if !hits.is_empty() {
        prog.found.lock().unwrap().extend(hits);
    }
}

#[cfg(not(windows))]
fn list_dir(dir: &Path, at_root: bool, queue: &mut Vec<(PathBuf, bool)>, prog: &Progress) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    prog.dirs.fetch_add(1, Ordering::Relaxed);
    for e in rd.flatten() {
        let Ok(ft) = e.file_type() else { continue };
        let name = e.file_name().to_string_lossy().into_owned();
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            if !skip_dir(&name, at_root) {
                queue.push((e.path(), false));
            }
        } else {
            prog.files.fetch_add(1, Ordering::Relaxed);
            if wanted(&name) {
                let m = e.metadata().ok();
                let modified = m
                    .as_ref()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs() as i64)
                    .unwrap_or(0);
                prog.found.lock().unwrap().push(Found {
                    path: e.path().to_string_lossy().into_owned(),
                    size: m.map(|m| m.len()).unwrap_or(0),
                    modified,
                });
            }
        }
    }
}


// ---------- fast path: read the NTFS file table directly ----------
//
// With admin rights the volume can be opened and its master file table
// listed in one pass (FSCTL_ENUM_USN_DATA), like WizTree and Everything do:
// seconds instead of minutes. Only the archives' sizes and dates are then
// read one by one. Without admin rights, or on FAT/exFAT drives, scan()
// falls back to walking folders.

#[cfg(windows)]
fn is_ntfs(root: &str) -> bool {
    use windows_sys::Win32::Storage::FileSystem::GetVolumeInformationW;
    let w = wide(root);
    let mut fs = vec![0u16; 64];
    let ok = unsafe {
        GetVolumeInformationW(w.as_ptr(), std::ptr::null_mut(), 0, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), fs.as_mut_ptr(), fs.len() as u32)
    };
    let end = fs.iter().position(|c| *c == 0).unwrap_or(0);
    ok != 0 && String::from_utf16_lossy(&fs[..end]).eq_ignore_ascii_case("NTFS")
}

/// List all archives on one NTFS drive from its file table. None when the
/// volume can't be opened that way (no admin rights, not NTFS, error).
#[cfg(windows)]
fn scan_mft(root: &str, cancel: &AtomicBool, prog: &Progress) -> Option<()> {
    use std::collections::HashMap;
    use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_READ, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::*;
    use windows_sys::Win32::System::Ioctl::{FSCTL_ENUM_USN_DATA, MFT_ENUM_DATA_V0};
    use windows_sys::Win32::System::IO::DeviceIoControl;

    if !is_ntfs(root) {
        return None;
    }
    let letter = root.trim_end_matches('\\');
    let volume = wide(&format!(r"\\.\{letter}"));
    let h = unsafe {
        CreateFileW(volume.as_ptr(), GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE, std::ptr::null(), OPEN_EXISTING, 0, std::ptr::null_mut())
    };
    if h == INVALID_HANDLE_VALUE {
        return None;
    }
    const ID_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;
    // Folders: id -> (parent id, name, skip). Matching files: (parent, name).
    let mut dirs: HashMap<u64, (u64, String)> = HashMap::with_capacity(1 << 18);
    let mut hits: Vec<(u64, String)> = Vec::new();
    let mut files = 0u64;
    let mut buf = vec![0u8; 1 << 20];
    let mut med = MFT_ENUM_DATA_V0 { StartFileReferenceNumber: 0, LowUsn: 0, HighUsn: i64::MAX };
    let mut ok_any = false;
    loop {
        if cancel.load(Ordering::Relaxed) {
            unsafe { CloseHandle(h) };
            return Some(());
        }
        let mut got = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                h,
                FSCTL_ENUM_USN_DATA,
                &med as *const _ as *const _,
                std::mem::size_of::<MFT_ENUM_DATA_V0>() as u32,
                buf.as_mut_ptr() as *mut _,
                buf.len() as u32,
                &mut got,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 || got <= 8 {
            break; // ERROR_HANDLE_EOF at the end, or not supported
        }
        ok_any = true;
        med.StartFileReferenceNumber = u64::from_le_bytes(buf[..8].try_into().unwrap());
        let mut off = 8usize;
        while off + 60 <= got as usize {
            let rec = &buf[off..];
            let len = u32::from_le_bytes(rec[0..4].try_into().unwrap()) as usize;
            if len == 0 || off + len > got as usize {
                break;
            }
            let major = u16::from_le_bytes(rec[4..6].try_into().unwrap());
            if major == 2 {
                let id = u64::from_le_bytes(rec[8..16].try_into().unwrap()) & ID_MASK;
                let parent = u64::from_le_bytes(rec[16..24].try_into().unwrap()) & ID_MASK;
                let attrs = u32::from_le_bytes(rec[52..56].try_into().unwrap());
                let name_len = u16::from_le_bytes(rec[56..58].try_into().unwrap()) as usize;
                let name_off = u16::from_le_bytes(rec[58..60].try_into().unwrap()) as usize;
                if name_off + name_len <= len {
                    let units: Vec<u16> = rec[name_off..name_off + name_len].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                    let name = String::from_utf16_lossy(&units);
                    if attrs & FILE_ATTRIBUTE_DIRECTORY != 0 {
                        if attrs & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
                            dirs.insert(id, (parent, name));
                        }
                    } else {
                        files += 1;
                        if attrs & FILE_ATTRIBUTE_REPARSE_POINT == 0 && wanted(&name) {
                            hits.push((parent, name));
                        }
                    }
                }
            }
            off += len;
        }
    }
    unsafe { CloseHandle(h) };
    if !ok_any {
        return None;
    }
    prog.files.fetch_add(files, Ordering::Relaxed);
    prog.dirs.fetch_add(dirs.len() as u64, Ordering::Relaxed);

    // Resolve folder paths (cached), applying the same skip rules as the walk.
    const ROOT_ID: u64 = 5;
    let mut cache: HashMap<u64, Option<String>> = HashMap::new();
    fn resolve(id: u64, dirs: &HashMap<u64, (u64, String)>, cache: &mut HashMap<u64, Option<String>>, root: &str, depth: usize) -> Option<String> {
        if id == ROOT_ID {
            return Some(root.trim_end_matches('\\').to_string());
        }
        if let Some(c) = cache.get(&id) {
            return c.clone();
        }
        let result = (|| {
            if depth > 400 {
                return None;
            }
            let (parent, name) = dirs.get(&id)?;
            if skip_dir(name, *parent == ROOT_ID) {
                return None;
            }
            let base = resolve(*parent, dirs, cache, root, depth + 1)?;
            Some(format!("{base}\\{name}"))
        })();
        cache.insert(id, result.clone());
        result
    }
    let mut found = Vec::new();
    for (parent, name) in hits {
        let Some(dir) = resolve(parent, &dirs, &mut cache, root, 0) else { continue };
        let path = format!("{dir}\\{name}");
        let w = wide(&path);
        let mut data: WIN32_FILE_ATTRIBUTE_DATA = unsafe { std::mem::zeroed() };
        if unsafe { GetFileAttributesExW(w.as_ptr(), GetFileExInfoStandard, &mut data as *mut _ as *mut _) } == 0 {
            continue;
        }
        let size = ((data.nFileSizeHigh as u64) << 32) | data.nFileSizeLow as u64;
        let ft = ((data.ftLastWriteTime.dwHighDateTime as u64) << 32) | data.ftLastWriteTime.dwLowDateTime as u64;
        found.push(Found { path, size, modified: (ft / 10_000_000) as i64 - 11_644_473_600 });
        if found.len() >= 256 {
            prog.found.lock().unwrap().append(&mut found);
        }
    }
    prog.found.lock().unwrap().append(&mut found);
    Some(())
}

#[cfg(not(windows))]
fn scan_mft(_root: &str, _cancel: &AtomicBool, _prog: &Progress) -> Option<()> {
    None
}

/// True when this process runs with admin rights (so scan_mft can work).
pub fn elevated() -> bool {
    #[cfg(windows)]
    unsafe {
        windows_sys::Win32::UI::Shell::IsUserAnAdmin() != 0
    }
    #[cfg(not(windows))]
    false
}

/// Walk all `roots` with a pool of threads. `tick` is called about every
/// 150 ms with the files found since the last call and the running counts.
pub fn scan(
    roots: &[String],
    cancel: &AtomicBool,
    mut tick: impl FnMut(Vec<Found>, u64, u64),
) -> Option<Library> {
    let started = Instant::now();
    let prog = Arc::new(Progress { dirs: AtomicU64::new(0), files: AtomicU64::new(0), found: Mutex::new(Vec::new()) });
    // (queue of folders, number of workers busy)
    let work = Arc::new((Mutex::new((VecDeque::<(PathBuf, bool)>::new(), 0usize)), Condvar::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let mut handles = Vec::new();
    let fast = elevated();
    {
        let mut q = work.0.lock().unwrap();
        for r in roots {
            if fast {
                // Counted as busy so the walkers wait for a possible fallback.
                q.1 += 1;
                let (work, prog, stop, root) = (work.clone(), prog.clone(), stop.clone(), r.clone());
                handles.push(std::thread::spawn(move || {
                    let done = scan_mft(&root, &stop, &prog).is_some();
                    let (lock, cv) = &*work;
                    let mut q = lock.lock().unwrap();
                    if !done {
                        q.0.push_back((PathBuf::from(root), true));
                    }
                    q.1 -= 1;
                    cv.notify_all();
                }));
            } else {
                q.0.push_back((PathBuf::from(r), true));
            }
        }
    }
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(4, 16);
    for _ in 0..threads {
        let work = work.clone();
        let prog = prog.clone();
        let stop = stop.clone();
        handles.push(std::thread::spawn(move || {
            let mut local = Vec::new();
            loop {
                let next = {
                    let (lock, cv) = &*work;
                    let mut q = lock.lock().unwrap();
                    loop {
                        if stop.load(Ordering::Relaxed) {
                            return;
                        }
                        if let Some(job) = q.0.pop_front() {
                            q.1 += 1;
                            break job;
                        }
                        if q.1 == 0 {
                            cv.notify_all();
                            return; // queue empty and nobody can add more
                        }
                        q = cv.wait_timeout(q, Duration::from_millis(50)).unwrap().0;
                    }
                };
                list_dir(&next.0, next.1, &mut local, &prog);
                let (lock, cv) = &*work;
                let mut q = lock.lock().unwrap();
                // Depth-first-ish: new folders to the front keeps the queue small.
                for job in local.drain(..) {
                    q.0.push_front(job);
                }
                q.1 -= 1;
                cv.notify_all();
            }
        }));
    }

    let mut all: Vec<Found> = Vec::new();
    loop {
        std::thread::sleep(Duration::from_millis(150));
        let batch: Vec<Found> = std::mem::take(&mut *prog.found.lock().unwrap());
        all.extend(batch.iter().cloned());
        tick(batch, prog.files.load(Ordering::Relaxed), prog.dirs.load(Ordering::Relaxed));
        if cancel.load(Ordering::Relaxed) {
            stop.store(true, Ordering::Relaxed);
            work.1.notify_all();
            for h in handles {
                let _ = h.join();
            }
            return None;
        }
        if handles.iter().all(|h| h.is_finished()) {
            break;
        }
    }
    for h in handles {
        let _ = h.join();
    }
    let rest: Vec<Found> = std::mem::take(&mut *prog.found.lock().unwrap());
    all.extend(rest.iter().cloned());
    tick(rest, prog.files.load(Ordering::Relaxed), prog.dirs.load(Ordering::Relaxed));
    all.sort_by(|a, b| b.size.cmp(&a.size));
    Some(Library {
        scanned_at: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0),
        roots: roots.to_vec(),
        items: all,
        files_seen: prog.files.load(Ordering::Relaxed),
        seconds: started.elapsed().as_secs_f64(),
        fast,
    })
}

pub fn load(file: &Path) -> Option<Library> {
    let bytes = std::fs::read(file).ok()?;
    let mut lib: Library = serde_json::from_slice(&bytes).ok()?;
    // Drop files deleted since the scan (cheap: one metadata call each).
    lib.items.retain(|f| Path::new(&f.path).is_file());
    Some(lib)
}

pub fn save(file: &Path, lib: &Library) {
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(json) = serde_json::to_vec(lib) {
        let tmp = file.with_extension("tmp");
        if std::fs::write(&tmp, json).is_ok() {
            let _ = std::fs::rename(&tmp, file);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_archives_and_first_volumes() {
        assert!(wanted("photos.zip"));
        assert!(wanted("Backup.TAR.GZ"));
        assert!(wanted("movie.part1.rar"));
        assert!(wanted("movie.part01.rar"));
        assert!(!wanted("movie.part02.rar"));
        assert!(wanted("set.7z.001"));
        assert!(!wanted("notes.txt"));
        assert!(!wanted("driver.cab"));
    }

    #[test]
    fn finds_files_in_a_tree() {
        let root = std::env::temp_dir().join("rar-light-scan-test");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("a/b/node_modules")).unwrap();
        std::fs::write(root.join("a/one.zip"), b"x").unwrap();
        std::fs::write(root.join("a/b/two.7z"), b"xy").unwrap();
        std::fs::write(root.join("a/b/node_modules/skip.zip"), b"x").unwrap();
        std::fs::write(root.join("a/b/readme.txt"), b"x").unwrap();
        let cancel = AtomicBool::new(false);
        let lib = scan(&[root.to_string_lossy().into_owned()], &cancel, |_, _, _| {}).unwrap();
        let mut names: Vec<String> = lib.items.iter().map(|f| Path::new(&f.path).file_name().unwrap().to_string_lossy().into_owned()).collect();
        names.sort();
        assert_eq!(names, vec!["one.zip", "two.7z"]);
        assert_eq!(lib.files_seen, 3);
    }

    /// Whole-PC timing check: cargo test --lib scan_all -- --ignored --nocapture
    #[test]
    #[ignore]
    fn scan_all() {
        let roots: Vec<String> = drives().into_iter().map(|d| d.root).collect();
        let cancel = AtomicBool::new(false);
        let lib = scan(&roots, &cancel, |_, _, _| {}).unwrap();
        println!("{:?}: {} archives, {} files seen, {:.1}s", roots, lib.items.len(), lib.files_seen, lib.seconds);
    }
}

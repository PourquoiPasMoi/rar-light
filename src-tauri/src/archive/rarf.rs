//! RAR (v1.5 – v7) via the official UnRAR library (extraction only).
//! RARLAB's UnRAR license permits using it to extract RAR archives.

use super::util::{self, Progress};
use super::{rar5, ArcError, Entry, ExtractOptions, Listing, Result};
use std::path::Path;
use unrar::error::{Code, UnrarError};
use unrar::Archive;

fn map_err(e: UnrarError) -> ArcError {
    match e.code {
        Code::MissingPassword => ArcError::password_required(),
        Code::BadPassword => ArcError::bad_password(),
        Code::BadData => ArcError::new("CORRUPT", "CRC error: the archive is damaged (or the password is wrong)."),
        Code::BadArchive | Code::UnknownFormat => ArcError::new("CORRUPT", "The archive is damaged or not a RAR archive."),
        Code::EOpen => ArcError::new("IO", "Cannot open the archive (or a volume is missing)."),
        Code::ECreate => ArcError::new("IO", "Cannot create an output file."),
        Code::EWrite => ArcError::new("IO", "Write error (disk full?)."),
        _ => ArcError::new("RAR", format!("{e}")),
    }
}

fn archive<'a>(path: &'a Path, password: Option<&'a str>) -> Archive<'a> {
    let a = match password {
        Some(pw) if !pw.is_empty() => Archive::with_password(path, pw),
        _ => Archive::new(path),
    };
    // For volume sets always start from the first part.
    if a.is_multipart() {
        a.as_first_part()
    } else {
        a
    }
}

fn volume_count(path: &Path) -> u32 {
    let a = Archive::new(path);
    if !a.is_multipart() {
        return 1;
    }
    (1..1000).take_while(|&n| a.nth_part(n).map(|p| p.is_file()).unwrap_or(false)).count().max(1) as u32
}

pub fn list(path: &Path, password: Option<&str>) -> Result<Listing> {
    let open = archive(path, password).open_for_listing().map_err(map_err)?;
    let mut listing = Listing {
        solid: open.is_solid(),
        encrypted_headers: open.has_encrypted_headers(),
        recovery_record: open.has_recovery_record(),
        locked: open.is_locked(),
        ..Default::default()
    };
    let has_comment = open.has_comment();
    for h in open {
        let h = h.map_err(map_err)?;
        listing.entries.push(Entry {
            path: util::norm_path(&h.filename.to_string_lossy()),
            size: Some(h.unpacked_size),
            packed: None,
            modified: util::dos_local_to_unix(h.file_time),
            is_dir: h.is_directory(),
            encrypted: h.is_encrypted(),
        });
    }
    match rar5::parse(path, password) {
        Ok(Some(p)) => {
            listing.comment = p.comment(path, password);
            listing.edit_rebuilds = p.is_solid();
        }
        _ => {
            if has_comment {
                listing.comment = rar4_comment(path);
            }
            listing.edit_rebuilds = true; // RAR 4.x
        }
    }
    listing.volumes = volume_count(path);
    Ok(listing)
}

/// Entries larger than this are staged through a temp file for previews,
/// instead of being decoded into RAM whole.
const MAX_IN_MEMORY: u64 = 256 << 20;

pub fn extract(path: &Path, opts: &ExtractOptions) -> Result<u64> {
    let mut open = archive(path, opts.password.as_deref()).open_for_processing().map_err(map_err)?;
    let mut count = 0;
    while let Some(header) = open.read_header().map_err(map_err)? {
        opts.progress.check()?;
        let entry = header.entry();
        let name = util::norm_path(&entry.filename.to_string_lossy());
        let size = entry.unpacked_size;
        let mtime = util::dos_local_to_unix(entry.file_time);
        let encrypted = entry.is_encrypted();
        let is_dir = entry.is_directory();

        let target = opts.selection.contains(&name).then(|| opts.target_for(&name)).flatten();
        let Some(target) = target else {
            // Solid archives still decode skipped files; the library does
            // that internally on skip.
            open = header.skip().map_err(map_err)?;
            continue;
        };
        if encrypted && opts.password.as_deref().unwrap_or("").is_empty() {
            return Err(ArcError::password_required());
        }
        opts.progress.current(&name);

        // Preview: capture into memory and stop.
        if let Some(limit) = util::memory_limit() {
            if is_dir {
                open = header.skip().map_err(map_err)?;
                continue;
            }
            let data = if size <= MAX_IN_MEMORY {
                header.read().map_err(map_err)?.0
            } else {
                let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
                let tmp = std::env::temp_dir().join(format!("rar-light-preview-{}-{stamp}", std::process::id()));
                header.extract_to(&tmp).map_err(map_err)?;
                let mut buf = Vec::new();
                let f = std::fs::File::open(&tmp)?;
                std::io::Read::read_to_end(&mut std::io::Read::take(f, limit as u64), &mut buf)?;
                let _ = std::fs::remove_file(&tmp);
                buf
            };
            return Err(util::deliver_memory(data).into());
        }

        if is_dir {
            util::make_dir(&target)?;
            open = header.skip().map_err(map_err)?;
            continue;
        }
        let Some(target) = util::resolve_target(&target, opts.overwrite) else {
            open = header.skip().map_err(map_err)?;
            opts.progress.add(size);
            continue;
        };
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        open = header.extract_to(&target).map_err(map_err)?;
        if let (Some(t), Ok(f)) = (mtime, std::fs::File::options().write(true).open(&target)) {
            util::set_mtime(&f, t);
        }
        opts.progress.add(size);
        count += 1;
    }
    Ok(count)
}

pub fn test(path: &Path, password: Option<&str>, progress: &Progress) -> Result<u64> {
    let mut open = archive(path, password).open_for_processing().map_err(map_err)?;
    let mut count = 0;
    while let Some(header) = open.read_header().map_err(map_err)? {
        progress.check()?;
        let entry = header.entry();
        if entry.is_encrypted() && password.unwrap_or("").is_empty() {
            return Err(ArcError::password_required());
        }
        let size = entry.unpacked_size;
        progress.current(&util::norm_path(&entry.filename.to_string_lossy()));
        open = header.test().map_err(map_err)?;
        progress.add(size);
        count += 1;
    }
    Ok(count)
}

/// RAR 4.x comments are stored compressed; ask the UnRAR library for them.
#[cfg(not(any(target_os = "linux", target_os = "netbsd")))]
fn rar4_comment(path: &Path) -> Option<String> {
    use unrar_sys::*;
    #[cfg(windows)]
    let wide: Vec<WCHAR> = {
        use std::os::windows::ffi::OsStrExt;
        path.as_os_str().encode_wide().chain(Some(0)).collect()
    };
    #[cfg(not(windows))]
    let wide: Vec<WCHAR> = path.to_string_lossy().chars().map(|c| c as WCHAR).chain(Some(0)).collect();
    let mut buf: Vec<WCHAR> = vec![0; 64 * 1024];
    let mut data = OpenArchiveDataEx::new(wide.as_ptr(), RAR_OM_LIST);
    data.comment_buffer_w = buf.as_mut_ptr();
    data.comment_buffer_size = buf.len() as _;
    unsafe {
        let h = RAROpenArchiveEx(&data);
        if h.is_null() {
            return None;
        }
        RARCloseArchive(h);
    }
    if data.comment_state != 1 {
        return None;
    }
    let end = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
    #[cfg(windows)]
    let s = String::from_utf16_lossy(&buf[..end]);
    #[cfg(not(windows))]
    let s: String = buf[..end].iter().filter_map(|c| char::from_u32(*c as u32)).collect();
    Some(s.trim().to_string()).filter(|s| !s.is_empty())
}

#[cfg(any(target_os = "linux", target_os = "netbsd"))]
fn rar4_comment(_path: &Path) -> Option<String> {
    None
}

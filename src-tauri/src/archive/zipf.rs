//! ZIP (and JAR/APK/DOCX/... which are ZIPs), including AES and ZipCrypto.

use super::util;
use super::{ArcError, Entry, ExtractOptions, Listing, Result};
use std::path::Path;
use zip::result::ZipError;
use zip::ZipArchive;

pub(super) fn map_err(e: ZipError) -> ArcError {
    match e {
        ZipError::InvalidPassword => ArcError::bad_password(),
        ZipError::UnsupportedArchive(m) if m.contains("assword") => ArcError::password_required(),
        ZipError::Io(io) => io.into(),
        other => ArcError::new("ZIP", other.to_string()),
    }
}

pub(super) fn open(path: &Path) -> Result<ZipArchive<Box<dyn util::ReadSeek>>> {
    ZipArchive::new(util::open_source(path)?).map_err(map_err)
}

fn to_unix(dt: Option<zip::DateTime>) -> Option<i64> {
    let d = dt?;
    if d.year() < 1980 || d.month() == 0 {
        return None;
    }
    Some(util::civil_to_unix(
        d.year() as i64,
        d.month() as i64,
        d.day().max(1) as i64,
        d.hour() as i64,
        d.minute() as i64,
        d.second() as i64,
    ) - util::local_offset_secs())
}

pub fn list(path: &Path) -> Result<Listing> {
    let mut z = open(path)?;
    let mut entries = Vec::with_capacity(z.len());
    for i in 0..z.len() {
        let f = z.by_index_raw(i).map_err(map_err)?;
        let name = f.name().map(|n| n.into_owned()).unwrap_or_default();
        entries.push(Entry {
            path: util::norm_path(&name),
            size: Some(f.size()),
            packed: Some(f.compressed_size()),
            modified: to_unix(f.last_modified()),
            is_dir: f.is_dir(),
            encrypted: f.encrypted(),
        });
    }
    let comment = String::from_utf8_lossy(z.comment()).trim().to_string();
    Ok(Listing { entries, comment: (!comment.is_empty()).then_some(comment), ..Default::default() })
}

pub fn extract(path: &Path, opts: &ExtractOptions) -> Result<u64> {
    let mut z = open(path)?;
    // Progress total = uncompressed size of the selection.
    let mut total = 0;
    for i in 0..z.len() {
        if let Ok(f) = z.by_index_raw(i) {
            if opts.selection.contains(&util::norm_path(&f.name().unwrap_or_default())) {
                total += f.size();
            }
        }
    }
    opts.progress.set_total(total);

    let mut count = 0;
    for i in 0..z.len() {
        opts.progress.check()?;
        let (name, encrypted) = {
            let f = z.by_index_raw(i).map_err(map_err)?;
            (util::norm_path(&f.name().unwrap_or_default()), f.encrypted())
        };
        if !opts.selection.contains(&name) {
            continue;
        }
        let Some(target) = opts.target_for(&name) else { continue };
        let f = if encrypted {
            match opts.password.as_deref() {
                Some(pw) if !pw.is_empty() => z.by_index_decrypt(i, pw.as_bytes()).map_err(map_err)?,
                _ => return Err(ArcError::password_required()),
            }
        } else {
            z.by_index(i).map_err(map_err)?
        };
        opts.progress.current(&name);
        if f.is_dir() {
            util::make_dir(&target)?;
            continue;
        }
        let mtime = to_unix(f.last_modified());
        if util::write_entry(f, &target, opts.overwrite, mtime, opts.progress)? {
            count += 1;
        }
    }
    Ok(count)
}

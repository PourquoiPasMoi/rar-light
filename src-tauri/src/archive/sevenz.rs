//! 7z (LZMA, LZMA2, PPMd, BZip2, Deflate, Zstd, Brotli, LZ4, BCJ filters, AES-256).

use super::util;
use super::{ArcError, Entry, ExtractOptions, Listing, Result};
use sevenz_rust2::{Archive, ArchiveReader, EntryDecision, Error, Password};
use std::path::Path;

pub(super) fn map_err(e: Error) -> ArcError {
    match e {
        Error::PasswordRequired => ArcError::password_required(),
        Error::MaybeBadPassword(_) => ArcError::bad_password(),
        Error::ChecksumVerificationFailed => ArcError::new("CORRUPT", "CRC error: the archive is damaged (or the password is wrong)."),
        Error::Io(io, _) | Error::FileOpen(io, _) => io.into(),
        other => ArcError::new("7Z", other.to_string()),
    }
}

fn password(p: Option<&str>) -> Password {
    match p {
        Some(p) if !p.is_empty() => Password::new(p),
        _ => Password::empty(),
    }
}

fn entry_mtime(e: &sevenz_rust2::ArchiveEntry) -> Option<i64> {
    e.has_last_modified_date
        .then(|| util::filetime_to_unix(u64::from(e.last_modified_date)))
        .flatten()
}

pub fn list(path: &Path, pw: Option<&str>) -> Result<Listing> {
    let archive = Archive::read(&mut util::open_source(path)?, &password(pw)).map_err(map_err)?;
    let entries = archive
        .files
        .iter()
        .enumerate()
        .map(|(i, f)| Entry {
            path: util::norm_path(f.name()),
            size: Some(f.size),
            packed: (f.compressed_size > 0).then_some(f.compressed_size),
            modified: entry_mtime(f),
            is_dir: f.is_directory(),
            encrypted: archive.is_file_encrypted(i),
        })
        .collect();
    Ok(Listing { entries, solid: archive.is_solid, ..Default::default() })
}

pub fn extract(path: &Path, opts: &ExtractOptions) -> Result<u64> {
    let pw = password(opts.password.as_deref());
    let file = util::open_source(path)?;
    let mut reader = ArchiveReader::new(file, pw).map_err(map_err)?;

    let archive = reader.archive();
    if opts.password.as_deref().unwrap_or("").is_empty()
        && (0..archive.files.len()).any(|i| archive.is_file_encrypted(i))
    {
        return Err(ArcError::password_required());
    }
    let total: u64 = archive
        .files
        .iter()
        .filter(|f| opts.selection.contains(&util::norm_path(f.name())))
        .map(|f| f.size)
        .sum();
    opts.progress.set_total(total);

    let mut count = 0u64;
    let mut failure: Option<ArcError> = None;
    let res = reader.for_each_entries_with_decision(|entry, data| {
        let name = util::norm_path(entry.name());
        if !opts.selection.contains(&name) {
            // Solid blocks must still be decoded through; Continue drains it.
            return Ok(EntryDecision::Continue);
        }
        let Some(target) = opts.target_for(&name) else {
            return Ok(EntryDecision::Continue);
        };
        opts.progress.current(&name);
        if entry.is_directory() {
            if let Err(e) = util::make_dir(&target) {
                failure = Some(e.into());
                return Ok(EntryDecision::Stop);
            }
            return Ok(EntryDecision::Continue);
        }
        match util::write_entry(data, &target, opts.overwrite, entry_mtime(entry), opts.progress) {
            Ok(true) => count += 1,
            Ok(false) => {}
            Err(e) => {
                failure = Some(e.into());
                return Ok(EntryDecision::Stop);
            }
        }
        Ok(EntryDecision::Continue)
    });
    if let Some(f) = failure {
        return Err(f);
    }
    res.map_err(map_err)?;
    Ok(count)
}

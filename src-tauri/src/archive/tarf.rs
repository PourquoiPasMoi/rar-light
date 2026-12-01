//! TAR, plain or wrapped in gz/bz2/xz/zst.

use super::util;
use super::{Entry, ExtractOptions, Listing, Result};
use std::io::Read;
use tar::EntryType;

pub fn list<R: Read>(r: R) -> Result<Listing> {
    let mut ar = tar::Archive::new(r);
    let mut entries = Vec::new();
    for e in ar.entries()? {
        let e = e?;
        let h = e.header();
        let kind = h.entry_type();
        if !(kind.is_file() || kind.is_dir() || kind == EntryType::Continuous || kind == EntryType::GNUSparse) {
            continue;
        }
        let path = util::norm_path(&e.path()?.to_string_lossy());
        entries.push(Entry {
            path,
            size: Some(e.size()),
            packed: None,
            modified: h.mtime().ok().map(|t| t as i64),
            is_dir: kind.is_dir(),
            encrypted: false,
        });
    }
    Ok(Listing { entries, solid: true, ..Default::default() })
}

pub fn extract<R: Read>(r: R, opts: &ExtractOptions) -> Result<u64> {
    let mut ar = tar::Archive::new(r);
    let mut count = 0;
    for e in ar.entries()? {
        opts.progress.check()?;
        let e = e?;
        let kind = e.header().entry_type();
        let name = util::norm_path(&e.path()?.to_string_lossy());
        if !opts.selection.contains(&name) {
            continue;
        }
        let Some(target) = opts.target_for(&name) else { continue };
        if kind.is_dir() {
            util::make_dir(&target)?;
            continue;
        }
        // Symlinks/hardlinks/devices are skipped on purpose: a link pointing
        // outside the destination is a classic path-traversal vector.
        if !(kind.is_file() || kind == EntryType::Continuous || kind == EntryType::GNUSparse) {
            continue;
        }
        opts.progress.current(&name);
        let mtime = e.header().mtime().ok().map(|t| t as i64);
        if util::write_entry(e, &target, opts.overwrite, mtime, opts.progress)? {
            count += 1;
        }
    }
    Ok(count)
}

//! Microsoft Cabinet (.cab): MSZIP, LZX and uncompressed folders.

use super::util;
use super::{ArcError, Entry, ExtractOptions, Listing, Result};
use std::path::Path;

type Cab = cab::Cabinet<Box<dyn util::ReadSeek>>;

fn open(path: &Path) -> Result<Cab> {
    cab::Cabinet::new(util::open_source(path)?).map_err(|e| ArcError::new("CAB", e.to_string()))
}

struct CabFile {
    name: String,
    size: u64,
    mtime: Option<i64>,
}

fn files(c: &Cab) -> Vec<CabFile> {
    let mut out = Vec::new();
    for folder in c.folder_entries() {
        for f in folder.file_entries() {
            let mtime = f.datetime().map(|d| {
                util::civil_to_unix(
                    d.year() as i64,
                    d.month() as u8 as i64,
                    d.day() as i64,
                    d.hour() as i64,
                    d.minute() as i64,
                    d.second() as i64,
                )
            });
            out.push(CabFile { name: f.name().to_string(), size: f.uncompressed_size() as u64, mtime });
        }
    }
    out
}

pub fn list(path: &Path) -> Result<Listing> {
    let c = open(path)?;
    let entries = files(&c)
        .into_iter()
        .map(|f| Entry {
            path: util::norm_path(&f.name),
            size: Some(f.size),
            packed: None,
            modified: f.mtime,
            is_dir: false,
            encrypted: false,
        })
        .collect();
    Ok(Listing { entries, solid: true, ..Default::default() })
}

pub fn extract(path: &Path, opts: &ExtractOptions) -> Result<u64> {
    let mut c = open(path)?;
    let all = files(&c);
    opts.progress.set_total(
        all.iter().filter(|f| opts.selection.contains(&util::norm_path(&f.name))).map(|f| f.size).sum(),
    );
    let mut count = 0;
    for f in all {
        opts.progress.check()?;
        let name = util::norm_path(&f.name);
        if !opts.selection.contains(&name) {
            continue;
        }
        let Some(target) = opts.target_for(&name) else { continue };
        opts.progress.current(&name);
        let reader = c.read_file(&f.name)?;
        if util::write_entry(reader, &target, opts.overwrite, f.mtime, opts.progress)? {
            count += 1;
        }
    }
    Ok(count)
}

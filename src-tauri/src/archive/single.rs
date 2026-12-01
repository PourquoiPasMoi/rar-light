//! Single-stream compressors: .gz .bz2 .xz .zst (one file, no directory).

use super::util;
use super::{Codec, Entry, ExtractOptions, Listing, Result};
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

pub fn decoder<R: Read + 'static>(codec: Codec, r: R) -> io::Result<Box<dyn Read>> {
    let r = BufReader::with_capacity(256 * 1024, r);
    Ok(match codec {
        Codec::Gz => Box::new(flate2::read::MultiGzDecoder::new(r)),
        Codec::Bz2 => Box::new(bzip2::read::MultiBzDecoder::new(r)),
        Codec::Xz => Box::new(liblzma::read::XzDecoder::new_multi_decoder(r)),
        Codec::Zst => Box::new(zstd::stream::read::Decoder::with_buffer(r)?),
    })
}

/// Name of the file inside: the gzip header name if present, else the
/// archive name without its compression extension.
fn inner_name(path: &Path, codec: Codec) -> String {
    if codec == Codec::Gz {
        if let Ok(f) = File::open(path) {
            let gz = flate2::read::GzDecoder::new(BufReader::new(f));
            if let Some(name) = gz.header().and_then(|h| h.filename()) {
                let name = String::from_utf8_lossy(name);
                if let Some(base) = name.rsplit(['/', '\\']).next() {
                    if !base.is_empty() && base != "." && base != ".." {
                        return base.to_string();
                    }
                }
            }
        }
    }
    let file = path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let lower = file.to_ascii_lowercase();
    for ext in [".gz", ".gzip", ".bz2", ".bzip2", ".xz", ".zst", ".zstd", ".tgz", ".tbz2", ".txz", ".tzst"] {
        if lower.ends_with(ext) && file.len() > ext.len() {
            let stem = &file[..file.len() - ext.len()];
            return if ext.starts_with(".t") && ext.len() <= 5 { format!("{stem}.tar") } else { stem.to_string() };
        }
    }
    format!("{file}.out")
}

/// gzip stores the uncompressed size mod 2^32 in its last 4 bytes.
fn gz_size(path: &Path) -> Option<u64> {
    let mut f = File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    if len < 18 {
        return None;
    }
    f.seek(SeekFrom::End(-4)).ok()?;
    let mut b = [0u8; 4];
    f.read_exact(&mut b).ok()?;
    Some(u32::from_le_bytes(b) as u64)
}

pub fn list(path: &Path, codec: Codec) -> Result<Listing> {
    let meta = std::fs::metadata(path)?;
    let size = if codec == Codec::Gz && meta.len() < u32::MAX as u64 { gz_size(path) } else { None };
    Ok(Listing {
        entries: vec![Entry {
            path: inner_name(path, codec),
            size,
            packed: Some(meta.len()),
            modified: meta.modified().ok().and_then(util::system_time_to_unix),
            is_dir: false,
            encrypted: false,
        }],
        ..Default::default()
    })
}

pub fn extract(path: &Path, codec: Codec, opts: &ExtractOptions) -> Result<u64> {
    let name = inner_name(path, codec);
    if !opts.selection.contains(&name) {
        return Ok(0);
    }
    let Some(target) = opts.target_for(&name) else { return Ok(0) };
    opts.progress.current(&name);
    let mtime = std::fs::metadata(path).ok().and_then(|m| m.modified().ok()).and_then(util::system_time_to_unix);
    let dec = decoder(codec, util::open_source(path)?)?;
    Ok(util::write_entry(dec, &target, opts.overwrite, mtime, opts.progress)? as u64)
}

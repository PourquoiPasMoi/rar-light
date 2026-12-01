//! Archive reading/extraction. Each format lives in its own module and exposes
//! `list` and `extract` with the same shape; this module detects the format
//! and dispatches.

mod cabf;
mod rarf;
mod sevenz;
mod single;
mod tarf;
mod zipf;

pub mod create;
pub mod modify;
pub mod rar5;
pub mod util;
#[cfg(test)]
mod tests;

use serde::Serialize;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
pub use util::Overwrite;
use util::Progress;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Codec {
    Gz,
    Bz2,
    Xz,
    Zst,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Format {
    Rar,
    Zip,
    SevenZ,
    Cab,
    Tar,
    /// tar wrapped in a stream codec (tar.gz, tar.xz, ...)
    TarCodec(Codec),
    /// a single compressed file (file.gz, file.xz, ...)
    Single(Codec),
}

impl Format {
    pub fn label(&self) -> String {
        match self {
            Format::Rar => "RAR".into(),
            Format::Zip => "ZIP".into(),
            Format::SevenZ => "7Z".into(),
            Format::Cab => "CAB".into(),
            Format::Tar => "TAR".into(),
            Format::TarCodec(c) => format!("TAR.{}", codec_label(*c)),
            Format::Single(c) => codec_label(*c).into(),
        }
    }

    /// Format id understood by `create` (None = read-only format).
    pub fn create_id(&self) -> Option<create::OutFormat> {
        use create::OutFormat as O;
        Some(match self {
            Format::Rar => O::Rar,
            Format::Zip => O::Zip,
            Format::SevenZ => O::SevenZ,
            Format::Tar => O::Tar,
            Format::TarCodec(Codec::Gz) => O::TarGz,
            Format::TarCodec(Codec::Bz2) => O::TarBz2,
            Format::TarCodec(Codec::Xz) => O::TarXz,
            Format::TarCodec(Codec::Zst) => O::TarZst,
            _ => return None,
        })
    }
}

fn codec_label(c: Codec) -> &'static str {
    match c {
        Codec::Gz => "GZ",
        Codec::Bz2 => "BZ2",
        Codec::Xz => "XZ",
        Codec::Zst => "ZST",
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Entry {
    /// Path inside the archive, always `/`-separated, no leading slash.
    pub path: String,
    pub size: Option<u64>,
    pub packed: Option<u64>,
    /// Unix seconds.
    pub modified: Option<i64>,
    pub is_dir: bool,
    pub encrypted: bool,
}

#[derive(Debug, Serialize, Default)]
pub struct Listing {
    pub format: String,
    pub entries: Vec<Entry>,
    pub solid: bool,
    pub encrypted_headers: bool,
    pub comment: Option<String>,
    /// Bytes on disk (all volumes).
    pub archive_size: u64,
    pub volumes: u32,
    pub recovery_record: bool,
    pub locked: bool,
    /// Can files be added/deleted/renamed?
    pub editable: bool,
    /// Editing rewrites the whole archive (RAR 4.x / solid RAR: the result
    /// is stored uncompressed).
    pub edit_rebuilds: bool,
}

/// Errors with a stable code so the UI can react (ask for a password, etc).
#[derive(Debug, Serialize)]
pub struct ArcError {
    pub code: &'static str,
    pub message: String,
}

impl ArcError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }
    pub fn password_required() -> Self {
        Self::new("PASSWORD_REQUIRED", "This archive is encrypted. Enter the password.")
    }
    pub fn bad_password() -> Self {
        Self::new("BAD_PASSWORD", "Wrong password, or the archive is damaged.")
    }
    pub fn cancelled() -> Self {
        Self::new("CANCELLED", "Operation cancelled.")
    }
}

impl From<io::Error> for ArcError {
    fn from(e: io::Error) -> Self {
        if util::is_cancel(&e) {
            return ArcError::cancelled();
        }
        if util::is_stop(&e) {
            return ArcError::new("STOP", "stop");
        }
        // Wrong passwords on ZipCrypto/7z usually surface as checksum or
        // decoder errors while streaming.
        let msg = e.to_string();
        let lower = msg.to_ascii_lowercase();
        if lower.contains("checksum") || lower.contains("crc") || lower.contains("invalid password") {
            return ArcError::new("BAD_PASSWORD", format!("Data error ({msg}). Wrong password or damaged archive."));
        }
        ArcError::new("IO", msg)
    }
}

impl From<walkdir::Error> for ArcError {
    fn from(e: walkdir::Error) -> Self {
        ArcError::new("IO", e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, ArcError>;

/// What to extract: `None` = everything, otherwise entry paths. A path that
/// names a folder selects everything below it.
pub struct Selection(Option<Vec<String>>);

impl Selection {
    pub fn new(paths: Option<Vec<String>>) -> Self {
        Selection(
            paths
                .filter(|p| !p.is_empty())
                .map(|v| v.into_iter().map(|p| p.trim_end_matches('/').to_string()).collect()),
        )
    }
    pub fn all() -> Self {
        Selection(None)
    }
    pub fn contains(&self, path: &str) -> bool {
        match &self.0 {
            None => true,
            Some(list) => {
                let path = path.trim_end_matches('/');
                list.iter().any(|s| {
                    path == s
                        || (path.len() > s.len() && path.starts_with(s.as_str()) && path.as_bytes()[s.len()] == b'/')
                })
            }
        }
    }
}

pub struct ExtractOptions<'a> {
    pub dest: PathBuf,
    pub selection: Selection,
    pub password: Option<String>,
    /// Strip this leading folder (extracting from inside a subfolder).
    pub strip_prefix: Option<String>,
    pub overwrite: Overwrite,
    /// Drop folder structure: every file lands directly in `dest`.
    pub flatten: bool,
    pub progress: &'a Progress,
}

impl<'a> ExtractOptions<'a> {
    pub fn new(dest: PathBuf, progress: &'a Progress) -> Self {
        Self {
            dest,
            selection: Selection::all(),
            password: None,
            strip_prefix: None,
            overwrite: Overwrite::Replace,
            flatten: false,
            progress,
        }
    }

    /// Resolve an archive path to a safe output path, or None to skip it.
    pub fn target_for(&self, archive_path: &str) -> Option<PathBuf> {
        let mut p = archive_path.replace('\\', "/");
        if let Some(prefix) = &self.strip_prefix {
            let prefix = prefix.trim_end_matches('/');
            if !prefix.is_empty() {
                p = p.strip_prefix(prefix)?.trim_start_matches('/').to_string();
            }
        }
        if self.flatten {
            p = p.trim_end_matches('/').rsplit('/').next().unwrap_or("").to_string();
        }
        if p.is_empty() {
            return None;
        }
        util::safe_join(&self.dest, &p)
    }
}

pub fn detect(path: &Path) -> Result<Format> {
    let mut f = util::open_source(path)?;
    let mut head = [0u8; 512];
    let n = read_up_to(&mut f, &mut head)?;
    let head = &head[..n];
    let ext = path.file_name().map(|s| s.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();

    let codec = if head.starts_with(b"Rar!\x1a\x07") {
        return Ok(Format::Rar);
    } else if head.starts_with(b"PK\x03\x04") || head.starts_with(b"PK\x05\x06") || head.starts_with(b"PK\x07\x08") {
        return Ok(Format::Zip);
    } else if head.starts_with(&[0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C]) {
        return Ok(Format::SevenZ);
    } else if head.starts_with(b"MSCF") {
        return Ok(Format::Cab);
    } else if head.len() >= 262 && &head[257..262] == b"ustar" {
        return Ok(Format::Tar);
    } else if head.starts_with(&[0x1f, 0x8b]) {
        Codec::Gz
    } else if head.starts_with(b"BZh") {
        Codec::Bz2
    } else if head.starts_with(&[0xFD, b'7', b'z', b'X', b'Z', 0x00]) {
        Codec::Xz
    } else if head.starts_with(&[0x28, 0xB5, 0x2F, 0xFD]) {
        Codec::Zst
    } else if head.starts_with(b"MZ") {
        // Self-extracting archives: an executable with an archive appended.
        return sfx_payload(path);
    } else if ext.ends_with(".tar") {
        return Ok(Format::Tar);
    } else {
        return Err(ArcError::new("UNSUPPORTED", "Not a supported archive format."));
    };

    // Peek inside the stream: is it a tarball?
    let mut dec = single::decoder(codec, util::open_source(path)?)?;
    let mut inner = [0u8; 512];
    let n = read_up_to(&mut dec, &mut inner).unwrap_or(0);
    if n >= 262 && &inner[257..262] == b"ustar" {
        Ok(Format::TarCodec(codec))
    } else {
        Ok(Format::Single(codec))
    }
}

/// Detect RAR/ZIP data appended to a PE stub (SFX archives).
fn sfx_payload(path: &Path) -> Result<Format> {
    if unrar::Archive::new(path).open_for_listing().is_ok() {
        return Ok(Format::Rar);
    }
    if zip::ZipArchive::new(util::open_source(path)?).is_ok() {
        return Ok(Format::Zip);
    }
    Err(ArcError::new("UNSUPPORTED", "Executable does not contain a supported archive."))
}

fn read_up_to<R: Read>(r: &mut R, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}

pub fn list(path: &Path, password: Option<&str>) -> Result<Listing> {
    let format = detect(path)?;
    let mut listing = match format {
        Format::Rar => rarf::list(path, password)?,
        Format::Zip => zipf::list(path)?,
        Format::SevenZ => sevenz::list(path, password)?,
        Format::Cab => cabf::list(path)?,
        Format::Tar => tarf::list(util::open_source(path)?)?,
        Format::TarCodec(c) => tarf::list(single::decoder(c, util::open_source(path)?)?)?,
        Format::Single(c) => single::list(path, c)?,
    };
    listing.format = format.label();
    listing.archive_size = util::archive_disk_size(path);
    if listing.volumes == 0 {
        listing.volumes = util::split_parts(path).map(|p| p.len() as u32).unwrap_or(1).max(1);
    }
    let split = listing.volumes > 1 && format != Format::Rar;
    listing.editable = match format {
        Format::Rar => !listing.locked && listing.volumes <= 1,
        Format::Zip | Format::SevenZ | Format::Tar | Format::TarCodec(_) => !split && !is_sfx(path),
        _ => false,
    };
    Ok(listing)
}

fn is_sfx(path: &Path) -> bool {
    path.extension().map(|e| e.eq_ignore_ascii_case("exe")).unwrap_or(false)
}

/// Extract; returns the number of files written.
pub fn extract(path: &Path, opts: &ExtractOptions) -> Result<u64> {
    if !util::sink_mode() {
        std::fs::create_dir_all(&opts.dest)?;
    }
    match detect(path)? {
        Format::Rar => rarf::extract(path, opts),
        Format::Zip => zipf::extract(path, opts),
        Format::SevenZ => sevenz::extract(path, opts),
        Format::Cab => cabf::extract(path, opts),
        Format::Tar => tarf::extract(util::open_source(path)?, opts),
        Format::TarCodec(c) => tarf::extract(single::decoder(c, util::open_source(path)?)?, opts),
        Format::Single(c) => single::extract(path, c, opts),
    }
}

/// Read (up to `limit` bytes of) one file into memory, for previews.
pub fn read_entry(path: &Path, entry: &str, password: Option<String>, limit: usize, progress: &Progress) -> Result<Vec<u8>> {
    let mut opts = ExtractOptions::new(PathBuf::from("."), progress);
    opts.selection = Selection::new(Some(vec![entry.to_string()]));
    opts.password = password;
    let (res, buf) = util::with_memory(limit, || extract(path, &opts));
    match res {
        Err(e) if e.code == "STOP" => Ok(buf),
        Err(e) => Err(e),
        Ok(_) => Ok(buf), // empty file, or entry not found
    }
}

/// Check a password without extracting anything to disk: decode the
/// smallest encrypted file fully (its CRC/MAC catches a wrong password).
pub fn verify_password(path: &Path, password: &str, progress: &Progress) -> Result<bool> {
    let listing = match list(path, Some(password)) {
        Ok(l) => l,
        Err(e) if e.code == "PASSWORD_REQUIRED" || e.code == "BAD_PASSWORD" => return Ok(false),
        Err(e) => return Err(e),
    };
    let target = listing
        .entries
        .iter()
        .filter(|e| e.encrypted && !e.is_dir)
        .min_by_key(|e| e.size.unwrap_or(u64::MAX));
    let Some(target) = target else {
        return Ok(true); // headers decrypted fine, or nothing encrypted
    };
    let limit = target.size.unwrap_or(0).min(8 << 20) as usize + 1;
    match read_entry(path, &target.path, Some(password.to_string()), limit, progress) {
        Ok(_) => Ok(true),
        Err(e) if e.code == "BAD_PASSWORD" || e.code == "PASSWORD_REQUIRED" || e.code == "CORRUPT" => Ok(false),
        Err(e) => Err(e),
    }
}

/// Verify every entry decompresses and checksums correctly, writing nothing.
pub fn test(path: &Path, password: Option<String>, progress: &Progress) -> Result<u64> {
    match detect(path)? {
        Format::Rar => rarf::test(path, password.as_deref(), progress),
        _ => {
            let mut opts = ExtractOptions::new(PathBuf::new(), progress);
            opts.password = password;
            util::with_sink(|| extract(path, &opts))
        }
    }
}

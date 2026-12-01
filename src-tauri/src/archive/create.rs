//! Archive creation, all native Rust: ZIP, 7z, TAR(.gz/.bz2/.xz/.zst), and
//! RAR5 via our own container writer (store method: the RAR compression
//! algorithm is proprietary, so RAR output is not compressed).

use super::util::{self, Progress, ProgressReader};
use super::{ArcError, Result};
use serde::Deserialize;
use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum OutFormat {
    Zip,
    #[serde(rename = "7z")]
    SevenZ,
    Tar,
    #[serde(rename = "tar.gz")]
    TarGz,
    #[serde(rename = "tar.bz2")]
    TarBz2,
    #[serde(rename = "tar.xz")]
    TarXz,
    #[serde(rename = "tar.zst")]
    TarZst,
    Rar,
}

pub struct CreateOptions<'a> {
    pub sources: Vec<PathBuf>,
    pub dest: PathBuf,
    pub format: OutFormat,
    /// 0 = store, 1 = fastest, 2 = fast, 3 = normal, 4 = good, 5 = best
    pub level: u8,
    pub password: Option<String>,
    pub solid: bool,
    /// Also encrypt file names (7z, RAR). ZIP can't.
    pub encrypt_names: bool,
    pub comment: Option<String>,
    /// Split into volumes of this many bytes.
    pub split_size: Option<u64>,
    pub progress: &'a Progress,
}

impl<'a> CreateOptions<'a> {
    pub fn new(sources: Vec<PathBuf>, dest: PathBuf, format: OutFormat, progress: &'a Progress) -> Self {
        Self {
            sources,
            dest,
            format,
            level: 3,
            password: None,
            solid: true,
            encrypt_names: true,
            comment: None,
            split_size: None,
            progress,
        }
    }
}

pub(super) struct Item {
    pub abs: PathBuf,
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub mtime: Option<i64>,
}

/// Walk all sources. Names are relative to each source's parent folder, so
/// adding `C:\a\photos` stores `photos/...` like WinRAR does.
pub(super) fn collect(sources: &[PathBuf], exclude: &Path) -> Result<Vec<Item>> {
    let mut items = Vec::new();
    let exclude = fs::canonicalize(exclude).ok();
    for src in sources {
        let base = src.parent().map(Path::to_path_buf).unwrap_or_default();
        for e in WalkDir::new(src).follow_links(false).sort_by_file_name() {
            let e = e?;
            let ft = e.file_type();
            if ft.is_symlink() {
                continue;
            }
            if let (Some(ex), Ok(c)) = (&exclude, fs::canonicalize(e.path())) {
                if &c == ex {
                    continue; // never add the archive being written to itself
                }
            }
            let rel = e.path().strip_prefix(&base).unwrap_or(e.path());
            let name = util::norm_path(&rel.to_string_lossy());
            if name.is_empty() {
                continue;
            }
            let meta = e.metadata()?;
            items.push(Item {
                abs: e.path().to_path_buf(),
                name,
                is_dir: ft.is_dir(),
                size: if ft.is_dir() { 0 } else { meta.len() },
                mtime: meta.modified().ok().and_then(util::system_time_to_unix),
            });
        }
    }
    Ok(items)
}

pub fn create(opts: &CreateOptions) -> Result<()> {
    if opts.sources.is_empty() {
        return Err(ArcError::new("INPUT", "Nothing to compress."));
    }
    if opts.format == OutFormat::Rar {
        return create_rar(opts);
    }
    let items = collect(&opts.sources, &opts.dest)?;
    create_from_items(&items, opts)
}

/// Build a non-RAR archive from an explicit item list (also used by
/// modify/convert).
pub(super) fn create_from_items(items: &[Item], opts: &CreateOptions) -> Result<()> {
    opts.progress.set_total(items.iter().map(|i| i.size).sum());

    // Write to a temp file and move it into place only on success, so a
    // cancelled or failed run never leaves a broken archive behind.
    let mut part = opts.dest.as_os_str().to_owned();
    part.push(".part");
    let part = PathBuf::from(part);
    let res = match opts.format {
        OutFormat::Zip => create_zip(&part, items, opts),
        OutFormat::SevenZ => create_7z(&part, items, opts),
        OutFormat::Rar => Err(ArcError::new("INTERNAL", "RAR is written by create_rar_items")),
        _ => create_tar(&part, items, opts),
    };
    let res = res.and_then(|()| match opts.split_size.filter(|s| *s > 0) {
        Some(size) => split_into_volumes(&part, &opts.dest, size).map_err(Into::into),
        None => {
            let _ = fs::remove_file(&opts.dest);
            fs::rename(&part, &opts.dest).map_err(Into::into)
        }
    });
    let _ = fs::remove_file(&part);
    res?;
    opts.progress.finish();
    Ok(())
}

/// Cut a finished archive into `dest.001`, `dest.002`, ... (the 7-Zip
/// convention, which this app and 7-Zip both read back).
fn split_into_volumes(src: &Path, dest: &Path, size: u64) -> io::Result<()> {
    let mut input = File::open(src)?;
    let total = input.metadata()?.len();
    let count = total.div_ceil(size).max(1);
    let base = dest.as_os_str().to_string_lossy().into_owned();
    // Remove stale parts from an earlier run with more volumes.
    for i in count + 1..count + 1000 {
        if fs::remove_file(format!("{base}.{i:03}")).is_err() {
            break;
        }
    }
    for i in 1..=count {
        let mut out = BufWriter::with_capacity(1 << 20, File::create(format!("{base}.{i:03}"))?);
        io::copy(&mut (&mut input).take(size), &mut out)?;
        out.flush()?;
    }
    Ok(())
}

const ZIP_LEVEL: [i64; 6] = [0, 1, 3, 6, 8, 9];

fn create_zip(path: &Path, items: &[Item], opts: &CreateOptions) -> Result<()> {
    use zip::write::SimpleFileOptions;
    use zip::{AesMode, CompressionMethod, ZipWriter};
    let map = super::zipf::map_err;

    let mut w = ZipWriter::new(BufWriter::with_capacity(1 << 20, File::create(path)?));
    let level = opts.level.min(5) as usize;
    let pw = opts.password.as_deref().filter(|p| !p.is_empty());
    for it in items {
        opts.progress.check()?;
        let mut o = SimpleFileOptions::default().large_file(it.size >= 0xFFFF_0000);
        o = if level == 0 {
            o.compression_method(CompressionMethod::Stored)
        } else {
            o.compression_method(CompressionMethod::Deflated).compression_level(Some(ZIP_LEVEL[level]))
        };
        if let Some(t) = it.mtime {
            let (y, mo, d, h, mi, s) = util::unix_to_civil(t + util::local_offset_secs());
            if let Ok(dt) = zip::DateTime::from_date_and_time(y as u16, mo as u8, d as u8, h as u8, mi as u8, s as u8) {
                o = o.last_modified_time(dt);
            }
        }
        if let Some(pw) = pw {
            o = o.with_aes_encryption(AesMode::Aes256, pw);
        }
        if it.is_dir {
            w.add_directory(format!("{}/", it.name), o).map_err(map)?;
        } else {
            opts.progress.current(&it.name);
            w.start_file(it.name.as_str(), o).map_err(map)?;
            let mut r = ProgressReader::new(File::open(&it.abs)?, opts.progress);
            io::copy(&mut r, &mut w)?;
        }
    }
    if let Some(c) = opts.comment.as_deref().filter(|c| !c.trim().is_empty()) {
        w.set_comment(c.to_string()).map_err(map)?;
    }
    w.finish().map_err(map)?.flush()?;
    Ok(())
}

/// Opens the file only when the encoder first reads it, so a solid block of
/// 100k files doesn't hold 100k handles.
struct LazyFile<'a> {
    path: PathBuf,
    file: Option<File>,
    done: bool,
    progress: &'a Progress,
    name: String,
}

impl Read for LazyFile<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.done {
            return Ok(0);
        }
        self.progress.check()?;
        if self.file.is_none() {
            self.progress.current(&self.name);
            self.file = Some(File::open(&self.path)?);
        }
        let n = self.file.as_mut().unwrap().read(buf)?;
        if n == 0 {
            self.done = true;
            self.file = None;
        }
        self.progress.add(n as u64);
        Ok(n)
    }
}

fn create_7z(path: &Path, items: &[Item], opts: &CreateOptions) -> Result<()> {
    use sevenz_rust2::encoder_options::{AesEncoderOptions, Lzma2Options};
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter, EncoderConfiguration, Password};
    let map = super::sevenz::map_err;
    const LEVEL: [u32; 6] = [0, 1, 3, 5, 7, 9];
    const MAX_BLOCK: u64 = 2 << 30;

    let mut w = ArchiveWriter::create(path).map_err(map)?;
    let threads = std::thread::available_parallelism().map(|n| n.get() as u32).unwrap_or(1).clamp(1, 8);
    let lzma = Lzma2Options::from_level_mt(LEVEL[opts.level.min(5) as usize], threads, 16 << 20);
    let mut methods: Vec<EncoderConfiguration> = Vec::new();
    if let Some(pw) = opts.password.as_deref().filter(|p| !p.is_empty()) {
        methods.push(AesEncoderOptions::new(Password::new(pw)).into());
        w.set_encrypt_header(opts.encrypt_names);
    }
    methods.push(lzma.into());
    w.set_content_methods(methods);

    let entry_for = |it: &Item| {
        let mut e = ArchiveEntry::from_path(&it.abs, it.name.clone());
        e.name = it.name.clone();
        e
    };

    if !opts.solid {
        for it in items {
            opts.progress.check()?;
            if it.is_dir {
                w.push_archive_entry::<File>(ArchiveEntry::new_directory(&it.name), None).map_err(map)?;
            } else {
                opts.progress.current(&it.name);
                let r = ProgressReader::new(File::open(&it.abs)?, opts.progress);
                w.push_archive_entry(entry_for(it), Some(r)).map_err(map)?;
            }
        }
    } else {
        let mut entries = Vec::new();
        let mut readers = Vec::new();
        let mut block = 0u64;
        for it in items {
            if it.is_dir {
                w.push_archive_entry::<File>(ArchiveEntry::new_directory(&it.name), None).map_err(map)?;
                continue;
            }
            if block + it.size > MAX_BLOCK && !entries.is_empty() {
                w.push_archive_entries(std::mem::take(&mut entries), std::mem::take(&mut readers)).map_err(map)?;
                block = 0;
            }
            block += it.size;
            entries.push(entry_for(it));
            readers.push(
                LazyFile { path: it.abs.clone(), file: None, done: false, progress: opts.progress, name: it.name.clone() }
                    .into(),
            );
        }
        if !entries.is_empty() {
            w.push_archive_entries(entries, readers).map_err(map)?;
        }
    }
    w.finish()?;
    Ok(())
}

fn create_tar(path: &Path, items: &[Item], opts: &CreateOptions) -> Result<()> {
    let out = BufWriter::with_capacity(1 << 20, File::create(path)?);
    let l = opts.level.min(5) as usize;
    match opts.format {
        OutFormat::Tar => write_tar(out, items, opts)?.flush()?,
        OutFormat::TarGz => {
            const L: [u32; 6] = [0, 1, 3, 6, 8, 9];
            write_tar(flate2::write::GzEncoder::new(out, flate2::Compression::new(L[l])), items, opts)?.finish()?.flush()?
        }
        OutFormat::TarBz2 => {
            const L: [u32; 6] = [1, 1, 3, 6, 8, 9];
            write_tar(bzip2::write::BzEncoder::new(out, bzip2::Compression::new(L[l])), items, opts)?.finish()?.flush()?
        }
        OutFormat::TarXz => {
            const L: [u32; 6] = [0, 1, 3, 6, 7, 9];
            write_tar(liblzma::write::XzEncoder::new_parallel(out, L[l]), items, opts)?.finish()?.flush()?
        }
        OutFormat::TarZst => {
            const L: [i32; 6] = [1, 1, 3, 9, 15, 19];
            let mut enc = zstd::stream::write::Encoder::new(out, L[l])?;
            let _ = enc.multithread(std::thread::available_parallelism().map(|n| n.get() as u32).unwrap_or(1));
            write_tar(enc, items, opts)?.finish()?.flush()?
        }
        _ => unreachable!(),
    }
    Ok(())
}

fn write_tar<W: Write>(w: W, items: &[Item], opts: &CreateOptions) -> Result<W> {
    let mut b = tar::Builder::new(w);
    b.follow_symlinks(false);
    for it in items {
        opts.progress.check()?;
        if it.is_dir {
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(tar::EntryType::Directory);
            h.set_mode(0o755);
            h.set_size(0);
            h.set_mtime(it.mtime.unwrap_or(0).max(0) as u64);
            b.append_data(&mut h, format!("{}/", it.name), io::empty())?;
            continue;
        }
        opts.progress.current(&it.name);
        let f = File::open(&it.abs)?;
        let mut h = tar::Header::new_gnu();
        h.set_metadata(&f.metadata()?);
        b.append_data(&mut h, &it.name, ProgressReader::new(f, opts.progress))?;
    }
    Ok(b.into_inner()?)
}

// ---------- RAR: native RAR5 writer (store method) ----------

fn create_rar(opts: &CreateOptions) -> Result<()> {
    let items = collect(&opts.sources, &opts.dest)?;
    create_rar_items(items, opts)
}

pub(super) fn create_rar_items(items: Vec<Item>, opts: &CreateOptions) -> Result<()> {
    let specs = items
        .into_iter()
        .map(|i| super::rar5::EntrySpec { name: i.name, abs: i.abs, is_dir: i.is_dir, size: i.size, mtime: i.mtime })
        .collect();
    let password = opts.password.clone().filter(|p| !p.is_empty());
    let wo = super::rar5::WriteOptions {
        encrypt_headers: password.is_some() && opts.encrypt_names,
        password,
        comment: opts.comment.clone(),
        volume_size: opts.split_size.filter(|s| *s > 0),
    };
    super::rar5::write(&opts.dest, super::rar5::sources_from(specs), &wo, opts.progress)?;
    opts.progress.finish();
    Ok(())
}

//! Changing existing archives: add, delete, rename, and convert/re-encrypt.
//!
//! * RAR5 (non-solid): kept blocks copied byte-for-byte by our RAR5 writer.
//! * RAR4 / solid RAR5: unpacked and rewritten as stored RAR5.
//! * ZIP: entries are raw-copied (no recompression) into a new file.
//! * 7z / TAR: extracted to a temp folder and rebuilt.

use super::create::{self, CreateOptions, Item, OutFormat};
use super::util::{self, Progress};
use super::{detect, list, zipf, ArcError, ExtractOptions, Format, Result, Selection};
use std::fs;
use std::path::{Path, PathBuf};

pub struct ModifyOptions<'a> {
    pub path: PathBuf,
    pub password: Option<String>,
    /// Files/folders from disk to add.
    pub add: Vec<PathBuf>,
    /// Folder inside the archive to add them to ("" = root).
    pub add_prefix: String,
    /// Entry paths to delete (folders include their contents).
    pub delete: Vec<String>,
    /// (from, to) full entry paths; folders rename their contents too.
    pub renames: Vec<(String, String)>,
    pub progress: &'a Progress,
}

/// Apply renames to one entry path.
fn renamed(path: &str, renames: &[(String, String)]) -> Option<String> {
    for (from, to) in renames {
        let from = from.trim_end_matches('/');
        let to = to.trim_end_matches('/');
        if path == from {
            return Some(to.to_string());
        }
        if let Some(rest) = path.strip_prefix(from).filter(|r| r.starts_with('/')) {
            return Some(format!("{to}{rest}"));
        }
    }
    None
}

fn prefixed(prefix: &str, name: &str) -> String {
    let prefix = prefix.trim_matches('/');
    if prefix.is_empty() { name.to_string() } else { format!("{prefix}/{name}") }
}

fn temp_dir(tag: &str) -> Result<PathBuf> {
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let d = std::env::temp_dir().join("rar-light").join(format!("{tag}-{stamp}"));
    fs::create_dir_all(&d)?;
    Ok(d)
}

pub fn modify(o: &ModifyOptions) -> Result<()> {
    let format = detect(&o.path)?;
    match format {
        Format::Rar => modify_rar(o),
        Format::Zip => modify_zip(o),
        Format::SevenZ | Format::Tar | Format::TarCodec(_) => modify_rebuild(o, format),
        _ => Err(ArcError::new("READONLY", "This format can't be changed. Convert it to 7Z or ZIP first.")),
    }
}

fn modify_rar(o: &ModifyOptions) -> Result<()> {
    use super::rar5;
    let listing = list(&o.path, o.password.as_deref())?;
    let has_encrypted = listing.encrypted_headers || listing.entries.iter().any(|e| e.encrypted);
    if has_encrypted {
        let pw = o.password.as_deref().unwrap_or("");
        if pw.is_empty() || !super::verify_password(&o.path, pw, o.progress)? {
            return Err(ArcError::password_required());
        }
    }
    let parsed = rar5::parse(&o.path, o.password.as_deref())?;
    match parsed {
        // RAR5, not solid: copy kept blocks byte-for-byte, compression intact.
        Some(p) if !p.is_solid() && !p.is_volume() => {
            let del = Selection::new(Some(o.delete.clone()));
            let has_del = !o.delete.is_empty();
            let delete = |name: &str| has_del && del.contains(name);
            let rename = |name: &str| renamed(name, &o.renames);
            let add = create::collect(&o.add, &o.path)?
                .into_iter()
                .map(|i| rar5::EntrySpec {
                    name: prefixed(&o.add_prefix, &i.name),
                    abs: i.abs,
                    is_dir: i.is_dir,
                    size: i.size,
                    mtime: i.mtime,
                })
                .collect();
            rar5::edit(&o.path, o.password.as_deref(), p, rar5::Edit { delete: &delete, rename: &rename, add }, o.progress)?;
            o.progress.finish();
            Ok(())
        }
        // RAR 4.x or solid RAR5: blocks can't be lifted out individually,
        // so unpack and rewrite (stored, since RAR compression is proprietary).
        _ => modify_rebuild(o, Format::Rar),
    }
}

fn modify_zip(o: &ModifyOptions) -> Result<()> {
    use zip::write::SimpleFileOptions;
    use zip::{AesMode, CompressionMethod, ZipWriter};
    let map = zipf::map_err;

    let mut src = zipf::open(&o.path)?;
    let comment = src.comment().to_vec();
    let had_encrypted = (0..src.len()).any(|i| src.by_index_raw(i).map(|f| f.encrypted()).unwrap_or(false));
    let del = Selection::new(Some(o.delete.clone()));
    let has_del = !o.delete.is_empty();

    let mut part = o.path.as_os_str().to_owned();
    part.push(".part");
    let part = PathBuf::from(part);
    let result = (|| -> Result<()> {
        let mut w = ZipWriter::new(std::io::BufWriter::with_capacity(1 << 20, fs::File::create(&part)?));
        let additions = create::collect(&o.add, &o.path)?;
        let added: std::collections::HashSet<String> =
            additions.iter().map(|i| prefixed(&o.add_prefix, &i.name)).collect();
        for i in 0..src.len() {
            o.progress.check()?;
            let f = src.by_index_raw(i).map_err(map)?;
            let name = util::norm_path(&f.name().unwrap_or_default());
            let bare = name.trim_end_matches('/').to_string();
            if (has_del && del.contains(&name)) || added.contains(&bare) {
                continue; // deleted, or replaced by a newly added file
            }
            match renamed(&bare, &o.renames) {
                Some(new) => {
                    let new = if f.is_dir() { format!("{new}/") } else { new };
                    w.raw_copy_file_rename(f, new).map_err(map)?
                }
                None => w.raw_copy_file(f).map_err(map)?,
            }
        }
        let pw = o.password.as_deref().filter(|p| !p.is_empty() && had_encrypted);
        o.progress.set_total(additions.iter().map(|i| i.size).sum());
        for it in &additions {
            o.progress.check()?;
            let name = prefixed(&o.add_prefix, &it.name);
            let mut opt = SimpleFileOptions::default()
                .compression_method(CompressionMethod::Deflated)
                .large_file(it.size >= 0xFFFF_0000);
            if let Some(pw) = pw {
                opt = opt.with_aes_encryption(AesMode::Aes256, pw);
            }
            if it.is_dir {
                w.add_directory(format!("{name}/"), opt).map_err(map)?;
            } else {
                o.progress.current(&name);
                w.start_file(name, opt).map_err(map)?;
                let mut r = util::ProgressReader::new(fs::File::open(&it.abs)?, o.progress);
                std::io::copy(&mut r, &mut w)?;
            }
        }
        if !comment.is_empty() {
            w.set_comment(String::from_utf8_lossy(&comment).into_owned()).map_err(map)?;
        }
        use std::io::Write;
        w.finish().map_err(map)?.flush()?;
        Ok(())
    })();
    drop(src);
    if let Err(e) = result {
        let _ = fs::remove_file(&part);
        return Err(e);
    }
    fs::remove_file(&o.path)?;
    fs::rename(&part, &o.path)?;
    o.progress.finish();
    Ok(())
}

/// Extract everything to a temp folder; returns (dir, top-level items).
fn unpack_all(path: &Path, password: Option<String>, progress: &Progress) -> Result<PathBuf> {
    let dir = temp_dir("work")?;
    let mut ex = ExtractOptions::new(dir.clone(), progress);
    ex.password = password;
    if let Err(e) = super::extract(path, &ex) {
        let _ = fs::remove_dir_all(&dir);
        return Err(e);
    }
    Ok(dir)
}

fn top_level(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut v: Vec<PathBuf> = fs::read_dir(dir)?.filter_map(|e| e.ok()).map(|e| e.path()).collect();
    v.sort();
    Ok(v)
}

fn modify_rebuild(o: &ModifyOptions, format: Format) -> Result<()> {
    let listing = list(&o.path, o.password.as_deref())?;
    let dir = unpack_all(&o.path, o.password.clone(), o.progress)?;
    let result = (|| -> Result<()> {
        // Apply deletes and renames to the unpacked tree.
        for d in &o.delete {
            if let Some(p) = util::safe_join(&dir, d) {
                if p.is_dir() {
                    fs::remove_dir_all(&p)?;
                } else if p.exists() {
                    fs::remove_file(&p)?;
                }
            }
        }
        for (from, to) in &o.renames {
            if let (Some(a), Some(b)) = (util::safe_join(&dir, from), util::safe_join(&dir, to)) {
                if a.exists() {
                    if let Some(parent) = b.parent() {
                        fs::create_dir_all(parent)?;
                    }
                    fs::rename(&a, &b)?;
                }
            }
        }
        let mut items = create::collect(&top_level(&dir)?, &o.path)?;
        let added = create::collect(&o.add, &o.path)?;
        let added_names: std::collections::HashSet<String> =
            added.iter().map(|i| prefixed(&o.add_prefix, &i.name)).collect();
        items.retain(|i| !added_names.contains(&i.name));
        items.extend(added.into_iter().map(|mut i| {
            i.name = prefixed(&o.add_prefix, &i.name);
            i
        }));
        ensure_parent_dirs(&mut items);
        let out = format.create_id().unwrap();
        let mut c = CreateOptions::new(vec![], o.path.clone(), out, o.progress);
        c.password = o.password.clone().filter(|_| listing.encrypted_headers || listing.entries.iter().any(|e| e.encrypted));
        c.encrypt_names = listing.encrypted_headers || (out == OutFormat::SevenZ && c.password.is_some());
        c.solid = listing.solid;
        c.comment = listing.comment.clone();
        if out == OutFormat::Rar {
            return create::create_rar_items(items, &c);
        }
        create::create_from_items(&items, &c)
    })();
    let _ = fs::remove_dir_all(&dir);
    result
}

/// Items added under a prefix need their parent folder entries to exist.
fn ensure_parent_dirs(items: &mut Vec<Item>) {
    let existing: std::collections::HashSet<String> = items.iter().map(|i| i.name.clone()).collect();
    let mut extra = std::collections::BTreeSet::new();
    for i in items.iter() {
        let mut p = i.name.as_str();
        while let Some((parent, _)) = p.rsplit_once('/') {
            if !existing.contains(parent) {
                extra.insert(parent.to_string());
            }
            p = parent;
        }
    }
    for name in extra {
        items.push(Item { abs: PathBuf::new(), name, is_dir: true, size: 0, mtime: None });
    }
    items.sort_by(|a, b| a.name.cmp(&b.name));
}

/// Re-pack an archive into another format and/or with a new password.
pub fn convert(path: &Path, password: Option<String>, target: &CreateOptions) -> Result<()> {
    let dir = unpack_all(path, password, target.progress)?;
    let result = (|| -> Result<()> {
        let sources = top_level(&dir)?;
        if target.format == OutFormat::Rar {
            let mut t = CreateOptions::new(sources, target.dest.clone(), OutFormat::Rar, target.progress);
            t.level = target.level;
            t.password = target.password.clone();
            t.solid = target.solid;
            t.encrypt_names = target.encrypt_names;
            t.comment = target.comment.clone();
            t.split_size = target.split_size;
            return create::create(&t);
        }
        let items = create::collect(&sources, &target.dest)?;
        create::create_from_items(&items, target)
    })();
    let _ = fs::remove_dir_all(&dir);
    result
}

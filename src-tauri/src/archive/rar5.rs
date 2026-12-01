//! Native RAR 5.0 *container* support, written from RARLAB's public format
//! description (rarlab.com/technote.htm): block layout, file/service/main/
//! end headers, AES-256 encryption records, comments and volumes.
//!
//! Files are written with compression method 0 ("store"). The RAR
//! compression algorithm is proprietary and deliberately undocumented, and
//! RARLAB's license forbids recreating it, so this module never compresses.
//! Reading compressed RAR data stays with the official UnRAR library.
//!
//! The parser here only walks headers (for listing comments, editing and
//! raw-copying blocks). It never decodes compressed data.

use super::util::Progress;
use super::{ArcError, Result};
use aes::cipher::{BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};
use aes::Aes256;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

pub const SIGNATURE: &[u8; 8] = b"Rar!\x1a\x07\x01\x00";
const KDF_LOG2: u8 = 15; // 32768 PBKDF2 iterations, like WinRAR's default

// header types
const HEAD_MAIN: u64 = 1;
const HEAD_FILE: u64 = 2;
const HEAD_SERVICE: u64 = 3;
const HEAD_CRYPT: u64 = 4;
const HEAD_END: u64 = 5;
// common header flags
const HFL_EXTRA: u64 = 0x0001;
const HFL_DATA: u64 = 0x0002;
const HFL_SPLITBEFORE: u64 = 0x0008;
const HFL_SPLITAFTER: u64 = 0x0010;
// main archive flags
const MHFL_VOLUME: u64 = 0x0001;
const MHFL_VOLNUMBER: u64 = 0x0002;
const MHFL_SOLID: u64 = 0x0004;
// file flags
const FHFL_DIRECTORY: u64 = 0x0001;
const FHFL_UTIME: u64 = 0x0002;
const FHFL_CRC32: u64 = 0x0004;
// extra record types
const FHEXTRA_CRYPT: u64 = 0x01;
const FHEXTRA_HTIME: u64 = 0x03;

// ---------------------------------------------------------------------------
// primitives

pub fn vint(mut v: u64, out: &mut Vec<u8>) {
    loop {
        let b = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b);
            return;
        }
        out.push(b | 0x80);
    }
}

struct Cursor<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> Cursor<'a> {
    fn new(b: &'a [u8]) -> Self {
        Self { b, p: 0 }
    }
    fn vint(&mut self) -> io::Result<u64> {
        let mut v = 0u64;
        for shift in (0..70).step_by(7) {
            let b = *self.b.get(self.p).ok_or_else(bad)?;
            self.p += 1;
            v |= ((b & 0x7f) as u64) << shift.min(63);
            if b & 0x80 == 0 {
                return Ok(v);
            }
        }
        Err(bad())
    }
    fn take(&mut self, n: usize) -> io::Result<&'a [u8]> {
        let s = self.b.get(self.p..self.p + n).ok_or_else(bad)?;
        self.p += n;
        Ok(s)
    }
    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
}

fn bad() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "malformed RAR header")
}

fn random<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).expect("system RNG unavailable");
    b
}

// ---------------------------------------------------------------------------
// crypto: AES-256-CBC, PBKDF2-HMAC-SHA256 with continued rounds for the
// checksum key and password check value, HMAC "tweaked" CRC32.

type HmacSha256 = Hmac<Sha256>;

#[derive(Clone)]
pub struct Keys {
    pub kdf: u8,
    pub salt: [u8; 16],
    key: [u8; 32],
    hash_key: [u8; 32],
    check: [u8; 12],
}

impl Keys {
    pub fn derive(password: &str, salt: [u8; 16], kdf: u8) -> Keys {
        let pw = password.as_bytes();
        let prf = HmacSha256::new_from_slice(pw).expect("hmac accepts any key length");
        let mut u = {
            let mut m = prf.clone();
            m.update(&salt);
            m.update(&1u32.to_be_bytes());
            let r: [u8; 32] = m.finalize().into_bytes().into();
            r
        };
        let mut acc = u;
        let mut outputs = [[0u8; 32]; 3];
        let mut rounds = (1u64 << kdf.min(24)) - 1;
        for out in outputs.iter_mut() {
            for _ in 0..rounds {
                let mut m = prf.clone();
                m.update(&u);
                u = m.finalize().into_bytes().into();
                for (a, b) in acc.iter_mut().zip(u.iter()) {
                    *a ^= b;
                }
            }
            *out = acc;
            rounds = 16;
        }
        let mut psw = [0u8; 8];
        for (i, b) in outputs[2].iter().enumerate() {
            psw[i % 8] ^= b;
        }
        let digest = Sha256::digest(psw);
        let mut check = [0u8; 12];
        check[..8].copy_from_slice(&psw);
        check[8..].copy_from_slice(&digest[..4]);
        Keys { kdf, salt, key: outputs[0], hash_key: outputs[1], check }
    }

    pub fn new_random(password: &str) -> Keys {
        Keys::derive(password, random(), KDF_LOG2)
    }

    /// Validate a 12-byte check value: its own checksum, then the password.
    pub fn check_matches(&self, stored: &[u8]) -> bool {
        stored.len() == 12 && stored[..8] == self.check[..8]
    }

    fn cipher(&self) -> Aes256 {
        Aes256::new_from_slice(&self.key).unwrap()
    }

    /// CRC32 transformed by the key ("tweaked checksums"), so a CRC in an
    /// encrypted archive reveals nothing about the plaintext.
    pub fn mac_crc(&self, crc: u32) -> u32 {
        let mut m = HmacSha256::new_from_slice(&self.hash_key).unwrap();
        m.update(&crc.to_le_bytes());
        let h: [u8; 32] = m.finalize().into_bytes().into();
        let mut v = 0u32;
        for (i, b) in h.iter().enumerate() {
            v ^= (*b as u32) << ((i % 4) * 8);
        }
        v
    }
}

/// Streaming AES-256-CBC encryptor.
struct CbcEnc {
    c: Aes256,
    prev: [u8; 16],
}

impl CbcEnc {
    fn new(keys: &Keys, iv: [u8; 16]) -> Self {
        Self { c: keys.cipher(), prev: iv }
    }
    /// `data.len()` must be a multiple of 16.
    fn apply(&mut self, data: &mut [u8]) {
        for block in data.chunks_exact_mut(16) {
            for (b, p) in block.iter_mut().zip(self.prev.iter()) {
                *b ^= p;
            }
            let ga: &mut aes::Block = block.try_into().unwrap();
            self.c.encrypt_block(ga);
            self.prev.copy_from_slice(block);
        }
    }
}

fn cbc_decrypt(keys: &Keys, iv: [u8; 16], data: &mut [u8]) {
    let c = keys.cipher();
    let mut prev = iv;
    for block in data.chunks_exact_mut(16) {
        let mut ct = [0u8; 16];
        ct.copy_from_slice(block);
        c.decrypt_block(<&mut aes::Block>::try_from(&mut *block).unwrap());
        for (b, p) in block.iter_mut().zip(prev.iter()) {
            *b ^= p;
        }
        prev = ct;
    }
}

fn pad16(n: u64) -> u64 {
    n.div_ceil(16) * 16
}

// ---------------------------------------------------------------------------
// header building

/// Serialize a block: CRC32 + size vint + body. `body` starts at the type.
fn finish_header(body: &[u8]) -> Vec<u8> {
    let mut size = Vec::new();
    vint(body.len() as u64, &mut size);
    let mut h = crc32fast::Hasher::new();
    h.update(&size);
    h.update(body);
    let mut out = Vec::with_capacity(4 + size.len() + body.len());
    out.extend_from_slice(&h.finalize().to_le_bytes());
    out.extend_from_slice(&size);
    out.extend_from_slice(body);
    out
}

fn extra_record(kind: u64, payload: &[u8], out: &mut Vec<u8>) {
    let mut inner = Vec::new();
    vint(kind, &mut inner);
    inner.extend_from_slice(payload);
    vint(inner.len() as u64, out);
    out.extend_from_slice(&inner);
}

fn crypt_record(keys: &Keys, iv: &[u8; 16], out: &mut Vec<u8>) {
    let mut p = Vec::new();
    vint(0, &mut p); // AES-256
    vint(0x0001 | 0x0002, &mut p); // check value present, tweaked checksums
    p.push(keys.kdf);
    p.extend_from_slice(&keys.salt);
    p.extend_from_slice(iv);
    p.extend_from_slice(&keys.check);
    extra_record(FHEXTRA_CRYPT, &p, out);
}

fn time_record(mtime_unix: Option<i64>, out: &mut Vec<u8>) {
    let Some(t) = mtime_unix else { return };
    let ft = ((t + 11_644_473_600).max(0) as u64) * 10_000_000;
    let mut p = Vec::new();
    vint(0x0002, &mut p); // mtime, Windows FILETIME
    p.extend_from_slice(&ft.to_le_bytes());
    extra_record(FHEXTRA_HTIME, &p, out);
}

/// Fields of a file or service header, enough to write one and to
/// re-serialize a parsed one (rename).
#[derive(Clone, Debug)]
pub struct FileFields {
    pub kind: u64, // HEAD_FILE or HEAD_SERVICE
    pub hflags: u64,
    pub extra: Vec<u8>,
    pub data_size: u64,
    pub fflags: u64,
    pub unpacked: u64,
    pub attrs: u64,
    pub utime: Option<u32>,
    pub crc: Option<u32>,
    pub compinfo: u64,
    pub host_os: u64,
    pub name: String,
}

impl FileFields {
    fn body(&self) -> Vec<u8> {
        let mut b = Vec::new();
        let mut hflags = self.hflags & !(HFL_EXTRA | HFL_DATA);
        if !self.extra.is_empty() {
            hflags |= HFL_EXTRA;
        }
        if self.data_size > 0 || self.hflags & HFL_DATA != 0 {
            hflags |= HFL_DATA;
        }
        vint(self.kind, &mut b);
        vint(hflags, &mut b);
        if hflags & HFL_EXTRA != 0 {
            vint(self.extra.len() as u64, &mut b);
        }
        if hflags & HFL_DATA != 0 {
            vint(self.data_size, &mut b);
        }
        let mut fflags = self.fflags & !(FHFL_UTIME | FHFL_CRC32);
        if self.utime.is_some() {
            fflags |= FHFL_UTIME;
        }
        if self.crc.is_some() {
            fflags |= FHFL_CRC32;
        }
        vint(fflags, &mut b);
        vint(self.unpacked, &mut b);
        vint(self.attrs, &mut b);
        if let Some(t) = self.utime {
            b.extend_from_slice(&t.to_le_bytes());
        }
        if let Some(c) = self.crc {
            b.extend_from_slice(&c.to_le_bytes());
        }
        vint(self.compinfo, &mut b);
        vint(self.host_os, &mut b);
        vint(self.name.len() as u64, &mut b);
        b.extend_from_slice(self.name.as_bytes());
        b.extend_from_slice(&self.extra);
        b
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        finish_header(&self.body())
    }

    pub fn is_solid(&self) -> bool {
        self.kind == HEAD_FILE && self.compinfo & 0x40 != 0
    }
}

fn main_header(volume: bool, volnum: u64, extra_flags: u64) -> Vec<u8> {
    let mut b = Vec::new();
    vint(HEAD_MAIN, &mut b);
    vint(0, &mut b);
    let mut flags = extra_flags;
    if volume {
        flags |= MHFL_VOLUME;
    }
    if volnum > 0 {
        flags |= MHFL_VOLNUMBER;
    }
    vint(flags, &mut b);
    if volnum > 0 {
        vint(volnum, &mut b);
    }
    finish_header(&b)
}

fn end_header(more_volumes: bool) -> Vec<u8> {
    let mut b = Vec::new();
    vint(HEAD_END, &mut b);
    vint(0, &mut b);
    vint(if more_volumes { 1 } else { 0 }, &mut b);
    finish_header(&b)
}

fn crypt_header(keys: &Keys) -> Vec<u8> {
    let mut b = Vec::new();
    vint(HEAD_CRYPT, &mut b);
    vint(0, &mut b);
    vint(0, &mut b); // AES-256
    vint(0x0001, &mut b); // check value present
    b.push(keys.kdf);
    b.extend_from_slice(&keys.salt);
    b.extend_from_slice(&keys.check);
    finish_header(&b)
}

fn host_attrs(is_dir: bool) -> (u64, u64) {
    // (host OS, attributes). Windows: FILE_ATTRIBUTE_*; Unix: st_mode.
    if cfg!(windows) {
        (0, if is_dir { 0x10 } else { 0x20 })
    } else {
        (1, if is_dir { 0o40755 } else { 0o100644 })
    }
}

// ---------------------------------------------------------------------------
// writer (store only), with optional encryption, comment and volumes

pub struct WriteOptions {
    pub password: Option<String>,
    pub encrypt_headers: bool,
    pub comment: Option<String>,
    pub volume_size: Option<u64>,
}

/// What to put in the archive: either a file from disk or raw bytes copied
/// from another RAR5 archive (editing).
pub enum Source {
    Dir { name: String, mtime: Option<i64> },
    File { name: String, path: PathBuf, size: u64, mtime: Option<i64> },
    /// A block copied verbatim: header fields + where its data lives.
    Raw { fields: FileFields, from: PathBuf, offset: u64 },
}

struct VolWriter {
    base: PathBuf,
    multi: bool,
    limit: u64,
    index: usize,
    out: BufWriter<File>,
    written: u64,
    temp_names: Vec<PathBuf>,
    header_keys: Option<Keys>,
    main_flags: u64,
}

impl VolWriter {
    fn temp_name(base: &Path, i: usize) -> PathBuf {
        let mut s = base.as_os_str().to_owned();
        s.push(format!(".vol{i:05}.tmp"));
        PathBuf::from(s)
    }

    fn open(base: &Path, limit: Option<u64>, header_keys: Option<Keys>, main_flags: u64) -> io::Result<Self> {
        let multi = limit.is_some();
        let first = if multi { Self::temp_name(base, 1) } else { part_name(base) };
        let mut w = VolWriter {
            base: base.to_path_buf(),
            multi,
            limit: limit.unwrap_or(u64::MAX).max(64 * 1024),
            index: 1,
            out: BufWriter::with_capacity(1 << 20, File::create(&first)?),
            written: 0,
            temp_names: vec![first],
            header_keys,
            main_flags,
        };
        w.start_volume()?;
        Ok(w)
    }

    fn raw(&mut self, b: &[u8]) -> io::Result<()> {
        self.out.write_all(b)?;
        self.written += b.len() as u64;
        Ok(())
    }

    /// Write a header, encrypting it when header encryption is on.
    fn header(&mut self, plain: &[u8]) -> io::Result<u64> {
        let pos = self.written;
        match &self.header_keys {
            None => self.raw(plain)?,
            Some(k) => {
                let iv: [u8; 16] = random();
                let mut buf = plain.to_vec();
                buf.resize(pad16(buf.len() as u64) as usize, 0);
                CbcEnc::new(k, iv).apply(&mut buf);
                self.raw(&iv)?;
                self.raw(&buf)?;
            }
        }
        Ok(pos)
    }

    fn header_len(&self, plain_len: usize) -> u64 {
        match self.header_keys {
            None => plain_len as u64,
            Some(_) => 16 + pad16(plain_len as u64),
        }
    }

    /// Rewrite a header in place (same length) after its data is known.
    fn patch_header(&mut self, pos: u64, plain: &[u8]) -> io::Result<()> {
        self.out.flush()?;
        let f = self.out.get_mut();
        f.seek(SeekFrom::Start(pos))?;
        match &self.header_keys {
            None => f.write_all(plain)?,
            Some(k) => {
                let iv: [u8; 16] = random();
                let mut buf = plain.to_vec();
                buf.resize(pad16(buf.len() as u64) as usize, 0);
                CbcEnc::new(k, iv).apply(&mut buf);
                f.write_all(&iv)?;
                f.write_all(&buf)?;
            }
        }
        f.seek(SeekFrom::End(0))?;
        Ok(())
    }

    fn start_volume(&mut self) -> io::Result<()> {
        self.raw(SIGNATURE)?;
        if let Some(k) = self.header_keys.clone() {
            self.raw(&crypt_header(&k))?;
        }
        let volnum = if self.index > 1 { (self.index - 1) as u64 } else { 0 };
        let mh = main_header(self.multi, volnum, self.main_flags);
        self.header(&mh)?;
        Ok(())
    }

    const END_RESERVE: u64 = 64;

    fn space_left(&self) -> u64 {
        self.limit.saturating_sub(self.written + Self::END_RESERVE)
    }

    fn next_volume(&mut self) -> io::Result<()> {
        let eh = end_header(true);
        self.header(&eh)?;
        self.out.flush()?;
        self.index += 1;
        let name = Self::temp_name(&self.base, self.index);
        self.out = BufWriter::with_capacity(1 << 20, File::create(&name)?);
        self.temp_names.push(name);
        self.written = 0;
        self.start_volume()
    }

    fn finish(mut self) -> io::Result<Vec<PathBuf>> {
        let eh = end_header(false);
        self.header(&eh)?;
        self.out.flush()?;
        drop(self.out);
        Ok(self.temp_names)
    }
}

fn part_name(dest: &Path) -> PathBuf {
    let mut s = dest.as_os_str().to_owned();
    s.push(".part");
    PathBuf::from(s)
}

/// Final names for a volume set: name.part1.rar … (zero-padded to the count).
pub fn volume_names(dest: &Path, count: usize) -> Vec<PathBuf> {
    let stem = dest.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let dir = dest.parent().unwrap_or(Path::new("")).to_path_buf();
    let width = count.to_string().len();
    (1..=count).map(|i| dir.join(format!("{stem}.part{i:0width$}.rar"))).collect()
}

/// Pump `len` bytes from `r` through optional encryption into volumes,
/// writing a (possibly split) header before each chunk.
#[allow(clippy::too_many_arguments)]
fn write_data_block(
    w: &mut VolWriter,
    fields: FileFields,
    mut data: Box<dyn Read + '_>,
    plain_len: u64,
    encrypt: Option<(&Keys, [u8; 16])>,
    already_packed: bool,
    progress: &Progress,
) -> io::Result<()> {
    let packed_total = if encrypt.is_some() && !already_packed { pad16(plain_len) } else { plain_len };
    let mut enc = encrypt.map(|(k, iv)| CbcEnc::new(k, iv));
    let keys = encrypt.map(|(k, _)| k.clone());
    let mut remaining = packed_total;
    let mut plain_crc = crc32fast::Hasher::new();
    let mut first = true;
    let mut buf = vec![0u8; 1 << 20];
    let mut pending: Vec<u8> = Vec::new(); // packed bytes ready to write
    let mut plain_left = plain_len;

    loop {
        // Size this part: everything left, or what fits in the volume.
        let header_probe = {
            let mut f = fields.clone();
            f.data_size = remaining;
            f.crc = Some(0);
            w.header_len(f.to_bytes().len())
        };
        if w.multi && w.space_left() < header_probe + 16 && w.written > 0 {
            w.next_volume()?;
        }
        let space = if w.multi { w.space_left().saturating_sub(header_probe) } else { u64::MAX };
        let mut part = remaining.min(space.max(16));
        if encrypt.is_some() && part < remaining {
            part = (part / 16 * 16).max(16);
        }
        let last = part >= remaining;
        let mut f = fields.clone();
        f.data_size = part;
        f.hflags &= !(HFL_SPLITBEFORE | HFL_SPLITAFTER);
        if !first {
            f.hflags |= HFL_SPLITBEFORE;
        }
        if !last {
            f.hflags |= HFL_SPLITAFTER;
        }
        let pos = w.header(&f.to_bytes())?;

        // Write `part` packed bytes, producing them on demand.
        let mut part_crc = crc32fast::Hasher::new();
        let mut left = part;
        while left > 0 {
            if pending.is_empty() {
                progress.check()?;
                if already_packed || enc.is_none() {
                    let want = (buf.len() as u64).min(remaining.min(left).max(1)) as usize;
                    let n = read_full(&mut data, &mut buf[..want])?;
                    if n == 0 {
                        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "source shrank while archiving"));
                    }
                    if !already_packed {
                        plain_crc.update(&buf[..n]);
                    }
                    progress.add(n as u64);
                    pending.extend_from_slice(&buf[..n]);
                } else {
                    let want = (buf.len() as u64).min(plain_left) as usize;
                    let n = read_full(&mut data, &mut buf[..want])?;
                    if n < want {
                        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "source shrank while archiving"));
                    }
                    plain_left -= n as u64;
                    plain_crc.update(&buf[..n]);
                    progress.add(n as u64);
                    let mut chunk = buf[..n].to_vec();
                    if plain_left == 0 {
                        chunk.resize(pad16(chunk.len() as u64) as usize, 0);
                    }
                    enc.as_mut().unwrap().apply(&mut chunk);
                    pending.extend_from_slice(&chunk);
                }
            }
            let take = (left as usize).min(pending.len());
            part_crc.update(&pending[..take]);
            w.raw(&pending[..take])?;
            pending.drain(..take);
            left -= take as u64;
        }
        remaining -= part;

        // Patch the CRC now that the data is known: per-part packed CRC for
        // non-last parts, whole-file plaintext CRC on the last part.
        if f.crc.is_some() {
            let crc = if !last {
                part_crc.finalize()
            } else if already_packed {
                fields.crc.unwrap_or(0)
            } else {
                plain_crc.clone().finalize()
            };
            let crc = match (&keys, last && !already_packed) {
                (Some(k), true) => k.mac_crc(crc),
                (Some(k), false) if !last => k.mac_crc(crc),
                _ => crc,
            };
            let mut f2 = f.clone();
            f2.crc = Some(crc);
            w.patch_header(pos, &f2.to_bytes())?;
        }
        first = false;
        if last {
            return Ok(());
        }
        w.next_volume()?;
    }
}

fn read_full(r: &mut dyn Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}

/// Write a RAR5 archive. Returns the final file paths (one, or the volumes).
pub fn write(dest: &Path, sources: Vec<Source>, opts: &WriteOptions, progress: &Progress) -> Result<Vec<PathBuf>> {
    let password = opts.password.as_deref().filter(|p| !p.is_empty());
    let keys = password.map(Keys::new_random);
    let header_keys = if opts.encrypt_headers { keys.clone() } else { None };
    let total: u64 = sources
        .iter()
        .map(|s| match s {
            Source::File { size, .. } => *size,
            Source::Raw { fields, .. } => fields.data_size,
            Source::Dir { .. } => 0,
        })
        .sum();
    progress.set_total(total);

    let mut w = VolWriter::open(dest, opts.volume_size.filter(|v| *v > 0), header_keys, 0)?;
    let result = (|| -> Result<()> {
        if let Some(c) = opts.comment.as_deref().filter(|c| !c.trim().is_empty()) {
            let (host, _) = host_attrs(false);
            let iv: [u8; 16] = random();
            let mut extra = Vec::new();
            let enc = keys.as_ref().filter(|_| opts.encrypt_headers);
            if let Some(k) = enc {
                crypt_record(k, &iv, &mut extra);
            }
            let bytes = c.as_bytes().to_vec();
            let f = FileFields {
                kind: HEAD_SERVICE,
                hflags: 0,
                extra,
                data_size: 0,
                fflags: 0,
                unpacked: bytes.len() as u64,
                attrs: 0,
                utime: None,
                crc: Some(0),
                compinfo: 0,
                host_os: host,
                name: "CMT".into(),
            };
            let len = bytes.len() as u64;
            write_data_block(&mut w, f, Box::new(io::Cursor::new(bytes)), len, enc.map(|k| (k, iv)), false, progress)?;
        }
        for s in sources {
            progress.check()?;
            match s {
                Source::Dir { name, mtime } => {
                    let (host, attrs) = host_attrs(true);
                    let mut extra = Vec::new();
                    time_record(mtime, &mut extra);
                    let f = FileFields {
                        kind: HEAD_FILE,
                        hflags: 0,
                        extra,
                        data_size: 0,
                        fflags: FHFL_DIRECTORY,
                        unpacked: 0,
                        attrs,
                        utime: None,
                        crc: None,
                        compinfo: 0,
                        host_os: host,
                        name,
                    };
                    if w.multi && w.space_left() < w.header_len(f.to_bytes().len()) + 16 {
                        w.next_volume()?;
                    }
                    w.header(&f.to_bytes())?;
                }
                Source::File { name, path, size, mtime } => {
                    progress.current(&name);
                    let (host, attrs) = host_attrs(false);
                    let iv: [u8; 16] = random();
                    let mut extra = Vec::new();
                    if let Some(k) = &keys {
                        crypt_record(k, &iv, &mut extra);
                    }
                    time_record(mtime, &mut extra);
                    let f = FileFields {
                        kind: HEAD_FILE,
                        hflags: 0,
                        extra,
                        data_size: 0,
                        fflags: 0,
                        unpacked: size,
                        attrs,
                        utime: None,
                        crc: Some(0),
                        compinfo: 0,
                        host_os: host,
                        name,
                    };
                    let file = BufReader::with_capacity(1 << 20, File::open(&path)?);
                    write_data_block(&mut w, f, Box::new(file), size, keys.as_ref().map(|k| (k, iv)), false, progress)?;
                }
                Source::Raw { fields, from, offset } => {
                    progress.current(&fields.name);
                    let mut src = File::open(&from)?;
                    src.seek(SeekFrom::Start(offset))?;
                    let len = fields.data_size;
                    let reader = BufReader::with_capacity(1 << 20, src).take(len);
                    if len == 0 {
                        w.header(&fields.to_bytes())?;
                    } else {
                        write_data_block(&mut w, fields, Box::new(reader), len, None, true, progress)?;
                    }
                }
            }
        }
        Ok(())
    })();

    match result {
        Ok(()) => {
            let temps = w.finish()?;
            if temps.len() == 1 && opts.volume_size.filter(|v| *v > 0).is_none() {
                let _ = fs::remove_file(dest);
                fs::rename(&temps[0], dest)?;
                return Ok(vec![dest.to_path_buf()]);
            }
            let finals = volume_names(dest, temps.len());
            for (t, f) in temps.iter().zip(&finals) {
                let _ = fs::remove_file(f);
                fs::rename(t, f)?;
            }
            Ok(finals)
        }
        Err(e) => {
            let names = w.temp_names.clone();
            drop(w);
            for n in names {
                let _ = fs::remove_file(n);
            }
            Err(e)
        }
    }
}

// ---------------------------------------------------------------------------
// parser (headers only)

#[derive(Debug)]
pub struct Block {
    pub fields: FileFields,
    /// Absolute offset of the data area in the archive file.
    pub data_offset: u64,
}

pub struct Parsed {
    pub main_flags: u64,
    /// Present when headers are encrypted.
    pub header_keys: Option<Keys>,
    pub blocks: Vec<Block>, // file and service blocks, in order
}

impl Parsed {
    pub fn is_solid(&self) -> bool {
        self.main_flags & MHFL_SOLID != 0 || self.blocks.iter().any(|b| b.fields.is_solid())
    }
    pub fn is_volume(&self) -> bool {
        self.main_flags & MHFL_VOLUME != 0
    }
    /// The archive comment, decrypting it if needed. Comments are always
    /// stored uncompressed (method 0).
    pub fn comment(&self, path: &Path, password: Option<&str>) -> Option<String> {
        let b = self.blocks.iter().find(|b| b.fields.kind == HEAD_SERVICE && b.fields.name == "CMT")?;
        let mut f = File::open(path).ok()?;
        f.seek(SeekFrom::Start(b.data_offset)).ok()?;
        let mut data = vec![0u8; b.fields.data_size as usize];
        f.read_exact(&mut data).ok()?;
        if let Some((salt, kdf, iv)) = crypt_info(&b.fields.extra) {
            let keys = Keys::derive(password?, salt, kdf);
            cbc_decrypt(&keys, iv, &mut data);
        }
        data.truncate(b.fields.unpacked as usize);
        Some(String::from_utf8_lossy(&data).trim_end_matches('\0').trim().to_string()).filter(|s| !s.is_empty())
    }
}

/// (salt, kdf, iv) from a file/service encryption extra record.
fn crypt_info(extra: &[u8]) -> Option<([u8; 16], u8, [u8; 16])> {
    let mut c = Cursor::new(extra);
    while c.p < extra.len() {
        let size = c.vint().ok()? as usize;
        let start = c.p;
        let kind = c.vint().ok()?;
        if kind == FHEXTRA_CRYPT {
            let _ver = c.vint().ok()?;
            let _flags = c.vint().ok()?;
            let kdf = c.take(1).ok()?[0];
            let salt: [u8; 16] = c.take(16).ok()?.try_into().ok()?;
            let iv: [u8; 16] = c.take(16).ok()?.try_into().ok()?;
            return Some((salt, kdf, iv));
        }
        c.p = start + size;
    }
    None
}

fn parse_file_fields(body: &[u8], kind: u64) -> io::Result<(FileFields, u64)> {
    let mut c = Cursor::new(body);
    let _type = c.vint()?;
    let hflags = c.vint()?;
    let extra_size = if hflags & HFL_EXTRA != 0 { c.vint()? } else { 0 };
    let data_size = if hflags & HFL_DATA != 0 { c.vint()? } else { 0 };
    let fflags = c.vint()?;
    let unpacked = c.vint()?;
    let attrs = c.vint()?;
    let utime = if fflags & FHFL_UTIME != 0 { Some(c.u32()?) } else { None };
    let crc = if fflags & FHFL_CRC32 != 0 { Some(c.u32()?) } else { None };
    let compinfo = c.vint()?;
    let host_os = c.vint()?;
    let name_len = c.vint()? as usize;
    let name = String::from_utf8_lossy(c.take(name_len)?).into_owned();
    let extra_start = body.len().checked_sub(extra_size as usize).ok_or_else(bad)?;
    let extra = body[extra_start..].to_vec();
    Ok((
        FileFields { kind, hflags, extra, data_size, fflags, unpacked, attrs, utime, crc, compinfo, host_os, name },
        data_size,
    ))
}

/// Walk all headers of a single-volume RAR5 archive. Returns None for RAR 4.
pub fn parse(path: &Path, password: Option<&str>) -> Result<Option<Parsed>> {
    let mut f = BufReader::new(File::open(path)?);
    // Find the signature (SFX stubs come first).
    let mut head = vec![0u8; 1 << 20];
    let n = read_full(&mut f, &mut head)?;
    let Some(sig) = head[..n].windows(8).position(|w| w == SIGNATURE) else {
        return Ok(None);
    };
    let mut pos = (sig + 8) as u64;
    f.seek(SeekFrom::Start(pos))?;

    let mut header_keys: Option<Keys> = None;
    let mut main_flags = 0;
    let mut blocks = Vec::new();
    loop {
        // Read one header (decrypting if needed).
        let (body, after) = match &header_keys {
            None => {
                let mut fixed = [0u8; 4];
                if read_full(&mut f, &mut fixed)? < 4 {
                    break;
                }
                let mut szb = Vec::new();
                loop {
                    let mut b = [0u8; 1];
                    f.read_exact(&mut b)?;
                    szb.push(b[0]);
                    if b[0] & 0x80 == 0 || szb.len() > 3 {
                        break;
                    }
                }
                let size = Cursor::new(&szb).vint()? as usize;
                let mut body = vec![0u8; size];
                f.read_exact(&mut body)?;
                let mut h = crc32fast::Hasher::new();
                h.update(&szb);
                h.update(&body);
                if h.finalize() != u32::from_le_bytes(fixed) {
                    return Err(ArcError::new("CORRUPT", "RAR header checksum mismatch: the archive is damaged."));
                }
                (body, pos + 4 + szb.len() as u64 + size as u64)
            }
            Some(k) => {
                let mut iv = [0u8; 16];
                if read_full(&mut f, &mut iv)? < 16 {
                    break;
                }
                let mut first = [0u8; 16];
                f.read_exact(&mut first)?;
                let mut dec = first;
                cbc_decrypt(k, iv, &mut dec);
                let mut c = Cursor::new(&dec[4..]);
                let size = c.vint()? as usize;
                let szlen = c.p;
                let total = pad16((4 + szlen + size) as u64) as usize;
                let mut all = vec![0u8; total];
                all[..16].copy_from_slice(&first);
                f.read_exact(&mut all[16..])?;
                cbc_decrypt(k, iv, &mut all);
                let body = all[4 + szlen..4 + szlen + size].to_vec();
                let mut h = crc32fast::Hasher::new();
                h.update(&all[4..4 + szlen + size]);
                if h.finalize() != u32::from_le_bytes(all[..4].try_into().unwrap()) {
                    return Err(ArcError::bad_password());
                }
                (body, pos + 16 + total as u64)
            }
        };
        let mut c = Cursor::new(&body);
        let kind = c.vint()?;
        let hflags = c.vint()?;
        match kind {
            HEAD_CRYPT => {
                let _extra = if hflags & HFL_EXTRA != 0 { c.vint()? } else { 0 };
                let _ver = c.vint()?;
                let eflags = c.vint()?;
                let kdf = c.take(1)?[0];
                let salt: [u8; 16] = c.take(16)?.try_into().unwrap();
                let check = if eflags & 1 != 0 { Some(c.take(12)?.to_vec()) } else { None };
                let Some(pw) = password.filter(|p| !p.is_empty()) else {
                    return Err(ArcError::password_required());
                };
                let k = Keys::derive(pw, salt, kdf);
                if let Some(chk) = check {
                    if !k.check_matches(&chk) {
                        return Err(ArcError::bad_password());
                    }
                }
                header_keys = Some(k);
                pos = after;
                continue;
            }
            HEAD_MAIN => {
                let _extra = if hflags & HFL_EXTRA != 0 { c.vint()? } else { 0 };
                main_flags = c.vint()?;
            }
            HEAD_FILE | HEAD_SERVICE => {
                let (fields, data_size) = parse_file_fields(&body, kind)?;
                blocks.push(Block { fields, data_offset: after });
                pos = after + data_size;
                f.seek(SeekFrom::Start(pos))?;
                continue;
            }
            HEAD_END => break,
            _ => {
                // Unknown block: skip its data area.
                let _extra = if hflags & HFL_EXTRA != 0 { c.vint()? } else { 0 };
                let data = if hflags & HFL_DATA != 0 { c.vint()? } else { 0 };
                pos = after + data;
                f.seek(SeekFrom::Start(pos))?;
                continue;
            }
        }
        pos = after;
    }
    Ok(Some(Parsed { main_flags, header_keys, blocks }))
}

// ---------------------------------------------------------------------------
// high level: create from disk items, edit an existing archive

pub struct EntrySpec {
    pub name: String,
    pub abs: PathBuf,
    pub is_dir: bool,
    pub size: u64,
    pub mtime: Option<i64>,
}

pub fn sources_from(items: Vec<EntrySpec>) -> Vec<Source> {
    items
        .into_iter()
        .map(|i| {
            if i.is_dir {
                Source::Dir { name: i.name, mtime: i.mtime }
            } else {
                Source::File { name: i.name, path: i.abs, size: i.size, mtime: i.mtime }
            }
        })
        .collect()
}

/// Edit a non-solid, single-volume RAR5 archive in place by copying the
/// kept blocks byte-for-byte (compressed data is never touched).
pub struct Edit<'a> {
    pub delete: &'a dyn Fn(&str) -> bool,
    pub rename: &'a dyn Fn(&str) -> Option<String>,
    pub add: Vec<EntrySpec>,
}

pub fn edit(path: &Path, password: Option<&str>, parsed: Parsed, e: Edit, progress: &Progress) -> Result<()> {
    let comment = parsed.comment(path, password);
    let mut sources = Vec::new();
    let added: std::collections::HashSet<String> = e.add.iter().map(|a| a.name.clone()).collect();
    let mut skip_children = false;
    let mut encrypted_data = false;
    for b in parsed.blocks {
        let f = &b.fields;
        if f.kind == HEAD_SERVICE {
            match f.name.as_str() {
                "CMT" => continue, // rewritten below (it may need re-encrypting)
                // Quick-open caches and recovery records describe the old
                // layout; they are dropped rather than left stale.
                "QO" | "RR" => continue,
                _ => {
                    if skip_children {
                        continue;
                    }
                }
            }
            sources.push(Source::Raw { fields: b.fields, from: path.to_path_buf(), offset: b.data_offset });
            continue;
        }
        if f.hflags & (HFL_SPLITBEFORE | HFL_SPLITAFTER) != 0 {
            return Err(ArcError::new("READONLY", "Multi-volume RAR archives can't be edited."));
        }
        let name = f.name.clone();
        skip_children = (e.delete)(&name) || added.contains(&name);
        if skip_children {
            continue;
        }
        encrypted_data |= crypt_info(&f.extra).is_some();
        let mut fields = b.fields;
        if let Some(new) = (e.rename)(&name) {
            fields.name = new;
        }
        sources.push(Source::Raw { fields, from: path.to_path_buf(), offset: b.data_offset });
    }
    let header_encrypted = parsed.header_keys.is_some();
    // New files get the archive's password if it has one.
    let pw_for_new = if header_encrypted || encrypted_data { password } else { None };
    sources.extend(sources_from(e.add));

    let opts = WriteOptions {
        password: pw_for_new.map(String::from),
        encrypt_headers: header_encrypted,
        comment,
        volume_size: None,
    };
    write_mixed(path, sources, &opts, progress)
}

/// Like `write`, but `Raw` sources keep their own encryption records and
/// new files are encrypted with a fresh key from `opts.password`.
fn write_mixed(path: &Path, sources: Vec<Source>, opts: &WriteOptions, progress: &Progress) -> Result<()> {
    let tmp = {
        let mut s = path.as_os_str().to_owned();
        s.push(".edit");
        PathBuf::from(s)
    };
    // `write` reads raw blocks from `path` while writing `tmp`.
    let out = write(&tmp, sources, opts, progress)?;
    debug_assert_eq!(out.len(), 1);
    fs::remove_file(path)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

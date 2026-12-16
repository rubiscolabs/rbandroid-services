//! Minimal, robust ZIP reader specialised for APKs.
//!
//! * The central directory is authoritative (so data descriptors, whose sizes are
//!   repeated in the central directory, need no special handling, and an APK
//!   Signing Block sitting between the last entry and the central directory is
//!   simply never visited).
//! * Stored (0) and deflated (8) entries; ZIP64 end records/extra fields.
//! * Random access through [`ReadAt`] so big APKs are never loaded into memory.
//! * Decompression is bounded: the inflated size must match the central directory
//!   and may not exceed a sane ratio of the compressed size.

use crate::error::{Error, Rd, Result};
use std::collections::HashMap;
use std::io::{self, Read};
use std::sync::Arc;

/// Positional read source (a file, or a byte buffer).
pub trait ReadAt: Send + Sync {
    fn len(&self) -> u64;
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Read up to `buf.len()` bytes at `off`; returns the number read (0 at EOF).
    fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<usize>;
}

impl ReadAt for Vec<u8> {
    fn len(&self) -> u64 {
        self.as_slice().len() as u64
    }
    fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<usize> {
        let Ok(off) = usize::try_from(off) else {
            return Ok(0);
        };
        if off >= self.as_slice().len() {
            return Ok(0);
        }
        let n = buf.len().min(self.as_slice().len() - off);
        buf[..n].copy_from_slice(&self[off..off + n]);
        Ok(n)
    }
}

/// A file opened for positional reads.
pub struct FileSource {
    file: std::fs::File,
    len: u64,
}

impl FileSource {
    pub fn open(path: impl AsRef<std::path::Path>) -> io::Result<Self> {
        let file = std::fs::File::open(path)?;
        let len = file.metadata()?.len();
        Ok(FileSource { file, len })
    }
}

impl ReadAt for FileSource {
    fn len(&self) -> u64 {
        self.len
    }
    fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<usize> {
        use std::os::unix::fs::FileExt;
        self.file.read_at(buf, off)
    }
}

pub(crate) fn read_exact_at(src: &dyn ReadAt, mut off: u64, mut buf: &mut [u8]) -> io::Result<()> {
    while !buf.is_empty() {
        let n = src.read_at(off, buf)?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "unexpected end of file",
            ));
        }
        off += n as u64;
        buf = &mut buf[n..];
    }
    Ok(())
}

pub(crate) fn read_vec_at(src: &dyn ReadAt, off: u64, len: u64) -> Result<Vec<u8>> {
    let end = off
        .checked_add(len)
        .ok_or_else(|| Error::Zip("offset overflow".into()))?;
    if end > src.len() {
        return Err(Error::Zip(format!(
            "read {off}+{len} beyond end of file ({})",
            src.len()
        )));
    }
    let mut v = vec![0u8; len as usize];
    read_exact_at(src, off, &mut v)?;
    Ok(v)
}

pub const METHOD_STORED: u16 = 0;
pub const METHOD_DEFLATED: u16 = 8;

/// One central directory record.
#[derive(Debug, Clone)]
pub struct ZipEntry {
    pub name: String,
    pub method: u16,
    pub flags: u16,
    pub crc32: u32,
    pub compressed_size: u64,
    pub size: u64,
    pub local_header_offset: u64,
    pub dos_time: u16,
    pub dos_date: u16,
    pub external_attrs: u32,
    /// Raw central directory extra field.
    pub extra: Vec<u8>,
}

impl ZipEntry {
    pub fn is_dir(&self) -> bool {
        self.name.ends_with('/')
    }
    pub fn is_stored(&self) -> bool {
        self.method == METHOD_STORED
    }
}

/// Where the interesting structures of the file are.
#[derive(Debug, Clone, Copy, Default)]
pub struct ZipLayout {
    /// Offset of the first central directory record.
    pub cd_offset: u64,
    pub cd_size: u64,
    /// Offset of the (non-ZIP64) end of central directory record.
    pub eocd_offset: u64,
    pub zip64: bool,
    pub file_len: u64,
}

pub struct ZipArchive {
    src: Arc<dyn ReadAt>,
    entries: Vec<ZipEntry>,
    index: HashMap<String, usize>,
    layout: ZipLayout,
}

const SIG_EOCD: u32 = 0x0605_4b50;
const SIG_EOCD64: u32 = 0x0606_4b50;
const SIG_LOC64: u32 = 0x0706_4b50;
const SIG_CD: u32 = 0x0201_4b50;
const SIG_LOCAL: u32 = 0x0403_4b50;

/// Maximum central directory we are willing to load.
const MAX_CD: u64 = 256 << 20;
/// Default cap for one in-memory entry read.
pub const DEFAULT_MAX_ENTRY: u64 = 1 << 30;

fn zerr(m: String) -> Error {
    Error::Zip(m)
}

impl ZipArchive {
    pub fn open(src: Arc<dyn ReadAt>) -> Result<ZipArchive> {
        let len = src.len();
        if len < 22 {
            return Err(Error::Zip("file too small to be a ZIP".into()));
        }
        // End of central directory: last 22 + 65535 bytes.
        let tail_len = len.min(22 + 65535);
        let tail_off = len - tail_len;
        let tail = read_vec_at(&*src, tail_off, tail_len)?;
        let mut eocd_pos = None;
        let mut i = tail.len() - 22;
        loop {
            if tail[i..i + 4] == SIG_EOCD.to_le_bytes() {
                let clen = u16::from_le_bytes([tail[i + 20], tail[i + 21]]) as usize;
                if i + 22 + clen <= tail.len() {
                    eocd_pos = Some(i);
                    break;
                }
            }
            if i == 0 {
                break;
            }
            i -= 1;
        }
        let i = eocd_pos.ok_or_else(|| Error::Zip("end of central directory not found".into()))?;
        let r = Rd::new(&tail, zerr);
        let eocd_offset = tail_off + i as u64;
        let disk = r.u16(i + 4)?;
        let cd_disk = r.u16(i + 6)?;
        let mut n_entries = r.u16(i + 10)? as u64;
        let mut cd_size = r.u32(i + 12)? as u64;
        let mut cd_offset = r.u32(i + 16)? as u64;
        let mut zip64 = false;
        if n_entries == 0xFFFF || cd_size == 0xFFFF_FFFF || cd_offset == 0xFFFF_FFFF {
            // ZIP64 locator sits right before the EOCD.
            if eocd_offset >= 20 {
                let loc = read_vec_at(&*src, eocd_offset - 20, 20)?;
                let lr = Rd::new(&loc, zerr);
                if lr.u32(0)? == SIG_LOC64 {
                    let off64 = lr.u64(8)?;
                    let rec = read_vec_at(&*src, off64, 56.min(len.saturating_sub(off64)))?;
                    let rr = Rd::new(&rec, zerr);
                    if rr.u32(0)? != SIG_EOCD64 {
                        return Err(Error::Zip("bad ZIP64 end of central directory".into()));
                    }
                    n_entries = rr.u64(32)?;
                    cd_size = rr.u64(40)?;
                    cd_offset = rr.u64(48)?;
                    zip64 = true;
                }
            }
        } else if (disk != 0 || cd_disk != 0) && !(disk == 0xFFFF) {
            return Err(Error::Zip("multi-disk archives are not supported".into()));
        }
        if cd_size > MAX_CD {
            return Err(Error::Zip(format!(
                "central directory too large ({cd_size})"
            )));
        }
        let end = cd_offset.checked_add(cd_size);
        if end.is_none() || end.unwrap() > eocd_offset.max(len) {
            return Err(Error::Zip("central directory out of bounds".into()));
        }
        let cd = read_vec_at(&*src, cd_offset, cd_size)?;
        let c = Rd::new(&cd, zerr);
        let mut entries = Vec::new();
        let mut index = HashMap::new();
        let mut p = 0usize;
        while p < cd.len() {
            if p + 46 > cd.len() {
                return Err(Error::Zip("truncated central directory record".into()));
            }
            if c.u32(p)? != SIG_CD {
                return Err(Error::Zip(format!(
                    "bad central directory signature at {p}"
                )));
            }
            let flags = c.u16(p + 8)?;
            let method = c.u16(p + 10)?;
            let dos_time = c.u16(p + 12)?;
            let dos_date = c.u16(p + 14)?;
            let crc32 = c.u32(p + 16)?;
            let mut csize = c.u32(p + 20)? as u64;
            let mut usize_ = c.u32(p + 24)? as u64;
            let nlen = c.u16(p + 28)? as usize;
            let elen = c.u16(p + 30)? as usize;
            let clen = c.u16(p + 32)? as usize;
            let ext_attr = c.u32(p + 38)?;
            let mut lho = c.u32(p + 42)? as u64;
            let name_b = c.slice(p + 46, nlen)?;
            let extra = c.slice(p + 46 + nlen, elen)?;
            // ZIP64 extended information.
            let mut ex = 0usize;
            let er = Rd::new(extra, zerr);
            let mut need = (
                usize_ == 0xFFFF_FFFF,
                csize == 0xFFFF_FFFF,
                lho == 0xFFFF_FFFF,
            );
            while ex + 4 <= extra.len() {
                let id = er.u16(ex)?;
                let sz = er.u16(ex + 2)? as usize;
                let body = er.slice(ex + 4, sz.min(extra.len() - ex - 4))?;
                if id == 0x0001 {
                    let br = Rd::new(body, zerr);
                    let mut q = 0;
                    if need.0 {
                        usize_ = br.u64(q)?;
                        q += 8;
                        need.0 = false;
                    }
                    if need.1 {
                        csize = br.u64(q)?;
                        q += 8;
                        need.1 = false;
                    }
                    if need.2 {
                        lho = br.u64(q)?;
                        need.2 = false;
                    }
                }
                ex += 4 + sz;
            }
            let name = String::from_utf8_lossy(name_b).into_owned();
            let idx = entries.len();
            index.entry(name.clone()).or_insert(idx);
            entries.push(ZipEntry {
                name,
                method,
                flags,
                crc32,
                compressed_size: csize,
                size: usize_,
                local_header_offset: lho,
                dos_time,
                dos_date,
                external_attrs: ext_attr,
                extra: extra.to_vec(),
            });
            p += 46 + nlen + elen + clen;
        }
        if n_entries != 0xFFFF && n_entries != entries.len() as u64 && !zip64 {
            // Tolerated (Android only walks the directory), but a mismatch with a
            // non-saturated count means the directory is damaged.
            return Err(Error::Zip(format!(
                "central directory has {} entries, end record says {n_entries}",
                entries.len()
            )));
        }
        Ok(ZipArchive {
            src,
            entries,
            index,
            layout: ZipLayout {
                cd_offset,
                cd_size,
                eocd_offset,
                zip64,
                file_len: len,
            },
        })
    }

    pub fn entries(&self) -> &[ZipEntry] {
        &self.entries
    }
    pub fn by_name(&self, name: &str) -> Option<&ZipEntry> {
        self.index.get(name).map(|&i| &self.entries[i])
    }
    pub fn contains(&self, name: &str) -> bool {
        self.index.contains_key(name)
    }
    pub fn layout(&self) -> ZipLayout {
        self.layout
    }
    pub fn source(&self) -> &Arc<dyn ReadAt> {
        &self.src
    }

    /// Offset in the file where the (possibly compressed) data of `e` starts. Reads the
    /// local file header, whose extra field length may differ from the central one.
    pub fn data_offset(&self, e: &ZipEntry) -> Result<u64> {
        let hdr = read_vec_at(&*self.src, e.local_header_offset, 30)
            .map_err(|_| Error::Zip(format!("{}: local header out of bounds", e.name)))?;
        let r = Rd::new(&hdr, zerr);
        if r.u32(0)? != SIG_LOCAL {
            return Err(Error::Zip(format!(
                "{}: bad local header signature",
                e.name
            )));
        }
        let n = r.u16(26)? as u64;
        let x = r.u16(28)? as u64;
        let off = e.local_header_offset + 30 + n + x;
        match off.checked_add(e.compressed_size) {
            Some(end) if end <= self.layout.file_len => Ok(off),
            _ => Err(Error::Zip(format!("{}: data out of bounds", e.name))),
        }
    }

    /// Read and inflate a whole entry (verifying size and CRC-32), refusing entries
    /// above [`DEFAULT_MAX_ENTRY`].
    pub fn read(&self, e: &ZipEntry) -> Result<Vec<u8>> {
        self.read_limited(e, DEFAULT_MAX_ENTRY)
    }

    pub fn read_limited(&self, e: &ZipEntry, max: u64) -> Result<Vec<u8>> {
        if e.size > max {
            return Err(Error::Zip(format!(
                "{}: entry too large ({} > {max})",
                e.name, e.size
            )));
        }
        let mut rd = self.reader(e)?;
        let mut out = Vec::with_capacity((e.size as usize).min(1 << 20));
        let mut crc = flate2::Crc::new();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = rd
                .read(&mut buf)
                .map_err(|x| Error::Zip(format!("{}: {x}", e.name)))?;
            if n == 0 {
                break;
            }
            crc.update(&buf[..n]);
            out.extend_from_slice(&buf[..n]);
        }
        if out.len() as u64 != e.size {
            return Err(Error::Zip(format!(
                "{}: inflated {} bytes, directory says {}",
                e.name,
                out.len(),
                e.size
            )));
        }
        if crc.sum() != e.crc32 {
            return Err(Error::Zip(format!("{}: CRC-32 mismatch", e.name)));
        }
        Ok(out)
    }

    pub fn read_by_name(&self, name: &str) -> Result<Vec<u8>> {
        let e = self
            .by_name(name)
            .ok_or_else(|| Error::NotFound(name.to_string()))?;
        self.read(e)
    }

    /// Streaming reader over the *uncompressed* bytes of an entry. Yields exactly
    /// `e.size` bytes at most.
    pub fn reader<'a>(&'a self, e: &ZipEntry) -> Result<Box<dyn Read + 'a>> {
        let off = self.data_offset(e)?;
        let raw = SectionReader {
            src: &*self.src,
            pos: off,
            end: off + e.compressed_size,
        };
        match e.method {
            METHOD_STORED => {
                if e.compressed_size != e.size {
                    return Err(Error::Zip(format!(
                        "{}: stored entry with differing sizes",
                        e.name
                    )));
                }
                Ok(Box::new(raw))
            }
            METHOD_DEFLATED => {
                // Deflate can expand at most ~1032:1; anything beyond is a bomb or garbage.
                if e.size > e.compressed_size.saturating_mul(1100).saturating_add(4096) {
                    return Err(Error::Zip(format!(
                        "{}: implausible compression ratio",
                        e.name
                    )));
                }
                Ok(Box::new(
                    flate2::read::DeflateDecoder::new(raw).take(e.size.saturating_add(1)),
                ))
            }
            m => Err(Error::Unsupported(format!(
                "{}: compression method {m}",
                e.name
            ))),
        }
    }
}

struct SectionReader<'a> {
    src: &'a dyn ReadAt,
    pos: u64,
    end: u64,
}

impl Read for SectionReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.end {
            return Ok(0);
        }
        let want = ((self.end - self.pos) as usize).min(buf.len());
        let n = self.src.read_at(self.pos, &mut buf[..want])?;
        self.pos += n as u64;
        Ok(n)
    }
}

#[cfg(test)]
pub(crate) mod tests_support {
    use super::*;
    /// Build a tiny stored+deflated zip by hand (golden bytes for the structure).
    pub(crate) fn make_zip(files: &[(&str, &[u8], bool)]) -> Vec<u8> {
        use flate2::{Compression, Crc, write::DeflateEncoder};
        use std::io::Write;
        let mut out = Vec::new();
        let mut cd = Vec::new();
        for (name, data, deflate) in files {
            let mut crc = Crc::new();
            crc.update(data);
            let comp = if *deflate {
                let mut e = DeflateEncoder::new(Vec::new(), Compression::default());
                e.write_all(data).unwrap();
                e.finish().unwrap()
            } else {
                data.to_vec()
            };
            let method: u16 = if *deflate { 8 } else { 0 };
            let off = out.len() as u32;
            out.extend_from_slice(&SIG_LOCAL.to_le_bytes());
            out.extend_from_slice(&[20, 0, 0, 0]);
            out.extend_from_slice(&method.to_le_bytes());
            out.extend_from_slice(&[0, 0, 0x21, 0]);
            out.extend_from_slice(&crc.sum().to_le_bytes());
            out.extend_from_slice(&(comp.len() as u32).to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(&comp);
            cd.extend_from_slice(&SIG_CD.to_le_bytes());
            cd.extend_from_slice(&[20, 0, 20, 0, 0, 0]);
            cd.extend_from_slice(&method.to_le_bytes());
            cd.extend_from_slice(&[0, 0, 0x21, 0]);
            cd.extend_from_slice(&crc.sum().to_le_bytes());
            cd.extend_from_slice(&(comp.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(name.len() as u16).to_le_bytes());
            cd.extend_from_slice(&[0; 12]);
            cd.extend_from_slice(&off.to_le_bytes());
            cd.extend_from_slice(name.as_bytes());
        }
        let cd_off = out.len() as u32;
        out.extend_from_slice(&cd);
        out.extend_from_slice(&SIG_EOCD.to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&(files.len() as u16).to_le_bytes());
        out.extend_from_slice(&(files.len() as u16).to_le_bytes());
        out.extend_from_slice(&(cd.len() as u32).to_le_bytes());
        out.extend_from_slice(&cd_off.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }
}

#[cfg(test)]
mod tests {
    use super::tests_support::make_zip;
    use super::*;

    #[test]
    fn stored_and_deflated() {
        let big = vec![b'a'; 100_000];
        let z = make_zip(&[("a.txt", b"hello", false), ("b/c.bin", &big, true)]);
        let ar = ZipArchive::open(Arc::new(z)).unwrap();
        assert_eq!(ar.entries().len(), 2);
        assert_eq!(ar.read_by_name("a.txt").unwrap(), b"hello");
        assert_eq!(ar.read_by_name("b/c.bin").unwrap(), big);
        assert!(ar.read_by_name("nope").is_err());
    }

    fn le16(v: u16) -> [u8; 2] {
        v.to_le_bytes()
    }
    fn le32(v: u32) -> [u8; 4] {
        v.to_le_bytes()
    }

    /// One stored entry written the way streaming zippers do: general purpose flag bit 3,
    /// zero sizes/CRC in the local header, a data descriptor after the data; the central
    /// directory has the real values. With `zip64` the central directory and end record use
    /// the ZIP64 extensions.
    fn streamed_zip(name: &str, data: &[u8], zip64: bool) -> Vec<u8> {
        let mut crc = flate2::Crc::new();
        crc.update(data);
        let mut out = Vec::new();
        out.extend_from_slice(&le32(SIG_LOCAL));
        out.extend_from_slice(&[20, 0, 8, 0, 0, 0, 0, 0, 0x21, 0]);
        out.extend_from_slice(&[0; 12]);
        out.extend_from_slice(&le16(name.len() as u16));
        out.extend_from_slice(&le16(0));
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(data);
        out.extend_from_slice(&le32(0x0807_4b50));
        out.extend_from_slice(&le32(crc.sum()));
        out.extend_from_slice(&le32(data.len() as u32));
        out.extend_from_slice(&le32(data.len() as u32));
        let cd_off = out.len();
        let mut cd = Vec::new();
        cd.extend_from_slice(&le32(SIG_CD));
        cd.extend_from_slice(&[45, 0, 45, 0, 8, 0, 0, 0, 0, 0, 0x21, 0]);
        cd.extend_from_slice(&le32(crc.sum()));
        let extra = if zip64 {
            let mut e = Vec::new();
            e.extend_from_slice(&le16(1));
            e.extend_from_slice(&le16(24));
            e.extend_from_slice(&(data.len() as u64).to_le_bytes());
            e.extend_from_slice(&(data.len() as u64).to_le_bytes());
            e.extend_from_slice(&0u64.to_le_bytes());
            e
        } else {
            vec![]
        };
        let (sz, off) = if zip64 {
            (0xFFFF_FFFFu32, 0xFFFF_FFFFu32)
        } else {
            (data.len() as u32, 0)
        };
        cd.extend_from_slice(&le32(sz));
        cd.extend_from_slice(&le32(sz));
        cd.extend_from_slice(&le16(name.len() as u16));
        cd.extend_from_slice(&le16(extra.len() as u16));
        cd.extend_from_slice(&[0; 10]);
        cd.extend_from_slice(&le32(off));
        cd.extend_from_slice(name.as_bytes());
        cd.extend_from_slice(&extra);
        out.extend_from_slice(&cd);
        if zip64 {
            let rec_off = out.len() as u64;
            out.extend_from_slice(&le32(SIG_EOCD64));
            out.extend_from_slice(&44u64.to_le_bytes());
            out.extend_from_slice(&[45, 0, 45, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            out.extend_from_slice(&1u64.to_le_bytes());
            out.extend_from_slice(&1u64.to_le_bytes());
            out.extend_from_slice(&(cd.len() as u64).to_le_bytes());
            out.extend_from_slice(&(cd_off as u64).to_le_bytes());
            out.extend_from_slice(&le32(SIG_LOC64));
            out.extend_from_slice(&le32(0));
            out.extend_from_slice(&rec_off.to_le_bytes());
            out.extend_from_slice(&le32(1));
        }
        out.extend_from_slice(&le32(SIG_EOCD));
        out.extend_from_slice(&[0; 4]);
        if zip64 {
            out.extend_from_slice(&[0xff; 4]); // entries on disk, total entries
            out.extend_from_slice(&[0xff; 4]); // central directory size
        } else {
            out.extend_from_slice(&le16(1));
            out.extend_from_slice(&le16(1));
            out.extend_from_slice(&le32(cd.len() as u32));
        }
        out.extend_from_slice(&if zip64 {
            [0xff; 4]
        } else {
            le32(cd_off as u32)
        });
        out.extend_from_slice(&le16(0));
        out
    }

    #[test]
    fn data_descriptors_and_zip64() {
        for zip64 in [false, true] {
            let z = streamed_zip("dd.bin", b"streamed payload", zip64);
            let ar = ZipArchive::open(Arc::new(z)).unwrap();
            assert_eq!(ar.layout().zip64, zip64);
            let e = ar.by_name("dd.bin").unwrap();
            assert_eq!(e.size, 16);
            assert_eq!(ar.read(e).unwrap(), b"streamed payload");
        }
    }

    #[test]
    fn data_between_entries_and_directory_is_ignored() {
        // an APK Signing Block lives there; here: 100 junk bytes
        let z = make_zip(&[("a", b"hello", false)]);
        let eocd = z.len() - 22;
        let cd_off = u32::from_le_bytes(z[eocd + 16..eocd + 20].try_into().unwrap()) as usize;
        let mut v = z[..cd_off].to_vec();
        v.extend_from_slice(&[0xAA; 100]);
        v.extend_from_slice(&z[cd_off..]);
        let n = v.len();
        v[n - 6..n - 2].copy_from_slice(&((cd_off + 100) as u32).to_le_bytes());
        let ar = ZipArchive::open(Arc::new(v)).unwrap();
        assert_eq!(ar.read_by_name("a").unwrap(), b"hello");
    }

    #[test]
    fn decompression_bombs_are_refused() {
        let zeros = vec![0u8; 8 << 20];
        let z = make_zip(&[("z", &zeros, true)]);
        // honest: inflates fine
        let ar = ZipArchive::open(Arc::new(z.clone())).unwrap();
        assert_eq!(ar.read_by_name("z").unwrap().len(), zeros.len());
        // claims a gigantic size: refused before inflating
        let eocd = z.len() - 22;
        let cd_off = u32::from_le_bytes(z[eocd + 16..eocd + 20].try_into().unwrap()) as usize;
        let mut big = z.clone();
        big[cd_off + 24..cd_off + 28].copy_from_slice(&0x4000_0000u32.to_le_bytes());
        let ar = ZipArchive::open(Arc::new(big)).unwrap();
        assert!(ar.read_by_name("z").is_err());
        assert!(ar.read_limited(ar.by_name("z").unwrap(), 1 << 20).is_err());
        // claims a small size but the stream is longer: stops and reports the mismatch
        let mut small = z;
        small[cd_off + 24..cd_off + 28].copy_from_slice(&100u32.to_le_bytes());
        let ar = ZipArchive::open(Arc::new(small)).unwrap();
        assert!(ar.read_by_name("z").is_err());
    }

    #[test]
    fn garbage_is_error() {
        assert!(ZipArchive::open(Arc::new(vec![0u8; 10])).is_err());
        assert!(ZipArchive::open(Arc::new(vec![0u8; 1000])).is_err());
        let mut z = make_zip(&[("a", b"xyz", true)]);
        let n = z.len();
        z[n - 6] = 0xff; // cd offset garbage
        assert!(ZipArchive::open(Arc::new(z)).is_err());
    }

    #[test]
    fn corrupt_crc_detected() {
        let mut z = make_zip(&[("a", b"hello world", false)]);
        z[30 + 1 + 2] ^= 1; // flip a data byte
        let ar = ZipArchive::open(Arc::new(z)).unwrap();
        assert!(ar.read_by_name("a").is_err());
    }
}

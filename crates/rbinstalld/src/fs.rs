//! The filesystem seam: every operation installd performs on paths goes through [`Fs`], so it
//! can be tested without root against [`MemFs`] (an in-memory tree that records every
//! chown/chmod/mkdir/...) and run for real with [`RealFs`] (libc).
//!
//! Paths are absolute `&str`s. The trait is intentionally close to the syscalls installd makes
//! (`lstat`, `mkdir`, `chown`, `getxattr`, `statvfs`, ...); the algorithms built on top of it
//! (`fts` walks, recursive delete, `cp -R`) live in [`crate::fsutil`].
//!
//! Not covered by the trait (they need real file descriptors): the dex2oat/profman output files
//! (see [`crate::dexopt`]), which always use the real filesystem.

use std::collections::BTreeMap;
use std::ffi::CString;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::DirEntryExt;
use std::sync::Mutex;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileType {
    File,
    Dir,
    Symlink,
    Other,
}

/// The fields of `struct stat` installd looks at. `mode` is the permission bits including
/// setuid/setgid/sticky (`0o7777`), not the file type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stat {
    pub ftype: FileType,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub ino: u64,
    pub dev: u64,
    pub size: u64,
    /// `st_blocks` (512-byte units).
    pub blocks: u64,
    pub mtime: i64,
}

impl Stat {
    pub fn is_dir(&self) -> bool {
        self.ftype == FileType::Dir
    }
    pub fn is_file(&self) -> bool {
        self.ftype == FileType::File
    }
    pub fn is_symlink(&self) -> bool {
        self.ftype == FileType::Symlink
    }
    /// `st_blocks * 512`, what installd's size accounting uses.
    pub fn disk_bytes(&self) -> i64 {
        (self.blocks * 512) as i64
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    pub ino: u64,
    pub ftype: FileType,
}

pub trait Fs: Send + Sync {
    /// `lstat`.
    fn lstat(&self, path: &str) -> io::Result<Stat>;
    /// `stat` (follows a final symlink).
    fn stat(&self, path: &str) -> io::Result<Stat>;
    /// `mkdir(path, mode)` (subject to the umask of the implementation: callers `chmod` after).
    fn mkdir(&self, path: &str, mode: u32) -> io::Result<()>;
    fn chmod(&self, path: &str, mode: u32) -> io::Result<()>;
    /// `chown(path, uid, gid)`; `None` leaves that id alone (`-1`). Follows symlinks.
    fn chown(&self, path: &str, uid: Option<u32>, gid: Option<u32>) -> io::Result<()>;
    /// `lchown`: does not follow a final symlink.
    fn lchown(&self, path: &str, uid: Option<u32>, gid: Option<u32>) -> io::Result<()>;
    fn rename(&self, from: &str, to: &str) -> io::Result<()>;
    fn unlink(&self, path: &str) -> io::Result<()>;
    fn rmdir(&self, path: &str) -> io::Result<()>;
    fn symlink(&self, target: &str, link: &str) -> io::Result<()>;
    fn hard_link(&self, from: &str, to: &str) -> io::Result<()>;
    fn readlink(&self, path: &str) -> io::Result<String>;
    /// Entries of a directory without `.` and `..`, in no particular order.
    fn read_dir(&self, path: &str) -> io::Result<Vec<DirEntry>>;
    fn read_file(&self, path: &str) -> io::Result<Vec<u8>>;
    /// Creates (or truncates) a regular file (`O_NOFOLLOW`), then sets exactly `mode`.
    fn write_file(&self, path: &str, data: &[u8], mode: u32) -> io::Result<()>;
    fn truncate(&self, path: &str, len: u64) -> io::Result<()>;
    /// `None` when the attribute does not exist (`ENODATA`).
    fn getxattr(&self, path: &str, name: &str) -> io::Result<Option<Vec<u8>>>;
    fn setxattr(&self, path: &str, name: &str, value: &[u8]) -> io::Result<()>;
    /// Removes an attribute; a missing one is an `ENODATA` error.
    fn removexattr(&self, path: &str, name: &str) -> io::Result<()>;
    /// Sets the modification time (seconds).
    fn set_mtime(&self, path: &str, mtime: i64) -> io::Result<()>;
    /// `statvfs`: `f_bavail * f_frsize` of the filesystem holding `path`.
    fn free_bytes(&self, path: &str) -> io::Result<u64>;
    /// A fresh random uuid string (`uuid_generate` + `uuid_unparse`), for `==deleted==` names.
    fn new_uuid(&self) -> String;

    /// `access(path, R_OK)` with the identity of the calling process (`ENOENT` if missing,
    /// `EACCES` if unreadable). The default only checks existence (the in-memory fs has no
    /// process identity).
    fn access_read(&self, path: &str) -> io::Result<()> {
        self.stat(path).map(|_| ())
    }

    // -- conveniences

    /// `access(path, F_OK)`.
    fn exists(&self, path: &str) -> bool {
        self.stat(path).is_ok()
    }
}

fn err(e: i32) -> io::Error {
    io::Error::from_raw_os_error(e)
}

// ---------------------------------------------------------------------------------------------
// RealFs
// ---------------------------------------------------------------------------------------------

/// The real filesystem, through libc.
#[derive(Clone, Copy, Debug, Default)]
pub struct RealFs;

fn cstr(p: &str) -> io::Result<CString> {
    CString::new(p).map_err(|_| err(libc::EINVAL))
}

fn cvt(r: libc::c_int) -> io::Result<()> {
    if r < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

fn conv_stat(st: &libc::stat) -> Stat {
    let ftype = match st.st_mode & libc::S_IFMT {
        libc::S_IFREG => FileType::File,
        libc::S_IFDIR => FileType::Dir,
        libc::S_IFLNK => FileType::Symlink,
        _ => FileType::Other,
    };
    Stat {
        ftype,
        mode: st.st_mode & 0o7777,
        uid: st.st_uid,
        gid: st.st_gid,
        ino: st.st_ino as u64,
        dev: st.st_dev as u64,
        size: st.st_size as u64,
        blocks: st.st_blocks as u64,
        mtime: st.st_mtime,
    }
}

fn opt_id(v: Option<u32>) -> u32 {
    v.unwrap_or(u32::MAX) // (uid_t)-1
}

impl Fs for RealFs {
    fn lstat(&self, path: &str) -> io::Result<Stat> {
        let c = cstr(path)?;
        // SAFETY: `c` is a valid C string and `st` a valid out pointer.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        cvt(unsafe { libc::lstat(c.as_ptr(), &mut st) })?;
        Ok(conv_stat(&st))
    }
    fn stat(&self, path: &str) -> io::Result<Stat> {
        let c = cstr(path)?;
        // SAFETY: as above.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        cvt(unsafe { libc::stat(c.as_ptr(), &mut st) })?;
        Ok(conv_stat(&st))
    }
    fn mkdir(&self, path: &str, mode: u32) -> io::Result<()> {
        let c = cstr(path)?;
        // SAFETY: valid C string.
        cvt(unsafe { libc::mkdir(c.as_ptr(), mode as libc::mode_t) })
    }
    fn chmod(&self, path: &str, mode: u32) -> io::Result<()> {
        let c = cstr(path)?;
        // SAFETY: valid C string.
        cvt(unsafe { libc::chmod(c.as_ptr(), mode as libc::mode_t) })
    }
    fn chown(&self, path: &str, uid: Option<u32>, gid: Option<u32>) -> io::Result<()> {
        let c = cstr(path)?;
        // SAFETY: valid C string.
        cvt(unsafe { libc::chown(c.as_ptr(), opt_id(uid), opt_id(gid)) })
    }
    fn lchown(&self, path: &str, uid: Option<u32>, gid: Option<u32>) -> io::Result<()> {
        let c = cstr(path)?;
        // SAFETY: valid C string.
        cvt(unsafe { libc::lchown(c.as_ptr(), opt_id(uid), opt_id(gid)) })
    }
    fn rename(&self, from: &str, to: &str) -> io::Result<()> {
        let (a, b) = (cstr(from)?, cstr(to)?);
        // SAFETY: valid C strings.
        cvt(unsafe { libc::rename(a.as_ptr(), b.as_ptr()) })
    }
    fn unlink(&self, path: &str) -> io::Result<()> {
        let c = cstr(path)?;
        // SAFETY: valid C string.
        cvt(unsafe { libc::unlink(c.as_ptr()) })
    }
    fn rmdir(&self, path: &str) -> io::Result<()> {
        let c = cstr(path)?;
        // SAFETY: valid C string.
        cvt(unsafe { libc::rmdir(c.as_ptr()) })
    }
    fn symlink(&self, target: &str, link: &str) -> io::Result<()> {
        let (a, b) = (cstr(target)?, cstr(link)?);
        // SAFETY: valid C strings.
        cvt(unsafe { libc::symlink(a.as_ptr(), b.as_ptr()) })
    }
    fn hard_link(&self, from: &str, to: &str) -> io::Result<()> {
        let (a, b) = (cstr(from)?, cstr(to)?);
        // SAFETY: valid C strings.
        cvt(unsafe { libc::link(a.as_ptr(), b.as_ptr()) })
    }
    fn readlink(&self, path: &str) -> io::Result<String> {
        let t = std::fs::read_link(path)?;
        Ok(String::from_utf8_lossy(t.as_os_str().as_bytes()).into_owned())
    }
    fn read_dir(&self, path: &str) -> io::Result<Vec<DirEntry>> {
        let mut v = Vec::new();
        for e in std::fs::read_dir(path)? {
            let e = e?;
            let ft = e.file_type()?;
            let ftype = if ft.is_dir() {
                FileType::Dir
            } else if ft.is_file() {
                FileType::File
            } else if ft.is_symlink() {
                FileType::Symlink
            } else {
                FileType::Other
            };
            v.push(DirEntry { name: e.file_name().to_string_lossy().into_owned(), ino: e.ino(), ftype });
        }
        Ok(v)
    }
    fn read_file(&self, path: &str) -> io::Result<Vec<u8>> {
        std::fs::read(path)
    }
    fn write_file(&self, path: &str, data: &[u8], mode: u32) -> io::Result<()> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .custom_flags(libc::O_NOFOLLOW)
            .mode(mode)
            .open(path)?;
        f.write_all(data)?;
        // SAFETY: fchmod on a descriptor we own.
        use std::os::fd::AsRawFd;
        cvt(unsafe { libc::fchmod(f.as_raw_fd(), mode as libc::mode_t) })
    }
    fn truncate(&self, path: &str, len: u64) -> io::Result<()> {
        let c = cstr(path)?;
        // SAFETY: valid C string.
        cvt(unsafe { libc::truncate(c.as_ptr(), len as libc::off_t) })
    }
    fn getxattr(&self, path: &str, name: &str) -> io::Result<Option<Vec<u8>>> {
        let (p, n) = (cstr(path)?, cstr(name)?);
        let mut buf = vec![0u8; 256];
        loop {
            // SAFETY: buffer of `buf.len()` bytes.
            let r = unsafe { libc::getxattr(p.as_ptr(), n.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) };
            if r >= 0 {
                buf.truncate(r as usize);
                return Ok(Some(buf));
            }
            let e = io::Error::last_os_error();
            match e.raw_os_error() {
                Some(libc::ENODATA) => return Ok(None),
                Some(libc::ERANGE) => {
                    let l = buf.len() * 4;
                    buf.resize(l, 0);
                }
                _ => return Err(e),
            }
        }
    }
    fn setxattr(&self, path: &str, name: &str, value: &[u8]) -> io::Result<()> {
        let (p, n) = (cstr(path)?, cstr(name)?);
        // SAFETY: value is a valid buffer.
        cvt(unsafe { libc::setxattr(p.as_ptr(), n.as_ptr(), value.as_ptr().cast(), value.len(), 0) })
    }
    fn removexattr(&self, path: &str, name: &str) -> io::Result<()> {
        let (p, n) = (cstr(path)?, cstr(name)?);
        // SAFETY: valid C strings.
        cvt(unsafe { libc::removexattr(p.as_ptr(), n.as_ptr()) })
    }
    fn set_mtime(&self, path: &str, mtime: i64) -> io::Result<()> {
        let c = cstr(path)?;
        let t = libc::timespec { tv_sec: mtime as libc::time_t, tv_nsec: 0 };
        let omit = libc::timespec { tv_sec: 0, tv_nsec: libc::UTIME_OMIT };
        let times = [omit, t];
        // SAFETY: two timespecs.
        cvt(unsafe { libc::utimensat(libc::AT_FDCWD, c.as_ptr(), times.as_ptr(), libc::AT_SYMLINK_NOFOLLOW) })
    }
    fn free_bytes(&self, path: &str) -> io::Result<u64> {
        let c = cstr(path)?;
        // SAFETY: valid C string and out pointer.
        let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
        cvt(unsafe { libc::statvfs(c.as_ptr(), &mut s) })?;
        Ok(s.f_bavail as u64 * s.f_frsize as u64)
    }
    fn access_read(&self, path: &str) -> io::Result<()> {
        let c = cstr(path)?;
        // SAFETY: valid C string.
        cvt(unsafe { libc::access(c.as_ptr(), libc::R_OK) })
    }
    fn new_uuid(&self) -> String {
        use std::io::Read;
        let mut b = [0u8; 16];
        let ok = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).is_ok();
        if !ok {
            static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
            let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            b[..8].copy_from_slice(&n.to_le_bytes());
            b[8..12].copy_from_slice(&std::process::id().to_le_bytes());
        }
        format_uuid(&b)
    }
}

/// `uuid_unparse`: 8-4-4-4-12 lowercase hex.
pub fn format_uuid(b: &[u8; 16]) -> String {
    let h: Vec<String> = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", h[0..4].concat(), h[4..6].concat(), h[6..8].concat(), h[8..10].concat(), h[10..16].concat())
}

// ---------------------------------------------------------------------------------------------
// MemFs
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct Node {
    ftype: FileType,
    mode: u32,
    uid: u32,
    gid: u32,
    ino: u64,
    mtime: i64,
    data: Vec<u8>,
    target: String,
    xattrs: BTreeMap<String, Vec<u8>>,
}

impl Node {
    fn size(&self) -> u64 {
        match self.ftype {
            FileType::File => self.data.len() as u64,
            FileType::Symlink => self.target.len() as u64,
            _ => 4096,
        }
    }
    fn blocks(&self) -> u64 {
        match self.ftype {
            FileType::File => (self.data.len() as u64).div_ceil(4096) * 8,
            FileType::Dir => 8,
            _ => 0,
        }
    }
}

struct MemInner {
    nodes: BTreeMap<String, Node>,
    next_ino: u64,
    clock: i64,
    uuid_n: u64,
    umask: u32,
    creator: (u32, u32),
    capacity: u64,
    ops: Vec<String>,
}

/// An in-memory filesystem. Directory entries are keyed by normalised absolute path; symlinks in
/// intermediate components are followed. New nodes get the creator's ids (root by default) and
/// `mode & !umask` (umask `022`, like a real process, so that code that forgets to `chmod` after
/// `mkdir` shows up). Every mutation is appended to [`MemFs::ops`] as a readable line.
pub struct MemFs {
    inner: Mutex<MemInner>,
}

impl Default for MemFs {
    fn default() -> Self {
        Self::new()
    }
}

fn split_abs(path: &str) -> io::Result<Vec<&str>> {
    if !path.starts_with('/') {
        return Err(err(libc::EINVAL));
    }
    Ok(path.split('/').filter(|c| !c.is_empty() && *c != ".").collect())
}

fn join(comps: &[String]) -> String {
    if comps.is_empty() { "/".into() } else { format!("/{}", comps.join("/")) }
}

impl MemInner {
    /// Resolves symlinks in all components but (unless `follow_last`) the last. Returns the
    /// normalised path of the object (which may not exist) after resolution.
    fn resolve(&self, path: &str, follow_last: bool) -> io::Result<String> {
        let mut pending: Vec<String> = split_abs(path)?.into_iter().map(String::from).collect();
        pending.reverse();
        let mut cur: Vec<String> = Vec::new();
        let mut hops = 0;
        while let Some(c) = pending.pop() {
            if c == ".." {
                cur.pop();
                continue;
            }
            cur.push(c);
            let here = join(&cur);
            let is_last = pending.is_empty();
            if let Some(n) = self.nodes.get(&here)
                && n.ftype == FileType::Symlink
                && (!is_last || follow_last)
            {
                hops += 1;
                if hops > 40 {
                    return Err(err(libc::ELOOP));
                }
                cur.pop();
                let t = n.target.clone();
                if t.starts_with('/') {
                    cur.clear();
                }
                for p in t.split('/').filter(|p| !p.is_empty()).rev() {
                    pending.push(p.to_string());
                }
            }
        }
        Ok(join(&cur))
    }

    fn parent_checked(&self, resolved: &str) -> io::Result<()> {
        if resolved == "/" {
            return Err(err(libc::EEXIST));
        }
        let parent = parent_of(resolved);
        match self.nodes.get(parent) {
            None => Err(err(libc::ENOENT)),
            Some(n) if n.ftype != FileType::Dir => Err(err(libc::ENOTDIR)),
            Some(_) => Ok(()),
        }
    }

    fn new_node(&mut self, ftype: FileType, mode: u32) -> Node {
        self.next_ino += 1;
        self.clock += 1;
        Node {
            ftype,
            mode: mode & !self.umask & 0o7777,
            uid: self.creator.0,
            gid: self.creator.1,
            ino: self.next_ino,
            mtime: self.clock,
            data: Vec::new(),
            target: String::new(),
            xattrs: BTreeMap::new(),
        }
    }

    fn stat_of(&self, resolved: &str) -> io::Result<Stat> {
        let n = self.nodes.get(resolved).ok_or_else(|| err(libc::ENOENT))?;
        Ok(Stat {
            ftype: n.ftype,
            mode: n.mode,
            uid: n.uid,
            gid: n.gid,
            ino: n.ino,
            dev: 1,
            size: n.size(),
            blocks: n.blocks(),
            mtime: n.mtime,
        })
    }

    fn used(&self) -> u64 {
        self.nodes.values().map(|n| n.blocks() * 512).sum()
    }
}

fn parent_of(p: &str) -> &str {
    match p.rfind('/') {
        Some(0) | None => "/",
        Some(i) => &p[..i],
    }
}

fn name_of(p: &str) -> &str {
    &p[p.rfind('/').map_or(0, |i| i + 1)..]
}

impl MemFs {
    /// An empty filesystem with only `/` (mode 0755, root).
    pub fn new() -> MemFs {
        let mut inner = MemInner {
            nodes: BTreeMap::new(),
            next_ino: 1,
            clock: 1_000,
            uuid_n: 0,
            umask: 0o022,
            creator: (0, 0),
            capacity: 1 << 40,
            ops: Vec::new(),
        };
        let mut root = inner.new_node(FileType::Dir, 0o755);
        root.mode = 0o755;
        inner.nodes.insert("/".into(), root);
        MemFs { inner: Mutex::new(inner) }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, MemInner> {
        self.inner.lock().unwrap()
    }

    /// Total size of the filesystem for `free_bytes` (free = capacity - blocks in use).
    pub fn set_capacity(&self, bytes: u64) {
        self.lock().capacity = bytes;
    }

    /// The ids new nodes are created with (installd runs as root: 0/0, the default).
    pub fn set_creator(&self, uid: u32, gid: u32) {
        self.lock().creator = (uid, gid);
    }

    /// Every mutating call as a line, e.g. `chown /data/user/0/a.b 10123:10123`.
    pub fn ops(&self) -> Vec<String> {
        self.lock().ops.clone()
    }

    pub fn clear_ops(&self) {
        self.lock().ops.clear();
    }

    /// Test setup: `mkdir -p` with the given owner and exact mode (no umask, no log).
    pub fn mkdir_p(&self, path: &str, mode: u32, uid: u32, gid: u32) {
        let mut g = self.lock();
        let comps = split_abs(path).unwrap();
        let mut cur = String::new();
        for (i, c) in comps.iter().enumerate() {
            cur = format!("{cur}/{c}");
            if !g.nodes.contains_key(&cur) {
                let mut n = g.new_node(FileType::Dir, 0o755);
                if i == comps.len() - 1 {
                    n.mode = mode;
                    n.uid = uid;
                    n.gid = gid;
                }
                g.nodes.insert(cur.clone(), n);
            } else if i == comps.len() - 1 {
                let n = g.nodes.get_mut(&cur).unwrap();
                n.mode = mode;
                n.uid = uid;
                n.gid = gid;
            }
        }
    }

    /// Test setup: a regular file with exact mode/owner/mtime (parents created 0755 root).
    pub fn put_file(&self, path: &str, data: &[u8], mode: u32, uid: u32, gid: u32, mtime: i64) {
        let parent = parent_of(path).to_string();
        if parent != "/" && !self.exists(&parent) {
            self.mkdir_p(&parent, 0o755, 0, 0);
        }
        let mut g = self.lock();
        let r = g.resolve(path, false).unwrap();
        let mut n = g.new_node(FileType::File, 0);
        n.mode = mode;
        n.uid = uid;
        n.gid = gid;
        n.mtime = mtime;
        n.data = data.to_vec();
        g.nodes.insert(r, n);
    }

    /// Test setup: a file of `len` zero bytes.
    pub fn put_sized(&self, path: &str, len: usize, mode: u32, uid: u32, gid: u32, mtime: i64) {
        self.put_file(path, &vec![0u8; len], mode, uid, gid, mtime);
    }

    /// Test setup: a symlink (parents created).
    pub fn put_symlink(&self, link: &str, target: &str) {
        let parent = parent_of(link).to_string();
        if parent != "/" && !self.exists(&parent) {
            self.mkdir_p(&parent, 0o755, 0, 0);
        }
        let mut g = self.lock();
        let r = g.resolve(link, false).unwrap();
        let mut n = g.new_node(FileType::Symlink, 0o777);
        n.mode = 0o777;
        n.target = target.to_string();
        g.nodes.insert(r, n);
    }

    /// `lstat` as an `Option` for assertions.
    pub fn get(&self, path: &str) -> Option<Stat> {
        self.lstat(path).ok()
    }

    /// (mode, uid, gid) of a path, for compact assertions.
    pub fn mog(&self, path: &str) -> Option<(u32, u32, u32)> {
        self.get(path).map(|s| (s.mode, s.uid, s.gid))
    }

    /// Sorted names of the entries of a directory.
    pub fn list(&self, path: &str) -> Vec<String> {
        let mut v: Vec<String> = self.read_dir(path).unwrap_or_default().into_iter().map(|e| e.name).collect();
        v.sort();
        v
    }

    /// All paths in the tree, sorted.
    pub fn all_paths(&self) -> Vec<String> {
        self.lock().nodes.keys().cloned().collect()
    }

    /// Contents of a file (for assertions).
    pub fn contents(&self, path: &str) -> Option<Vec<u8>> {
        self.read_file(path).ok()
    }
}

fn log(g: &mut MemInner, s: String) {
    g.ops.push(s);
}

impl Fs for MemFs {
    fn lstat(&self, path: &str) -> io::Result<Stat> {
        let g = self.lock();
        let r = g.resolve(path, false)?;
        g.stat_of(&r)
    }
    fn stat(&self, path: &str) -> io::Result<Stat> {
        let g = self.lock();
        let r = g.resolve(path, true)?;
        g.stat_of(&r)
    }
    fn mkdir(&self, path: &str, mode: u32) -> io::Result<()> {
        let mut g = self.lock();
        let r = g.resolve(path, false)?;
        if g.nodes.contains_key(&r) {
            return Err(err(libc::EEXIST));
        }
        g.parent_checked(&r)?;
        let n = g.new_node(FileType::Dir, mode);
        g.nodes.insert(r.clone(), n);
        log(&mut g, format!("mkdir {r} {mode:o}"));
        Ok(())
    }
    fn chmod(&self, path: &str, mode: u32) -> io::Result<()> {
        let mut g = self.lock();
        let r = g.resolve(path, true)?;
        g.nodes.get_mut(&r).ok_or_else(|| err(libc::ENOENT))?.mode = mode & 0o7777;
        log(&mut g, format!("chmod {r} {mode:o}"));
        Ok(())
    }
    fn chown(&self, path: &str, uid: Option<u32>, gid: Option<u32>) -> io::Result<()> {
        let mut g = self.lock();
        let r = g.resolve(path, true)?;
        let n = g.nodes.get_mut(&r).ok_or_else(|| err(libc::ENOENT))?;
        if let Some(u) = uid {
            n.uid = u;
        }
        if let Some(x) = gid {
            n.gid = x;
        }
        log(&mut g, format!("chown {r} {}:{}", fmt_id(uid), fmt_id(gid)));
        Ok(())
    }
    fn lchown(&self, path: &str, uid: Option<u32>, gid: Option<u32>) -> io::Result<()> {
        let mut g = self.lock();
        let r = g.resolve(path, false)?;
        let n = g.nodes.get_mut(&r).ok_or_else(|| err(libc::ENOENT))?;
        if let Some(u) = uid {
            n.uid = u;
        }
        if let Some(x) = gid {
            n.gid = x;
        }
        log(&mut g, format!("lchown {r} {}:{}", fmt_id(uid), fmt_id(gid)));
        Ok(())
    }
    fn rename(&self, from: &str, to: &str) -> io::Result<()> {
        let mut g = self.lock();
        let f = g.resolve(from, false)?;
        let t = g.resolve(to, false)?;
        if !g.nodes.contains_key(&f) {
            return Err(err(libc::ENOENT));
        }
        if f == t {
            return Ok(());
        }
        if t.starts_with(&format!("{f}/")) {
            return Err(err(libc::EINVAL));
        }
        g.parent_checked(&t)?;
        let from_dir = g.nodes[&f].ftype == FileType::Dir;
        if let Some(dst) = g.nodes.get(&t) {
            match (from_dir, dst.ftype == FileType::Dir) {
                (true, false) => return Err(err(libc::ENOTDIR)),
                (false, true) => return Err(err(libc::EISDIR)),
                (true, true) => {
                    let prefix = format!("{t}/");
                    if g.nodes.keys().any(|k| k.starts_with(&prefix)) {
                        return Err(err(libc::ENOTEMPTY));
                    }
                }
                _ => {}
            }
            g.nodes.remove(&t);
        }
        let prefix = format!("{f}/");
        let moved: Vec<String> = g.nodes.keys().filter(|k| **k == f || k.starts_with(&prefix)).cloned().collect();
        for k in moved {
            let n = g.nodes.remove(&k).unwrap();
            let nk = format!("{t}{}", &k[f.len()..]);
            g.nodes.insert(nk, n);
        }
        log(&mut g, format!("rename {f} {t}"));
        Ok(())
    }
    fn unlink(&self, path: &str) -> io::Result<()> {
        let mut g = self.lock();
        let r = g.resolve(path, false)?;
        match g.nodes.get(&r) {
            None => return Err(err(libc::ENOENT)),
            Some(n) if n.ftype == FileType::Dir => return Err(err(libc::EISDIR)),
            _ => {}
        }
        g.nodes.remove(&r);
        log(&mut g, format!("unlink {r}"));
        Ok(())
    }
    fn rmdir(&self, path: &str) -> io::Result<()> {
        let mut g = self.lock();
        let r = g.resolve(path, false)?;
        match g.nodes.get(&r) {
            None => return Err(err(libc::ENOENT)),
            Some(n) if n.ftype != FileType::Dir => return Err(err(libc::ENOTDIR)),
            _ => {}
        }
        let prefix = format!("{r}/");
        if r == "/" || g.nodes.keys().any(|k| k.starts_with(&prefix)) {
            return Err(err(libc::ENOTEMPTY));
        }
        g.nodes.remove(&r);
        log(&mut g, format!("rmdir {r}"));
        Ok(())
    }
    fn symlink(&self, target: &str, link: &str) -> io::Result<()> {
        let mut g = self.lock();
        let r = g.resolve(link, false)?;
        if g.nodes.contains_key(&r) {
            return Err(err(libc::EEXIST));
        }
        g.parent_checked(&r)?;
        let mut n = g.new_node(FileType::Symlink, 0o777);
        n.mode = 0o777;
        n.target = target.to_string();
        g.nodes.insert(r.clone(), n);
        log(&mut g, format!("symlink {r} -> {target}"));
        Ok(())
    }
    fn hard_link(&self, from: &str, to: &str) -> io::Result<()> {
        let mut g = self.lock();
        let f = g.resolve(from, false)?;
        let t = g.resolve(to, false)?;
        let n = g.nodes.get(&f).cloned().ok_or_else(|| err(libc::ENOENT))?;
        if n.ftype == FileType::Dir {
            return Err(err(libc::EPERM));
        }
        if g.nodes.contains_key(&t) {
            return Err(err(libc::EEXIST));
        }
        g.parent_checked(&t)?;
        g.nodes.insert(t.clone(), n);
        log(&mut g, format!("link {f} {t}"));
        Ok(())
    }
    fn readlink(&self, path: &str) -> io::Result<String> {
        let g = self.lock();
        let r = g.resolve(path, false)?;
        match g.nodes.get(&r) {
            Some(n) if n.ftype == FileType::Symlink => Ok(n.target.clone()),
            Some(_) => Err(err(libc::EINVAL)),
            None => Err(err(libc::ENOENT)),
        }
    }
    fn read_dir(&self, path: &str) -> io::Result<Vec<DirEntry>> {
        let g = self.lock();
        let r = g.resolve(path, true)?;
        match g.nodes.get(&r) {
            None => return Err(err(libc::ENOENT)),
            Some(n) if n.ftype != FileType::Dir => return Err(err(libc::ENOTDIR)),
            _ => {}
        }
        let prefix = if r == "/" { "/".to_string() } else { format!("{r}/") };
        let mut v = Vec::new();
        for (k, n) in g.nodes.range(prefix.clone()..) {
            if !k.starts_with(&prefix) {
                break;
            }
            let rest = &k[prefix.len()..];
            if rest.is_empty() || rest.contains('/') {
                continue;
            }
            v.push(DirEntry { name: rest.to_string(), ino: n.ino, ftype: n.ftype });
        }
        Ok(v)
    }
    fn read_file(&self, path: &str) -> io::Result<Vec<u8>> {
        let g = self.lock();
        let r = g.resolve(path, true)?;
        match g.nodes.get(&r) {
            None => Err(err(libc::ENOENT)),
            Some(n) if n.ftype == FileType::Dir => Err(err(libc::EISDIR)),
            Some(n) => Ok(n.data.clone()),
        }
    }
    fn write_file(&self, path: &str, data: &[u8], mode: u32) -> io::Result<()> {
        let mut g = self.lock();
        let r = g.resolve(path, false)?;
        match g.nodes.get(&r) {
            Some(n) if n.ftype == FileType::Symlink => return Err(err(libc::ELOOP)),
            Some(n) if n.ftype == FileType::Dir => return Err(err(libc::EISDIR)),
            Some(_) => {}
            None => {
                g.parent_checked(&r)?;
                let n = g.new_node(FileType::File, mode);
                g.nodes.insert(r.clone(), n);
            }
        }
        g.clock += 1;
        let clock = g.clock;
        let n = g.nodes.get_mut(&r).unwrap();
        n.data = data.to_vec();
        n.mode = mode & 0o7777;
        n.mtime = clock;
        log(&mut g, format!("write {r} {} bytes", data.len()));
        Ok(())
    }
    fn truncate(&self, path: &str, len: u64) -> io::Result<()> {
        let mut g = self.lock();
        let r = g.resolve(path, true)?;
        let n = g.nodes.get_mut(&r).ok_or_else(|| err(libc::ENOENT))?;
        if n.ftype != FileType::File {
            return Err(err(libc::EINVAL));
        }
        n.data.resize(len as usize, 0);
        log(&mut g, format!("truncate {r} {len}"));
        Ok(())
    }
    fn getxattr(&self, path: &str, name: &str) -> io::Result<Option<Vec<u8>>> {
        let g = self.lock();
        let r = g.resolve(path, true)?;
        let n = g.nodes.get(&r).ok_or_else(|| err(libc::ENOENT))?;
        Ok(n.xattrs.get(name).cloned())
    }
    fn setxattr(&self, path: &str, name: &str, value: &[u8]) -> io::Result<()> {
        let mut g = self.lock();
        let r = g.resolve(path, true)?;
        let n = g.nodes.get_mut(&r).ok_or_else(|| err(libc::ENOENT))?;
        n.xattrs.insert(name.to_string(), value.to_vec());
        log(&mut g, format!("setxattr {r} {name}"));
        Ok(())
    }
    fn removexattr(&self, path: &str, name: &str) -> io::Result<()> {
        let mut g = self.lock();
        let r = g.resolve(path, true)?;
        let n = g.nodes.get_mut(&r).ok_or_else(|| err(libc::ENOENT))?;
        if n.xattrs.remove(name).is_none() {
            return Err(err(libc::ENODATA));
        }
        log(&mut g, format!("removexattr {r} {name}"));
        Ok(())
    }
    fn set_mtime(&self, path: &str, mtime: i64) -> io::Result<()> {
        let mut g = self.lock();
        let r = g.resolve(path, false)?;
        g.nodes.get_mut(&r).ok_or_else(|| err(libc::ENOENT))?.mtime = mtime;
        Ok(())
    }
    fn free_bytes(&self, _path: &str) -> io::Result<u64> {
        let g = self.lock();
        Ok(g.capacity.saturating_sub(g.used()))
    }
    fn new_uuid(&self) -> String {
        let mut g = self.lock();
        g.uuid_n += 1;
        let mut b = [0u8; 16];
        b[8..].copy_from_slice(&g.uuid_n.to_be_bytes());
        format_uuid(&b)
    }
}

fn fmt_id(v: Option<u32>) -> String {
    v.map_or("-1".into(), |x| x.to_string())
}

/// Base name and parent of a path (re-exported helpers for the algorithms in `fsutil`).
pub fn path_parent(p: &str) -> &str {
    parent_of(p)
}
pub fn path_name(p: &str) -> &str {
    name_of(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memfs_basic_tree_ops() {
        let fs = MemFs::new();
        assert!(fs.mkdir("/a/b", 0o755).is_err()); // no parent
        fs.mkdir("/a", 0o777).unwrap();
        assert_eq!(fs.lstat("/a").unwrap().mode, 0o755, "umask applied to mkdir");
        fs.chmod("/a", 0o2771).unwrap();
        assert_eq!(fs.lstat("/a").unwrap().mode, 0o2771);
        assert_eq!(fs.mkdir("/a", 0o755).unwrap_err().raw_os_error(), Some(libc::EEXIST));
        fs.write_file("/a/f", b"hello", 0o600).unwrap();
        assert_eq!(fs.read_file("/a/f").unwrap(), b"hello");
        assert_eq!(fs.lstat("/a/f").unwrap().mode, 0o600);
        assert_eq!(fs.lstat("/a/f").unwrap().blocks, 8);
        fs.chown("/a/f", Some(10), None).unwrap();
        fs.chown("/a/f", None, Some(20)).unwrap();
        let s = fs.lstat("/a/f").unwrap();
        assert_eq!((s.uid, s.gid), (10, 20));
        assert_eq!(fs.rmdir("/a").unwrap_err().raw_os_error(), Some(libc::ENOTEMPTY));
        assert_eq!(fs.unlink("/a").unwrap_err().raw_os_error(), Some(libc::EISDIR));
        fs.unlink("/a/f").unwrap();
        fs.rmdir("/a").unwrap();
        assert!(!fs.exists("/a"));
        assert_eq!(fs.lstat("/a").unwrap_err().raw_os_error(), Some(libc::ENOENT));
    }

    #[test]
    fn memfs_records_mutations() {
        let fs = MemFs::new();
        fs.mkdir("/d", 0o700).unwrap();
        fs.chmod("/d", 0o751).unwrap();
        fs.chown("/d", Some(1), Some(2)).unwrap();
        assert_eq!(fs.ops(), vec!["mkdir /d 700", "chmod /d 751", "chown /d 1:2"]);
        fs.clear_ops();
        assert!(fs.ops().is_empty());
    }

    #[test]
    fn memfs_symlinks_resolve_in_the_middle_and_at_the_end() {
        let fs = MemFs::new();
        fs.mkdir_p("/data/data", 0o771, 1000, 1000);
        fs.put_symlink("/data/user_0", "/data/data");
        fs.mkdir("/data/data/p", 0o700).unwrap();
        assert!(fs.lstat("/data/user_0").unwrap().is_symlink());
        assert!(fs.stat("/data/user_0").unwrap().is_dir());
        assert!(fs.exists("/data/user_0/p"));
        assert_eq!(fs.readlink("/data/user_0").unwrap(), "/data/data");
        fs.symlink("data", "/data/rel").unwrap();
        assert!(fs.stat("/data/rel/p").is_ok());
        fs.put_symlink("/loop", "/loop");
        assert_eq!(fs.stat("/loop").unwrap_err().raw_os_error(), Some(libc::ELOOP));
        // chown follows, lchown does not
        fs.lchown("/data/user_0", Some(5), Some(5)).unwrap();
        assert_eq!(fs.lstat("/data/user_0").unwrap().uid, 5);
        assert_eq!(fs.lstat("/data/data").unwrap().uid, 1000);
        fs.chown("/data/user_0", Some(6), None).unwrap();
        assert_eq!(fs.lstat("/data/data").unwrap().uid, 6);
    }

    #[test]
    fn memfs_rename_moves_subtrees() {
        let fs = MemFs::new();
        fs.mkdir_p("/a/b/c", 0o755, 0, 0);
        fs.put_file("/a/b/c/f", b"x", 0o644, 0, 0, 5);
        fs.rename("/a/b", "/a/z").unwrap();
        assert!(fs.exists("/a/z/c/f"));
        assert!(!fs.exists("/a/b"));
        fs.mkdir("/d", 0o755).unwrap();
        fs.rename("/a/z", "/d").unwrap(); // onto an empty dir
        assert!(fs.exists("/d/c/f"));
        fs.mkdir("/e", 0o755).unwrap();
        fs.put_file("/e/x", b"", 0o644, 0, 0, 1);
        assert_eq!(fs.rename("/d", "/e").unwrap_err().raw_os_error(), Some(libc::ENOTEMPTY));
        assert_eq!(fs.rename("/nope", "/q").unwrap_err().raw_os_error(), Some(libc::ENOENT));
        assert_eq!(fs.rename("/d", "/d/c/inside").unwrap_err().raw_os_error(), Some(libc::EINVAL));
    }

    #[test]
    fn memfs_read_dir_lists_direct_children_only() {
        let fs = MemFs::new();
        fs.mkdir_p("/r/a/deep", 0o755, 0, 0);
        fs.put_file("/r/f", b"", 0o644, 0, 0, 1);
        fs.put_symlink("/r/l", "f");
        assert_eq!(fs.list("/r"), vec!["a", "f", "l"]);
        assert_eq!(fs.list("/"), vec!["r"]);
        let e = fs.read_dir("/r").unwrap();
        assert_eq!(e.iter().find(|e| e.name == "l").unwrap().ftype, FileType::Symlink);
        assert_eq!(fs.read_dir("/r/f").unwrap_err().raw_os_error(), Some(libc::ENOTDIR));
    }

    #[test]
    fn memfs_xattrs() {
        let fs = MemFs::new();
        fs.mkdir("/d", 0o755).unwrap();
        assert_eq!(fs.getxattr("/d", "user.x").unwrap(), None);
        fs.setxattr("/d", "user.x", &[1, 2, 3]).unwrap();
        assert_eq!(fs.getxattr("/d", "user.x").unwrap(), Some(vec![1, 2, 3]));
        fs.removexattr("/d", "user.x").unwrap();
        assert_eq!(fs.removexattr("/d", "user.x").unwrap_err().raw_os_error(), Some(libc::ENODATA));
    }

    #[test]
    fn memfs_free_space_follows_content() {
        let fs = MemFs::new();
        fs.set_capacity(1_000_000);
        let before = fs.free_bytes("/").unwrap();
        fs.put_sized("/big", 100_000, 0o644, 0, 0, 1);
        let after = fs.free_bytes("/").unwrap();
        assert_eq!(before - after, 102_400); // 25 blocks of 4096
        fs.unlink("/big").unwrap();
        assert_eq!(fs.free_bytes("/").unwrap(), before);
    }

    #[test]
    fn uuids_look_like_uuids() {
        let fs = MemFs::new();
        let a = fs.new_uuid();
        assert_eq!(a.len(), 36);
        assert_ne!(a, fs.new_uuid());
        let r = RealFs.new_uuid();
        assert_eq!(r.len(), 36);
        assert_eq!(r.matches('-').count(), 4);
    }

    #[test]
    fn realfs_roundtrip_in_a_tempdir() {
        let dir = std::env::temp_dir().join(format!("rbinstalld-fs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let d = dir.to_str().unwrap();
        let fs = RealFs;
        fs.mkdir(&format!("{d}/x"), 0o700).unwrap();
        fs.chmod(&format!("{d}/x"), 0o2771).unwrap();
        assert_eq!(fs.lstat(&format!("{d}/x")).unwrap().mode, 0o2771);
        fs.write_file(&format!("{d}/x/f"), b"abc", 0o640).unwrap();
        assert_eq!(fs.lstat(&format!("{d}/x/f")).unwrap().mode, 0o640);
        fs.symlink("f", &format!("{d}/x/l")).unwrap();
        assert!(fs.lstat(&format!("{d}/x/l")).unwrap().is_symlink());
        assert_eq!(fs.readlink(&format!("{d}/x/l")).unwrap(), "f");
        assert_eq!(fs.read_file(&format!("{d}/x/l")).unwrap(), b"abc");
        let names: Vec<_> = {
            let mut v: Vec<_> = fs.read_dir(&format!("{d}/x")).unwrap().into_iter().map(|e| e.name).collect();
            v.sort();
            v
        };
        assert_eq!(names, vec!["f", "l"]);
        fs.set_mtime(&format!("{d}/x/f"), 1234).unwrap();
        assert_eq!(fs.lstat(&format!("{d}/x/f")).unwrap().mtime, 1234);
        assert!(fs.free_bytes(d).unwrap() > 0);
        // xattrs may be unsupported on the test filesystem; both outcomes are valid
        match fs.setxattr(&format!("{d}/x"), "user.t", b"1") {
            Ok(()) => assert_eq!(fs.getxattr(&format!("{d}/x"), "user.t").unwrap(), Some(b"1".to_vec())),
            Err(e) => assert!(matches!(e.raw_os_error(), Some(libc::EOPNOTSUPP) | Some(libc::EPERM))),
        }
        assert_eq!(fs.getxattr(&format!("{d}/x"), "user.nope").unwrap_or(None), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

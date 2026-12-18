//! Every file operation, **beneath one root**.
//!
//! A document id is `<root id>:<relative path>` (`documents:notes/a.txt`; `documents:` is the root itself). Nothing here ever builds an
//! absolute path from client input: the relative path is validated (no empty, `.` or `..` components, no NUL, no component starting
//! with a dot: the home directory's secrets are not documents) and then resolved by the kernel relative to the root's directory
//! descriptor with `openat2(RESOLVE_BENEATH | RESOLVE_NO_MAGICLINKS)`: a symlink that points outside the root, a race that swaps a
//! directory for a link after the check, `/proc` magic links, none of it can leave the root. Symlinks are not listed at all.
//! A root that is not writable refuses every write, delete, rename and create, whatever the client says.

use std::collections::HashMap;
use std::ffi::{CStr, CString, OsStr};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::sync::Mutex;

use crate::config::{Config, Root};

pub const MIME_DIR: &str = "vnd.android.document/directory";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FsError {
    /// no such root / document
    NotFound,
    /// the root is read-only, or the name is not allowed
    Denied(String),
    /// a malformed id or name
    Invalid(String),
    Exists,
    /// `errno`
    Io(i32),
}

impl std::fmt::Display for FsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FsError::NotFound => write!(f, "not found"),
            FsError::Denied(s) => write!(f, "denied: {s}"),
            FsError::Invalid(s) => write!(f, "invalid: {s}"),
            FsError::Exists => write!(f, "exists"),
            FsError::Io(e) => write!(f, "{}", std::io::Error::from_raw_os_error(*e)),
        }
    }
}

type R<T> = Result<T, FsError>;

fn errno() -> FsError {
    let e = std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO);
    match e {
        libc::ENOENT | libc::ENOTDIR => FsError::NotFound,
        libc::EEXIST | libc::ENOTEMPTY => FsError::Exists,
        libc::EACCES | libc::EPERM | libc::EROFS => FsError::Denied(std::io::Error::from_raw_os_error(e).to_string()),
        libc::EXDEV | libc::ELOOP => FsError::Denied("path leaves the shared directory".into()),
        e => FsError::Io(e),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stat {
    pub name: String,
    pub kind: Kind,
    pub size: u64,
    pub mtime_ms: i64,
    pub mime: String,
}

/// How a document is opened (`ParcelFileDescriptor.parseMode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Read,
    /// write, truncate
    Write,
    /// write, append
    Append,
    ReadWrite,
    ReadWriteTruncate,
}

impl Mode {
    pub fn parse(s: &str) -> Option<Mode> {
        Some(match s {
            "r" => Mode::Read,
            "w" | "wt" => Mode::Write,
            "wa" => Mode::Append,
            "rw" => Mode::ReadWrite,
            "rwt" => Mode::ReadWriteTruncate,
            _ => return None,
        })
    }
    pub fn writes(self) -> bool {
        self != Mode::Read
    }
    fn flags(self) -> i32 {
        match self {
            Mode::Read => libc::O_RDONLY,
            Mode::Write => libc::O_WRONLY | libc::O_TRUNC,
            Mode::Append => libc::O_WRONLY | libc::O_APPEND,
            Mode::ReadWrite => libc::O_RDWR,
            Mode::ReadWriteTruncate => libc::O_RDWR | libc::O_TRUNC,
        }
    }
}

/// `root:rel` -> (root, rel). `rel` is normalised (`a//b/` -> `a/b`) and checked.
pub fn parse_doc(id: &str) -> R<(String, String)> {
    let (root, rel) = id.split_once(':').ok_or_else(|| FsError::Invalid("document id without a root".into()))?;
    if rel.len() > 4096 || rel.contains('\0') {
        return Err(FsError::Invalid("bad path".into()));
    }
    let mut parts = vec![];
    for c in rel.split('/') {
        if c.is_empty() {
            continue;
        }
        if c == "." || c == ".." {
            return Err(FsError::Invalid("`.` and `..` are not allowed".into()));
        }
        if c.starts_with('.') {
            return Err(FsError::Denied("hidden names are not shared".into()));
        }
        if c.len() > 255 {
            return Err(FsError::Invalid("name too long".into()));
        }
        parts.push(c);
    }
    Ok((root.to_string(), parts.join("/")))
}

pub fn doc_id(root: &str, rel: &str) -> String {
    format!("{root}:{rel}")
}

fn join(rel: &str, name: &str) -> String {
    if rel.is_empty() { name.to_string() } else { format!("{rel}/{name}") }
}

fn split_parent(rel: &str) -> (&str, &str) {
    match rel.rsplit_once('/') {
        Some((p, n)) => (p, n),
        None => ("", rel),
    }
}

/// A display name made safe: no slashes or NULs, no leading dot, not empty, at most 255 bytes.
pub fn sanitize_name(name: &str) -> String {
    let mut n: String = name.chars().map(|c| if c == '/' || c == '\0' || c.is_control() { '_' } else { c }).collect();
    n = n.trim().to_string();
    while n.starts_with('.') {
        n.replace_range(0..1, "_");
    }
    if n.is_empty() {
        n = "_".into();
    }
    if n.len() > 255 {
        let mut cut = 255;
        while !n.is_char_boundary(cut) {
            cut -= 1;
        }
        n.truncate(cut);
    }
    n
}

pub fn mime_for(name: &str) -> &'static str {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "txt" | "log" | "md" => "text/plain",
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "csv" => "text/csv",
        "xml" => "text/xml",
        "json" => "application/json",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "gz" | "tgz" => "application/gzip",
        "tar" => "application/x-tar",
        "apk" => "application/vnd.android.package-archive",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "ppt" => "application/vnd.ms-powerpoint",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "odt" => "application/vnd.oasis.opendocument.text",
        "ods" => "application/vnd.oasis.opendocument.spreadsheet",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "heic" => "image/heic",
        "mp3" => "audio/mpeg",
        "ogg" | "oga" | "opus" => "audio/ogg",
        "flac" => "audio/flac",
        "wav" => "audio/x-wav",
        "m4a" => "audio/mp4",
        "mp4" | "m4v" => "video/mp4",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "avi" => "video/x-msvideo",
        "mov" => "video/quicktime",
        _ => "application/octet-stream",
    }
}

#[repr(C)]
struct OpenHow {
    flags: u64,
    mode: u64,
    resolve: u64,
}

const RESOLVE_NO_MAGICLINKS: u64 = 0x02;
const RESOLVE_BENEATH: u64 = 0x08;

fn cstr(s: &str) -> R<CString> {
    CString::new(s).map_err(|_| FsError::Invalid("NUL in a name".into()))
}

/// `openat2` beneath `dirfd`; `rel` may be empty (the directory itself).
fn open_beneath(dirfd: RawFd, rel: &str, flags: i32, mode: u32) -> R<OwnedFd> {
    let c = cstr(if rel.is_empty() { "." } else { rel })?;
    let how = OpenHow { flags: (flags | libc::O_CLOEXEC) as u64, mode: mode as u64, resolve: RESOLVE_BENEATH | RESOLVE_NO_MAGICLINKS };
    // SAFETY: openat2 with a valid NUL-terminated path and a correctly sized open_how.
    let r = unsafe { libc::syscall(libc::SYS_openat2, dirfd, c.as_ptr(), &how as *const OpenHow, std::mem::size_of::<OpenHow>()) };
    if r < 0 {
        return Err(errno());
    }
    // SAFETY: a fresh descriptor from the kernel.
    Ok(unsafe { OwnedFd::from_raw_fd(r as RawFd) })
}

fn fstat(fd: RawFd) -> R<libc::stat> {
    // SAFETY: zeroed stat is a valid out buffer.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: fstat on a valid fd.
    if unsafe { libc::fstat(fd, &mut st) } < 0 {
        return Err(errno());
    }
    Ok(st)
}

fn fstatat_nofollow(dirfd: RawFd, name: &str) -> R<libc::stat> {
    let c = cstr(name)?;
    // SAFETY: zeroed stat is a valid out buffer.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: fstatat with a valid dirfd and path.
    if unsafe { libc::fstatat(dirfd, c.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } < 0 {
        return Err(errno());
    }
    Ok(st)
}

fn is_dir(st: &libc::stat) -> bool {
    st.st_mode & libc::S_IFMT == libc::S_IFDIR
}
fn is_reg(st: &libc::stat) -> bool {
    st.st_mode & libc::S_IFMT == libc::S_IFREG
}

fn stat_of(name: &str, st: &libc::stat) -> Stat {
    let dir = is_dir(st);
    Stat { name: name.to_string(), kind: if dir { Kind::Dir } else { Kind::File }, size: if dir { 0 } else { st.st_size as u64 }, mtime_ms: st.st_mtime * 1000 + st.st_mtime_nsec / 1_000_000, mime: if dir { MIME_DIR.into() } else { mime_for(name).into() } }
}

/// `RB_FILES_OWNER=UID[:GID]`: the owner given to every file and directory the daemon creates or copies. The daemon runs as Android's `system`
/// (uid 1000 of the sandbox = a subuid as the host sees it) while the shared directories belong to the user (the sandbox's root): without this
/// the user could not edit or delete what an Android app saved into their Documents. Needs CAP_CHOWN over both ids; a refused chown is ignored.
fn wanted_owner() -> Option<(u32, u32)> {
    static OWNER: std::sync::OnceLock<Option<(u32, u32)>> = std::sync::OnceLock::new();
    *OWNER.get_or_init(|| {
        let v = std::env::var("RB_FILES_OWNER").ok()?;
        let (u, g) = v.split_once(':').unwrap_or((v.as_str(), v.as_str()));
        Some((u.trim().parse().ok()?, g.trim().parse().ok()?))
    })
}

/// Gives a just created entry (`name` in `dfd`) to [`wanted_owner`].
fn give_to_owner(dfd: RawFd, name: &CStr) {
    if let Some((u, g)) = wanted_owner() {
        // SAFETY: fchownat on a valid dirfd and name, not following links.
        unsafe { libc::fchownat(dfd, name.as_ptr(), u, g, libc::AT_SYMLINK_NOFOLLOW) };
    }
}

/// The files of the configured roots.
pub struct Fs {
    cfg: Config,
    fds: Mutex<HashMap<String, std::sync::Arc<OwnedFd>>>,
}

impl Fs {
    pub fn new(cfg: Config) -> Fs {
        Fs { cfg, fds: Mutex::new(HashMap::new()) }
    }

    pub fn config(&self) -> &Config {
        &self.cfg
    }

    fn root(&self, id: &str) -> R<&Root> {
        self.cfg.root(id).ok_or(FsError::NotFound)
    }

    /// The directory descriptor of a root (opened once, `O_PATH` is not enough for `openat2` of files: a real directory fd).
    fn root_fd(&self, id: &str) -> R<std::sync::Arc<OwnedFd>> {
        let root = self.root(id)?;
        let mut m = self.fds.lock().unwrap();
        if let Some(f) = m.get(id) {
            return Ok(f.clone());
        }
        let c = CString::new(root.path.as_os_str().as_bytes()).map_err(|_| FsError::Invalid("root path".into()))?;
        // SAFETY: open of a configured directory.
        let fd = unsafe { libc::open(c.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) };
        if fd < 0 {
            return Err(errno());
        }
        // SAFETY: fresh descriptor.
        let f = std::sync::Arc::new(unsafe { OwnedFd::from_raw_fd(fd) });
        m.insert(id.to_string(), f.clone());
        Ok(f)
    }

    fn writable(&self, root: &str) -> R<()> {
        if self.root(root)?.writable { Ok(()) } else { Err(FsError::Denied("read-only directory".into())) }
    }

    /// Bytes available on the root's file system.
    pub fn available(&self, root: &str) -> u64 {
        let Ok(fd) = self.root_fd(root) else { return 0 };
        // SAFETY: zeroed statvfs as out buffer, valid fd.
        let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstatvfs(fd.as_raw_fd(), &mut s) } < 0 {
            return 0;
        }
        s.f_bavail as u64 * s.f_frsize as u64
    }

    pub fn stat(&self, doc: &str) -> R<Stat> {
        let (root, rel) = parse_doc(doc)?;
        let fd = self.root_fd(&root)?;
        if rel.is_empty() {
            let st = fstat(fd.as_raw_fd())?;
            return Ok(stat_of(&self.root(&root)?.title, &st));
        }
        let (parent, name) = split_parent(&rel);
        let pfd = open_beneath(fd.as_raw_fd(), parent, libc::O_RDONLY | libc::O_DIRECTORY, 0)?;
        let st = fstatat_nofollow(pfd.as_raw_fd(), name)?;
        if !is_dir(&st) && !is_reg(&st) {
            return Err(FsError::NotFound); // symlinks, sockets, devices are not documents
        }
        Ok(stat_of(name, &st))
    }

    pub fn list(&self, doc: &str) -> R<Vec<Stat>> {
        let (root, rel) = parse_doc(doc)?;
        let fd = self.root_fd(&root)?;
        let dfd = open_beneath(fd.as_raw_fd(), &rel, libc::O_RDONLY | libc::O_DIRECTORY, 0)?;
        let mut names = vec![];
        {
            // SAFETY: fdopendir takes ownership of a dup of the descriptor; closedir below.
            let dup = unsafe { libc::dup(dfd.as_raw_fd()) };
            if dup < 0 {
                return Err(errno());
            }
            // SAFETY: valid directory descriptor.
            let d = unsafe { libc::fdopendir(dup) };
            if d.is_null() {
                // SAFETY: closing the dup we own.
                unsafe { libc::close(dup) };
                return Err(errno());
            }
            loop {
                // SAFETY: readdir on an open DIR.
                let e = unsafe { libc::readdir(d) };
                if e.is_null() {
                    break;
                }
                // SAFETY: d_name is a NUL-terminated string.
                let n = unsafe { CStr::from_ptr((*e).d_name.as_ptr()) }.to_bytes().to_vec();
                if n.first() == Some(&b'.') {
                    continue;
                }
                if let Ok(s) = String::from_utf8(n) {
                    names.push(s);
                }
            }
            // SAFETY: closing the DIR we opened.
            unsafe { libc::closedir(d) };
        }
        names.sort();
        let mut out = vec![];
        for n in names {
            if let Ok(st) = fstatat_nofollow(dfd.as_raw_fd(), &n) {
                if is_dir(&st) || is_reg(&st) {
                    out.push(stat_of(&n, &st));
                }
            }
        }
        Ok(out)
    }

    /// Opens a document file; the descriptor is handed to the client.
    pub fn open(&self, doc: &str, mode: Mode) -> R<OwnedFd> {
        let (root, rel) = parse_doc(doc)?;
        if mode.writes() {
            self.writable(&root)?;
        }
        if rel.is_empty() {
            return Err(FsError::Invalid("a directory cannot be opened as a file".into()));
        }
        let fd = self.root_fd(&root)?;
        // no O_NOCTTY surprises, no FIFOs (a regular file check follows)
        let f = open_beneath(fd.as_raw_fd(), &rel, mode.flags() | libc::O_NONBLOCK | libc::O_NOCTTY, 0)?;
        let st = fstat(f.as_raw_fd())?;
        if !is_reg(&st) {
            return Err(FsError::Invalid("not a regular file".into()));
        }
        // back to blocking: the client reads with ordinary I/O
        // SAFETY: fcntl on our own descriptor.
        unsafe {
            let fl = libc::fcntl(f.as_raw_fd(), libc::F_GETFL);
            libc::fcntl(f.as_raw_fd(), libc::F_SETFL, fl & !libc::O_NONBLOCK);
        }
        Ok(f)
    }

    fn unique_in(&self, dfd: RawFd, name: &str) -> String {
        if fstatat_nofollow(dfd, name).is_err() {
            return name.to_string();
        }
        let (stem, ext) = match name.rsplit_once('.') {
            Some((s, e)) if !s.is_empty() && e.len() <= 8 => (s.to_string(), format!(".{e}")),
            _ => (name.to_string(), String::new()),
        };
        for i in 1..1000 {
            let cand = format!("{stem} ({i}){ext}");
            if fstatat_nofollow(dfd, &cand).is_err() {
                return cand;
            }
        }
        format!("{stem} ({}){ext}", std::process::id())
    }

    /// `createDocument(parent, mime, name)`: a new empty file or directory; the name is made unique. Returns the document id.
    pub fn create(&self, parent: &str, name: &str, dir: bool) -> R<String> {
        let (root, rel) = parse_doc(parent)?;
        self.writable(&root)?;
        let fd = self.root_fd(&root)?;
        let pfd = open_beneath(fd.as_raw_fd(), &rel, libc::O_RDONLY | libc::O_DIRECTORY, 0)?;
        let base = sanitize_name(name);
        for _ in 0..8 {
            let n = self.unique_in(pfd.as_raw_fd(), &base);
            let c = cstr(&n)?;
            let rc = if dir {
                // SAFETY: mkdirat with a valid dirfd and name.
                unsafe { libc::mkdirat(pfd.as_raw_fd(), c.as_ptr(), 0o755) }
            } else {
                // SAFETY: openat with O_EXCL|O_NOFOLLOW creates a new regular file or fails.
                let f = unsafe { libc::openat(pfd.as_raw_fd(), c.as_ptr(), libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC, 0o644) };
                if f >= 0 {
                    // SAFETY: closing the descriptor we just opened.
                    unsafe { libc::close(f) };
                    0
                } else {
                    -1
                }
            };
            if rc == 0 {
                give_to_owner(pfd.as_raw_fd(), &c);
                return Ok(doc_id(&root, &join(&rel, &n)));
            }
            if errno() != FsError::Exists {
                return Err(errno());
            }
        }
        Err(FsError::Exists)
    }

    pub fn delete(&self, doc: &str) -> R<()> {
        let (root, rel) = parse_doc(doc)?;
        self.writable(&root)?;
        if rel.is_empty() {
            return Err(FsError::Denied("a shared directory itself cannot be deleted".into()));
        }
        let fd = self.root_fd(&root)?;
        let (parent, name) = split_parent(&rel);
        let pfd = open_beneath(fd.as_raw_fd(), parent, libc::O_RDONLY | libc::O_DIRECTORY, 0)?;
        remove_at(pfd.as_raw_fd(), name, 0)
    }

    pub fn rename(&self, doc: &str, new_name: &str) -> R<String> {
        let (root, rel) = parse_doc(doc)?;
        self.writable(&root)?;
        if rel.is_empty() {
            return Err(FsError::Denied("a shared directory itself cannot be renamed".into()));
        }
        let fd = self.root_fd(&root)?;
        let (parent, name) = split_parent(&rel);
        let pfd = open_beneath(fd.as_raw_fd(), parent, libc::O_RDONLY | libc::O_DIRECTORY, 0)?;
        let n = sanitize_name(new_name);
        if n == name {
            return Ok(doc_id(&root, &rel));
        }
        renameat_noreplace(pfd.as_raw_fd(), name, pfd.as_raw_fd(), &n)?;
        Ok(doc_id(&root, &join(parent, &n)))
    }

    pub fn copy(&self, src: &str, dest_parent: &str) -> R<String> {
        let (sroot, srel) = parse_doc(src)?;
        let (droot, drel) = parse_doc(dest_parent)?;
        self.writable(&droot)?;
        if srel.is_empty() {
            return Err(FsError::Denied("a shared directory itself cannot be copied".into()));
        }
        if sroot == droot && (drel == srel || drel.starts_with(&format!("{srel}/"))) {
            return Err(FsError::Invalid("cannot copy a directory into itself".into()));
        }
        let sfd = self.root_fd(&sroot)?;
        let dfd = self.root_fd(&droot)?;
        let (sparent, sname) = split_parent(&srel);
        let spfd = open_beneath(sfd.as_raw_fd(), sparent, libc::O_RDONLY | libc::O_DIRECTORY, 0)?;
        let dpfd = open_beneath(dfd.as_raw_fd(), &drel, libc::O_RDONLY | libc::O_DIRECTORY, 0)?;
        let name = self.unique_in(dpfd.as_raw_fd(), sname);
        copy_at(spfd.as_raw_fd(), sname, dpfd.as_raw_fd(), &name, 0)?;
        Ok(doc_id(&droot, &join(&drel, &name)))
    }

    pub fn move_to(&self, src: &str, dest_parent: &str) -> R<String> {
        let (sroot, srel) = parse_doc(src)?;
        let (droot, drel) = parse_doc(dest_parent)?;
        self.writable(&sroot)?;
        self.writable(&droot)?;
        if srel.is_empty() {
            return Err(FsError::Denied("a shared directory itself cannot be moved".into()));
        }
        if sroot == droot && (drel == srel || drel.starts_with(&format!("{srel}/"))) {
            return Err(FsError::Invalid("cannot move a directory into itself".into()));
        }
        if sroot != droot {
            let n = self.copy(src, dest_parent)?;
            self.delete(src)?;
            return Ok(n);
        }
        let fd = self.root_fd(&sroot)?;
        let (sparent, sname) = split_parent(&srel);
        let spfd = open_beneath(fd.as_raw_fd(), sparent, libc::O_RDONLY | libc::O_DIRECTORY, 0)?;
        let dpfd = open_beneath(fd.as_raw_fd(), &drel, libc::O_RDONLY | libc::O_DIRECTORY, 0)?;
        let name = self.unique_in(dpfd.as_raw_fd(), sname);
        renameat_noreplace(spfd.as_raw_fd(), sname, dpfd.as_raw_fd(), &name)?;
        Ok(doc_id(&droot, &join(&drel, &name)))
    }

    /// `isChildDocument(parent, doc)`: `doc` is below `parent` (lexically; both are validated).
    pub fn is_child(&self, parent: &str, doc: &str) -> R<bool> {
        let (pr, prel) = parse_doc(parent)?;
        let (dr, drel) = parse_doc(doc)?;
        Ok(pr == dr && (prel.is_empty() && !drel.is_empty() || !prel.is_empty() && drel.starts_with(&format!("{prel}/"))))
    }

    /// Names below `doc` that contain `query` (case-insensitive), at most `limit`, looking at most 5000 entries deep 6.
    pub fn search(&self, doc: &str, query: &str, limit: usize) -> R<Vec<(String, Stat)>> {
        let (root, rel) = parse_doc(doc)?;
        let q = query.to_lowercase();
        let mut out = vec![];
        let mut budget = 5000usize;
        let mut stack = vec![(rel, 0u32)];
        while let Some((dir, depth)) = stack.pop() {
            let Ok(entries) = self.list(&doc_id(&root, &dir)) else { continue };
            for e in entries {
                if budget == 0 || out.len() >= limit {
                    return Ok(out);
                }
                budget -= 1;
                let child = join(&dir, &e.name);
                if e.name.to_lowercase().contains(&q) {
                    out.push((doc_id(&root, &child), e.clone()));
                }
                if e.kind == Kind::Dir && depth < 6 {
                    stack.push((child, depth + 1));
                }
            }
        }
        Ok(out)
    }
}

fn renameat_noreplace(sfd: RawFd, sname: &str, dfd: RawFd, dname: &str) -> R<()> {
    let (a, b) = (cstr(sname)?, cstr(dname)?);
    // SAFETY: renameat2 with valid dirfds and names; RENAME_NOREPLACE never overwrites.
    let r = unsafe { libc::syscall(libc::SYS_renameat2, sfd, a.as_ptr(), dfd, b.as_ptr(), 1u32) };
    if r < 0 { Err(errno()) } else { Ok(()) }
}

fn remove_at(pfd: RawFd, name: &str, depth: u32) -> R<()> {
    let st = fstatat_nofollow(pfd, name)?;
    let c = cstr(name)?;
    if !is_dir(&st) {
        // SAFETY: unlinkat of a non-directory (files and symlinks: the link itself, never its target).
        return if unsafe { libc::unlinkat(pfd, c.as_ptr(), 0) } < 0 { Err(errno()) } else { Ok(()) };
    }
    if depth > 64 {
        return Err(FsError::Invalid("too deep".into()));
    }
    {
        // SAFETY: opening a subdirectory without following links.
        let d = unsafe { libc::openat(pfd, c.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC) };
        if d < 0 {
            return Err(errno());
        }
        // SAFETY: fresh descriptor.
        let d = unsafe { OwnedFd::from_raw_fd(d) };
        for n in names_of(d.as_raw_fd())? {
            remove_at(d.as_raw_fd(), &n, depth + 1)?;
        }
    }
    // SAFETY: unlinkat with AT_REMOVEDIR of the now empty directory.
    if unsafe { libc::unlinkat(pfd, c.as_ptr(), libc::AT_REMOVEDIR) } < 0 { Err(errno()) } else { Ok(()) }
}

/// Every entry name (hidden ones too: deleting a directory removes everything in it).
fn names_of(dirfd: RawFd) -> R<Vec<String>> {
    // SAFETY: dup then fdopendir takes the dup.
    let dup = unsafe { libc::dup(dirfd) };
    if dup < 0 {
        return Err(errno());
    }
    // SAFETY: valid directory descriptor.
    let d = unsafe { libc::fdopendir(dup) };
    if d.is_null() {
        // SAFETY: closing the dup we own.
        unsafe { libc::close(dup) };
        return Err(errno());
    }
    let mut v = vec![];
    loop {
        // SAFETY: readdir on an open DIR.
        let e = unsafe { libc::readdir(d) };
        if e.is_null() {
            break;
        }
        // SAFETY: NUL-terminated name.
        let n = unsafe { CStr::from_ptr((*e).d_name.as_ptr()) }.to_bytes();
        if n != b"." && n != b".." {
            v.push(OsStr::from_bytes(n).to_string_lossy().into_owned());
        }
    }
    // SAFETY: closing the DIR.
    unsafe { libc::closedir(d) };
    Ok(v)
}

fn copy_at(sfd: RawFd, sname: &str, dfd: RawFd, dname: &str, depth: u32) -> R<()> {
    let st = fstatat_nofollow(sfd, sname)?;
    let (sc, dc) = (cstr(sname)?, cstr(dname)?);
    if is_dir(&st) {
        if depth > 32 {
            return Err(FsError::Invalid("too deep".into()));
        }
        // SAFETY: mkdirat / openat on valid dirfds.
        if unsafe { libc::mkdirat(dfd, dc.as_ptr(), 0o755) } < 0 {
            return Err(errno());
        }
        give_to_owner(dfd, &dc);
        let s = unsafe { libc::openat(sfd, sc.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC) };
        if s < 0 {
            return Err(errno());
        }
        // SAFETY: fresh descriptors.
        let s = unsafe { OwnedFd::from_raw_fd(s) };
        let d = unsafe { libc::openat(dfd, dc.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC) };
        if d < 0 {
            return Err(errno());
        }
        let d = unsafe { OwnedFd::from_raw_fd(d) };
        for n in names_of(s.as_raw_fd())? {
            if n.starts_with('.') {
                continue; // hidden names are not part of the shared tree
            }
            match fstatat_nofollow(s.as_raw_fd(), &n) {
                Ok(c) if is_dir(&c) || is_reg(&c) => copy_at(s.as_raw_fd(), &n, d.as_raw_fd(), &n, depth + 1)?,
                _ => {}
            }
        }
        return Ok(());
    }
    if !is_reg(&st) {
        return Err(FsError::Invalid("not a regular file".into()));
    }
    // SAFETY: openat without following links.
    let i = unsafe { libc::openat(sfd, sc.as_ptr(), libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC) };
    if i < 0 {
        return Err(errno());
    }
    // SAFETY: fresh descriptor.
    let i = unsafe { OwnedFd::from_raw_fd(i) };
    let o = unsafe { libc::openat(dfd, dc.as_ptr(), libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC, (st.st_mode & 0o777) as u32 | 0o600) };
    if o < 0 {
        return Err(errno());
    }
    // SAFETY: fresh descriptor.
    let o = unsafe { OwnedFd::from_raw_fd(o) };
    give_to_owner(dfd, &dc);
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        // SAFETY: read into a valid buffer.
        let n = unsafe { libc::read(i.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
        if n < 0 {
            return Err(errno());
        }
        if n == 0 {
            return Ok(());
        }
        let mut off = 0usize;
        while off < n as usize {
            // SAFETY: write from a valid slice.
            let w = unsafe { libc::write(o.as_raw_fd(), buf[off..n as usize].as_ptr().cast(), n as usize - off) };
            if w < 0 {
                return Err(errno());
            }
            off += w as usize;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Root;
    use std::io::{Read, Write};
    use std::path::PathBuf;

    fn setup(tag: &str) -> (Fs, PathBuf) {
        let d = std::env::temp_dir().join(format!("rbfiles-fs-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("docs/sub")).unwrap();
        std::fs::create_dir_all(d.join("ro")).unwrap();
        std::fs::write(d.join("docs/a.txt"), "alpha").unwrap();
        std::fs::write(d.join("docs/sub/b.png"), [1u8, 2, 3]).unwrap();
        std::fs::write(d.join("docs/.secret"), "x").unwrap();
        std::fs::write(d.join("ro/r.txt"), "readonly").unwrap();
        std::fs::write(d.join("outside.txt"), "outside").unwrap();
        std::os::unix::fs::symlink("../outside.txt", d.join("docs/escape")).unwrap();
        std::os::unix::fs::symlink("a.txt", d.join("docs/inside")).unwrap();
        std::os::unix::fs::symlink("..", d.join("docs/up")).unwrap();
        let cfg = Config { roots: vec![
            Root { id: "documents".into(), title: "Documents".into(), path: d.join("docs"), writable: true, hidden: false },
            Root { id: "ro".into(), title: "Read only".into(), path: d.join("ro"), writable: false, hidden: false },
        ] };
        (Fs::new(cfg), d)
    }

    fn read_all(fd: OwnedFd) -> String {
        let mut s = String::new();
        std::fs::File::from(fd).read_to_string(&mut s).unwrap();
        s
    }

    #[test]
    fn ids_are_validated() {
        assert_eq!(parse_doc("documents:").unwrap(), ("documents".into(), "".into()));
        assert_eq!(parse_doc("documents:a//b/").unwrap(), ("documents".into(), "a/b".into()));
        assert!(matches!(parse_doc("documents:../x"), Err(FsError::Invalid(_))));
        assert!(matches!(parse_doc("documents:a/./b"), Err(FsError::Invalid(_))));
        assert!(matches!(parse_doc("documents:a/.hidden"), Err(FsError::Denied(_))));
        assert!(matches!(parse_doc("documents:a\0b"), Err(FsError::Invalid(_))));
        assert!(matches!(parse_doc("nocolon"), Err(FsError::Invalid(_))));
        assert_eq!(sanitize_name("../../etc/passwd"), "_._.._etc_passwd");
        assert_eq!(sanitize_name(".bashrc"), "_bashrc");
        assert_eq!(sanitize_name("  "), "_");
        assert_eq!(sanitize_name(&"é".repeat(200)).len(), 254);
    }

    #[test]
    fn stat_list_and_open_read() {
        let (fs, d) = setup("read");
        let s = fs.stat("documents:a.txt").unwrap();
        assert_eq!((s.kind, s.size, s.mime.as_str()), (Kind::File, 5, "text/plain"));
        assert_eq!(fs.stat("documents:sub").unwrap().mime, MIME_DIR);
        assert_eq!(fs.stat("documents:").unwrap().name, "Documents");
        let names: Vec<_> = fs.list("documents:").unwrap().into_iter().map(|s| s.name).collect();
        assert_eq!(names, ["a.txt", "sub"], "hidden files and symlinks are not listed");
        assert_eq!(read_all(fs.open("documents:a.txt", Mode::Read).unwrap()), "alpha");
        assert_eq!(fs.stat("documents:nope").unwrap_err(), FsError::NotFound);
        assert!(fs.open("documents:sub", Mode::Read).is_err(), "a directory is not a file");
        assert!(fs.available("documents") > 0);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn nothing_leaves_the_root() {
        let (fs, d) = setup("escape");
        // a symlink that points out of the root, one through a directory link, a plain `..`
        assert!(fs.open("documents:escape", Mode::Read).is_err());
        assert!(fs.open("documents:up/outside.txt", Mode::Read).is_err());
        assert!(fs.stat("documents:escape").is_err());
        assert!(fs.stat("documents:up/outside.txt").is_err());
        assert!(fs.list("documents:up").is_err());
        assert!(matches!(fs.open("documents:../outside.txt", Mode::Read), Err(FsError::Invalid(_))));
        assert!(fs.open("documents:a.txt/../../outside.txt", Mode::Read).is_err());
        // a symlink that stays inside is not a document (not listed, stat says not found) but may be read through its target
        assert_eq!(fs.stat("documents:inside").unwrap_err(), FsError::NotFound);
        // another root's file is not reachable through this one
        assert!(fs.open("documents:../ro/r.txt", Mode::Read).is_err());
        assert!(fs.stat("nosuchroot:a.txt").is_err());
        // swapping a directory for a link after the fact is caught by the kernel, not by us
        std::fs::remove_dir_all(d.join("docs/sub")).unwrap();
        std::os::unix::fs::symlink("/etc", d.join("docs/sub")).unwrap();
        assert!(fs.open("documents:sub/passwd", Mode::Read).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn read_only_roots_refuse_every_write() {
        let (fs, d) = setup("ro");
        assert_eq!(read_all(fs.open("ro:r.txt", Mode::Read).unwrap()), "readonly");
        for m in [Mode::Write, Mode::Append, Mode::ReadWrite, Mode::ReadWriteTruncate] {
            assert!(matches!(fs.open("ro:r.txt", m), Err(FsError::Denied(_))), "{m:?}");
        }
        assert!(matches!(fs.create("ro:", "n.txt", false), Err(FsError::Denied(_))));
        assert!(matches!(fs.delete("ro:r.txt"), Err(FsError::Denied(_))));
        assert!(matches!(fs.rename("ro:r.txt", "x"), Err(FsError::Denied(_))));
        assert!(matches!(fs.copy("documents:a.txt", "ro:"), Err(FsError::Denied(_))));
        assert!(matches!(fs.move_to("ro:r.txt", "documents:"), Err(FsError::Denied(_))));
        assert_eq!(std::fs::read_to_string(d.join("ro/r.txt")).unwrap(), "readonly");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn create_write_rename_copy_move_delete() {
        let (fs, d) = setup("rw");
        let id = fs.create("documents:", "note.txt", false).unwrap();
        assert_eq!(id, "documents:note.txt");
        assert_eq!(fs.create("documents:", "note.txt", false).unwrap(), "documents:note (1).txt", "a name that exists is made unique");
        assert_eq!(fs.create("documents:sub", "../../evil", false).unwrap(), "documents:sub/_._.._evil");
        let dir = fs.create("documents:", "New Folder", true).unwrap();
        assert_eq!(fs.stat(&dir).unwrap().kind, Kind::Dir);
        {
            let mut f = std::fs::File::from(fs.open(&id, Mode::Write).unwrap());
            f.write_all(b"hello").unwrap();
        }
        assert_eq!(std::fs::read_to_string(d.join("docs/note.txt")).unwrap(), "hello");
        {
            let mut f = std::fs::File::from(fs.open(&id, Mode::Append).unwrap());
            f.write_all(b" world").unwrap();
        }
        assert_eq!(read_all(fs.open(&id, Mode::Read).unwrap()), "hello world");
        let mut f = std::fs::File::from(fs.open(&id, Mode::ReadWriteTruncate).unwrap());
        f.write_all(b"x").unwrap();
        drop(f);
        assert_eq!(read_all(fs.open(&id, Mode::Read).unwrap()), "x");
        // rename: refuses to overwrite
        assert_eq!(fs.rename(&id, "renamed.txt").unwrap(), "documents:renamed.txt");
        assert_eq!(fs.rename("documents:renamed.txt", "a.txt").unwrap_err(), FsError::Exists);
        // copy a tree
        let c = fs.copy("documents:sub", &dir).unwrap();
        assert_eq!(c, "documents:New Folder/sub");
        assert_eq!(std::fs::read(d.join("docs/New Folder/sub/b.png")).unwrap(), [1, 2, 3]);
        assert!(matches!(fs.copy("documents:sub", "documents:sub"), Err(FsError::Invalid(_))));
        // move
        let m = fs.move_to("documents:renamed.txt", &dir).unwrap();
        assert_eq!(m, "documents:New Folder/renamed.txt");
        assert!(!d.join("docs/renamed.txt").exists());
        // across roots: copy + delete, but only into a writable one
        assert!(matches!(fs.move_to("documents:a.txt", "ro:"), Err(FsError::Denied(_))));
        // delete a tree and a file
        fs.delete(&dir).unwrap();
        assert!(!d.join("docs/New Folder").exists());
        fs.delete("documents:a.txt").unwrap();
        assert!(matches!(fs.delete("documents:"), Err(FsError::Denied(_))));
        assert_eq!(fs.delete("documents:a.txt").unwrap_err(), FsError::NotFound);
        // deleting a symlink removes the link, never the target
        std::fs::write(d.join("target.txt"), "keep").unwrap();
        assert!(d.join("outside.txt").exists());
        let _ = fs.delete("documents:escape");
        assert!(d.join("outside.txt").exists(), "the target of a link survives");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn child_relations_and_search() {
        let (fs, d) = setup("search");
        assert!(fs.is_child("documents:", "documents:a.txt").unwrap());
        assert!(fs.is_child("documents:sub", "documents:sub/b.png").unwrap());
        assert!(!fs.is_child("documents:sub", "documents:subtle/b.png").unwrap());
        assert!(!fs.is_child("documents:a.txt", "documents:a.txt").unwrap());
        assert!(!fs.is_child("documents:", "ro:r.txt").unwrap());
        let hits = fs.search("documents:", "B.PNG", 10).unwrap();
        assert_eq!(hits.iter().map(|(i, _)| i.as_str()).collect::<Vec<_>>(), ["documents:sub/b.png"]);
        assert_eq!(fs.search("documents:", "", 1).unwrap().len(), 1, "the limit");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn mime_table() {
        assert_eq!(mime_for("a.PDF"), "application/pdf");
        assert_eq!(mime_for("noext"), "application/octet-stream");
        assert_eq!(mime_for("x.jpeg"), "image/jpeg");
    }

    #[test]
    fn modes() {
        assert_eq!(Mode::parse("rwt"), Some(Mode::ReadWriteTruncate));
        assert_eq!(Mode::parse("wt"), Some(Mode::Write));
        assert_eq!(Mode::parse("x"), None);
        assert!(!Mode::Read.writes() && Mode::Append.writes());
    }
}

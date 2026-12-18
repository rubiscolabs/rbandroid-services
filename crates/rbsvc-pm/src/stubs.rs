//! Compressed system packages (`<Name>-Stub/<Name>-Stub.apk` + `<Name>/<Name>.apk.gz`), the layout the Google images use for
//! Chrome, the WebView and the Trichrome library (`PackageManagerServiceUtils.getCompressedFiles`, `PackageManagerService
//! .decompressSystemApplications`).
//!
//! The real service decompresses the `.gz` into `/data/app` at boot and registers it as an update of the system stub. Here the
//! decompressed copy lives in `<data>/system/stubs/<partition dir>/<Name>/<Name>.apk` and is scanned as a **system** package of
//! the same partition (flags, privileged or not), while the scan skips the stub directory itself (`rbpm::scan`). The result is
//! idempotent: a copy is rebuilt only when the `.gz` changed (its size and mtime are kept in `<Name>.apk.src`).

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use rbpm::scan::ScanPartition;

/// Suffix of the stub directories (`PackageManagerServiceUtils.STUB_SUFFIX`).
pub const STUB_SUFFIX: &str = "-Stub";

/// One compressed package found in a partition folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Compressed {
    /// `<folder>/<Name>/<file>.gz`
    pub gz: PathBuf,
    /// the decompressed APK file name (`<file>` without `.gz`)
    pub apk_name: String,
    /// `<Name>`
    pub dir_name: String,
}

/// The compressed packages of one partition folder: a directory `<Name>-Stub` with a sibling directory `<Name>` holding `*.gz`.
pub fn find_compressed(folder: &Path) -> Vec<Compressed> {
    let mut out = vec![];
    let Ok(rd) = fs::read_dir(folder) else { return out };
    let mut names: Vec<String> = rd.flatten().filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false)).map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    for n in &names {
        let Some(base) = n.strip_suffix(STUB_SUFFIX) else { continue };
        let dir = folder.join(base);
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        let mut files: Vec<String> = rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|f| f.ends_with(".apk.gz")).collect();
        files.sort();
        for f in files {
            out.push(Compressed { gz: dir.join(&f), apk_name: f.trim_end_matches(".gz").to_string(), dir_name: base.to_string() });
        }
    }
    out
}

fn src_marker(gz: &Path) -> io::Result<String> {
    let m = fs::metadata(gz)?;
    use std::os::unix::fs::MetadataExt;
    Ok(format!("{}:{}", m.len(), m.mtime()))
}

/// Decompresses `c` into `dest_dir` unless it is current. Returns whether work was done.
pub fn decompress(c: &Compressed, dest_dir: &Path) -> io::Result<bool> {
    let dst = dest_dir.join(&c.apk_name);
    let marker = dest_dir.join(format!("{}.src", c.apk_name));
    let want = src_marker(&c.gz)?;
    if dst.is_file() && fs::read_to_string(&marker).map(|s| s == want).unwrap_or(false) {
        return Ok(false);
    }
    fs::create_dir_all(dest_dir)?;
    let _ = fs::remove_file(&marker);
    let tmp = dest_dir.join(format!("{}.tmp", c.apk_name));
    {
        let mut dec = flate2::read::GzDecoder::new(io::BufReader::with_capacity(1 << 20, fs::File::open(&c.gz)?));
        let mut out = io::BufWriter::with_capacity(1 << 20, fs::File::create(&tmp)?);
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let n = dec.read(&mut buf)?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n])?;
        }
        out.flush()?;
    }
    fs::rename(&tmp, &dst)?;
    fs::write(&marker, want)?;
    Ok(true)
}

/// For every partition folder holding stubs: decompress, and return the extra partitions (`<data>/system/stubs/<n>`) to scan as
/// the same kind. `log` gets one line per package. Failures are logged and leave the stub unscanned (no package).
pub fn expand(parts: &[ScanPartition], data_root: &str, log: &mut dyn FnMut(String)) -> Vec<ScanPartition> {
    let base = Path::new(data_root.trim_end_matches('/')).join("system/stubs");
    let mut extra = vec![];
    for (i, p) in parts.iter().enumerate() {
        if !p.is_system() {
            continue;
        }
        let found = find_compressed(Path::new(&p.folder));
        if found.is_empty() {
            continue;
        }
        let dest = base.join(i.to_string());
        for c in &found {
            let t = std::time::Instant::now();
            match decompress(c, &dest.join(&c.dir_name)) {
                Ok(true) => log(format!("stubs: {} decompressed in {:.1}s", c.gz.display(), t.elapsed().as_secs_f32())),
                Ok(false) => log(format!("stubs: {} is current", c.gz.display())),
                Err(e) => log(format!("stubs: {} failed: {e}", c.gz.display())),
            }
        }
        extra.push(ScanPartition::new(&dest.to_string_lossy(), p.kind, p.privileged));
    }
    extra
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gz(data: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::GzEncoder::new(vec![], flate2::Compression::fast());
        e.write_all(data).unwrap();
        e.finish().unwrap()
    }

    fn tree(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rbstubs-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("app/Foo-Stub")).unwrap();
        fs::create_dir_all(d.join("app/Foo")).unwrap();
        fs::create_dir_all(d.join("app/Bar")).unwrap();
        fs::write(d.join("app/Foo-Stub/Foo-Stub.apk"), b"stub").unwrap();
        fs::write(d.join("app/Foo/Foo.apk.gz"), gz(b"real apk bytes")).unwrap();
        fs::write(d.join("app/Bar/Bar.apk"), b"plain").unwrap();
        d
    }

    #[test]
    fn finds_only_stub_siblings() {
        let d = tree("find");
        let f = find_compressed(&d.join("app"));
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].apk_name, "Foo.apk");
        assert_eq!(f[0].dir_name, "Foo");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn decompress_is_idempotent_and_follows_the_source() {
        let d = tree("dec");
        let f = find_compressed(&d.join("app")).remove(0);
        let out = d.join("out/Foo");
        assert!(decompress(&f, &out).unwrap());
        assert_eq!(fs::read(out.join("Foo.apk")).unwrap(), b"real apk bytes");
        assert!(!decompress(&f, &out).unwrap(), "second run does nothing");
        fs::write(d.join("app/Foo/Foo.apk.gz"), gz(b"newer, longer apk bytes")).unwrap();
        assert!(decompress(&f, &out).unwrap());
        assert_eq!(fs::read(out.join("Foo.apk")).unwrap(), b"newer, longer apk bytes");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn expand_adds_a_partition_of_the_same_kind() {
        let d = tree("exp");
        let parts = vec![ScanPartition::new(&d.join("app").to_string_lossy(), rbpm::scan::PartitionKind::Product, false)];
        let mut lines = vec![];
        let extra = expand(&parts, &d.join("data").to_string_lossy(), &mut |l| lines.push(l));
        assert_eq!(extra.len(), 1);
        assert_eq!(extra[0].kind, rbpm::scan::PartitionKind::Product);
        assert!(Path::new(&extra[0].folder).join("Foo/Foo.apk").is_file());
        assert!(lines[0].contains("decompressed"));
        let _ = fs::remove_dir_all(&d);
    }
}

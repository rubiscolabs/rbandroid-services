//! Native libraries (`lib/<abi>/lib*.so`) and ABI selection.

use crate::error::Result;
use crate::zip::ZipArchive;
use std::collections::BTreeMap;

pub const PAGE_4K: u64 = 4096;
pub const PAGE_16K: u64 = 16384;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeLib {
    pub abi: String,
    /// File name ("libfoo.so").
    pub name: String,
    /// Full entry path ("lib/arm64-v8a/libfoo.so").
    pub path: String,
    pub size: u64,
    pub compressed_size: u64,
    /// Stored (uncompressed) in the APK: can be mapped directly.
    pub stored: bool,
    /// Offset of the entry's data inside the APK file (meaningful when `stored`).
    pub data_offset: u64,
    pub aligned_4k: bool,
    pub aligned_16k: bool,
}

#[derive(Debug, Clone, Default)]
pub struct NativeLibs {
    pub libs: Vec<NativeLib>,
}

/// `ValidLibraryPathLastSlash` of android-16 (ApkParsing.cpp): `lib/<abi>/<file>` with a
/// "safe" file name (`[A-Za-z0-9+,\-./=_]`), no deeper directories, and at least
/// `lib/` + 2 + `/lib` + 1 + `.so` characters. (Older releases required a `lib*.so` name.)
fn parse_lib_path(path: &str) -> Option<(&str, &str)> {
    if path.len() < 4 + 2 + 4 + 1 + 3 {
        return None;
    }
    let rest = path.strip_prefix("lib/")?;
    let (abi, file) = rest.split_once('/')?;
    if abi.is_empty() || file.is_empty() || file.contains('/') {
        return None;
    }
    let safe = |c: char| c.is_ascii_alphanumeric() || "+,-./=_".contains(c);
    if file.chars().all(safe) {
        Some((abi, file))
    } else {
        None
    }
}

impl NativeLibs {
    pub fn scan(zip: &ZipArchive) -> Result<NativeLibs> {
        let mut libs = Vec::new();
        for e in zip.entries() {
            if e.is_dir() {
                continue;
            }
            let Some((abi, name)) = parse_lib_path(&e.name) else {
                continue;
            };
            let stored = e.is_stored();
            let data_offset = if stored { zip.data_offset(e)? } else { 0 };
            libs.push(NativeLib {
                abi: abi.to_string(),
                name: name.to_string(),
                path: e.name.clone(),
                size: e.size,
                compressed_size: e.compressed_size,
                stored,
                data_offset,
                aligned_4k: stored && data_offset % PAGE_4K == 0,
                aligned_16k: stored && data_offset % PAGE_16K == 0,
            });
        }
        Ok(NativeLibs { libs })
    }

    pub fn is_empty(&self) -> bool {
        self.libs.is_empty()
    }

    /// ABIs present, sorted by name.
    pub fn abis(&self) -> Vec<String> {
        let mut m: BTreeMap<&str, ()> = BTreeMap::new();
        for l in &self.libs {
            m.insert(&l.abi, ());
        }
        m.keys().map(|s| s.to_string()).collect()
    }

    pub fn libs_for<'a>(&'a self, abi: &'a str) -> impl Iterator<Item = &'a NativeLib> {
        self.libs.iter().filter(move |l| l.abi == abi)
    }

    /// `NativeLibraryHelper.findSupportedAbi`: the first of `device_abis` (in preference
    /// order, e.g. `["arm64-v8a", "armeabi-v7a", "armeabi"]`) for which the APK has
    /// libraries.
    pub fn select_abi(&self, device_abis: &[&str]) -> Option<String> {
        let have = self.abis();
        device_abis
            .iter()
            .find(|d| have.iter().any(|h| h == *d))
            .map(|d| d.to_string())
    }

    /// Are all libraries of `abi` stored uncompressed (required for
    /// `extractNativeLibs=false`)?
    pub fn all_stored(&self, abi: &str) -> bool {
        self.libs_for(abi).all(|l| l.stored)
    }
    /// Stored and 4 KiB aligned (the pre-Android-15 requirement).
    pub fn all_page_aligned(&self, abi: &str) -> bool {
        self.libs_for(abi).all(|l| l.aligned_4k)
    }
    /// Stored and 16 KiB aligned.
    pub fn all_aligned_16k(&self, abi: &str) -> bool {
        self.libs_for(abi).all(|l| l.aligned_16k)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths() {
        assert_eq!(
            parse_lib_path("lib/arm64-v8a/libfoo.so"),
            Some(("arm64-v8a", "libfoo.so"))
        );
        assert_eq!(
            parse_lib_path("lib/x86/gdbserver"),
            Some(("x86", "gdbserver"))
        );
        assert_eq!(
            parse_lib_path("lib/x86_64/MicrodroidJni.so"),
            Some(("x86_64", "MicrodroidJni.so"))
        );
        assert_eq!(parse_lib_path("lib/x86/lib foo.so"), None, "unsafe name");
        assert_eq!(parse_lib_path("lib/x86/a.so"), None, "too short");
        assert_eq!(parse_lib_path("lib/x86/sub/libfoo.so"), None);
        assert_eq!(parse_lib_path("lib/libfoo.so"), None);
        assert_eq!(parse_lib_path("assets/lib/x86/libfoo.so"), None);
    }

    #[test]
    fn scan_alignment_from_a_zip() {
        use crate::zip::tests_support::make_zip;
        use std::sync::Arc;
        // the first entry's size is chosen so that the second entry's data starts at 4096
        let name = "lib/x86_64/libfoo.so";
        let filler = vec![7u8; 4096 - (30 + 1) - (30 + name.len())];
        let z = make_zip(&[
            ("f", &filler, false),
            (name, b"ELF-ish payload", false),
            ("lib/arm64-v8a/libbar.so", &vec![1u8; 4000], true),
            ("lib/arm64-v8a/sub/notes.txt", b"x", false),
        ]);
        let zip = ZipArchive::open(Arc::new(z)).unwrap();
        let n = NativeLibs::scan(&zip).unwrap();
        assert_eq!(n.libs.len(), 2);
        assert_eq!(n.abis(), vec!["arm64-v8a", "x86_64"]);
        let foo = n.libs_for("x86_64").next().unwrap();
        assert!(foo.stored && foo.aligned_4k && !foo.aligned_16k);
        assert_eq!(foo.data_offset, 4096);
        let bar = n.libs_for("arm64-v8a").next().unwrap();
        assert!(!bar.stored && !bar.aligned_4k);
        assert!(!n.all_stored("arm64-v8a") && n.all_stored("x86_64"));
        assert_eq!(
            n.select_abi(&["arm64-v8a", "x86_64"]).as_deref(),
            Some("arm64-v8a")
        );
    }

    #[test]
    fn abi_selection() {
        let mk = |abi: &str| NativeLib {
            abi: abi.into(),
            name: "libx.so".into(),
            path: format!("lib/{abi}/libx.so"),
            size: 1,
            compressed_size: 1,
            stored: true,
            data_offset: 4096,
            aligned_4k: true,
            aligned_16k: false,
        };
        let n = NativeLibs {
            libs: vec![mk("armeabi-v7a"), mk("x86_64")],
        };
        assert_eq!(
            n.select_abi(&["arm64-v8a", "armeabi-v7a", "armeabi"])
                .as_deref(),
            Some("armeabi-v7a")
        );
        assert_eq!(n.select_abi(&["x86_64", "x86"]).as_deref(), Some("x86_64"));
        assert_eq!(n.select_abi(&["riscv64"]), None);
        assert!(n.all_page_aligned("x86_64"));
        assert!(!n.all_aligned_16k("x86_64"));
    }
}

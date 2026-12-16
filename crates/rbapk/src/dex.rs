//! `classes*.dex` listing and a peek at the DEX headers.

use crate::error::Result;
use crate::zip::ZipArchive;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DexInfo {
    /// Entry name ("classes.dex", "classes2.dex", ...).
    pub name: String,
    /// 1 for `classes.dex`, N for `classesN.dex`.
    pub index: u32,
    pub size: u64,
    pub stored: bool,
    /// DEX format version digits from the magic ("035", "039", "041"), if readable.
    pub version: Option<String>,
    pub checksum: Option<u32>,
    pub string_ids: Option<u32>,
    pub type_ids: Option<u32>,
    pub method_ids: Option<u32>,
    pub class_defs: Option<u32>,
}

/// `classes.dex` -> 1, `classes7.dex` -> 7; anything else None.
pub fn dex_index(name: &str) -> Option<u32> {
    let mid = name.strip_prefix("classes")?.strip_suffix(".dex")?;
    if mid.is_empty() {
        Some(1)
    } else if mid.bytes().all(|b| b.is_ascii_digit()) && !mid.starts_with('0') {
        mid.parse::<u32>().ok().filter(|&n| n >= 2)
    } else {
        None
    }
}

/// List the root-level DEX files, in class loading order.
pub fn list_dex(zip: &ZipArchive) -> Result<Vec<DexInfo>> {
    let mut v = Vec::new();
    for e in zip.entries() {
        let Some(index) = dex_index(&e.name) else {
            continue;
        };
        let mut info = DexInfo {
            name: e.name.clone(),
            index,
            size: e.size,
            stored: e.is_stored(),
            version: None,
            checksum: None,
            string_ids: None,
            type_ids: None,
            method_ids: None,
            class_defs: None,
        };
        // Read only the 112 byte header.
        if e.size >= 112 {
            if let Ok(mut r) = zip.reader(e) {
                let mut h = [0u8; 112];
                if std::io::Read::read_exact(&mut r, &mut h).is_ok()
                    && &h[0..4] == b"dex\n"
                    && h[7] == 0
                {
                    info.version = Some(String::from_utf8_lossy(&h[4..7]).into_owned());
                    let u = |o: usize| u32::from_le_bytes([h[o], h[o + 1], h[o + 2], h[o + 3]]);
                    info.checksum = Some(u(8));
                    info.string_ids = Some(u(56));
                    info.type_ids = Some(u(64));
                    info.method_ids = Some(u(88));
                    info.class_defs = Some(u(96));
                }
            }
        }
        v.push(info);
    }
    v.sort_by_key(|d| d.index);
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(dex_index("classes.dex"), Some(1));
        assert_eq!(dex_index("classes2.dex"), Some(2));
        assert_eq!(dex_index("classes10.dex"), Some(10));
        assert_eq!(dex_index("classes1.dex"), None);
        assert_eq!(dex_index("classes02.dex"), None);
        assert_eq!(dex_index("assets/classes.dex"), None);
        assert_eq!(dex_index("classes.dex.bak"), None);
    }
}

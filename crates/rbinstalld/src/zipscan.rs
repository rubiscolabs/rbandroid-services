//! A minimal look into a ZIP archive: does it contain an entry of this name? Used for
//! `prepareAppProfile` (does the `.dm` dex metadata hold `primary.prof`?), where installd calls
//! `FindEntry` of libziparchive. Only the central directory is read.

fn u16le(b: &[u8], o: usize) -> Option<usize> {
    Some(u16::from_le_bytes(b.get(o..o + 2)?.try_into().ok()?) as usize)
}
fn u32le(b: &[u8], o: usize) -> Option<usize> {
    Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?) as usize)
}

/// The names of all entries of a (non-ZIP64) archive, `None` when it is not a ZIP.
pub fn zip_entry_names(data: &[u8]) -> Option<Vec<String>> {
    // End of central directory record: signature 0x06054b50, within the last 64 KiB + 22.
    let min = data.len().saturating_sub(65_557);
    let eocd = (min..data.len().checked_sub(22)? + 1).rev().find(|&i| data[i..].starts_with(&[0x50, 0x4b, 0x05, 0x06]))?;
    let count = u16le(data, eocd + 10)?;
    let cd_off = u32le(data, eocd + 16)?;
    let mut names = Vec::with_capacity(count);
    let mut p = cd_off;
    for _ in 0..count {
        if data.get(p..p + 4)? != [0x50, 0x4b, 0x01, 0x02] {
            return None;
        }
        let name_len = u16le(data, p + 28)?;
        let extra_len = u16le(data, p + 30)?;
        let comment_len = u16le(data, p + 32)?;
        let name = data.get(p + 46..p + 46 + name_len)?;
        names.push(String::from_utf8_lossy(name).into_owned());
        p += 46 + name_len + extra_len + comment_len;
    }
    Some(names)
}

pub fn zip_has_entry(data: &[u8], name: &str) -> bool {
    zip_entry_names(data).is_some_and(|n| n.iter().any(|x| x == name))
}

/// Builds a stored (uncompressed) ZIP with the given entries: for tests and fixtures.
pub fn build_stored_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    fn crc32(d: &[u8]) -> u32 {
        let mut c = 0xffff_ffffu32;
        for &b in d {
            c ^= b as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { (c >> 1) ^ 0xedb8_8320 } else { c >> 1 };
            }
        }
        !c
    }
    let mut out = Vec::new();
    let mut cd = Vec::new();
    for (name, data) in entries {
        let off = out.len() as u32;
        let crc = crc32(data);
        out.extend_from_slice(&[0x50, 0x4b, 0x03, 0x04, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(data);
        cd.extend_from_slice(&[0x50, 0x4b, 0x01, 0x02, 20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        cd.extend_from_slice(&crc.to_le_bytes());
        cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(name.len() as u16).to_le_bytes());
        cd.extend_from_slice(&[0; 12]);
        cd.extend_from_slice(&off.to_le_bytes());
        cd.extend_from_slice(name.as_bytes());
    }
    let cd_off = out.len() as u32;
    out.extend_from_slice(&cd);
    out.extend_from_slice(&[0x50, 0x4b, 0x05, 0x06, 0, 0, 0, 0]);
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(cd.len() as u32).to_le_bytes());
    out.extend_from_slice(&cd_off.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_entries_in_a_built_zip() {
        let z = build_stored_zip(&[("primary.prof", b"abc"), ("primary.prm", b"")]);
        assert_eq!(zip_entry_names(&z).unwrap(), vec!["primary.prof", "primary.prm"]);
        assert!(zip_has_entry(&z, "primary.prof"));
        assert!(!zip_has_entry(&z, "primary.profx"));
        assert!(!zip_has_entry(&z, "other"));
    }

    #[test]
    fn rejects_non_zips() {
        assert_eq!(zip_entry_names(b""), None);
        assert_eq!(zip_entry_names(b"not a zip at all, definitely longer than 22 bytes"), None);
        assert!(!zip_has_entry(b"xx", "a"));
        // truncated central directory
        let mut z = build_stored_zip(&[("a", b"1")]);
        z.truncate(z.len() - 30);
        assert!(!zip_has_entry(&z, "a"));
    }

    #[test]
    fn the_apk_fixture_style_empty_archive() {
        let z = build_stored_zip(&[]);
        assert_eq!(zip_entry_names(&z).unwrap(), Vec::<String>::new());
    }
}

//! `IPackageManager.requestPackageChecksums` (`PackageManager.requestChecksums`): `ApkChecksums.getRequiredApkChecksums` for the whole-file
//! digests and the fs-verity Merkle root, computed from the APK files of the package and handed to the caller's `IOnChecksumsReadyListener`
//! from a worker thread (the real service runs `ApkChecksums.getChecksums` on its background executor).
//!
//! `Checksum.TYPE_*` bits: `WHOLE_MERKLE_ROOT_4K_SHA256` 1, `WHOLE_MD5` 2, `WHOLE_SHA1` 4, `WHOLE_SHA256` 8, `WHOLE_SHA512` 16,
//! `PARTIAL_MERKLE_ROOT_1M_SHA256` 32, `PARTIAL_MERKLE_ROOT_1M_SHA512` 64. Not computed (documented limit): the two partial Merkle roots (the
//! APK Signature Scheme v2 content digests: `ApkChecksums.calculatePartialChecksumsIfRequested`), and the checksums an installer supplies
//! (`optional` types, the installer-provided ones: this rig has no installer that ships any). Asking for a partial root answers the other
//! requested types and leaves that one out, which `ApkChecksums` also does when it cannot calculate a type.

use std::io::Read;

use rbbinder::{Parcel, SpIBinder, FLAG_ONEWAY};
use sha2::Digest;

pub const TYPE_WHOLE_MERKLE_ROOT_4K_SHA256: i32 = 1;
pub const TYPE_WHOLE_MD5: i32 = 2;
pub const TYPE_WHOLE_SHA1: i32 = 4;
pub const TYPE_WHOLE_SHA256: i32 = 8;
pub const TYPE_WHOLE_SHA512: i32 = 16;

const BLOCK: usize = 4096;

/// One `ApkChecksum`: (split name, type, value).
pub type Checksum = (Option<String>, i32, Vec<u8>);

/// The fs-verity digest of a file: `ApkChecksums.verityHashForFile(file, VerityBuilder.generateFsVerityRootHash(file))`.
pub fn fsverity_digest(mut r: impl Read, len: u64) -> std::io::Result<Vec<u8>> {
    let root = merkle_root(&mut r, len)?;
    let mut d = Vec::with_capacity(256);
    d.extend_from_slice(&[1, 1, 12, 0]); // version, SHA256, log2(4096), salt size
    d.extend_from_slice(&0u32.to_le_bytes());
    d.extend_from_slice(&len.to_le_bytes());
    d.extend_from_slice(&root);
    d.resize(256, 0); // root hash padding, salt, reserved
    Ok(sha2::Sha256::digest(&d).to_vec())
}

/// The root of the 4 KiB SHA-256 Merkle tree (no salt) of the first `len` bytes of `r`: the data blocks are hashed (the last one zero padded),
/// the hashes are packed 128 to a block, and so on until one block is left, whose hash is the root. A file of at most one block is
/// its own tree (root = hash of the padded block); an empty file has the all-zero root.
pub fn merkle_root(r: &mut impl Read, len: u64) -> std::io::Result<[u8; 32]> {
    if len == 0 {
        return Ok([0u8; 32]);
    }
    let mut hashes: Vec<[u8; 32]> = vec![];
    let mut left = len;
    let mut buf = vec![0u8; BLOCK];
    while left > 0 {
        let n = left.min(BLOCK as u64) as usize;
        r.read_exact(&mut buf[..n])?;
        buf[n..].fill(0);
        hashes.push(sha2::Sha256::digest(&buf).into());
        left -= n as u64;
    }
    if hashes.len() == 1 {
        return Ok(hashes[0]);
    }
    loop {
        let blocks: Vec<[u8; BLOCK]> = hashes
            .chunks(BLOCK / 32)
            .map(|c| {
                let mut b = [0u8; BLOCK];
                for (i, h) in c.iter().enumerate() {
                    b[i * 32..i * 32 + 32].copy_from_slice(h);
                }
                b
            })
            .collect();
        hashes = blocks.iter().map(|b| sha2::Sha256::digest(b).into()).collect();
        if blocks.len() == 1 {
            return Ok(hashes[0]);
        }
    }
}

fn whole<D: Digest + Default>(mut r: impl Read) -> std::io::Result<Vec<u8>> {
    let mut d = D::default();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = r.read(&mut buf)?;
        if n == 0 {
            return Ok(d.finalize().to_vec());
        }
        d.update(&buf[..n]);
    }
}

/// The checksums of `types` (a `TYPE_*` mask) for one file, in the order `ApkChecksums.getRequiredApkChecksums` adds them.
pub fn file_checksums(split: Option<&str>, path: &str, types: i32) -> Vec<Checksum> {
    let mut out = vec![];
    let open = || std::fs::File::open(path);
    let len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let mut push = |t: i32, v: std::io::Result<Vec<u8>>| match v {
        Ok(v) => out.push((split.map(str::to_string), t, v)),
        Err(e) => eprintln!("rbsvc-pm: checksums: {path}: type {t}: {e}"),
    };
    if types & TYPE_WHOLE_MERKLE_ROOT_4K_SHA256 != 0 {
        push(TYPE_WHOLE_MERKLE_ROOT_4K_SHA256, open().and_then(|f| fsverity_digest(f, len)));
    }
    if types & TYPE_WHOLE_MD5 != 0 {
        push(TYPE_WHOLE_MD5, open().and_then(whole::<md5::Md5>));
    }
    if types & TYPE_WHOLE_SHA1 != 0 {
        push(TYPE_WHOLE_SHA1, open().and_then(whole::<sha1::Sha1>));
    }
    if types & TYPE_WHOLE_SHA256 != 0 {
        push(TYPE_WHOLE_SHA256, open().and_then(whole::<sha2::Sha256>));
    }
    if types & TYPE_WHOLE_SHA512 != 0 {
        push(TYPE_WHOLE_SHA512, open().and_then(whole::<sha2::Sha512>));
    }
    out
}

/// `ApkChecksum.writeToParcel` inside a typed list element: flags (bit 0: split name), the split name, the typed `Checksum` (type, value).
pub fn write_apk_checksum(p: &mut Parcel, c: &Checksum) {
    p.write_i32(1); // list element marker
    p.write_i8(if c.0.is_some() { 0x1 } else { 0 });
    if let Some(s) = &c.0 {
        p.write_string16(Some(s));
    }
    p.write_i32(1); // writeTypedObject(mChecksum)
    p.write_i32(c.1);
    p.write_byte_array(Some(&c.2));
}

/// `IOnChecksumsReadyListener.onChecksumsReady(List<ApkChecksum>)` (oneway, code 1).
pub fn send_checksums(listener: &SpIBinder, list: &[Checksum]) {
    let mut p = Parcel::new();
    p.write_interface_token("android.content.pm.IOnChecksumsReadyListener");
    p.write_i32(list.len() as i32);
    for c in list {
        write_apk_checksum(&mut p, c);
    }
    let _ = listener.transact(1, &p, FLAG_ONEWAY);
}

/// Checksums of `files` ((split name, path): the base APK first) for the mask `required` (the `optional` types are installer-provided ones).
pub fn checksums_of(files: &[(Option<String>, String)], required: i32) -> Vec<Checksum> {
    files.iter().flat_map(|(split, path)| file_checksums(split.as_deref(), path, required)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    #[test]
    fn whole_file_digests_are_the_standard_ones() {
        let c = |d: Vec<u8>| hex(&d);
        assert_eq!(c(whole::<md5::Md5>(&b"abc"[..]).unwrap()), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(c(whole::<sha1::Sha1>(&b"abc"[..]).unwrap()), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(c(whole::<sha2::Sha256>(&b"abc"[..]).unwrap()), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    #[test]
    fn merkle_tree_of_one_block_is_the_hash_of_the_padded_block_and_two_levels_hash_the_hash_blocks() {
        // one (short) block: sha256 of the data zero padded to 4096
        let mut padded = vec![0u8; 4096];
        padded[..3].copy_from_slice(b"abc");
        let expect: [u8; 32] = sha2::Sha256::digest(&padded).into();
        assert_eq!(merkle_root(&mut &b"abc"[..], 3).unwrap(), expect);
        // two blocks: the root is the hash of the one hash block holding the two leaf hashes
        let data = vec![7u8; 4096 + 10];
        let h0: [u8; 32] = sha2::Sha256::digest(&data[..4096]).into();
        let mut last = vec![0u8; 4096];
        last[..10].fill(7);
        let h1: [u8; 32] = sha2::Sha256::digest(&last).into();
        let mut block = vec![0u8; 4096];
        block[..32].copy_from_slice(&h0);
        block[32..64].copy_from_slice(&h1);
        let expect: [u8; 32] = sha2::Sha256::digest(&block).into();
        assert_eq!(merkle_root(&mut &data[..], data.len() as u64).unwrap(), expect);
        // 129 blocks need a second level (128 hashes fit in one block)
        let big = vec![1u8; 4096 * 129];
        let root = merkle_root(&mut &big[..], big.len() as u64).unwrap();
        assert_eq!(root.len(), 32);
        assert_ne!(root, expect);
        assert_eq!(merkle_root(&mut &b""[..], 0).unwrap(), [0u8; 32]);
    }

    #[test]
    fn fsverity_digest_hashes_the_256_byte_descriptor() {
        let d = fsverity_digest(&b"abc"[..], 3).unwrap();
        let mut desc = vec![1u8, 1, 12, 0, 0, 0, 0, 0, 3, 0, 0, 0, 0, 0, 0, 0];
        let mut padded = vec![0u8; 4096];
        padded[..3].copy_from_slice(b"abc");
        desc.extend_from_slice(&sha2::Sha256::digest(&padded));
        desc.resize(256, 0);
        assert_eq!(d, sha2::Sha256::digest(&desc).to_vec());
    }

    #[test]
    fn the_listener_parcel_is_a_typed_list_of_apk_checksums() {
        let mut p = Parcel::new();
        write_apk_checksum(&mut p, &(Some("config.en".into()), 8, vec![1, 2, 3]));
        write_apk_checksum(&mut p, &(None, 2, vec![9]));
        p.set_data_position(0).unwrap();
        assert_eq!(p.read_i32().unwrap(), 1);
        assert_eq!(p.read_i32().unwrap(), 1); // flags
        assert_eq!(p.read_string16().unwrap().unwrap(), "config.en");
        assert_eq!((p.read_i32().unwrap(), p.read_i32().unwrap()), (1, 8));
        assert_eq!(p.read_byte_array().unwrap().unwrap(), vec![1, 2, 3]);
        assert_eq!((p.read_i32().unwrap(), p.read_i32().unwrap()), (1, 0)); // second element: no split name
        assert_eq!((p.read_i32().unwrap(), p.read_i32().unwrap()), (1, 2));
        assert_eq!(p.read_byte_array().unwrap().unwrap(), vec![9]);
        assert_eq!(p.data_avail(), 0);
    }

    #[test]
    fn checksums_of_a_real_file_follow_the_requested_mask() {
        let dir = std::env::var("TMPDIR").unwrap_or_else(|_| ".".into());
        let path = format!("{dir}/rbsvc-pm-checksums-{}.bin", std::process::id());
        std::fs::write(&path, b"abc").unwrap();
        let got = file_checksums(None, &path, TYPE_WHOLE_SHA256 | TYPE_WHOLE_MD5 | 32);
        let _ = std::fs::remove_file(&path);
        // md5 then sha256 (the order of `getRequiredApkChecksums`); the partial Merkle root (32) is not computed
        assert_eq!(got.iter().map(|c| c.1).collect::<Vec<_>>(), vec![TYPE_WHOLE_MD5, TYPE_WHOLE_SHA256]);
    }
}

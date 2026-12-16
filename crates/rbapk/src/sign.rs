//! APK signatures: v1 (JAR), v2, v3 and v3.1 (APK Signing Block).
//!
//! [`signatures`] extracts the signer certificates of every scheme present and verifies
//! them the way `apksigner`/`ApkSignatureVerifier` do:
//!
//! * v2/v3/v3.1: chunked SHA-256/SHA-512 digest of the APK contents (1 MiB chunks, see
//!   `ApkSigningBlockUtils.computeContentDigests`), compared with the digests in the
//!   signed data, and the signed data's signatures verified with the signer's public key
//!   (RSA PKCS#1 v1.5, RSA-PSS, ECDSA P-256/P-384). The v3 proof-of-rotation chain is
//!   verified too.
//! * v1: `MANIFEST.MF` entry digests against the real entries, `.SF` digests against
//!   `MANIFEST.MF`, and the PKCS#7 signature over the `.SF` file.
//!
//! Not verified: DSA signatures and the "verity" algorithms (0x0421/0x0423/0x0425) are
//! parsed but skipped (a signer whose only signatures are such is reported unverified);
//! certificate chains/validity periods are not evaluated (Android does not either);
//! the source stamp and the v4 `.idsig` are ignored.

use crate::apk::Apk;
use crate::crypto::{Hash, Hasher, ecdsa_verify, rsa_pkcs1_verify, rsa_pss_verify, sha256};
use crate::der::{self, PublicKey, oid};
use crate::error::{Error, Rd, Result, hex};
use crate::zip::{ZipArchive, read_exact_at, read_vec_at};
use std::collections::HashMap;
use std::io::Read;

pub const V2_BLOCK_ID: u32 = 0x7109871a;
pub const V3_BLOCK_ID: u32 = 0xf05368c0;
pub const V31_BLOCK_ID: u32 = 0x1b93ad61;
const PROOF_OF_ROTATION_ATTR_ID: u32 = 0x3ba06f8c;
const SIG_BLOCK_MAGIC: &[u8; 16] = b"APK Sig Block 42";
const CHUNK: u64 = 1 << 20;
const MAX_BLOCK: u64 = 64 << 20;

fn serr(m: String) -> Error {
    Error::Signature(m)
}
fn e(m: impl Into<String>) -> Error {
    Error::Signature(m.into())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Scheme {
    V1,
    V2,
    V3,
    V31,
}

impl std::fmt::Display for Scheme {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Scheme::V1 => "v1",
            Scheme::V2 => "v2",
            Scheme::V3 => "v3",
            Scheme::V31 => "v3.1",
        })
    }
}

#[derive(Debug, Clone, Default)]
pub struct SignerResult {
    /// Certificate chain (DER), signer certificate first.
    pub certs: Vec<Vec<u8>>,
    pub min_sdk: Option<u32>,
    pub max_sdk: Option<u32>,
    /// v3 proof-of-rotation certificates, oldest first (the last is the signer).
    pub lineage: Vec<Vec<u8>>,
    /// `SigningCertificateLineage` capability flags of each lineage node (parallel to `lineage`).
    pub lineage_flags: Vec<u32>,
    /// Signature algorithm ids present (v2/v3).
    pub signature_algorithms: Vec<u32>,
    /// Content digests recorded in the signed data: (algorithm id, digest).
    pub digests: Vec<(u32, Vec<u8>)>,
    pub verified: bool,
    pub errors: Vec<String>,
}

impl SignerResult {
    pub fn cert_sha256_hex(&self) -> Vec<String> {
        self.certs.iter().map(|c| hex(&sha256(c))).collect()
    }
}

#[derive(Debug, Clone)]
pub struct SchemeResult {
    pub scheme: Scheme,
    pub signers: Vec<SignerResult>,
    pub verified: bool,
    pub errors: Vec<String>,
    /// Non-fatal remarks (an unverifiable extra signature algorithm was skipped...).
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct SigningInfo {
    /// Schemes present in the APK.
    pub schemes: Vec<Scheme>,
    /// Signer certificate chains (DER, signer cert first) of the newest scheme present.
    pub signers: Vec<Vec<Vec<u8>>>,
    /// Everything present verified, and signers are consistent across schemes.
    pub verified: bool,
    pub errors: Vec<String>,
    /// Non-fatal remarks collected from the schemes.
    pub notes: Vec<String>,
    /// Per-scheme details.
    pub results: Vec<SchemeResult>,
}

impl SigningInfo {
    pub fn scheme(&self, s: Scheme) -> Option<&SchemeResult> {
        self.results.iter().find(|r| r.scheme == s)
    }
    /// SHA-256 of each signer's leaf certificate, lowercase hex (the usual "certificate
    /// fingerprint" / `apksigner` digest).
    pub fn signer_cert_sha256(&self) -> Vec<String> {
        self.signers
            .iter()
            .filter_map(|c| c.first())
            .map(|c| hex(&sha256(c)))
            .collect()
    }
    /// `android.content.pm.Signature.toCharsString()` of each signer's leaf certificate.
    pub fn signature_chars(&self) -> Vec<String> {
        self.signers
            .iter()
            .filter_map(|c| c.first())
            .map(|c| hex(c))
            .collect()
    }
}

// ---------------------------------------------------------------------------------------
// length-prefixed buffers

struct Lp<'a> {
    d: &'a [u8],
    pos: usize,
}

impl<'a> Lp<'a> {
    fn new(d: &'a [u8]) -> Self {
        Lp { d, pos: 0 }
    }
    fn remaining(&self) -> usize {
        self.d.len() - self.pos
    }
    fn u32(&mut self) -> Result<u32> {
        let v = Rd::new(self.d, serr).u32(self.pos)?;
        self.pos += 4;
        Ok(v)
    }
    fn slice(&mut self) -> Result<&'a [u8]> {
        let n = self.u32()? as usize;
        let s = Rd::new(self.d, serr).slice(self.pos, n)?;
        self.pos += n;
        Ok(s)
    }
    fn rest(&mut self) -> &'a [u8] {
        let s = &self.d[self.pos..];
        self.pos = self.d.len();
        s
    }
}

// ---------------------------------------------------------------------------------------
// signing block location

struct SigBlock {
    /// Offset of the block's first byte (the leading size field).
    start: u64,
    pairs: Vec<(u32, Vec<u8>)>,
}

fn find_block(zip: &ZipArchive) -> Result<Option<SigBlock>> {
    let l = zip.layout();
    if l.cd_offset < 32 {
        return Ok(None);
    }
    let src = &**zip.source();
    let mut tail = [0u8; 24];
    read_exact_at(src, l.cd_offset - 24, &mut tail)?;
    if &tail[8..] != SIG_BLOCK_MAGIC {
        return Ok(None);
    }
    let size = u64::from_le_bytes(tail[..8].try_into().unwrap());
    if size < 24 || size > MAX_BLOCK || size + 8 > l.cd_offset {
        return Err(e(format!("bad APK Signing Block size {size}")));
    }
    let start = l.cd_offset - size - 8;
    let mut first = [0u8; 8];
    read_exact_at(src, start, &mut first)?;
    if u64::from_le_bytes(first) != size {
        return Err(e("APK Signing Block sizes in header and footer differ"));
    }
    // pairs: from start+8 up to cd_offset-24
    let data = read_vec_at(src, start + 8, size - 24)?;
    let r = Rd::new(&data, serr);
    let mut pos = 0usize;
    let mut pairs = Vec::new();
    while pos < data.len() {
        if data.len() - pos < 12 {
            return Err(e("truncated pair in APK Signing Block"));
        }
        let len = r.u64(pos)? as usize;
        if len < 4 || len > data.len() - pos - 8 {
            return Err(e(format!("bad pair length {len} in APK Signing Block")));
        }
        let id = r.u32(pos + 8)?;
        pairs.push((id, data[pos + 12..pos + 8 + len].to_vec()));
        pos += 8 + len;
    }
    Ok(Some(SigBlock { start, pairs }))
}

// ---------------------------------------------------------------------------------------
// content digests

struct ContentDigests<'a> {
    zip: &'a ZipArchive,
    block_start: u64,
    cache: HashMap<u8, std::result::Result<Vec<u8>, String>>,
}

impl<'a> ContentDigests<'a> {
    fn get(&mut self, h: Hash) -> std::result::Result<Vec<u8>, String> {
        let key = h.len() as u8;
        if let Some(r) = self.cache.get(&key) {
            return r.clone();
        }
        let r = compute_content_digest(self.zip, self.block_start, h).map_err(|x| x.to_string());
        self.cache.insert(key, r.clone());
        r
    }
}

/// `ApkSigningBlockUtils.computeContentDigests` for one algorithm.
fn compute_content_digest(zip: &ZipArchive, block_start: u64, h: Hash) -> Result<Vec<u8>> {
    let l = zip.layout();
    let src = &**zip.source();
    let mut chunk_digests: Vec<u8> = Vec::new();
    let mut count: u32 = 0;
    let mut buf = vec![0u8; CHUNK as usize];
    let mut section = |start: u64, end: u64, patch: Option<(usize, [u8; 4])>| -> Result<()> {
        let mut pos = start;
        while pos < end {
            let n = (end - pos).min(CHUNK) as usize;
            read_exact_at(src, pos, &mut buf[..n])?;
            if let Some((off, val)) = patch {
                // the patched field lies in the first (and only) chunk of the EOCD section
                if pos == start && off + 4 <= n {
                    buf[off..off + 4].copy_from_slice(&val);
                }
            }
            let mut hs = Hasher::new(h);
            hs.update(&[0xa5]);
            hs.update(&(n as u32).to_le_bytes());
            hs.update(&buf[..n]);
            chunk_digests.extend_from_slice(&hs.finish());
            count = count.checked_add(1).ok_or_else(|| e("too many chunks"))?;
            pos += n as u64;
        }
        Ok(())
    };
    section(0, block_start, None)?;
    section(l.cd_offset, l.eocd_offset, None)?;
    // EOCD with the central directory offset pointing at the start of the signing block
    section(
        l.eocd_offset,
        l.file_len,
        Some((16, (block_start as u32).to_le_bytes())),
    )?;
    let mut top = Hasher::new(h);
    top.update(&[0x5a]);
    top.update(&count.to_le_bytes());
    top.update(&chunk_digests);
    Ok(top.finish())
}

// ---------------------------------------------------------------------------------------
// signature algorithms

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    RsaPss,
    RsaPkcs1,
    Ecdsa,
    Dsa,
    Verity,
}

#[derive(Clone, Copy, Debug)]
struct Alg {
    kind: Kind,
    hash: Hash,
    /// Hash used for the whole-APK content digest.
    content: Hash,
}

fn alg_info(id: u32) -> Option<Alg> {
    Some(match id {
        0x0101 => Alg {
            kind: Kind::RsaPss,
            hash: Hash::Sha256,
            content: Hash::Sha256,
        },
        0x0102 => Alg {
            kind: Kind::RsaPss,
            hash: Hash::Sha512,
            content: Hash::Sha512,
        },
        0x0103 => Alg {
            kind: Kind::RsaPkcs1,
            hash: Hash::Sha256,
            content: Hash::Sha256,
        },
        0x0104 => Alg {
            kind: Kind::RsaPkcs1,
            hash: Hash::Sha512,
            content: Hash::Sha512,
        },
        0x0201 => Alg {
            kind: Kind::Ecdsa,
            hash: Hash::Sha256,
            content: Hash::Sha256,
        },
        0x0202 => Alg {
            kind: Kind::Ecdsa,
            hash: Hash::Sha512,
            content: Hash::Sha512,
        },
        0x0301 => Alg {
            kind: Kind::Dsa,
            hash: Hash::Sha256,
            content: Hash::Sha256,
        },
        0x0421 | 0x0423 | 0x0425 => Alg {
            kind: Kind::Verity,
            hash: Hash::Sha256,
            content: Hash::Sha256,
        },
        _ => return None,
    })
}

fn verify_with(
    alg: Alg,
    key: &PublicKey,
    data: &[u8],
    sig: &[u8],
) -> std::result::Result<(), String> {
    let ok = match (alg.kind, key) {
        (Kind::RsaPss, PublicKey::Rsa { n, e }) => {
            rsa_pss_verify(n, e, alg.hash, alg.hash.len(), data, sig)
        }
        (Kind::RsaPkcs1, PublicKey::Rsa { n, e }) => rsa_pkcs1_verify(n, e, alg.hash, data, sig),
        (Kind::Ecdsa, k @ (PublicKey::EcP256(_) | PublicKey::EcP384(_))) => {
            ecdsa_verify(k, alg.hash, data, sig)
        }
        (k, key) => return Err(format!("algorithm {k:?} does not match key type {key:?}")),
    };
    if ok {
        Ok(())
    } else {
        Err("signature did not verify".into())
    }
}

// ---------------------------------------------------------------------------------------
// v2 / v3 / v3.1

fn parse_lineage(buf: &[u8], errors: &mut Vec<String>, verify: bool) -> (Vec<Vec<u8>>, Vec<u32>) {
    // version u32 then levels (see ApkSigningBlockUtils.verifyProofOfRotationStruct)
    let mut out: Vec<Vec<u8>> = Vec::new();
    let mut flags_out: Vec<u32> = Vec::new();
    let r = (|| -> Result<()> {
        let mut p = Lp::new(buf);
        p.u32()?;
        let mut last: Option<(Vec<u8>, u32)> = None;
        while p.remaining() > 0 {
            let level = p.slice()?;
            let mut lv = Lp::new(level);
            let signed = lv.slice()?;
            let flags = lv.u32()?;
            let sig_alg = lv.u32()?;
            let signature = lv.slice()?;
            if let (true, Some((prev_cert, prev_alg))) = (verify, &last) {
                let alg = alg_info(*prev_alg)
                    .ok_or_else(|| e(format!("unknown lineage algorithm 0x{prev_alg:x}")))?;
                let key = der::parse_spki(&der::parse_certificate(prev_cert)?.spki)?;
                verify_with(alg, &key, signed, signature)
                    .map_err(|m| e(format!("proof-of-rotation level {}: {m}", out.len() + 1)))?;
            }
            let mut sd = Lp::new(signed);
            let cert = sd.slice()?.to_vec();
            let signed_alg = sd.u32()?;
            if let Some((_, prev_alg)) = &last {
                if *prev_alg != signed_alg {
                    return Err(e("signing algorithm mismatch in proof-of-rotation"));
                }
            }
            out.push(cert.clone());
            flags_out.push(flags);
            last = Some((cert, sig_alg));
        }
        Ok(())
    })();
    if let Err(x) = r {
        errors.push(format!("proof-of-rotation: {x}"));
    }
    (out, flags_out)
}

fn verify_signer(
    scheme: Scheme,
    blob: &[u8],
    digests: &mut ContentDigests,
    sig_results: &mut Vec<String>,
) -> Result<SignerResult> {
    let v3 = scheme != Scheme::V2;
    let mut s = SignerResult::default();
    let mut p = Lp::new(blob);
    let signed_data = p.slice()?;
    let (outer_min, outer_max) = if v3 {
        (Some(p.u32()?), Some(p.u32()?))
    } else {
        (None, None)
    };
    let signatures = p.slice()?;
    let public_key = p.slice()?;

    // signatures
    let mut sigs: Vec<(u32, &[u8])> = Vec::new();
    let mut sp = Lp::new(signatures);
    while sp.remaining() > 0 {
        let rec = sp.slice()?;
        let mut rp = Lp::new(rec);
        let id = rp.u32()?;
        sigs.push((id, rp.slice()?));
    }
    if sigs.is_empty() {
        return Err(e("no signatures"));
    }
    s.signature_algorithms = sigs.iter().map(|x| x.0).collect();

    // signed data
    let mut sd = Lp::new(signed_data);
    let digests_buf = sd.slice()?;
    let certs_buf = sd.slice()?;
    let (signed_min, signed_max) = if v3 {
        (Some(sd.u32()?), Some(sd.u32()?))
    } else {
        (None, None)
    };
    let attrs = sd.slice()?;
    let _ = sd.rest();
    if v3 {
        if signed_min != outer_min || signed_max != outer_max {
            return Err(e(
                "min/max SDK version mismatch between signed and unsigned parts of v3 signer",
            ));
        }
        s.min_sdk = outer_min;
        s.max_sdk = outer_max;
    }
    let mut dp = Lp::new(digests_buf);
    while dp.remaining() > 0 {
        let rec = dp.slice()?;
        let mut rp = Lp::new(rec);
        let id = rp.u32()?;
        s.digests.push((id, rp.slice()?.to_vec()));
    }
    let mut cp = Lp::new(certs_buf);
    while cp.remaining() > 0 {
        s.certs.push(cp.slice()?.to_vec());
    }
    if s.certs.is_empty() {
        return Err(e("no certificates listed"));
    }
    // attributes
    let mut ap = Lp::new(attrs);
    while ap.remaining() > 0 {
        let a = ap.slice()?;
        let mut q = Lp::new(a);
        let id = q.u32()?;
        if id == PROOF_OF_ROTATION_ATTR_ID && v3 {
            (s.lineage, s.lineage_flags) = parse_lineage(q.rest(), &mut s.errors, true);
            if let Some(last) = s.lineage.last() {
                if last != &s.certs[0] {
                    s.errors.push("terminal certificate of proof-of-rotation does not match the signing certificate".into());
                }
            }
        }
    }
    // public key must be the leaf certificate's
    let cert = der::parse_certificate(&s.certs[0])?;
    if cert.spki != public_key {
        return Err(e(
            "public key mismatch between certificate and signature record",
        ));
    }
    let key = der::parse_spki(public_key)?;
    // algorithm lists of digests and signatures must agree
    let ids_d: Vec<u32> = s.digests.iter().map(|d| d.0).collect();
    if ids_d != s.signature_algorithms {
        return Err(e(
            "signature algorithms differ between digests and signatures records",
        ));
    }
    // verify every signature we can, and its content digest
    let mut verified_any = false;
    for (id, sig) in &sigs {
        let Some(alg) = alg_info(*id) else {
            sig_results.push(format!("unknown signature algorithm 0x{id:04x} ignored"));
            continue;
        };
        if matches!(alg.kind, Kind::Dsa | Kind::Verity) {
            sig_results.push(format!(
                "signature algorithm 0x{id:04x} ({:?}) not verified by this crate",
                alg.kind
            ));
            continue;
        }
        verify_with(alg, &key, signed_data, sig)
            .map_err(|m| e(format!("algorithm 0x{id:04x}: {m}")))?;
        let want = digests.get(alg.content).map_err(e)?;
        let have = s
            .digests
            .iter()
            .find(|d| d.0 == *id)
            .map(|d| d.1.as_slice())
            .unwrap_or(&[]);
        if want != have {
            return Err(e(format!(
                "content digest for algorithm 0x{id:04x} does not match the APK contents"
            )));
        }
        verified_any = true;
    }
    if !verified_any {
        return Err(e("no signature with a supported algorithm"));
    }
    s.verified = s.errors.is_empty();
    Ok(s)
}

fn verify_block_scheme(scheme: Scheme, value: &[u8], digests: &mut ContentDigests) -> SchemeResult {
    let mut res = SchemeResult {
        scheme,
        signers: vec![],
        verified: false,
        errors: vec![],
        notes: vec![],
    };
    let r = (|| -> Result<()> {
        let mut p = Lp::new(value);
        let signers = p.slice()?;
        let mut sp = Lp::new(signers);
        while sp.remaining() > 0 {
            let blob = sp.slice()?;
            let mut notes = Vec::new();
            match verify_signer(scheme, blob, digests, &mut notes) {
                Ok(s) => res.signers.push(s),
                Err(x) => {
                    // keep whatever certs we can read so callers still see the signer
                    let mut s = SignerResult::default();
                    s.errors.push(x.to_string());
                    if let Ok(partial) = partial_certs(scheme, blob) {
                        s.certs = partial;
                    }
                    res.errors.push(x.to_string());
                    res.signers.push(s);
                }
            }
            res.notes.extend(notes);
        }
        if res.signers.is_empty() {
            return Err(e("no signers"));
        }
        Ok(())
    })();
    if let Err(x) = r {
        res.errors.push(x.to_string());
    }
    res.verified = !res.signers.is_empty() && res.signers.iter().all(|s| s.verified);
    res
}

/// Best-effort certificate extraction without verifying anything.
fn partial_certs(scheme: Scheme, blob: &[u8]) -> Result<Vec<Vec<u8>>> {
    let mut p = Lp::new(blob);
    let signed = p.slice()?;
    let _ = scheme;
    let mut sd = Lp::new(signed);
    sd.slice()?;
    let certs = sd.slice()?;
    let mut cp = Lp::new(certs);
    let mut out = vec![];
    while cp.remaining() > 0 {
        out.push(cp.slice()?.to_vec());
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------
// v1 (JAR)

struct JarSection {
    attrs: Vec<(String, String)>,
    /// Byte range of the section in the file, including its terminating blank line.
    raw: std::ops::Range<usize>,
}

impl JarSection {
    fn get(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

fn parse_jar_sections(d: &[u8]) -> Vec<JarSection> {
    let mut out = Vec::new();
    let mut attrs: Vec<(String, String)> = Vec::new();
    let mut sec_start = 0usize;
    let mut pos = 0usize;
    while pos < d.len() {
        let ls = pos;
        let mut le = pos;
        while le < d.len() && d[le] != b'\n' && d[le] != b'\r' {
            le += 1;
        }
        let mut next = le;
        if next < d.len() {
            if d[next] == b'\r' && next + 1 < d.len() && d[next + 1] == b'\n' {
                next += 2;
            } else {
                next += 1;
            }
        }
        let line = &d[ls..le];
        if line.is_empty() {
            if !attrs.is_empty() {
                out.push(JarSection {
                    attrs: std::mem::take(&mut attrs),
                    raw: sec_start..next,
                });
            }
            sec_start = next;
        } else if line[0] == b' ' {
            if let Some(last) = attrs.last_mut() {
                last.1.push_str(&String::from_utf8_lossy(&line[1..]));
            }
        } else {
            let s = String::from_utf8_lossy(line).into_owned();
            if let Some((n, v)) = s.split_once(':') {
                attrs.push((n.trim().to_string(), v.trim_start().to_string()));
            }
        }
        pos = next;
    }
    if !attrs.is_empty() {
        out.push(JarSection {
            attrs,
            raw: sec_start..d.len(),
        });
    }
    out
}

fn b64(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' | b' ' | b'\r' | b'\n' => continue,
            _ => return None,
        } as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// The strongest digest attribute `<ALG><suffix>` present in a section.
fn best_digest(
    sec: &JarSection,
    suffix: &str,
) -> Option<std::result::Result<(Hash, Vec<u8>), String>> {
    const ALGS: &[(&str, Hash)] = &[
        ("SHA-512", Hash::Sha512),
        ("SHA512", Hash::Sha512),
        ("SHA-384", Hash::Sha384),
        ("SHA384", Hash::Sha384),
        ("SHA-256", Hash::Sha256),
        ("SHA256", Hash::Sha256),
        ("SHA1", Hash::Sha1),
        ("SHA-1", Hash::Sha1),
    ];
    for (name, h) in ALGS {
        if let Some(v) = sec.get(&format!("{name}{suffix}")) {
            return Some(
                b64(v)
                    .map(|d| (*h, d))
                    .ok_or_else(|| format!("bad base64 in {name}{suffix}")),
            );
        }
    }
    if sec.get(&format!("MD5{suffix}")).is_some() {
        return Some(Err(format!("unsupported digest algorithm MD5{suffix}")));
    }
    None
}

fn is_sig_file(name: &str) -> bool {
    let up = name.to_ascii_uppercase();
    let Some(rest) = up.strip_prefix("META-INF/") else {
        return false;
    };
    if rest.contains('/') {
        return false;
    }
    rest == "MANIFEST.MF"
        || rest.starts_with("SIG-")
        || rest.ends_with(".SF")
        || rest.ends_with(".RSA")
        || rest.ends_with(".DSA")
        || rest.ends_with(".EC")
}

fn chain_certs(certs: &[Vec<u8>], leaf_idx: usize) -> Vec<Vec<u8>> {
    let parsed: Vec<Option<der::Certificate>> = certs
        .iter()
        .map(|c| der::parse_certificate(c).ok())
        .collect();
    let mut chain = vec![certs[leaf_idx].clone()];
    let mut used = vec![false; certs.len()];
    used[leaf_idx] = true;
    let mut cur = leaf_idx;
    for _ in 0..certs.len() {
        let Some(cc) = &parsed[cur] else { break };
        if der::names_equal(&cc.issuer, &cc.subject) {
            break;
        }
        match (0..certs.len()).find(|&i| {
            !used[i]
                && parsed[i]
                    .as_ref()
                    .is_some_and(|p| der::names_equal(&p.subject, &cc.issuer))
        }) {
            Some(i) => {
                used[i] = true;
                chain.push(certs[i].clone());
                cur = i;
            }
            None => break,
        }
    }
    chain
}

fn verify_pkcs7(sf: &[u8], block: &[u8]) -> Result<(Vec<Vec<u8>>, Option<String>)> {
    let p7 = der::parse_pkcs7(block)?;
    let mut leaf = None;
    for (i, c) in p7.certificates.iter().enumerate() {
        if let Ok(pc) = der::parse_certificate(c) {
            if der::names_equal(&pc.issuer, &p7.signer_issuer) && pc.serial == p7.signer_serial {
                leaf = Some(i);
                break;
            }
        }
    }
    let leaf = leaf.ok_or_else(|| e("signer certificate not found in PKCS#7 block"))?;
    let cert = der::parse_certificate(&p7.certificates[leaf])?;
    let key = der::parse_spki(&cert.spki)?;
    let dig = Hash::from_oid(&p7.digest_algorithm).ok_or_else(|| {
        e(format!(
            "unsupported digest algorithm {}",
            p7.digest_algorithm
        ))
    })?;
    let data: Vec<u8> = match &p7.signed_attrs_der {
        Some(attrs) => {
            let md = p7
                .message_digest
                .as_ref()
                .ok_or_else(|| e("signed attributes lack messageDigest"))?;
            if &dig.digest(sf) != md {
                return Err(e("PKCS#7 messageDigest does not match the .SF file"));
            }
            attrs.clone()
        }
        None => sf.to_vec(),
    };
    use oid::*;
    let (kind, hash) = match p7.signature_algorithm.as_str() {
        RSA_ENCRYPTION => (Kind::RsaPkcs1, dig),
        SHA1_RSA => (Kind::RsaPkcs1, Hash::Sha1),
        SHA256_RSA => (Kind::RsaPkcs1, Hash::Sha256),
        SHA384_RSA => (Kind::RsaPkcs1, Hash::Sha384),
        SHA512_RSA => (Kind::RsaPkcs1, Hash::Sha512),
        EC_PUBLIC_KEY => (Kind::Ecdsa, dig),
        ECDSA_SHA1 => (Kind::Ecdsa, Hash::Sha1),
        ECDSA_SHA256 => (Kind::Ecdsa, Hash::Sha256),
        ECDSA_SHA384 => (Kind::Ecdsa, Hash::Sha384),
        ECDSA_SHA512 => (Kind::Ecdsa, Hash::Sha512),
        DSA | DSA_SHA1 | DSA_SHA256 => {
            return Ok((
                chain_certs(&p7.certificates, leaf),
                Some("DSA signature present but not verified by this crate".into()),
            ));
        }
        o => {
            return Err(Error::Unsupported(format!(
                "PKCS#7 signature algorithm {o}"
            )));
        }
    };
    verify_with(
        Alg {
            kind,
            hash,
            content: hash,
        },
        &key,
        &data,
        &p7.signature,
    )
    .map_err(e)?;
    Ok((chain_certs(&p7.certificates, leaf), None))
}

fn verify_v1(apk: &Apk, need_stripping_check: &[Scheme]) -> Option<SchemeResult> {
    let zip = apk.zip();
    let names: Vec<&str> = zip.entries().iter().map(|x| x.name.as_str()).collect();
    let sf_names: Vec<&str> = names
        .iter()
        .copied()
        .filter(|n| {
            let up = n.to_ascii_uppercase();
            up.starts_with("META-INF/")
                && up.ends_with(".SF")
                && !up["META-INF/".len()..].contains('/')
        })
        .collect();
    let mf_name = names
        .iter()
        .copied()
        .find(|n| n.eq_ignore_ascii_case("META-INF/MANIFEST.MF"));
    if sf_names.is_empty() {
        return None;
    }
    let mut res = SchemeResult {
        scheme: Scheme::V1,
        signers: vec![],
        verified: false,
        errors: vec![],
        notes: vec![],
    };
    let Some(mf_name) = mf_name else {
        res.errors.push("META-INF/MANIFEST.MF missing".into());
        return Some(res);
    };
    let manifest = match zip.read_limited(zip.by_name(mf_name).unwrap(), 64 << 20) {
        Ok(m) => m,
        Err(x) => {
            res.errors.push(format!("MANIFEST.MF: {x}"));
            return Some(res);
        }
    };
    let msections = parse_jar_sections(&manifest);
    let main_sec = msections.first();
    let mut entry_sections: HashMap<&str, &JarSection> = HashMap::new();
    for s in msections.iter().skip(1) {
        if let Some(n) = s.get("Name") {
            entry_sections.insert(n, s);
        }
    }
    for sf_name in sf_names {
        let base = &sf_name[..sf_name.len() - 2]; // keeps the dot
        let mut signer = SignerResult::default();
        let mut errs: Vec<String> = Vec::new();
        let sf = match zip.read_limited(zip.by_name(sf_name).unwrap(), 64 << 20) {
            Ok(x) => x,
            Err(x) => {
                signer.errors.push(format!("{sf_name}: {x}"));
                res.signers.push(signer);
                continue;
            }
        };
        // signature block
        let block_name = ["RSA", "DSA", "EC"]
            .iter()
            .flat_map(|ext| {
                [
                    format!("{base}{ext}"),
                    format!("{base}{}", ext.to_lowercase()),
                ]
            })
            .find(|c| zip.contains(c));
        match block_name {
            None => errs.push(format!("no signature block file for {sf_name}")),
            Some(bn) => match zip.read_limited(zip.by_name(&bn).unwrap(), 16 << 20) {
                Err(x) => errs.push(format!("{bn}: {x}")),
                Ok(block) => match verify_pkcs7(&sf, &block) {
                    Ok((chain, note)) => {
                        signer.certs = chain;
                        if let Some(n) = note {
                            res.notes.push(format!("{bn}: {n}"));
                        }
                    }
                    Err(x) => errs.push(format!("{bn}: {x}")),
                },
            },
        }
        // SF against MANIFEST.MF
        let sf_sections = parse_jar_sections(&sf);
        if let Some(sf_main) = sf_sections.first() {
            if let Some(sig_ver) = sf_main.get("Signature-Version") {
                if sig_ver != "1.0" {
                    errs.push(format!("unsupported Signature-Version {sig_ver}"));
                }
            }
            // anti-stripping: the .SF of an APK that also has v2/v3 must say so
            if !need_stripping_check.is_empty() {
                let listed: Vec<&str> = sf_main
                    .get("X-Android-APK-Signed")
                    .map(|v| v.split(',').map(|x| x.trim()).collect())
                    .unwrap_or_default();
                for s in need_stripping_check {
                    let id = match s {
                        Scheme::V2 => "2",
                        Scheme::V3 | Scheme::V31 => "3",
                        Scheme::V1 => continue,
                    };
                    if !listed.contains(&id) {
                        errs.push(format!("APK is signed with v{id} but {sf_name} lacks X-Android-APK-Signed: {id} (downgrade/stripping protection)"));
                    }
                }
            }
            let whole = best_digest(sf_main, "-Digest-Manifest");
            let mut whole_ok = false;
            match whole {
                Some(Ok((h, d))) => {
                    if h.digest(&manifest) == d {
                        whole_ok = true;
                    }
                }
                Some(Err(m)) => errs.push(m),
                None => {}
            }
            if !whole_ok {
                // fall back to main attributes + each entry section
                match (best_digest(sf_main, "-Digest-Manifest-Main-Attributes"), main_sec) {
                    (Some(Ok((h, d))), Some(ms)) => {
                        if h.digest(&manifest[ms.raw.clone()]) != d {
                            errs.push(format!("{sf_name}: main attributes digest of MANIFEST.MF does not match"));
                        }
                    }
                    _ => errs.push(format!("{sf_name}: digest of MANIFEST.MF does not match and no usable main-attributes digest")),
                }
                for s in sf_sections.iter().skip(1) {
                    let Some(name) = s.get("Name") else { continue };
                    let (Some(ms), Some(Ok((h, d)))) =
                        (entry_sections.get(name), best_digest(s, "-Digest"))
                    else {
                        errs.push(format!(
                            "{sf_name}: no usable digest for manifest section {name}"
                        ));
                        continue;
                    };
                    if h.digest(&manifest[ms.raw.clone()]) != d {
                        errs.push(format!(
                            "{sf_name}: digest of manifest section {name} does not match"
                        ));
                    }
                }
            }
        } else {
            errs.push(format!("{sf_name} is empty"));
        }
        signer.errors.extend(errs);
        signer.verified = signer.errors.is_empty() && !signer.certs.is_empty();
        res.signers.push(signer);
    }
    // MANIFEST.MF entry digests against the actual contents
    let mut manifest_errors: Vec<String> = Vec::new();
    for en in zip.entries() {
        if en.is_dir() || is_sig_file(&en.name) {
            continue;
        }
        let Some(sec) = entry_sections.get(en.name.as_str()) else {
            manifest_errors.push(format!(
                "entry {} is not signed (missing from MANIFEST.MF)",
                en.name
            ));
            continue;
        };
        match best_digest(sec, "-Digest") {
            None => manifest_errors.push(format!("entry {}: no digest in MANIFEST.MF", en.name)),
            Some(Err(m)) => manifest_errors.push(format!("entry {}: {m}", en.name)),
            Some(Ok((h, want))) => match zip.reader(en) {
                Err(x) => manifest_errors.push(format!("entry {}: {x}", en.name)),
                Ok(mut r) => {
                    let mut hs = Hasher::new(h);
                    let mut buf = vec![0u8; 64 * 1024];
                    let mut failed = None;
                    loop {
                        match r.read(&mut buf) {
                            Ok(0) => break,
                            Ok(n) => hs.update(&buf[..n]),
                            Err(x) => {
                                failed = Some(x.to_string());
                                break;
                            }
                        }
                    }
                    match failed {
                        Some(m) => manifest_errors.push(format!("entry {}: {m}", en.name)),
                        None => {
                            if hs.finish() != want {
                                manifest_errors.push(format!("entry {}: digest mismatch", en.name));
                            }
                        }
                    }
                }
            },
        }
    }
    for name in entry_sections.keys() {
        if !zip.contains(name) {
            manifest_errors.push(format!("MANIFEST.MF lists {name}, which is not in the APK"));
        }
    }
    manifest_errors.sort();
    manifest_errors.truncate(50);
    res.errors.extend(manifest_errors);
    for s in &res.signers {
        res.errors.extend(s.errors.iter().cloned());
    }
    res.verified =
        !res.signers.is_empty() && res.errors.is_empty() && res.signers.iter().all(|s| s.verified);
    Some(res)
}

// ---------------------------------------------------------------------------------------

/// Signer of a v2/v3/v3.1 block without any verification: certificates, SDK range, lineage.
fn parse_signer_unverified(scheme: Scheme, blob: &[u8]) -> Result<SignerResult> {
    let v3 = scheme != Scheme::V2;
    let mut s = SignerResult::default();
    let mut p = Lp::new(blob);
    let signed_data = p.slice()?;
    let mut sd = Lp::new(signed_data);
    let digests_buf = sd.slice()?;
    let certs_buf = sd.slice()?;
    if v3 {
        s.min_sdk = Some(sd.u32()?);
        s.max_sdk = Some(sd.u32()?);
    }
    let attrs = sd.slice()?;
    let mut dp = Lp::new(digests_buf);
    while dp.remaining() > 0 {
        let rec = dp.slice()?;
        let mut rp = Lp::new(rec);
        let id = rp.u32()?;
        s.signature_algorithms.push(id);
        s.digests.push((id, rp.slice()?.to_vec()));
    }
    let mut cp = Lp::new(certs_buf);
    while cp.remaining() > 0 {
        s.certs.push(cp.slice()?.to_vec());
    }
    if s.certs.is_empty() {
        return Err(e("no certificates listed"));
    }
    let mut ap = Lp::new(attrs);
    while ap.remaining() > 0 {
        let a = ap.slice()?;
        let mut q = Lp::new(a);
        if q.u32()? == PROOF_OF_ROTATION_ATTR_ID && v3 {
            (s.lineage, s.lineage_flags) = parse_lineage(q.rest(), &mut s.errors, false);
        }
    }
    Ok(s)
}

/// Fast, certificates-only variant of [`signatures`]: parses the signer certificates (and v3
/// lineage) of every scheme present **without verifying anything** and without reading the APK
/// contents (only the signing block and the small `META-INF` signature blocks are read). Like
/// Android's boot scan of the (trusted) system partitions, which only collects certificates.
/// `verified` is always false; the certificates are exactly those [`signatures`] reports.
pub fn signatures_unverified(apk: &Apk) -> SigningInfo {
    let zip = apk.zip();
    let mut info = SigningInfo::default();
    let mut results: Vec<SchemeResult> = Vec::new();
    // v1: certificates of the PKCS#7 blocks
    let mut v1 = SchemeResult {
        scheme: Scheme::V1,
        signers: vec![],
        verified: false,
        errors: vec![],
        notes: vec![],
    };
    for en in zip.entries() {
        let up = en.name.to_ascii_uppercase();
        let Some(rest) = up.strip_prefix("META-INF/") else {
            continue;
        };
        if rest.contains('/')
            || !(rest.ends_with(".RSA") || rest.ends_with(".DSA") || rest.ends_with(".EC"))
        {
            continue;
        }
        let Some((base, _)) = en.name.rsplit_once('.') else {
            continue;
        };
        let sf = format!("{base}.SF");
        if !zip
            .entries()
            .iter()
            .any(|x| x.name.eq_ignore_ascii_case(&sf))
        {
            continue;
        }
        let r = zip
            .read_limited(en, 16 << 20)
            .and_then(|b| der::parse_pkcs7(&b))
            .and_then(|p7| {
                let leaf = p7.certificates.iter().position(|c| {
                    der::parse_certificate(c).is_ok_and(|pc| {
                        der::names_equal(&pc.issuer, &p7.signer_issuer)
                            && pc.serial == p7.signer_serial
                    })
                });
                let leaf = leaf.ok_or_else(|| e("signer certificate not found in PKCS#7 block"))?;
                Ok(chain_certs(&p7.certificates, leaf))
            });
        match r {
            Ok(certs) => v1.signers.push(SignerResult {
                certs,
                ..Default::default()
            }),
            Err(x) => v1.errors.push(format!("{}: {x}", en.name)),
        }
    }
    if !v1.signers.is_empty() || !v1.errors.is_empty() {
        results.push(v1);
    }
    match find_block(zip) {
        Ok(Some(block)) => {
            for (id, scheme) in [
                (V2_BLOCK_ID, Scheme::V2),
                (V3_BLOCK_ID, Scheme::V3),
                (V31_BLOCK_ID, Scheme::V31),
            ] {
                let Some((_, v)) = block.pairs.iter().find(|(i, _)| *i == id) else {
                    continue;
                };
                let mut r = SchemeResult {
                    scheme,
                    signers: vec![],
                    verified: false,
                    errors: vec![],
                    notes: vec![],
                };
                let parsed = (|| -> Result<()> {
                    let mut p = Lp::new(v);
                    let signers = p.slice()?;
                    let mut sp = Lp::new(signers);
                    while sp.remaining() > 0 {
                        r.signers
                            .push(parse_signer_unverified(scheme, sp.slice()?)?);
                    }
                    Ok(())
                })();
                if let Err(x) = parsed {
                    r.errors.push(x.to_string());
                }
                results.push(r);
            }
        }
        Ok(None) => {}
        Err(x) => info.errors.push(format!("APK Signing Block: {x}")),
    }
    results.sort_by_key(|r| r.scheme);
    info.schemes = results.iter().map(|r| r.scheme).collect();
    for r in &results {
        for m in &r.errors {
            info.errors.push(format!("{}: {m}", r.scheme));
        }
    }
    if results.is_empty() {
        info.errors
            .push("APK is not signed (no v1, v2, v3 or v3.1 signature found)".into());
    }
    if let Some(newest) = results.last() {
        info.signers = newest
            .signers
            .iter()
            .filter(|s| !s.certs.is_empty())
            .map(|s| s.certs.clone())
            .collect();
    }
    info.notes
        .push("certificates only: nothing was verified".into());
    info.verified = false;
    info.results = results;
    info
}

/// Extract and verify all signatures of an APK.
pub fn signatures(apk: &Apk) -> SigningInfo {
    let zip = apk.zip();
    let mut info = SigningInfo::default();
    let mut results: Vec<SchemeResult> = Vec::new();
    let mut block_schemes: Vec<Scheme> = Vec::new();
    let mut block_errors: Vec<String> = Vec::new();

    match find_block(zip) {
        Ok(Some(block)) => {
            let mut digests = ContentDigests {
                zip,
                block_start: block.start,
                cache: HashMap::new(),
            };
            for (id, scheme) in [
                (V2_BLOCK_ID, Scheme::V2),
                (V3_BLOCK_ID, Scheme::V3),
                (V31_BLOCK_ID, Scheme::V31),
            ] {
                if let Some((_, v)) = block.pairs.iter().find(|(i, _)| *i == id) {
                    block_schemes.push(scheme);
                    results.push(verify_block_scheme(scheme, v, &mut digests));
                }
            }
        }
        Ok(None) => {}
        Err(x) => block_errors.push(format!("APK Signing Block: {x}")),
    }
    if let Some(v1) = verify_v1(apk, &block_schemes) {
        results.insert(0, v1);
    }
    results.sort_by_key(|r| r.scheme);

    info.schemes = results.iter().map(|r| r.scheme).collect();
    info.errors.extend(block_errors);
    if results.is_empty() {
        info.errors
            .push("APK is not signed (no v1, v2, v3 or v3.1 signature found)".into());
    }
    for r in &results {
        for m in &r.errors {
            info.errors.push(format!("{}: {m}", r.scheme));
        }
        for m in &r.notes {
            info.notes.push(format!("{}: {m}", r.scheme));
        }
    }
    // signers of the newest scheme
    if let Some(newest) = results.last() {
        info.signers = newest
            .signers
            .iter()
            .filter(|s| !s.certs.is_empty())
            .map(|s| s.certs.clone())
            .collect();
    }
    // consistency across schemes: same leaf certs, or related by a rotation lineage
    let mut consistent = true;
    for pair in results.windows(2) {
        let leaf = |r: &SchemeResult| -> Vec<Vec<u8>> {
            let mut v: Vec<Vec<u8>> = r
                .signers
                .iter()
                .filter_map(|s| s.certs.first().cloned())
                .collect();
            v.sort();
            v
        };
        let (a, b) = (&pair[0], &pair[1]);
        let (la, lb) = (leaf(a), leaf(b));
        if la != lb {
            let related = b
                .signers
                .iter()
                .any(|s| la.iter().any(|c| s.lineage.contains(c)))
                || a.signers
                    .iter()
                    .any(|s| lb.iter().any(|c| s.lineage.contains(c)));
            if !related {
                consistent = false;
                info.errors
                    .push(format!("signers of {} and {} differ", a.scheme, b.scheme));
            }
        }
    }
    info.verified = !results.is_empty()
        && results.iter().all(|r| r.verified)
        && consistent
        && info.errors.is_empty();
    info.results = results;
    info
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jar_sections() {
        let mf = b"Manifest-Version: 1.0\r\nCreated-By: x\r\n\r\nName: a/b.txt\r\nSHA-256-Digest: AAAA\r\n\r\nName: long\r\n name\r\nSHA1-Digest: BBBB\r\n\r\n";
        let s = parse_jar_sections(mf);
        assert_eq!(s.len(), 3);
        assert_eq!(s[0].get("created-by"), Some("x"));
        assert_eq!(s[1].get("Name"), Some("a/b.txt"));
        assert_eq!(
            &mf[s[1].raw.clone()],
            b"Name: a/b.txt\r\nSHA-256-Digest: AAAA\r\n\r\n"
        );
        assert_eq!(s[2].get("Name"), Some("longname"));
        let (h, d) = best_digest(&s[1], "-Digest").unwrap().unwrap();
        assert_eq!(h, Hash::Sha256);
        assert_eq!(d, vec![0, 0, 0]);
    }

    #[test]
    fn base64() {
        assert_eq!(b64("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(b64("aGVsbG8").unwrap(), b"hello");
        assert!(b64("a$b").is_none());
    }

    #[test]
    fn unsigned_apk() {
        let z = crate::zip::tests_support::make_zip(&[("AndroidManifest.xml", b"x", false)]);
        let apk = Apk::from_bytes(z).unwrap();
        let s = signatures(&apk);
        assert!(!s.verified);
        assert!(s.schemes.is_empty());
        assert!(s.errors[0].contains("not signed"));
    }

    #[test]
    fn sig_file_names() {
        assert!(is_sig_file("META-INF/CERT.RSA"));
        assert!(is_sig_file("META-INF/MANIFEST.MF"));
        assert!(!is_sig_file("META-INF/services/foo"));
        assert!(!is_sig_file("res/a.png"));
    }
}

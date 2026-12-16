//! Signature verification primitives: hashes, RSA (PKCS#1 v1.5 and PSS, with a small
//! Montgomery bignum so no heavy dependency is needed) and ECDSA P-256/P-384.

use crate::der::PublicKey;
use sha2::Digest;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hash {
    Sha1,
    Sha256,
    Sha384,
    Sha512,
}

impl Hash {
    pub fn len(self) -> usize {
        match self {
            Hash::Sha1 => 20,
            Hash::Sha256 => 32,
            Hash::Sha384 => 48,
            Hash::Sha512 => 64,
        }
    }
    pub fn digest(self, data: &[u8]) -> Vec<u8> {
        let mut h = Hasher::new(self);
        h.update(data);
        h.finish()
    }
    /// ASN.1 DigestInfo prefix for PKCS#1 v1.5.
    fn digest_info_prefix(self) -> &'static [u8] {
        match self {
            Hash::Sha1 => &[
                0x30, 0x21, 0x30, 0x09, 0x06, 0x05, 0x2b, 0x0e, 0x03, 0x02, 0x1a, 0x05, 0x00, 0x04,
                0x14,
            ],
            Hash::Sha256 => &[
                0x30, 0x31, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02,
                0x01, 0x05, 0x00, 0x04, 0x20,
            ],
            Hash::Sha384 => &[
                0x30, 0x41, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02,
                0x02, 0x05, 0x00, 0x04, 0x30,
            ],
            Hash::Sha512 => &[
                0x30, 0x51, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02,
                0x03, 0x05, 0x00, 0x04, 0x40,
            ],
        }
    }
    pub fn from_oid(o: &str) -> Option<Hash> {
        use crate::der::oid::*;
        Some(match o {
            SHA1 => Hash::Sha1,
            SHA256 => Hash::Sha256,
            SHA384 => Hash::Sha384,
            SHA512 => Hash::Sha512,
            _ => return None,
        })
    }
}

pub enum Hasher {
    Sha1(sha1::Sha1),
    Sha256(sha2::Sha256),
    Sha384(sha2::Sha384),
    Sha512(sha2::Sha512),
}

impl Hasher {
    pub fn new(h: Hash) -> Hasher {
        match h {
            Hash::Sha1 => Hasher::Sha1(Digest::new()),
            Hash::Sha256 => Hasher::Sha256(Digest::new()),
            Hash::Sha384 => Hasher::Sha384(Digest::new()),
            Hash::Sha512 => Hasher::Sha512(Digest::new()),
        }
    }
    pub fn update(&mut self, d: &[u8]) {
        match self {
            Hasher::Sha1(h) => h.update(d),
            Hasher::Sha256(h) => h.update(d),
            Hasher::Sha384(h) => h.update(d),
            Hasher::Sha512(h) => h.update(d),
        }
    }
    pub fn finish(self) -> Vec<u8> {
        match self {
            Hasher::Sha1(h) => h.finalize().to_vec(),
            Hasher::Sha256(h) => h.finalize().to_vec(),
            Hasher::Sha384(h) => h.finalize().to_vec(),
            Hasher::Sha512(h) => h.finalize().to_vec(),
        }
    }
}

pub fn sha256(d: &[u8]) -> [u8; 32] {
    let mut o = [0u8; 32];
    o.copy_from_slice(&Hash::Sha256.digest(d));
    o
}

// ---------------------------------------------------------------------------------------
// Montgomery arithmetic on little-endian u64 limbs.

struct Mont {
    n: Vec<u64>,
    n0inv: u64,
    r2: Vec<u64>,
    one_m: Vec<u64>,
}

fn limbs_from_be(b: &[u8]) -> Vec<u64> {
    let mut v = vec![0u64; b.len().div_ceil(8).max(1)];
    for (i, &x) in b.iter().rev().enumerate() {
        v[i / 8] |= (x as u64) << ((i % 8) * 8);
    }
    v
}

fn limbs_to_be(l: &[u64], len: usize) -> Vec<u8> {
    let mut out = vec![0u8; len];
    for i in 0..len {
        let limb = l.get(i / 8).copied().unwrap_or(0);
        out[len - 1 - i] = (limb >> ((i % 8) * 8)) as u8;
    }
    out
}

fn cmp_limbs(a: &[u64], b: &[u64]) -> std::cmp::Ordering {
    for i in (0..a.len().max(b.len())).rev() {
        let (x, y) = (
            a.get(i).copied().unwrap_or(0),
            b.get(i).copied().unwrap_or(0),
        );
        if x != y {
            return x.cmp(&y);
        }
    }
    std::cmp::Ordering::Equal
}

fn sub_in_place(a: &mut [u64], b: &[u64]) {
    let mut borrow = 0u64;
    for i in 0..a.len() {
        let (d1, b1) = a[i].overflowing_sub(b.get(i).copied().unwrap_or(0));
        let (d2, b2) = d1.overflowing_sub(borrow);
        a[i] = d2;
        borrow = (b1 | b2) as u64;
    }
}

impl Mont {
    /// `n` must be odd and non-zero.
    fn new(n_be: &[u8]) -> Option<Mont> {
        let mut n = limbs_from_be(n_be);
        while n.len() > 1 && *n.last().unwrap() == 0 {
            n.pop();
        }
        if n[0] & 1 == 0 {
            return None;
        }
        // -n^{-1} mod 2^64 by Newton iteration
        let mut inv = 1u64;
        for _ in 0..6 {
            inv = inv.wrapping_mul(2u64.wrapping_sub(n[0].wrapping_mul(inv)));
        }
        let n0inv = inv.wrapping_neg();
        let s = n.len();
        // x = 2^k mod n by repeated doubling, k = 64 s then 128 s.
        let mut x = vec![0u64; s];
        x[0] = 1;
        let double = |x: &mut Vec<u64>, n: &Vec<u64>| {
            let mut carry = 0u64;
            for l in x.iter_mut() {
                let nc = *l >> 63;
                *l = (*l << 1) | carry;
                carry = nc;
            }
            if carry == 1 || cmp_limbs(x, n) != std::cmp::Ordering::Less {
                sub_in_place(x, n);
            }
        };
        // 1 < n (n is odd and > 1 for any real key); reduce 1 mod n first.
        if cmp_limbs(&x, &n) != std::cmp::Ordering::Less {
            return None;
        }
        for _ in 0..64 * s {
            double(&mut x, &n);
        }
        let one_m = x.clone();
        for _ in 0..64 * s {
            double(&mut x, &n);
        }
        Some(Mont {
            n,
            n0inv,
            r2: x,
            one_m,
        })
    }

    fn mul(&self, a: &[u64], b: &[u64]) -> Vec<u64> {
        let s = self.n.len();
        let mut t = vec![0u64; s + 2];
        for i in 0..s {
            let ai = a.get(i).copied().unwrap_or(0) as u128;
            let mut c = 0u128;
            for j in 0..s {
                let v = t[j] as u128 + ai * b.get(j).copied().unwrap_or(0) as u128 + c;
                t[j] = v as u64;
                c = v >> 64;
            }
            let v = t[s] as u128 + c;
            t[s] = v as u64;
            t[s + 1] = (v >> 64) as u64;
            let m = t[0].wrapping_mul(self.n0inv) as u128;
            let v = t[0] as u128 + m * self.n[0] as u128;
            let mut c = v >> 64;
            for j in 1..s {
                let v = t[j] as u128 + m * self.n[j] as u128 + c;
                t[j - 1] = v as u64;
                c = v >> 64;
            }
            let v = t[s] as u128 + c;
            t[s - 1] = v as u64;
            let v2 = t[s + 1] as u128 + (v >> 64);
            t[s] = v2 as u64;
            t[s + 1] = 0;
        }
        let mut r = t[..s].to_vec();
        if t[s] != 0 || cmp_limbs(&r, &self.n) != std::cmp::Ordering::Less {
            sub_in_place(&mut r, &self.n);
        }
        r
    }

    /// base^exp mod n, `base` < n.
    fn pow(&self, base: &[u64], exp_be: &[u8]) -> Vec<u64> {
        let b = self.mul(base, &self.r2);
        let mut r = self.one_m.clone();
        for byte in exp_be {
            for bit in (0..8).rev() {
                r = self.mul(&r, &r);
                if (byte >> bit) & 1 == 1 {
                    r = self.mul(&r, &b);
                }
            }
        }
        let mut one = vec![0u64; self.n.len()];
        one[0] = 1;
        self.mul(&r, &one)
    }
}

/// `sig^e mod n` as a big-endian byte string of the modulus length. None if the
/// signature is out of range or the key is unusable.
fn rsa_public_op(n: &[u8], e: &[u8], sig: &[u8]) -> Option<Vec<u8>> {
    let n_t = crate::der::uint_bytes(n);
    if n_t.len() < 64 || n_t.len() > 1024 || e.is_empty() || e.len() > 8 {
        return None; // < 512 bits or absurdly large
    }
    let k = n_t.len();
    if sig.len() > k {
        return None;
    }
    let m = Mont::new(n_t)?;
    let s = limbs_from_be(sig);
    let mut s_fixed = vec![0u64; m.n.len()];
    for (i, l) in s.iter().enumerate() {
        if i < s_fixed.len() {
            s_fixed[i] = *l;
        } else if *l != 0 {
            return None;
        }
    }
    if cmp_limbs(&s_fixed, &m.n) != std::cmp::Ordering::Less {
        return None;
    }
    let r = m.pow(&s_fixed, e);
    Some(limbs_to_be(&r, k))
}

/// RSASSA-PKCS1-v1_5 verification of `msg`.
pub fn rsa_pkcs1_verify(n: &[u8], e: &[u8], hash: Hash, msg: &[u8], sig: &[u8]) -> bool {
    let Some(em) = rsa_public_op(n, e, sig) else {
        return false;
    };
    let k = em.len();
    let prefix = hash.digest_info_prefix();
    let h = hash.digest(msg);
    let t_len = prefix.len() + h.len();
    if k < t_len + 11 {
        return false;
    }
    let mut expected = vec![0xffu8; k];
    expected[0] = 0;
    expected[1] = 1;
    expected[k - t_len - 1] = 0;
    expected[k - t_len..k - h.len()].copy_from_slice(prefix);
    expected[k - h.len()..].copy_from_slice(&h);
    em == expected
}

fn mgf1(hash: Hash, seed: &[u8], len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len + hash.len());
    let mut counter = 0u32;
    while out.len() < len {
        let mut h = Hasher::new(hash);
        h.update(seed);
        h.update(&counter.to_be_bytes());
        out.extend_from_slice(&h.finish());
        counter += 1;
    }
    out.truncate(len);
    out
}

/// RSASSA-PSS verification with MGF1 using the same hash and `salt_len`.
pub fn rsa_pss_verify(
    n: &[u8],
    e: &[u8],
    hash: Hash,
    salt_len: usize,
    msg: &[u8],
    sig: &[u8],
) -> bool {
    let n_t = crate::der::uint_bytes(n);
    let Some(em_full) = rsa_public_op(n, e, sig) else {
        return false;
    };
    let mod_bits = n_t.len() * 8 - n_t[0].leading_zeros() as usize;
    let em_bits = mod_bits - 1;
    let em_len = em_bits.div_ceil(8);
    // em_full has the modulus byte length; drop the leading zero byte if em_len is shorter
    if em_full.len() < em_len || em_full[..em_full.len() - em_len].iter().any(|&b| b != 0) {
        return false;
    }
    let em = &em_full[em_full.len() - em_len..];
    let h_len = hash.len();
    if em_len < h_len + salt_len + 2 || em[em_len - 1] != 0xbc {
        return false;
    }
    let (masked_db, rest) = em.split_at(em_len - h_len - 1);
    let h = &rest[..h_len];
    let top_bits = 8 * em_len - em_bits;
    if top_bits > 0 && masked_db[0] >> (8 - top_bits) != 0 {
        return false;
    }
    let mask = mgf1(hash, h, masked_db.len());
    let mut db: Vec<u8> = masked_db
        .iter()
        .zip(mask.iter())
        .map(|(a, b)| a ^ b)
        .collect();
    if top_bits > 0 {
        db[0] &= 0xff >> top_bits;
    }
    let pad = em_len - h_len - salt_len - 2;
    if db[..pad].iter().any(|&b| b != 0) || db[pad] != 1 {
        return false;
    }
    let salt = &db[db.len() - salt_len..];
    let m_hash = hash.digest(msg);
    let mut hh = Hasher::new(hash);
    hh.update(&[0u8; 8]);
    hh.update(&m_hash);
    hh.update(salt);
    hh.finish() == h
}

/// ECDSA verification (DER signature) over `msg` hashed with `hash`.
pub fn ecdsa_verify(key: &PublicKey, hash: Hash, msg: &[u8], sig_der: &[u8]) -> bool {
    use p256::ecdsa::signature::hazmat::PrehashVerifier;
    let digest = hash.digest(msg);
    match key {
        PublicKey::EcP256(point) => {
            let Ok(vk) = p256::ecdsa::VerifyingKey::from_sec1_bytes(point) else {
                return false;
            };
            let Ok(sig) = p256::ecdsa::Signature::from_der(sig_der) else {
                return false;
            };
            vk.verify_prehash(&digest, &sig).is_ok()
        }
        PublicKey::EcP384(point) => {
            let Ok(vk) = p384::ecdsa::VerifyingKey::from_sec1_bytes(point) else {
                return false;
            };
            let Ok(sig) = p384::ecdsa::Signature::from_der(sig_der) else {
                return false;
            };
            vk.verify_prehash(&digest, &sig).is_ok()
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha_vectors() {
        assert_eq!(
            crate::error::hex(&Hash::Sha256.digest(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            crate::error::hex(&Hash::Sha1.digest(b"abc")),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
    }

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len() / 2)
            .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap())
            .collect()
    }

    // Vectors produced with `openssl dgst -sha256 -sign` (1024-bit key, e = 65537, message "hello rbapk").
    const N: &str = "c2d64213da4123ae364503ddd72ff5a5b95c3a4b8c8b388dd9b8fa80b96f1b44d425562ac218242b23de093eb6f1c2e0529d8c43e0df940bff08cf3d284c58deaea8c00675fd9ea2d9251f444760ee46ca119f472745f47878cda1e3d4ca3dd7f890631c3187ea9df3792afabfec3a0c5cf30ddeb08c6182ab1624a0c8d73299";
    const PSS256: &str = "6de36e7e261d8e5dc2a90365bf78ab06694280b28ce14c6fd154c3af6e1f4256067c27fa86e54821a67c1c2cc73a10e496b097a08586370bc032a216861791e6b83f0fb489bd21771230339b94f29c0f0602ebc1cc31aa1c33f69c759ab7eb5f833ad25505a8267377ea963c59e81769622bce325723570852c29f2cf5da1950";
    const PKCS1_256: &str = "21644b740e286a82b1c2faeb3dc6d521bb052daae95bc2e1a061a1dcfcea0d2eb5ab3be69131dc82705ae328de2e8585f01d5f298c8eda2bdea14c962044fb52e28919b4527029bb3f9f1a283b66a38c6491542770730bdb7bbb73493eed290a90d2de063dffe6f8ba946208f7073d44f69a627f7c434acd5a1d1108ddf1ec38";

    #[test]
    fn rsa_pkcs1_vector() {
        let (n, e, sig) = (unhex(N), [1u8, 0, 1], unhex(PKCS1_256));
        assert!(rsa_pkcs1_verify(&n, &e, Hash::Sha256, b"hello rbapk", &sig));
        assert!(!rsa_pkcs1_verify(
            &n,
            &e,
            Hash::Sha256,
            b"hello rbapK",
            &sig
        ));
        assert!(!rsa_pkcs1_verify(&n, &e, Hash::Sha1, b"hello rbapk", &sig));
        let mut bad = sig.clone();
        bad[10] ^= 1;
        assert!(!rsa_pkcs1_verify(
            &n,
            &e,
            Hash::Sha256,
            b"hello rbapk",
            &bad
        ));
        // signature >= modulus, wrong length, empty
        assert!(!rsa_pkcs1_verify(&n, &e, Hash::Sha256, b"hello rbapk", &n));
        assert!(!rsa_pkcs1_verify(&n, &e, Hash::Sha256, b"hello rbapk", &[]));
        assert!(!rsa_pkcs1_verify(
            &n,
            &e,
            Hash::Sha256,
            b"hello rbapk",
            &sig[1..]
        ));
    }

    #[test]
    fn rsa_pss_vector() {
        let (n, e, sig) = (unhex(N), [1u8, 0, 1], unhex(PSS256));
        assert!(rsa_pss_verify(
            &n,
            &e,
            Hash::Sha256,
            32,
            b"hello rbapk",
            &sig
        ));
        assert!(!rsa_pss_verify(
            &n,
            &e,
            Hash::Sha256,
            20,
            b"hello rbapk",
            &sig
        ));
        assert!(!rsa_pss_verify(&n, &e, Hash::Sha256, 32, b"hello", &sig));
        // a PKCS#1 signature is not a PSS signature
        assert!(!rsa_pss_verify(
            &n,
            &e,
            Hash::Sha256,
            32,
            b"hello rbapk",
            &unhex(PKCS1_256)
        ));
    }

    #[test]
    fn montgomery_pow_matches_small_cases() {
        // 512-bit odd modulus: 2^255 - 19 repeated; check (a^e mod n) against schoolbook u128
        // for a tiny exponent using a modulus that fits in 2 limbs after padding.
        let mut n = vec![0u8; 64];
        n[0] = 0x80;
        n[63] = 0x03; // odd 512-bit number
        let m = Mont::new(&n).unwrap();
        let mut a = vec![0u64; m.n.len()];
        a[0] = 12345;
        // 12345^2 = 152399025 < n so the result must be exactly that
        let r = m.pow(&a, &[2]);
        assert_eq!(r[0], 152_399_025);
        assert!(r[1..].iter().all(|&x| x == 0));
        let r3 = m.pow(&a, &[3]);
        assert_eq!(r3[0] as u128, 12345u128.pow(3));
    }
}

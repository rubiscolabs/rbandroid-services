//! Shared test helpers: temp dirs and an independent, byte-level reader of the property area
//! format (written from `prop_area.h`/`prop_area.cpp`, deliberately not sharing code with the
//! library's own lookup so that a bug in one is not mirrored in the other).
#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

static N: AtomicU32 = AtomicU32::new(0);

/// A fresh directory under the temp dir, removed on drop.
pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new(tag: &str) -> TempDir {
        let p = std::env::temp_dir().join(format!("rbprops-{}-{}-{}", tag, std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        TempDir(p)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn join(&self, s: &str) -> PathBuf {
        self.0.join(s)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn u32le(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}

/// A snapshot (plain bytes, no mmap) of one prop_area file.
pub struct RawArea {
    pub bytes: Vec<u8>,
}

impl RawArea {
    pub fn load(path: &Path) -> RawArea {
        RawArea { bytes: fs::read(path).unwrap() }
    }

    pub fn magic(&self) -> u32 {
        u32le(&self.bytes, 8)
    }
    pub fn version(&self) -> u32 {
        u32le(&self.bytes, 12)
    }
    pub fn serial(&self) -> u32 {
        u32le(&self.bytes, 4)
    }
    pub fn bytes_used(&self) -> u32 {
        u32le(&self.bytes, 0)
    }

    fn data(&self) -> &[u8] {
        &self.bytes[128..]
    }

    fn node_name(&self, n: usize) -> &[u8] {
        let d = self.data();
        let len = u32le(d, n) as usize;
        &d[n + 20..n + 20 + len]
    }

    /// Returns (value, serial, is_long) for a property, `None` if not found.
    pub fn get(&self, name: &str) -> Option<(Vec<u8>, u32, bool)> {
        let d = self.data();
        let mut node = 0usize; // root
        for piece in name.split('.') {
            let mut cur = u32le(d, node + 16) as usize; // children
            if cur == 0 {
                return None;
            }
            loop {
                let nn = self.node_name(cur);
                let ord = piece.len().cmp(&nn.len()).then(piece.as_bytes().cmp(nn));
                match ord {
                    std::cmp::Ordering::Equal => break,
                    std::cmp::Ordering::Less => cur = u32le(d, cur + 8) as usize,
                    std::cmp::Ordering::Greater => cur = u32le(d, cur + 12) as usize,
                }
                if cur == 0 {
                    return None;
                }
            }
            node = cur;
        }
        let pi = u32le(d, node + 4) as usize;
        if pi == 0 {
            return None;
        }
        let serial = u32le(d, pi);
        let is_long = serial & (1 << 16) != 0;
        let value = if is_long {
            let off = u32le(d, pi + 60) as usize;
            let s = &d[pi + off..];
            s[..s.iter().position(|&b| b == 0).unwrap()].to_vec()
        } else {
            let len = (serial >> 24) as usize;
            // not dirty in single-threaded tests
            assert_eq!(serial & 1, 0, "dirty serial in a quiescent area");
            let v = &d[pi + 4..pi + 4 + 92];
            assert_eq!(v[len], 0, "value NUL terminated");
            v[..len].to_vec()
        };
        // name check
        let nm = &d[pi + 96..];
        let nm = &nm[..nm.iter().position(|&b| b == 0).unwrap()];
        assert_eq!(nm, name.as_bytes());
        Some((value, serial, is_long))
    }

    /// Every (name, value) by walking the trie: left, prop, children, right.
    pub fn all(&self) -> Vec<(String, Vec<u8>)> {
        fn walk(a: &RawArea, n: usize, out: &mut Vec<(String, Vec<u8>)>) {
            let d = a.data();
            let left = u32le(d, n + 8) as usize;
            if left != 0 {
                walk(a, left, out);
            }
            let pi = u32le(d, n + 4) as usize;
            if pi != 0 {
                let nm = &d[pi + 96..];
                let name = String::from_utf8(nm[..nm.iter().position(|&b| b == 0).unwrap()].to_vec()).unwrap();
                let (v, _, _) = a.get(&name).unwrap();
                out.push((name, v));
            }
            let ch = u32le(d, n + 16) as usize;
            if ch != 0 {
                walk(a, ch, out);
            }
            let right = u32le(d, n + 12) as usize;
            if right != 0 {
                walk(a, right, out);
            }
        }
        let mut out = Vec::new();
        walk(self, 0, &mut out);
        out
    }
}

/// Tiny deterministic PRNG for fuzz-ish tests.
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

//! `resources.arsc` reader (`RES_TABLE_*` chunks of ResourceTypes.h).
//!
//! The chunk structure (packages, type specs, per-configuration type chunks) is indexed
//! eagerly; individual entries are decoded on demand from the original bytes, so even
//! the 30 MB framework table opens quickly.
//!
//! Lookups follow `AssetManager2::FindEntry`: among the type chunks of a resource type
//! whose configuration `matches` the request and that define the entry, the
//! `is_better_than` winner is used.

use crate::config::Config;
use crate::error::{Error, Rd, Result};
use crate::pool::{RES_STRING_POOL_TYPE, StringPool};
use crate::value::{ResValue, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::sync::OnceLock;

pub const RES_TABLE_TYPE: u16 = 0x0002;
pub const RES_TABLE_PACKAGE_TYPE: u16 = 0x0200;
pub const RES_TABLE_TYPE_TYPE: u16 = 0x0201;
pub const RES_TABLE_TYPE_SPEC_TYPE: u16 = 0x0202;
pub const RES_TABLE_LIBRARY_TYPE: u16 = 0x0203;
pub const RES_TABLE_STAGED_ALIAS_TYPE: u16 = 0x0206;
pub const RES_TABLE_FLAGGED: u16 = 0x0207;

const ENTRY_COMPLEX: u16 = 0x0001;
const ENTRY_PUBLIC: u16 = 0x0002;
const ENTRY_WEAK: u16 = 0x0004;
const ENTRY_COMPACT: u16 = 0x0008;

const TYPE_FLAG_SPARSE: u8 = 1;
const TYPE_FLAG_OFFSET16: u8 = 2;

fn aerr(m: String) -> Error {
    Error::Arsc(m)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Layout {
    Dense32,
    Dense16,
    Sparse,
}

#[derive(Debug, Clone)]
struct TypeChunk {
    config: Config,
    entry_count: u32,
    /// Absolute offset of the first entry (`entriesStart`).
    entries_start: usize,
    /// Absolute offset of the offset table.
    table: usize,
    layout: Layout,
    /// `ResTable_flagged` guard: (flag name, negated).
    flag: Option<(String, bool)>,
}

#[derive(Debug, Clone, Default)]
struct TypeSpec {
    spec_flags: Vec<u32>,
    chunks: Vec<TypeChunk>,
}

/// A shared library entry of a `RES_TABLE_LIBRARY_TYPE` chunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DynamicRef {
    pub package_id: u32,
    pub name: String,
}

#[derive(Debug, Clone)]
pub struct Package {
    pub id: u32,
    pub name: String,
    pub type_id_offset: u32,
    type_names: StringPool,
    key_names: StringPool,
    types: BTreeMap<u8, TypeSpec>,
    pub dynamic_refs: Vec<DynamicRef>,
    /// `RES_TABLE_STAGED_ALIAS_TYPE`: staged (pre-finalization) resource id -> final id.
    pub staged_aliases: HashMap<u32, u32>,
}

impl Package {
    /// Name of a type id ("string", "drawable", ...).
    pub fn type_name(&self, type_id: u8) -> Option<&str> {
        let idx = (type_id as u32).checked_sub(1 + self.type_id_offset)?;
        self.type_names.get(idx)
    }
    /// Type ids defined in this package, ascending.
    pub fn type_ids(&self) -> Vec<u8> {
        self.types.keys().copied().collect()
    }
    /// `SPEC_PUBLIC`/`SPEC_STAGED_API` flags of a resource are in the top bits; the low
    /// bits are `CONFIG_*` change masks.
    pub fn spec_flags(&self, type_id: u8, entry: u16) -> Option<u32> {
        self.types
            .get(&type_id)?
            .spec_flags
            .get(entry as usize)
            .copied()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceName {
    pub package: String,
    pub type_name: String,
    pub entry: String,
}

impl std::fmt::Display for ResourceName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}/{}", self.package, self.type_name, self.entry)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct BagItem {
    /// Resource id of the attribute (`ResTable_map::name`), or a special symbol
    /// (`0x01000000` ATTR_TYPE, `0x01000004` ARRAY_MIN...).
    pub name: u32,
    pub value: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Bag {
    pub parent: u32,
    pub items: Vec<BagItem>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum EntryValue {
    Simple(Value),
    Bag(Bag),
}

/// One decoded resource entry in one configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub id: u32,
    /// Entry name ("app_name").
    pub key: String,
    /// `ResTable_entry::flags` (public/weak/complex/compact...).
    pub flags: u16,
    pub config: Config,
    pub value: EntryValue,
}

impl Entry {
    pub fn is_public(&self) -> bool {
        self.flags & ENTRY_PUBLIC != 0
    }
    pub fn is_weak(&self) -> bool {
        self.flags & ENTRY_WEAK != 0
    }
    pub fn simple(&self) -> Option<&Value> {
        match &self.value {
            EntryValue::Simple(v) => Some(v),
            _ => None,
        }
    }
}

pub struct ResourceTable {
    data: Vec<u8>,
    pool: StringPool,
    packages: Vec<Package>,
    enabled_flags: HashMap<String, bool>,
    names: OnceLock<HashMap<String, u32>>,
}

impl std::fmt::Debug for ResourceTable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "ResourceTable({} packages, {} strings)",
            self.packages.len(),
            self.pool.len()
        )
    }
}

impl ResourceTable {
    pub fn parse(data: &[u8]) -> Result<ResourceTable> {
        Self::parse_owned(data.to_vec())
    }

    pub fn parse_owned(data: Vec<u8>) -> Result<ResourceTable> {
        let r = Rd::new(&data, aerr);
        let ty_ = r.u16(0)?;
        if ty_ != RES_TABLE_TYPE {
            return r.err(format!("not a resource table (chunk type 0x{ty_:04x})"));
        }
        let hsize = r.u16(2)? as usize;
        let total = r.u32(4)? as usize;
        if hsize < 12 || hsize > data.len() {
            return r.err("bad table header size");
        }
        let end = total.min(data.len());
        let mut pool: Option<StringPool> = None;
        let mut packages = Vec::new();
        let mut pos = hsize;
        while pos + 8 <= end {
            let (cty, chead, csize) = chunk_hdr(&r, pos, end)?;
            match cty {
                RES_STRING_POOL_TYPE => {
                    if pool.is_none() {
                        pool = Some(StringPool::parse(&data[pos..pos + csize], aerr)?.0);
                    }
                }
                RES_TABLE_PACKAGE_TYPE => {
                    let p = parse_package(&r, pos, chead, csize, &mut |_| ())?;
                    packages.push(p);
                }
                _ => {}
            }
            pos += csize;
        }
        // Resolve flag names against the global pool lazily (kept as strings below).
        let pool = pool.unwrap_or_default();
        // Replace flag placeholders ("#<idx>") by the actual flag names.
        for p in &mut packages {
            for t in p.types.values_mut() {
                for c in &mut t.chunks {
                    if let Some((n, neg)) = &mut c.flag {
                        if let Some(idx) = n.strip_prefix('#').and_then(|s| s.parse::<u32>().ok()) {
                            *n = pool.get(idx).unwrap_or("").to_string();
                        }
                        let _ = neg;
                    }
                }
            }
        }
        Ok(ResourceTable {
            data,
            pool,
            packages,
            enabled_flags: HashMap::new(),
            names: OnceLock::new(),
        })
    }

    /// Enable/disable a read-only flag guarding `ResTable_flagged` chunks (default: all
    /// flags disabled).
    pub fn set_flag(&mut self, name: &str, enabled: bool) {
        self.enabled_flags.insert(name.to_string(), enabled);
    }

    pub fn packages(&self) -> &[Package] {
        &self.packages
    }
    pub fn package(&self, id: u32) -> Option<&Package> {
        self.packages.iter().find(|p| p.id == id)
    }
    pub fn package_by_name(&self, name: &str) -> Option<&Package> {
        self.packages.iter().find(|p| p.name == name)
    }
    /// The table-wide value string pool (strings and file paths).
    pub fn global_strings(&self) -> &StringPool {
        &self.pool
    }

    fn chunk_active(&self, c: &TypeChunk) -> bool {
        match &c.flag {
            None => true,
            Some((name, neg)) => self.enabled_flags.get(name).copied().unwrap_or(false) != *neg,
        }
    }

    fn rd(&self) -> Rd<'_> {
        Rd::new(&self.data, aerr)
    }

    fn entry_offset(&self, c: &TypeChunk, idx: u32) -> Result<Option<usize>> {
        let r = self.rd();
        let off = match c.layout {
            Layout::Dense32 => {
                if idx >= c.entry_count {
                    return Ok(None);
                }
                let o = r.u32(c.table + idx as usize * 4)?;
                if o == 0xFFFF_FFFF {
                    return Ok(None);
                }
                o as usize
            }
            Layout::Dense16 => {
                if idx >= c.entry_count {
                    return Ok(None);
                }
                let o = r.u16(c.table + idx as usize * 2)?;
                if o == 0xFFFF {
                    return Ok(None);
                }
                o as usize * 4
            }
            Layout::Sparse => {
                // binary search over (idx: u16, offset/4: u16)
                let (mut lo, mut hi) = (0usize, c.entry_count as usize);
                while lo < hi {
                    let mid = lo + (hi - lo) / 2;
                    let e = c.table + mid * 4;
                    let i = r.u16(e)? as u32;
                    if i == idx {
                        return Ok(Some(
                            c.entries_start.saturating_add(r.u16(e + 2)? as usize * 4),
                        ));
                    } else if i < idx {
                        lo = mid + 1;
                    } else {
                        hi = mid;
                    }
                }
                return Ok(None);
            }
        };
        Ok(Some(c.entries_start.saturating_add(off)))
    }

    fn make_value(&self, rv: ResValue) -> Value {
        Value::from_raw(rv, |i| self.pool.get(i).map(|s| s.to_string()))
    }

    fn decode_entry(&self, pkg: &Package, id: u32, c: &TypeChunk, abs: usize) -> Result<Entry> {
        let r = self.rd();
        let size = r.u16(abs)? as usize;
        let flags = r.u16(abs + 2)?;
        let (key_idx, value) = if flags & ENTRY_COMPACT != 0 {
            let rv = ResValue {
                data_type: (flags >> 8) as u8,
                data: r.u32(abs + 4)?,
            };
            (size as u32, EntryValue::Simple(self.make_value(rv)))
        } else {
            let key = r.u32(abs + 4)?;
            if flags & ENTRY_COMPLEX != 0 {
                if size < 16 {
                    return r.err(format!("complex entry size {size} too small"));
                }
                let parent = r.u32(abs + 8)?;
                let count = r.u32(abs + 12)? as usize;
                let items_at = abs + size;
                let need = count
                    .checked_mul(12)
                    .ok_or_else(|| aerr("bag count overflow".into()))?;
                r.slice(items_at, need)?;
                let mut items = Vec::with_capacity(count);
                for i in 0..count {
                    let p = items_at + i * 12;
                    let name = r.u32(p)?;
                    let rv = ResValue {
                        data_type: r.u8(p + 7)?,
                        data: r.u32(p + 8)?,
                    };
                    items.push(BagItem {
                        name,
                        value: self.make_value(rv),
                    });
                }
                (key, EntryValue::Bag(Bag { parent, items }))
            } else {
                if size < 8 {
                    return r.err(format!("entry size {size} too small"));
                }
                let v = abs + size;
                let rv = ResValue {
                    data_type: r.u8(v + 3)?,
                    data: r.u32(v + 4)?,
                };
                (key, EntryValue::Simple(self.make_value(rv)))
            }
        };
        Ok(Entry {
            id,
            key: pkg.key_names.get(key_idx).unwrap_or("").to_string(),
            flags,
            config: c.config.clone(),
            value,
        })
    }

    /// Every package carrying this id's package id. A table may hold several packages with the
    /// same id (the framework's resources.arsc has seven `android` packages: the big one plus
    /// small ones for feature-flagged / overlayable resources); `AssetManager2` searches all of
    /// them as one group.
    fn packages_for(&self, id: u32) -> impl Iterator<Item = &Package> {
        self.packages.iter().filter(move |p| p.id == id >> 24)
    }

    /// Staged resource ids (`ResTable_staged_alias`) stand for their finalized ids.
    fn unalias(&self, id: u32) -> u32 {
        for p in self.packages_for(id) {
            if let Some(&f) = p.staged_aliases.get(&id) {
                return f;
            }
        }
        id
    }

    /// The id itself followed by the staged ids that alias it. aapt2/Android show the
    /// configurations stored under a staged id (the framework keeps e.g. `watch` variants of
    /// finalized resources under their staged ids, in extra packages) as variants of the final id.
    fn candidate_ids(&self, id: u32) -> Vec<u32> {
        let mut v = vec![id];
        for p in self.packages_for(id) {
            for (&staged, &fin) in &p.staged_aliases {
                if fin == id && !v.contains(&staged) {
                    v.push(staged);
                }
            }
        }
        v[1..].sort_unstable();
        v
    }

    fn entries_in(&self, pkg: &Package, id: u32) -> Result<Vec<Entry>> {
        let (t, e) = (((id >> 16) & 0xff) as u8, id & 0xffff);
        let Some(spec) = pkg.types.get(&t) else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for c in &spec.chunks {
            if !self.chunk_active(c) {
                continue;
            }
            if let Some(abs) = self.entry_offset(c, e)? {
                out.push(self.decode_entry(pkg, id, c, abs)?);
            }
        }
        Ok(out)
    }

    /// All definitions of a resource, one per configuration, in file order (packages sharing
    /// the package id in file order).
    pub fn entries_for(&self, id: u32) -> Result<Vec<Entry>> {
        let id = self.unalias(id);
        let mut out: Vec<Entry> = Vec::new();
        for cid in self.candidate_ids(id) {
            for pkg in self.packages_for(cid) {
                for mut e in self.entries_in(pkg, cid)? {
                    if cid != id && out.iter().any(|x| x.config == e.config) {
                        continue;
                    }
                    e.id = id;
                    out.push(e);
                }
            }
        }
        Ok(out)
    }

    /// The best entry for `config` (`FindEntry`): `Ok(None)` when no configuration matches.
    /// The first of equally good candidates wins.
    pub fn entry(&self, id: u32, config: &Config) -> Result<Option<Entry>> {
        let id = self.unalias(id);
        let mut best: Option<(&Package, u32, &TypeChunk, usize)> = None;
        for cid in self.candidate_ids(id) {
            let (t, e) = (((cid >> 16) & 0xff) as u8, cid & 0xffff);
            for pkg in self.packages_for(cid) {
                let Some(spec) = pkg.types.get(&t) else {
                    continue;
                };
                for c in &spec.chunks {
                    if !self.chunk_active(c) || !c.config.matches(config) {
                        continue;
                    }
                    let Some(abs) = self.entry_offset(c, e)? else {
                        continue;
                    };
                    match &best {
                        Some((_, _, b, _)) if !c.config.is_better_than(&b.config, config) => {}
                        _ => best = Some((pkg, cid, c, abs)),
                    }
                }
            }
        }
        match best {
            Some((pkg, cid, c, abs)) => {
                let mut e = self.decode_entry(pkg, cid, c, abs)?;
                e.id = id;
                Ok(Some(e))
            }
            None => Ok(None),
        }
    }

    /// Resource name for an id.
    pub fn resource_name(&self, id: u32) -> Option<ResourceName> {
        let id = self.unalias(id);
        let t = ((id >> 16) & 0xff) as u8;
        for pkg in self.packages_for(id) {
            if let Ok(ents) = self.entries_in(pkg, id) {
                if let Some(en) = ents.into_iter().next() {
                    return Some(ResourceName {
                        package: pkg.name.clone(),
                        type_name: pkg.type_name(t)?.to_string(),
                        entry: en.key,
                    });
                }
            }
        }
        None
    }

    fn ids_of(&self, p: &Package) -> BTreeSet<u32> {
        let mut ids = BTreeSet::new();
        let staged: Vec<&Package> = self.packages_for(p.id << 24).collect();
        for (&t, spec) in &p.types {
            for c in &spec.chunks {
                match c.layout {
                    Layout::Sparse => {
                        for i in 0..c.entry_count as usize {
                            if let Ok(idx) = self.rd().u16(c.table + i * 4) {
                                ids.insert((p.id << 24) | ((t as u32) << 16) | idx as u32);
                            }
                        }
                    }
                    _ => {
                        for i in 0..c.entry_count {
                            if let Ok(Some(_)) = self.entry_offset(c, i) {
                                ids.insert((p.id << 24) | ((t as u32) << 16) | i);
                            }
                        }
                    }
                }
            }
        }
        // staged ids are aliases of finalized ids, not definitions of their own
        ids.retain(|id| !staged.iter().any(|q| q.staged_aliases.contains_key(id)));
        ids
    }

    /// Every resource id defined by any configuration of any package, ascending.
    pub fn all_ids(&self) -> Vec<u32> {
        let mut ids = BTreeSet::new();
        for p in &self.packages {
            ids.extend(self.ids_of(p));
        }
        ids.into_iter().collect()
    }

    /// Find an id by name: `"string/app_name"`, `"@string/app_name"` or
    /// `"com.pkg:string/app_name"` (a bare form searches the first package).
    pub fn find_id(&self, spec: &str) -> Option<u32> {
        let spec = spec.trim_start_matches('@');
        let names = self.names.get_or_init(|| {
            let mut m = HashMap::new();
            for id in self.all_ids() {
                if let Some(n) = self.resource_name(id) {
                    m.entry(format!("{}:{}/{}", n.package, n.type_name, n.entry))
                        .or_insert(id);
                }
            }
            m
        });
        if spec.contains(':') {
            names.get(spec).copied()
        } else {
            let p = self.packages.first()?;
            names.get(&format!("{}:{spec}", p.name)).copied()
        }
    }

    /// Debug dump of the table (packages, types, entries and values per configuration); each
    /// package lists its own entries.
    pub fn dump(&self) -> String {
        let mut out = String::new();
        for p in &self.packages {
            let _ = writeln!(out, "Package name={} id={:02x}", p.name, p.id);
            let all = self.ids_of(p);
            for &t in p.types.keys() {
                let tn = p.type_name(t).unwrap_or("?");
                let _ = writeln!(out, "  type {tn} id={t:02x}");
                for &id in all.iter().filter(|id| ((*id >> 16) & 0xff) as u8 == t) {
                    let ents = self.entries_for(id).unwrap_or_default();
                    let name = ents.first().map(|e| e.key.clone()).unwrap_or_default();
                    let _ = writeln!(out, "    resource 0x{id:08x} {tn}/{name}");
                    for e in ents {
                        match &e.value {
                            EntryValue::Simple(v) => {
                                let _ = writeln!(
                                    out,
                                    "      ({}) {}",
                                    e.config.qualifiers(),
                                    show_value(v)
                                );
                            }
                            EntryValue::Bag(b) => {
                                let _ = writeln!(
                                    out,
                                    "      ({}) bag parent=0x{:08x}",
                                    e.config.qualifiers(),
                                    b.parent
                                );
                                for it in &b.items {
                                    let _ = writeln!(
                                        out,
                                        "        0x{:08x} = {}",
                                        it.name,
                                        show_value(&it.value)
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
        out
    }
}

fn show_value(v: &Value) -> String {
    match v {
        Value::String(s) => format!("\"{s}\""),
        v => v.to_string(),
    }
}

fn chunk_hdr(r: &Rd, pos: usize, end: usize) -> Result<(u16, usize, usize)> {
    let ty_ = r.u16(pos)?;
    let head = r.u16(pos + 2)? as usize;
    let size = r.u32(pos + 4)? as usize;
    if head < 8 || size < head || pos.checked_add(size).is_none_or(|e| e > end) {
        return r.err(format!(
            "bad chunk at {pos}: type 0x{ty_:04x} header {head} size {size}"
        ));
    }
    Ok((ty_, head, size))
}

fn parse_package(
    r: &Rd,
    pos: usize,
    head: usize,
    size: usize,
    _cb: &mut dyn FnMut(&str),
) -> Result<Package> {
    if head < 284 {
        return r.err(format!("package header size {head} too small"));
    }
    let id = r.u32(pos + 8)?;
    let name_units: Vec<u16> = (0..128)
        .map(|i| r.u16(pos + 12 + i * 2))
        .collect::<Result<Vec<u16>>>()?
        .into_iter()
        .take_while(|&c| c != 0)
        .collect();
    let name = String::from_utf16_lossy(&name_units);
    let type_strings = r.u32(pos + 268)? as usize;
    let key_strings = r.u32(pos + 276)? as usize;
    let type_id_offset = if head >= 288 { r.u32(pos + 284)? } else { 0 };
    let pkg_end = pos + size;

    let sub_pool = |off: usize| -> Result<StringPool> {
        if off == 0 {
            return Ok(StringPool::default());
        }
        let start = pos
            .checked_add(off)
            .ok_or_else(|| aerr("pool offset overflow".into()))?;
        if start >= pkg_end {
            return r.err("package string pool outside package");
        }
        Ok(StringPool::parse(&r.d[start..pkg_end], aerr)?.0)
    };
    let type_names = sub_pool(type_strings)?;
    let key_names = sub_pool(key_strings)?;

    let mut types: BTreeMap<u8, TypeSpec> = BTreeMap::new();
    let mut dynamic_refs = Vec::new();
    let mut staged_aliases = HashMap::new();
    parse_children(
        r,
        pos + head,
        pkg_end,
        &mut types,
        &mut dynamic_refs,
        &mut staged_aliases,
        None,
    )?;
    Ok(Package {
        id,
        name,
        type_id_offset,
        type_names,
        key_names,
        types,
        dynamic_refs,
        staged_aliases,
    })
}

fn parse_children(
    r: &Rd,
    start: usize,
    end: usize,
    types: &mut BTreeMap<u8, TypeSpec>,
    dynamic_refs: &mut Vec<DynamicRef>,
    staged: &mut HashMap<u32, u32>,
    flag: Option<(String, bool)>,
) -> Result<()> {
    let mut p = start;
    while p + 8 <= end {
        let (cty, chead, csize) = chunk_hdr(r, p, end)?;
        match cty {
            RES_TABLE_TYPE_SPEC_TYPE => {
                let tid = r.u8(p + 8)?;
                let count = r.u32(p + 12)? as usize;
                let need = count
                    .checked_mul(4)
                    .ok_or_else(|| aerr("spec count overflow".into()))?;
                if chead.checked_add(need).is_none_or(|e| e > csize) {
                    return r.err("type spec entry table exceeds chunk");
                }
                let spec = types.entry(tid).or_default();
                let mut flags = Vec::with_capacity(count);
                for i in 0..count {
                    flags.push(r.u32(p + chead + i * 4)?);
                }
                if spec.spec_flags.is_empty() {
                    spec.spec_flags = flags;
                }
            }
            RES_TABLE_TYPE_TYPE => {
                if chead < 20 + 4 {
                    return r.err("type chunk header too small");
                }
                let tid = r.u8(p + 8)?;
                let fl = r.u8(p + 9)?;
                let count = r.u32(p + 12)?;
                let entries_start = r.u32(p + 16)? as usize;
                let (config, csz) = Config::parse(&r.d[p + 20..p + chead.min(csize)], aerr)?;
                let _ = csz;
                let layout = if fl & TYPE_FLAG_SPARSE != 0 {
                    Layout::Sparse
                } else if fl & TYPE_FLAG_OFFSET16 != 0 {
                    Layout::Dense16
                } else {
                    Layout::Dense32
                };
                let per = if layout == Layout::Dense16 { 2usize } else { 4 };
                let table_bytes = (count as usize)
                    .checked_mul(per)
                    .ok_or_else(|| aerr("entry count overflow".into()))?;
                if chead.checked_add(table_bytes).is_none_or(|e| e > csize) {
                    return r.err(format!(
                        "type chunk offset table ({count} entries) exceeds chunk"
                    ));
                }
                if entries_start > csize {
                    return r.err("entriesStart beyond type chunk");
                }
                types.entry(tid).or_default().chunks.push(TypeChunk {
                    config,
                    entry_count: count,
                    entries_start: p + entries_start,
                    table: p + chead,
                    layout,
                    flag: flag.clone(),
                });
            }
            RES_TABLE_LIBRARY_TYPE => {
                let count = r.u32(p + 8)? as usize;
                if count.checked_mul(260).is_none_or(|n| n + chead > csize) {
                    return r.err("library chunk too small");
                }
                for i in 0..count {
                    let q = p + chead + i * 260;
                    let units: Vec<u16> = (0..128)
                        .map(|k| r.u16(q + 4 + k * 2))
                        .collect::<Result<Vec<u16>>>()?
                        .into_iter()
                        .take_while(|&c| c != 0)
                        .collect();
                    dynamic_refs.push(DynamicRef {
                        package_id: r.u32(q)?,
                        name: String::from_utf16_lossy(&units),
                    });
                }
            }
            RES_TABLE_STAGED_ALIAS_TYPE => {
                let count = r.u32(p + 8)? as usize;
                if count.checked_mul(8).is_none_or(|n| n + chead > csize) {
                    return r.err("staged alias chunk too small");
                }
                for i in 0..count {
                    let q = p + chead + i * 8;
                    staged.insert(r.u32(q)?, r.u32(q + 4)?);
                }
            }
            RES_TABLE_FLAGGED => {
                // header: ResChunk_header, flag_name_index u32, negated u8 + padding
                if chead >= 16 && flag.is_none() {
                    let name_idx = r.u32(p + 8)?;
                    let neg = r.u8(p + 12)? != 0;
                    // The name lives in the global pool; keep the index as a placeholder
                    // that ResourceTable::parse_owned replaces.
                    parse_children(
                        r,
                        p + chead,
                        p + csize,
                        types,
                        dynamic_refs,
                        staged,
                        Some((format!("#{name_idx}"), neg)),
                    )?;
                }
            }
            _ => {}
        }
        p += csize;
    }
    Ok(())
}

/// Several resource tables seen as one `AssetManager`: lookups go to the table that
/// owns the package id (the first one if several do, so put the app before overlays/
/// frameworks as `AssetManager2` does with its asset stack top first).
pub struct ResourceSet<'a> {
    tables: Vec<&'a ResourceTable>,
}

const MAX_REF_DEPTH: usize = 32;

impl<'a> ResourceSet<'a> {
    pub fn new(tables: Vec<&'a ResourceTable>) -> Self {
        ResourceSet { tables }
    }
    pub fn single(t: &'a ResourceTable) -> Self {
        ResourceSet { tables: vec![t] }
    }

    fn table_for(&self, id: u32) -> Option<&'a ResourceTable> {
        let pkg = id >> 24;
        self.tables
            .iter()
            .copied()
            .find(|t| t.package(pkg).is_some())
    }

    pub fn entry(&self, id: u32, config: &Config) -> Result<Option<Entry>> {
        match self.table_for(id) {
            Some(t) => t.entry(id, config),
            None => Ok(None),
        }
    }

    /// Map a dynamic reference (package id of a shared library as seen at link time) to
    /// the runtime id, using the library table of the package owning `ctx_id`.
    fn fix_dynamic(&self, ctx_id: u32, r: u32) -> u32 {
        let Some(t) = self.table_for(ctx_id) else {
            return r;
        };
        let Some(p) = t.package(ctx_id >> 24) else {
            return r;
        };
        let Some(d) = p.dynamic_refs.iter().find(|d| d.package_id == r >> 24) else {
            return r;
        };
        for t in &self.tables {
            if let Some(lp) = t.package_by_name(&d.name) {
                return (lp.id << 24) | (r & 0x00ff_ffff);
            }
        }
        r
    }

    /// Follow reference chains from `v` to a concrete value. `ctx_id` is the resource
    /// whose entry `v` came from (for dynamic references); pass 0 for manifest values.
    pub fn resolve_value(&self, v: &Value, config: &Config, ctx_id: u32) -> Option<Value> {
        let mut cur = v.clone();
        let mut ctx = ctx_id;
        for _ in 0..MAX_REF_DEPTH {
            let id = match &cur {
                Value::Reference(0) => return Some(Value::Null(0)),
                Value::Reference(id) => *id,
                Value::DynamicReference(id) => self.fix_dynamic(ctx, *id),
                _ => return Some(cur),
            };
            let e = self.entry(id, config).ok()??;
            ctx = id;
            match e.value {
                EntryValue::Simple(nv) => cur = nv,
                EntryValue::Bag(_) => return None,
            }
        }
        None
    }

    /// Resolve a resource id to its final value for `config`.
    pub fn resolve(&self, id: u32, config: &Config) -> Option<Value> {
        self.resolve_value(&Value::Reference(id), config, 0)
    }

    /// Text of a value: strings as they are, other scalars formatted; references followed.
    pub fn string(&self, v: &Value, config: &Config) -> Option<String> {
        match self.resolve_value(v, config, 0)? {
            Value::String(s) => Some(s),
            Value::Null(_) | Value::Attribute(_) | Value::DynamicAttribute(_) => None,
            other => Some(other.to_string()),
        }
    }

    /// Every (config, value) a resource has, references not followed.
    pub fn variants(&self, id: u32) -> Vec<(Config, Value)> {
        let Some(t) = self.table_for(id) else {
            return Vec::new();
        };
        t.entries_for(id)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|e| match e.value {
                EntryValue::Simple(v) => Some((e.config, v)),
                _ => None,
            })
            .collect()
    }

    /// File path (inside the APK) selected for `id` under `config`, e.g.
    /// `res/mipmap-xxhdpi-v4/ic_launcher.png`. Reference chains are followed; only string
    /// values qualify.
    pub fn file_path(&self, id: u32, config: &Config) -> Option<String> {
        match self.resolve(id, config)? {
            Value::String(s) if s.starts_with("res/") || s.contains('/') => Some(s),
            _ => None,
        }
    }
}

impl ResourceTable {
    pub fn resolve(&self, id: u32, config: &Config) -> Option<Value> {
        ResourceSet::single(self).resolve(id, config)
    }
    pub fn resolve_value(&self, v: &Value, config: &Config) -> Option<Value> {
        ResourceSet::single(self).resolve_value(v, config, 0)
    }
    pub fn string(&self, v: &Value, config: &Config) -> Option<String> {
        ResourceSet::single(self).string(v, config)
    }
    pub fn file_path(&self, id: u32, config: &Config) -> Option<String> {
        ResourceSet::single(self).file_path(id, config)
    }
    pub fn variants(&self, id: u32) -> Vec<(Config, Value)> {
        ResourceSet::single(self).variants(id)
    }
}

/// Programmatic construction of tables for tests and tools.
#[cfg(test)]
pub(crate) mod build {
    use super::*;
    use crate::pool::build_pool;

    pub struct Res {
        pub type_id: u8,
        pub entry: u16,
        pub key: &'static str,
        pub config: Vec<u8>,  // raw ResTable_config bytes (>= 28)
        pub value: (u8, u32), // (type, data); string data = index into values
    }

    pub fn config_bytes(f: impl FnOnce(&mut [u8; 32])) -> Vec<u8> {
        let mut b = [0u8; 32];
        b[0] = 32;
        f(&mut b);
        b.to_vec()
    }

    /// One package 0x7f with the given type names and entries, UTF-16 pools.
    pub fn table(values: &[&str], types: &[&str], res: &[Res], sparse: bool) -> Vec<u8> {
        let value_pool = build_pool(values, true);
        let type_pool = build_pool(types, false);
        let keys: Vec<&str> = {
            let mut k: Vec<&str> = res.iter().map(|r| r.key).collect();
            k.dedup();
            k
        };
        let key_pool = build_pool(&keys, true);
        let mut pkg = Vec::new();
        let head = 288usize;
        pkg.extend_from_slice(&RES_TABLE_PACKAGE_TYPE.to_le_bytes());
        pkg.extend_from_slice(&(head as u16).to_le_bytes());
        pkg.extend_from_slice(&0u32.to_le_bytes()); // size patched
        pkg.extend_from_slice(&0x7fu32.to_le_bytes());
        let mut name = [0u8; 256];
        for (i, c) in "com.test".encode_utf16().enumerate() {
            name[i * 2..i * 2 + 2].copy_from_slice(&c.to_le_bytes());
        }
        pkg.extend_from_slice(&name);
        pkg.extend_from_slice(&(head as u32).to_le_bytes()); // typeStrings
        pkg.extend_from_slice(&0u32.to_le_bytes());
        pkg.extend_from_slice(&((head + type_pool.len()) as u32).to_le_bytes()); // keyStrings
        pkg.extend_from_slice(&0u32.to_le_bytes());
        pkg.extend_from_slice(&0u32.to_le_bytes()); // typeIdOffset
        assert_eq!(pkg.len(), head);
        pkg.extend_from_slice(&type_pool);
        pkg.extend_from_slice(&key_pool);
        let max_type = res.iter().map(|r| r.type_id).max().unwrap_or(0);
        for t in 1..=max_type {
            let rs: Vec<&Res> = res.iter().filter(|r| r.type_id == t).collect();
            if rs.is_empty() {
                continue;
            }
            let n = rs.iter().map(|r| r.entry).max().unwrap() as usize + 1;
            // spec
            pkg.extend_from_slice(&RES_TABLE_TYPE_SPEC_TYPE.to_le_bytes());
            pkg.extend_from_slice(&16u16.to_le_bytes());
            pkg.extend_from_slice(&((16 + 4 * n) as u32).to_le_bytes());
            pkg.extend_from_slice(&[t, 0, 0, 0]);
            pkg.extend_from_slice(&(n as u32).to_le_bytes());
            for _ in 0..n {
                pkg.extend_from_slice(&0u32.to_le_bytes());
            }
            // one type chunk per distinct config
            let mut cfgs: Vec<&Vec<u8>> = Vec::new();
            for r in &rs {
                if !cfgs.contains(&&r.config) {
                    cfgs.push(&r.config);
                }
            }
            for cfg in cfgs {
                let mine: Vec<&&Res> = rs.iter().filter(|r| &r.config == cfg).collect();
                let mut entries = Vec::new();
                let mut offs = vec![0xFFFF_FFFFu32; n];
                for r in &mine {
                    offs[r.entry as usize] = entries.len() as u32;
                    entries.extend_from_slice(&8u16.to_le_bytes());
                    entries.extend_from_slice(&0u16.to_le_bytes());
                    let k = keys.iter().position(|k| *k == r.key).unwrap() as u32;
                    entries.extend_from_slice(&k.to_le_bytes());
                    entries.extend_from_slice(&8u16.to_le_bytes());
                    entries.push(0);
                    entries.push(r.value.0);
                    entries.extend_from_slice(&r.value.1.to_le_bytes());
                }
                let head_t = 20 + cfg.len();
                let table_len = if sparse { mine.len() * 4 } else { n * 4 };
                let total = head_t + table_len + entries.len();
                pkg.extend_from_slice(&RES_TABLE_TYPE_TYPE.to_le_bytes());
                pkg.extend_from_slice(&(head_t as u16).to_le_bytes());
                pkg.extend_from_slice(&(total as u32).to_le_bytes());
                pkg.extend_from_slice(&[t, if sparse { 1 } else { 0 }, 0, 0]);
                pkg.extend_from_slice(&(if sparse { mine.len() } else { n } as u32).to_le_bytes());
                pkg.extend_from_slice(&((head_t + table_len) as u32).to_le_bytes());
                pkg.extend_from_slice(cfg);
                if sparse {
                    let mut ord: Vec<&&Res> = mine.clone();
                    ord.sort_by_key(|r| r.entry);
                    for r in ord {
                        pkg.extend_from_slice(&r.entry.to_le_bytes());
                        pkg.extend_from_slice(&((offs[r.entry as usize] / 4) as u16).to_le_bytes());
                    }
                } else {
                    for o in offs {
                        pkg.extend_from_slice(&o.to_le_bytes());
                    }
                }
                pkg.extend_from_slice(&entries);
            }
        }
        let psize = pkg.len() as u32;
        pkg[4..8].copy_from_slice(&psize.to_le_bytes());
        let total = 12 + value_pool.len() + pkg.len();
        let mut out = Vec::new();
        out.extend_from_slice(&RES_TABLE_TYPE.to_le_bytes());
        out.extend_from_slice(&12u16.to_le_bytes());
        out.extend_from_slice(&(total as u32).to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&value_pool);
        out.extend_from_slice(&pkg);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::build::*;
    use super::*;
    use crate::value::ty;

    fn sample(sparse: bool) -> Vec<u8> {
        let def = config_bytes(|_| {});
        let de = config_bytes(|b| {
            b[8] = b'd';
            b[9] = b'e';
        });
        let hdpi = config_bytes(|b| b[14] = 240);
        let xxhdpi = config_bytes(|b| {
            b[14] = 0xe0;
            b[15] = 1;
        });
        let night = config_bytes(|b| b[29] = 0x20);
        let v26 = config_bytes(|b| b[24] = 26);
        table(
            &[
                "Hello",
                "Hallo",
                "res/mipmap-hdpi/ic.png",
                "res/mipmap-xxhdpi/ic.png",
                "res/mipmap/ic_any.xml",
            ],
            &["string", "mipmap", "color"],
            &[
                Res {
                    type_id: 1,
                    entry: 0,
                    key: "greeting",
                    config: def.clone(),
                    value: (ty::STRING, 0),
                },
                Res {
                    type_id: 1,
                    entry: 0,
                    key: "greeting",
                    config: de,
                    value: (ty::STRING, 1),
                },
                Res {
                    type_id: 1,
                    entry: 1,
                    key: "alias",
                    config: def.clone(),
                    value: (ty::REFERENCE, 0x7f010000),
                },
                Res {
                    type_id: 2,
                    entry: 0,
                    key: "ic",
                    config: hdpi,
                    value: (ty::STRING, 2),
                },
                Res {
                    type_id: 2,
                    entry: 0,
                    key: "ic",
                    config: xxhdpi,
                    value: (ty::STRING, 3),
                },
                Res {
                    type_id: 2,
                    entry: 0,
                    key: "ic",
                    config: v26,
                    value: (ty::STRING, 4),
                },
                Res {
                    type_id: 3,
                    entry: 0,
                    key: "bg",
                    config: def,
                    value: (ty::INT_COLOR_ARGB8, 0xff112233),
                },
                Res {
                    type_id: 3,
                    entry: 0,
                    key: "bg",
                    config: night,
                    value: (ty::INT_COLOR_ARGB8, 0xff000000),
                },
            ],
            sparse,
        )
    }

    #[test]
    fn lookups_dense_and_sparse() {
        for sparse in [false, true] {
            let t = ResourceTable::parse(&sample(sparse)).unwrap();
            assert_eq!(t.packages().len(), 1);
            assert_eq!(t.packages()[0].name, "com.test");
            assert_eq!(t.packages()[0].type_name(2), Some("mipmap"));
            let en = Config::phone(480, 33).with_locale("en-US");
            let de = Config::phone(480, 33).with_locale("de-DE");
            assert_eq!(
                t.resolve(0x7f010000, &en),
                Some(Value::String("Hello".into()))
            );
            assert_eq!(
                t.resolve(0x7f010000, &de),
                Some(Value::String("Hallo".into()))
            );
            // reference chain
            assert_eq!(
                t.resolve(0x7f010001, &de),
                Some(Value::String("Hallo".into()))
            );
            assert_eq!(
                t.string(&Value::Reference(0x7f010001), &en).as_deref(),
                Some("Hello")
            );
            // density + sdk: sdk 26 any-density xml beats xxhdpi? v26 has density 0 (mdpi): xxhdpi wins on density
            assert_eq!(
                t.file_path(0x7f020000, &en).as_deref(),
                Some("res/mipmap-xxhdpi/ic.png")
            );
            let hd = Config::phone(240, 33);
            assert_eq!(
                t.file_path(0x7f020000, &hd).as_deref(),
                Some("res/mipmap-hdpi/ic.png")
            );
            let old = Config::phone(480, 21);
            assert_eq!(
                t.file_path(0x7f020000, &old).as_deref(),
                Some("res/mipmap-xxhdpi/ic.png")
            );
            // night mode
            let night = Config::phone(480, 33).with_night(true);
            assert_eq!(
                t.resolve(0x7f030000, &night),
                Some(Value::Color(ty::INT_COLOR_ARGB8, 0xff000000))
            );
            assert_eq!(
                t.resolve(0x7f030000, &en),
                Some(Value::Color(ty::INT_COLOR_ARGB8, 0xff112233))
            );
            assert_eq!(t.resolve(0x7f040000, &en), None);
            // names
            assert_eq!(
                t.resource_name(0x7f010000).unwrap().to_string(),
                "com.test:string/greeting"
            );
            assert_eq!(t.find_id("string/greeting"), Some(0x7f010000));
            assert_eq!(t.find_id("@com.test:mipmap/ic"), Some(0x7f020000));
            assert_eq!(t.all_ids().len(), 4);
            assert_eq!(t.variants(0x7f020000).len(), 3);
            assert!(t.dump().contains("0x7f010000 string/greeting"));
        }
    }

    /// Two packages with the same id in one table, and a staged alias chunk: the framework's
    /// resources.arsc looks like this (seven `android` packages; `watch` variants of finalized
    /// resources live under their staged ids in the extra ones).
    #[test]
    fn same_id_packages_and_staged_aliases() {
        let def = config_bytes(|_| {});
        let watch = config_bytes(|b| b[29] = 6); // uiMode type watch
        // package 1: string/final (type 1) with a default value
        let t1 = table(
            &["default"],
            &["string"],
            &[Res {
                type_id: 1,
                entry: 0,
                key: "final",
                config: def,
                value: (ty::STRING, 0),
            }],
            false,
        );
        // package 2: type 2 entry 0, the staged id of string/final, with a watch variant
        let t2 = table(
            &["on watch"],
            &["string", "string"],
            &[Res {
                type_id: 2,
                entry: 0,
                key: "final",
                config: watch,
                value: (ty::STRING, 0),
            }],
            false,
        );
        let pkg_of = |t: &[u8]| -> Vec<u8> {
            let pool = u32::from_le_bytes(t[16..20].try_into().unwrap()) as usize;
            t[12 + pool..].to_vec()
        };
        let pool1 = u32::from_le_bytes(t1[16..20].try_into().unwrap()) as usize;
        let mut pkg1 = pkg_of(&t1);
        // staged alias chunk: 0x7f020000 -> 0x7f010000
        let mut alias = Vec::new();
        alias.extend_from_slice(&RES_TABLE_STAGED_ALIAS_TYPE.to_le_bytes());
        alias.extend_from_slice(&12u16.to_le_bytes());
        alias.extend_from_slice(&20u32.to_le_bytes());
        alias.extend_from_slice(&1u32.to_le_bytes());
        alias.extend_from_slice(&0x7f02_0000u32.to_le_bytes());
        alias.extend_from_slice(&0x7f01_0000u32.to_le_bytes());
        pkg1.extend_from_slice(&alias);
        let n = pkg1.len() as u32;
        pkg1[4..8].copy_from_slice(&n.to_le_bytes());
        let pkg2 = pkg_of(&t2);
        let mut out = Vec::new();
        out.extend_from_slice(&t1[..12 + pool1]);
        out.extend_from_slice(&pkg1);
        out.extend_from_slice(&pkg2);
        let total = out.len() as u32;
        out[4..8].copy_from_slice(&total.to_le_bytes());
        out[8..12].copy_from_slice(&2u32.to_le_bytes());
        let t = ResourceTable::parse(&out).unwrap();
        assert_eq!(t.packages().len(), 2);
        assert!(t.packages()[0].staged_aliases.contains_key(&0x7f02_0000));
        let phone = Config::phone(160, 33);
        // the staged id resolves to the final one
        assert_eq!(
            t.resolve(0x7f02_0000, &phone),
            t.resolve(0x7f01_0000, &phone)
        );
        assert_eq!(
            t.resolve(0x7f01_0000, &phone),
            Some(Value::String("default".into()))
        );
        // the watch variant stored under the staged id is a variant of the final id
        let all = t.entries_for(0x7f01_0000).unwrap();
        assert_eq!(all.len(), 2, "{all:?}");
        assert_eq!(all[1].config.ui_mode & 0xf, 6);
        let watch_dev = Config::phone(160, 33).with_ui_type(6);
        assert!(
            t.entry(0x7f01_0000, &watch_dev)
                .unwrap()
                .unwrap()
                .config
                .ui_mode
                & 0xf
                == 6
        );
        assert_eq!(t.resource_name(0x7f02_0000).unwrap().entry, "final");
        // staged ids are not listed as resources of their own
        assert_eq!(t.all_ids(), vec![0x7f01_0000]);
    }

    #[test]
    fn reference_cycle_terminates() {
        let def = config_bytes(|_| {});
        let b = table(
            &[],
            &["x"],
            &[
                Res {
                    type_id: 1,
                    entry: 0,
                    key: "a",
                    config: def.clone(),
                    value: (ty::REFERENCE, 0x7f010001),
                },
                Res {
                    type_id: 1,
                    entry: 1,
                    key: "b",
                    config: def,
                    value: (ty::REFERENCE, 0x7f010000),
                },
            ],
            false,
        );
        let t = ResourceTable::parse(&b).unwrap();
        assert_eq!(t.resolve(0x7f010000, &Config::phone(160, 30)), None);
    }

    #[test]
    fn mutated_input_never_panics() {
        let b = sample(false);
        for n in 0..b.len() {
            let _ = ResourceTable::parse(&b[..n]).map(|t| t.all_ids());
        }
        for i in 0..b.len() {
            for v in [0u8, 0xff, 0x80, 1] {
                let mut m = b.clone();
                m[i] = v;
                if let Ok(t) = ResourceTable::parse(&m) {
                    let c = Config::phone(480, 33);
                    for id in t.all_ids() {
                        let _ = t.resolve(id, &c);
                        let _ = t.entries_for(id);
                    }
                    let _ = t.dump();
                }
            }
        }
    }
}

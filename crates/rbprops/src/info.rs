//! The `property_info` file: a serialized trie that maps a property name to its SELinux context
//! (which selects the prop_area file) and its type (used by the property service for checks).
//!
//! Format and algorithms mirror AOSP `system/core/property_service/`:
//! `libpropertyinfoserializer/{trie_builder,trie_serializer,trie_node_arena,property_info_file}.cpp`
//! (writer, plus the `.proto`-free line parser) and `libpropertyinfoparser/property_info_parser.cpp`
//! (reader, used by bionic). Everything is little endian, 4-byte aligned:
//!
//! ```text
//! PropertyInfoAreaHeader { current_version=1, minimum_supported_version=1, size,
//!                          contexts_offset, types_offset, root_offset }       (24 bytes)
//! contexts: u32 count, u32 string_offset[count] (sorted), NUL-terminated strings
//! types:    same
//! TrieNodeInternal { property_entry, num_child_nodes, child_nodes,
//!                    num_prefixes, prefix_entries, num_exact_matches, exact_match_entries }  (28 bytes)
//! PropertyEntry { name_offset, namelen, context_index, type_index }               (16 bytes)
//! ```

use std::collections::BTreeSet;

/// `~0u`: "no context / no type" in a [`PropertyEntry`](self).
pub const NONE: u32 = u32::MAX;

/// Default context of `CreateSerializedPropertyInfo` (property_service.cpp).
pub const DEFAULT_CONTEXT: &str = "u:object_r:default_prop:s0";
/// Default type of `CreateSerializedPropertyInfo`.
pub const DEFAULT_TYPE: &str = "string";

/// One line of a `*_property_contexts` file (`PropertyInfoEntry`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PropertyInfoEntry {
    pub name: String,
    pub context: String,
    /// Space separated type ("string", "bool", "int", "uint", "double", "size", "enum a b c"), or "".
    pub type_: String,
    pub exact: bool,
}

impl PropertyInfoEntry {
    pub fn prefix(name: &str, context: &str, type_: &str) -> Self {
        Self { name: name.into(), context: context.into(), type_: type_.into(), exact: false }
    }

    pub fn exact(name: &str, context: &str, type_: &str) -> Self {
        Self { name: name.into(), context: context.into(), type_: type_.into(), exact: true }
    }
}

// ------------------------------------------------------------------------------ text format

fn is_type_valid(parts: &[&str]) -> bool {
    match parts.first() {
        None => false,
        Some(&"enum") => parts.len() > 1,
        Some(t) => parts.len() == 1 && ["string", "bool", "int", "uint", "double", "size"].contains(t),
    }
}

/// `ParsePropertyInfoFile`: parse the contents of a property_contexts file. Bad lines are
/// reported in the second vector and skipped (init logs them and carries on).
/// `require_prefix_or_exact` is true for vendors at Android R or newer.
pub fn parse_property_info_file(
    contents: &str,
    require_prefix_or_exact: bool,
) -> (Vec<PropertyInfoEntry>, Vec<String>) {
    let mut out = Vec::new();
    let mut errors = Vec::new();
    for line in contents.split('\n') {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut tok = line.split_ascii_whitespace();
        let Some(property) = tok.next() else { continue };
        let Some(context) = tok.next() else {
            errors.push(format!("Did not find a context entry in '{line}'"));
            continue;
        };
        let match_op = tok.next().unwrap_or("");
        let types: Vec<&str> = tok.collect();
        let exact = match_op == "exact";
        if match_op != "exact" && match_op != "prefix" && !match_op.is_empty() && require_prefix_or_exact {
            errors.push(format!(
                "Match operation '{match_op}' is not valid: must be either 'prefix' or 'exact'"
            ));
            continue;
        }
        if !types.is_empty() && !is_type_valid(&types) {
            errors.push(format!("Type '{}' is not valid", types.join(" ")));
            continue;
        }
        out.push(PropertyInfoEntry {
            name: property.to_string(),
            context: context.to_string(),
            type_: types.join(" "),
            exact,
        });
    }
    (out, errors)
}

// ------------------------------------------------------------------------------ trie builder

#[derive(Default)]
struct BuilderNode {
    name: String,
    context: Option<String>,
    type_: Option<String>,
    children: Vec<BuilderNode>,
    prefixes: Vec<(String, String, String)>,
    exact: Vec<(String, String, String)>,
}

struct Builder {
    root: BuilderNode,
    contexts: BTreeSet<String>,
    types: BTreeSet<String>,
}

impl Builder {
    fn new(default_context: &str, default_type: &str) -> Self {
        let mut b = Builder {
            root: BuilderNode { name: "root".into(), ..Default::default() },
            contexts: BTreeSet::new(),
            types: BTreeSet::new(),
        };
        b.contexts.insert(default_context.into());
        b.types.insert(default_type.into());
        b.root.context = Some(default_context.into());
        b.root.type_ = Some(default_type.into());
        b
    }

    /// `TrieBuilder::AddToTrie`.
    fn add(&mut self, e: &PropertyInfoEntry) -> Result<(), String> {
        self.contexts.insert(e.context.clone());
        self.types.insert(e.type_.clone());
        let mut pieces: Vec<&str> = e.name.split('.').collect();
        let ends_with_dot = pieces.last().is_some_and(|p| p.is_empty());
        if ends_with_dot {
            pieces.pop();
        }
        if pieces.is_empty() {
            return Err(format!("Empty property name '{}'", e.name));
        }
        let mut cur = &mut self.root;
        while pieces.len() > 1 {
            let piece = pieces.remove(0);
            let idx = match cur.children.iter().position(|c| c.name == piece) {
                Some(i) => i,
                None => {
                    cur.children.push(BuilderNode { name: piece.into(), ..Default::default() });
                    cur.children.len() - 1
                }
            };
            cur = &mut cur.children[idx];
        }
        let last = pieces[0];
        let entry = (last.to_string(), e.context.clone(), e.type_.clone());
        if e.exact {
            if cur.exact.iter().any(|x| x.0 == last) {
                return Err(format!("Duplicate exact match detected for '{}'", e.name));
            }
            cur.exact.push(entry);
        } else if !ends_with_dot {
            if cur.prefixes.iter().any(|x| x.0 == last) {
                return Err(format!("Duplicate prefix match detected for '{}'", e.name));
            }
            cur.prefixes.push(entry);
        } else {
            let idx = match cur.children.iter().position(|c| c.name == last) {
                Some(i) => i,
                None => {
                    cur.children.push(BuilderNode { name: last.into(), ..Default::default() });
                    cur.children.len() - 1
                }
            };
            let child = &mut cur.children[idx];
            if child.context.is_some() || child.type_.is_some() {
                return Err(format!("Duplicate prefix match detected for '{}'", e.name));
            }
            child.context = Some(e.context.clone());
            child.type_ = Some(e.type_.clone());
        }
        Ok(())
    }
}

// ------------------------------------------------------------------------------ serializer

struct Arena {
    data: Vec<u8>,
}

impl Arena {
    /// `AllocateData`: zeroed, rounded up to 4; returns the offset.
    fn alloc(&mut self, size: usize) -> u32 {
        let off = self.data.len();
        self.data.resize(off + ((size + 3) & !3), 0);
        off as u32
    }

    fn put_u32(&mut self, off: u32, v: u32) {
        self.data[off as usize..off as usize + 4].copy_from_slice(&v.to_le_bytes());
    }

    fn string(&mut self, s: &str) -> u32 {
        let off = self.alloc(s.len() + 1);
        self.data[off as usize..off as usize + s.len()].copy_from_slice(s.as_bytes());
        off
    }

    fn strings(&mut self, set: &BTreeSet<String>) {
        let n = self.alloc(4);
        self.put_u32(n, set.len() as u32);
        let arr = self.alloc(4 * set.len());
        for (i, s) in set.iter().enumerate() {
            let so = self.string(s);
            self.put_u32(arr + 4 * i as u32, so);
        }
    }
}

struct Serializer<'a> {
    arena: Arena,
    contexts: &'a BTreeSet<String>,
    types: &'a BTreeSet<String>,
}

impl Serializer<'_> {
    fn index_of(set: &BTreeSet<String>, s: &Option<String>) -> u32 {
        match s {
            Some(s) if !s.is_empty() => set.iter().position(|x| x == s).map_or(NONE, |i| i as u32),
            _ => NONE,
        }
    }

    /// `TrieSerializer::WritePropertyEntry`.
    fn entry(&mut self, name: &str, ctx: &Option<String>, ty: &Option<String>) -> u32 {
        let ci = Self::index_of(self.contexts, ctx);
        let ti = Self::index_of(self.types, ty);
        let off = self.arena.alloc(16);
        let name_off = self.arena.string(name);
        self.arena.put_u32(off, name_off);
        self.arena.put_u32(off + 4, name.len() as u32);
        self.arena.put_u32(off + 8, ci);
        self.arena.put_u32(off + 12, ti);
        off
    }

    /// `TrieSerializer::WriteTrieNode`.
    fn node(&mut self, n: &BuilderNode) -> u32 {
        let off = self.arena.alloc(28);
        let pe = self.entry(&n.name, &n.context, &n.type_);
        self.arena.put_u32(off, pe);

        // prefixes: descending length (std::sort is not stable in the original; ties are
        // impossible to order meaningfully, we keep insertion order)
        let mut prefixes: Vec<&(String, String, String)> = n.prefixes.iter().collect();
        prefixes.sort_by(|a, b| b.0.len().cmp(&a.0.len()));
        self.arena.put_u32(off + 12, prefixes.len() as u32);
        let parr = self.arena.alloc(4 * prefixes.len());
        self.arena.put_u32(off + 16, parr);
        for (i, p) in prefixes.iter().enumerate() {
            let e = self.entry(&p.0, &Some(p.1.clone()), &Some(p.2.clone()));
            self.arena.put_u32(parr + 4 * i as u32, e);
        }

        // exact matches: alphabetical
        let mut exact: Vec<&(String, String, String)> = n.exact.iter().collect();
        exact.sort_by(|a, b| a.0.cmp(&b.0));
        self.arena.put_u32(off + 20, exact.len() as u32);
        let earr = self.arena.alloc(4 * exact.len());
        self.arena.put_u32(off + 24, earr);
        for (i, p) in exact.iter().enumerate() {
            let e = self.entry(&p.0, &Some(p.1.clone()), &Some(p.2.clone()));
            self.arena.put_u32(earr + 4 * i as u32, e);
        }

        // children: alphabetical (byte order, like std::string operator<)
        let mut children: Vec<&BuilderNode> = n.children.iter().collect();
        children.sort_by(|a, b| a.name.cmp(&b.name));
        self.arena.put_u32(off + 4, children.len() as u32);
        let carr = self.arena.alloc(4 * children.len());
        self.arena.put_u32(off + 8, carr);
        for (i, c) in children.iter().enumerate() {
            let co = self.node(c);
            self.arena.put_u32(carr + 4 * i as u32, co);
        }
        off
    }
}

/// `BuildTrie`: serialize a list of entries into the `property_info` file contents.
pub fn build_trie(
    entries: &[PropertyInfoEntry],
    default_context: &str,
    default_type: &str,
) -> Result<Vec<u8>, String> {
    let mut b = Builder::new(default_context, default_type);
    for e in entries {
        b.add(e)?;
    }
    let mut s = Serializer { arena: Arena { data: Vec::new() }, contexts: &b.contexts, types: &b.types };
    let header = s.arena.alloc(24);
    s.arena.put_u32(header, 1); // current_version
    s.arena.put_u32(header + 4, 1); // minimum_supported_version
    let contexts_offset = s.arena.data.len() as u32;
    s.arena.put_u32(header + 12, contexts_offset);
    let ctx = b.contexts.clone();
    s.arena.strings(&ctx);
    let types_offset = s.arena.data.len() as u32;
    s.arena.put_u32(header + 16, types_offset);
    let ty = b.types.clone();
    s.arena.strings(&ty);
    let root = s.node(&b.root);
    s.arena.put_u32(header + 20, root);
    let size = s.arena.data.len() as u32;
    s.arena.put_u32(header + 8, size);
    Ok(s.arena.data)
}

// ------------------------------------------------------------------------------ parser

/// A parsed (borrowed or owned) `property_info` file. All accessors are bounds checked: a
/// corrupt file yields `None`/[`NONE`], never a panic.
#[derive(Clone, Debug)]
pub struct PropertyInfoArea {
    data: Vec<u8>,
}

/// strncmp semantics on a possibly shorter NUL-terminated `a`.
fn strncmp(a: &[u8], b: &[u8], n: usize) -> i32 {
    for i in 0..n {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        if x != y {
            return x as i32 - y as i32;
        }
        if x == 0 {
            return 0;
        }
    }
    0
}

impl PropertyInfoArea {
    /// Validate what `PropertyInfoAreaFile::LoadPath` validates (size field equals the length,
    /// `minimum_supported_version <= 1`) and keep a copy.
    pub fn parse(data: &[u8]) -> Result<Self, &'static str> {
        if data.len() < 24 {
            return Err("property_info too small");
        }
        let a = PropertyInfoArea { data: data.to_vec() };
        if a.u32(4) == Some(NONE) || a.u32(4).is_none_or(|v| v > 1) {
            return Err("property_info needs a newer parser");
        }
        if a.u32(8) != Some(data.len() as u32) {
            return Err("property_info size mismatch");
        }
        // Make sure the three table roots are readable.
        a.num_contexts().ok_or("bad contexts table")?;
        a.num_types().ok_or("bad types table")?;
        a.root().ok_or("bad root node")?;
        Ok(a)
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.data
    }

    fn u32(&self, off: u32) -> Option<u32> {
        let o = off as usize;
        let b = self.data.get(o..o.checked_add(4)?)?;
        Some(u32::from_le_bytes(b.try_into().ok()?))
    }

    fn cstr(&self, off: u32) -> Option<&[u8]> {
        let rest = self.data.get(off as usize..)?;
        let n = rest.iter().position(|&b| b == 0)?;
        Some(&rest[..n])
    }

    fn contexts_offset(&self) -> u32 {
        self.u32(12).unwrap_or(NONE)
    }

    fn types_offset(&self) -> u32 {
        self.u32(16).unwrap_or(NONE)
    }

    pub fn num_contexts(&self) -> Option<u32> {
        self.u32(self.contexts_offset()).map(|c| self.cap(c))
    }

    pub fn num_types(&self) -> Option<u32> {
        self.u32(self.types_offset()).map(|c| self.cap(c))
    }

    fn string_at(&self, table: u32, i: u32) -> Option<&str> {
        let n = self.cap(self.u32(table)?);
        if i >= n {
            return None;
        }
        let so = self.u32(table.checked_add(4)?.checked_add(i.checked_mul(4)?)?)?;
        std::str::from_utf8(self.cstr(so)?).ok()
    }

    /// Context string for an index returned by [`get_indexes`](Self::get_indexes).
    pub fn context(&self, i: u32) -> Option<&str> {
        self.string_at(self.contexts_offset(), i)
    }

    /// Type string for an index.
    pub fn type_(&self, i: u32) -> Option<&str> {
        self.string_at(self.types_offset(), i)
    }

    /// All context strings in index order (one prop_area file each).
    pub fn contexts(&self) -> Vec<String> {
        (0..self.num_contexts().unwrap_or(0)).filter_map(|i| self.context(i).map(String::from)).collect()
    }

    fn root(&self) -> Option<u32> {
        let r = self.u32(20)?;
        self.u32(r)?; // make sure it is inside
        Some(r)
    }

    // trie node field accessors (TrieNodeInternal)
    fn n_entry(&self, n: u32) -> Option<u32> {
        self.u32(n)
    }
    /// Counts come from the (possibly corrupt) file: never trust more entries than there are
    /// words in the file, or a hostile count would make a lookup run for billions of steps.
    fn cap(&self, n: u32) -> u32 {
        n.min((self.data.len() / 4) as u32)
    }
    fn n_num_children(&self, n: u32) -> Option<u32> {
        self.u32(n + 4).map(|c| self.cap(c))
    }
    fn n_child(&self, n: u32, i: u32) -> Option<u32> {
        let arr = self.u32(n + 8)?;
        self.u32(arr.checked_add(i.checked_mul(4)?)?)
    }
    fn n_num_prefixes(&self, n: u32) -> Option<u32> {
        self.u32(n + 12).map(|c| self.cap(c))
    }
    fn n_prefix(&self, n: u32, i: u32) -> Option<u32> {
        let arr = self.u32(n + 16)?;
        self.u32(arr.checked_add(i.checked_mul(4)?)?)
    }
    fn n_num_exact(&self, n: u32) -> Option<u32> {
        self.u32(n + 20).map(|c| self.cap(c))
    }
    fn n_exact(&self, n: u32, i: u32) -> Option<u32> {
        let arr = self.u32(n + 24)?;
        self.u32(arr.checked_add(i.checked_mul(4)?)?)
    }

    // PropertyEntry
    fn e_name(&self, e: u32) -> Option<&[u8]> {
        self.cstr(self.u32(e)?)
    }
    fn e_namelen(&self, e: u32) -> Option<u32> {
        self.u32(e + 4)
    }
    fn e_context(&self, e: u32) -> Option<u32> {
        self.u32(e + 8)
    }
    fn e_type(&self, e: u32) -> Option<u32> {
        self.u32(e + 12)
    }

    /// `TrieNode::FindChildForString`: binary search of the sorted children.
    fn find_child(&self, node: u32, name: &[u8]) -> Option<u32> {
        let (mut bottom, mut top) = (0i64, self.n_num_children(node)? as i64 - 1);
        while top >= bottom {
            let search = (top + bottom) / 2;
            let child = self.n_child(node, search as u32)?;
            let child_name = self.e_name(self.n_entry(child)?)?;
            let mut cmp = strncmp(child_name, name, name.len());
            if cmp == 0 && child_name.len() > name.len() {
                cmp = 1; // matched only a prefix of the child's name
            }
            match cmp {
                0 => return Some(child),
                c if c < 0 => bottom = search + 1,
                _ => top = search - 1,
            }
        }
        None
    }

    /// `CheckPrefixMatch`.
    fn check_prefix(&self, remaining: &[u8], node: u32, ctx: &mut u32, ty: &mut u32) {
        let n = self.n_num_prefixes(node).unwrap_or(0);
        for i in 0..n {
            let Some(e) = self.n_prefix(node, i) else { return };
            let (Some(plen), Some(pname)) = (self.e_namelen(e), self.e_name(e)) else { return };
            if plen as usize > remaining.len() {
                continue;
            }
            if remaining.starts_with(&pname[..(plen as usize).min(pname.len())]) {
                if let Some(c) = self.e_context(e).filter(|&c| c != NONE) {
                    *ctx = c;
                }
                if let Some(t) = self.e_type(e).filter(|&t| t != NONE) {
                    *ty = t;
                }
                return;
            }
        }
    }

    /// `GetPropertyInfoIndexes`: `(context_index, type_index)`, [`NONE`] when unmatched.
    pub fn get_indexes(&self, name: &str) -> (u32, u32) {
        let mut ret_ctx = NONE;
        let mut ret_ty = NONE;
        let mut remaining = name.as_bytes();
        let Some(mut node) = self.root() else { return (NONE, NONE) };
        loop {
            let sep = remaining.iter().position(|&b| b == b'.');
            if let Some(entry) = self.n_entry(node) {
                if let Some(c) = self.e_context(entry).filter(|&c| c != NONE) {
                    ret_ctx = c;
                }
                if let Some(t) = self.e_type(entry).filter(|&t| t != NONE) {
                    ret_ty = t;
                }
            }
            self.check_prefix(remaining, node, &mut ret_ctx, &mut ret_ty);
            let Some(i) = sep else { break };
            match self.find_child(node, &remaining[..i]) {
                Some(child) => {
                    node = child;
                    remaining = &remaining[i + 1..];
                }
                None => break,
            }
        }
        // exact matches at the node we reached
        for i in 0..self.n_num_exact(node).unwrap_or(0) {
            let Some(e) = self.n_exact(node, i) else { break };
            if self.e_name(e) == Some(remaining) {
                let c = self.e_context(e).filter(|&c| c != NONE).unwrap_or(ret_ctx);
                let t = self.e_type(e).filter(|&t| t != NONE).unwrap_or(ret_ty);
                return (c, t);
            }
        }
        self.check_prefix(remaining, node, &mut ret_ctx, &mut ret_ty);
        (ret_ctx, ret_ty)
    }

    /// `GetPropertyInfo`: `(context, type)` strings.
    pub fn get(&self, name: &str) -> (Option<&str>, Option<&str>) {
        let (c, t) = self.get_indexes(name);
        (self.context(c), self.type_(t))
    }
}

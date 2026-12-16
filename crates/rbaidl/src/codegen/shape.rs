//! Classifying AIDL types into the shapes the Java backend marshals, and the Rust types for them.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};

use crate::ast::*;
use crate::config::{Config, Mapping};
use crate::tree::{Def, Resolved, Scope, SourceTree};

use super::names;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Prim {
    Byte,
    Int,
    Long,
}

/// One value: what a single occurrence of a type on the wire is.
#[derive(Debug, Clone, PartialEq)]
pub enum Elem {
    Bool,
    Byte,
    Char,
    Int,
    Long,
    Float,
    Double,
    /// An enum, on the wire as its backing primitive. `canon` is set when we generate it.
    Enum { rust: String, prim: Prim, canon: Option<String> },
    Str,
    CharSeq,
    /// `IBinder` or an interface.
    Binder,
    /// `FileDescriptor`
    RawFd,
    /// `ParcelFileDescriptor`
    Pfd,
    /// A parcelable (structured, union, mapped): `writeTypedObject`. `canon` is set when we generate it.
    Parcel { rust: String, canon: Option<String>, default: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wrap {
    Scalar,
    /// `T[]`
    Array,
    /// `List<T>`
    List,
    /// `Map<String, T>`
    Map,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Shape {
    pub elem: Elem,
    pub wrap: Wrap,
    pub nullable: bool,
}

impl Elem {
    pub fn is_prim(&self) -> bool {
        matches!(self, Elem::Bool | Elem::Byte | Elem::Char | Elem::Int | Elem::Long | Elem::Float | Elem::Double)
    }
    /// Copy types passed by value.
    pub fn is_copy(&self) -> bool {
        self.is_prim() || matches!(self, Elem::Enum { .. })
    }
    /// Can be null on the wire.
    pub fn has_null(&self) -> bool {
        matches!(self, Elem::Str | Elem::CharSeq | Elem::Binder | Elem::Pfd | Elem::Parcel { .. })
    }
    /// No `Default` (a struct field of this type is an `Option`).
    pub fn no_default(&self) -> bool {
        match self {
            Elem::Binder | Elem::RawFd | Elem::Pfd => true,
            Elem::Parcel { default, .. } => !default,
            _ => false,
        }
    }
    pub fn generated_canon(&self) -> Option<&str> {
        match self {
            Elem::Enum { canon, .. } | Elem::Parcel { canon, .. } => canon.as_deref(),
            _ => None,
        }
    }
}

impl Shape {
    pub fn scalar(elem: Elem) -> Shape {
        Shape { elem, wrap: Wrap::Scalar, nullable: false }
    }
}

/// The parts of a type blocking its marshalling, as reported by `--report`.
pub type Blockers = Vec<String>;

pub struct Cx<'a> {
    pub tree: &'a SourceTree,
    pub cfg: &'a Config,
    pub layout: super::Layout,
    memo: RefCell<HashMap<String, Result<(), Blockers>>>,
    busy: RefCell<HashSet<String>>,
}

impl<'a> Cx<'a> {
    pub fn new(tree: &'a SourceTree, cfg: &'a Config) -> Cx<'a> {
        Cx {
            tree,
            cfg,
            layout: super::Layout::new(tree),
            memo: RefCell::new(HashMap::new()),
            busy: RefCell::new(HashSet::new()),
        }
    }

    /// The Rust path of a generated type, as written from another generated file.
    pub fn type_path(&self, canon: &str) -> String {
        let Some(def) = self.tree.lookup(canon) else { return format!("/*{canon}*/") };
        let top = def.chain[0];
        let top_canon = SourceTree::canon_of_chain(def.doc, &def.chain[..1]);
        let module = self.layout.module_of(&top_canon);
        let mut s = self.cfg.crate_path.clone();
        for seg in def.doc.package.split('.').filter(|x| !x.is_empty()) {
            s.push_str("::");
            s.push_str(&names::ident(seg));
        }
        s.push_str("::");
        s.push_str(&module);
        s.push_str("::");
        s.push_str(&self.local_name(&def));
        let _ = top;
        s
    }

    /// The identifier of a generated type inside its module.
    pub fn local_name(&self, def: &Def<'_>) -> String {
        if def.chain.len() == 1 {
            return names::type_ident(&def.chain[0].name);
        }
        let parts: Vec<&str> = def.chain[1..].iter().map(|d| d.name.as_str()).collect();
        let n = names::type_ident(&parts.join("_"));
        if n == names::type_ident(&def.chain[0].name) {
            format!("{n}_")
        } else {
            n
        }
    }

    pub fn is_skipped(&self, canon: &str) -> bool {
        self.cfg.skip_types.contains(canon)
    }

    // ---- classification --------------------------------------------------------

    pub fn classify(&self, scope: &Scope<'a>, t: &TypeRef) -> Result<Shape, Blockers> {
        let mut sh = self.classify_raw(scope, t)?;
        // `@nullable` means nothing for primitives, enums, `FileDescriptor`
        if sh.wrap == Wrap::Scalar && !sh.elem.has_null() {
            sh.nullable = false;
        }
        Ok(sh)
    }

    fn classify_raw(&self, scope: &Scope<'a>, t: &TypeRef) -> Result<Shape, Blockers> {
        let nullable = t.is_nullable();
        if t.dims.len() > 1 || t.dims.iter().any(|d| matches!(d, Dim::Fixed(_))) {
            return Err(vec!["<fixed-size or multi-dimensional array>".into()]);
        }
        let array = !t.dims.is_empty();
        let res = self.tree.resolve(scope, &t.name);
        match &res {
            Resolved::Builtin("List") => {
                if array {
                    return Err(vec!["<List[]>".into()]);
                }
                if t.args.len() != 1 {
                    return Err(vec!["<raw List>".into()]);
                }
                let e = self.generic_elem(scope, &t.args[0], false)?;
                return Ok(Shape { elem: e, wrap: Wrap::List, nullable });
            }
            Resolved::Builtin("Map") => {
                if array {
                    return Err(vec!["<Map[]>".into()]);
                }
                if t.args.len() != 2 {
                    return Err(vec!["<raw Map>".into()]);
                }
                match self.tree.resolve(scope, &t.args[0].name) {
                    Resolved::Builtin("String") if t.args[0].dims.is_empty() => {}
                    _ => return Err(vec!["<Map with non-String keys>".into()]),
                }
                let e = self.generic_elem(scope, &t.args[1], true)?;
                return Ok(Shape { elem: e, wrap: Wrap::Map, nullable });
            }
            _ => {}
        }
        if !t.args.is_empty() {
            // a mapped Rust type stands for the parcelable whatever its type arguments are (the wire format has none)
            let mapped = match &res {
                Resolved::Defined(n) | Resolved::Unresolved(n) => self.cfg.mappings.contains_key(n),
                Resolved::Builtin(_) => false,
            };
            if !mapped {
                return Err(vec![format!("<generic {}>", t.name)]);
            }
        }
        let elem = self.elem_of(scope, &res)?;
        if array && matches!(elem, Elem::CharSeq) {
            return Err(vec!["<CharSequence[]>".into()]); // the Java backend has no rule for it either
        }
        let wrap = if array { Wrap::Array } else { Wrap::Scalar };
        Ok(Shape { elem, wrap, nullable })
    }

    /// The element of `List<T>` / the value of `Map<String, T>`.
    fn generic_elem(&self, scope: &Scope<'a>, t: &TypeRef, is_map: bool) -> Result<Elem, Blockers> {
        if !t.dims.is_empty() || !t.args.is_empty() {
            return Err(vec!["<nested generic or array element>".into()]);
        }
        let res = self.tree.resolve(scope, &t.name);
        let e = self.elem_of(scope, &res)?;
        let ok = match &e {
            Elem::Str | Elem::Binder | Elem::Pfd | Elem::Parcel { .. } => true,
            Elem::CharSeq => is_map,
            _ => false,
        };
        if ok {
            Ok(e)
        } else {
            Err(vec![format!("<{} of {}>", if is_map { "Map" } else { "List" }, t.name)])
        }
    }

    fn elem_of(&self, scope: &Scope<'a>, res: &Resolved) -> Result<Elem, Blockers> {
        match res {
            Resolved::Builtin(b) => Ok(match *b {
                "boolean" => Elem::Bool,
                "byte" => Elem::Byte,
                "char" => Elem::Char,
                "int" => Elem::Int,
                "long" => Elem::Long,
                "float" => Elem::Float,
                "double" => Elem::Double,
                "String" => Elem::Str,
                "CharSequence" => Elem::CharSeq,
                "IBinder" => Elem::Binder,
                "FileDescriptor" => Elem::RawFd,
                "ParcelFileDescriptor" => Elem::Pfd,
                // UNVERIFIED: ParcelableHolder (a stability int + length-prefixed parcel) is not marshalled
                "ParcelableHolder" => return Err(vec!["ParcelableHolder".into()]),
                "void" => return Err(vec!["<void>".into()]),
                other => return Err(vec![format!("<{other}>")]),
            }),
            Resolved::Defined(canon) => {
                if self.is_skipped(canon) {
                    return Err(vec![format!("<skipped {canon}>")]);
                }
                if let Some(m) = self.cfg.mappings.get(canon) {
                    return Ok(self.mapped(canon, m));
                }
                let def = self.tree.lookup(canon).ok_or_else(|| vec![canon.clone()])?;
                match &def.decl.kind {
                    Kind::Interface(_) => Ok(Elem::Binder),
                    Kind::Enum { .. } => {
                        let prim = match def.decl.annotation("Backing").and_then(|a| a.str_param("type")) {
                            Some("int") => Prim::Int,
                            Some("long") => Prim::Long,
                            Some("byte") | None => Prim::Byte,
                            Some(_) => return Err(vec![format!("<enum {canon} with an unknown backing type>")]),
                        };
                        Ok(Elem::Enum { rust: self.type_path(canon), prim, canon: Some(canon.clone()) })
                    }
                    Kind::Parcelable(p) if !p.structured => Err(vec![canon.clone()]),
                    Kind::Parcelable(p) if !p.type_params.is_empty() => {
                        Err(vec![format!("<generic parcelable {canon}>")])
                    }
                    Kind::Union { type_params, .. } if !type_params.is_empty() => {
                        Err(vec![format!("<generic union {canon}>")])
                    }
                    Kind::Parcelable(_) | Kind::Union { .. } => {
                        self.struct_supported(canon)?;
                        Ok(Elem::Parcel { rust: self.type_path(canon), canon: Some(canon.clone()), default: true })
                    }
                }
            }
            Resolved::Unresolved(name) => {
                if let Some(m) = self.cfg.mappings.get(name) {
                    return Ok(self.mapped(name, m));
                }
                let _ = scope;
                Err(vec![name.clone()])
            }
        }
    }

    fn mapped(&self, name: &str, m: &Mapping) -> Elem {
        match m {
            Mapping::Parcelable(r) => {
                Elem::Parcel { rust: r.clone(), canon: None, default: self.cfg.has_default.contains(name) }
            }
            Mapping::Opaque => {
                Elem::Parcel { rust: format!("{}::Bundle", self.cfg.rt_path), canon: None, default: true }
            }
            Mapping::Binder => Elem::Binder,
        }
    }

    /// Whether a structured parcelable or union can be generated (all its fields are marshallable).
    pub fn struct_supported(&self, canon: &str) -> Result<(), Blockers> {
        if let Some(r) = self.memo.borrow().get(canon) {
            return r.clone();
        }
        if !self.busy.borrow_mut().insert(canon.to_string()) {
            return Ok(()); // a cycle: assume it works, the other fields decide
        }
        let result = (|| {
            let def = self.tree.lookup(canon).ok_or_else(|| vec![canon.to_string()])?;
            let scope = self.tree.scope_of(&def);
            let fields: &[Field] = match &def.decl.kind {
                Kind::Parcelable(p) => &p.fields,
                Kind::Union { fields, .. } => {
                    if fields.is_empty() {
                        return Err(vec![format!("<empty union {canon}>")]);
                    }
                    fields
                }
                _ => return Err(vec![canon.to_string()]),
            };
            let mut bad = BTreeSet::new();
            for f in fields {
                if let Err(b) = self.classify(&scope, &f.ty) {
                    bad.extend(b);
                }
            }
            if bad.is_empty() {
                Ok(())
            } else {
                Err(bad.into_iter().collect())
            }
        })();
        self.busy.borrow_mut().remove(canon);
        self.memo.borrow_mut().insert(canon.to_string(), result.clone());
        result
    }

    // ---- Rust types ----------------------------------------------------------------

    /// The type of one element, inside a `Vec` (`byte[]` is `Vec<u8>`) or on its own.
    pub fn elem_type(&self, e: &Elem, in_array: bool) -> String {
        match e {
            Elem::Bool => "bool".into(),
            Elem::Byte => if in_array { "u8" } else { "i8" }.into(),
            Elem::Char => "u16".into(),
            Elem::Int => "i32".into(),
            Elem::Long => "i64".into(),
            Elem::Float => "f32".into(),
            Elem::Double => "f64".into(),
            Elem::Enum { rust, .. } => rust.clone(),
            Elem::Str | Elem::CharSeq => "::std::string::String".into(),
            Elem::Binder => "::rbbinder::SpIBinder".into(),
            Elem::RawFd | Elem::Pfd => "::std::os::fd::OwnedFd".into(),
            Elem::Parcel { rust, .. } => rust.clone(),
        }
    }

    /// The owned value: what a return value is, what a stub reads.
    pub fn owned_type(&self, s: &Shape) -> String {
        let core = match s.wrap {
            Wrap::Scalar => self.elem_type(&s.elem, false),
            Wrap::Array | Wrap::List => format!("::std::vec::Vec<{}>", self.elem_type(&s.elem, s.wrap == Wrap::Array)),
            Wrap::Map => format!(
                "::std::collections::BTreeMap<::std::string::String, {}>",
                self.elem_type(&s.elem, false)
            ),
        };
        if s.nullable { format!("::std::option::Option<{core}>") } else { core }
    }

    /// The type of an `in` parameter.
    pub fn borrowed_type(&self, s: &Shape) -> String {
        let core = match s.wrap {
            Wrap::Scalar => match &s.elem {
                e if e.is_copy() => self.elem_type(e, false),
                Elem::Str | Elem::CharSeq => "&str".into(),
                e => format!("&{}", self.elem_type(e, false)),
            },
            Wrap::Array | Wrap::List => format!("&[{}]", self.elem_type(&s.elem, s.wrap == Wrap::Array)),
            Wrap::Map => format!(
                "&::std::collections::BTreeMap<::std::string::String, {}>",
                self.elem_type(&s.elem, false)
            ),
        };
        if s.nullable && !(s.wrap == Wrap::Scalar && s.elem.is_copy()) {
            format!("::std::option::Option<{core}>")
        } else {
            core
        }
    }

    /// The borrowed form of a value held in `place` (an owned value of `owned_type`).
    pub fn borrow_of(&self, s: &Shape, place: &str) -> String {
        if s.wrap == Wrap::Scalar && s.elem.is_copy() {
            return place.to_string();
        }
        if s.nullable {
            match (s.wrap, &s.elem) {
                (Wrap::Scalar, Elem::Str | Elem::CharSeq) | (Wrap::Array | Wrap::List, _) => format!("{place}.as_deref()"),
                _ => format!("{place}.as_ref()"),
            }
        } else {
            format!("&{place}")
        }
    }
}

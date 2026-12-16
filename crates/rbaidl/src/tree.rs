//! A set of `.aidl` documents (the source roots) and type-name resolution across them.
//!
//! Names resolve the way `aidl` resolves them (`AidlDefinedType::ResolveName`, `AidlDocument::ResolveName`):
//! built-in names, then nested types of the enclosing types (innermost first), then imports by simple name,
//! then top-level types of the document, then the name as written (fully qualified). As a leniency, a name
//! that is also defined in the document's own package resolves too.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::ast::*;
use crate::parser::parse;

/// Where a type lives: document index and the chain of indices (`types[p0].nested[p1]...`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefRef {
    pub doc: usize,
    pub path: Vec<usize>,
}

/// A declared type with its surroundings.
#[derive(Debug, Clone)]
pub struct Def<'a> {
    pub canon: String,
    pub doc: &'a Document,
    pub decl: &'a TypeDecl,
    /// The enclosing declarations, outermost first, ending with `decl` itself.
    pub chain: Vec<&'a TypeDecl>,
}

/// The place a name is written in: its document and the enclosing declarations (outermost first).
#[derive(Debug, Clone)]
pub struct Scope<'a> {
    pub doc: &'a Document,
    pub chain: Vec<&'a TypeDecl>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolved {
    /// An AIDL built-in (`int`, `String`, `List`, ...), by its canonical name.
    Builtin(&'static str),
    /// A type declared in the tree, by canonical name.
    Defined(String),
    /// Not in the tree: the best guess at its fully qualified name (what an import says).
    Unresolved(String),
}

pub const BUILTINS: [&str; 16] = [
    "void",
    "boolean",
    "byte",
    "char",
    "int",
    "long",
    "float",
    "double",
    "String",
    "List",
    "Map",
    "IBinder",
    "FileDescriptor",
    "CharSequence",
    "ParcelFileDescriptor",
    "ParcelableHolder",
];

/// Java-like spellings `aidl` still accepts for built-ins.
fn builtin_alias(name: &str) -> Option<&'static str> {
    Some(match name {
        "java.util.List" => "List",
        "java.util.Map" => "Map",
        "android.os.ParcelFileDescriptor" => "ParcelFileDescriptor",
        "java.lang.String" => "String",
        "java.lang.CharSequence" => "CharSequence",
        "android.os.IBinder" => "IBinder",
        _ => return None,
    })
}

pub fn builtin(name: &str) -> Option<&'static str> {
    if let Some(b) = BUILTINS.iter().find(|b| **b == name) {
        return Some(b);
    }
    builtin_alias(name)
}

#[derive(Debug, Default)]
pub struct SourceTree {
    pub docs: Vec<Document>,
    /// Files that failed to parse.
    pub errors: Vec<ParseError>,
    /// Canonical name -> declaration, for every declared type (nested ones included).
    pub types: BTreeMap<String, DefRef>,
    /// Types declared twice (first one wins): `(name, kept file, ignored file)`.
    pub duplicates: Vec<(String, String, String)>,
}

pub fn walk_aidl(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = rd.flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            walk_aidl(&p, out);
        } else if p.extension().is_some_and(|e| e == "aidl") {
            out.push(p);
        }
    }
}

impl SourceTree {
    /// Loads every `.aidl` under the roots (in the order given; the first declaration of a name wins).
    pub fn load(roots: &[PathBuf]) -> SourceTree {
        let mut files = Vec::new();
        for r in roots {
            walk_aidl(r, &mut files);
        }
        // roots may overlap (a root and one of its subdirectories): read each file once
        let mut seen = std::collections::BTreeSet::new();
        files.retain(|f| seen.insert(f.canonicalize().unwrap_or_else(|_| f.clone())));
        let mut sources = Vec::new();
        let mut t = SourceTree::default();
        for f in files {
            match std::fs::read_to_string(&f) {
                Ok(s) => sources.push((f.display().to_string(), s)),
                Err(e) => t.errors.push(ParseError {
                    file: f.display().to_string(),
                    line: 0,
                    col: 0,
                    msg: format!("cannot read: {e}"),
                }),
            }
        }
        let mut t2 = SourceTree::from_sources(&sources);
        t2.errors.extend(t.errors);
        t2
    }

    /// Builds a tree from `(path, text)` pairs (tests, inline AIDL).
    pub fn from_sources(files: &[(String, String)]) -> SourceTree {
        let mut t = SourceTree::default();
        for (path, src) in files {
            match parse(path, src) {
                Ok(d) => t.add_document(d),
                Err(e) => t.errors.push(e),
            }
        }
        t
    }

    pub fn add_document(&mut self, doc: Document) {
        let di = self.docs.len();
        fn reg(
            t: &mut SourceTree,
            di: usize,
            doc: &Document,
            decls: &[TypeDecl],
            prefix: &str,
            path: &mut Vec<usize>,
        ) {
            for (i, d) in decls.iter().enumerate() {
                let canon = if prefix.is_empty() { d.name.clone() } else { format!("{prefix}.{}", d.name) };
                path.push(i);
                if let Some(prev) = t.types.get(&canon) {
                    let kept = t.docs.get(prev.doc).map(|d| d.path.clone()).unwrap_or_else(|| doc.path.clone());
                    t.duplicates.push((canon.clone(), kept, doc.path.clone()));
                } else {
                    t.types.insert(canon.clone(), DefRef { doc: di, path: path.clone() });
                }
                reg(t, di, doc, &d.nested, &canon, path);
                path.pop();
            }
        }
        // `docs` must contain the document before references are taken, but registration only needs its path.
        let snapshot = doc.clone();
        self.docs.push(doc);
        let prefix = snapshot.package.clone();
        reg(self, di, &snapshot, &snapshot.types, &prefix, &mut Vec::new());
    }

    pub fn lookup(&self, canon: &str) -> Option<Def<'_>> {
        let r = self.types.get(canon)?;
        let doc = &self.docs[r.doc];
        let mut chain = Vec::new();
        let mut cur: &[TypeDecl] = &doc.types;
        for &i in &r.path {
            let d = &cur[i];
            chain.push(d);
            cur = &d.nested;
        }
        let decl = *chain.last()?;
        Some(Def { canon: canon.to_string(), doc, decl, chain })
    }

    pub fn scope_of<'a>(&'a self, def: &Def<'a>) -> Scope<'a> {
        Scope { doc: def.doc, chain: def.chain.clone() }
    }

    /// The canonical names of every interface declared in the tree, sorted.
    pub fn interfaces(&self) -> Vec<String> {
        self.types
            .keys()
            .filter(|k| matches!(self.lookup(k).map(|d| &d.decl.kind), Some(Kind::Interface(_))))
            .cloned()
            .collect()
    }

    /// Canonical name of the declaration at the end of `chain` in `doc`.
    pub fn canon_of_chain(doc: &Document, chain: &[&TypeDecl]) -> String {
        let mut s = doc.package.clone();
        for d in chain {
            if !s.is_empty() {
                s.push('.');
            }
            s.push_str(&d.name);
        }
        s
    }

    /// The qualified name `name` resolves to (the best guess for names outside the tree).
    pub fn resolve_display(&self, scope: &Scope<'_>, name: &str) -> String {
        match self.resolve(scope, name) {
            Resolved::Builtin(b) => b.to_string(),
            Resolved::Defined(n) | Resolved::Unresolved(n) => n,
        }
    }

    pub fn resolve(&self, scope: &Scope<'_>, name: &str) -> Resolved {
        if let Some(b) = builtin(name) {
            return Resolved::Builtin(b);
        }
        let (class_name, rest) = match name.find('.') {
            Some(i) => (&name[..i], &name[i..]),
            None => (name, ""),
        };
        let mut best: Option<String> = None;
        let consider = |cand: String, best: &mut Option<String>| -> Option<Resolved> {
            if self.types.contains_key(&cand) {
                return Some(Resolved::Defined(cand));
            }
            if best.is_none() {
                *best = Some(cand);
            }
            None
        };
        // nested types of the enclosing declarations, innermost first
        for i in (0..scope.chain.len()).rev() {
            let t = scope.chain[i];
            if t.nested.iter().any(|n| n.name == class_name) {
                let owner = Self::canon_of_chain(scope.doc, &scope.chain[..=i]);
                if let Some(r) = consider(format!("{owner}.{class_name}{rest}"), &mut best) {
                    return r;
                }
            }
        }
        // imports by simple name
        for imp in &scope.doc.imports {
            let simple = imp.rsplit('.').next().unwrap_or(imp);
            if simple == class_name {
                if let Some(r) = consider(format!("{imp}{rest}"), &mut best) {
                    return r;
                }
            }
        }
        // top-level types of this document
        for t in &scope.doc.types {
            if t.name == class_name {
                let c = if scope.doc.package.is_empty() {
                    format!("{class_name}{rest}")
                } else {
                    format!("{}.{class_name}{rest}", scope.doc.package)
                };
                if let Some(r) = consider(c, &mut best) {
                    return r;
                }
            }
        }
        // fully qualified as written
        if let Some(r) = consider(name.to_string(), &mut best) {
            return r;
        }
        // leniency: a type of the same package
        if !scope.doc.package.is_empty() {
            let c = format!("{}.{name}", scope.doc.package);
            if self.types.contains_key(&c) {
                return Resolved::Defined(c);
            }
        }
        Resolved::Unresolved(best.unwrap_or_else(|| name.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(files: &[(&str, &str)]) -> SourceTree {
        let v: Vec<(String, String)> = files.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
        let t = SourceTree::from_sources(&v);
        assert!(t.errors.is_empty(), "{:?}", t.errors);
        t
    }

    #[test]
    fn resolves_imports_nested_and_same_package() {
        let t = tree(&[
            (
                "a/IFoo.aidl",
                "package a; import b.Bar; import c.Baz; interface IFoo { parcelable Inner { int x; } void f(Bar b, Inner i, Qux q, c.Baz z, Outer.Deep d); }",
            ),
            ("b/Bar.aidl", "package b; parcelable Bar { int a; }"),
            ("a/Qux.aidl", "package a; parcelable Qux { int a; }"),
            ("a/Outer.aidl", "package a; parcelable Outer { parcelable Deep { int q; } }"),
        ]);
        let d = t.lookup("a.IFoo").unwrap();
        let sc = t.scope_of(&d);
        assert_eq!(t.resolve(&sc, "Bar"), Resolved::Defined("b.Bar".into()));
        assert_eq!(t.resolve(&sc, "Inner"), Resolved::Defined("a.IFoo.Inner".into()));
        assert_eq!(t.resolve(&sc, "Qux"), Resolved::Defined("a.Qux".into()));
        // an import with no file: the guess is the imported name
        assert_eq!(t.resolve(&sc, "Baz"), Resolved::Unresolved("c.Baz".into()));
        assert_eq!(t.resolve(&sc, "Outer.Deep"), Resolved::Defined("a.Outer.Deep".into()));
        assert_eq!(t.resolve(&sc, "int"), Resolved::Builtin("int"));
        assert_eq!(t.resolve(&sc, "java.util.List"), Resolved::Builtin("List"));
        assert_eq!(t.resolve(&sc, "Nope"), Resolved::Unresolved("Nope".into()));
        assert_eq!(t.interfaces(), vec!["a.IFoo".to_string()]);
    }

    #[test]
    fn forward_declared_nested_name_and_duplicates() {
        let t = tree(&[
            ("x/M.aidl", "package x; parcelable M.Info;"),
            ("y/M.aidl", "package x; parcelable M.Info;"),
        ]);
        assert!(t.lookup("x.M.Info").is_some());
        assert_eq!(t.duplicates.len(), 1);
    }
}

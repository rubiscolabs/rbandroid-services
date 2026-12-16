//! The syntax tree of one `.aidl` file, as written (no name resolution yet).

use std::fmt;

/// A source position, 1-based (line, column in characters).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, PartialOrd, Ord)]
pub struct Loc {
    pub line: u32,
    pub col: u32,
}

/// A syntax error: `file:line:col: message`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    pub file: String,
    pub line: u32,
    pub col: u32,
    pub msg: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}:{}: {}", self.file, self.line, self.col, self.msg)
    }
}

impl std::error::Error for ParseError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntSuffix {
    None,
    /// `l` / `L`
    Long,
    U8,
    U32,
    U64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    Int { value: i128, suffix: IntSuffix, hex: bool },
    Float { value: f64, single: bool },
    Bool(bool),
    Char(char),
    Str(String),
    /// A (possibly qualified) name: a constant, an enumerator.
    Ref(String),
    Array(Vec<Expr>),
    Unary(&'static str, Box<Expr>),
    Binary(&'static str, Box<Expr>, Box<Expr>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Annotation {
    pub name: String,
    /// `@Foo(x)` is stored as the single parameter `value`.
    pub params: Vec<(String, Expr)>,
    pub loc: Loc,
}

impl Annotation {
    pub fn param(&self, key: &str) -> Option<&Expr> {
        self.params.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }
    pub fn str_param(&self, key: &str) -> Option<&str> {
        match self.param(key) {
            Some(Expr::Str(s)) => Some(s.as_str()),
            _ => None,
        }
    }
    pub fn bool_param(&self, key: &str) -> Option<bool> {
        match self.param(key) {
            Some(Expr::Bool(b)) => Some(*b),
            _ => None,
        }
    }
}

pub fn find_annotation<'a>(anns: &'a [Annotation], name: &str) -> Option<&'a Annotation> {
    anns.iter().find(|a| a.name == name)
}

#[derive(Debug, Clone, PartialEq)]
pub enum Dim {
    Dynamic,
    Fixed(Expr),
}

/// A type as written: `@nullable List<String>[]`.
#[derive(Debug, Clone, PartialEq)]
pub struct TypeRef {
    pub annotations: Vec<Annotation>,
    pub name: String,
    pub args: Vec<TypeRef>,
    pub dims: Vec<Dim>,
    pub loc: Loc,
}

impl TypeRef {
    pub fn is_nullable(&self) -> bool {
        find_annotation(&self.annotations, "nullable").is_some()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    In,
    Out,
    InOut,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Arg {
    pub dir: Option<Direction>,
    pub ty: TypeRef,
    pub name: String,
    pub loc: Loc,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Method {
    /// Declared `oneway` on the method itself (an interface-level `oneway` is on [`Interface`]).
    pub oneway: bool,
    /// The return type; the method's annotations are on it.
    pub ret: TypeRef,
    pub name: String,
    pub args: Vec<Arg>,
    pub id: Option<i32>,
    pub loc: Loc,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Constant {
    pub ty: TypeRef,
    pub name: String,
    pub value: Expr,
    pub loc: Loc,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Field {
    pub ty: TypeRef,
    pub name: String,
    pub default: Option<Expr>,
    pub loc: Loc,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Enumerator {
    pub name: String,
    pub value: Option<Expr>,
    pub loc: Loc,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Interface {
    pub oneway: bool,
    /// `interface IFoo;`
    pub forward: bool,
    pub methods: Vec<Method>,
    pub consts: Vec<Constant>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Parcelable {
    /// `parcelable Foo { ... }`; false for `parcelable Foo;`
    pub structured: bool,
    pub type_params: Vec<String>,
    pub cpp_header: Option<String>,
    pub ndk_header: Option<String>,
    pub rust_type: Option<String>,
    pub fields: Vec<Field>,
    pub consts: Vec<Constant>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    Interface(Interface),
    Parcelable(Parcelable),
    Enum { enumerators: Vec<Enumerator> },
    Union { type_params: Vec<String>, fields: Vec<Field>, consts: Vec<Constant> },
}

#[derive(Debug, Clone, PartialEq)]
pub struct TypeDecl {
    /// As written after the keyword (may contain dots for forward declarations).
    pub name: String,
    pub annotations: Vec<Annotation>,
    pub kind: Kind,
    pub nested: Vec<TypeDecl>,
    pub loc: Loc,
}

impl TypeDecl {
    pub fn annotation(&self, name: &str) -> Option<&Annotation> {
        find_annotation(&self.annotations, name)
    }
    pub fn consts(&self) -> &[Constant] {
        match &self.kind {
            Kind::Interface(i) => &i.consts,
            Kind::Parcelable(p) => &p.consts,
            Kind::Union { consts, .. } => consts,
            Kind::Enum { .. } => &[],
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Document {
    pub path: String,
    pub package: String,
    pub imports: Vec<String>,
    pub types: Vec<TypeDecl>,
}

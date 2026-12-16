//! Structured parcelables, unions, enums and constants.
//!
//! Wire rules (`generate_java.cpp`):
//! * structured parcelable: int32 size (counted from the size word itself), then the fields in order;
//!   a reader stops at the size, so fields a peer doesn't know are skipped and missing trailing fields keep their defaults.
//! * union: int32 tag (the index of the field), then that field.
//! * enum: its backing primitive.

use crate::ast::*;
use crate::consteval::{Evaluator, Locals, Value};
use crate::tree::{Def, Scope};

use super::marshal::ReadMode;
use super::names;
use super::out::Out;
use super::shape::*;
use super::Cx;

fn wrap_int(v: i128, bits: u32, signed: bool) -> String {
    let m: i128 = 1i128 << bits;
    let mut x = v.rem_euclid(m);
    if signed && x >= m / 2 {
        x -= m;
    }
    x.to_string()
}

fn float_lit(f: f64, single: bool) -> Option<String> {
    if !f.is_finite() {
        return None;
    }
    let s = if single { format!("{:?}", f as f32) } else { format!("{f:?}") };
    Some(s)
}

impl<'a> Cx<'a> {
    /// A Rust literal for `v` as the AIDL primitive/String type `ty`.
    pub fn prim_lit(&self, ty: &str, v: &Value, in_array: bool) -> Option<String> {
        Some(match ty {
            "boolean" => match v {
                Value::Bool(b) => b.to_string(),
                other => (other.as_int()? != 0).to_string(),
            },
            "byte" => wrap_int(v.as_int()?, 8, !in_array),
            "char" => wrap_int(v.as_int()?, 16, false),
            // UNVERIFIED: a hex literal above i32::MAX in an `int` constant wraps (0xFFFFFFFF = -1) as the Java backend prints it.
            "int" => wrap_int(v.as_int()?, 32, true),
            "long" => wrap_int(v.as_int()?, 64, true),
            "float" => float_lit(v.as_f64()?, true)?,
            "double" => float_lit(v.as_f64()?, false)?,
            "String" => match v {
                Value::Str(s) => names::rust_str_lit(s),
                _ => return None,
            },
            _ => return None,
        })
    }

    /// `pub const NAME: T = value;` lines for the constants of a type (those that evaluate).
    pub fn const_lines(&self, def: &Def<'a>) -> Vec<String> {
        let scope = self.tree.scope_of(def);
        let ev = Evaluator::new(self.tree);
        let mut out = Vec::new();
        for c in def.decl.consts() {
            let (rty, aty) = match (c.ty.name.as_str(), c.ty.dims.as_slice()) {
                ("int", []) => ("i32", "int"),
                ("long", []) => ("i64", "long"),
                ("byte", []) => ("i8", "byte"),
                ("char", []) => ("u16", "char"),
                ("boolean", []) => ("bool", "boolean"),
                ("float", []) => ("f32", "float"),
                ("double", []) => ("f64", "double"),
                ("String", []) => ("&str", "String"),
                ("int", [Dim::Dynamic]) => ("&[i32]", "int"),
                ("long", [Dim::Dynamic]) => ("&[i64]", "long"),
                ("byte", [Dim::Dynamic]) => ("&[u8]", "byte"),
                ("String", [Dim::Dynamic]) => ("&[&str]", "String"),
                ("boolean", [Dim::Dynamic]) => ("&[bool]", "boolean"),
                ("float", [Dim::Dynamic]) => ("&[f32]", "float"),
                ("double", [Dim::Dynamic]) => ("&[f64]", "double"),
                _ => {
                    out.push(format!("// const {} skipped: unsupported type {}", c.name, c.ty.name));
                    continue;
                }
            };
            let value = match ev.eval(&scope, &c.value, &Locals::new()) {
                Ok(v) => v,
                Err(e) => {
                    out.push(format!("// const {} skipped: {e}", c.name));
                    continue;
                }
            };
            let lit = if c.ty.dims.is_empty() {
                self.prim_lit(aty, &value, false)
            } else if let Value::Array(items) = &value {
                let l: Option<Vec<String>> = items.iter().map(|i| self.prim_lit(aty, i, true)).collect();
                l.map(|l| format!("&[{}]", l.join(", ")))
            } else {
                None
            };
            match lit {
                Some(l) => out.push(format!("pub const {}: {rty} = {l};", names::type_ident(&c.name))),
                None => out.push(format!("// const {} skipped: cannot represent its value", c.name)),
            }
        }
        out
    }

    /// The Rust literal of a field default, when there is a declared one that can be expressed.
    fn field_default(&self, scope: &Scope<'a>, shape: &Shape, expr: &Expr) -> Option<String> {
        let some = |s: String| if shape.nullable { format!("::std::option::Option::Some({s})") } else { s };
        if matches!(expr, Expr::Ref(n) if n == "null") {
            return Some("::std::option::Option::None".to_string());
        }
        let ev = Evaluator::new(self.tree);
        match (shape.wrap, &shape.elem) {
            (Wrap::Scalar, Elem::Enum { rust, .. }) => {
                if let Expr::Ref(r) = expr {
                    if let Some((_, last)) = r.rsplit_once('.') {
                        return Some(format!("{rust}::{}", names::type_ident(last)));
                    }
                }
                let v = ev.eval(scope, expr, &Locals::new()).ok()?.as_int()?;
                Some(format!("{rust}({v})"))
            }
            (Wrap::Scalar, e) if e.is_prim() || *e == Elem::Str => {
                let v = ev.eval(scope, expr, &Locals::new()).ok()?;
                let l = self.prim_lit(Self::aidl_prim(e), &v, false)?;
                if *e == Elem::Str { Some(some(format!("{l}.to_string()"))) } else { Some(l) }
            }
            (Wrap::Array | Wrap::List, e) => {
                let v = ev.eval(scope, expr, &Locals::new()).ok()?;
                let Value::Array(items) = v else { return None };
                let mut lits = Vec::new();
                for i in &items {
                    lits.push(match e {
                        Elem::Enum { rust, .. } => format!("{rust}({})", i.as_int()?),
                        Elem::Str => format!("{}.to_string()", self.prim_lit("String", i, true)?),
                        e if e.is_prim() => self.prim_lit(Self::aidl_prim(e), i, true)?,
                        _ => return None,
                    });
                }
                Some(some(format!("::std::vec![{}]", lits.join(", "))))
            }
            _ => None,
        }
    }

    fn aidl_prim(e: &Elem) -> &'static str {
        match e {
            Elem::Bool => "boolean",
            Elem::Byte => "byte",
            Elem::Char => "char",
            Elem::Int => "int",
            Elem::Long => "long",
            Elem::Float => "float",
            Elem::Double => "double",
            _ => "String",
        }
    }

    fn derives(&self, shapes: &[Shape]) -> String {
        let has = |f: &dyn Fn(&Elem) -> bool| shapes.iter().any(|s| f(&s.elem));
        let fd = has(&|e| matches!(e, Elem::RawFd | Elem::Pfd));
        let binder = has(&|e| matches!(e, Elem::Binder));
        let list: Vec<&str> = self
            .cfg
            .derive
            .iter()
            .map(|s| s.as_str())
            .filter(|d| match *d {
                "Default" => false,
                "Clone" => !fd,
                "PartialEq" | "Eq" | "Hash" | "PartialOrd" | "Ord" => !fd && !binder,
                _ => true,
            })
            .collect();
        if list.is_empty() { String::new() } else { format!("#[derive({})]", list.join(", ")) }
    }

    /// The shape a field/union value has in the generated Rust (no `Default` types are optional).
    fn field_shape(&self, s: Shape) -> Shape {
        if s.wrap == Wrap::Scalar && s.elem.no_default() { Shape { nullable: true, ..s } } else { s }
    }

    /// Fields of a structured parcelable or union: `(rust name, shape, ast field)`.
    fn fields_of(&self, def: &Def<'a>, fields: &'a [Field]) -> Vec<(String, Shape, &'a Field)> {
        let scope = self.tree.scope_of(def);
        let mut used = std::collections::BTreeSet::new();
        fields
            .iter()
            .filter_map(|f| {
                let sh = self.classify(&scope, &f.ty).ok()?;
                let mut n = names::ident(&f.name);
                while !used.insert(n.clone()) {
                    n.push('_');
                }
                Some((n, self.field_shape(sh), f))
            })
            .collect()
    }

    pub fn gen_struct(&self, def: &Def<'a>, out: &mut Out) {
        let Kind::Parcelable(p) = &def.decl.kind else { return };
        let name = self.local_name(def);
        let scope = self.tree.scope_of(def);
        let fields = self.fields_of(def, &p.fields);
        let shapes: Vec<Shape> = fields.iter().map(|f| f.1.clone()).collect();
        out.line(&format!("/// `{}` (structured parcelable).", def.canon));
        let d = self.derives(&shapes);
        if !d.is_empty() {
            out.line(&d);
        }
        out.open(&format!("pub struct {name} {{"));
        for (n, sh, _) in &fields {
            out.line(&format!("pub {n}: {},", self.owned_type(sh)));
        }
        out.close("}");
        out.blank();
        out.open(&format!("impl ::std::default::Default for {name} {{"));
        out.open("fn default() -> Self {");
        out.open("Self {");
        for (n, sh, f) in &fields {
            let lit = f.default.as_ref().and_then(|e| self.field_default(&scope, sh, e));
            out.line(&format!("{n}: {},", lit.unwrap_or_else(|| "::std::default::Default::default()".into())));
        }
        out.close("}");
        out.close("}");
        out.close("}");
        out.blank();
        let consts = self.const_lines(def);
        if !consts.is_empty() {
            out.open(&format!("impl {name} {{"));
            for c in &consts {
                out.line(c);
            }
            out.close("}");
            out.blank();
        }
        out.open(&format!("impl ::rbbinder::Parcelable for {name} {{"));
        out.open("fn write_to_parcel(&self, p: &mut ::rbbinder::Parcel) {");
        out.line("let start = p.begin_parcelable();");
        out.open("let _ = (|| -> ::rbbinder::PResult<()> {");
        for (n, sh, _) in &fields {
            out.line(&self.write_stmt(sh, "p", &self.borrow_of(sh, &format!("self.{n}"))));
        }
        out.line("::std::result::Result::Ok(())");
        out.close("})();");
        out.line("p.end_parcelable(start);");
        out.close("}");
        out.open("fn read_from_parcel(p: &mut ::rbbinder::Parcel) -> ::rbbinder::PResult<Self> {");
        out.line("let end = p.read_parcelable_end()?.ok_or(::rbbinder::status::BAD_VALUE)?;");
        out.line("let mut v = <Self as ::std::default::Default>::default();");
        if !fields.is_empty() {
            out.open("'fields: {");
            for (n, sh, _) in &fields {
                out.line("if p.data_position() >= end { break 'fields; }");
                out.line(&format!("v.{n} = {};", self.read_expr(sh, "p", ReadMode::Field, n)));
            }
            out.close("}");
        }
        out.line("p.skip_to(end)?;");
        out.line("::std::result::Result::Ok(v)");
        out.close("}");
        out.close("}");
    }

    pub fn gen_union(&self, def: &Def<'a>, out: &mut Out) {
        let Kind::Union { fields: ast_fields, .. } = &def.decl.kind else { return };
        let name = self.local_name(def);
        let scope = self.tree.scope_of(def);
        let fields = self.fields_of(def, ast_fields);
        if fields.is_empty() {
            return;
        }
        let variants: Vec<String> = fields.iter().map(|(_, _, f)| names::variant(&f.name)).collect();
        let shapes: Vec<Shape> = fields.iter().map(|f| f.1.clone()).collect();
        out.line(&format!("/// `{}` (union): int32 tag, then the value of that field.", def.canon));
        let d = self.derives(&shapes);
        if !d.is_empty() {
            out.line(&d);
        }
        out.open(&format!("pub enum {name} {{"));
        for (i, (_, sh, _)) in fields.iter().enumerate() {
            out.line(&format!("{}({}),", variants[i], self.owned_type(sh)));
        }
        out.close("}");
        out.blank();
        let first = &fields[0];
        let lit = first.2.default.as_ref().and_then(|e| self.field_default(&scope, &first.1, e));
        out.open(&format!("impl ::std::default::Default for {name} {{"));
        out.open("fn default() -> Self {");
        out.line(&format!(
            "{name}::{}({})",
            variants[0],
            lit.unwrap_or_else(|| "::std::default::Default::default()".into())
        ));
        out.close("}");
        out.close("}");
        out.blank();
        out.open(&format!("impl {name} {{"));
        for (i, (_, _, f)) in fields.iter().enumerate() {
            out.line(&format!("pub const TAG_{}: i32 = {i};", names::shouty(&f.name)));
        }
        for c in self.const_lines(def) {
            out.line(&c);
        }
        out.open("pub fn tag(&self) -> i32 {");
        out.open("match self {");
        for (i, v) in variants.iter().enumerate() {
            out.line(&format!("{name}::{v}(_) => {i},"));
        }
        out.close("}");
        out.close("}");
        out.close("}");
        out.blank();
        out.open(&format!("impl ::rbbinder::Parcelable for {name} {{"));
        out.open("fn write_to_parcel(&self, p: &mut ::rbbinder::Parcel) {");
        out.line("p.write_i32(self.tag());");
        out.open("let _ = (|| -> ::rbbinder::PResult<()> {");
        out.open("match self {");
        for (i, (_, sh, _)) in fields.iter().enumerate() {
            out.open(&format!("{name}::{}(v) => {{", variants[i]));
            out.line(&self.write_stmt(sh, "p", &self.borrow_of(sh, "(*v)")));
            out.close("}");
        }
        out.close("}");
        out.line("::std::result::Result::Ok(())");
        out.close("})();");
        out.close("}");
        out.open("fn read_from_parcel(p: &mut ::rbbinder::Parcel) -> ::rbbinder::PResult<Self> {");
        out.open("::std::result::Result::Ok(match p.read_i32()? {");
        for (i, (n, sh, _)) in fields.iter().enumerate() {
            out.line(&format!("{i} => {name}::{}({}),", variants[i], self.read_expr(sh, "p", ReadMode::Field, n)));
        }
        out.line("_ => return ::std::result::Result::Err(::rbbinder::status::BAD_VALUE),");
        out.close("})");
        out.close("}");
        out.close("}");
    }

    pub fn gen_enum(&self, def: &Def<'a>, out: &mut Out) {
        if !matches!(def.decl.kind, Kind::Enum { .. }) {
            return;
        }
        let name = self.local_name(def);
        let (rty, w, r) = match def.decl.annotation("Backing").and_then(|a| a.str_param("type")) {
            Some("int") => ("i32", "write_i32", "read_i32"),
            Some("long") => ("i64", "write_i64", "read_i64"),
            _ => ("i8", "write_i8", "read_i8"),
        };
        let vals = Evaluator::new(self.tree).enum_values(&def.canon).unwrap_or_default();
        out.line(&format!("/// `{}` (enum, backing type `{rty}`); unknown values are kept as is.", def.canon));
        out.line("#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]");
        out.line(&format!("pub struct {name}(pub {rty});"));
        out.blank();
        out.line("#[allow(non_upper_case_globals)]");
        out.open(&format!("impl {name} {{"));
        let mut used = std::collections::BTreeSet::new();
        for (n, v) in &vals {
            let bits = match rty {
                "i8" => 8,
                "i32" => 32,
                _ => 64,
            };
            let id = names::type_ident(n);
            if used.insert(id.clone()) {
                out.line(&format!("pub const {id}: {name} = {name}({});", wrap_int(*v, bits, true)));
            }
        }
        for c in self.const_lines(def) {
            out.line(&c);
        }
        out.close("}");
        out.blank();
        out.open(&format!("impl ::rbbinder::Parcelable for {name} {{"));
        out.open("fn write_to_parcel(&self, p: &mut ::rbbinder::Parcel) {");
        out.line(&format!("p.{w}(self.0);"));
        out.close("}");
        out.open("fn read_from_parcel(p: &mut ::rbbinder::Parcel) -> ::rbbinder::PResult<Self> {");
        out.line(&format!("::std::result::Result::Ok({name}(p.{r}()?))"));
        out.close("}");
        out.close("}");
    }
}

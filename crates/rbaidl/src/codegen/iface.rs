//! Interfaces: the trait, the stub (server side) and the proxy (client side).
//!
//! Wire rules (`generate_java_binder.cpp`):
//! * request: `writeInterfaceToken`, then every `in`/`inout` argument in order; an `out` array sends only its length;
//!   an `out` non-array sends nothing.
//! * reply: `writeNoException`, the return value, then every `out`/`inout` argument in order (not sent for `oneway`).
//! * transaction code: `FIRST_CALL_TRANSACTION + id`, ids in declaration order unless given with `= N`.

use crate::ast::*;
use crate::tree::Def;

use super::marshal::ReadMode;
use super::names;
use super::out::Out;
use super::shape::*;
use super::Cx;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    In,
    Out,
    InOut,
}

#[derive(Debug, Clone)]
pub struct ArgPlan {
    pub aidl: String,
    pub name: String,
    pub dir: Dir,
    pub shape: Shape,
}

#[derive(Debug, Clone)]
pub struct MethodPlan {
    pub aidl: String,
    pub name: String,
    pub konst: String,
    pub code: u32,
    pub oneway: bool,
    /// None for `void`.
    pub ret: Option<Shape>,
    pub args: Vec<ArgPlan>,
    /// Empty when the method can be marshalled.
    pub blockers: Vec<String>,
}

impl MethodPlan {
    pub fn supported(&self) -> bool {
        self.blockers.is_empty()
    }
}

impl ArgPlan {
    /// The shape of the value an `out`/`inout` argument holds (an `out` one is never null).
    pub fn held(&self) -> Shape {
        Shape { nullable: self.dir == Dir::InOut && self.shape.nullable, ..self.shape.clone() }
    }
}

fn unique(base: String, used: &mut std::collections::BTreeSet<String>) -> String {
    let mut n = base;
    while !used.insert(n.clone()) {
        n.push('_');
    }
    n
}

impl<'a> Cx<'a> {
    // UNVERIFIED: `@Descriptor(value=...)` is honoured from memory of the compiler, not from the files read.
    pub fn descriptor_of(&self, def: &Def<'_>) -> String {
        def.decl.annotation("Descriptor").and_then(|a| a.str_param("value")).map(String::from).unwrap_or_else(|| def.canon.clone())
    }

    /// One plan per declared method, in order.
    pub fn plan_interface(&self, def: &Def<'a>) -> Vec<MethodPlan> {
        let Kind::Interface(i) = &def.decl.kind else { return Vec::new() };
        let scope = self.tree.scope_of(def);
        let mut next_id = 0i32;
        let mut used_names = std::collections::BTreeSet::new();
        let mut used_consts = std::collections::BTreeSet::new();
        let mut plans = Vec::new();
        for m in &i.methods {
            let id = match m.id {
                Some(x) => x,
                None => {
                    let v = next_id;
                    next_id += 1;
                    v
                }
            };
            let mut blockers: Vec<String> = Vec::new();
            if self.cfg.skip_methods.contains(&format!("{}.{}", def.canon, m.name)) {
                blockers.push("<skipped>".into());
            }
            let ret = if m.ret.name == "void" && m.ret.dims.is_empty() {
                None
            } else {
                match self.classify(&scope, &m.ret) {
                    Ok(mut s) => {
                        if self.cfg.return_nullable(&def.canon, &m.name) && (s.wrap != Wrap::Scalar || s.elem.has_null()) {
                            s.nullable = true;
                        }
                        Some(s)
                    }
                    Err(b) => {
                        blockers.extend(b);
                        None
                    }
                }
            };
            let mut args = Vec::new();
            let mut used_args = std::collections::BTreeSet::new();
            for a in &m.args {
                let dir = match a.dir {
                    None | Some(Direction::In) => Dir::In,
                    Some(Direction::Out) => Dir::Out,
                    Some(Direction::InOut) => Dir::InOut,
                };
                match self.classify(&scope, &a.ty) {
                    Ok(mut shape) => {
                        if dir == Dir::In
                            && self.cfg.arg_nullable(&def.canon, &m.name, &a.name)
                            && (shape.wrap != Wrap::Scalar || shape.elem.has_null())
                        {
                            shape.nullable = true;
                        }
                        if dir != Dir::In && !out_ok(&shape) {
                            match &shape.elem {
                                Elem::Parcel { default: false, .. } if shape.wrap == Wrap::Scalar => blockers
                                    .push(format!("<out/inout without Default: {}>", self.tree.resolve_display(&scope, &a.ty.name))),
                                _ => blockers.push(format!("<out/inout {}>", a.ty.name)),
                            }
                        }
                        args.push(ArgPlan {
                            aidl: a.name.clone(),
                            name: unique(names::ident(&a.name), &mut used_args),
                            dir,
                            shape,
                        });
                    }
                    Err(b) => blockers.extend(b),
                }
            }
            blockers.sort();
            blockers.dedup();
            plans.push(MethodPlan {
                aidl: m.name.clone(),
                name: unique(names::ident(&m.name), &mut used_names),
                konst: unique(names::shouty(&m.name), &mut used_consts),
                code: 1 + id as u32,
                oneway: m.oneway || i.oneway,
                ret,
                args,
                blockers,
            });
        }
        plans
    }

    fn out_type(&self, a: &ArgPlan) -> String {
        self.owned_type(&a.held())
    }

    fn params(&self, plan: &MethodPlan) -> String {
        let mut s = String::new();
        for a in &plan.args {
            s.push_str(", ");
            match a.dir {
                Dir::In => s.push_str(&format!("{}: {}", a.name, self.borrowed_type(&a.shape))),
                _ => s.push_str(&format!("{}: &mut {}", a.name, self.out_type(a))),
            }
        }
        s
    }

    fn ret_type(&self, plan: &MethodPlan) -> String {
        let r = plan.ret.as_ref().map(|s| self.owned_type(s)).unwrap_or_else(|| "()".into());
        format!("::rbbinder::Result<{r}>")
    }

    /// The whole module for an interface.
    pub fn gen_interface(&self, def: &Def<'a>, out: &mut Out) {
        let plans = self.plan_interface(def);
        let desc = self.descriptor_of(def);
        let iname = names::type_ident(&def.decl.name);
        let base = names::base_name(&def.decl.name);
        let stub = format!("{base}Stub");
        let proxy = format!("{base}Proxy");
        let rt = self.rt();

        out.line(&format!("/// The AIDL descriptor: `{desc}`."));
        out.line(&format!("pub const DESCRIPTOR: &str = {};", names::rust_str_lit(&desc)));
        out.blank();
        for l in self.const_lines(def) {
            out.line(&l);
        }
        out.blank();

        out.line("/// Transaction codes: `FIRST_CALL_TRANSACTION + id`.");
        out.open("pub mod transactions {");
        for p in &plans {
            out.line(&format!("pub const {}: u32 = {};", p.konst, p.code));
        }
        out.close("}");
        out.blank();

        out.open(&format!("pub const METHODS: &[{rt}::MethodInfo] = &["));
        for p in &plans {
            out.line(&format!(
                "{rt}::MethodInfo {{ name: {}, code: {}, oneway: {}, supported: {} }},",
                names::rust_str_lit(&p.aidl),
                p.code,
                p.oneway,
                p.supported()
            ));
        }
        out.close("];");
        out.blank();
        out.open("pub fn method_name(code: u32) -> ::std::option::Option<&'static str> {");
        out.line("METHODS.iter().find(|m| m.code == code).map(|m| m.name)");
        out.close("}");
        out.blank();

        // the trait
        out.open(&format!("pub trait {iname}: ::std::marker::Send + ::std::marker::Sync + 'static {{"));
        for p in plans.iter().filter(|p| p.supported()) {
            out.line(&format!("/// `{}.{}`{}", def.canon, p.aidl, if p.oneway { " (oneway)" } else { "" }));
            out.open(&format!("fn {}(&self{}) -> {} {{", p.name, self.params(p), self.ret_type(p)));
            for a in &p.args {
                out.line(&format!("let _ = &{};", a.name));
            }
            out.line(&format!(
                "::std::result::Result::Err(::rbbinder::Status::unsupported({}))",
                names::rust_str_lit(&format!("{}.{}", def.decl.name, p.aidl))
            ));
            out.close("}");
        }
        out.close("}");
        out.blank();

        // stub
        out.line(&format!("/// Server side: wraps an implementation of [`{iname}`] as a binder object."));
        out.open(&format!("pub struct {stub}<T: {iname}> {{"));
        out.line("inner: T,");
        out.close("}");
        out.blank();
        out.open(&format!("impl<T: {iname}> {stub}<T> {{"));
        out.open("pub fn new(inner: T) -> Self {");
        out.line("Self { inner }");
        out.close("}");
        out.open("pub fn inner(&self) -> &T {");
        out.line("&self.inner");
        out.close("}");
        out.open("pub fn into_binder(self) -> ::rbbinder::SpIBinder {");
        out.line("::rbbinder::SpIBinder::new_local(self)");
        out.close("}");
        out.close("}");
        out.blank();
        out.open(&format!("impl<T: {iname}> ::rbbinder::Remotable for {stub}<T> {{"));
        out.open("fn descriptor(&self) -> ::std::string::String {");
        out.line("DESCRIPTOR.to_string()");
        out.close("}");
        out.open("fn on_transact(&self, code: u32, data: &mut ::rbbinder::Parcel, reply: &mut ::rbbinder::Parcel, flags: u32) -> ::rbbinder::StatusT {");
        out.line("let oneway = flags & ::rbbinder::FLAG_ONEWAY != 0;");
        out.open("if (::rbbinder::FIRST_CALL_TRANSACTION..=::rbbinder::binder::LAST_CALL_TRANSACTION).contains(&code) && !data.enforce_interface(DESCRIPTOR) {");
        out.line(&format!("return {rt}::wrong_interface(reply, oneway);"));
        out.close("}");
        out.open("match code {");
        for p in &plans {
            if p.supported() {
                out.line(&format!("transactions::{} => tx_{}(&self.inner, data, reply, oneway),", p.konst, p.name));
            } else {
                out.line(&format!(
                    "transactions::{} => {rt}::unsupported({}, reply, oneway),",
                    p.konst,
                    names::rust_str_lit(&format!("{}.{}", def.decl.name, p.aidl))
                ));
            }
        }
        out.line("_ => ::rbbinder::status::UNKNOWN_TRANSACTION,");
        out.close("}");
        out.close("}");
        out.close("}");
        out.blank();
        for p in plans.iter().filter(|p| p.supported()) {
            self.gen_stub_arm(def, &iname, p, out);
            out.blank();
        }

        // proxy
        out.line(&format!("/// Client side: calls a remote implementation of [`{iname}`] through its binder."));
        out.line("#[derive(Clone, Debug)]");
        out.open(&format!("pub struct {proxy} {{"));
        out.line("binder: ::rbbinder::SpIBinder,");
        out.close("}");
        out.blank();
        out.open(&format!("impl {proxy} {{"));
        out.open("pub fn new(binder: ::rbbinder::SpIBinder) -> Self {");
        out.line("Self { binder }");
        out.close("}");
        out.open("pub fn binder(&self) -> &::rbbinder::SpIBinder {");
        out.line("&self.binder");
        out.close("}");
        out.open("pub fn into_binder(self) -> ::rbbinder::SpIBinder {");
        out.line("self.binder");
        out.close("}");
        out.close("}");
        out.blank();
        out.open(&format!("impl ::std::convert::From<::rbbinder::SpIBinder> for {proxy} {{"));
        out.open("fn from(binder: ::rbbinder::SpIBinder) -> Self {");
        out.line("Self { binder }");
        out.close("}");
        out.close("}");
        out.blank();
        out.open(&format!("impl {iname} for {proxy} {{"));
        for p in plans.iter().filter(|p| p.supported()) {
            self.gen_proxy_method(p, out);
        }
        out.close("}");
    }

    fn gen_stub_arm(&self, def: &Def<'a>, iname: &str, p: &MethodPlan, out: &mut Out) {
        let rt = self.rt();
        let _ = def;
        out.open(&format!(
            "fn tx_{}<T: {iname}>(t: &T, data: &mut ::rbbinder::Parcel, reply: &mut ::rbbinder::Parcel, oneway: bool) -> ::rbbinder::StatusT {{",
            p.name
        ));
        if !p.args.is_empty() {
            out.open(&format!("let args = (|| -> ::std::result::Result<_, {rt}::ArgErr> {{"));
            for (i, a) in p.args.iter().enumerate() {
                let v = format!("a{i}");
                match a.dir {
                    Dir::In => {
                        out.line(&format!(
                            "let {v}: {} = {};",
                            self.owned_type(&a.shape),
                            self.read_expr(&a.shape, "data", ReadMode::Arg, &a.aidl)
                        ));
                    }
                    Dir::InOut => {
                        let h = a.held();
                        out.line(&format!(
                            "let mut {v}: {} = {};",
                            self.owned_type(&h),
                            self.read_expr(&h, "data", ReadMode::Arg, &a.aidl)
                        ));
                    }
                    Dir::Out => {
                        let h = a.held();
                        let init = if h.wrap == Wrap::Array {
                            format!("{rt}::default_vec({rt}::read_out_len(data)?)")
                        } else {
                            "::std::default::Default::default()".to_string()
                        };
                        out.line(&format!("let mut {v}: {} = {init};", self.owned_type(&h)));
                    }
                }
            }
            let tuple: Vec<String> = (0..p.args.len()).map(|i| format!("a{i}")).collect();
            out.line(&format!("::std::result::Result::Ok(({},))", tuple.join(", ")));
            out.close("})();");
            let pat: Vec<String> = p
                .args
                .iter()
                .enumerate()
                .map(|(i, a)| if a.dir == Dir::In { format!("a{i}") } else { format!("mut a{i}") })
                .collect();
            out.line(&format!(
                "let ({},) = match args {{ ::std::result::Result::Ok(v) => v, ::std::result::Result::Err(e) => return {rt}::arg_err(e, reply, oneway) }};",
                pat.join(", ")
            ));
        }
        let call: Vec<String> = p
            .args
            .iter()
            .enumerate()
            .map(|(i, a)| match a.dir {
                Dir::In => self.borrow_of(&a.shape, &format!("a{i}")),
                _ => format!("&mut a{i}"),
            })
            .collect();
        out.line(&format!("let result = t.{}({});", p.name, call.join(", ")));
        out.open("match result {");
        out.line(&format!("::std::result::Result::Err(e) => {rt}::stub_err(e, reply, oneway),"));
        if p.oneway {
            out.line("::std::result::Result::Ok(_) => ::rbbinder::status::OK,");
        } else {
            let has_ret = p.ret.is_some();
            out.open(&format!(
                "::std::result::Result::Ok({}) => {{",
                if has_ret { "r" } else { "_" }
            ));
            out.open("let written = (|| -> ::rbbinder::PResult<()> {");
            out.line("::rbbinder::Status::write_ok(reply);");
            if let Some(r) = &p.ret {
                out.line(&self.write_stmt(r, "reply", &self.borrow_of(r, "r")));
            }
            for (i, a) in p.args.iter().enumerate() {
                if a.dir != Dir::In {
                    let h = a.held();
                    out.line(&self.write_stmt(&h, "reply", &self.borrow_of(&h, &format!("a{i}"))));
                }
            }
            out.line("::std::result::Result::Ok(())");
            out.close("})();");
            out.line("match written { ::std::result::Result::Ok(()) => ::rbbinder::status::OK, ::std::result::Result::Err(s) => s }");
            out.close("}");
        }
        out.close("}");
        out.close("}");
    }

    fn gen_proxy_method(&self, p: &MethodPlan, out: &mut Out) {
        out.open(&format!("fn {}(&self{}) -> {} {{", p.name, self.params(p), self.ret_type(p)));
        out.line("let __data = &mut ::rbbinder::Parcel::new();");
        out.line("__data.write_interface_token(DESCRIPTOR);");
        for a in &p.args {
            match a.dir {
                Dir::Out if a.shape.wrap == Wrap::Array => {
                    out.line(&format!("__data.write_i32({}.len() as i32);", a.name));
                }
                Dir::Out => {}
                Dir::In => out.line(&self.write_stmt(&a.shape, "__data", &a.name)),
                Dir::InOut => {
                    let h = a.held();
                    out.line(&self.write_stmt(&h, "__data", &self.borrow_of(&h, &format!("(*{})", a.name))));
                }
            }
        }
        if p.oneway {
            out.line(&format!(
                "self.binder.transact(transactions::{}, &*__data, ::rbbinder::FLAG_ONEWAY).map_err(::rbbinder::Status::Transport)?;",
                p.konst
            ));
            out.line("::std::result::Result::Ok(())");
            out.close("}");
            return;
        }
        out.line(&format!(
            "let mut __reply = self.binder.transact(transactions::{}, &*__data, 0).map_err(::rbbinder::Status::Transport)?;",
            p.konst
        ));
        out.line("let __reply = &mut __reply;");
        out.line("::rbbinder::Status::read_header(__reply)?;");
        if let Some(r) = &p.ret {
            out.line(&format!("let __result: {} = {};", self.owned_type(r), self.read_expr(r, "__reply", ReadMode::Arg, "return value")));
        }
        for a in &p.args {
            if a.dir == Dir::In {
                continue;
            }
            let h = a.held();
            let name = &a.name;
            if h.wrap == Wrap::Scalar {
                let Elem::Parcel { rust, .. } = &h.elem else { continue };
                if h.nullable {
                    out.line(&format!(
                        "*{name} = if __reply.read_i32()? != 0 {{ ::std::option::Option::Some(<{rust} as ::rbbinder::Parcelable>::read_from_parcel(__reply)?) }} else {{ ::std::option::Option::None }};"
                    ));
                } else {
                    out.line(&format!(
                        "if __reply.read_i32()? != 0 {{ *{name} = <{rust} as ::rbbinder::Parcelable>::read_from_parcel(__reply)?; }}"
                    ));
                }
            } else {
                out.line(&format!("*{name} = {};", self.read_expr(&h, "__reply", ReadMode::Arg, &a.aidl)));
            }
        }
        if p.ret.is_some() {
            out.line("::std::result::Result::Ok(__result)");
        } else {
            out.line("::std::result::Result::Ok(())");
        }
        out.close("}");
    }
}

/// `out`/`inout` are only legal for parcelables, arrays, lists and maps (not for what has no default).
fn out_ok(s: &Shape) -> bool {
    match s.wrap {
        Wrap::Scalar => matches!(s.elem, Elem::Parcel { default: true, .. }),
        _ => !matches!(s.elem, Elem::Binder | Elem::RawFd | Elem::Pfd | Elem::CharSeq),
    }
}

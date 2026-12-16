//! Recursive-descent parser for AIDL (`aidl_language_y.yy`).
//!
//! Everything in the grammar is parsed; annotations are kept as data and never
//! rejected. A real syntax error is reported as `file:line:col: message`.

use crate::ast::*;
use crate::lexer::{lex, Tok, Token};

pub fn parse(file: &str, src: &str) -> Result<Document, ParseError> {
    let toks = lex(file, src)?;
    let mut p = Parser { file, toks, pos: 0, split_gt: false };
    p.document()
}

struct Parser<'a> {
    file: &'a str,
    toks: Vec<Token>,
    pos: usize,
    /// Unused hook: `>>` is already two tokens.
    #[allow(dead_code)]
    split_gt: bool,
}

type PResult<T> = Result<T, ParseError>;

const DECL_KEYWORDS: [&str; 4] = ["parcelable", "interface", "enum", "union"];

impl<'a> Parser<'a> {
    fn peek(&self) -> &Tok {
        &self.toks[self.pos].tok
    }
    fn peek_at(&self, n: usize) -> &Tok {
        let i = (self.pos + n).min(self.toks.len() - 1);
        &self.toks[i].tok
    }
    fn loc(&self) -> Loc {
        self.toks[self.pos].loc
    }
    fn bump(&mut self) -> Token {
        let t = self.toks[self.pos].clone();
        if self.pos + 1 < self.toks.len() {
            self.pos += 1;
        }
        t
    }
    fn err<T>(&self, msg: impl Into<String>) -> PResult<T> {
        let l = self.loc();
        Err(ParseError { file: self.file.to_string(), line: l.line, col: l.col, msg: msg.into() })
    }
    fn describe(&self) -> String {
        match self.peek() {
            Tok::Ident(s) => format!("'{s}'"),
            Tok::Annotation(s) => format!("'@{s}'"),
            Tok::Int(s) | Tok::Float(s) => format!("'{s}'"),
            Tok::Str(_) => "a string literal".into(),
            Tok::Char(_) => "a char literal".into(),
            Tok::Sym(s) => format!("'{s}'"),
            Tok::Eof => "end of file".into(),
        }
    }
    fn is_sym(&self, s: &str) -> bool {
        matches!(self.peek(), Tok::Sym(x) if *x == s)
    }
    fn eat_sym(&mut self, s: &str) -> bool {
        if self.is_sym(s) {
            self.bump();
            true
        } else {
            false
        }
    }
    fn expect_sym(&mut self, s: &str) -> PResult<()> {
        if self.eat_sym(s) {
            Ok(())
        } else {
            self.err(format!("expected '{s}', found {}", self.describe()))
        }
    }
    fn is_kw(&self, s: &str) -> bool {
        matches!(self.peek(), Tok::Ident(x) if x == s)
    }
    fn eat_kw(&mut self, s: &str) -> bool {
        if self.is_kw(s) {
            self.bump();
            true
        } else {
            false
        }
    }
    fn expect_kw(&mut self, s: &str) -> PResult<()> {
        if self.eat_kw(s) {
            Ok(())
        } else {
            self.err(format!("expected '{s}', found {}", self.describe()))
        }
    }

    /// Words that cannot be used as identifiers.
    fn is_reserved(s: &str) -> bool {
        matches!(
            s,
            "package"
                | "import"
                | "parcelable"
                | "interface"
                | "oneway"
                | "enum"
                | "union"
                | "const"
                | "in"
                | "out"
                | "inout"
                | "true"
                | "false"
        )
    }

    fn ident(&mut self) -> PResult<String> {
        match self.peek() {
            Tok::Ident(s) if !Self::is_reserved(s) => {
                let s = s.clone();
                self.bump();
                Ok(s)
            }
            _ => self.err(format!("expected an identifier, found {}", self.describe())),
        }
    }

    fn qualified_name(&mut self) -> PResult<String> {
        let mut s = self.ident()?;
        while self.is_sym(".") && matches!(self.peek_at(1), Tok::Ident(_)) {
            self.bump();
            s.push('.');
            s.push_str(&self.ident()?);
        }
        Ok(s)
    }

    // ---- document ------------------------------------------------------

    fn document(&mut self) -> PResult<Document> {
        let mut doc = Document {
            path: self.file.to_string(),
            package: String::new(),
            imports: Vec::new(),
            types: Vec::new(),
        };
        if self.eat_kw("package") {
            doc.package = self.qualified_name()?;
            self.expect_sym(";")?;
        }
        while self.eat_kw("import") {
            doc.imports.push(self.qualified_name()?);
            self.expect_sym(";")?;
        }
        while *self.peek() != Tok::Eof {
            let anns = self.annotations()?;
            doc.types.push(self.decl(anns)?);
        }
        Ok(doc)
    }

    // ---- annotations ---------------------------------------------------

    fn annotations(&mut self) -> PResult<Vec<Annotation>> {
        let mut v = Vec::new();
        while let Tok::Annotation(name) = self.peek().clone() {
            let loc = self.loc();
            self.bump();
            let mut params = Vec::new();
            if self.eat_sym("(") {
                if self.is_sym(")") {
                    // @Foo()
                } else if matches!(self.peek(), Tok::Ident(_)) && matches!(self.peek_at(1), Tok::Sym("="))
                {
                    loop {
                        let k = self.ident()?;
                        self.expect_sym("=")?;
                        let e = self.expr()?;
                        if params.iter().any(|(pk, _): &(String, Expr)| *pk == k) {
                            return self.err(format!("Trying to redefine parameter {k}."));
                        }
                        params.push((k, e));
                        if !self.eat_sym(",") {
                            break;
                        }
                    }
                } else {
                    let e = self.expr()?;
                    params.push(("value".to_string(), e));
                }
                self.expect_sym(")")?;
            }
            v.push(Annotation { name, params, loc });
        }
        Ok(v)
    }

    // ---- declarations --------------------------------------------------

    fn decl(&mut self, annotations: Vec<Annotation>) -> PResult<TypeDecl> {
        let loc = self.loc();
        if self.eat_kw("parcelable") {
            return self.parcelable(annotations, loc);
        }
        if self.is_kw("interface") || self.is_kw("oneway") {
            let oneway = self.eat_kw("oneway");
            let iloc = self.loc();
            self.expect_kw("interface")?;
            let name = self.qualified_name()?;
            let mut i = Interface { oneway, ..Default::default() };
            let mut nested = Vec::new();
            if self.eat_sym(";") {
                i.forward = true;
            } else {
                self.expect_sym("{")?;
                self.interface_members(&mut i, &mut nested)?;
            }
            return Ok(TypeDecl { name, annotations, kind: Kind::Interface(i), nested, loc: iloc });
        }
        if self.eat_kw("enum") {
            let eloc = self.loc();
            let name = self.qualified_name()?;
            self.expect_sym("{")?;
            let mut enumerators = Vec::new();
            loop {
                if self.is_sym("}") && !enumerators.is_empty() {
                    break;
                }
                let l = self.loc();
                let n = self.ident()?;
                let value = if self.eat_sym("=") { Some(self.expr()?) } else { None };
                enumerators.push(Enumerator { name: n, value, loc: l });
                if !self.eat_sym(",") {
                    break;
                }
            }
            self.expect_sym("}")?;
            return Ok(TypeDecl {
                name,
                annotations,
                kind: Kind::Enum { enumerators },
                nested: Vec::new(),
                loc: eloc,
            });
        }
        if self.eat_kw("union") {
            let uloc = self.loc();
            let name = self.qualified_name()?;
            let type_params = self.type_params()?;
            self.expect_sym("{")?;
            let (fields, consts, nested) = self.parcelable_members()?;
            return Ok(TypeDecl {
                name,
                annotations,
                kind: Kind::Union { type_params, fields, consts },
                nested,
                loc: uloc,
            });
        }
        self.err(format!(
            "expected 'parcelable', 'interface', 'enum' or 'union', found {}",
            self.describe()
        ))
    }

    fn type_params(&mut self) -> PResult<Vec<String>> {
        let mut v = Vec::new();
        if self.eat_sym("<") {
            loop {
                let _ = self.annotations()?;
                v.push(self.ident()?);
                if !self.eat_sym(",") {
                    break;
                }
            }
            self.expect_sym(">")?;
        }
        Ok(v)
    }

    fn parcelable(&mut self, annotations: Vec<Annotation>, _kw: Loc) -> PResult<TypeDecl> {
        let loc = self.loc();
        let name = self.qualified_name()?;
        let type_params = self.type_params()?;
        let mut p = Parcelable { type_params, ..Default::default() };
        let mut nested = Vec::new();
        if self.eat_sym("{") {
            p.structured = true;
            let (fields, consts, n) = self.parcelable_members()?;
            p.fields = fields;
            p.consts = consts;
            nested = n;
        } else {
            loop {
                let which = match self.peek() {
                    Tok::Ident(s) if s == "cpp_header" || s == "ndk_header" || s == "rust_type" => s.clone(),
                    _ => break,
                };
                self.bump();
                let Tok::Str(s) = self.peek().clone() else {
                    return self.err(format!("expected a string after '{which}', found {}", self.describe()));
                };
                self.bump();
                match which.as_str() {
                    "cpp_header" => p.cpp_header = Some(s),
                    "ndk_header" => p.ndk_header = Some(s),
                    _ => p.rust_type = Some(s),
                }
            }
            self.expect_sym(";")?;
        }
        Ok(TypeDecl { name, annotations, kind: Kind::Parcelable(p), nested, loc })
    }

    /// Members of a parcelable or union after '{' (consumes the '}').
    fn parcelable_members(&mut self) -> PResult<(Vec<Field>, Vec<Constant>, Vec<TypeDecl>)> {
        let (mut fields, mut consts, mut nested) = (Vec::new(), Vec::new(), Vec::new());
        loop {
            if self.eat_sym("}") {
                break;
            }
            if *self.peek() == Tok::Eof {
                return self.err("expected '}', found end of file");
            }
            let anns = self.annotations()?;
            if self.is_kw("const") {
                consts.push(self.constant()?);
            } else if self.starts_decl() {
                nested.push(self.decl(anns)?);
            } else {
                let ty = self.type_ref(anns)?;
                let loc = self.loc();
                let name = self.ident()?;
                let default = if self.eat_sym("=") { Some(self.expr()?) } else { None };
                self.expect_sym(";")?;
                fields.push(Field { ty, name, default, loc });
            }
        }
        Ok((fields, consts, nested))
    }

    fn starts_decl(&self) -> bool {
        match self.peek() {
            Tok::Ident(s) if DECL_KEYWORDS.contains(&s.as_str()) => true,
            Tok::Ident(s) if s == "oneway" => matches!(self.peek_at(1), Tok::Ident(i) if i == "interface"),
            _ => false,
        }
    }

    fn interface_members(&mut self, i: &mut Interface, nested: &mut Vec<TypeDecl>) -> PResult<()> {
        loop {
            if self.eat_sym("}") {
                return Ok(());
            }
            if *self.peek() == Tok::Eof {
                return self.err("expected '}', found end of file");
            }
            let anns = self.annotations()?;
            if self.is_kw("const") {
                let mut c = self.constant()?;
                c.ty.annotations.splice(0..0, anns);
                i.consts.push(c);
            } else if self.starts_decl() {
                nested.push(self.decl(anns)?);
            } else {
                let oneway = self.eat_kw("oneway");
                let ret = self.type_ref(anns)?;
                let loc = self.loc();
                let name = self.ident()?;
                self.expect_sym("(")?;
                let mut args = Vec::new();
                if !self.is_sym(")") {
                    loop {
                        args.push(self.arg()?);
                        if !self.eat_sym(",") {
                            break;
                        }
                    }
                }
                self.expect_sym(")")?;
                let id = if self.eat_sym("=") {
                    match self.peek().clone() {
                        Tok::Int(t) => {
                            let l = self.loc();
                            self.bump();
                            match parse_int_text(&t) {
                                Some((v, _, _)) if v >= 0 && v <= i32::MAX as i128 => Some(v as i32),
                                _ => {
                                    return Err(ParseError {
                                        file: self.file.to_string(),
                                        line: l.line,
                                        col: l.col,
                                        msg: format!("Could not parse int value: {t}"),
                                    })
                                }
                            }
                        }
                        _ => return self.err(format!("expected a method id, found {}", self.describe())),
                    }
                } else {
                    None
                };
                self.expect_sym(";")?;
                i.methods.push(Method { oneway, ret, name, args, id, loc });
            }
        }
    }

    fn constant(&mut self) -> PResult<Constant> {
        self.expect_kw("const")?;
        let ty = self.type_ref(Vec::new())?;
        let loc = self.loc();
        let name = self.ident()?;
        self.expect_sym("=")?;
        let value = self.expr()?;
        self.expect_sym(";")?;
        Ok(Constant { ty, name, value, loc })
    }

    fn arg(&mut self) -> PResult<Arg> {
        let dir = if self.eat_kw("in") {
            Some(Direction::In)
        } else if self.eat_kw("out") {
            Some(Direction::Out)
        } else if self.eat_kw("inout") {
            Some(Direction::InOut)
        } else {
            None
        };
        let anns = self.annotations()?;
        let ty = self.type_ref(anns)?;
        let loc = self.loc();
        let name = self.ident()?;
        Ok(Arg { dir, ty, name, loc })
    }

    // ---- types ---------------------------------------------------------

    /// `annotations` were already parsed by the caller (merged with any found here).
    fn type_ref(&mut self, mut annotations: Vec<Annotation>) -> PResult<TypeRef> {
        annotations.extend(self.annotations()?);
        let loc = self.loc();
        let name = self.qualified_name()?;
        let mut t = TypeRef { annotations, name, args: Vec::new(), dims: Vec::new(), loc };
        if self.eat_sym("<") {
            loop {
                let anns = self.annotations()?;
                if !anns.is_empty() {
                    return self.err("Annotations for type arguments are not supported.");
                }
                t.args.push(self.type_ref(Vec::new())?);
                if !self.eat_sym(",") {
                    break;
                }
            }
            self.expect_sym(">")?;
        }
        loop {
            // `type annotation_list '[' ... ']'` (annotations on arrays are rejected by aidl itself)
            if self.is_sym("[") {
                self.bump();
                if self.eat_sym("]") {
                    t.dims.push(Dim::Dynamic);
                } else {
                    let e = self.expr()?;
                    self.expect_sym("]")?;
                    t.dims.push(Dim::Fixed(e));
                }
            } else {
                break;
            }
        }
        Ok(t)
    }

    // ---- constant expressions -------------------------------------------

    pub(crate) fn expr(&mut self) -> PResult<Expr> {
        self.binary(0)
    }

    /// The binary operator at the cursor with its precedence level (higher binds tighter).
    fn binop(&self) -> Option<(&'static str, u8, usize)> {
        let Tok::Sym(s) = self.peek() else { return None };
        let r = match *s {
            "||" => ("||", 1, 1),
            "&&" => ("&&", 2, 1),
            "|" => ("|", 3, 1),
            "^" => ("^", 4, 1),
            "&" => ("&", 5, 1),
            "==" => ("==", 6, 1),
            "!=" => ("!=", 6, 1),
            "<" => ("<", 7, 1),
            "<=" => ("<=", 7, 1),
            ">=" => (">=", 7, 1),
            ">" => {
                // `>>` = two adjacent '>'
                let a = &self.toks[self.pos];
                let b = &self.toks[(self.pos + 1).min(self.toks.len() - 1)];
                if matches!(b.tok, Tok::Sym(">")) && a.end == b.start {
                    (">>", 8, 2)
                } else {
                    (">", 7, 1)
                }
            }
            "<<" => ("<<", 8, 1),
            "+" => ("+", 9, 1),
            "-" => ("-", 9, 1),
            "*" => ("*", 10, 1),
            "/" => ("/", 10, 1),
            "%" => ("%", 10, 1),
            _ => return None,
        };
        Some(r)
    }

    fn binary(&mut self, min_prec: u8) -> PResult<Expr> {
        let mut lhs = self.unary()?;
        while let Some((op, prec, ntok)) = self.binop() {
            if prec < min_prec || prec == 0 {
                break;
            }
            for _ in 0..ntok {
                self.bump();
            }
            let rhs = self.binary(prec + 1)?;
            lhs = Expr::Binary(op, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn unary(&mut self) -> PResult<Expr> {
        for op in ["+", "-", "!", "~"] {
            if self.is_sym(op) {
                self.bump();
                let e = self.unary()?;
                return Ok(Expr::Unary(op, Box::new(e)));
            }
        }
        self.primary()
    }

    fn primary(&mut self) -> PResult<Expr> {
        let loc = self.loc();
        match self.peek().clone() {
            Tok::Int(t) => {
                self.bump();
                match parse_int_text(&t) {
                    Some((value, suffix, hex)) => Ok(Expr::Int { value, suffix, hex }),
                    None => Err(ParseError {
                        file: self.file.to_string(),
                        line: loc.line,
                        col: loc.col,
                        msg: format!("Could not parse integer: {t}"),
                    }),
                }
            }
            Tok::Float(t) => {
                self.bump();
                let single = t.ends_with('f') || t.ends_with('F');
                let body = t.trim_end_matches(['f', 'F']).replace('_', "");
                match body.parse::<f64>() {
                    Ok(value) => Ok(Expr::Float { value, single }),
                    Err(_) => Err(ParseError {
                        file: self.file.to_string(),
                        line: loc.line,
                        col: loc.col,
                        msg: format!("Could not parse float: {t}"),
                    }),
                }
            }
            Tok::Str(s) => {
                self.bump();
                Ok(Expr::Str(unescape(&s)))
            }
            Tok::Char(s) => {
                self.bump();
                let u = unescape(&s);
                Ok(Expr::Char(u.chars().next().unwrap_or('\0')))
            }
            Tok::Ident(s) if s == "true" => {
                self.bump();
                Ok(Expr::Bool(true))
            }
            Tok::Ident(s) if s == "false" => {
                self.bump();
                Ok(Expr::Bool(false))
            }
            Tok::Ident(_) => Ok(Expr::Ref(self.qualified_name()?)),
            Tok::Sym("{") => {
                self.bump();
                let mut v = Vec::new();
                while !self.is_sym("}") {
                    v.push(self.expr()?);
                    if !self.eat_sym(",") {
                        break;
                    }
                }
                self.expect_sym("}")?;
                Ok(Expr::Array(v))
            }
            Tok::Sym("(") => {
                self.bump();
                let e = self.expr()?;
                self.expect_sym(")")?;
                Ok(e)
            }
            _ => self.err(format!("expected a constant expression, found {}", self.describe())),
        }
    }
}

/// Parses an AIDL integer literal (`10`, `1_000`, `0xFFL`, `5u8`...).
pub fn parse_int_text(t: &str) -> Option<(i128, IntSuffix, bool)> {
    let mut s = t.to_string();
    let mut suffix = IntSuffix::None;
    // 'u' is not a hex digit, so these suffixes are unambiguous
    for (suf, v) in [("u8", IntSuffix::U8), ("u32", IntSuffix::U32), ("u64", IntSuffix::U64)] {
        if s.ends_with(suf) {
            s.truncate(s.len() - suf.len());
            suffix = v;
            break;
        }
    }
    while s.ends_with('l') || s.ends_with('L') {
        s.pop();
        suffix = IntSuffix::Long;
    }
    let s = s.replace('_', "");
    if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        i128::from_str_radix(h, 16).ok().map(|v| (v, suffix, true))
    } else {
        s.parse::<i128>().ok().map(|v| (v, suffix, false))
    }
}

/// Processes the escapes of a string/char literal body.
pub fn unescape(s: &str) -> String {
    let mut out = String::new();
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('0') => out.push('\0'),
            Some('b') => out.push('\u{8}'),
            Some('f') => out.push('\u{c}'),
            Some('u') => {
                let hex: String = (0..4).filter_map(|_| it.next()).collect();
                if let Some(ch) = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                    out.push(ch);
                }
            }
            Some(o) => out.push(o),
            None => out.push('\\'),
        }
    }
    out
}

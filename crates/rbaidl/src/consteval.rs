//! Constant expressions: `const int X = 1 << 3;`, field defaults, enumerator values.
//!
//! Integers are evaluated in 128 bits and truncated to the declared type when printed, which is what
//! the fixed-width arithmetic of the real compiler gives for every value used in the Android tree.

use std::collections::HashMap;

use crate::ast::*;
use crate::tree::{Resolved, Scope, SourceTree};

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Int(i128),
    Float(f64),
    Bool(bool),
    Char(char),
    Str(String),
    Array(Vec<Value>),
}

impl Value {
    pub fn as_int(&self) -> Option<i128> {
        match self {
            Value::Int(i) => Some(*i),
            Value::Bool(b) => Some(*b as i128),
            Value::Char(c) => Some(*c as i128),
            Value::Float(f) => Some(*f as i128),
            _ => None,
        }
    }
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Float(f) => Some(*f),
            Value::Int(i) => Some(*i as f64),
            Value::Char(c) => Some(*c as u32 as f64),
            _ => None,
        }
    }
}

/// Extra names visible while evaluating (previous enumerators of an enum being defined).
pub type Locals = HashMap<String, Value>;

pub struct Evaluator<'a> {
    pub tree: &'a SourceTree,
}

impl<'a> Evaluator<'a> {
    pub fn new(tree: &'a SourceTree) -> Self {
        Evaluator { tree }
    }

    pub fn eval(&self, scope: &Scope<'a>, e: &Expr, locals: &Locals) -> Result<Value, String> {
        self.eval_depth(scope, e, locals, 0)
    }

    fn eval_depth(&self, scope: &Scope<'a>, e: &Expr, locals: &Locals, depth: u32) -> Result<Value, String> {
        if depth > 32 {
            return Err("constant expression too deep (cyclic reference?)".into());
        }
        let ev = |x: &Expr| self.eval_depth(scope, x, locals, depth + 1);
        Ok(match e {
            Expr::Int { value, .. } => Value::Int(*value),
            Expr::Float { value, .. } => Value::Float(*value),
            Expr::Bool(b) => Value::Bool(*b),
            Expr::Char(c) => Value::Char(*c),
            Expr::Str(s) => Value::Str(s.clone()),
            Expr::Array(v) => Value::Array(v.iter().map(ev).collect::<Result<_, _>>()?),
            Expr::Ref(n) => self.lookup_ref(scope, n, locals, depth)?,
            Expr::Unary(op, x) => {
                let v = ev(x)?;
                match (*op, &v) {
                    ("-", Value::Float(f)) => Value::Float(-f),
                    ("+", Value::Float(_)) => v,
                    ("-", _) => Value::Int(-v.as_int().ok_or("bad operand of unary -")?),
                    ("+", _) => Value::Int(v.as_int().ok_or("bad operand of unary +")?),
                    ("~", _) => Value::Int(!v.as_int().ok_or("bad operand of ~")?),
                    ("!", _) => Value::Bool(!truthy(&v)?),
                    _ => return Err(format!("unknown unary operator {op}")),
                }
            }
            Expr::Binary(op, a, b) => {
                let (x, y) = (ev(a)?, ev(b)?);
                binary(op, x, y)?
            }
        })
    }

    fn lookup_ref(&self, scope: &Scope<'a>, name: &str, locals: &Locals, depth: u32) -> Result<Value, String> {
        if let Some(v) = locals.get(name) {
            return Ok(v.clone());
        }
        if !name.contains('.') {
            // constants of the enclosing types, innermost first
            for t in scope.chain.iter().rev() {
                if let Some(c) = t.consts().iter().find(|c| c.name == name) {
                    let sc = Scope { doc: scope.doc, chain: scope.chain.clone() };
                    return self.eval_depth(&sc, &c.value, &Locals::new(), depth + 1);
                }
            }
            return Err(format!("unknown constant '{name}'"));
        }
        let (prefix, last) = name.rsplit_once('.').unwrap();
        match self.tree.resolve(scope, prefix) {
            Resolved::Defined(canon) => {
                let def = self.tree.lookup(&canon).ok_or("type vanished")?;
                let sc = self.tree.scope_of(&def);
                if let Some(c) = def.decl.consts().iter().find(|c| c.name == last) {
                    return self.eval_depth(&sc, &c.value, &Locals::new(), depth + 1);
                }
                if let Kind::Enum { .. } = &def.decl.kind {
                    let vals = self.enum_values(&def.canon)?;
                    if let Some((_, v)) = vals.iter().find(|(n, _)| n == last) {
                        return Ok(Value::Int(*v));
                    }
                }
                Err(format!("'{last}' is not a member of {canon}"))
            }
            _ => Err(format!("cannot resolve '{name}'")),
        }
    }

    /// The enumerators of an enum with their values (explicit, or previous + 1 starting at 0).
    pub fn enum_values(&self, canon: &str) -> Result<Vec<(String, i128)>, String> {
        let def = self.tree.lookup(canon).ok_or_else(|| format!("no enum {canon}"))?;
        let Kind::Enum { enumerators } = &def.decl.kind else {
            return Err(format!("{canon} is not an enum"));
        };
        let sc = self.tree.scope_of(&def);
        let mut out: Vec<(String, i128)> = Vec::new();
        let mut locals = Locals::new();
        let mut next: i128 = 0;
        for en in enumerators {
            let v = match &en.value {
                Some(e) => self
                    .eval(&sc, e, &locals)?
                    .as_int()
                    .ok_or_else(|| format!("enumerator {} is not an integer", en.name))?,
                None => next,
            };
            locals.insert(en.name.clone(), Value::Int(v));
            out.push((en.name.clone(), v));
            next = v + 1;
        }
        Ok(out)
    }
}

fn truthy(v: &Value) -> Result<bool, String> {
    match v {
        Value::Bool(b) => Ok(*b),
        Value::Int(i) => Ok(*i != 0),
        _ => Err("not a boolean".into()),
    }
}

fn binary(op: &str, x: Value, y: Value) -> Result<Value, String> {
    if let (Value::Str(a), Value::Str(b)) = (&x, &y) {
        return match op {
            "+" => Ok(Value::Str(format!("{a}{b}"))),
            "==" => Ok(Value::Bool(a == b)),
            "!=" => Ok(Value::Bool(a != b)),
            _ => Err(format!("operator {op} on strings")),
        };
    }
    if matches!(op, "&&" | "||") {
        let (a, b) = (truthy(&x)?, truthy(&y)?);
        return Ok(Value::Bool(if op == "&&" { a && b } else { a || b }));
    }
    if matches!(x, Value::Float(_)) || matches!(y, Value::Float(_)) {
        let (a, b) = (x.as_f64().ok_or("bad float operand")?, y.as_f64().ok_or("bad float operand")?);
        return Ok(match op {
            "+" => Value::Float(a + b),
            "-" => Value::Float(a - b),
            "*" => Value::Float(a * b),
            "/" => Value::Float(a / b),
            "==" => Value::Bool(a == b),
            "!=" => Value::Bool(a != b),
            "<" => Value::Bool(a < b),
            ">" => Value::Bool(a > b),
            "<=" => Value::Bool(a <= b),
            ">=" => Value::Bool(a >= b),
            _ => return Err(format!("operator {op} on floats")),
        });
    }
    let (a, b) = (x.as_int().ok_or("bad operand")?, y.as_int().ok_or("bad operand")?);
    Ok(match op {
        "+" => Value::Int(a + b),
        "-" => Value::Int(a - b),
        "*" => Value::Int(a.checked_mul(b).ok_or("overflow")?),
        "/" => Value::Int(a.checked_div(b).ok_or("division by zero")?),
        "%" => Value::Int(a.checked_rem(b).ok_or("division by zero")?),
        "&" => Value::Int(a & b),
        "|" => Value::Int(a | b),
        "^" => Value::Int(a ^ b),
        "<<" => Value::Int(a.checked_shl(u32::try_from(b).map_err(|_| "bad shift")?).ok_or("bad shift")?),
        ">>" => Value::Int(a.checked_shr(u32::try_from(b).map_err(|_| "bad shift")?).ok_or("bad shift")?),
        "==" => Value::Bool(a == b),
        "!=" => Value::Bool(a != b),
        "<" => Value::Bool(a < b),
        ">" => Value::Bool(a > b),
        "<=" => Value::Bool(a <= b),
        ">=" => Value::Bool(a >= b),
        _ => return Err(format!("unknown operator {op}")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(src: &str) -> SourceTree {
        let t = SourceTree::from_sources(&[("a/IFoo.aidl".to_string(), src.to_string())]);
        assert!(t.errors.is_empty(), "{:?}", t.errors);
        t
    }

    #[test]
    fn evaluates_expressions_and_references() {
        let tree = t("package a; interface IFoo { const int A = 1 << 3; const int B = A | 2; const int C = (B + 1) * 2 - 3 % 2; const long D = ~0L; const String S = \"x\" + \"y\"; const int NEG = -5; } ");
        let d = tree.lookup("a.IFoo").unwrap();
        let sc = tree.scope_of(&d);
        let ev = Evaluator::new(&tree);
        let get = |n: &str| {
            let c = d.decl.consts().iter().find(|c| c.name == n).unwrap();
            ev.eval(&sc, &c.value, &Locals::new()).unwrap()
        };
        assert_eq!(get("A"), Value::Int(8));
        assert_eq!(get("B"), Value::Int(10));
        assert_eq!(get("C"), Value::Int(21));
        assert_eq!(get("D"), Value::Int(-1));
        assert_eq!(get("S"), Value::Str("xy".into()));
        assert_eq!(get("NEG"), Value::Int(-5));
    }

    #[test]
    fn enum_values_and_qualified_refs() {
        let tree = t("package a; @Backing(type=\"int\") enum E { A, B = 5, C, D = B | 16 } interface IFoo { const int X = E.C; const int Y = 8 >> 1; }");
        let ev = Evaluator::new(&tree);
        assert_eq!(
            ev.enum_values("a.E").unwrap(),
            vec![("A".into(), 0), ("B".into(), 5), ("C".into(), 6), ("D".into(), 21)]
        );
        let d = tree.lookup("a.IFoo").unwrap();
        let sc = tree.scope_of(&d);
        assert_eq!(ev.eval(&sc, &d.decl.consts()[0].value, &Locals::new()).unwrap(), Value::Int(6));
        assert_eq!(ev.eval(&sc, &d.decl.consts()[1].value, &Locals::new()).unwrap(), Value::Int(4));
    }

    #[test]
    fn cyclic_constants_are_an_error_not_a_hang() {
        let tree = t("package a; interface IFoo { const int A = B; const int B = A; }");
        let d = tree.lookup("a.IFoo").unwrap();
        let sc = tree.scope_of(&d);
        assert!(Evaluator::new(&tree).eval(&sc, &d.decl.consts()[0].value, &Locals::new()).is_err());
    }
}

//! The mapping file (`crates/rbifaces/map.cfg`): which Rust types stand for AIDL/Java parcelables.
//!
//! ```text
//! # comment
//! android.graphics.Rect = rbabi_base::Rect     # a Rust type implementing rbbinder::Parcelable
//! opaque android.os.Bundle                     # carried as raw bytes, ::rbaidl::rt::Bundle
//! binder android.app.IFoo                      # an interface not in the tree: marshalled as an IBinder
//! skip android.app.IBar                        # generate nothing for this interface
//! skip android.app.IBar.method                 # leave this method unsupported
//! default android.graphics.Rect                # this mapped type implements Default
//! derive = Debug                               # derives of generated structs/unions (default: Debug)
//! null_policy = lenient                        # or strict (see docs/AIDL.md)
//! nullable_in = IFoo.bar:a,b                   # a null is accepted for in-arguments a and b of IFoo.bar (Option<&T>); `bar*`, `*` allowed
//! nullable_return = IFoo.bar                   # IFoo.bar may return null (Option<T>)
//! ```

use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mapping {
    /// A Rust type that is a `rbbinder::Parcelable`: the whole value after the object marker.
    Parcelable(String),
    /// Carried as an `IBinder`.
    Binder,
    /// A length-prefixed Bundle-like parcelable, carried as raw bytes (`rt::Bundle`).
    Opaque,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NullPolicy {
    /// A null String/array/List/Map in a non-`@nullable` position reads as empty (what a Java peer may send).
    Lenient,
    /// A null there fails the call with a `NullPointerException` reply.
    Strict,
}

/// A selection of methods (and arguments) written `Interface.method:arg,arg`; `Interface` is a simple or qualified name,
/// `method` may end in `*` (a prefix), `arg` may be `*` (every argument).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MethodArgs {
    pub interface: String,
    pub method: String,
    pub args: Vec<String>,
}

impl MethodArgs {
    fn parse(v: &str, with_args: bool) -> Option<MethodArgs> {
        let (head, args) = match v.split_once(':') {
            Some((h, a)) => (h.trim(), a.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()),
            None => (v.trim(), Vec::new()),
        };
        if with_args && args.is_empty() {
            return None;
        }
        let (interface, method) = head.rsplit_once('.')?;
        if interface.is_empty() || method.is_empty() {
            return None;
        }
        Some(MethodArgs { interface: interface.to_string(), method: method.to_string(), args })
    }

    /// Whether this entry names `method` of the interface `canon`.
    pub fn matches(&self, canon: &str, method: &str) -> bool {
        let iface_ok = canon == self.interface || canon.ends_with(&format!(".{}", self.interface));
        let method_ok = match self.method.strip_suffix('*') {
            Some(prefix) => method.starts_with(prefix),
            None => method == self.method,
        };
        iface_ok && method_ok
    }
}

impl Config {
    /// Whether the argument `arg` of `canon.method` accepts null (`nullable_in`).
    pub fn arg_nullable(&self, canon: &str, method: &str, arg: &str) -> bool {
        self.nullable_in.iter().any(|m| m.matches(canon, method) && m.args.iter().any(|a| a == "*" || a == arg))
    }
    /// Whether the result of `canon.method` may be null (`nullable_return`).
    pub fn return_nullable(&self, canon: &str, method: &str) -> bool {
        self.nullable_return.iter().any(|m| m.matches(canon, method))
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    pub mappings: BTreeMap<String, Mapping>,
    pub skip_types: BTreeSet<String>,
    pub skip_methods: BTreeSet<String>,
    /// Mapped types that implement `Default` (fields of them are plain values, not `Option`s; usable as `out` parameters).
    pub has_default: BTreeSet<String>,
    /// `nullable_in = Interface.method:arg,arg`: in these arguments a null is accepted (the parameter is an `Option`).
    pub nullable_in: Vec<MethodArgs>,
    /// `nullable_return = Interface.method`: the method's result may be null (an `Option`).
    pub nullable_return: Vec<MethodArgs>,
    pub derive: Vec<String>,
    pub null_policy: NullPolicy,
    /// Path of the module that holds the generated tree, as seen from the generated code.
    pub crate_path: String,
    /// Path of the `rbaidl::rt` module as seen from the generated code.
    pub rt_path: String,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            mappings: BTreeMap::new(),
            skip_types: BTreeSet::new(),
            skip_methods: BTreeSet::new(),
            has_default: BTreeSet::new(),
            nullable_in: Vec::new(),
            nullable_return: Vec::new(),
            derive: vec!["Debug".to_string()],
            null_policy: NullPolicy::Lenient,
            crate_path: "crate::r#gen".to_string(),
            rt_path: "::rbaidl::rt".to_string(),
        }
    }
}

impl Config {
    pub fn parse(text: &str) -> Result<Config, String> {
        let mut c = Config::default();
        for (i, raw) in text.lines().enumerate() {
            let ln = i + 1;
            // `#` starts a comment at the start of a line or after whitespace (`crate::r#gen` is a path)
            let mut cut = raw.len();
            let mut prev_ws = true;
            for (i, ch) in raw.char_indices() {
                if ch == '#' && prev_ws {
                    cut = i;
                    break;
                }
                prev_ws = ch.is_whitespace();
            }
            let line = raw[..cut].trim();
            if line.is_empty() {
                continue;
            }
            let bad = |m: &str| format!("map.cfg:{ln}: {m}: `{line}`");
            if let Some(rest) = line.strip_prefix("skip ") {
                let n = rest.trim();
                if n.is_empty() {
                    return Err(bad("skip needs a name"));
                }
                // `pkg.IFoo.method` (lower-case last segment after a type) is a method; a type name otherwise
                let last = n.rsplit('.').next().unwrap_or(n);
                let prev = n.rsplit('.').nth(1).unwrap_or("");
                if last.chars().next().is_some_and(|ch| ch.is_lowercase())
                    && prev.chars().next().is_some_and(|ch| ch.is_uppercase())
                {
                    c.skip_methods.insert(n.to_string());
                } else {
                    c.skip_types.insert(n.to_string());
                }
            } else if let Some(rest) = line.strip_prefix("default ") {
                c.has_default.insert(rest.trim().to_string());
            } else if let Some(rest) = line.strip_prefix("opaque ") {
                c.mappings.insert(rest.trim().to_string(), Mapping::Opaque);
            } else if let Some(rest) = line.strip_prefix("binder ") {
                c.mappings.insert(rest.trim().to_string(), Mapping::Binder);
            } else if let Some((k, v)) = line.split_once('=') {
                let (k, v) = (k.trim(), v.trim());
                match k {
                    "derive" => {
                        c.derive = v.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
                    }
                    "null_policy" => {
                        c.null_policy = match v {
                            "lenient" => NullPolicy::Lenient,
                            "strict" => NullPolicy::Strict,
                            _ => return Err(bad("null_policy is `lenient` or `strict`")),
                        }
                    }
                    "nullable_in" => c.nullable_in.push(
                        MethodArgs::parse(v, true).ok_or_else(|| bad("nullable_in is `Interface.method:arg,arg`"))?,
                    ),
                    "nullable_return" => c.nullable_return.push(
                        MethodArgs::parse(v, false).ok_or_else(|| bad("nullable_return is `Interface.method`"))?,
                    ),
                    "crate_path" => c.crate_path = v.to_string(),
                    "rt_path" => c.rt_path = v.to_string(),
                    _ if k.contains('.') || k.chars().next().is_some_and(|ch| ch.is_uppercase()) => {
                        if v.is_empty() {
                            return Err(bad("empty Rust type"));
                        }
                        c.mappings.insert(k.to_string(), Mapping::Parcelable(v.to_string()));
                    }
                    _ => return Err(bad("unknown option")),
                }
            } else {
                return Err(bad("cannot parse the line"));
            }
        }
        Ok(c)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_every_directive() {
        let c = Config::parse(
            "# x\nandroid.graphics.Rect = rbabi_base::Rect # trailing\nopaque android.os.Bundle\nbinder a.IFoo\nskip a.IBar\nskip a.IBar.method\nderive = Debug, Clone\nnull_policy = strict\ndefault a.B\n",
        )
        .unwrap();
        assert_eq!(c.mappings["android.graphics.Rect"], Mapping::Parcelable("rbabi_base::Rect".into()));
        assert_eq!(c.mappings["android.os.Bundle"], Mapping::Opaque);
        assert_eq!(c.mappings["a.IFoo"], Mapping::Binder);
        assert!(c.skip_types.contains("a.IBar"));
        let c2 = Config::parse("crate_path = crate::r#gen # comment\n").unwrap();
        assert_eq!(c2.crate_path, "crate::r#gen");
        assert!(c.skip_methods.contains("a.IBar.method"));
        assert!(c.has_default.contains("a.B"));
        let c3 = Config::parse("nullable_in = IFoo.bar*:a, b\nnullable_in = x.IFoo.baz:*\nnullable_return = IFoo.q\n").unwrap();
        assert!(c3.arg_nullable("p.IFoo", "barX", "b") && !c3.arg_nullable("p.IFoo", "barX", "c"));
        assert!(c3.arg_nullable("x.IFoo", "baz", "anything") && !c3.arg_nullable("y.IFoo", "baz", "z"));
        assert!(c3.return_nullable("p.IFoo", "q") && !c3.return_nullable("p.IBar", "q"));
        assert!(Config::parse("nullable_in = IFoo.bar").is_err());
        assert_eq!(c.derive, vec!["Debug", "Clone"]);
        assert_eq!(c.null_policy, NullPolicy::Strict);
    }

    #[test]
    fn errors_name_the_line() {
        let e = Config::parse("a.B = x\nwat\n").unwrap_err();
        assert!(e.starts_with("map.cfg:2:"), "{e}");
        assert!(Config::parse("null_policy = maybe").is_err());
    }
}

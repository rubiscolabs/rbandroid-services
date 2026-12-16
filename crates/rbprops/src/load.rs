//! `build.prop` loading, as init's `property_service.cpp` does it (`LoadProperties`,
//! `load_properties_from_file`, `PropertyLoadBootDefaults`).
//!
//! Properties are first collected into a map in partition order, so that a later file always
//! overrides an earlier one (even for `ro.*`); only then are they set in the property area
//! (see [`crate::service::PropertyService::load_boot_defaults`]).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::info::PropertyInfoArea;
use crate::types;

/// What loading did: files read, and everything init would have logged as a warning/error.
#[derive(Clone, Debug, Default)]
pub struct LoadReport {
    /// Device paths (as in `import` lines, e.g. `/vendor/build.prop`) that were read.
    pub loaded: Vec<String>,
    pub warnings: Vec<String>,
}

/// Resolves device paths below a root directory (a rootfs), following symlinks *inside* the root
/// (an absolute link target like `/vendor` means `<root>/vendor`).
pub fn resolve_in_root(root: &Path, dev_path: &str) -> Option<PathBuf> {
    let mut resolved = PathBuf::new(); // relative to root
    let mut todo: Vec<String> = dev_path.split('/').filter(|s| !s.is_empty()).rev().map(String::from).collect();
    let mut links = 0;
    while let Some(c) = todo.pop() {
        match c.as_str() {
            "." => continue,
            ".." => {
                resolved.pop();
                continue;
            }
            _ => {}
        }
        let cand = resolved.join(&c);
        let full = root.join(&cand);
        match fs::symlink_metadata(&full) {
            Ok(m) if m.file_type().is_symlink() => {
                links += 1;
                if links > 40 {
                    return None;
                }
                let target = fs::read_link(&full).ok()?;
                if target.is_absolute() {
                    resolved = PathBuf::new();
                }
                for comp in target.components().rev() {
                    match comp {
                        Component::Normal(n) => todo.push(n.to_string_lossy().into_owned()),
                        Component::ParentDir => todo.push("..".into()),
                        _ => {}
                    }
                }
            }
            _ => resolved = cand,
        }
    }
    Some(root.join(resolved))
}

/// `ExpandProps` (util.cpp): `${name}`, `${name:-default}`, `$$`.
pub fn expand_props(src: &str, lookup: &dyn Fn(&str) -> Option<String>) -> Result<String, String> {
    let mut out = String::new();
    let mut rest = src;
    while let Some(i) = rest.find('$') {
        out.push_str(&rest[..i]);
        rest = &rest[i + 1..];
        if let Some(r) = rest.strip_prefix('$') {
            out.push('$');
            rest = r;
            continue;
        }
        if rest.is_empty() {
            return Ok(out);
        }
        let Some(r) = rest.strip_prefix('{') else {
            return Err(format!("using deprecated syntax for specifying property '{rest}', use ${{name}} instead"));
        };
        let end = r.find('}').ok_or_else(|| format!("unexpected end of string in '{src}', looking for }}"))?;
        let mut name = &r[..end];
        let mut default = "";
        if let Some(d) = name.find(":-") {
            default = &name[d + 2..];
            name = &name[..d];
        }
        rest = &r[end + 1..];
        if name.is_empty() {
            return Err(format!("invalid zero-length property name in '{src}'"));
        }
        match lookup(name) {
            Some(v) if !v.is_empty() => out.push_str(&v),
            _ if !default.is_empty() => out.push_str(default),
            _ => return Err(format!("property '{name}' doesn't exist while expanding '{src}'")),
        }
    }
    out.push_str(rest);
    Ok(out)
}

/// Loader state: where the device filesystem is, how to look up already-set properties (for
/// `${...}` in `import` lines) and how to type-check values.
pub struct Loader<'a> {
    pub root: &'a Path,
    pub info: &'a PropertyInfoArea,
    /// Reject values that do not match the property's type in the contexts (init does).
    pub enforce_types: bool,
    pub lookup: &'a dyn Fn(&str) -> Option<String>,
    pub report: LoadReport,
}

fn c_isspace(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

fn is_special(key: &str) -> bool {
    key.starts_with("ctl.") || key == "sys.powerctl" || key == "selinux.restorecon_recursive"
}

impl<'a> Loader<'a> {
    pub fn new(
        root: &'a Path,
        info: &'a PropertyInfoArea,
        enforce_types: bool,
        lookup: &'a dyn Fn(&str) -> Option<String>,
    ) -> Self {
        Loader { root, info, enforce_types, lookup, report: LoadReport::default() }
    }

    /// `load_properties_from_file`: `filter` is `None`, `"ro.foo.*"` (prefix) or `"ro.foo.bar"`
    /// (exact). Errors only when the file cannot be read.
    pub fn load_file(
        &mut self,
        dev_path: &str,
        filter: Option<&str>,
        props: &mut BTreeMap<String, String>,
    ) -> Result<(), String> {
        let path = resolve_in_root(self.root, dev_path).ok_or_else(|| format!("Couldn't load property file '{dev_path}': bad path"))?;
        let data = fs::read(&path).map_err(|e| format!("Couldn't load property file '{dev_path}': {e}"))?;
        self.report.loaded.push(dev_path.to_string());
        self.load_data(&data, filter, dev_path, props);
        Ok(())
    }

    /// Load a file from the host filesystem (an `--extra` file), same syntax.
    pub fn load_host_file(&mut self, path: &Path, props: &mut BTreeMap<String, String>) -> Result<(), String> {
        let data = fs::read(path).map_err(|e| format!("Couldn't load property file '{}': {e}", path.display()))?;
        self.report.loaded.push(path.display().to_string());
        self.load_data(&data, None, &path.display().to_string(), props);
        Ok(())
    }

    /// `LoadProperties`: parse the text. Mirrors the C code's quirks: lines need a terminating
    /// `\n` (one is appended), trailing whitespace is trimmed from the line and from the key,
    /// leading whitespace from key and value, `#` starts a comment only at the start of the line.
    pub fn load_data(&mut self, data: &[u8], filter: Option<&str>, filename: &str, props: &mut BTreeMap<String, String>) {
        let mut data = data.to_vec();
        data.push(b'\n');
        for raw in data.split(|&b| b == b'\n') {
            // (the split yields one empty tail after the last '\n': harmless)
            let mut line = raw;
            while let Some((&f, r)) = line.split_first() {
                if c_isspace(f) {
                    line = r;
                } else {
                    break;
                }
            }
            if line.first() == Some(&b'#') {
                continue;
            }
            // trailing whitespace of the line (`tmp > key` guard: a lone char is kept)
            while line.len() > 1 && c_isspace(line[line.len() - 1]) {
                line = &line[..line.len() - 1];
            }
            let text = String::from_utf8_lossy(line).into_owned();
            if filter.is_none() && text.starts_with("import ") {
                let fnm = text[7..].trim_start_matches(|c: char| c.is_ascii_whitespace());
                let (name, cond) = match fnm.find(' ') {
                    Some(i) => (&fnm[..i], Some(fnm[i + 1..].trim_start_matches(|c: char| c.is_ascii_whitespace()))),
                    None => (fnm, None),
                };
                let cond = cond.filter(|c| !c.is_empty());
                match expand_props(name, self.lookup) {
                    Err(e) => self.report.warnings.push(format!("Could not expand filename ': {e}")),
                    Ok(expanded) => {
                        if let Err(e) = self.load_file(&expanded, cond, props) {
                            self.report.warnings.push(e);
                        }
                    }
                }
                continue;
            }
            let Some(eq) = text.find('=') else { continue };
            let key = text[..eq].trim_end_matches(|c: char| c.is_ascii_whitespace());
            let value = text[eq + 1..].trim_start_matches(|c: char| c.is_ascii_whitespace());
            if let Some(f) = filter {
                if let Some(prefix) = f.strip_suffix('*') {
                    if !key.starts_with(prefix) {
                        continue;
                    }
                } else if key != f {
                    continue;
                }
            }
            if is_special(key) {
                self.report.warnings.push(format!(
                    "Ignoring disallowed property '{key}' with special meaning in prop file '{filename}'"
                ));
                continue;
            }
            match self.check(key, value) {
                Ok(()) => {
                    if let Some(old) = props.get(key) {
                        if old != value {
                            self.report.warnings.push(format!(
                                "Overriding previous property '{key}':'{old}' with new value '{value}'"
                            ));
                        }
                    }
                    props.insert(key.to_string(), value.to_string());
                }
                Err(e) => self.report.warnings.push(format!(
                    "Do not have permissions to set '{key}' to '{value}' in property file '{filename}': {e}"
                )),
            }
        }
    }

    /// The part of `CheckPermissions` that is not SELinux: legal name, type check.
    fn check(&self, key: &str, value: &str) -> Result<(), String> {
        if !types::is_legal_name(key) {
            return Err("Illegal property name".into());
        }
        if self.enforce_types {
            let (_, ty) = self.info.get(key);
            if !types::check_type(ty, value) {
                return Err(format!(
                    "Property type check failed, value doesn't match expected type '{}'",
                    ty.unwrap_or("(null)")
                ));
            }
        }
        Ok(())
    }

    /// `/<part>/etc/build.prop`, with init's fallback to the pre-S legacy locations
    /// (`default.prop`, `build.prop`) for partitions at or below `support_legacy_path_until`.
    fn load_partition(&mut self, partition: &str, legacy_until: i64, props: &mut BTreeMap<String, String>) {
        let path = format!("/{partition}/etc/build.prop");
        if self.load_file(&path, None, props).is_ok() {
            return;
        }
        let legacy1 = format!("/{partition}/default.prop");
        let legacy2 = format!("/{partition}/build.prop");
        let mut temp = BTreeMap::new();
        let saved = self.report.loaded.len();
        let _ = self.load_file(&legacy1, None, &mut temp);
        let _ = self.load_file(&legacy2, None, &mut temp);
        self.report.loaded.truncate(saved);
        let version_prop = format!("ro.{partition}.build.version.sdk");
        let support = match temp.get(&version_prop) {
            None => true, // cannot tell how old it is: be conservative like init
            Some(v) => types_parse_int(v).is_some_and(|v| v <= legacy_until),
        };
        if support {
            let _ = self.load_file(&legacy1, None, props);
            let _ = self.load_file(&legacy2, None, props);
        } else if !temp.is_empty() {
            self.report.warnings.push(format!(
                "{legacy1} and {legacy2} were not loaded because {version_prop} is newer than {legacy_until}"
            ));
        }
    }

    /// The file part of `PropertyLoadBootDefaults`, in init's order ("the more the partition is
    /// specific to a product, the higher its precedence"). `recovery` adds `/prop.default` first
    /// (init does that only in recovery mode).
    pub fn collect_boot_defaults(&mut self, recovery: bool) -> BTreeMap<String, String> {
        let mut props = BTreeMap::new();
        if recovery {
            if let Err(e) = self.load_file("/prop.default", None, &mut props) {
                self.report.warnings.push(e);
            }
        }
        // LoadPropertiesFromSecondStageRes: /second_stage_resources + /system/etc/ramdisk/build.prop
        let second = "/second_stage_resources/system/etc/ramdisk/build.prop";
        if resolve_in_root(self.root, second).is_some_and(|p| p.exists()) {
            if let Err(e) = self.load_file(second, None, &mut props) {
                self.report.warnings.push(e);
            }
        }
        if let Err(e) = self.load_file("/system/build.prop", None, &mut props) {
            self.report.warnings.push(e);
        }
        self.load_partition("system_ext", 30, &mut props);
        let _ = self.load_file("/system_dlkm/etc/build.prop", None, &mut props);
        let _ = self.load_file("/vendor/default.prop", None, &mut props);
        let _ = self.load_file("/vendor/build.prop", None, &mut props);
        let _ = self.load_file("/vendor_dlkm/etc/build.prop", None, &mut props);
        let _ = self.load_file("/odm_dlkm/etc/build.prop", None, &mut props);
        self.load_partition("odm", 28, &mut props);
        self.load_partition("product", 30, &mut props);
        props
    }
}

/// `ParseInt` for the SDK version of a legacy partition.
fn types_parse_int(s: &str) -> Option<i64> {
    s.trim().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::info;

    fn info_area() -> PropertyInfoArea {
        PropertyInfoArea::parse(&info::build_trie(&[], info::DEFAULT_CONTEXT, info::DEFAULT_TYPE).unwrap()).unwrap()
    }

    fn parse(text: &str, filter: Option<&str>) -> (BTreeMap<String, String>, LoadReport) {
        let area = info_area();
        let none = |_: &str| None;
        let mut l = Loader::new(Path::new("/nonexistent"), &area, true, &none);
        let mut m = BTreeMap::new();
        l.load_data(text.as_bytes(), filter, "test.prop", &mut m);
        (m, l.report)
    }

    #[test]
    fn syntax() {
        let (m, r) = parse(
            "# comment\n  ro.a = 1 \nro.b=two words  \r\n\tro.c=\nnoequals\n#ro.d=4\nro.e=5=6\n .. =x\nctl.start=svc\nsys.powerctl=reboot\nro.last=z",
            None,
        );
        assert_eq!(m.get("ro.a").unwrap(), "1");
        assert_eq!(m.get("ro.b").unwrap(), "two words");
        assert_eq!(m.get("ro.c").unwrap(), "");
        assert_eq!(m.get("ro.e").unwrap(), "5=6");
        assert_eq!(m.get("ro.last").unwrap(), "z");
        assert!(!m.contains_key("ro.d") && !m.contains_key("ctl.start") && !m.contains_key("sys.powerctl"));
        assert_eq!(m.len(), 5, "{m:?}");
        assert!(r.warnings.iter().any(|w| w.contains("Ignoring disallowed")));
        assert!(r.warnings.iter().any(|w| w.contains("Illegal property name")));
    }

    #[test]
    fn override_and_filter() {
        let (m, r) = parse("ro.a=1\nro.a=2\nro.b=3\n", None);
        assert_eq!(m["ro.a"], "2");
        assert_eq!(r.warnings.len(), 1);
        let (m, _) = parse("ro.a=1\nro.ab=2\nro.b=3\n", Some("ro.a*"));
        assert_eq!(m.len(), 2);
        let (m, _) = parse("ro.a=1\nro.ab=2\n", Some("ro.a"));
        assert_eq!(m.len(), 1);
    }

    #[test]
    fn expand() {
        let lookup = |n: &str| (n == "ro.x").then(|| "val".to_string());
        assert_eq!(expand_props("/a/${ro.x}/b", &lookup).unwrap(), "/a/val/b");
        assert_eq!(expand_props("$$x", &lookup).unwrap(), "$x");
        assert_eq!(expand_props("${ro.y:-def}", &lookup).unwrap(), "def");
        assert!(expand_props("${ro.y}", &lookup).is_err());
        assert!(expand_props("${ro.x", &lookup).is_err());
        assert!(expand_props("$ro.x", &lookup).is_err());
    }
}

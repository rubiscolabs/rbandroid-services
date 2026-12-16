//! `android.content.ComponentName`.
//!
//! Spec: frameworks/base/core/java/android/content/ComponentName.java
//!
//! * `writeToParcel(Parcel, int)` (:346): `writeString(package)`, `writeString(class)`
//!   (two nullable String16, never null in practice).
//! * static `writeToParcel(ComponentName c, Parcel out)` (:362): a null component is
//!   **one** `writeString(null)` (int32 -1) and nothing else.
//! * static `readFromParcel(Parcel)` (:381): reads the package; null -> `null` component,
//!   otherwise reads the class name.
//! * `CREATOR` (:386): `new ComponentName(in)` -> reads package and class, NPE if either is null.

use rbbinder::status::*;
#[allow(unused_imports)]
use std::result::Result;
use rbbinder::{PResult, Parcel, Parcelable};

use crate::util::*;
use crate::value::NamedParcelable;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ComponentName {
    package: String,
    class: String,
}

impl ComponentName {
    pub fn new(package: impl Into<String>, class: impl Into<String>) -> Self {
        ComponentName { package: package.into(), class: class.into() }
    }

    /// `ComponentName.createRelative`: a class starting with '.' is relative to the package.
    pub fn create_relative(package: &str, class: &str) -> Result<Self, AbiError> {
        if class.is_empty() {
            return Err(AbiError::bad("class name cannot be empty"));
        }
        let full = if class.starts_with('.') { format!("{package}{class}") } else { class.to_string() };
        Ok(ComponentName::new(package, full))
    }

    pub fn package_name(&self) -> &str {
        &self.package
    }
    pub fn class_name(&self) -> &str {
        &self.class
    }

    /// `getShortClassName` (:`mClass.startsWith(mPackage)` and next char '.').
    pub fn short_class_name(&self) -> &str {
        short_class_name(&self.package, &self.class)
    }

    /// `package/class`.
    pub fn flatten_to_string(&self) -> String {
        format!("{}/{}", self.package, self.class)
    }

    /// `package/.Short` when the class is inside the package.
    pub fn flatten_to_short_string(&self) -> String {
        format!("{}/{}", self.package, self.short_class_name())
    }

    /// `unflattenFromString`: `pkg/cls`, a class starting with '.' is relative.
    pub fn unflatten_from_string(s: &str) -> Option<Self> {
        let sep = s.find('/')?;
        if sep + 1 >= s.len() {
            return None;
        }
        let pkg = &s[..sep];
        let mut cls = s[sep + 1..].to_string();
        if cls.starts_with('.') {
            cls = format!("{pkg}{cls}");
        }
        Some(ComponentName::new(pkg, cls))
    }

    /// `toShortString`: `{pkg/cls}`.
    pub fn to_short_string(&self) -> String {
        format!("{{{}/{}}}", self.package, self.class)
    }

    /// `ComponentName.writeToParcel(c, out)`: null is a single -1.
    pub fn write_nullable(p: &mut Parcel, c: Option<&ComponentName>) {
        match c {
            Some(c) => c.write_to_parcel(p),
            None => p.write_string16(None),
        }
    }

    /// `ComponentName.readFromParcel(in)`.
    pub fn read_nullable(p: &mut Parcel) -> PResult<Option<ComponentName>> {
        match p.read_string16()? {
            None => Ok(None),
            Some(pkg) => {
                let class = p.read_string16()?.ok_or(UNEXPECTED_NULL)?;
                Ok(Some(ComponentName { package: pkg, class }))
            }
        }
    }
}

fn short_class_name<'a>(package: &str, class: &'a str) -> &'a str {
    if class.starts_with(package) && class.len() > package.len() && class.as_bytes()[package.len()] == b'.' {
        &class[package.len()..]
    } else {
        class
    }
}

impl PartialOrd for ComponentName {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for ComponentName {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.package.cmp(&other.package).then_with(|| self.class.cmp(&other.class))
    }
}

impl std::fmt::Display for ComponentName {
    /// `toString`: `ComponentInfo{pkg/cls}`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ComponentInfo{{{}/{}}}", self.package, self.class)
    }
}

impl Parcelable for ComponentName {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_string16(Some(&self.package));
        p.write_string16(Some(&self.class));
    }
    /// `CREATOR.createFromParcel`: both strings must be non-null.
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let package = read_string16_nn(p)?;
        let class = read_string16_nn(p)?;
        Ok(ComponentName { package, class })
    }
}

impl NamedParcelable for ComponentName {
    const CLASS_NAME: &'static str = "android.content.ComponentName";
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_is_two_string16() {
        let mut p = Parcel::new();
        ComponentName::new("a", "b").write_to_parcel(&mut p);
        assert_eq!(p.data(), &[1, 0, 0, 0, 0x61, 0, 0, 0, 1, 0, 0, 0, 0x62, 0, 0, 0]);
        p.rewind();
        assert_eq!(ComponentName::read_from_parcel(&mut p).unwrap(), ComponentName::new("a", "b"));
    }

    #[test]
    fn null_component_is_a_single_minus_one() {
        let mut p = Parcel::new();
        ComponentName::write_nullable(&mut p, None);
        assert_eq!(p.data(), &[255, 255, 255, 255]);
        ComponentName::write_nullable(&mut p, Some(&ComponentName::new("a", "b")));
        p.rewind();
        assert_eq!(ComponentName::read_nullable(&mut p).unwrap(), None);
        assert_eq!(ComponentName::read_nullable(&mut p).unwrap(), Some(ComponentName::new("a", "b")));
        assert_eq!(p.data_avail(), 0);
    }

    #[test]
    fn creator_rejects_null_package() {
        let mut p = Parcel::new();
        p.write_string16(None);
        p.rewind();
        assert_eq!(ComponentName::read_from_parcel(&mut p), Err(UNEXPECTED_NULL));
    }

    #[test]
    fn flatten_and_short_names() {
        let c = ComponentName::new("com.example", "com.example.Main");
        assert_eq!(c.flatten_to_string(), "com.example/com.example.Main");
        assert_eq!(c.flatten_to_short_string(), "com.example/.Main");
        assert_eq!(c.short_class_name(), ".Main");
        assert_eq!(ComponentName::new("com.example", "com.exampleX.Main").short_class_name(), "com.exampleX.Main");
        assert_eq!(ComponentName::unflatten_from_string("com.example/.Main").unwrap(), ComponentName::new("com.example", "com.example.Main"));
        assert_eq!(ComponentName::unflatten_from_string("a/"), None);
        assert_eq!(ComponentName::unflatten_from_string("nosep"), None);
        assert_eq!(c.to_string(), "ComponentInfo{com.example/com.example.Main}");
        assert_eq!(ComponentName::create_relative("p", ".X").unwrap().class_name(), "p.X");
        assert!(ComponentName::create_relative("p", "").is_err());
    }
}

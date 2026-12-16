//! Shared by the examples: the service manager's `Declared` answers from the VINTF fragment of this crate
//! (`config/vintf_manifest_rbgralloc.xml`): the AIDL `IAllocator/default` through `rbsm::VintfDeclared` and the
//! `<hal format="native">` entries (`mapper/rubisco`) with a reader of ours, since rbsm's reads only `format="aidl"`.

use std::collections::BTreeSet;

use rbsm::{Declared, VintfDeclared};

pub const FRAGMENT: &str = include_str!("../../config/vintf_manifest_rbgralloc.xml");

pub struct FragmentDeclared {
    aidl: VintfDeclared,
    native: BTreeSet<String>,
    log: bool,
}

impl FragmentDeclared {
    pub fn new(extra_xml: &[String], log: bool) -> Self {
        let mut aidl = VintfDeclared::new();
        let mut native = BTreeSet::new();
        let mut docs = vec![FRAGMENT.to_string()];
        docs.extend(extra_xml.iter().cloned());
        for xml in &docs {
            aidl.add_xml(xml);
            let mut rest = xml.as_str();
            while let Some(i) = rest.find("<hal format=\"native\">") {
                let blk = &rest[i..];
                let end = blk.find("</hal>").unwrap_or(blk.len());
                let b = &blk[..end];
                rest = &blk[end..];
                let tag = |t: &str| {
                    let (o, c) = (format!("<{t}>"), format!("</{t}>"));
                    b.find(&o).and_then(|s| b[s + o.len()..].find(&c).map(|e| b[s + o.len()..s + o.len() + e].trim().to_string()))
                };
                if let (Some(name), Some(fq)) = (tag("name"), tag("fqname")) {
                    // "@5.0/rubisco": version/instance
                    if let Some((_, inst)) = fq.split_once('/') {
                        native.insert(format!("{name}/{inst}"));
                    }
                }
            }
        }
        FragmentDeclared { aidl, native, log }
    }
}

impl Declared for FragmentDeclared {
    fn is_declared(&self, name: &str) -> bool {
        let r = self.aidl.is_declared(name) || self.native.contains(name);
        if self.log {
            eprintln!("rbgralloc-sm: isDeclared({name}) = {r}");
        }
        r
    }
    fn declared_instances(&self, iface: &str) -> Vec<String> {
        self.aidl.declared_instances(iface)
    }
}

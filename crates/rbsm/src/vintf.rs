//! A `Declared` provider backed by VINTF manifest XML files (`/vendor/etc/vintf/manifest.xml`,
//! `.../manifest/*.xml` fragments, the same on system/odm/product/system_ext).
//!
//! AOSP's servicemanager asks `VintfObject` whether an AIDL instance such as
//! `android.hardware.audio.core.IModule/default` is declared (`isDeclared`,
//! `getDeclaredInstances`): clients like audioserver pick a HAL by that answer. Only
//! `<hal format="aidl">` entries count (HIDL goes through hwservicemanager).
//!
//! The reader is a small tolerant scanner for the manifest subset that matters:
//! `<hal format="aidl"><name>pkg</name> ... <fqname>IFoo/inst</fqname>` and the
//! `<interface><name>IFoo</name><instance>inst</instance></interface>` form.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::Declared;

#[derive(Default, Debug, Clone)]
pub struct VintfDeclared {
    /// "pkg.IFoo" -> instances
    by_interface: BTreeMap<String, BTreeSet<String>>,
}

fn tag_contents<'a>(s: &'a str, tag: &str) -> Vec<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let mut out = Vec::new();
    let mut rest = s;
    while let Some(i) = rest.find(&open) {
        let after = &rest[i + open.len()..];
        match after.find(&close) {
            Some(j) => {
                out.push(after[..j].trim());
                rest = &after[j + close.len()..];
            }
            None => break,
        }
    }
    out
}

fn strip_comments(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find("<!--") {
        out.push_str(&rest[..i]);
        match rest[i..].find("-->") {
            Some(j) => rest = &rest[i + j + 3..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

impl VintfDeclared {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds the AIDL instances declared by one manifest document.
    pub fn add_xml(&mut self, xml: &str) {
        let xml = strip_comments(xml);
        let mut rest = xml.as_str();
        while let Some(i) = rest.find("<hal ") {
            let after = &rest[i..];
            let Some(end) = after.find("</hal>") else { break };
            let block = &after[..end];
            rest = &after[end + 6..];
            let header_end = block.find('>').unwrap_or(0);
            if block[..header_end].contains("format=\"native\"") {
                // Native (passthrough/sphal) HALs: `<name>mapper</name><fqname>@5.0/rubisco</fqname>`.
                // AServiceManager_openDeclaredPassthroughHal("mapper", "rubisco") asks
                // isDeclared("mapper/rubisco"): the key is the bare name, the instance after the '/'.
                if let Some(name) = tag_contents(block, "name").first() {
                    for fq in tag_contents(block, "fqname") {
                        if let Some((_, inst)) = fq.rsplit_once('/') {
                            self.by_interface.entry((*name).to_string()).or_default().insert(inst.to_string());
                        }
                    }
                }
                continue;
            }
            if !block[..header_end].contains("format=\"aidl\"") {
                continue;
            }
            let Some(name) = tag_contents(block, "name").first().map(|s| s.to_string()) else { continue };
            // <fqname>IFoo/inst</fqname>
            for fq in tag_contents(block, "fqname") {
                if let Some((iface, inst)) = fq.split_once('/') {
                    self.add(&name, iface, inst);
                }
            }
            // <interface><name>IFoo</name><instance>inst</instance>...</interface>
            for iface_block in tag_contents(block, "interface") {
                let iname = tag_contents(iface_block, "name").first().map(|s| s.to_string());
                if let Some(iname) = iname {
                    for inst in tag_contents(iface_block, "instance") {
                        self.add(&name, &iname, inst);
                    }
                }
            }
        }
    }

    pub fn add(&mut self, package: &str, interface: &str, instance: &str) {
        self.by_interface
            .entry(format!("{package}.{interface}"))
            .or_default()
            .insert(instance.to_string());
    }

    /// Reads `dir/manifest.xml` and every `dir/manifest/*.xml` (missing files are skipped).
    pub fn add_dir(&mut self, dir: &Path) {
        let mut files = vec![dir.join("manifest.xml")];
        if let Ok(rd) = std::fs::read_dir(dir.join("manifest")) {
            let mut v: Vec<_> = rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "xml")).collect();
            v.sort();
            files.extend(v);
        }
        for f in files {
            if let Ok(s) = std::fs::read_to_string(&f) {
                self.add_xml(&s);
            }
        }
    }

    /// The default manifest locations of every partition, under `root` (`/` on a device).
    pub fn from_root(root: &Path) -> Self {
        let mut v = VintfDeclared::new();
        for part in ["system", "system_ext", "product", "vendor", "odm"] {
            v.add_dir(&root.join(part).join("etc/vintf"));
        }
        v
    }

    pub fn merge(&mut self, other: VintfDeclared) {
        for (k, v) in other.by_interface {
            self.by_interface.entry(k).or_default().extend(v);
        }
    }

    pub fn len(&self) -> usize {
        self.by_interface.values().map(|s| s.len()).sum()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl Declared for VintfDeclared {
    fn is_declared(&self, name: &str) -> bool {
        match name.split_once('/') {
            Some((iface, inst)) => self.by_interface.get(iface).is_some_and(|s| s.contains(inst)),
            None => false,
        }
    }
    fn declared_instances(&self, iface: &str) -> Vec<String> {
        self.by_interface.get(iface).map(|s| s.iter().cloned().collect()).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AUDIO: &str = r#"
<!-- comment <hal format="aidl"><name>x.hidden</name><fqname>IHidden/default</fqname></hal> -->
<manifest version="1.0" type="device">
    <hal format="aidl">
        <name>android.hardware.audio.core</name>
        <version>4</version>
        <fqname>IModule/default</fqname>
    </hal>
    <hal format="aidl">
        <name>android.hardware.audio.core</name>
        <version>4</version>
        <fqname>IModule/bluetooth</fqname>
        <fqname>IConfig/default</fqname>
    </hal>
    <hal format="hidl">
        <name>android.hardware.audio.effect</name>
        <transport>hwbinder</transport>
        <fqname>@7.0::IEffectsFactory/default</fqname>
    </hal>
    <hal format="aidl">
        <name>android.hardware.light</name>
        <interface><name>ILights</name><instance>default</instance><instance>other</instance></interface>
    </hal>
</manifest>"#;

    #[test]
    fn declares_aidl_instances_only() {
        let mut d = VintfDeclared::new();
        d.add_xml(AUDIO);
        assert!(d.is_declared("android.hardware.audio.core.IModule/default"));
        assert!(d.is_declared("android.hardware.audio.core.IModule/bluetooth"));
        assert!(d.is_declared("android.hardware.audio.core.IConfig/default"));
        assert!(d.is_declared("android.hardware.light.ILights/other"));
        assert!(!d.is_declared("android.hardware.audio.core.IModule/missing"));
        assert!(!d.is_declared("android.hardware.audio.effect.IEffectsFactory/default"), "HIDL is not served by servicemanager");
        assert!(!d.is_declared("x.hidden.IHidden/default"), "comments are ignored");
        assert!(!d.is_declared("no-slash"));
        assert_eq!(
            d.declared_instances("android.hardware.audio.core.IModule"),
            vec!["bluetooth".to_string(), "default".to_string()]
        );
        assert_eq!(d.len(), 5);
    }

    #[test]
    fn native_hals_answer_name_slash_instance() {
        let mut d = VintfDeclared::new();
        d.add_xml(r#"<manifest version="9.0" type="device">
            <hal format="aidl"><name>android.hardware.graphics.allocator</name><version>2</version><fqname>IAllocator/default</fqname></hal>
            <hal format="native"><name>mapper</name><fqname>@5.0/rubisco</fqname></hal>
        </manifest>"#);
        assert!(d.is_declared("mapper/rubisco"));
        assert!(!d.is_declared("mapper/other"));
        assert!(d.is_declared("android.hardware.graphics.allocator.IAllocator/default"));
    }

    #[test]
    fn tolerates_garbage() {
        let mut d = VintfDeclared::new();
        d.add_xml("<hal format=\"aidl\"><name>a</name>");
        d.add_xml("<<<>>>");
        d.add_xml("");
        assert!(d.is_empty());
    }

    #[test]
    fn reads_the_real_image_manifests_when_present() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../android/rootfs");
        if !root.join("vendor/etc/vintf").exists() {
            return;
        }
        let d = VintfDeclared::from_root(&root);
        // the emulator image declares AIDL HALs (e.g. the keymint/health ones)
        assert!(!d.is_empty(), "no AIDL instance found in the image's VINTF manifests");
    }
}

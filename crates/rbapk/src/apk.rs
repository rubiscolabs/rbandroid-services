//! The [`Apk`] handle: a ZIP archive plus lazily parsed manifest, resources, native
//! libraries, dex list and signatures.

use crate::arsc::{ResourceSet, ResourceTable};
use crate::axml::XmlDocument;
use crate::config::Config;
use crate::dex::{DexInfo, list_dex};
use crate::error::{Error, Result};
use crate::manifest::ApkManifest;
use crate::native::NativeLibs;
use crate::sign::{SigningInfo, signatures, signatures_unverified};
use crate::value::Value;
use crate::zip::{FileSource, ReadAt, ZipArchive, ZipEntry};
use std::path::Path;
use std::sync::{Arc, OnceLock};

pub const MANIFEST_NAME: &str = "AndroidManifest.xml";
pub const RESOURCES_NAME: &str = "resources.arsc";

pub struct Apk {
    zip: ZipArchive,
    manifest_doc: OnceLock<Result<XmlDocument>>,
    resources: OnceLock<Result<Option<ResourceTable>>>,
}

impl std::fmt::Debug for Apk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Apk({} entries)", self.zip.entries().len())
    }
}

impl Apk {
    pub fn open(path: impl AsRef<Path>) -> Result<Apk> {
        Self::from_source(Arc::new(FileSource::open(path)?))
    }
    pub fn from_bytes(data: Vec<u8>) -> Result<Apk> {
        Self::from_source(Arc::new(data))
    }
    pub fn from_source(src: Arc<dyn ReadAt>) -> Result<Apk> {
        Ok(Apk {
            zip: ZipArchive::open(src)?,
            manifest_doc: OnceLock::new(),
            resources: OnceLock::new(),
        })
    }

    // ---- zip level -----------------------------------------------------------------

    pub fn zip(&self) -> &ZipArchive {
        &self.zip
    }
    /// Size of the APK file in bytes.
    pub fn file_size(&self) -> u64 {
        self.zip.layout().file_len
    }
    pub fn entries(&self) -> &[ZipEntry] {
        self.zip.entries()
    }
    pub fn entry(&self, name: &str) -> Option<&ZipEntry> {
        self.zip.by_name(name)
    }
    pub fn read(&self, name: &str) -> Result<Vec<u8>> {
        self.zip.read_by_name(name)
    }
    /// Parse any binary XML resource file of the APK (`res/xml/foo.xml`, `res/layout/...`).
    pub fn xml(&self, name: &str) -> Result<XmlDocument> {
        XmlDocument::parse(&self.read(name)?)
    }

    // ---- manifest and resources ----------------------------------------------------

    /// The binary `AndroidManifest.xml` tree.
    pub fn manifest_xml(&self) -> Result<&XmlDocument> {
        self.manifest_doc
            .get_or_init(|| {
                XmlDocument::parse(
                    &self.zip.read_limited(
                        self.zip
                            .by_name(MANIFEST_NAME)
                            .ok_or_else(|| Error::NotFound(MANIFEST_NAME.into()))?,
                        64 << 20,
                    )?,
                )
            })
            .as_ref()
            .map_err(|e| e.clone())
    }

    /// `resources.arsc`, `None` if the APK has none.
    pub fn resources(&self) -> Result<Option<&ResourceTable>> {
        self.resources
            .get_or_init(|| match self.zip.by_name(RESOURCES_NAME) {
                None => Ok(None),
                Some(e) => {
                    let d = self.zip.read_limited(e, 512 << 20)?;
                    Ok(Some(ResourceTable::parse_owned(d)?))
                }
            })
            .as_ref()
            .map(|o| o.as_ref())
            .map_err(|e| e.clone())
    }

    /// Parse the manifest; resource references in boolean/int attributes are resolved
    /// against `resources.arsc` using a phone-like configuration.
    pub fn manifest(&self) -> Result<ApkManifest> {
        self.manifest_for(&Config::phone(480, 36))
    }

    pub fn manifest_for(&self, config: &Config) -> Result<ApkManifest> {
        let doc = self.manifest_xml()?;
        match self.resources().ok().flatten() {
            Some(t) => {
                let f = |v: &Value| ResourceSet::single(t).resolve_value(v, config, 0);
                ApkManifest::parse_with(doc, Some(&f))
            }
            None => ApkManifest::parse(doc),
        }
    }

    // ---- resolving values ----------------------------------------------------------

    /// Text of a manifest value (a label, say): literal strings as they are, references
    /// resolved for `config`.
    pub fn string(&self, v: &Value, config: &Config) -> Option<String> {
        match v {
            Value::String(s) => Some(s.clone()),
            _ => self.resources().ok().flatten()?.string(v, config),
        }
    }

    /// File path inside the APK that a value (icon, xml reference...) selects for `config`.
    pub fn file_path(&self, v: &Value, config: &Config) -> Option<String> {
        match v {
            Value::String(s) => Some(s.clone()),
            Value::Reference(id) => self.resources().ok().flatten()?.file_path(*id, config),
            _ => None,
        }
    }

    /// Label of the application for `config`.
    pub fn app_label(&self, m: &ApkManifest, config: &Config) -> Option<String> {
        self.string(m.application.label.as_ref()?, config)
    }

    /// Icon path of the application (round icon preferred if `round`).
    pub fn app_icon(&self, m: &ApkManifest, config: &Config, round: bool) -> Option<String> {
        let a = &m.application;
        let v = if round {
            a.round_icon.as_ref().or(a.icon.as_ref())
        } else {
            a.icon.as_ref()
        }?;
        self.file_path(v, config)
    }

    // ---- native code, dex, signatures ------------------------------------------------

    pub fn native_libs(&self) -> Result<NativeLibs> {
        NativeLibs::scan(&self.zip)
    }
    pub fn dex_files(&self) -> Result<Vec<DexInfo>> {
        list_dex(&self.zip)
    }
    /// Signature schemes, signer certificates and verification result.
    pub fn signatures_unverified(&self) -> SigningInfo {
        signatures_unverified(self)
    }
    pub fn signatures(&self) -> SigningInfo {
        signatures(self)
    }
}

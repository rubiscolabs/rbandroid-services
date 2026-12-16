//! The property store as bionic sees it: a directory (normally `/dev/__properties__`) holding
//! `property_info`, `properties_serial` and one prop_area file per SELinux context.
//!
//! * [`SystemProperties`] is the **writer** (what init does with `__system_property_area_init`,
//!   `__system_property_add` and `__system_property_update`). There must be exactly one writer
//!   per directory; the methods take `&mut self`.
//! * [`PropertyReader`] is the **reader** with `__system_property_find/read/foreach/wait`
//!   semantics. It maps the same files read-only, like any Android process does.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::Duration;

use crate::PropError;
use crate::area::{AreaMap, PROP_VALUE_MAX, PropRef, futex_wait};
use crate::info::{self, PropertyInfoArea, PropertyInfoEntry};

/// File name of the serialized property_info trie inside the properties directory.
pub const PROP_TREE_FILE: &str = "property_info";
/// File name of the area that only carries the global serial.
pub const SERIAL_FILE: &str = "properties_serial";

/// One property as read back: its name, value and serial word.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Property {
    pub name: String,
    pub value: String,
    pub serial: u32,
}

impl Property {
    /// Bits 24..31 of the serial: the value length (for long properties, the length of the
    /// legacy error message, not of the value).
    pub fn serial_value_len(&self) -> u32 {
        self.serial >> 24
    }
}

fn lossy(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn is_ro(name: &str) -> bool {
    name.starts_with("ro.")
}

// ------------------------------------------------------------------------------------ writer

/// The writer side of a property directory.
pub struct SystemProperties {
    dir: PathBuf,
    info: PropertyInfoArea,
    serial: AreaMap,
    /// One area per context index of `info`.
    areas: Vec<AreaMap>,
}

impl SystemProperties {
    /// `PropertyInit`'s `CreateSerializedPropertyInfo` + `__system_property_area_init`: create
    /// `dir` (if needed), write `property_info` (mode 0444) from `entries` (with the default
    /// context `u:object_r:default_prop:s0` and type `string`), and create `properties_serial`
    /// plus one empty area per context. Fails if the files already exist.
    pub fn create(dir: &Path, entries: &[PropertyInfoEntry]) -> Result<Self, PropError> {
        let bytes = info::build_trie(entries, info::DEFAULT_CONTEXT, info::DEFAULT_TYPE)
            .map_err(PropError::BadContexts)?;
        Self::create_from_serialized(dir, &bytes)
    }

    /// Like [`create`](Self::create) with an already serialized `property_info`.
    pub fn create_from_serialized(dir: &Path, serialized: &[u8]) -> Result<Self, PropError> {
        let info = PropertyInfoArea::parse(serialized).map_err(|e| PropError::BadContexts(e.into()))?;
        // mkdir(dir, S_IRWXU | S_IXGRP | S_IXOTH); an existing directory (tmpfs mount) is fine
        match fs::DirBuilder::new().recursive(true).mode(0o711).create(dir) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
        let tree = dir.join(PROP_TREE_FILE);
        write_new_file(&tree, serialized, 0o444)?;
        let mut areas = Vec::new();
        for ctx in info.contexts() {
            areas.push(AreaMap::create(&dir.join(&ctx))?);
        }
        let serial = AreaMap::create(&dir.join(SERIAL_FILE))?;
        Ok(SystemProperties { dir: dir.to_path_buf(), info, serial, areas })
    }

    /// Re-attach as the (only) writer to a directory created by [`create`](Self::create).
    pub fn open(dir: &Path) -> Result<Self, PropError> {
        let bytes = fs::read(dir.join(PROP_TREE_FILE))?;
        let info = PropertyInfoArea::parse(&bytes).map_err(|e| PropError::BadContexts(e.into()))?;
        let mut areas = Vec::new();
        for ctx in info.contexts() {
            areas.push(AreaMap::open_rw(&dir.join(&ctx))?);
        }
        let serial = AreaMap::open_rw(&dir.join(SERIAL_FILE))?;
        Ok(SystemProperties { dir: dir.to_path_buf(), info, serial, areas })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The parsed property_info (context/type lookup by name).
    pub fn info(&self) -> &PropertyInfoArea {
        &self.info
    }

    fn area_for(&self, name: &str) -> Result<&AreaMap, PropError> {
        let (ctx, _) = self.info.get_indexes(name);
        self.areas.get(ctx as usize).ok_or(PropError::NoContext)
    }

    /// `__system_property_area_serial`.
    pub fn area_serial(&self) -> u32 {
        self.serial.serial().load(Ordering::Acquire)
    }

    /// `__system_property_add`: create a property. `ro.*` values may be longer than 91 bytes.
    /// Errors if it already exists (callers decide about `ro.` write-once rules, see
    /// [`set`](Self::set)).
    pub fn add(&mut self, name: &str, value: &str) -> Result<(), PropError> {
        if name.is_empty() {
            return Err(PropError::InvalidName);
        }
        if value.len() >= PROP_VALUE_MAX && !is_ro(name) {
            return Err(PropError::ValueTooLong);
        }
        let area = self.area_for(name)?;
        if area.find(name.as_bytes()).is_some() {
            return Err(PropError::Exists);
        }
        area.add(name.as_bytes(), value.as_bytes())?;
        // single mutator: bump the global serial and wake __system_property_wait_any waiters
        self.serial.bump_serial();
        Ok(())
    }

    /// `__system_property_update`: change an existing, non-long property with the dirty-bit
    /// protocol, bump the global serial and wake waiters of both serials.
    pub fn update(&mut self, name: &str, value: &str) -> Result<(), PropError> {
        if value.len() >= PROP_VALUE_MAX {
            return Err(PropError::ValueTooLong);
        }
        let area = self.area_for(name)?;
        let p = area.find(name.as_bytes()).ok_or(PropError::NotFound)?;
        area.update_value(p, value.as_bytes())?;
        self.serial.bump_serial();
        Ok(())
    }

    /// Add or update (what init's `PropertySet` does after its checks, minus the `ro.` rule):
    /// `ro.*` that already exists is [`PropError::ReadOnly`].
    pub fn set(&mut self, name: &str, value: &str) -> Result<(), PropError> {
        let exists = self.area_for(name)?.find(name.as_bytes()).is_some();
        if exists {
            if is_ro(name) {
                return Err(PropError::ReadOnly);
            }
            self.update(name, value)
        } else {
            self.add(name, value)
        }
    }

    /// Current value of a property.
    pub fn get(&self, name: &str) -> Option<String> {
        self.find(name).map(|p| p.value)
    }

    /// Read a property (name, value, serial).
    pub fn find(&self, name: &str) -> Option<Property> {
        let area = self.area_for(name).ok()?;
        let p = area.find(name.as_bytes())?;
        read_prop(area, p)
    }

    /// `__system_property_foreach`, in bionic's order (context index order, then trie order).
    pub fn foreach(&self, mut f: impl FnMut(&Property)) {
        for area in &self.areas {
            area.foreach(|p| {
                if let Some(prop) = read_prop(area, p) {
                    f(&prop);
                }
            });
        }
    }

    /// Every property, in `foreach` order.
    pub fn list(&self) -> Vec<Property> {
        let mut v = Vec::new();
        self.foreach(|p| v.push(p.clone()));
        v
    }

    /// Number of properties.
    pub fn len(&self) -> usize {
        let mut n = 0;
        self.foreach(|_| n += 1);
        n
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

fn read_prop(area: &AreaMap, p: PropRef) -> Option<Property> {
    let (n, v, serial) = area.read(p)?;
    Some(Property { name: lossy(&n), value: lossy(&v), serial })
}

fn write_new_file(path: &Path, data: &[u8], mode: u32) -> Result<(), PropError> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = fs::OpenOptions::new().write(true).create_new(true).mode(mode).open(path)?;
    f.write_all(data)?;
    // create_new honours the umask; 0444 is what bionic expects (no write for group/other)
    f.set_permissions(fs::Permissions::from_mode(mode))?;
    Ok(())
}

// ------------------------------------------------------------------------------------ reader

/// Read-only view of a property directory, with the semantics of bionic's reader.
pub struct PropertyReader {
    dir: PathBuf,
    info: PropertyInfoArea,
    serial: AreaMap,
    /// `None` when the file could not be opened (bionic: access denied for that context).
    areas: Vec<Option<AreaMap>>,
    by_context: HashMap<String, usize>,
}

impl PropertyReader {
    /// `__system_properties_init` for a directory.
    pub fn open(dir: &Path) -> Result<Self, PropError> {
        let bytes = fs::read(dir.join(PROP_TREE_FILE))?;
        let info = PropertyInfoArea::parse(&bytes).map_err(|e| PropError::BadContexts(e.into()))?;
        let serial = AreaMap::open_ro(&dir.join(SERIAL_FILE))?;
        let mut areas = Vec::new();
        let mut by_context = HashMap::new();
        for (i, ctx) in info.contexts().into_iter().enumerate() {
            areas.push(AreaMap::open_ro(&dir.join(&ctx)).ok());
            by_context.insert(ctx, i);
        }
        Ok(PropertyReader { dir: dir.to_path_buf(), info, serial, areas, by_context })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn info(&self) -> &PropertyInfoArea {
        &self.info
    }

    /// Index of a context in this directory's property_info.
    pub fn context_index(&self, context: &str) -> Option<usize> {
        self.by_context.get(context).copied()
    }

    fn area_for(&self, name: &str) -> Option<&AreaMap> {
        let (ctx, _) = self.info.get_indexes(name);
        self.areas.get(ctx as usize)?.as_ref()
    }

    /// `__system_property_area_serial`.
    pub fn area_serial(&self) -> u32 {
        self.serial.serial().load(Ordering::Acquire)
    }

    /// `__system_property_find` + `__system_property_read_callback`.
    pub fn find(&self, name: &str) -> Option<Property> {
        let area = self.area_for(name)?;
        let p = area.find(name.as_bytes())?;
        read_prop(area, p)
    }

    /// `__system_property_get` for a value (`None` = not set; bionic returns an empty string).
    pub fn get(&self, name: &str) -> Option<String> {
        self.find(name).map(|p| p.value)
    }

    /// The legacy `__system_property_get` view: long `ro.*` values come back as the error
    /// message, exactly like a pre-O libc would see them.
    pub fn get_legacy(&self, name: &str) -> Option<String> {
        let area = self.area_for(name)?;
        let p = area.find(name.as_bytes())?;
        let serial = area.info_serial(p)?.load(Ordering::Acquire);
        if serial & crate::area::LONG_FLAG != 0 {
            return Some(lossy(crate::area::LONG_LEGACY_ERROR));
        }
        read_prop(area, p).map(|p| p.value)
    }

    /// `__system_property_foreach`.
    pub fn foreach(&self, mut f: impl FnMut(&Property)) {
        for area in self.areas.iter().flatten() {
            area.foreach(|p| {
                if let Some(prop) = read_prop(area, p) {
                    f(&prop);
                }
            });
        }
    }

    pub fn list(&self) -> Vec<Property> {
        let mut v = Vec::new();
        self.foreach(|p| v.push(p.clone()));
        v
    }

    /// `__system_property_wait_any`-style wait on the global serial: blocks until it differs from
    /// `old_serial` (or the timeout elapses: `None`).
    pub fn wait_any(&self, old_serial: u32, timeout: Option<Duration>) -> Option<u32> {
        let s = self.serial.serial();
        let deadline = timeout.map(|t| std::time::Instant::now() + t);
        loop {
            let cur = s.load(Ordering::Acquire);
            if cur != old_serial {
                return Some(cur);
            }
            let left = match deadline {
                Some(d) => {
                    let now = std::time::Instant::now();
                    if now >= d {
                        return None;
                    }
                    Some(d - now)
                }
                None => None,
            };
            futex_wait(s, old_serial, left);
        }
    }

    /// Wait for one property's serial to change from `old_serial`.
    pub fn wait(&self, name: &str, old_serial: u32, timeout: Option<Duration>) -> Option<u32> {
        let area = self.area_for(name)?;
        let p = area.find(name.as_bytes())?;
        let s = area.info_serial(p)?;
        let deadline = timeout.map(|t| std::time::Instant::now() + t);
        loop {
            let cur = s.load(Ordering::Acquire);
            if cur != old_serial {
                return Some(cur);
            }
            let left = match deadline {
                Some(d) => {
                    let now = std::time::Instant::now();
                    if now >= d {
                        return None;
                    }
                    Some(d - now)
                }
                None => None,
            };
            futex_wait(s, old_serial, left);
        }
    }
}

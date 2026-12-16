//! Read-only views for the integrator (`rbserver`): the pieces of the package database the other services need and
//! that the query API (which applies caller visibility and per-call flags) does not hand out as such. Added by the
//! composition root; no behaviour of the core changes.

use std::sync::Arc;

use crate::model::ParsedPackage;
use crate::pm::PackageManager;
use crate::settings::PackageSetting;

impl PackageManager {
    /// Every package setting (installed or not), in name order.
    pub fn package_settings(&self) -> impl Iterator<Item = &PackageSetting> {
        self.s.packages.values()
    }

    /// The setting of one package by its (internal) name.
    pub fn package_setting(&self, name: &str) -> Option<&PackageSetting> {
        self.s.packages.get(name)
    }

    /// The parsed manifest of an installed package.
    pub fn parsed_package(&self, name: &str) -> Option<Arc<ParsedPackage>> {
        self.s.packages.get(name).and_then(|p| p.pkg.clone())
    }
}

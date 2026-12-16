//! `ResolveInfo` (`ResolveInfo.java:478-512` write, `ResolveInfo(Parcel)` `:~520`).
//!
//! ```text
//! int kind (1 activity / 2 service / 3 provider / 0 none) [+ ActivityInfo | ServiceInfo | ProviderInfo]
//! int hasFilter [+ IntentFilter] | int priority | int preferredOrder | int match | int specificIndex | int labelRes
//! CharSequence nonLocalizedLabel | int icon | String8 resolvePackageName | int targetUserId | int system
//! int noResourceId | int iconResourceId | int handleAllWebDataURI | int mAutoResolutionAllowed
//! int isInstantAppAvailable | int userHandle (UserHandle.USER_CURRENT when null)
//! ```
//!
//! The component info is written with its own `writeToParcel` (no typed-object marker, and `ResolveInfo` does not
//! turn squashing on, so each carries a full `ApplicationInfo`). `auxiliaryInfo` and `isDefault` do not travel.

use rbbinder::{PResult, Parcel, Parcelable};

use rbabi_app::{ActivityInfo, ProviderInfo, ServiceInfo};
use rbabi_intent::IntentFilter;

use crate::util::*;

#[derive(Debug, Clone, PartialEq)]
pub enum ComponentRef {
    None,
    Activity(ActivityInfo),
    Service(ServiceInfo),
    Provider(ProviderInfo),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResolveInfo {
    pub component: ComponentRef,
    pub filter: Option<IntentFilter>,
    pub priority: i32,
    pub preferred_order: i32,
    pub match_: i32,
    pub specific_index: i32,
    pub label_res: i32,
    pub non_localized_label: Option<String>,
    pub icon: i32,
    pub resolve_package_name: Option<String>,
    pub target_user_id: i32,
    pub system: bool,
    pub no_resource_id: bool,
    pub icon_resource_id: i32,
    pub handle_all_web_data_uri: bool,
    pub auto_resolution_allowed: bool,
    pub is_instant_app_available: bool,
    /// `userHandle.getIdentifier()`, or `USER_CURRENT` (-2) when Java's field is null.
    pub user_handle: i32,
}

impl Default for ResolveInfo {
    fn default() -> Self {
        ResolveInfo {
            component: ComponentRef::None,
            filter: None,
            priority: 0,
            preferred_order: 0,
            match_: 0,
            specific_index: -1,
            label_res: 0,
            non_localized_label: None,
            icon: 0,
            resolve_package_name: None,
            target_user_id: USER_CURRENT,
            system: false,
            no_resource_id: false,
            icon_resource_id: 0,
            handle_all_web_data_uri: false,
            auto_resolution_allowed: false,
            is_instant_app_available: false,
            user_handle: USER_CURRENT,
        }
    }
}

impl Parcelable for ResolveInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        match &self.component {
            ComponentRef::Activity(a) => {
                p.write_i32(1);
                a.write(p);
            }
            ComponentRef::Service(s) => {
                p.write_i32(2);
                s.write(p);
            }
            ComponentRef::Provider(x) => {
                p.write_i32(3);
                x.write(p);
            }
            ComponentRef::None => p.write_i32(0),
        }
        write_has(p, self.filter.as_ref(), |f, p| f.write_to_parcel(p));
        p.write_i32(self.priority);
        p.write_i32(self.preferred_order);
        p.write_i32(self.match_);
        p.write_i32(self.specific_index);
        p.write_i32(self.label_res);
        write_char_sequence(p, self.non_localized_label.as_deref());
        p.write_i32(self.icon);
        p.write_string8(self.resolve_package_name.as_deref());
        p.write_i32(self.target_user_id);
        p.write_i32(self.system as i32);
        p.write_i32(self.no_resource_id as i32);
        p.write_i32(self.icon_resource_id);
        p.write_i32(self.handle_all_web_data_uri as i32);
        p.write_i32(self.auto_resolution_allowed as i32);
        p.write_i32(self.is_instant_app_available as i32);
        p.write_i32(self.user_handle);
    }

    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let component = match p.read_i32()? {
            1 => ComponentRef::Activity(ActivityInfo::read(p)?),
            2 => ComponentRef::Service(ServiceInfo::read(p)?),
            3 => ComponentRef::Provider(ProviderInfo::read(p)?),
            _ => ComponentRef::None, // "Missing ComponentInfo!" (a warning in Java)
        };
        let filter = if p.read_i32()? != 0 { Some(IntentFilter::read_from_parcel(p)?) } else { None };
        Ok(ResolveInfo {
            component,
            filter,
            priority: p.read_i32()?,
            preferred_order: p.read_i32()?,
            match_: p.read_i32()?,
            specific_index: p.read_i32()?,
            label_res: p.read_i32()?,
            non_localized_label: read_char_sequence(p)?,
            icon: p.read_i32()?,
            resolve_package_name: p.read_string8()?,
            target_user_id: p.read_i32()?,
            system: p.read_i32()? != 0,
            no_resource_id: p.read_i32()? != 0,
            icon_resource_id: p.read_i32()?,
            handle_all_web_data_uri: p.read_i32()? != 0,
            auto_resolution_allowed: p.read_i32()? != 0,
            is_instant_app_available: p.read_i32()? != 0,
            user_handle: p.read_i32()?,
        })
    }
}

impl rbabi_intent::NamedParcelable for ResolveInfo {
    const CLASS_NAME: &'static str = classes::RESOLVE_INFO;
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbabi_app::{ApplicationInfo, ComponentInfo};

    fn words(p: &Parcel) -> Vec<i32> {
        p.data().chunks(4).map(|c| i32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect()
    }

    /// No component, no filter: kind 0 | hasFilter 0 | priority..labelRes (5) | CharSequence (1, -1) | icon |
    /// String8 -1 | targetUserId -2 | system | noResourceId | iconResourceId | handleAll | autoRes | instant | user -2.
    #[test]
    fn default_resolve_info_golden() {
        let mut p = Parcel::new();
        ResolveInfo::default().write_to_parcel(&mut p);
        assert_eq!(words(&p), vec![0, 0, 0, 0, 0, -1, 0, 1, -1, 0, -1, -2, 0, 0, 0, 0, 0, 0, -2]);
        p.rewind();
        assert_eq!(ResolveInfo::read_from_parcel(&mut p).unwrap(), ResolveInfo::default());
    }

    #[test]
    fn activity_with_filter_round_trip() {
        let app = ApplicationInfo::minimal("a.b", "/data/app/a.b/base.apk", "/data/user/0/a.b", 10001, 34);
        let mut f = IntentFilter::new();
        f.add_action("android.intent.action.VIEW");
        f.add_category("android.intent.category.DEFAULT");
        f.add_data_scheme("https");
        let r = ResolveInfo {
            component: ComponentRef::Activity(ActivityInfo::new(ComponentInfo::new(app, "a.b.Main"))),
            filter: Some(f),
            priority: 3,
            match_: 0x0600_000,
            specific_index: 2,
            non_localized_label: Some("Browser".into()),
            resolve_package_name: Some("a.b".into()),
            system: true,
            handle_all_web_data_uri: true,
            user_handle: 0,
            ..Default::default()
        };
        let mut p = Parcel::new();
        r.write_to_parcel(&mut p);
        // first word is the activity tag
        assert_eq!(words(&p)[0], 1);
        p.rewind();
        assert_eq!(ResolveInfo::read_from_parcel(&mut p).unwrap(), r);
        assert_eq!(p.data_avail(), 0);
    }
}

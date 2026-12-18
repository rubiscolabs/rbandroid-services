//! `android.accessibilityservice.AccessibilityServiceInfo` as a Parcelable (frameworks/base/core/java/android/accessibilityservice/
//! AccessibilityServiceInfo.java `writeToParcel` / `initFromParcel`, android16-qpr2).
//!
//! `mComponentName` and `mResolveInfo` are `writeParcelable`s (class name string, then the body; null = a null string). A UiAutomation connection
//! (`UiAutomationConnection` / `UiAutomation.setServiceInfo`) never has a ResolveInfo and only sometimes a ComponentName, so a non-null
//! ResolveInfo is refused (`BAD_VALUE`).

use rbbinder::status::BAD_VALUE;
use rbbinder::{PResult, Parcel, Parcelable};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AccessibilityServiceInfo {
    pub event_types: i32,
    pub package_names: Option<Vec<Option<String>>>,
    pub feedback_type: i32,
    pub notification_timeout: i64,
    pub non_interactive_ui_timeout: i32,
    pub interactive_ui_timeout: i32,
    pub flags: i32,
    pub crashed: bool,
    /// `mComponentName`: (package, class).
    pub component_name: Option<(String, String)>,
    pub settings_activity_name: Option<String>,
    pub capabilities: i32,
    pub summary_res_id: i32,
    pub non_localized_summary: Option<String>,
    pub description_res_id: i32,
    pub animated_image_res: i32,
    pub html_description_res: i32,
    pub non_localized_description: Option<String>,
    pub is_accessibility_tool: bool,
    pub tile_service_name: Option<String>,
    pub intro_res_id: i32,
    pub motion_event_sources: i32,
    pub observed_motion_event_sources: i32,
}

impl Parcelable for AccessibilityServiceInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(self.event_types);
        p.write_string_array(self.package_names.as_deref());
        p.write_i32(self.feedback_type);
        p.write_i64(self.notification_timeout);
        p.write_i32(self.non_interactive_ui_timeout);
        p.write_i32(self.interactive_ui_timeout);
        p.write_i32(self.flags);
        p.write_i32(self.crashed as i32);
        match &self.component_name {
            Some((pkg, cls)) => {
                p.write_string16(Some("android.content.ComponentName"));
                p.write_string16(Some(pkg));
                p.write_string16(Some(cls));
            }
            None => p.write_string16(None),
        }
        p.write_string16(None); // mResolveInfo
        p.write_string16(self.settings_activity_name.as_deref());
        p.write_i32(self.capabilities);
        p.write_i32(self.summary_res_id);
        p.write_string16(self.non_localized_summary.as_deref());
        p.write_i32(self.description_res_id);
        p.write_i32(self.animated_image_res);
        p.write_i32(self.html_description_res);
        p.write_string16(self.non_localized_description.as_deref());
        p.write_bool(self.is_accessibility_tool);
        p.write_string16(self.tile_service_name.as_deref());
        p.write_i32(self.intro_res_id);
        p.write_i32(self.motion_event_sources);
        p.write_i32(self.observed_motion_event_sources);
    }

    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let mut i = AccessibilityServiceInfo { event_types: p.read_i32()?, package_names: p.read_string_array()?, ..Default::default() };
        i.feedback_type = p.read_i32()?;
        i.notification_timeout = p.read_i64()?;
        i.non_interactive_ui_timeout = p.read_i32()?;
        i.interactive_ui_timeout = p.read_i32()?;
        i.flags = p.read_i32()?;
        i.crashed = p.read_i32()? != 0;
        if let Some(class) = p.read_string16()? {
            if class != "android.content.ComponentName" {
                return Err(BAD_VALUE);
            }
            let pkg = p.read_string16()?.unwrap_or_default();
            let cls = p.read_string16()?.unwrap_or_default();
            i.component_name = Some((pkg, cls));
        }
        if p.read_string16()?.is_some() {
            return Err(BAD_VALUE); // a ResolveInfo: not carried
        }
        i.settings_activity_name = p.read_string16()?;
        i.capabilities = p.read_i32()?;
        i.summary_res_id = p.read_i32()?;
        i.non_localized_summary = p.read_string16()?;
        i.description_res_id = p.read_i32()?;
        i.animated_image_res = p.read_i32()?;
        i.html_description_res = p.read_i32()?;
        i.non_localized_description = p.read_string16()?;
        i.is_accessibility_tool = p.read_bool()?;
        i.tile_service_name = p.read_string16()?;
        i.intro_res_id = p.read_i32()?;
        i.motion_event_sources = p.read_i32()?;
        i.observed_motion_event_sources = p.read_i32()?;
        Ok(i)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let i = AccessibilityServiceInfo {
            event_types: -1,
            package_names: Some(vec![Some("a.b".into())]),
            feedback_type: 16,
            notification_timeout: 100,
            flags: 3,
            component_name: Some(("p".into(), "p.C".into())),
            capabilities: 7,
            is_accessibility_tool: true,
            ..Default::default()
        };
        let mut p = Parcel::new();
        i.write_to_parcel(&mut p);
        p.set_data_position(0).unwrap();
        assert_eq!(AccessibilityServiceInfo::read_from_parcel(&mut p).unwrap(), i);
        assert_eq!(p.data_avail(), 0);
    }
}

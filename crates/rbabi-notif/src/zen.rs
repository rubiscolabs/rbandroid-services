//! Do-not-disturb parcelables and the small listener/ranking value types:
//! `NotificationManager.Policy`, `AutomaticZenRule`, `Condition`, `ZenPolicy`, `ZenDeviceEffects`,
//! `NotificationStats`, `SnoozeCriterion`, `NotificationListenerFilter`.

use rbabi_intent::{ComponentName, Uri};
use rbbinder::{Parcel, Parcelable};

use crate::text::CharSeq;
use crate::util::*;

/// `NotificationManager.Policy` (NotificationManager.java:2878): six ints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    pub priority_categories: i32,
    pub priority_call_senders: i32,
    pub priority_message_senders: i32,
    pub suppressed_visual_effects: i32,
    pub state: i32,
    pub priority_conversation_senders: i32,
}
impl Policy {
    pub fn read(p: &mut Parcel) -> AbiResult<Policy> {
        Ok(Policy {
            priority_categories: p.read_i32()?,
            priority_call_senders: p.read_i32()?,
            priority_message_senders: p.read_i32()?,
            suppressed_visual_effects: p.read_i32()?,
            state: p.read_i32()?,
            priority_conversation_senders: p.read_i32()?,
        })
    }
    pub fn write(&self, p: &mut Parcel) -> AbiResult<()> {
        for v in [
            self.priority_categories,
            self.priority_call_senders,
            self.priority_message_senders,
            self.suppressed_visual_effects,
            self.state,
            self.priority_conversation_senders,
        ] {
            p.write_i32(v);
        }
        Ok(())
    }
}
crate::impl_parcelable!(Policy);

/// `Parcel.writeList` of `Integer`s: int N (-1 null) then N `writeValue(Integer)` (tag 1 + int).
fn write_int_list(p: &mut Parcel, v: Option<&[i32]>) {
    match v {
        None => p.write_i32(-1),
        Some(v) => {
            p.write_i32(v.len() as i32);
            for x in v {
                p.write_i32(crate::extras::VAL_INTEGER);
                p.write_i32(*x);
            }
        }
    }
}
fn read_int_list(p: &mut Parcel) -> AbiResult<Option<Vec<i32>>> {
    let n = p.read_i32()?;
    if n < 0 {
        return Ok(None);
    }
    let n = check_count(p, n, 8)?;
    let mut out = Vec::with_capacity(n.min(64));
    for _ in 0..n {
        let tag = p.read_i32()?;
        if tag != crate::extras::VAL_INTEGER {
            return Err(AbiError::bad(format!("ZenPolicy list element of value type {tag}")));
        }
        out.push(p.read_i32()?);
    }
    Ok(Some(out))
}

/// `android.service.notification.ZenPolicy` (ZenPolicy.java `writeToParcel`/`CREATOR`:1053):
/// `writeList(priorityCategories)`, `writeList(visualEffects)`, ints messages, calls, conversations, channels.
#[derive(Debug, Clone, PartialEq)]
pub struct ZenPolicy {
    pub priority_categories: Option<Vec<i32>>,
    pub visual_effects: Option<Vec<i32>>,
    pub priority_messages: i32,
    pub priority_calls: i32,
    pub conversation_senders: i32,
    pub allow_channels: i32,
}
impl ZenPolicy {
    pub fn read(p: &mut Parcel) -> AbiResult<ZenPolicy> {
        Ok(ZenPolicy {
            priority_categories: read_int_list(p)?,
            visual_effects: read_int_list(p)?,
            priority_messages: p.read_i32()?,
            priority_calls: p.read_i32()?,
            conversation_senders: p.read_i32()?,
            allow_channels: p.read_i32()?,
        })
    }
    pub fn write(&self, p: &mut Parcel) -> AbiResult<()> {
        write_int_list(p, self.priority_categories.as_deref());
        write_int_list(p, self.visual_effects.as_deref());
        p.write_i32(self.priority_messages);
        p.write_i32(self.priority_calls);
        p.write_i32(self.conversation_senders);
        p.write_i32(self.allow_channels);
        Ok(())
    }
}
crate::impl_parcelable!(ZenPolicy);

/// `ZenDeviceEffects` (ZenDeviceEffects.java:425 `CREATOR`, `writeToParcel`): 11 booleans, `boolean hasBrightnessCap`
/// [+ float], `writeArray(String[])` (int N + `writeValue(String)` each).
#[derive(Debug, Clone, PartialEq)]
pub struct ZenDeviceEffects {
    pub grayscale: bool,
    pub suppress_ambient_display: bool,
    pub dim_wallpaper: bool,
    pub night_mode: bool,
    pub disable_auto_brightness: bool,
    pub disable_tap_to_wake: bool,
    pub disable_tilt_to_wake: bool,
    pub disable_touch: bool,
    pub minimize_radio_usage: bool,
    pub maximize_doze: bool,
    pub night_light: bool,
    pub brightness_cap: Option<f32>,
    pub extra_effects: Vec<String>,
}
impl ZenDeviceEffects {
    pub fn read(p: &mut Parcel) -> AbiResult<ZenDeviceEffects> {
        let mut b = [false; 11];
        for x in &mut b {
            *x = read_bool(p)?;
        }
        let brightness_cap = if read_bool(p)? { Some(p.read_f32()?) } else { None };
        let n = p.read_i32()?;
        let n = if n < 0 { 0 } else { check_count(p, n, 8)? };
        let mut extra_effects = Vec::new();
        for _ in 0..n {
            let tag = p.read_i32()?;
            if tag != crate::extras::VAL_STRING {
                return Err(AbiError::bad(format!("ZenDeviceEffects extra effect of value type {tag}")));
            }
            extra_effects.push(p.read_string16()?.unwrap_or_default());
        }
        Ok(ZenDeviceEffects {
            grayscale: b[0],
            suppress_ambient_display: b[1],
            dim_wallpaper: b[2],
            night_mode: b[3],
            disable_auto_brightness: b[4],
            disable_tap_to_wake: b[5],
            disable_tilt_to_wake: b[6],
            disable_touch: b[7],
            minimize_radio_usage: b[8],
            maximize_doze: b[9],
            night_light: b[10],
            brightness_cap,
            extra_effects,
        })
    }
    pub fn write(&self, p: &mut Parcel) -> AbiResult<()> {
        for b in [
            self.grayscale,
            self.suppress_ambient_display,
            self.dim_wallpaper,
            self.night_mode,
            self.disable_auto_brightness,
            self.disable_tap_to_wake,
            self.disable_tilt_to_wake,
            self.disable_touch,
            self.minimize_radio_usage,
            self.maximize_doze,
            self.night_light,
        ] {
            write_bool(p, b);
        }
        match self.brightness_cap {
            Some(f) => {
                write_bool(p, true);
                p.write_f32(f);
            }
            None => write_bool(p, false),
        }
        p.write_i32(self.extra_effects.len() as i32);
        for s in &self.extra_effects {
            p.write_i32(crate::extras::VAL_STRING);
            p.write_string16(Some(s));
        }
        Ok(())
    }
}
crate::impl_parcelable!(ZenDeviceEffects);

/// `Condition` (Condition.java `writeToParcel`): `writeParcelable(id)`, three `String16`, four ints.
#[derive(Debug, Clone, PartialEq)]
pub struct Condition {
    pub id: Option<Uri>,
    pub summary: Option<String>,
    pub line1: Option<String>,
    pub line2: Option<String>,
    pub icon: i32,
    pub state: i32,
    pub source: i32,
    pub flags: i32,
}
fn write_parcelable_uri(p: &mut Parcel, u: Option<&Uri>) {
    match u {
        None => p.write_string16(None),
        Some(u) => {
            p.write_string16(Some(u.class_name()));
            u.write_to_parcel(p);
        }
    }
}
fn read_parcelable_uri(p: &mut Parcel) -> AbiResult<Option<Uri>> {
    match p.read_string16()? {
        None => Ok(None),
        Some(_) => Ok(Some(<Uri as Parcelable>::read_from_parcel(p).map_err(rbabi_intent::value::status_to_abi)?)),
    }
}
fn write_parcelable_component(p: &mut Parcel, c: Option<&ComponentName>) {
    match c {
        None => p.write_string16(None),
        Some(c) => {
            p.write_string16(Some("android.content.ComponentName"));
            c.write_to_parcel(p);
        }
    }
}
fn read_parcelable_component(p: &mut Parcel) -> AbiResult<Option<ComponentName>> {
    match p.read_string16()? {
        None => Ok(None),
        Some(_) => Ok(Some(<ComponentName as Parcelable>::read_from_parcel(p).map_err(status_to_abi)?)),
    }
}
impl Condition {
    pub fn read(p: &mut Parcel) -> AbiResult<Condition> {
        Ok(Condition {
            id: read_parcelable_uri(p)?,
            summary: p.read_string16()?,
            line1: p.read_string16()?,
            line2: p.read_string16()?,
            icon: p.read_i32()?,
            state: p.read_i32()?,
            source: p.read_i32()?,
            flags: p.read_i32()?,
        })
    }
    pub fn write(&self, p: &mut Parcel) -> AbiResult<()> {
        write_parcelable_uri(p, self.id.as_ref());
        p.write_string16(self.summary.as_deref());
        p.write_string16(self.line1.as_deref());
        p.write_string16(self.line2.as_deref());
        p.write_i32(self.icon);
        p.write_i32(self.state);
        p.write_i32(self.source);
        p.write_i32(self.flags);
        Ok(())
    }
}
crate::impl_parcelable!(Condition);

/// `android.app.AutomaticZenRule` (AutomaticZenRule.java `writeToParcel` / `AutomaticZenRule(Parcel)`).
#[derive(Debug, Clone, PartialEq)]
pub struct AutomaticZenRule {
    pub enabled: bool,
    pub name: Option<String>,
    pub interruption_filter: i32,
    pub condition_id: Option<Uri>,
    pub owner: Option<ComponentName>,
    pub configuration_activity: Option<ComponentName>,
    pub creation_time: i64,
    pub zen_policy: Option<ZenPolicy>,
    pub pkg: Option<String>,
    pub device_effects: Option<ZenDeviceEffects>,
    pub allow_manual_invocation: bool,
    pub icon_res_id: i32,
    pub trigger_description: Option<String>,
    pub rule_type: i32,
}
impl AutomaticZenRule {
    pub fn read(p: &mut Parcel) -> AbiResult<AutomaticZenRule> {
        let enabled = p.read_i32()? == 1;
        let name = if p.read_i32()? == 1 { read_string8(p)? } else { None };
        let interruption_filter = p.read_i32()?;
        let condition_id = read_parcelable_uri(p)?;
        let owner = read_parcelable_component(p)?;
        let configuration_activity = read_parcelable_component(p)?;
        let creation_time = p.read_i64()?;
        let zen_policy = match p.read_string16()? {
            Some(_) => Some(ZenPolicy::read(p)?),
            None => None,
        };
        let pkg = read_string8(p)?;
        let device_effects = match p.read_string16()? {
            Some(_) => Some(ZenDeviceEffects::read(p)?),
            None => None,
        };
        Ok(AutomaticZenRule {
            enabled,
            name,
            interruption_filter,
            condition_id,
            owner,
            configuration_activity,
            creation_time,
            zen_policy,
            pkg,
            device_effects,
            allow_manual_invocation: read_bool(p)?,
            icon_res_id: p.read_i32()?,
            trigger_description: read_string8(p)?,
            rule_type: p.read_i32()?,
        })
    }
    pub fn write(&self, p: &mut Parcel) -> AbiResult<()> {
        p.write_i32(if self.enabled { 1 } else { 0 }); // ENABLED = 1, DISABLED = 0
        match &self.name {
            Some(n) => {
                p.write_i32(1);
                write_string8(p, Some(n));
            }
            None => p.write_i32(0),
        }
        p.write_i32(self.interruption_filter);
        write_parcelable_uri(p, self.condition_id.as_ref());
        write_parcelable_component(p, self.owner.as_ref());
        write_parcelable_component(p, self.configuration_activity.as_ref());
        p.write_i64(self.creation_time);
        match &self.zen_policy {
            None => p.write_string16(None),
            Some(z) => {
                p.write_string16(Some("android.service.notification.ZenPolicy"));
                z.write(p)?;
            }
        }
        write_string8(p, self.pkg.as_deref());
        match &self.device_effects {
            None => p.write_string16(None),
            Some(z) => {
                p.write_string16(Some("android.service.notification.ZenDeviceEffects"));
                z.write(p)?;
            }
        }
        write_bool(p, self.allow_manual_invocation);
        p.write_i32(self.icon_res_id);
        write_string8(p, self.trigger_description.as_deref());
        p.write_i32(self.rule_type);
        Ok(())
    }
}
crate::impl_parcelable!(AutomaticZenRule);

/// `AutomaticZenRule.AzrWithId` (AutomaticZenRule.java:835): `String8 id`, `writeParcelable(rule)` (the element type of
/// `getAutomaticZenRules()` in Android 16).
#[derive(Debug, Clone, PartialEq)]
pub struct AzrWithId {
    pub id: Option<String>,
    pub rule: Option<AutomaticZenRule>,
}
pub const AZR_WITH_ID_CLASS: &str = "android.app.AutomaticZenRule$AzrWithId";
impl AzrWithId {
    pub fn read(p: &mut Parcel) -> AbiResult<AzrWithId> {
        let id = read_string8(p)?;
        let rule = match p.read_string16()? {
            Some(_) => Some(AutomaticZenRule::read(p)?),
            None => None,
        };
        Ok(AzrWithId { id, rule })
    }
    pub fn write(&self, p: &mut Parcel) -> AbiResult<()> {
        write_string8(p, self.id.as_deref());
        match &self.rule {
            None => p.write_string16(None),
            Some(r) => {
                p.write_string16(Some("android.app.AutomaticZenRule"));
                r.write(p)?;
            }
        }
        Ok(())
    }
}
crate::impl_parcelable!(AzrWithId);

fn write_instant(p: &mut Parcel, i: Option<i64>) {
    match i {
        Some(ms) => {
            p.write_i32(1);
            p.write_i64(ms);
        }
        None => p.write_i32(0),
    }
}
fn read_instant(p: &mut Parcel) -> AbiResult<Option<i64>> {
    Ok(if p.read_i32()? == 1 { Some(p.read_i64()?) } else { None })
}

pub const ZEN_RULE_CLASS: &str = "android.service.notification.ZenModeConfig$ZenRule";

/// `ZenModeConfig.ZenRule` (ZenModeConfig.java `ZenRule(Parcel)` :2237, `writeToParcel` right before it). The flag
/// `android.app.modes_ui_tile_reactivates_last` is **true**: three more `Instant`s at the end. Instants are epoch ms.
#[derive(Debug, Clone, PartialEq)]
pub struct ZenRule {
    pub enabled: bool,
    pub name: Option<String>,
    pub zen_mode: i32,
    pub condition_id: Option<Uri>,
    pub condition: Option<Condition>,
    pub component: Option<ComponentName>,
    pub configuration_activity: Option<ComponentName>,
    pub id: Option<String>,
    pub creation_time: i64,
    pub enabler: Option<String>,
    pub zen_policy: Option<ZenPolicy>,
    pub zen_device_effects: Option<ZenDeviceEffects>,
    pub pkg: Option<String>,
    pub allow_manual_invocation: bool,
    pub icon_res_name: Option<String>,
    pub trigger_description: Option<String>,
    pub rule_type: i32,
    pub user_modified_fields: i32,
    pub zen_policy_user_modified_fields: i32,
    pub zen_device_effects_user_modified_fields: i32,
    pub deletion_instant: Option<i64>,
    pub disabled_origin: i32,
    pub legacy_suppressed_effects: i32,
    pub condition_override: i32,
    pub last_activation: Option<i64>,
    pub last_manual_activation: Option<i64>,
    pub last_deactivation: Option<i64>,
    pub last_manual_deactivation: Option<i64>,
}

impl ZenRule {
    /// A rule with the Java field defaults (`type = TYPE_UNKNOWN`, `disabledOrigin = ORIGIN_UNKNOWN`).
    pub fn new() -> ZenRule {
        ZenRule {
            enabled: false,
            name: None,
            zen_mode: 0,
            condition_id: None,
            condition: None,
            component: None,
            configuration_activity: None,
            id: None,
            creation_time: 0,
            enabler: None,
            zen_policy: None,
            zen_device_effects: None,
            pkg: None,
            allow_manual_invocation: false,
            icon_res_name: None,
            trigger_description: None,
            rule_type: -1,
            user_modified_fields: 0,
            zen_policy_user_modified_fields: 0,
            zen_device_effects_user_modified_fields: 0,
            deletion_instant: None,
            disabled_origin: 0,
            legacy_suppressed_effects: 0,
            condition_override: 0,
            last_activation: None,
            last_manual_activation: None,
            last_deactivation: None,
            last_manual_deactivation: None,
        }
    }

    pub fn read(p: &mut Parcel) -> AbiResult<ZenRule> {
        let enabled = p.read_i32()? == 1;
        let name = if p.read_i32()? == 1 { read_string8(p)? } else { None };
        let zen_mode = p.read_i32()?;
        let condition_id = read_parcelable_uri(p)?;
        let condition = match p.read_string16()? {
            Some(_) => Some(Condition::read(p)?),
            None => None,
        };
        let component = read_parcelable_component(p)?;
        let configuration_activity = read_parcelable_component(p)?;
        let id = if p.read_i32()? == 1 { read_string8(p)? } else { None };
        let creation_time = p.read_i64()?;
        let enabler = if p.read_i32()? == 1 { read_string8(p)? } else { None };
        let zen_policy = match p.read_string16()? {
            Some(_) => Some(ZenPolicy::read(p)?),
            None => None,
        };
        let zen_device_effects = match p.read_string16()? {
            Some(_) => Some(ZenDeviceEffects::read(p)?),
            None => None,
        };
        Ok(ZenRule {
            enabled,
            name,
            zen_mode,
            condition_id,
            condition,
            component,
            configuration_activity,
            id,
            creation_time,
            enabler,
            zen_policy,
            zen_device_effects,
            pkg: read_string8(p)?,
            allow_manual_invocation: read_bool(p)?,
            icon_res_name: read_string8(p)?,
            trigger_description: read_string8(p)?,
            rule_type: p.read_i32()?,
            user_modified_fields: p.read_i32()?,
            zen_policy_user_modified_fields: p.read_i32()?,
            zen_device_effects_user_modified_fields: p.read_i32()?,
            deletion_instant: read_instant(p)?,
            disabled_origin: p.read_i32()?,
            legacy_suppressed_effects: p.read_i32()?,
            condition_override: p.read_i32()?,
            last_activation: read_instant(p)?,
            last_manual_activation: read_instant(p)?,
            last_deactivation: read_instant(p)?,
            last_manual_deactivation: read_instant(p)?,
        })
    }

    pub fn write(&self, p: &mut Parcel) -> AbiResult<()> {
        write_bool(p, self.enabled);
        match &self.name {
            Some(n) => {
                p.write_i32(1);
                write_string8(p, Some(n));
            }
            None => p.write_i32(0),
        }
        p.write_i32(self.zen_mode);
        write_parcelable_uri(p, self.condition_id.as_ref());
        match &self.condition {
            None => p.write_string16(None),
            Some(c) => {
                p.write_string16(Some("android.service.notification.Condition"));
                c.write(p)?;
            }
        }
        write_parcelable_component(p, self.component.as_ref());
        write_parcelable_component(p, self.configuration_activity.as_ref());
        match &self.id {
            Some(n) => {
                p.write_i32(1);
                write_string8(p, Some(n));
            }
            None => p.write_i32(0),
        }
        p.write_i64(self.creation_time);
        match &self.enabler {
            Some(n) => {
                p.write_i32(1);
                write_string8(p, Some(n));
            }
            None => p.write_i32(0),
        }
        match &self.zen_policy {
            None => p.write_string16(None),
            Some(z) => {
                p.write_string16(Some("android.service.notification.ZenPolicy"));
                z.write(p)?;
            }
        }
        match &self.zen_device_effects {
            None => p.write_string16(None),
            Some(z) => {
                p.write_string16(Some("android.service.notification.ZenDeviceEffects"));
                z.write(p)?;
            }
        }
        write_string8(p, self.pkg.as_deref());
        write_bool(p, self.allow_manual_invocation);
        write_string8(p, self.icon_res_name.as_deref());
        write_string8(p, self.trigger_description.as_deref());
        p.write_i32(self.rule_type);
        p.write_i32(self.user_modified_fields);
        p.write_i32(self.zen_policy_user_modified_fields);
        p.write_i32(self.zen_device_effects_user_modified_fields);
        write_instant(p, self.deletion_instant);
        p.write_i32(self.disabled_origin);
        p.write_i32(self.legacy_suppressed_effects);
        p.write_i32(self.condition_override);
        write_instant(p, self.last_activation);
        write_instant(p, self.last_manual_activation);
        write_instant(p, self.last_deactivation);
        write_instant(p, self.last_manual_deactivation);
        Ok(())
    }
}
impl Default for ZenRule {
    fn default() -> Self {
        Self::new()
    }
}
crate::impl_parcelable!(ZenRule);

/// `ZenModeConfig` (ZenModeConfig.java:356 `ZenModeConfig(Parcel)`, `writeToParcel` :444): `int user`,
/// `writeParcelable(manualRule)`, automatic rules, deleted rules, `int hasPriorityChannels`. A rule map is
/// `int N` (0 when empty, nothing else), else `String8[] ids` and `writeParcelable(ParceledListSlice<ZenRule>)`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ZenModeConfig {
    pub user: i32,
    pub manual_rule: Option<ZenRule>,
    pub automatic_rules: Vec<(String, ZenRule)>,
    pub deleted_rules: Vec<(String, ZenRule)>,
    pub has_priority_channels: bool,
}

fn write_rule_map(p: &mut Parcel, m: &[(String, ZenRule)]) -> AbiResult<()> {
    if m.is_empty() {
        p.write_i32(0);
        return Ok(());
    }
    p.write_i32(m.len() as i32);
    let ids: Vec<Option<String>> = m.iter().map(|(k, _)| Some(k.clone())).collect();
    p.write_string8_array(Some(&ids));
    p.write_string16(Some(crate::channel::PARCELED_LIST_SLICE_CLASS));
    rbabi_intent::ParceledListSlice::new(ZEN_RULE_CLASS, m.iter().map(|(_, r)| r.clone()).collect()).write_inline(p);
    Ok(())
}
fn read_rule_map(p: &mut Parcel) -> AbiResult<Vec<(String, ZenRule)>> {
    let n = p.read_i32()?;
    if n <= 0 {
        return Ok(vec![]);
    }
    let ids = p.read_string8_array()?.unwrap_or_default();
    let cls = p.read_string16()?.ok_or_else(|| AbiError::bad("null ParceledListSlice class"))?;
    if cls != crate::channel::PARCELED_LIST_SLICE_CLASS {
        return Err(AbiError::bad(format!("ZenModeConfig rules: unexpected class {cls}")));
    }
    let rules = rbabi_intent::ParceledListSlice::<ZenRule>::read_checked(p)?.items;
    if rules.len() != ids.len() || rules.len() != n as usize {
        return Err(AbiError::bad("ZenModeConfig: rule count mismatch"));
    }
    Ok(ids.into_iter().map(|i| i.unwrap_or_default()).zip(rules).collect())
}

impl ZenModeConfig {
    pub fn read(p: &mut Parcel) -> AbiResult<ZenModeConfig> {
        let user = p.read_i32()?;
        let manual_rule = match p.read_string16()? {
            Some(_) => Some(ZenRule::read(p)?),
            None => None,
        };
        Ok(ZenModeConfig {
            user,
            manual_rule,
            automatic_rules: read_rule_map(p)?,
            deleted_rules: read_rule_map(p)?,
            has_priority_channels: p.read_i32()? == 1,
        })
    }
    pub fn write(&self, p: &mut Parcel) -> AbiResult<()> {
        p.write_i32(self.user);
        match &self.manual_rule {
            None => p.write_string16(None),
            Some(r) => {
                p.write_string16(Some(ZEN_RULE_CLASS));
                r.write(p)?;
            }
        }
        write_rule_map(p, &self.automatic_rules)?;
        write_rule_map(p, &self.deleted_rules)?;
        p.write_i32(self.has_priority_channels as i32);
        Ok(())
    }
}
crate::impl_parcelable!(ZenModeConfig);

/// `NotificationStats` (NotificationStats.java:317-348; `android.app.lifetime_extension_refactor` = **true** adds
/// `mSmartReplied`): bytes seen, expanded, directReplied, smartReplied, snoozed, viewedSettings, interacted, ints
/// dismissalSurface, dismissalSentiment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct NotificationStats {
    pub seen: bool,
    pub expanded: bool,
    pub direct_replied: bool,
    pub smart_replied: bool,
    pub snoozed: bool,
    pub viewed_settings: bool,
    pub interacted: bool,
    pub dismissal_surface: i32,
    pub dismissal_sentiment: i32,
}
impl NotificationStats {
    pub fn read(p: &mut Parcel) -> AbiResult<NotificationStats> {
        Ok(NotificationStats {
            seen: read_byte_flag(p)? != 0,
            expanded: read_byte_flag(p)? != 0,
            direct_replied: read_byte_flag(p)? != 0,
            smart_replied: read_byte_flag(p)? != 0,
            snoozed: read_byte_flag(p)? != 0,
            viewed_settings: read_byte_flag(p)? != 0,
            interacted: read_byte_flag(p)? != 0,
            dismissal_surface: p.read_i32()?,
            dismissal_sentiment: p.read_i32()?,
        })
    }
    pub fn write(&self, p: &mut Parcel) -> AbiResult<()> {
        for b in [self.seen, self.expanded, self.direct_replied, self.smart_replied, self.snoozed, self.viewed_settings, self.interacted] {
            write_byte_flag(p, b);
        }
        p.write_i32(self.dismissal_surface);
        p.write_i32(self.dismissal_sentiment);
        Ok(())
    }
}
crate::impl_parcelable!(NotificationStats);

/// `SnoozeCriterion` (SnoozeCriterion.java): `byte hasId [String16]`, `byte hasExplanation [CharSequence]`,
/// `byte hasConfirmation [CharSequence]`.
#[derive(Debug, Clone, PartialEq)]
pub struct SnoozeCriterion {
    pub id: Option<String>,
    pub explanation: Option<CharSeq>,
    pub confirmation: Option<CharSeq>,
}
impl SnoozeCriterion {
    pub fn read(p: &mut Parcel) -> AbiResult<SnoozeCriterion> {
        let id = if read_byte_flag(p)? != 0 { p.read_string16()? } else { None };
        let explanation = if read_byte_flag(p)? != 0 { CharSeq::read(p)? } else { None };
        let confirmation = if read_byte_flag(p)? != 0 { CharSeq::read(p)? } else { None };
        Ok(SnoozeCriterion { id, explanation, confirmation })
    }
    pub fn write(&self, p: &mut Parcel) -> AbiResult<()> {
        match &self.id {
            Some(i) => {
                p.write_i32(1);
                p.write_string16(Some(i));
            }
            None => p.write_i32(0),
        }
        for c in [&self.explanation, &self.confirmation] {
            match c {
                Some(c) => {
                    p.write_i32(1);
                    CharSeq::write(Some(c), p);
                }
                None => p.write_i32(0),
            }
        }
        Ok(())
    }
}
crate::impl_parcelable!(SnoozeCriterion);

/// `NotificationListenerFilter` (NotificationListenerFilter.java): `int allowedNotificationTypes`, then
/// `writeArraySet(Set<VersionedPackage>)` (int N + `writeValue(VersionedPackage)`: VAL_PARCELABLE, class name,
/// String16 name, long version). Carried as (name, version) pairs.
#[derive(Debug, Clone, PartialEq)]
pub struct NotificationListenerFilter {
    pub allowed_notification_types: i32,
    pub disallowed_packages: Vec<(String, i64)>,
}
impl NotificationListenerFilter {
    pub fn read(p: &mut Parcel) -> AbiResult<NotificationListenerFilter> {
        let allowed = p.read_i32()?;
        let n = p.read_i32()?;
        let n = if n < 0 { 0 } else { check_count(p, n, 8)? };
        let mut v = vec![];
        for _ in 0..n {
            match rbabi_intent::Value::read(p)? {
                rbabi_intent::Value::Parcelable(pv) if pv.class_name == "android.content.pm.VersionedPackage" => {
                    let vp: rbabi_app::VersionedPackage = pv.decode()?;
                    v.push((vp.package_name.clone().unwrap_or_default(), vp.version_code));
                }
                other => return Err(AbiError::unsupported(format!("NotificationListenerFilter element {other:?}"))),
            }
        }
        Ok(NotificationListenerFilter { allowed_notification_types: allowed, disallowed_packages: v })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rt<T: Parcelable + PartialEq + std::fmt::Debug>(v: &T) -> Vec<u8> {
        let mut p = Parcel::new();
        v.write_to_parcel(&mut p);
        assert!(take_write_error().is_none());
        let bytes = p.data().to_vec();
        p.rewind();
        let r = T::read_from_parcel(&mut p).unwrap();
        assert_eq!(&r, v);
        assert_eq!(p.data_avail(), 0);
        let mut q = Parcel::new();
        r.write_to_parcel(&mut q);
        assert_eq!(q.data(), &bytes[..]);
        bytes
    }

    #[test]
    fn policy_is_six_ints() {
        let pol = Policy {
            priority_categories: 0x3f,
            priority_call_senders: 1,
            priority_message_senders: 2,
            suppressed_visual_effects: 157,
            state: -1,
            priority_conversation_senders: 2,
        };
        let b = rt(&pol);
        assert_eq!(b.len(), 24);
        assert_eq!(&b[..4], &[0x3f, 0, 0, 0]);
        assert_eq!(&b[16..20], &[255, 255, 255, 255]);
    }

    #[test]
    fn stats_with_smart_replied() {
        // lifetime_extension_refactor = true: 7 byte-ints + 2 ints
        let s = NotificationStats { seen: true, smart_replied: true, dismissal_surface: 2, ..Default::default() };
        assert_eq!(rt(&s).len(), 36);
    }

    #[test]
    fn zen_policy_and_effects() {
        let z = ZenPolicy {
            priority_categories: Some(vec![1, 0, 2]),
            visual_effects: Some(vec![]),
            priority_messages: 3,
            priority_calls: 2,
            conversation_senders: 1,
            allow_channels: 2,
        };
        let b = rt(&z);
        // list: N=3 then (tag 1, value) x 3
        assert_eq!(&b[..8], &[3, 0, 0, 0, 1, 0, 0, 0]);
        let e = ZenDeviceEffects {
            grayscale: true,
            suppress_ambient_display: false,
            dim_wallpaper: false,
            night_mode: true,
            disable_auto_brightness: false,
            disable_tap_to_wake: false,
            disable_tilt_to_wake: false,
            disable_touch: false,
            minimize_radio_usage: false,
            maximize_doze: false,
            night_light: false,
            brightness_cap: Some(0.5),
            extra_effects: vec!["x".into()],
        };
        rt(&e);
    }

    #[test]
    fn zen_mode_config_roundtrips_and_azr_with_id() {
        let mut manual = ZenRule::new();
        manual.enabled = true;
        manual.zen_mode = 1;
        manual.id = Some("MANUAL_RULE".into());
        manual.enabler = Some("android".into());
        manual.last_activation = Some(5);
        let mut auto = ZenRule::new();
        auto.name = Some("Sleeping".into());
        auto.id = Some("r1".into());
        auto.condition_id = Some(Uri::parse("condition://x"));
        auto.component = Some(ComponentName::new("a", "b"));
        let c = ZenModeConfig { user: 0, manual_rule: Some(manual), automatic_rules: vec![("r1".into(), auto)], deleted_rules: vec![], has_priority_channels: true };
        let b = rt(&c);
        assert_eq!(&b[..4], &[0, 0, 0, 0]);
        let empty = ZenModeConfig::default();
        // user 0, null manual rule (String16 -1), no rules (0, 0), no priority channels
        assert_eq!(rt(&empty), [0u8, 0, 0, 0, 255, 255, 255, 255, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        rt(&AzrWithId { id: Some("r1".into()), rule: None });
    }

    #[test]
    fn automatic_zen_rule_and_condition() {
        let r = AutomaticZenRule {
            enabled: true,
            name: Some("Bedtime".into()),
            interruption_filter: 2,
            condition_id: Some(Uri::parse("condition://x/y")),
            owner: Some(ComponentName::new("com.a", "com.a.S")),
            configuration_activity: None,
            creation_time: 99,
            zen_policy: Some(ZenPolicy {
                priority_categories: None,
                visual_effects: None,
                priority_messages: 0,
                priority_calls: 0,
                conversation_senders: 0,
                allow_channels: 0,
            }),
            pkg: Some("com.a".into()),
            device_effects: None,
            allow_manual_invocation: true,
            icon_res_id: 7,
            trigger_description: Some("desc".into()),
            rule_type: 1,
        };
        rt(&r);
        let c = Condition { id: Some(Uri::parse("condition://c")), summary: Some("s".into()), line1: None, line2: None, icon: 0, state: 1, source: 0, flags: 0 };
        rt(&c);
        rt(&SnoozeCriterion { id: Some("crit".into()), explanation: Some("exp".into()), confirmation: None });
    }
}

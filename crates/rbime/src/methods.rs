//! IME list, enabled IMEs, subtypes, selected IME / subtype history, IME switching and the IME picker,
//! plus the safe stubs for features Rubisco does not have (stylus handwriting).
//!
//! Source: `InputMethodSettings.java`, `InputMethodManagerService.java` (`setInputMethodLocked`,
//! `switchToPreviousInputMethodLocked`, `switchToNextInputMethodLocked`, `showInputMethodPickerLocked`,
//! `hasMultipleSubtypesForSwitcher`), `InputMethodMenuController.java`, `SubtypeUtils.java`,
//! `InputMethodSubtypeSwitchingController.java` (simplified, see "Deliberately different" in the docs).

use std::collections::BTreeMap;

use crate::effects::*;
use crate::service::*;
use crate::types::*;

/// `InputMethodSettings.INVALID_SUBTYPE_HASHCODE`.
pub const INVALID_SUBTYPE_HASHCODE: i32 = -1;
/// Subtype extra value key (`InputMethodManagerService.TAG_TRY_SUPPRESSING_IME_SWITCHER`).
const TAG_TRY_SUPPRESSING_IME_SWITCHER: &str = "TrySuppressingImeSwitcher";
/// `ConnectionlessHandwritingCallback.CONNECTIONLESS_HANDWRITING_ERROR_UNSUPPORTED`.
pub const CONNECTIONLESS_HANDWRITING_ERROR_UNSUPPORTED: i32 = 1;

/// Per-user `Settings.Secure` values the service keeps.
#[derive(Debug, Clone)]
pub(crate) struct UserSettings {
    /// `ENABLED_INPUT_METHODS` (ids, in order).
    pub enabled: Vec<String>,
    /// `SELECTED_INPUT_METHOD_SUBTYPE`.
    pub selected_subtype_hash: i32,
    /// `INPUT_METHODS_SUBTYPE_HISTORY`: most recent first, one entry per IME: `(imeId, subtypeHash)`.
    pub subtype_history: Vec<(String, String)>,
    /// `AdditionalSubtypeMap` (added by IMEs through `setAdditionalInputMethodSubtypes`).
    pub additional: BTreeMap<String, Vec<InputMethodSubtype>>,
    /// Explicitly enabled subtypes (`ENABLED_INPUT_METHODS` subtype part), by hash.
    pub explicit_enabled: BTreeMap<String, Vec<i32>>,
}

impl UserSettings {
    pub fn new(cfg: &ImeConfig) -> Self {
        UserSettings {
            enabled: cfg.methods.iter().map(|m| m.id.clone()).collect(),
            selected_subtype_hash: INVALID_SUBTYPE_HASHCODE,
            subtype_history: Vec::new(),
            additional: BTreeMap::new(),
            explicit_enabled: BTreeMap::new(),
        }
    }
}

/// `InputMethodUtils.canAddToLastInputMethod`.
fn can_add_to_last_input_method(subtype: Option<&InputMethodSubtype>) -> bool {
    subtype.map(|s| !s.is_auxiliary).unwrap_or(true)
}

fn language_of(locale: &str) -> &str {
    locale.split(['_', '-']).next().unwrap_or("")
}

impl ImeService {
    // ------------------------------------------------------------------ the IME list

    /// `InputMethodInfo` as the user sees it: declared subtypes + additional ones.
    fn effective_method(&self, user: UserId, id: &str) -> Option<InputMethodInfo> {
        let base = self.cfg.methods.iter().find(|m| m.id == id)?;
        let mut info = base.clone();
        if let Some(extra) = self.users.get(&user).and_then(|u| u.settings.additional.get(id)) {
            for s in extra {
                if !info.subtypes.iter().any(|x| x.hash_code() == s.hash_code()) {
                    info.subtypes.push(s.clone());
                }
            }
        }
        Some(info)
    }

    fn user_visible(&self, user: UserId) -> bool {
        self.env.user_exists(user)
    }

    /// `getInputMethodList(userId, directBootAwareness)` / `getInputMethodListLegacy`. Direct boot
    /// awareness is irrelevant (single always-unlocked user): all IMEs are returned. Empty for an
    /// unknown user.
    pub fn get_input_method_list(&mut self, user: UserId, _direct_boot_awareness: i32) -> Vec<InputMethodInfo> {
        let user = self.resolve_user(user);
        if !self.user_visible(user) {
            return Vec::new();
        }
        self.ensure_user(user);
        let ids: Vec<String> = self.cfg.methods.iter().map(|m| m.id.clone()).collect();
        ids.iter().filter_map(|id| self.effective_method(user, id)).collect()
    }

    /// `getEnabledInputMethodList(userId)` / `getEnabledInputMethodListLegacy`.
    pub fn get_enabled_input_method_list(&mut self, user: UserId) -> Vec<InputMethodInfo> {
        let user = self.resolve_user(user);
        if !self.user_visible(user) {
            return Vec::new();
        }
        self.ensure_user(user);
        let ids = self.ud(user).settings.enabled.clone();
        ids.iter().filter_map(|id| self.effective_method(user, id)).collect()
    }

    /// `getCurrentInputMethodInfoAsUser(userId)`: the selected IME, `None` if none.
    pub fn get_current_input_method_info_as_user(&mut self, user: UserId) -> Option<InputMethodInfo> {
        let user = self.resolve_user(user);
        self.ensure_user(user);
        let sel = self.ud(user).binding.selected_method_id.clone()?;
        self.effective_method(user, &sel)
    }

    /// Id of the selected IME of `user` (`Settings.Secure.DEFAULT_INPUT_METHOD`).
    pub fn selected_input_method_id(&self, user: UserId) -> Option<String> {
        self.users.get(&user).and_then(|u| u.binding.selected_method_id.clone())
    }

    /// Implicitly enabled subtypes (`SubtypeUtils.getImplicitlyApplicableSubtypes`, simplified): keyboard
    /// subtypes of the system locale, else of its language, else the first keyboard subtype.
    fn implicit_subtypes(&self, imi: &InputMethodInfo) -> Vec<InputMethodSubtype> {
        let loc = &self.cfg.system_locale;
        if loc.is_empty() {
            return Vec::new();
        }
        let kb = |s: &&InputMethodSubtype| s.mode.eq_ignore_ascii_case("keyboard") && !s.is_auxiliary;
        let exact: Vec<_> = imi.subtypes.iter().filter(kb).filter(|s| s.locale == *loc).cloned().collect();
        if !exact.is_empty() {
            return exact;
        }
        let lang: Vec<_> = imi
            .subtypes
            .iter()
            .filter(kb)
            .filter(|s| language_of(&s.locale) == language_of(loc))
            .cloned()
            .collect();
        if !lang.is_empty() {
            return lang;
        }
        imi.subtypes.iter().filter(kb).take(1).cloned().collect()
    }

    fn enabled_subtypes_of(&self, user: UserId, imi: &InputMethodInfo, allow_implicit: bool) -> Vec<InputMethodSubtype> {
        let hashes = self.users.get(&user).and_then(|u| u.settings.explicit_enabled.get(&imi.id));
        let mut explicit: Vec<InputMethodSubtype> = match hashes {
            Some(h) => imi.subtypes.iter().filter(|s| h.contains(&s.hash_code())).cloned().collect(),
            None => Vec::new(),
        };
        if allow_implicit && explicit.is_empty() {
            explicit = self.implicit_subtypes(imi);
        }
        explicit
    }

    /// `getEnabledInputMethodSubtypeList(imiId, allowsImplicitlyEnabledSubtypes, userId)`. `None` (or an
    /// unknown id) gives an empty list, as `settings.getMethodMap().get(imiId)` does.
    pub fn get_enabled_input_method_subtype_list(
        &mut self,
        imi_id: Option<&str>,
        allow_implicit: bool,
        user: UserId,
    ) -> Vec<InputMethodSubtype> {
        let user = self.resolve_user(user);
        self.ensure_user(user);
        let Some(id) = imi_id else { return Vec::new() };
        let Some(imi) = self.effective_method(user, id) else { return Vec::new() };
        self.enabled_subtypes_of(user, &imi, allow_implicit)
    }

    /// `getCurrentInputMethodSubtype(userId)` (`InputMethodBindingController.getCurrentInputMethodSubtype`).
    pub fn get_current_input_method_subtype(&mut self, user: UserId) -> Option<InputMethodSubtype> {
        let user = self.resolve_user(user);
        self.ensure_user(user);
        self.current_input_method_subtype_locked(user)
    }

    fn current_input_method_subtype_locked(&mut self, user: UserId) -> Option<InputMethodSubtype> {
        let sel = self.ud(user).binding.selected_method_id.clone()?;
        let imi = self.effective_method(user, &sel)?;
        if imi.subtypes.is_empty() {
            return None;
        }
        let hash = self.ud(user).settings.selected_subtype_hash;
        let chosen = imi
            .subtypes
            .iter()
            .find(|s| hash != INVALID_SUBTYPE_HASHCODE && s.hash_code() == hash)
            .cloned()
            .or_else(|| {
                self.ud(user)
                    .binding
                    .current_subtype
                    .clone()
                    .filter(|c| imi.subtypes.iter().any(|s| s == c))
            })
            .or_else(|| self.implicit_subtypes(&imi).into_iter().next())
            .or_else(|| imi.subtypes.first().cloned());
        self.udm(user).binding.current_subtype = chosen.clone();
        chosen
    }

    /// `getLastInputMethodSubtype(userId)`.
    pub fn get_last_input_method_subtype(&mut self, user: UserId) -> Option<InputMethodSubtype> {
        let user = self.resolve_user(user);
        self.ensure_user(user);
        let (ime, hash) = self.ud(user).settings.subtype_history.first().cloned()?;
        if ime.is_empty() || hash.is_empty() {
            return None;
        }
        let imi = self.effective_method(user, &ime)?;
        let h: i32 = hash.parse().ok()?;
        let idx = imi.subtype_index_from_hash(h);
        if idx < 0 || idx as usize >= imi.subtypes.len() {
            return None;
        }
        Some(imi.subtypes[idx as usize].clone())
    }

    fn add_subtype_to_history(&mut self, user: UserId, ime: &str, hash_str: &str) {
        let h = &mut self.udm(user).settings.subtype_history;
        h.retain(|(i, _)| i != ime);
        h.insert(0, (ime.to_string(), hash_str.to_string()));
    }

    /// `setAdditionalInputMethodSubtypes(imiId, subtypes, userId)`: only the IME's own uid may add
    /// subtypes to it; a foreign caller is ignored. Returns whether the IME's subtypes changed.
    pub fn set_additional_input_method_subtypes(
        &mut self,
        imi_id: &str,
        subtypes: &[InputMethodSubtype],
        user: UserId,
        caller_uid: i32,
    ) -> bool {
        let user = self.resolve_user(user);
        self.ensure_user(user);
        if imi_id.is_empty() || !self.system_ready {
            return false;
        }
        let Some(pkg) = self.cfg.methods.iter().find(|m| m.id == imi_id).map(|m| m.package_name.clone()) else {
            return false;
        };
        if !self.env.package_belongs_to_uid(&pkg, caller_uid) {
            return false;
        }
        let mut to_add: Vec<InputMethodSubtype> = Vec::new();
        for s in subtypes {
            if !to_add.contains(s) {
                to_add.push(s.clone());
            }
        }
        let current = self.ud(user).settings.additional.get(imi_id).cloned().unwrap_or_default();
        if current == to_add {
            return false;
        }
        if to_add.is_empty() {
            self.udm(user).settings.additional.remove(imi_id);
        } else {
            self.udm(user).settings.additional.insert(imi_id.to_string(), to_add);
        }
        self.push(Effect::InputMethodListUpdated { user });
        true
    }

    /// `setExplicitlyEnabledInputMethodSubtypes(imeId, subtypeHashCodes, userId)`: `SecurityException`
    /// if the caller's uid does not own the IME's package.
    pub fn set_explicitly_enabled_input_method_subtypes(
        &mut self,
        ime_id: &str,
        subtype_hash_codes: &[i32],
        user: UserId,
        caller_uid: i32,
    ) -> Result<bool, ImeError> {
        let user = self.resolve_user(user);
        self.ensure_user(user);
        let pkg = ime_id.split('/').next().unwrap_or("");
        if ime_id.is_empty() || !self.env.package_belongs_to_uid(pkg, caller_uid) {
            return Err(ImeError::Security(format!("Calling UID={caller_uid} does not belong to imeId={ime_id}")));
        }
        let new = subtype_hash_codes.to_vec();
        let old = self.ud(user).settings.explicit_enabled.get(ime_id).cloned().unwrap_or_default();
        if old == new {
            return Ok(false);
        }
        if new.is_empty() {
            self.udm(user).settings.explicit_enabled.remove(ime_id);
        } else {
            self.udm(user).settings.explicit_enabled.insert(ime_id.to_string(), new);
        }
        Ok(true)
    }

    // ------------------------------------------------------------------ selecting an IME

    /// `setInputMethodAndSubtypeLocked` (the privileged `setInputMethod` / `setInputMethodAndSubtype` of
    /// an IME and `InputMethodManagerInternal.switchToInputMethod`): select `id` (and optionally a
    /// subtype). `IllegalArgument("Unknown id")` for an unknown IME.
    pub fn set_input_method(&mut self, user: UserId, id: &str, subtype: Option<&InputMethodSubtype>) -> Result<(), ImeError> {
        let user = self.resolve_user(user);
        self.ensure_user(user);
        let Some(imi) = self.effective_method(user, id) else {
            return Err(ImeError::IllegalArgument(format!("Unknown id: {id}")));
        };
        let idx = subtype.map(|s| imi.subtype_index_from_hash(s.hash_code())).unwrap_or(NOT_A_SUBTYPE_INDEX);
        self.set_input_method_with_subtype_index(id, idx, user)
    }

    /// `IInputMethodPrivilegedOperations.setInputMethod(id)` / `setInputMethodAndSubtype`.
    pub fn ime_set_input_method(&mut self, token: ImeToken, id: &str, subtype: Option<&InputMethodSubtype>) -> Result<(), ImeError> {
        let user = self.user_of_ime_token(token).ok_or(ImeError::InvalidImeToken)?;
        self.set_input_method(user, id, subtype)
    }

    fn set_input_method_with_subtype_index(&mut self, id: &str, subtype_index: i32, user: UserId) -> Result<(), ImeError> {
        let known = self.cfg.methods.iter().any(|m| m.id == id);
        if known && !self.ud(user).settings.enabled.iter().any(|e| e == id) {
            return Err(ImeError::IllegalState(format!("Requested IME is not enabled: {id}")));
        }
        self.set_input_method_locked(id, subtype_index, user)
    }

    /// `setInputMethodLocked(id, subtypeIndex, userId)`.
    fn set_input_method_locked(&mut self, id: &str, subtype_index: i32, user: UserId) -> Result<(), ImeError> {
        let Some(info) = self.effective_method(user, id) else {
            return Err(ImeError::IllegalArgument(format!("Unknown id: {id}")));
        };
        let selected = self.ud(user).binding.selected_method_id.clone();
        // Same IME: only a subtype change.
        if selected.as_deref() == Some(id) {
            let count = info.subtypes.len() as i32;
            if count <= 0 {
                return Ok(());
            }
            let old = self.ud(user).binding.current_subtype.clone();
            let (new, idx) = if subtype_index >= 0 && subtype_index < count {
                (Some(info.subtypes[subtype_index as usize].clone()), subtype_index)
            } else {
                let cur = self.current_input_method_subtype_locked(user);
                let idx = cur
                    .as_ref()
                    .and_then(|c| info.subtypes.iter().position(|s| s == c))
                    .map(|i| i as i32)
                    .unwrap_or(NOT_A_SUBTYPE_INDEX);
                (cur, idx)
            };
            if new != old {
                self.set_selected_input_method_and_subtype(&info, idx, true, user);
                if self.ud(user).binding.method_connected {
                    let (vis, bd) = {
                        let b = &self.ud(user).binding;
                        (b.ime_window_vis, b.back_disposition)
                    };
                    self.update_system_ui(vis, bd, user);
                    self.ime(ImeEffect::ChangeInputMethodSubtype { subtype: new });
                }
            }
            return Ok(());
        }
        // Changing to a different IME.
        self.set_selected_input_method_and_subtype(&info, subtype_index, false, user);
        self.udm(user).binding.selected_method_id = Some(id.to_string());
        if self.system_ready {
            self.push(Effect::InputMethodChanged { id: id.to_string() });
        }
        self.unbind_current_method(user);
        self.unbind_current_client(UnbindReason::SwitchIme, user);
        Ok(())
    }

    /// `setSelectedInputMethodAndSubtypeLocked(imi, subtypeIndex, setSubtypeOnly, userId)`.
    fn set_selected_input_method_and_subtype(&mut self, imi: &InputMethodInfo, subtype_index: i32, subtype_only: bool, user: UserId) {
        // saveCurrentInputMethodAndSubtypeToHistory
        let (cur_id, cur_subtype) = {
            let b = &self.ud(user).binding;
            (b.selected_method_id.clone(), b.current_subtype.clone())
        };
        if let Some(cur_id) = cur_id {
            if can_add_to_last_input_method(cur_subtype.as_ref()) {
                let hs = cur_subtype.map(|s| s.hash_code().to_string()).unwrap_or_else(|| INVALID_SUBTYPE_HASHCODE.to_string());
                self.add_subtype_to_history(user, &cur_id, &hs);
            }
        }
        let (hash, new) = if subtype_index < 0 {
            (INVALID_SUBTYPE_HASHCODE, None)
        } else if (subtype_index as usize) < imi.subtypes.len() {
            let s = imi.subtypes[subtype_index as usize].clone();
            (s.hash_code(), Some(s))
        } else {
            (INVALID_SUBTYPE_HASHCODE, self.current_input_method_subtype_locked(user))
        };
        self.udm(user).settings.selected_subtype_hash = hash;
        self.udm(user).binding.current_subtype = new;
        if !subtype_only {
            self.udm(user).binding.selected_method_id = Some(imi.id.clone());
        }
    }

    /// `InputMethodManagerInternal.switchToInputMethod(imeId, subtypeIndex, userId)`: only to an enabled
    /// IME; `false` otherwise.
    pub fn switch_to_input_method(&mut self, ime_id: &str, subtype_index: i32, user: UserId) -> bool {
        let user = self.resolve_user(user);
        self.ensure_user(user);
        if !self.ud(user).settings.enabled.iter().any(|e| e == ime_id) {
            return false;
        }
        self.set_input_method_locked(ime_id, subtype_index, user).is_ok()
    }

    /// `InputMethodManagerInternal.setInputMethodEnabled(imeId, enabled, userId)`. Disabling the selected
    /// IME selects another enabled one. Returns whether anything changed.
    pub fn set_input_method_enabled(&mut self, ime_id: &str, enabled: bool, user: UserId) -> bool {
        let user = self.resolve_user(user);
        self.ensure_user(user);
        if !self.cfg.methods.iter().any(|m| m.id == ime_id) {
            return false;
        }
        let is_enabled = self.ud(user).settings.enabled.iter().any(|e| e == ime_id);
        if enabled == is_enabled {
            return false;
        }
        if enabled {
            self.udm(user).settings.enabled.push(ime_id.to_string());
        } else {
            self.udm(user).settings.enabled.retain(|e| e != ime_id);
            if self.ud(user).binding.selected_method_id.as_deref() == Some(ime_id) {
                let next = self.ud(user).settings.enabled.first().cloned();
                match next {
                    Some(n) => {
                        let _ = self.set_input_method_locked(&n, NOT_A_SUBTYPE_INDEX, user);
                    }
                    None => {
                        self.udm(user).binding.selected_method_id = None;
                        self.unbind_current_method(user);
                        self.unbind_current_client(UnbindReason::NoIme, user);
                    }
                }
            }
        }
        self.push(Effect::InputMethodListUpdated { user });
        true
    }

    // ------------------------------------------------------------------ switching

    /// Items of the switcher (`InputMethodSubtypeSwitchingController.getItems`, simplified): every
    /// enabled, picker-visible IME in id order, one item per enabled subtype (or one for an IME without
    /// subtypes).
    fn switching_items(&self, user: UserId, include_auxiliary: bool) -> Vec<PickerItem> {
        let mut imes: Vec<InputMethodInfo> = self
            .ud(user)
            .settings
            .enabled
            .iter()
            .filter_map(|id| self.effective_method(user, id))
            .filter(|m| m.should_show_in_input_method_picker)
            .collect();
        imes.sort_by(|a, b| a.id.cmp(&b.id));
        let mut items = Vec::new();
        for imi in imes {
            let subs = self.enabled_subtypes_of(user, &imi, true);
            if subs.is_empty() {
                items.push(PickerItem { ime_id: imi.id.clone(), subtype_index: NOT_A_SUBTYPE_INDEX, subtype: None });
                continue;
            }
            for s in subs {
                if s.is_auxiliary && !include_auxiliary {
                    continue;
                }
                let idx = imi.subtype_index_from_hash(s.hash_code());
                items.push(PickerItem { ime_id: imi.id.clone(), subtype_index: idx, subtype: Some(s) });
            }
        }
        items
    }

    fn next_switch_target(&mut self, user: UserId, only_current_ime: bool) -> Option<PickerItem> {
        let sel = self.ud(user).binding.selected_method_id.clone()?;
        let cur_subtype = self.current_input_method_subtype_locked(user);
        let mut items = self.switching_items(user, false);
        if only_current_ime {
            items.retain(|i| i.ime_id == sel);
        }
        if items.len() < 2 {
            return None;
        }
        let pos = items.iter().position(|i| i.ime_id == sel && i.subtype == cur_subtype);
        let next = match pos {
            Some(p) => items[(p + 1) % items.len()].clone(),
            None => items[0].clone(),
        };
        if next.ime_id == sel && next.subtype == cur_subtype {
            return None;
        }
        Some(next)
    }

    /// `IInputMethodPrivilegedOperations.switchToNextInputMethod(onlyCurrentIme)`.
    pub fn ime_switch_to_next_input_method(&mut self, token: ImeToken, only_current_ime: bool) -> Result<bool, ImeError> {
        let user = self.user_of_ime_token(token).ok_or(ImeError::InvalidImeToken)?;
        self.switch_to_next_input_method_locked(only_current_ime, user)
    }

    fn switch_to_next_input_method_locked(&mut self, only_current_ime: bool, user: UserId) -> Result<bool, ImeError> {
        match self.next_switch_target(user, only_current_ime) {
            Some(t) => {
                self.set_input_method_with_subtype_index(&t.ime_id, t.subtype_index, user)?;
                Ok(true)
            }
            None => Ok(false),
        }
    }

    /// `shouldOfferSwitchingToNextInputMethod`.
    pub fn ime_should_offer_switching_to_next_input_method(&mut self, token: ImeToken) -> Result<bool, ImeError> {
        let user = self.user_of_ime_token(token).ok_or(ImeError::InvalidImeToken)?;
        Ok(self.next_switch_target(user, false).is_some())
    }

    /// `switchToPreviousInputMethodLocked`.
    pub fn ime_switch_to_previous_input_method(&mut self, token: ImeToken) -> Result<bool, ImeError> {
        let user = self.user_of_ime_token(token).ok_or(ImeError::InvalidImeToken)?;
        let selected = self.ud(user).binding.selected_method_id.clone();
        let cur_subtype = self.ud(user).binding.current_subtype.clone();
        let last = self.ud(user).settings.subtype_history.first().cloned();
        let mut target: Option<(String, i32)> = None;
        if let Some((last_id, last_hash_str)) = last {
            if let Some(last_imi) = self.effective_method(user, &last_id) {
                let last_hash: i32 = last_hash_str.parse().unwrap_or(INVALID_SUBTYPE_HASHCODE);
                let cur_hash = cur_subtype.as_ref().map(|s| s.hash_code()).unwrap_or(NOT_A_SUBTYPE_INDEX);
                let same_ime = selected.as_deref() == Some(last_id.as_str());
                if !same_ime || last_hash != cur_hash {
                    target = Some((last_id.clone(), last_imi.subtype_index_from_hash(last_hash)));
                }
            }
        }
        if target.is_none() && !can_add_to_last_input_method(cur_subtype.as_ref()) {
            // Safety net: the most applicable enabled keyboard subtype of a system IME.
            let enabled = self.ud(user).settings.enabled.clone();
            for id in enabled {
                let Some(imi) = self.effective_method(user, &id) else { continue };
                if imi.is_system && !imi.subtypes.is_empty() {
                    if let Some(i) = imi.subtypes.iter().position(|s| s.mode.eq_ignore_ascii_case("keyboard") && !s.is_auxiliary) {
                        target = Some((id, i as i32));
                        break;
                    }
                }
            }
        }
        match target {
            Some((id, idx)) => {
                self.set_input_method_with_subtype_index(&id, idx, user)?;
                Ok(true)
            }
            None => Ok(false),
        }
    }

    /// `hasMultipleSubtypesForSwitcher(nonAuxOnly, userId)`.
    fn has_multiple_subtypes_for_switcher(&self, non_aux_only: bool, user: UserId) -> bool {
        let imes: Vec<InputMethodInfo> = self
            .ud(user)
            .settings
            .enabled
            .iter()
            .filter_map(|id| self.effective_method(user, id))
            .filter(|m| m.should_show_in_input_method_picker)
            .collect();
        let n = imes.len();
        if n > 2 {
            return true;
        }
        if n < 1 {
            return false;
        }
        let (mut non_aux, mut aux) = (0, 0);
        let mut non_aux_sub: Option<InputMethodSubtype> = None;
        let mut aux_sub: Option<InputMethodSubtype> = None;
        for imi in &imes {
            let subs = self.enabled_subtypes_of(user, imi, true);
            if subs.is_empty() {
                non_aux += 1;
            } else {
                for s in subs {
                    if !s.is_auxiliary {
                        non_aux += 1;
                        non_aux_sub = Some(s);
                    } else {
                        aux += 1;
                        aux_sub = Some(s);
                    }
                }
            }
        }
        if non_aux_only {
            non_aux > 1
        } else if non_aux > 1 || aux > 1 {
            true
        } else if non_aux == 1 && aux == 1 {
            if let (Some(n), Some(a)) = (non_aux_sub, aux_sub) {
                if (n.locale == a.locale || a.overrides_implicitly_enabled_subtype || n.overrides_implicitly_enabled_subtype)
                    && n.contains_extra_value_key(TAG_TRY_SUPPRESSING_IME_SWITCHER)
                {
                    return false;
                }
            }
            true
        } else {
            false
        }
    }

    /// `shouldShowImeSwitcherLocked(visibility, userId)`.
    pub(crate) fn should_show_ime_switcher(&self, vis: i32, user: UserId) -> bool {
        if self.picker.is_some() {
            return false;
        }
        let b = &self.ud(user).binding;
        if b.cur_id != b.selected_method_id {
            return false;
        }
        if vis & ime_vis::ACTIVE == 0 || vis & ime_vis::VISIBLE == 0 {
            return false;
        }
        self.has_multiple_subtypes_for_switcher(false, user)
    }

    /// `shouldShowImeSwitcherButtonForTest`.
    pub fn should_show_ime_switcher_button_for_test(&self) -> bool {
        self.should_show_ime_switcher(ime_vis::ACTIVE | ime_vis::VISIBLE, self.current_ime_user)
    }

    pub(crate) fn note_user_action(&mut self, _user: UserId) {
        // InputMethodSubtypeSwitchingController.onUserAction: only reorders the "next IME" cycle by
        // recency in Android; this port cycles in a fixed order (see docs).
    }

    // ------------------------------------------------------------------ picker

    fn can_show_input_method_picker(&self, client: ClientId, caller_uid: i32, user: UserId) -> bool {
        if self.ud(user).ime_binding_state.client == Some(client) {
            return true;
        }
        // The IME itself (its package belongs to the caller).
        match self.ud(user).binding.cur_id.as_deref().map(|id| id.split('/').next().unwrap_or("")) {
            Some(pkg) => self.env.package_belongs_to_uid(pkg, caller_uid),
            None => false,
        }
    }

    /// `showInputMethodPickerFromClient(client, auxiliarySubtypeMode)`; `caller_uid` is the binder's.
    /// Returns whether the picker was requested (ignored for a client that has no IME focus).
    pub fn show_input_method_picker_from_client(&mut self, client: ClientId, caller_uid: i32, aux_mode: i32) -> bool {
        let user = self.current_ime_user;
        if !self.can_show_input_method_picker(client, caller_uid, user) {
            return false;
        }
        let display = self
            .ud(user)
            .cur_client
            .and_then(|c| self.clients.get(&c))
            .map(|c| c.display)
            .unwrap_or(DEFAULT_DISPLAY);
        self.show_input_method_picker_locked(aux_mode, display, user);
        true
    }

    /// `showInputMethodPickerFromSystem(auxiliarySubtypeMode, displayId)`.
    pub fn show_input_method_picker_from_system(&mut self, aux_mode: i32, display: DisplayId) {
        let user = self.current_ime_user;
        self.show_input_method_picker_locked(aux_mode, display, user);
    }

    /// `onImeSwitchButtonClickFromSystem(displayId)` / `onImeSwitchButtonClickFromClient`: switch to the
    /// next IME/subtype when there are several non-auxiliary ones, otherwise show the picker.
    pub fn on_ime_switch_button_click(&mut self, display: DisplayId) -> Result<(), ImeError> {
        let user = self.current_ime_user;
        if self.has_multiple_subtypes_for_switcher(true, user) {
            self.switch_to_next_input_method_locked(false, user)?;
        } else {
            self.show_input_method_picker_from_system(picker_mode::INCLUDE_AUXILIARY_SUBTYPES, display);
        }
        Ok(())
    }

    /// `IInputMethodPrivilegedOperations.onImeSwitchButtonClickFromClient(displayId)`.
    pub fn ime_switch_button_click(&mut self, token: ImeToken, display: DisplayId) -> Result<(), ImeError> {
        self.user_of_ime_token(token).ok_or(ImeError::InvalidImeToken)?;
        self.on_ime_switch_button_click(display)
    }

    /// `showInputMethodPickerLocked`.
    fn show_input_method_picker_locked(&mut self, aux_mode: i32, display: DisplayId, user: UserId) {
        let show_aux = match aux_mode {
            picker_mode::AUTO => self.ud(user).computer.input_shown,
            picker_mode::INCLUDE_AUXILIARY_SUBTYPES => true,
            picker_mode::EXCLUDE_AUXILIARY_SUBTYPES => false,
            _ => return, // "Unknown subtype picker mode"
        };
        // No keyguard in Rubisco: auxiliary subtypes are allowed whenever requested.
        let items = self.switching_items(user, show_aux);
        if items.is_empty() {
            return;
        }
        let selected = self.ud(user).binding.selected_method_id.clone().unwrap_or_default();
        let hash = self.ud(user).settings.selected_subtype_hash;
        let mut idx = self
            .effective_method(user, &selected)
            .map(|i| i.subtype_index_from_hash(hash))
            .unwrap_or(NOT_A_SUBTYPE_INDEX);
        if idx == NOT_A_SUBTYPE_INDEX {
            if let (Some(cur), Some(imi)) = (self.current_input_method_subtype_locked(user), self.effective_method(user, &selected)) {
                idx = imi.subtype_index_from_hash(cur.hash_code());
            }
        }
        if let Some((d, _)) = self.picker {
            if d != display {
                self.push(Effect::HideInputMethodPicker { display: d });
            }
        }
        self.picker = Some((display, user));
        self.push(Effect::ShowInputMethodPicker { display, user, items, selected_ime: selected, selected_subtype_index: idx });
    }

    /// The user chose an item of the picker (`InputMethodMenuController`'s click handler).
    pub fn input_method_picker_item_selected(&mut self, ime_id: &str, subtype_index: i32) -> Result<(), ImeError> {
        let Some((display, user)) = self.picker.take() else { return Ok(()) };
        self.push(Effect::HideInputMethodPicker { display });
        self.set_input_method_with_subtype_index(ime_id, subtype_index, user)
    }

    /// The picker was dismissed without a choice.
    pub fn input_method_picker_dismissed(&mut self) {
        self.picker = None;
    }

    /// `InputMethodMenuController.hide(displayId, userId)`.
    pub(crate) fn hide_picker(&mut self, display: DisplayId) {
        if let Some((d, _)) = self.picker {
            if d == display {
                self.picker = None;
                self.push(Effect::HideInputMethodPicker { display });
            }
        }
    }

    /// `isInputMethodPickerShownForTest`.
    pub fn is_input_method_picker_shown_for_test(&self) -> bool {
        self.picker.is_some()
    }

    // ------------------------------------------------------------------ stylus handwriting: not supported

    /// `isStylusHandwritingAvailableAsUser(userId, connectionless)`: always `false` (the shell keyboard
    /// does not do stylus handwriting).
    pub fn is_stylus_handwriting_available_as_user(&self, _user: UserId, _connectionless: bool) -> bool {
        false
    }

    /// `startStylusHandwriting(client)`: nothing starts (Android also just returns when the IME does not
    /// support it). Returns `false` = not started.
    pub fn start_stylus_handwriting(&mut self, _client: ClientId) -> bool {
        false
    }

    /// `startConnectionlessStylusHandwriting(...)`: answers the callback with
    /// `CONNECTIONLESS_HANDWRITING_ERROR_UNSUPPORTED`.
    pub fn start_connectionless_stylus_handwriting(&mut self, callback: CallbackId) {
        self.push(Effect::ConnectionlessHandwritingError {
            callback,
            error_code: CONNECTIONLESS_HANDWRITING_ERROR_UNSUPPORTED,
        });
    }

    /// `prepareStylusHandwritingDelegation(...)`: no-op.
    pub fn prepare_stylus_handwriting_delegation(&mut self, _client: ClientId) {}

    /// `acceptStylusHandwritingDelegation(...)`: `false`.
    pub fn accept_stylus_handwriting_delegation(&mut self, _client: ClientId) -> bool {
        false
    }

    /// `acceptStylusHandwritingDelegationAsync(..., callback)`: `callback.onResult(false)`.
    pub fn accept_stylus_handwriting_delegation_async(&mut self, callback: CallbackId) {
        self.push(Effect::BooleanListenerResult { callback, value: false });
    }
}

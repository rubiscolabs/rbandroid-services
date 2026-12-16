//! IME list, subtypes, selection history, switching, picker, stylus stubs.
//! Reference: `InputMethodSettings`, `InputMethodManagerService.get*List`, `setInputMethodLocked`,
//! `switchTo{Next,Previous}InputMethodLocked`, `showInputMethodPickerLocked`.

use super::harness::*;
use crate::*;

const KB: &str = "com.rubisco.keyboard/.Ime";
const OTHER: &str = "com.example.ime/.Ime";

fn fr() -> InputMethodSubtype {
    InputMethodSubtype::keyboard("fr_FR")
}

fn voice() -> InputMethodSubtype {
    InputMethodSubtype { mode: "voice".into(), is_auxiliary: true, ..Default::default() }
}

/// Keyboard with en_US + fr_FR + an auxiliary voice subtype, and a second IME with no subtypes.
fn rich() -> ImeConfig {
    let mut cfg = ImeConfig::default();
    cfg.methods[0].subtypes.push(fr());
    cfg.methods[0].subtypes.push(voice());
    cfg.methods.push(InputMethodInfo::new("com.example.ime", ".Ime"));
    cfg
}

#[test]
fn subtype_hash_codes_match_java() {
    // Arrays.hashCode(new Object[]{locale, mode, extraValue, isAuxiliary, overrides[, isAsciiCapable]});
    // expected values computed with the Java algorithm (String.hashCode, Boolean 1231/1237).
    assert_eq!(InputMethodSubtype::keyboard("en_US").hash_code(), 38405219);
    assert_eq!(InputMethodSubtype::keyboard("fr_FR").hash_code(), 745725976);
    let not_ascii = InputMethodSubtype { is_ascii_capable: false, ..InputMethodSubtype::keyboard("en_US") };
    assert_eq!(not_ascii.hash_code(), 1802354156, "non-ASCII-capable subtypes keep the pre-isAsciiCapable hash");
    assert_eq!(voice().hash_code(), -1943950317);
    let extra = InputMethodSubtype {
        extra_value: "a=b,TrySuppressingImeSwitcher".into(),
        overrides_implicitly_enabled_subtype: true,
        ..InputMethodSubtype::keyboard("de_DE")
    };
    assert_eq!(extra.hash_code(), -1402184812);
    assert!(extra.contains_extra_value_key("TrySuppressingImeSwitcher"));
    assert!(extra.contains_extra_value_key("a"));
    assert!(!extra.contains_extra_value_key("b"));
    // an explicit subtypeId wins
    let with_id = InputMethodSubtype { subtype_id: 77, ..fr() };
    assert_eq!(with_id.hash_code(), 77);
}

#[test]
fn the_builtin_ime_is_the_shell_keyboard() {
    let kb = InputMethodInfo::rubisco_keyboard();
    assert_eq!(kb.id, KB);
    assert_eq!(kb.package_name, "com.rubisco.keyboard");
    assert_eq!(kb.service_name, "com.rubisco.keyboard.Ime");
    assert!(kb.is_system && !kb.is_aux_ime);
    assert_eq!(kb.subtypes.len(), 1);
    assert_eq!(InputMethodInfo::new("a.b", "a.b.Svc").id, "a.b/.Svc");
    assert_eq!(InputMethodInfo::new("a.b", "c.d.Svc").id, "a.b/c.d.Svc");
}

#[test]
fn ime_lists() {
    // getInputMethodList / getEnabledInputMethodList / getCurrentInputMethodInfoAsUser
    let mut t = T::new();
    let all = t.svc.get_input_method_list(0, 0);
    assert_eq!(all.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(), vec![KB]);
    assert_eq!(t.svc.get_enabled_input_method_list(0).len(), 1);
    assert_eq!(t.svc.get_current_input_method_info_as_user(0).unwrap().id, KB);
    // USER_CURRENT is accepted
    assert_eq!(t.svc.get_input_method_list(USER_CURRENT, 0).len(), 1);
    // unknown users see nothing
    assert!(t.svc.get_input_method_list(9, 0).is_empty());
    assert!(t.svc.get_enabled_input_method_list(9).is_empty());
}

#[test]
fn enabled_subtypes_explicit_implicit_and_none() {
    let mut t = T::with(rich());
    // nothing explicit: implicit = keyboard subtypes of the system locale (en_US) only
    let implicit = t.svc.get_enabled_input_method_subtype_list(Some(KB), true, 0);
    assert_eq!(implicit.len(), 1);
    assert_eq!(implicit[0].locale, "en_US");
    // allowsImplicitlyEnabledSubtypes == false: nothing enabled explicitly -> empty
    assert!(t.svc.get_enabled_input_method_subtype_list(Some(KB), false, 0).is_empty());
    // unknown or missing id -> empty (settings.getMethodMap().get(imiId) == null)
    assert!(t.svc.get_enabled_input_method_subtype_list(Some("x/.y"), true, 0).is_empty());
    assert!(t.svc.get_enabled_input_method_subtype_list(None, true, 0).is_empty());
    // explicit selection by hash, in declaration order
    t.env.borrow_mut().packages.insert("com.rubisco.keyboard".into(), 1000);
    let r = t.svc.set_explicitly_enabled_input_method_subtypes(KB, &[fr().hash_code(), voice().hash_code()], 0, 1000);
    assert_eq!(r, Ok(true));
    let en = t.svc.get_enabled_input_method_subtype_list(Some(KB), false, 0);
    assert_eq!(en, vec![fr(), voice()]);
    // setting the same list again changes nothing
    assert_eq!(t.svc.set_explicitly_enabled_input_method_subtypes(KB, &[fr().hash_code(), voice().hash_code()], 0, 1000), Ok(false));
}

#[test]
fn only_the_ime_owner_may_enable_its_subtypes() {
    let mut t = T::with(rich());
    t.env.borrow_mut().packages.insert("com.rubisco.keyboard".into(), 1000);
    let e = t.svc.set_explicitly_enabled_input_method_subtypes(KB, &[1], 0, 4242);
    assert!(matches!(e, Err(ImeError::Security(_))));
    let e = t.svc.set_explicitly_enabled_input_method_subtypes("", &[1], 0, 1000);
    assert!(matches!(e, Err(ImeError::Security(_))));
}

#[test]
fn additional_subtypes_are_added_by_the_owner_only() {
    // setAdditionalInputMethodSubtypes
    let mut t = T::new();
    t.env.borrow_mut().packages.insert("com.rubisco.keyboard".into(), 1000);
    let de = InputMethodSubtype::keyboard("de_DE");
    // someone else's uid: ignored
    assert!(!t.svc.set_additional_input_method_subtypes(KB, &[de.clone()], 0, 4242));
    assert_eq!(t.svc.get_current_input_method_info_as_user(0).unwrap().subtypes.len(), 1);
    // owner, with a duplicate entry (collapsed) and one that the IME already declares (not repeated)
    assert!(t.svc.set_additional_input_method_subtypes(KB, &[de.clone(), de.clone(), InputMethodSubtype::keyboard("en_US")], 0, 1000));
    assert!(idx!(t.fx(), Effect::InputMethodListUpdated { user: 0 }).is_some());
    let info = t.svc.get_current_input_method_info_as_user(0).unwrap();
    assert_eq!(info.subtypes.len(), 2);
    assert_eq!(info.subtypes[1], de);
    // unchanged -> no-op; empty list removes
    assert!(!t.svc.set_additional_input_method_subtypes(KB, &[de.clone(), InputMethodSubtype::keyboard("en_US")], 0, 1000));
    assert!(t.svc.set_additional_input_method_subtypes(KB, &[], 0, 1000));
    assert_eq!(t.svc.get_current_input_method_info_as_user(0).unwrap().subtypes.len(), 1);
    // empty id / unknown id
    assert!(!t.svc.set_additional_input_method_subtypes("", &[de.clone()], 0, 1000));
    assert!(!t.svc.set_additional_input_method_subtypes("x/.y", &[de], 0, 1000));
}

#[test]
fn current_subtype_defaults_to_the_system_locale_and_follows_the_selection() {
    let mut t = T::with(rich());
    let cur = t.svc.get_current_input_method_subtype(0).unwrap();
    assert_eq!(cur.locale, "en_US");
    t.svc.set_input_method(0, KB, Some(&fr())).unwrap();
    assert_eq!(t.svc.get_current_input_method_subtype(0), Some(fr()));
    // an IME without subtypes has no current subtype
    t.svc.set_input_method(0, OTHER, None).unwrap();
    assert_eq!(t.svc.get_current_input_method_subtype(0), None);
}

#[test]
fn last_input_method_subtype_follows_the_history() {
    // saveCurrentInputMethodAndSubtypeToHistory / getLastInputMethodSubtype
    let mut t = T::with(rich());
    assert_eq!(t.svc.get_last_input_method_subtype(0), None);
    t.svc.set_input_method(0, KB, Some(&fr())).unwrap();
    // the previous subtype (en_US, implicit at that time -> history stores the "current" one)
    t.svc.set_input_method(0, KB, Some(&InputMethodSubtype::keyboard("en_US"))).unwrap();
    assert_eq!(t.svc.get_last_input_method_subtype(0), Some(fr()));
}

#[test]
fn auxiliary_subtype_is_not_recorded_in_the_history() {
    // canAddToLastInputMethod
    let mut t = T::with(rich());
    t.svc.set_input_method(0, KB, Some(&voice())).unwrap();
    t.svc.set_input_method(0, KB, Some(&fr())).unwrap();
    assert_eq!(t.svc.get_last_input_method_subtype(0), None);
}

#[test]
fn switching_ime_remembers_the_previous_one() {
    let mut t = T::with(rich());
    t.client(1);
    t.open(Start::new(1, 100));
    t.fx();
    let ime = t.ime_token();
    t.svc.ime_set_input_method(ime, OTHER, None).unwrap();
    // previous IME/subtype: go back
    t.open(Start::new(1, 100).restart());
    let ime2 = t.ime_token();
    assert_eq!(t.svc.ime_switch_to_previous_input_method(ime2), Ok(true));
    assert_eq!(t.svc.selected_input_method_id(0).as_deref(), Some(KB));
}

#[test]
fn switch_to_previous_without_history_does_nothing() {
    let mut t = T::new();
    t.client(1);
    t.open(Start::new(1, 100));
    let ime = t.ime_token();
    assert_eq!(t.svc.ime_switch_to_previous_input_method(ime), Ok(false));
    assert_eq!(t.svc.ime_switch_to_previous_input_method(ImeToken(77)), Err(ImeError::InvalidImeToken));
}

#[test]
fn switch_to_next_cycles_through_imes_and_subtypes() {
    // items (id order): KB/en_US, KB/fr_FR (voice is auxiliary: excluded), OTHER
    let mut cfg = rich();
    cfg.methods[0].subtypes.truncate(2);
    let mut t = T::with(cfg);
    t.client(1);
    t.open(Start::new(1, 100));
    let ime = t.ime_token();
    t.env.borrow_mut().packages.insert("com.rubisco.keyboard".into(), 1000);
    t.svc.set_explicitly_enabled_input_method_subtypes(KB, &[InputMethodSubtype::keyboard("en_US").hash_code(), fr().hash_code()], 0, 1000).unwrap();
    assert_eq!(t.svc.ime_should_offer_switching_to_next_input_method(ime), Ok(true));
    // en_US -> fr_FR (same IME, subtype switch)
    assert_eq!(t.svc.ime_switch_to_next_input_method(ime, false), Ok(true));
    assert_eq!(t.svc.get_current_input_method_subtype(0), Some(fr()));
    assert_eq!(t.svc.selected_input_method_id(0).as_deref(), Some(KB));
    // onlyCurrentIme: fr_FR -> en_US
    assert_eq!(t.svc.ime_switch_to_next_input_method(ime, true), Ok(true));
    assert_eq!(t.svc.get_current_input_method_subtype(0).unwrap().locale, "en_US");
    // en_US -> fr_FR -> OTHER
    t.svc.ime_switch_to_next_input_method(ime, false).unwrap();
    assert_eq!(t.svc.ime_switch_to_next_input_method(ime, false), Ok(true));
    assert_eq!(t.svc.selected_input_method_id(0).as_deref(), Some(OTHER));
}

#[test]
fn switch_to_next_with_a_single_choice_is_refused() {
    let mut t = T::new();
    t.client(1);
    t.open(Start::new(1, 100));
    let ime = t.ime_token();
    assert_eq!(t.svc.ime_should_offer_switching_to_next_input_method(ime), Ok(false));
    assert_eq!(t.svc.ime_switch_to_next_input_method(ime, false), Ok(false));
}

// ---- picker ------------------------------------------------------------------------------------------

#[test]
fn picker_from_the_system_lists_the_enabled_choices() {
    let mut t = T::with(rich());
    t.svc.show_input_method_picker_from_system(picker_mode::EXCLUDE_AUXILIARY_SUBTYPES, 0);
    let fx = t.fx();
    let Some(Effect::ShowInputMethodPicker { display, user, items, selected_ime, selected_subtype_index }) =
        fx.iter().find(|e| matches!(e, Effect::ShowInputMethodPicker { .. }))
    else {
        panic!("{fx:?}")
    };
    assert_eq!((*display, *user), (0, 0));
    assert_eq!(selected_ime, KB);
    let ids: Vec<(&str, i32)> = items.iter().map(|i| (i.ime_id.as_str(), i.subtype_index)).collect();
    // sorted by IME id: OTHER (no subtypes) then KB with its implicit subtype (en_US only; voice excluded)
    assert_eq!(ids, vec![(OTHER, -1), (KB, 0)]);
    assert_eq!(*selected_subtype_index, 0);
    assert!(t.svc.is_input_method_picker_shown_for_test());
}

#[test]
fn picker_auto_mode_includes_auxiliary_subtypes_only_while_the_ime_is_shown() {
    // showInputMethodPickerLocked: SHOW_IM_PICKER_MODE_AUTO -> showAuxSubtypes = isInputShown
    let mut cfg = rich();
    cfg.methods.truncate(1);
    let mut t = T::with(cfg);
    t.env.borrow_mut().packages.insert("com.rubisco.keyboard".into(), 1000);
    t.svc.set_explicitly_enabled_input_method_subtypes(KB, &[fr().hash_code(), voice().hash_code()], 0, 1000).unwrap();
    t.svc.show_input_method_picker_from_system(picker_mode::AUTO, 0);
    let fx = t.fx();
    let n = |fx: &[Effect]| match fx.iter().find(|e| matches!(e, Effect::ShowInputMethodPicker { .. })) {
        Some(Effect::ShowInputMethodPicker { items, .. }) => items.len(),
        _ => 0,
    };
    assert_eq!(n(&fx), 1, "voice excluded while hidden");
    t.svc.input_method_picker_dismissed();

    t.client(1);
    t.open(Start::new(1, 100));
    t.svc.ime_requested_changed(Some(w(100)), true, None);
    t.fx();
    t.svc.show_input_method_picker_from_system(picker_mode::AUTO, 0);
    assert_eq!(n(&t.fx()), 2, "voice included while the keyboard is up");
}

#[test]
fn unknown_picker_mode_is_ignored() {
    let mut t = T::with(rich());
    t.svc.show_input_method_picker_from_system(99, 0);
    assert!(t.fx().is_empty());
    assert!(!t.svc.is_input_method_picker_shown_for_test());
}

#[test]
fn picking_an_item_selects_it_and_closes_the_picker() {
    let mut t = T::with(rich());
    t.svc.show_input_method_picker_from_system(picker_mode::INCLUDE_AUXILIARY_SUBTYPES, 0);
    t.fx();
    t.svc.input_method_picker_item_selected(OTHER, -1).unwrap();
    let fx = t.fx();
    assert!(idx!(fx, Effect::HideInputMethodPicker { display: 0 }).is_some());
    assert!(fx.iter().any(|e| matches!(e, Effect::InputMethodChanged { id } if id == OTHER)));
    assert!(!t.svc.is_input_method_picker_shown_for_test());
    // picking with no picker is a no-op
    assert_eq!(t.svc.input_method_picker_item_selected(KB, 0), Ok(()));
}

#[test]
fn picker_from_a_client_requires_ime_focus() {
    // canShowInputMethodPickerLocked
    let mut t = T::with(rich());
    t.client(1);
    t.client(2);
    t.open(Start::new(1, 100));
    t.fx();
    assert!(!t.svc.show_input_method_picker_from_client(c(2), uid_of(2), picker_mode::AUTO));
    assert!(t.fx().is_empty());
    assert!(t.svc.show_input_method_picker_from_client(c(1), uid_of(1), picker_mode::AUTO));
    assert!(idx!(t.fx(), Effect::ShowInputMethodPicker { .. }).is_some());
}

#[test]
fn the_keyboard_itself_may_ask_for_the_picker() {
    let mut t = T::with(rich());
    t.client(1);
    t.client(2);
    t.open(Start::new(1, 100));
    t.env.borrow_mut().packages.insert("com.rubisco.keyboard".into(), 1000);
    assert!(t.svc.show_input_method_picker_from_client(c(2), 1000, picker_mode::AUTO));
}

#[test]
fn picker_closes_when_the_client_is_unbound() {
    // unbindCurrentClientLocked -> mMenuController.hide
    let mut t = T::with(rich());
    t.client(1);
    t.open(Start::new(1, 100));
    t.svc.show_input_method_picker_from_system(picker_mode::INCLUDE_AUXILIARY_SUBTYPES, 0);
    t.fx();
    t.svc.window_focus_lost(w(100));
    assert!(idx!(t.fx(), Effect::HideInputMethodPicker { .. }).is_some());
    assert!(!t.svc.is_input_method_picker_shown_for_test());
}

#[test]
fn the_switch_button_switches_when_there_is_a_choice_else_opens_the_picker() {
    // onImeSwitchButtonClickLocked
    let mut t = T::with(rich());
    t.svc.on_ime_switch_button_click(0).unwrap();
    assert_eq!(t.svc.selected_input_method_id(0).as_deref(), Some(OTHER), "two non-aux choices: switch");

    let mut t = T::new();
    t.svc.on_ime_switch_button_click(0).unwrap();
    assert!(idx!(t.fx(), Effect::ShowInputMethodPicker { .. }).is_some(), "single choice: picker");
}

#[test]
fn switcher_is_hidden_while_the_picker_is_up() {
    let mut t = T::with(rich());
    t.client(1);
    t.open(Start::new(1, 100));
    let ime = t.ime_token();
    t.svc.ime_window_visible(ime, 600).unwrap();
    assert!(t.svc.should_show_ime_switcher_button_for_test());
    t.svc.show_input_method_picker_from_system(picker_mode::INCLUDE_AUXILIARY_SUBTYPES, 0);
    assert!(!t.svc.should_show_ime_switcher_button_for_test());
}

#[test]
fn single_ime_single_subtype_has_no_switcher() {
    let mut t = T::new();
    t.client(1);
    t.open(Start::new(1, 100));
    let ime = t.ime_token();
    t.svc.ime_window_visible(ime, 600).unwrap();
    assert!(!t.svc.should_show_ime_switcher_button_for_test());
}

#[test]
fn try_suppressing_ime_switcher_subtype_hides_the_button() {
    // hasMultipleSubtypesForSwitcher: one non-aux + one aux subtype, TAG_TRY_SUPPRESSING_IME_SWITCHER
    let mut cfg = ImeConfig::default();
    cfg.methods[0].subtypes = vec![
        InputMethodSubtype { extra_value: "TrySuppressingImeSwitcher".into(), ..InputMethodSubtype::keyboard("en_US") },
        InputMethodSubtype { locale: "en_US".into(), mode: "voice".into(), is_auxiliary: true, ..Default::default() },
    ];
    let mut t = T::with(cfg);
    t.env.borrow_mut().packages.insert("com.rubisco.keyboard".into(), 1000);
    let all: Vec<i32> = t.svc.get_input_method_list(0, 0)[0].subtypes.iter().map(|s| s.hash_code()).collect();
    t.svc.set_explicitly_enabled_input_method_subtypes(KB, &all, 0, 1000).unwrap();
    t.client(1);
    t.open(Start::new(1, 100));
    let ime = t.ime_token();
    t.svc.ime_window_visible(ime, 600).unwrap();
    assert!(!t.svc.should_show_ime_switcher_button_for_test());
}

// ---- stylus handwriting is not supported ---------------------------------------------------------------

#[test]
fn stylus_handwriting_is_safely_unsupported() {
    let mut t = T::new();
    t.client(1);
    assert!(!t.svc.is_stylus_handwriting_available_as_user(0, false));
    assert!(!t.svc.is_stylus_handwriting_available_as_user(0, true));
    assert!(!t.svc.start_stylus_handwriting(c(1)));
    t.svc.prepare_stylus_handwriting_delegation(c(1));
    assert!(!t.svc.accept_stylus_handwriting_delegation(c(1)));
    t.svc.accept_stylus_handwriting_delegation_async(CallbackId(5));
    t.svc.start_connectionless_stylus_handwriting(CallbackId(6));
    let fx = t.fx();
    assert_eq!(
        fx,
        vec![
            Effect::BooleanListenerResult { callback: CallbackId(5), value: false },
            Effect::ConnectionlessHandwritingError { callback: CallbackId(6), error_code: CONNECTIONLESS_HANDWRITING_ERROR_UNSUPPORTED },
        ]
    );
}

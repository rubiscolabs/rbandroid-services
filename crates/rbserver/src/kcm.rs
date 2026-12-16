//! Key character maps (`.kcm`): the parser of `KeyCharacterMap::Parser` (frameworks/native libs/input/KeyCharacterMap.cpp) and the
//! `KeyCharacterMap::writeToParcel` form that the Java `KeyCharacterMap`/`InputDevice` parcels carry, so that
//! `IInputManager.getInputDevice` can hand an app the real `Virtual.kcm` / `Generic.kcm` of the image.

use std::collections::BTreeMap;

use rbbinder::Parcel;

use crate::kcm_data::KEYCODES;

pub const TYPE_FULL: i32 = 4;

#[derive(Clone, Debug, Default, PartialEq)]
struct Behavior {
    meta_state: i32,
    character: u16,
    fallback_key_code: i32,
    replacement_key_code: i32,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Key {
    label: u16,
    number: u16,
    behaviors: Vec<Behavior>, // in the order the parcel carries them (the C++ list is push_front'ed)
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct KeyCharacterMap {
    pub load_file_name: String,
    pub kind: i32,
    keys: BTreeMap<i32, Key>,
    by_scan_code: BTreeMap<i32, i32>,
    by_usage_code: BTreeMap<i32, i32>,
}

const MODIFIERS: &[(&str, i32)] = &[
    ("shift", 0x1),
    ("lshift", 0x40),
    ("rshift", 0x80),
    ("alt", 0x2),
    ("lalt", 0x10),
    ("ralt", 0x20),
    ("ctrl", 0x1000),
    ("lctrl", 0x2000),
    ("rctrl", 0x4000),
    ("meta", 0x10000),
    ("lmeta", 0x20000),
    ("rmeta", 0x40000),
    ("sym", 0x4),
    ("fn", 0x8),
    ("capslock", 0x100000),
    ("numlock", 0x200000),
    ("scrolllock", 0x400000),
];

fn key_code(label: &str) -> Option<i32> {
    KEYCODES.iter().find(|(n, _)| *n == label).map(|(_, v)| *v)
}

fn modifier(token: &str) -> Option<i32> {
    if token == "base" {
        return Some(0);
    }
    let mut combined = 0;
    for part in token.split('+') {
        let m = MODIFIERS.iter().find(|(l, _)| *l == part)?.1;
        if combined & m != 0 {
            return None;
        }
        combined |= m;
    }
    Some(combined)
}

/// `'x'`, `'\n'`, `'ç'` at the start of `s`: (character, rest).
fn literal(s: &str) -> Option<(u16, &str)> {
    let b = s.as_bytes();
    if b.first() != Some(&b'\'') {
        return None;
    }
    let (ch, mut i): (u16, usize) = match b.get(1)? {
        b'\\' => match b.get(2)? {
            b'n' => (b'\n' as u16, 3),
            b't' => (b'\t' as u16, 3),
            b'\\' => (b'\\' as u16, 3),
            b'\'' => (b'\'' as u16, 3),
            b'"' => (b'"' as u16, 3),
            b'u' => {
                let hex = s.get(3..7)?;
                (u16::from_str_radix(hex, 16).ok()?, 7)
            }
            _ => return None,
        },
        c if (32..=126).contains(c) && *c != b'\'' => (*c as u16, 2),
        _ => return None,
    };
    if b.get(i) != Some(&b'\'') {
        return None;
    }
    i += 1;
    Some((ch, &s[i..]))
}

impl KeyCharacterMap {
    /// Parse the text of a `.kcm` file (`load_file_name` is what the parcel reports as the file it came from).
    pub fn parse(text: &str, load_file_name: &str) -> Result<KeyCharacterMap, String> {
        let mut map = KeyCharacterMap { load_file_name: load_file_name.to_string(), ..Default::default() };
        let mut current: Option<i32> = None;
        for (no, raw) in text.lines().enumerate() {
            let at = |m: &str| format!("{load_file_name}:{}: {m}", no + 1);
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            match current {
                None => {
                    let mut w = line.split_whitespace();
                    match w.next() {
                        Some("type") => {
                            map.kind = match w.next() {
                                Some("NUMERIC") => 1,
                                Some("PREDICTIVE") => 2,
                                Some("ALPHA") => 3,
                                Some("FULL") => 4,
                                Some("SPECIAL_FUNCTION") => 5,
                                Some("OVERLAY") => 6,
                                other => return Err(at(&format!("keyboard type {other:?}"))),
                            }
                        }
                        Some("map") => {
                            if w.next() != Some("key") {
                                return Err(at("expected 'key' after 'map'"));
                            }
                            let mut t = w.next().ok_or_else(|| at("map key needs a code"))?;
                            let usage = t == "usage";
                            if usage {
                                t = w.next().ok_or_else(|| at("map key usage needs a code"))?;
                            }
                            let code = if let Some(h) = t.strip_prefix("0x") { i32::from_str_radix(h, 16) } else { t.parse() }.map_err(|_| at("bad key number"))?;
                            let kc = key_code(w.next().ok_or_else(|| at("map key needs a key code label"))?).ok_or_else(|| at("unknown key code label"))?;
                            if usage { &mut map.by_usage_code } else { &mut map.by_scan_code }.insert(code, kc);
                        }
                        Some("key") => {
                            let kc = key_code(w.next().ok_or_else(|| at("key needs a label"))?).ok_or_else(|| at("unknown key code label"))?;
                            if w.next() != Some("{") {
                                return Err(at("expected '{'"));
                            }
                            if map.keys.contains_key(&kc) {
                                return Err(at("duplicate key"));
                            }
                            map.keys.insert(kc, Key::default());
                            current = Some(kc);
                        }
                        other => return Err(at(&format!("expected keyword, got {other:?}"))),
                    }
                }
                Some(kc) => {
                    if line == "}" || line.starts_with("} ") || line.starts_with("}#") {
                        let key = map.keys.get_mut(&kc).unwrap();
                        if key.number == 0 {
                            let (mut digit, mut symbol) = (0u16, 0u16);
                            for b in &key.behaviors {
                                let ch = b.character;
                                if ch != 0 {
                                    if (b'0' as u16..=b'9' as u16).contains(&ch) {
                                        digit = ch;
                                    } else if "()#*-+,.':;/".chars().any(|c| c as u16 == ch) {
                                        symbol = ch;
                                    }
                                }
                            }
                            key.number = if digit != 0 { digit } else { symbol };
                        }
                        current = None;
                        continue;
                    }
                    let (props, rest) = line.split_once(':').ok_or_else(|| at("expected ':' after the property names"))?;
                    // a property is a label / number / modifier combination
                    let mut kinds: Vec<(&str, Option<i32>)> = Vec::new();
                    for p in props.split(|c: char| c == ',' || c.is_whitespace()).filter(|s| !s.is_empty()) {
                        match p {
                            "label" => kinds.push(("label", None)),
                            "number" => kinds.push(("number", None)),
                            m => kinds.push(("meta", Some(modifier(m).ok_or_else(|| at(&format!("expected a property name or modifier, got '{m}'")))?))),
                        }
                    }
                    let mut b = Behavior { fallback_key_code: 0, replacement_key_code: 0, ..Default::default() };
                    let mut s = rest.trim_start();
                    while !s.is_empty() && !s.starts_with('#') {
                        if s.starts_with('\'') {
                            let (ch, r) = literal(s).ok_or_else(|| at("malformed character literal"))?;
                            if ch == 0 {
                                return Err(at("invalid character literal"));
                            }
                            b.character = ch;
                            s = r.trim_start();
                        } else {
                            let (tok, r) = s.split_once(char::is_whitespace).unwrap_or((s, ""));
                            let r = r.trim_start();
                            match tok {
                                "none" => s = r,
                                "fallback" | "replace" => {
                                    let (lab, r2) = r.split_once(char::is_whitespace).unwrap_or((r, ""));
                                    let kc2 = key_code(lab).ok_or_else(|| at(&format!("invalid key code label '{lab}'")))?;
                                    if tok == "fallback" { b.fallback_key_code = kc2 } else { b.replacement_key_code = kc2 }
                                    s = r2.trim_start();
                                }
                                _ => return Err(at("expected a key behavior after ':'")),
                            }
                        }
                    }
                    let key = map.keys.get_mut(&kc).unwrap();
                    for (kind, meta) in kinds {
                        match kind {
                            "label" => key.label = b.character,
                            "number" => key.number = b.character,
                            _ => {
                                let m = meta.unwrap();
                                if key.behaviors.iter().any(|x| x.meta_state == m) {
                                    return Err(at("duplicate key behavior for modifier"));
                                }
                                key.behaviors.insert(0, Behavior { meta_state: m, ..b.clone() });
                            }
                        }
                    }
                }
            }
        }
        if current.is_some() {
            return Err(format!("{load_file_name}: unterminated key description"));
        }
        if map.kind == 0 {
            return Err(format!("{load_file_name}: missing keyboard type"));
        }
        Ok(map)
    }

    pub fn load(path: &std::path::Path, as_name: &str) -> Result<KeyCharacterMap, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        KeyCharacterMap::parse(&text, as_name)
    }

    /// `KeyCharacterMap::writeToParcel`.
    pub fn write_native(&self, p: &mut Parcel) {
        p.write_string8(Some(&self.load_file_name));
        p.write_i32(self.kind);
        p.write_bool(false); // mLayoutOverlayApplied
        p.write_i32(self.keys.len() as i32);
        for (code, key) in &self.keys {
            p.write_i32(*code);
            p.write_i32(key.label as i32);
            p.write_i32(key.number as i32);
            for b in &key.behaviors {
                p.write_i32(1);
                p.write_i32(b.meta_state);
                p.write_i32(b.character as i32);
                p.write_i32(b.fallback_key_code);
                p.write_i32(b.replacement_key_code);
            }
            p.write_i32(0);
        }
        p.write_i32(0); // mKeyRemapping
        p.write_i32(self.by_scan_code.len() as i32);
        for (a, b) in &self.by_scan_code {
            p.write_i32(*a);
            p.write_i32(*b);
        }
        p.write_i32(self.by_usage_code.len() as i32);
        for (a, b) in &self.by_usage_code {
            p.write_i32(*a);
            p.write_i32(*b);
        }
    }

    pub fn key_count(&self) -> usize {
        self.keys.len()
    }
}

/// The Java `KeyCharacterMap` parcel (`nativeWriteToParcel`): the device id, then `false` for a device with no map or `true` + the map.
pub fn write_java(p: &mut Parcel, device_id: i32, map: Option<&KeyCharacterMap>) {
    p.write_i32(device_id);
    match map {
        None => p.write_bool(false),
        Some(m) => {
            p.write_bool(true);
            m.write_native(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "type FULL\n# c\nkey A {\n    label:   'A'\n    base:    'a'\n    shift, capslock: 'A'\n    shift+capslock: 'a'\n}\nkey 1 {\n    label: '1'\n    base: '1'\n    shift: '!'\n    alt: fallback NUMPAD_1\n}\nmap key 2 B\n";

    #[test]
    fn parses_behaviors_in_cpp_order() {
        let m = KeyCharacterMap::parse(SAMPLE, "x.kcm").unwrap();
        assert_eq!(m.kind, TYPE_FULL);
        let a = &m.keys[&29];
        assert_eq!((a.label, a.number), ('A' as u16, 0));
        // push_front: the last parsed behavior comes first
        assert_eq!(a.behaviors.iter().map(|b| b.meta_state).collect::<Vec<_>>(), vec![0x100001, 0x100000, 0x1, 0x0]);
        let one = &m.keys[&8];
        assert_eq!(one.number, '1' as u16);
        assert_eq!(one.behaviors[0].fallback_key_code, key_code("NUMPAD_1").unwrap());
        assert_eq!(m.by_scan_code[&2], key_code("B").unwrap());
    }

    #[test]
    fn real_virtual_kcm_parses() {
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../android/rootfs/system/usr/keychars/Virtual.kcm");
        if !p.exists() {
            return;
        }
        let m = KeyCharacterMap::load(&p, "/system/usr/keychars/Virtual.kcm").unwrap();
        assert!(m.key_count() > 100, "{}", m.key_count());
    }
}

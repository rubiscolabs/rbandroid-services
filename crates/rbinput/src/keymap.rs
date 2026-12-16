//! Linux evdev key codes (what `wl_keyboard.key` and libinput give) to Android `AKEYCODE_*`, after Android's `Generic.kl`, plus the
//! US-layout character table used to type text that arrives as characters (an input method's commit, `input text`).
//!
//! The mapping is by *position* (the physical key): the layout of the compositor's keymap is ignored and Android's own key character map
//! turns key code + meta state into characters, as on a USB keyboard.

/// `AKEYCODE_*` of an evdev code, `None` for keys Android has no code for (`AKEYCODE_UNKNOWN` is 0).
pub fn evdev_to_android(code: u32) -> Option<i32> {
    Some(match code {
        1 => 111,                                              // ESC -> ESCAPE
        2..=10 => 8 + (code as i32 - 2),                       // 1..9 -> KEYCODE_1..9
        11 => 7,                                               // 0
        12 => 69,                                              // MINUS
        13 => 70,                                              // EQUALS
        14 => 67,                                              // BACKSPACE -> DEL
        15 => 61,                                              // TAB
        16 => 45, 17 => 51, 18 => 33, 19 => 46, 20 => 48, 21 => 53, 22 => 49, 23 => 37, 24 => 43, 25 => 44, // QWERTYUIOP
        26 => 71,                                              // LEFTBRACE
        27 => 72,                                              // RIGHTBRACE
        28 => 66,                                              // ENTER
        29 => 113,                                             // LEFTCTRL
        30 => 29, 31 => 47, 32 => 32, 33 => 34, 34 => 35, 35 => 36, 36 => 38, 37 => 39, 38 => 40, // ASDFGHJKL
        39 => 74,                                              // SEMICOLON
        40 => 75,                                              // APOSTROPHE
        41 => 68,                                              // GRAVE
        42 => 59,                                              // LEFTSHIFT
        43 => 73,                                              // BACKSLASH
        44 => 54, 45 => 52, 46 => 31, 47 => 50, 48 => 30, 49 => 42, 50 => 41, // ZXCVBNM
        51 => 55,                                              // COMMA
        52 => 56,                                              // DOT -> PERIOD
        53 => 76,                                              // SLASH
        54 => 60,                                              // RIGHTSHIFT
        55 => 155,                                             // KPASTERISK
        56 => 57,                                              // LEFTALT
        57 => 62,                                              // SPACE
        58 => 115,                                             // CAPSLOCK
        59..=68 => 131 + (code as i32 - 59),                   // F1..F10
        69 => 143,                                             // NUMLOCK
        70 => 116,                                             // SCROLLLOCK
        71 => 151, 72 => 152, 73 => 153,                       // KP7 KP8 KP9
        74 => 156,                                             // KPMINUS
        75 => 148, 76 => 149, 77 => 150,                       // KP4 KP5 KP6
        78 => 157,                                             // KPPLUS
        79 => 145, 80 => 146, 81 => 147,                       // KP1 KP2 KP3
        82 => 144,                                             // KP0
        83 => 158,                                             // KPDOT
        86 => 73,                                              // 102ND (extra <> key) -> BACKSLASH
        87 => 141,                                             // F11
        88 => 142,                                             // F12
        96 => 160,                                             // KPENTER
        97 => 114,                                             // RIGHTCTRL
        98 => 154,                                             // KPSLASH
        99 => 120,                                             // SYSRQ
        100 => 58,                                             // RIGHTALT
        102 => 122,                                            // HOME -> MOVE_HOME
        103 => 19,                                             // UP -> DPAD_UP
        104 => 92,                                             // PAGEUP
        105 => 21,                                             // LEFT -> DPAD_LEFT
        106 => 22,                                             // RIGHT -> DPAD_RIGHT
        107 => 123,                                            // END -> MOVE_END
        108 => 20,                                             // DOWN -> DPAD_DOWN
        109 => 93,                                             // PAGEDOWN
        110 => 124,                                            // INSERT
        111 => 112,                                            // DELETE -> FORWARD_DEL
        113 => 164,                                            // MUTE -> VOLUME_MUTE
        114 => 25,                                             // VOLUMEDOWN
        115 => 24,                                             // VOLUMEUP
        119 => 121,                                            // PAUSE -> BREAK
        125 => 117,                                            // LEFTMETA
        126 => 118,                                            // RIGHTMETA
        127 | 139 => 82,                                       // COMPOSE / MENU
        158 => 4,                                              // BACK
        172 => 3,                                              // HOMEPAGE -> HOME
        217 => 84,                                             // SEARCH
        _ => return None,
    })
}

/// A key and whether Shift is needed to type `c` on a US keyboard (`AKEYCODE`, shift).
pub fn ascii_key(c: char) -> Option<(i32, bool)> {
    let letter = |l: char| 29 + (l as i32 - 'a' as i32); // KEYCODE_A = 29 .. Z = 54 (alphabetic order)
    Some(match c {
        'a'..='z' => (letter(c), false),
        'A'..='Z' => (letter(c.to_ascii_lowercase()), true),
        '0' => (7, false),
        '1'..='9' => (8 + (c as i32 - '1' as i32), false),
        ' ' => (62, false),
        '\n' => (66, false),
        '\t' => (61, false),
        '-' => (69, false),
        '_' => (69, true),
        '=' => (70, false),
        '+' => (70, true),
        '[' => (71, false),
        '{' => (71, true),
        ']' => (72, false),
        '}' => (72, true),
        '\\' => (73, false),
        '|' => (73, true),
        ';' => (74, false),
        ':' => (74, true),
        '\'' => (75, false),
        '"' => (75, true),
        '`' => (68, false),
        '~' => (68, true),
        ',' => (55, false),
        '<' => (55, true),
        '.' => (56, false),
        '>' => (56, true),
        '/' => (76, false),
        '?' => (76, true),
        '!' => (8, true),
        '@' => (9, true),
        '#' => (10, true),
        '$' => (11, true),
        '%' => (12, true),
        '^' => (13, true),
        '&' => (14, true),
        '*' => (15, true),
        '(' => (16, true),
        ')' => (7, true),
        _ => return None,
    })
}

/// Linux `BTN_*` of a mouse button to `AMOTION_EVENT_BUTTON_*`.
pub fn evdev_button_to_android(btn: u32) -> Option<i32> {
    Some(match btn {
        0x110 => 1,  // LEFT -> PRIMARY
        0x111 => 2,  // RIGHT -> SECONDARY
        0x112 => 4,  // MIDDLE -> TERTIARY
        0x113 => 8,  // SIDE -> BACK
        0x114 => 16, // EXTRA -> FORWARD
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_digits_and_navigation() {
        assert_eq!(evdev_to_android(30), Some(29)); // KEY_A -> AKEYCODE_A
        assert_eq!(evdev_to_android(44), Some(54)); // KEY_Z
        assert_eq!(evdev_to_android(2), Some(8)); // KEY_1
        assert_eq!(evdev_to_android(11), Some(7)); // KEY_0
        assert_eq!(evdev_to_android(28), Some(66)); // ENTER
        assert_eq!(evdev_to_android(14), Some(67)); // BACKSPACE
        assert_eq!(evdev_to_android(103), Some(19)); // UP
        assert_eq!(evdev_to_android(158), Some(4)); // BACK
        assert_eq!(evdev_to_android(9999), None);
    }

    #[test]
    fn every_ascii_letter_agrees_with_the_evdev_table() {
        // qwerty row of evdev codes 16..=25 and the home / bottom rows
        let rows: [(&str, u32); 3] = [("qwertyuiop", 16), ("asdfghjkl", 30), ("zxcvbnm", 44)];
        for (row, base) in rows {
            for (i, c) in row.chars().enumerate() {
                assert_eq!(evdev_to_android(base + i as u32), ascii_key(c).map(|k| k.0), "{c}");
            }
        }
        assert_eq!(ascii_key('A'), Some((29, true)));
        assert_eq!(ascii_key('é'), None);
    }

    #[test]
    fn buttons() {
        assert_eq!(evdev_button_to_android(0x110), Some(1));
        assert_eq!(evdev_button_to_android(0x111), Some(2));
        assert_eq!(evdev_button_to_android(0x1), None);
    }
}

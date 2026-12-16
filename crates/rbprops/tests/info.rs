//! property_info serializer/parser: golden bytes from the real AOSP code, lookups, fuzz.

mod common;
use common::Rng;
use rbprops::info::*;

fn words(b: &[u8]) -> Vec<u32> {
    b.chunks(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect()
}

/// Output of AOSP's own `BuildTrie` (system/core/property_service/libpropertyinfoserializer,
/// android16-qpr2-release, compiled on the host by tests/cref/build.sh: `cref_pi build`) for
/// the three lines below. Layout, read with property_info_parser.h:
/// header {1, 1, size=380, contexts=24, types=128, root=160}; contexts table at 24 (4 entries
/// sorted), types table at 128 (string, int, ""), root TrieNodeInternal at 160, ...
const GOLDEN_INPUT: &str = "ro.build.fingerprint u:object_r:fp:s0 exact string\nro.build. u:object_r:build:s0\nro.zygote u:object_r:z:s0 prefix int\n";
const GOLDEN: [u32; 95] = [
    1, 1, 380, 24, 128, 160, 4, 44, 64, 92, 112, 1651456629, 1952671082, 1647997535, 1684826485, 3175226, 1651456629,
    1952671082, 1681551967, 1969317477, 1885303916, 980447090, 12403, 1651456629, 1952671082, 1715106399, 812857968, 0,
    1651456629, 1952671082, 2050650719, 3175226, 3, 144, 148, 152, 0, 7630441, 1769108595, 26478, 188, 1, 212, 0, 212, 0,
    212, 204, 4, 1, 2, 1953460082, 0, 216, 244, 1, 292, 1, 264, 0, 292, 260, 2, 4294967295, 4294967295, 28530, 268, 284, 6,
    3, 1, 1869052282, 25972, 296, 324, 0, 380, 0, 348, 1, 348, 340, 5, 0, 4294967295, 1818850658, 100, 352, 368, 11, 2, 2,
    1735289190, 1919971941, 7630441,
];

#[test]
fn golden_bytes_equal_aosp_serializer() {
    let (entries, errors) = parse_property_info_file(GOLDEN_INPUT, true);
    assert!(errors.is_empty());
    assert_eq!(entries.len(), 3);
    let bytes = build_trie(&entries, DEFAULT_CONTEXT, DEFAULT_TYPE).unwrap();
    assert_eq!(words(&bytes), GOLDEN.to_vec());
    // and it parses back
    let area = PropertyInfoArea::parse(&bytes).unwrap();
    assert_eq!(area.contexts(), vec!["u:object_r:build:s0", "u:object_r:default_prop:s0", "u:object_r:fp:s0", "u:object_r:z:s0"]);
    assert_eq!(area.num_types(), Some(3));
    assert_eq!(area.type_(0), Some("")); // "" sorts first
    assert_eq!(area.get("ro.build.fingerprint"), (Some("u:object_r:fp:s0"), Some("string")));
    assert_eq!(area.get("ro.build.x"), (Some("u:object_r:build:s0"), Some("string")));
    assert_eq!(area.get("ro.zygote.x"), (Some("u:object_r:z:s0"), Some("int")));
    assert_eq!(area.get("whatever"), (Some("u:object_r:default_prop:s0"), Some("string")));
}

#[test]
fn empty_list_is_one_default_context() {
    let bytes = build_trie(&[], DEFAULT_CONTEXT, DEFAULT_TYPE).unwrap();
    let a = PropertyInfoArea::parse(&bytes).unwrap();
    assert_eq!(a.contexts(), vec![DEFAULT_CONTEXT.to_string()]);
    assert_eq!(a.get("anything.at.all"), (Some(DEFAULT_CONTEXT), Some("string")));
    assert_eq!(bytes.len() % 4, 0);
}

#[test]
fn lookups_equal_aosp_parser() {
    // tests/cref/lookups.expected is the output of AOSP's PropertyInfoArea::GetPropertyInfo
    // (cref_pi lookup) on the trie built from contexts.txt.
    let text = include_str!("cref/contexts.txt");
    let (entries, errors) = parse_property_info_file(text, true);
    assert_eq!(errors.len(), 2, "{errors:?}");
    assert_eq!(entries.len(), 20);
    let area = PropertyInfoArea::parse(&build_trie(&entries, DEFAULT_CONTEXT, DEFAULT_TYPE).unwrap()).unwrap();
    let mut n = 0;
    for line in include_str!("cref/lookups.expected").lines() {
        let mut it = line.split(' ');
        let (name, ctx, ty) = (it.next().unwrap(), it.next().unwrap(), it.next().unwrap());
        let mut ty = ty.to_string();
        for rest in it {
            ty.push(' ');
            ty.push_str(rest);
        }
        let (c, t) = area.get(name);
        assert_eq!((c.unwrap_or("(null)"), t.unwrap_or("(null)")), (ctx, ty.as_str()), "{name}");
        n += 1;
    }
    assert_eq!(n, 35);
}

#[test]
fn parse_file_rules() {
    let (e, errs) = parse_property_info_file(
        "# c\n\n  a.b u:x:y:s0 exact int  \nc. u:x:z:s0\nd u:x:w:s0 prefix enum a b\nbad\nx u:c bogus\nx u:c exact weirdtype\ny u:c exact enum\n",
        true,
    );
    assert_eq!(e.len(), 3);
    assert_eq!(e[0], PropertyInfoEntry::exact("a.b", "u:x:y:s0", "int"));
    assert_eq!(e[1], PropertyInfoEntry::prefix("c.", "u:x:z:s0", ""));
    assert_eq!(e[2], PropertyInfoEntry::prefix("d", "u:x:w:s0", "enum a b"));
    assert_eq!(errs.len(), 4, "{errs:?}");
    // old files without match operation are fine when not required
    let (e, errs) = parse_property_info_file("x u:c bogus", false);
    assert!(errs.is_empty() && e.len() == 1 && !e[0].exact, "unknown match operation is a prefix match in old files: {errs:?}");
    let (e, errs) = parse_property_info_file("x u:c", false);
    assert!(errs.is_empty() && e.len() == 1);
}

#[test]
fn duplicates_are_errors() {
    let dup = |a: PropertyInfoEntry, b: PropertyInfoEntry| build_trie(&[a, b], DEFAULT_CONTEXT, DEFAULT_TYPE);
    assert!(dup(PropertyInfoEntry::exact("a.b", "c", ""), PropertyInfoEntry::exact("a.b", "d", "")).is_err());
    assert!(dup(PropertyInfoEntry::prefix("a.b", "c", ""), PropertyInfoEntry::prefix("a.b", "d", "")).is_err());
    assert!(dup(PropertyInfoEntry::prefix("a.", "c", ""), PropertyInfoEntry::prefix("a.", "d", "")).is_err());
    // an exact and a prefix of the same name coexist
    assert!(dup(PropertyInfoEntry::exact("a.b", "c", ""), PropertyInfoEntry::prefix("a.b", "d", "")).is_ok());
    assert!(build_trie(&[PropertyInfoEntry::exact("", "c", "")], DEFAULT_CONTEXT, DEFAULT_TYPE).is_err());
}

#[test]
fn exact_beats_prefix_prefix_longest_first() {
    let entries = [
        PropertyInfoEntry::prefix("persist.", "u:p", ""),
        PropertyInfoEntry::prefix("persist.sys.", "u:ps", ""),
        PropertyInfoEntry::prefix("persist.sys.tz", "u:tz", ""),
        PropertyInfoEntry::exact("persist.sys.tz", "u:tzx", "int"),
    ];
    let a = PropertyInfoArea::parse(&build_trie(&entries, DEFAULT_CONTEXT, DEFAULT_TYPE).unwrap()).unwrap();
    assert_eq!(a.get("persist.other").0, Some("u:p"));
    assert_eq!(a.get("persist.sys.x").0, Some("u:ps"));
    assert_eq!(a.get("persist.sys.tzone").0, Some("u:tz"));
    assert_eq!(a.get("persist.sys.tz"), (Some("u:tzx"), Some("int")));
}

#[test]
fn parser_survives_garbage() {
    let (entries, _) = parse_property_info_file(include_str!("cref/contexts.txt"), true);
    let good = build_trie(&entries, DEFAULT_CONTEXT, DEFAULT_TYPE).unwrap();
    let mut rng = Rng(0x1234_5678_9abc_def1);
    let names = ["ro.build.id", "persist.sys.x", "a", "a.b.c.d", "ro.boot.serialno", "x..y", ""];
    for round in 0..3000 {
        let mut b = good.clone();
        match round % 4 {
            0 => {
                for _ in 0..1 + rng.below(8) {
                    let i = rng.below(b.len());
                    b[i] = rng.next() as u8;
                }
            }
            1 => {
                // corrupt a whole word with an extreme value, keeping size consistent
                let i = rng.below(b.len() / 4) * 4;
                let v = [0u32, 1, 0xffff_ffff, 0x7fff_ffff, b.len() as u32][rng.below(5)];
                b[i..i + 4].copy_from_slice(&v.to_le_bytes());
            }
            2 => {
                let n = rng.below(b.len());
                b.truncate(n);
            }
            _ => {
                b = (0..rng.below(600)).map(|_| rng.next() as u8).collect();
            }
        }
        // size field must match for parse(); fix it up half of the time so the walkers get exercised
        if b.len() >= 12 && round % 2 == 0 {
            let l = b.len() as u32;
            b[8..12].copy_from_slice(&l.to_le_bytes());
        }
        if let Ok(a) = PropertyInfoArea::parse(&b) {
            for n in names {
                let _ = a.get(n);
                let _ = a.get_indexes(n);
            }
            let _ = a.contexts();
        }
    }
}

#[test]
fn random_context_files_never_panic() {
    let mut rng = Rng(42);
    let toks = ["ro.", "a.b", "exact", "prefix", "string", "enum", "int", "u:object_r:x:s0", "#", " ", "\t", "\n", "é", "..", "x", "bool"];
    for _ in 0..2000 {
        let s: String = (0..rng.below(40)).map(|_| toks[rng.below(toks.len())]).collect::<Vec<_>>().join(if rng.below(2) == 0 { " " } else { "" });
        let (entries, _) = parse_property_info_file(&s, rng.below(2) == 0);
        if let Ok(bytes) = build_trie(&entries, DEFAULT_CONTEXT, DEFAULT_TYPE) {
            let a = PropertyInfoArea::parse(&bytes).unwrap();
            for e in &entries {
                let _ = a.get(&e.name);
            }
        }
    }
}

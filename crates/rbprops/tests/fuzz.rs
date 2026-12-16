//! Fuzz-ish tests (deterministic PRNG): hostile area files, build.prop text, command lines.

mod common;
use common::*;
use rbprops::area::{AreaMap, PA_SIZE};
use rbprops::info::{self, PropertyInfoArea};
use rbprops::load::{Loader, expand_props};
use rbprops::{SystemProperties, boot};
use std::collections::BTreeMap;
use std::path::Path;

#[test]
fn corrupt_area_files_never_panic_or_hang() {
    let d = TempDir::new("fz");
    let mut sp = SystemProperties::create(&d.join("p"), &[]).unwrap();
    for i in 0..60 {
        sp.add(&format!("sys.fz.group{}.item{}", i % 7, i), &format!("value {i}")).unwrap();
    }
    sp.add("ro.fz.long", &"L".repeat(300)).unwrap();
    sp.update("sys.fz.group1.item1", "changed").unwrap();
    let good = std::fs::read(sp.dir().join(info::DEFAULT_CONTEXT)).unwrap();
    let used = u32::from_le_bytes(good[0..4].try_into().unwrap()) as usize;
    let mut rng = Rng(0xdead_beef);
    let path = d.join("copy");
    for round in 0..600 {
        let mut b = good.clone();
        let flips = 1 + rng.below(12);
        for _ in 0..flips {
            // mostly inside the used part, where the structure lives
            let i = if rng.below(4) == 0 { rng.below(PA_SIZE) } else { 128 + rng.below(used) };
            match rng.below(3) {
                0 => b[i] = rng.next() as u8,
                1 => b[i] ^= 1 << rng.below(8),
                _ => {
                    let i = i & !3;
                    let v = [0u32, 4, 20, 112, 0x1ffff, 0xffff_ffff, used as u32][rng.below(7)];
                    b[i..i + 4].copy_from_slice(&v.to_le_bytes());
                }
            }
        }
        if round % 10 == 0 {
            let n = 128 + rng.below(2000);
            b.truncate(n);
        }
        std::fs::write(&path, &b).unwrap();
        let Ok(area) = AreaMap::open_ro(&path) else { continue };
        // none of these may panic, read out of bounds, or loop forever
        for name in ["sys.fz.group1.item1", "ro.fz.long", "sys", "sys.fz", "sys.fz.group3.item3", "a.b.c", "x"] {
            if let Some(p) = area.find(name.as_bytes()) {
                let _ = area.read(p);
                let _ = area.is_long(p);
            }
        }
        let mut n = 0;
        area.foreach(|p| {
            let _ = area.read(p);
            n += 1;
        });
        assert!(n < 100_000);
    }
}

#[test]
fn loader_survives_random_text() {
    let area = PropertyInfoArea::parse(&info::build_trie(&[], info::DEFAULT_CONTEXT, info::DEFAULT_TYPE).unwrap()).unwrap();
    let none = |_: &str| None;
    let mut rng = Rng(99);
    let toks: [&[u8]; 14] = [b"ro.a=", b"x.y.z", b"=", b"\n", b" ", b"\t", b"#", b"import ", b"/nonexistent/f ", b"${a}", b"$", b"\r\n", b"\xff\xfe", b"ro.b.*"];
    for _ in 0..3000 {
        let mut data = Vec::new();
        for _ in 0..rng.below(30) {
            data.extend_from_slice(toks[rng.below(toks.len())]);
        }
        let mut l = Loader::new(Path::new("/nonexistent"), &area, rng.below(2) == 0, &none);
        let mut m = BTreeMap::new();
        let filter = [None, Some("ro.a"), Some("ro.*"), Some("")][rng.below(4)];
        l.load_data(&data, filter, "fuzz", &mut m);
        for (k, _) in &m {
            assert!(rbprops::types::is_legal_name(k), "{k:?}");
        }
    }
    // random expansions
    for _ in 0..2000 {
        let s: String = (0..rng.below(20)).map(|_| ["$", "{", "}", ":-", "a", "$$", "é"][rng.below(7)]).collect();
        let _ = expand_props(&s, &|_| Some("v".into()));
    }
}

#[test]
fn cmdline_and_bootconfig_parsers_never_panic() {
    let mut rng = Rng(5);
    let toks = ["a", "=", " ", "\"", "androidboot.x", "\n", ",", "\t", "é", "androidboot.boot_devices"];
    for _ in 0..5000 {
        let s: String = (0..rng.below(25)).map(|_| toks[rng.below(toks.len())]).collect();
        let _ = boot::parse_kernel_cmdline(&s);
        let _ = boot::parse_bootconfig(&s);
        let _ = boot::boot_properties(&s, &s);
    }
}

#[test]
fn random_adds_and_updates_match_a_model() {
    // property-style: random operations against a HashMap model; writer, reader and the
    // independent byte reader must all agree at the end
    let d = TempDir::new("model");
    let mut sp = SystemProperties::create(&d.join("p"), &[]).unwrap();
    let mut model: BTreeMap<String, String> = BTreeMap::new();
    let mut rng = Rng(2024);
    let segs = ["a", "b", "ro", "sys", "persist", "x1", "dot-dash_u", "z", "longer.segment"];
    for _ in 0..1500 {
        let n = 1 + rng.below(4);
        let name = (0..n).map(|_| segs[rng.below(segs.len())]).collect::<Vec<_>>().join(".");
        let len = rng.below(92);
        let val: String = (0..len).map(|_| (b' ' + rng.below(90) as u8) as char).collect();
        let r = sp.set(&name, &val);
        match (model.get(&name), name.starts_with("ro.")) {
            (Some(_), true) => assert!(r.is_err()),
            _ => {
                if r.is_ok() {
                    model.insert(name, val);
                } else {
                    // only legitimate failure: the 128 KiB area is full
                    assert!(matches!(r, Err(rbprops::PropError::NoSpace)), "{r:?}");
                }
            }
        }
    }
    let rd = rbprops::PropertyReader::open(sp.dir()).unwrap();
    let area = RawArea::load(&sp.dir().join(info::DEFAULT_CONTEXT));
    assert!(model.len() > 200, "{}", model.len());
    for (k, v) in &model {
        assert_eq!(sp.get(k).as_deref(), Some(v.as_str()), "{k}");
        assert_eq!(rd.get(k).as_deref(), Some(v.as_str()), "{k}");
        assert_eq!(area.get(k).unwrap().0, v.as_bytes(), "{k}");
    }
    let mut listed: Vec<_> = rd.list().into_iter().map(|p| (p.name, p.value)).collect();
    listed.sort();
    let want: Vec<_> = model.into_iter().collect();
    assert_eq!(listed, want);
}

//! One writer, many lock-free readers (separate mappings of the same files, as separate
//! processes would have): a reader must never see a torn value, a value that was never written,
//! or a property with a name/value pair that does not belong together.

mod common;
use common::TempDir;
use rbprops::{PropertyReader, SystemProperties};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// The only values ever written to `sys.race.v`: a run of one letter, various lengths (1..=91),
/// so a torn read mixes letters or has a length that does not match.
fn value_for(i: u64) -> String {
    let len = 1 + (i * 37 % 91) as usize;
    let c = (b'a' + (i % 26) as u8) as char;
    std::iter::repeat_n(c, len).collect()
}

fn check(v: &str) {
    let b = v.as_bytes();
    assert!(!b.is_empty() && b.len() <= 91, "bad length {}", b.len());
    assert!(b.iter().all(|&c| c == b[0]), "torn value: {v:?}");
    assert!(b[0].is_ascii_lowercase());
}

#[test]
fn readers_never_see_torn_values() {
    let d = TempDir::new("race");
    let mut sp = SystemProperties::create(&d.join("p"), &[]).unwrap();
    sp.add("sys.race.v", &value_for(0)).unwrap();
    sp.add("sys.race.pair", "0:0").unwrap();
    let dir = sp.dir().to_path_buf();
    let stop = Arc::new(AtomicBool::new(false));
    let reads = Arc::new(AtomicU64::new(0));
    let mut readers = Vec::new();
    for t in 0..3 {
        let (dir, stop, reads) = (dir.clone(), stop.clone(), reads.clone());
        readers.push(std::thread::spawn(move || {
            let rd = PropertyReader::open(&dir).unwrap();
            let mut last_serial_counter = 0u32;
            let mut n = 0u64;
            while !stop.load(Ordering::Relaxed) {
                let p = rd.find("sys.race.v").unwrap();
                check(&p.value);
                // the value length always matches the serial's length byte
                assert_eq!(p.serial >> 24, p.value.len() as u32, "serial/value mismatch");
                // serials never go backwards (24-bit counter, wraps far away)
                let c = p.serial & 0x00ff_ffff;
                assert!(c >= last_serial_counter || last_serial_counter - c > 0x80_0000, "serial went back");
                last_serial_counter = c;
                // another property's value is internally consistent: "a:b" with a == b
                let pair = rd.get("sys.race.pair").unwrap();
                let (a, b) = pair.split_once(':').unwrap();
                assert_eq!(a, b, "torn pair {pair}");
                if t == 0 {
                    // foreach while the writer works
                    rd.foreach(|p| {
                        if p.name == "sys.race.v" {
                            check(&p.value);
                        }
                    });
                }
                n += 1;
            }
            reads.fetch_add(n, Ordering::Relaxed);
        }));
    }
    // writer: 20k updates, plus properties being added while readers iterate
    for i in 1..=20_000u64 {
        sp.update("sys.race.v", &value_for(i)).unwrap();
        if i % 4 == 0 {
            let v = i.to_string();
            sp.update("sys.race.pair", &format!("{v}:{v}")).unwrap();
        }
        if i % 500 == 0 {
            sp.add(&format!("sys.race.extra{i}"), "x").unwrap();
        }
    }
    stop.store(true, Ordering::Relaxed);
    for r in readers {
        r.join().unwrap();
    }
    assert!(reads.load(Ordering::Relaxed) > 100, "readers made progress: {}", reads.load(Ordering::Relaxed));
    let rd = PropertyReader::open(&dir).unwrap();
    assert_eq!(rd.get("sys.race.v").unwrap(), value_for(20_000));
    assert_eq!(rd.get("sys.race.extra500").unwrap(), "x");
}

#[test]
fn readers_see_added_properties_consistently() {
    // a reader that finds a property after it was added always reads its full (final) value, even
    // for long ro values written in two steps (prop_info + long data)
    let d = TempDir::new("race2");
    let mut sp = SystemProperties::create(&d.join("p"), &[]).unwrap();
    let dir = sp.dir().to_path_buf();
    let stop = Arc::new(AtomicBool::new(false));
    let h = {
        let (dir, stop) = (dir.clone(), stop.clone());
        std::thread::spawn(move || {
            let rd = PropertyReader::open(&dir).unwrap();
            let mut found = 0;
            while !stop.load(Ordering::Relaxed) {
                for i in 0..200 {
                    if let Some(v) = rd.get(&format!("ro.late.p{i}")) {
                        assert_eq!(v, format!("{i}-").repeat(i % 60 + 1), "partial ro value for p{i}");
                        found += 1;
                    }
                }
            }
            found
        })
    };
    for i in 0..200 {
        sp.add(&format!("ro.late.p{i}"), &format!("{i}-").repeat(i % 60 + 1)).unwrap();
        if i % 20 == 0 {
            std::thread::yield_now();
        }
    }
    std::thread::sleep(std::time::Duration::from_millis(50));
    stop.store(true, Ordering::Relaxed);
    assert!(h.join().unwrap() > 0);
}

//! Write -> read round trips of the property area format (library writer vs. library reader
//! vs. the independent byte-level reader in `common`).

mod common;
use common::*;
use rbprops::area::{HEADER_SIZE, PA_SIZE, PROP_AREA_MAGIC, PROP_AREA_VERSION, PROP_VALUE_MAX};
use rbprops::info::{DEFAULT_CONTEXT, PropertyInfoEntry};
use rbprops::{PropError, PropertyReader, SystemProperties};

fn minimal(dir: &TempDir) -> SystemProperties {
    SystemProperties::create(&dir.join("props"), &[]).unwrap()
}

#[test]
fn header_and_files() {
    let d = TempDir::new("hdr");
    let sp = minimal(&d);
    let dir = sp.dir().to_path_buf();
    let mut names: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    let mut want = vec![DEFAULT_CONTEXT.to_string(), "properties_serial".to_string(), "property_info".to_string()];
    want.sort();
    assert_eq!(names, want);
    let a = RawArea::load(&dir.join(DEFAULT_CONTEXT));
    assert_eq!(a.bytes.len(), PA_SIZE);
    assert_eq!(a.magic(), PROP_AREA_MAGIC);
    assert_eq!(a.version(), PROP_AREA_VERSION);
    assert_eq!(a.magic(), 0x504f5250);
    assert_eq!(a.version(), 0xfc6ed0ab);
    // root node (20) + dirty backup area (92)
    assert_eq!(a.bytes_used(), 112);
    assert_eq!(a.serial(), 0);
    assert!(a.bytes[16..HEADER_SIZE].iter().all(|&b| b == 0), "reserved is zero");
    let s = RawArea::load(&dir.join("properties_serial"));
    assert_eq!(s.magic(), PROP_AREA_MAGIC);
    use std::os::unix::fs::PermissionsExt;
    for n in &names {
        let mode = std::fs::metadata(dir.join(n)).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o444, "{n}");
    }
}

#[test]
fn add_get_matches_independent_reader() {
    let d = TempDir::new("add");
    let mut sp = minimal(&d);
    let props = [
        ("ro.build.version.sdk", "36"),
        ("ro.build.version.release", "16"),
        ("ro.product.cpu.abilist", "x86_64,x86"),
        ("persist.sys.locale", "en-US"),
        ("debug.x", ""),
        ("a", "b"),
        ("a.b", "c"),
        ("a.b.c", "d"),
        ("sys.name.with-dash_and@at:colon", "v"),
        ("persist.text", "héllo wörld  with  spaces ☃"),
    ];
    for (k, v) in props {
        sp.add(k, v).unwrap();
    }
    let area = RawArea::load(&sp.dir().join(DEFAULT_CONTEXT));
    let rd = PropertyReader::open(sp.dir()).unwrap();
    for (k, v) in props {
        assert_eq!(sp.get(k).as_deref(), Some(v), "writer get {k}");
        assert_eq!(rd.get(k).as_deref(), Some(v), "reader get {k}");
        let (raw, serial, long) = area.get(k).unwrap();
        assert_eq!(raw, v.as_bytes(), "raw {k}");
        assert!(!long);
        assert_eq!(serial >> 24, v.len() as u32);
    }
    assert!(rd.get("nope").is_none() && rd.get("a.b.c.d").is_none() && rd.get("a.").is_none() && rd.get("").is_none());
    assert!(rd.get("ro.build").is_none(), "interior node is not a property");
    // foreach sees each exactly once, same order in writer, reader and the independent walk
    let w: Vec<_> = sp.list().into_iter().map(|p| (p.name, p.value)).collect();
    let r: Vec<_> = rd.list().into_iter().map(|p| (p.name, p.value)).collect();
    let raw: Vec<_> = area.all().into_iter().map(|(k, v)| (k, String::from_utf8(v).unwrap())).collect();
    assert_eq!(w, r);
    assert_eq!(w, raw);
    assert_eq!(w.len(), props.len());
    // duplicate add
    assert!(matches!(sp.add("a.b", "x"), Err(PropError::Exists)));
    assert_eq!(sp.get("a.b").unwrap(), "c");
}

#[test]
fn name_and_value_limits() {
    let d = TempDir::new("lim");
    let mut sp = minimal(&d);
    assert!(matches!(sp.add("", "x"), Err(PropError::InvalidName)));
    assert!(matches!(sp.add("a..b", "x"), Err(PropError::InvalidName)));
    assert!(matches!(sp.add(".a", "x"), Err(PropError::InvalidName)));
    // 91 bytes ok, 92 not (non ro)
    sp.add("x.v91", &"v".repeat(91)).unwrap();
    assert!(matches!(sp.add("x.v92", &"v".repeat(92)), Err(PropError::ValueTooLong)));
    assert_eq!(sp.get("x.v91").unwrap().len(), 91);
    // ro: long values allowed
    for len in [92usize, 93, 100, 1000, 5000] {
        let v: String = (0..len).map(|i| (b'a' + (i % 26) as u8) as char).collect();
        let name = format!("ro.long.l{len}");
        sp.add(&name, &v).unwrap();
        assert_eq!(sp.get(&name).unwrap(), v);
        let rd = PropertyReader::open(sp.dir()).unwrap();
        assert_eq!(rd.get(&name).unwrap(), v);
        let p = rd.find(&name).unwrap();
        // serial carries the length of the legacy error message and kLongFlag
        assert_eq!(p.serial >> 24, rbprops::area::LONG_LEGACY_ERROR.len() as u32);
        assert_eq!(p.serial & (1 << 16), 1 << 16);
        assert_eq!(rd.get_legacy(&name).unwrap(), "Must use __system_property_read_callback() to read");
        let area = RawArea::load(&sp.dir().join(DEFAULT_CONTEXT));
        let (raw, _, long) = area.get(&name).unwrap();
        assert!(long);
        assert_eq!(raw, v.as_bytes());
    }
    // exactly 91 bytes ro is a normal (non-long) property
    sp.add("ro.edge.v91", &"e".repeat(91)).unwrap();
    let p = PropertyReader::open(sp.dir()).unwrap().find("ro.edge.v91").unwrap();
    assert_eq!(p.serial & (1 << 16), 0);
    sp.add("ro.edge.v92", &"e".repeat(92)).unwrap();
    let p = PropertyReader::open(sp.dir()).unwrap().find("ro.edge.v92").unwrap();
    assert_eq!(p.serial & (1 << 16), 1 << 16);
}

#[test]
fn update_protocol_and_serials() {
    let d = TempDir::new("upd");
    let mut sp = minimal(&d);
    let rd = PropertyReader::open(sp.dir()).unwrap();
    let s0 = rd.area_serial();
    sp.add("sys.a", "one").unwrap();
    sp.add("sys.b", "two").unwrap();
    let s1 = rd.area_serial();
    assert_eq!(s1, s0 + 2, "global serial counts adds");
    let before = rd.find("sys.a").unwrap();
    sp.update("sys.a", "three").unwrap();
    let after = rd.find("sys.a").unwrap();
    assert_eq!(after.value, "three");
    assert_eq!(rd.area_serial(), s1 + 1);
    assert_eq!(after.serial >> 24, 5);
    assert_eq!(after.serial & 1, 0, "dirty bit cleared");
    assert_ne!(after.serial, before.serial);
    // counter in bits 1..: (serial|1)+1 clears dirty and adds one to bit 1 -> +2 overall
    assert_eq!((after.serial & 0xffffff) - (before.serial & 0xffffff), 2);
    // independent reader agrees
    let area = RawArea::load(&sp.dir().join(DEFAULT_CONTEXT));
    assert_eq!(area.get("sys.a").unwrap().0, b"three");
    assert_eq!(area.get("sys.b").unwrap().0, b"two");
    // shrink and grow, clear
    sp.update("sys.a", "").unwrap();
    assert_eq!(rd.get("sys.a").unwrap(), "");
    sp.update("sys.a", &"z".repeat(91)).unwrap();
    assert_eq!(rd.get("sys.a").unwrap(), "z".repeat(91));
    assert!(matches!(sp.update("sys.a", &"z".repeat(92)), Err(PropError::ValueTooLong)));
    assert!(matches!(sp.update("sys.zzz", "x"), Err(PropError::NotFound)));
    // 3 updates earlier +... the serial counter wraps inside 24 bits without touching the length
    for i in 0..1000 {
        sp.update("sys.b", &i.to_string()).unwrap();
    }
    let p = rd.find("sys.b").unwrap();
    assert_eq!(p.value, "999");
    assert_eq!(p.serial >> 24, 3);
}

#[test]
fn set_rules_for_ro() {
    let d = TempDir::new("ro");
    let mut sp = minimal(&d);
    sp.set("ro.x", "1").unwrap();
    assert!(matches!(sp.set("ro.x", "2"), Err(PropError::ReadOnly)));
    assert_eq!(sp.get("ro.x").unwrap(), "1");
    sp.set("sys.x", "1").unwrap();
    sp.set("sys.x", "2").unwrap();
    assert_eq!(sp.get("sys.x").unwrap(), "2");
    // a long ro value cannot be updated either
    sp.set("ro.l", &"l".repeat(200)).unwrap();
    assert!(matches!(sp.set("ro.l", "short"), Err(PropError::ReadOnly)));
}

#[test]
fn area_fills_up_cleanly() {
    let d = TempDir::new("full");
    let mut sp = minimal(&d);
    let mut n = 0;
    loop {
        match sp.add(&format!("fill.p{n}"), "v") {
            Ok(()) => n += 1,
            Err(PropError::NoSpace) => break,
            Err(e) => panic!("{e}"),
        }
        assert!(n < 100_000);
    }
    // 128 KiB / (96+name+node ~ 150 bytes)
    assert!(n > 500, "{n}");
    // everything added before is intact, the area still works for reading and updating
    let rd = PropertyReader::open(sp.dir()).unwrap();
    for i in 0..n {
        assert_eq!(rd.get(&format!("fill.p{i}")).unwrap(), "v");
    }
    sp.update("fill.p3", "changed").unwrap();
    assert_eq!(rd.get("fill.p3").unwrap(), "changed");
    assert_eq!(rd.list().len(), n);
}

#[test]
fn many_siblings_degenerate_trie() {
    // sorted insertion makes the sibling "binary tree" a linked list: no recursion limits
    let d = TempDir::new("sib");
    let mut sp = minimal(&d);
    for i in 0..800 {
        sp.add(&format!("s.k{i:05}"), &i.to_string()).unwrap();
    }
    let rd = PropertyReader::open(sp.dir()).unwrap();
    assert_eq!(rd.list().len(), 800);
    assert_eq!(rd.get("s.k00799").unwrap(), "799");
}

#[test]
fn multiple_contexts_get_their_own_files() {
    let d = TempDir::new("ctx");
    let entries = vec![
        PropertyInfoEntry::prefix("ro.build.", "u:object_r:build_prop:s0", "string"),
        PropertyInfoEntry::exact("ro.build.fingerprint", "u:object_r:fingerprint_prop:s0", "string"),
        PropertyInfoEntry::prefix("persist.sys.", "u:object_r:system_prop:s0", "string"),
    ];
    let mut sp = SystemProperties::create(&d.join("p"), &entries).unwrap();
    sp.add("ro.build.id", "AP1A").unwrap();
    sp.add("ro.build.fingerprint", "a/b/c").unwrap();
    sp.add("persist.sys.x", "1").unwrap();
    sp.add("other.thing", "2").unwrap();
    let dir = sp.dir().to_path_buf();
    let pick = |ctx: &str, name: &str| RawArea::load(&dir.join(ctx)).get(name).map(|x| String::from_utf8(x.0).unwrap());
    assert_eq!(pick("u:object_r:build_prop:s0", "ro.build.id").as_deref(), Some("AP1A"));
    assert_eq!(pick("u:object_r:build_prop:s0", "ro.build.fingerprint"), None);
    assert_eq!(pick("u:object_r:fingerprint_prop:s0", "ro.build.fingerprint").as_deref(), Some("a/b/c"));
    assert_eq!(pick("u:object_r:system_prop:s0", "persist.sys.x").as_deref(), Some("1"));
    assert_eq!(pick(DEFAULT_CONTEXT, "other.thing").as_deref(), Some("2"));
    let rd = PropertyReader::open(&dir).unwrap();
    assert_eq!(rd.list().len(), 4);
    assert_eq!(rd.get("ro.build.fingerprint").unwrap(), "a/b/c");
    // reattach as writer: state continues (serial, allocations, existing props)
    drop(sp);
    let mut sp2 = SystemProperties::open(&dir).unwrap();
    assert_eq!(sp2.get("ro.build.id").unwrap(), "AP1A");
    sp2.add("ro.build.date", "today").unwrap();
    sp2.update("persist.sys.x", "2").unwrap();
    assert_eq!(rd.get("ro.build.date").unwrap(), "today");
    assert_eq!(rd.get("persist.sys.x").unwrap(), "2");
    assert_eq!(rd.get("ro.build.id").unwrap(), "AP1A");
}

#[test]
fn wait_wakes_on_serial_change() {
    use std::time::{Duration, Instant};
    let d = TempDir::new("wait");
    let mut sp = minimal(&d);
    sp.add("sys.w", "0").unwrap();
    let rd = PropertyReader::open(sp.dir()).unwrap();
    let old_global = rd.area_serial();
    let old = rd.find("sys.w").unwrap().serial;
    // timeout when nothing changes
    let t = Instant::now();
    assert!(rd.wait_any(old_global, Some(Duration::from_millis(50))).is_none());
    assert!(t.elapsed() >= Duration::from_millis(45));
    let rd = std::sync::Arc::new(rd);
    let r2 = rd.clone();
    let h = std::thread::spawn(move || (r2.wait_any(old_global, Some(Duration::from_secs(10))), r2.wait("sys.w", old, Some(Duration::from_secs(10)))));
    std::thread::sleep(Duration::from_millis(100));
    let t = Instant::now();
    sp.update("sys.w", "1").unwrap();
    let (g, p) = h.join().unwrap();
    assert!(t.elapsed() < Duration::from_secs(2), "woken by futex, not by timeout");
    assert_eq!(g, Some(old_global + 1));
    assert_ne!(p.unwrap(), old);
}

#[test]
fn reader_rejects_garbage_files() {
    use std::io::Write;
    let d = TempDir::new("bad");
    let p = d.join("area");
    std::fs::File::create(&p).unwrap().write_all(&[0u8; 200]).unwrap();
    assert!(rbprops::area::AreaMap::open_ro(&p).is_err(), "no magic");
    std::fs::File::create(&p).unwrap().write_all(&[0u8; 10]).unwrap();
    assert!(rbprops::area::AreaMap::open_ro(&p).is_err(), "too small");
    assert!(PROP_VALUE_MAX == 92);
}

//! Tests against real APKs: the small ones are checked in under `tests/fixtures` and
//! compiled in with `include_bytes!` (the workspace runs tests inside a VM that has no
//! host files); the larger set under the rubisco-os tree and the Android SDK is used
//! when present and silently skipped otherwise.

use rbapk::manifest::HasAttributes;
use rbapk::sign::Scheme;
use rbapk::value::Value;
use rbapk::{Apk, Config, ResourceSet};
use std::path::PathBuf;

macro_rules! fixtures {
    ($($n:literal),* $(,)?) => {
        const NAMES: &[&str] = &[$($n),*];
        fn bytes(name: &str) -> Vec<u8> {
            match name {
                $($n => include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/", $n)).to_vec(),)*
                other => panic!("unknown fixture {other}"),
            }
        }
    };
}

fixtures!(
    "GoogleExtShared.apk",
    "DeviceConfigServiceResourcesGoogle.apk",
    "EmptyPayloadApp.apk",
    "basic.apk",
    "dsa.apk",
    "DummyAppTwoCerts.apk",
    "ec256.apk",
    "ec384.apk",
    "gsf-8.apk",
    "MyFirstApp.apk",
    "notifytest.apk",
    "original.apk",
    "rotated-v31.apk",
    "rsa4096.apk",
    "rubisco-bars.apk",
    "rubisco-ime.apk",
    "RubiscoNoCaption.apk",
    "sparse.apk",
    "stamp-lineage-valid.apk"
);

fn open(name: &str) -> Apk {
    Apk::from_bytes(bytes(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
}

/// The optional, bigger fixtures. Returns the existing ones.
fn external_apks() -> Vec<PathBuf> {
    let home = std::env::var("HOME").unwrap_or_default();
    let rb = format!("{home}/Documents/development/projects/rubisco/rubisco-os/rbandroid");
    let mut v = Vec::new();
    let globs: Vec<String> = vec![
        format!("{rb}/location/out"),
        format!("{rb}/ime/out"),
        format!("{rb}/bars/out"),
        format!("{rb}/privacy/out"),
        format!("{rb}/notify/out"),
        format!("{rb}/overlays/out"),
        format!("{rb}/out/lean"),
        format!("{rb}/location/testapp/out"),
        format!("{rb}/out/cache"),
        format!("{rb}/out/cache/microg"),
        format!("{home}/Android/Sdk/emulator/resources/skins/android-36/user/pixel_10"),
    ];
    for d in globs {
        if let Ok(rd) = std::fs::read_dir(&d) {
            for e in rd.flatten() {
                let p = e.path();
                if p.extension().is_some_and(|x| x == "apk")
                    && p.metadata().map(|m| m.len() < 12 << 20).unwrap_or(false)
                {
                    v.push(p);
                }
            }
        }
    }
    v.sort();
    v
}

#[test]
fn every_fixture_opens_and_parses() {
    let mut n = 0;
    for p in NAMES {
        let apk = open(p);
        let m = apk.manifest().unwrap_or_else(|e| panic!("{p:?}: {e}"));
        assert!(!m.package.is_empty());
        // the XML renderings never fail
        let doc = apk.manifest_xml().unwrap();
        assert!(doc.to_xml().contains("<manifest"));
        assert!(doc.dump_tree().contains("E: manifest"));
        // binary round trip
        let again = rbapk::XmlDocument::parse(&doc.to_binary(true)).unwrap();
        assert_eq!(again.root, doc.root);
        let again = rbapk::XmlDocument::parse(&doc.to_binary(false)).unwrap();
        assert_eq!(again.root, doc.root);
        if let Some(t) = apk.resources().unwrap() {
            for id in t.all_ids().into_iter().take(2000) {
                let _ = t.entries_for(id).unwrap();
            }
        }
        let _ = apk.native_libs().unwrap();
        let _ = apk.dex_files().unwrap();
        let _ = apk.signatures();
        n += 1;
    }
    assert_eq!(n, NAMES.len());
}

#[test]
fn external_apks_parse_when_present() {
    let list = external_apks();
    if list.is_empty() {
        eprintln!("skipping: no external fixture APKs on this machine");
        return;
    }
    for p in list {
        let apk = Apk::open(&p).unwrap();
        let m = apk.manifest().unwrap_or_else(|e| panic!("{p:?}: {e}"));
        assert!(!m.package.is_empty(), "{p:?}");
        let s = apk.signatures();
        // our own APKs are signed; framework-res (platform key) has v1 and v2 too
        if !s.schemes.is_empty() {
            assert!(s.verified, "{p:?}: {:?}", s.errors);
        }
    }
}

// ---------------------------------------------------------------------------------------
// manifest, cross-checked with the source manifest text

fn source_attr(text: &str, name: &str) -> Option<String> {
    let i = text.find(&format!("{name}=\""))? + name.len() + 2;
    Some(text[i..i + text[i..].find('"')?].to_string())
}

#[test]
fn ime_manifest_matches_its_source() {
    let apk = open("rubisco-ime.apk");
    let m = apk.manifest().unwrap();
    assert_eq!(m.package, "com.rubisco.android.ime");
    assert_eq!(m.version_code, 2);
    assert_eq!(m.version_name_str(), Some("1.1"));
    assert_eq!(m.uses_sdk.min.version, Some(30));
    assert_eq!(m.uses_sdk.target.version, Some(33));
    assert_eq!(m.compile_sdk_version, Some(33));
    assert_eq!(m.uses_permissions.len(), 1);
    assert_eq!(m.uses_permissions[0].name, "android.permission.INTERNET");
    assert!(!m.application.allow_backup);
    assert!(m.application.has_code);
    assert_eq!(
        apk.string(m.application.label.as_ref().unwrap(), &Config::default())
            .as_deref(),
        Some("Rubisco keyboard")
    );
    let svc = &m.application.services[0];
    assert_eq!(svc.name, "com.rubisco.android.ime.BridgeIme");
    assert_eq!(svc.raw_name, ".BridgeIme");
    assert_eq!(
        svc.permission.as_deref(),
        Some("android.permission.BIND_INPUT_METHOD")
    );
    assert!(svc.exported);
    assert_eq!(svc.exported_declared, Some(true));
    assert_eq!(
        svc.intent_filters[0].actions,
        vec!["android.view.InputMethod"]
    );
    let meta = svc.meta("android.view.im").unwrap();
    // the resource reference is kept as such and resolves to the XML file
    let Some(Value::Reference(id)) = meta.resource.clone() else {
        panic!("{:?}", meta)
    };
    assert_eq!(id, 0x7f010000);
    assert_eq!(
        apk.file_path(&Value::Reference(id), &Config::phone(160, 36))
            .as_deref(),
        Some("res/xml/method.xml")
    );
    let method = apk.xml("res/xml/method.xml").unwrap();
    assert_eq!(method.root.name, "input-method");

    // cross-check with the source manifest when the rubisco-os tree is around
    let src = format!(
        "{}/Documents/development/projects/rubisco/rubisco-os/rbandroid/ime/AndroidManifest.xml",
        std::env::var("HOME").unwrap_or_default()
    );
    if let Ok(text) = std::fs::read_to_string(src) {
        assert_eq!(
            source_attr(&text, "package").as_deref(),
            Some(m.package.as_str())
        );
        assert_eq!(
            source_attr(&text, "android:versionCode").unwrap(),
            m.version_code.to_string()
        );
        assert_eq!(
            source_attr(&text, "android:versionName").as_deref(),
            m.version_name_str()
        );
        assert_eq!(source_attr(&text, "android:minSdkVersion").unwrap(), "30");
        assert_eq!(
            source_attr(&text, "android:permission").as_deref(),
            svc.permission.as_deref()
        );
    }
}

#[test]
fn notifytest_activities_and_config_changes() {
    let m = open("notifytest.apk").manifest().unwrap();
    assert_eq!(m.package, "com.rubisco.notifytest");
    let pip = m.find_activity("com.rubisco.notifytest.Pip").unwrap();
    assert!(pip.supports_picture_in_picture);
    assert_eq!(pip.resizeable_activity, Some(true));
    // screenSize|smallestScreenSize|screenLayout|orientation
    assert_eq!(pip.config_changes, 0x400 | 0x800 | 0x100 | 0x80);
    assert!(pip.exported);
    let opened = m.find_activity("com.rubisco.notifytest.Opened").unwrap();
    assert!(opened.exported && opened.intent_filters.is_empty());
    assert_eq!(m.launcher_activities().len(), 1);
    assert_eq!(
        m.application.receivers[0].name,
        "com.rubisco.notifytest.Post"
    );
    assert_eq!(
        m.requested_permissions(33)[0].name,
        "android.permission.POST_NOTIFICATIONS"
    );
}

#[test]
fn legacy_app_defaults() {
    // MyFirstApp targets API 19: intent filters imply export; providers export by default
    let apk = open("MyFirstApp.apk");
    let m = apk.manifest().unwrap();
    assert_eq!(m.target_sdk(), 19);
    assert!(m.application.debuggable);
    let main = m
        .find_activity("com.example.myfirstapp.MainActivity")
        .unwrap();
    assert!(main.exported && main.exported_declared.is_none());
    assert!(
        !m.find_activity("com.example.myfirstapp.DisplayMessageActivity")
            .unwrap()
            .exported
    );
    assert!(m.warnings.iter().all(|w| !w.contains("exported")));
    // gsf: target 23, service with an intent filter
    let g = open("gsf-8.apk").manifest().unwrap();
    assert!(g.application.services[0].exported);
}

#[test]
fn overlay_manifest_has_no_code() {
    let apk = open("RubiscoNoCaption.apk");
    let m = apk.manifest().unwrap();
    assert!(!m.application.has_code);
    let o = m.overlay.as_ref().unwrap();
    assert_eq!(o.target_package.as_deref(), Some("android"));
    assert_eq!(o.priority, 100);
    assert!(o.is_static);
    assert!(apk.dex_files().unwrap().is_empty());
    assert_eq!(m.min_sdk(), 33);
}

#[test]
fn unknown_attributes_are_preserved() {
    let apk = open("rubisco-ime.apk");
    let m = apk.manifest().unwrap();
    // `platformBuildVersionCode` has no namespace and is kept in the raw attribute list
    assert!(
        m.attributes
            .iter()
            .any(|a| a.name == "platformBuildVersionCode" && a.namespace.is_none())
    );
    assert_eq!(m.attr_int("compileSdkVersion"), Some(33));
    assert!(m.application.attr("allowBackup").is_some());
}

// ---------------------------------------------------------------------------------------
// resources

#[test]
fn basic_arsc_lookups() {
    let apk = open("basic.apk");
    let t = apk.resources().unwrap().unwrap();
    assert_eq!(t.packages()[0].name, "com.android.basic");
    let cfg = Config::phone(160, 30).with_locale("en-US");
    assert_eq!(
        t.resolve(0x7f030000, &cfg),
        Some(Value::String("test1".into()))
    );
    assert_eq!(t.find_id("string/test2"), Some(0x7f030001));
    // sdk-qualified layouts: v1 and v17 variants of layout/layout
    assert_eq!(
        t.file_path(0x7f020001, &cfg).as_deref(),
        Some("res/layout-v17/layout.xml")
    );
    assert_eq!(
        t.file_path(0x7f020001, &Config::phone(160, 5)).as_deref(),
        Some("res/layout-v1/layout.xml")
    );
    // fr-sw600dp-v13 only for French tablets
    assert_eq!(
        t.file_path(0x7f020000, &cfg).as_deref(),
        Some("res/layout/main.xml")
    );
    let fr_tablet = Config::phone(160, 30)
        .with_locale("fr-FR")
        .with_screen_dp(800, 1280);
    assert_eq!(
        t.file_path(0x7f020000, &fr_tablet).as_deref(),
        Some("res/layout-fr-sw600dp-v13/main.xml")
    );
    let fr_phone = Config::phone(160, 30).with_locale("fr-FR");
    assert_eq!(
        t.file_path(0x7f020000, &fr_phone).as_deref(),
        Some("res/layout/main.xml")
    );
    // reference chains (deep_ref is nine hops)
    assert_eq!(t.resolve(0x7f040004, &cfg), Some(Value::Int(100)));
    assert_eq!(t.resolve(0x7f040002, &cfg), Some(Value::Int(12000)));
    // bag entries
    let e = t.entry(0x7f050001, &cfg).unwrap().unwrap();
    let rbapk::arsc::EntryValue::Bag(b) = e.value else {
        panic!()
    };
    assert_eq!(b.parent, 0x7f050000);
    assert_eq!(b.items[0].name, 0x7f010000);
    assert_eq!(b.items[0].value, Value::Int(300));
    assert_eq!(
        t.resource_name(0x7f050001).unwrap().to_string(),
        "com.android.basic:style/Theme2"
    );
    // a set of two tables addresses the same ids
    let set = ResourceSet::new(vec![t]);
    assert_eq!(
        set.string(&Value::Reference(0x7f030001), &cfg).as_deref(),
        Some("test2")
    );
}

#[test]
fn sparse_type_chunks() {
    let apk = open("sparse.apk");
    let t = apk.resources().unwrap().unwrap();
    let cfg = Config::phone(160, 30);
    assert_eq!(t.resolve(0x7f010000, &cfg), Some(Value::Int(0)));
    assert_eq!(t.resolve(0x7f010004, &cfg), Some(Value::Int(4)));
    assert!(t.all_ids().len() > 100);
}

#[test]
fn icon_selection_per_density() {
    let apk = open("gsf-8.apk");
    let m = apk.manifest().unwrap();
    let want = [
        (160, "mdpi"),
        (240, "hdpi"),
        (320, "xhdpi"),
        (480, "xxhdpi"),
        (640, "xxxhdpi"),
        (420, "xxhdpi"), // 420dpi device: the closest bucket above is scaled down
    ];
    for (dpi, bucket) in want {
        let p = apk.app_icon(&m, &Config::phone(dpi, 33), false).unwrap();
        assert_eq!(
            p,
            format!("res/mipmap-{bucket}-v4/ic_core_service_app.png"),
            "dpi {dpi}"
        );
        assert!(apk.entry(&p).is_some());
    }
    assert_eq!(
        apk.app_label(&m, &Config::phone(160, 33)).as_deref(),
        Some("microG Services Framework Proxy")
    );
}

#[test]
fn locale_matching_of_labels() {
    // no localized strings in the fixtures: build a table by hand is covered by unit tests;
    // here check that an unrelated locale falls back to the default value
    let apk = open("gsf-8.apk");
    let t = apk.resources().unwrap().unwrap();
    for tag in ["fr-FR", "zh-Hant-TW", "ar-EG", "en-GB", "pt-BR"] {
        let c = Config::phone(160, 33).with_locale(tag);
        assert_eq!(
            t.resolve(0x7f030000, &c),
            Some(Value::String("microG Services Framework Proxy".into())),
            "{tag}"
        );
    }
}

// ---------------------------------------------------------------------------------------
// zip, dex, native libs

#[test]
fn zip_entries_match_unzip() {
    // `unzip -Z` is the oracle; skip when unavailable
    let tmp = std::env::temp_dir().join(format!("rbapk-test-{}.apk", std::process::id()));
    if std::fs::write(&tmp, bytes("MyFirstApp.apk")).is_err() {
        return;
    }
    let out = std::process::Command::new("unzip")
        .arg("-Z")
        .arg(&tmp)
        .output();
    let _ = std::fs::remove_file(&tmp);
    let Ok(out) = out else { return };
    if !out.status.success() {
        return;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let apk = open("MyFirstApp.apk");
    let mut n = 0;
    for line in text
        .lines()
        .filter(|l| l.starts_with('-') || l.starts_with('d'))
    {
        let f: Vec<&str> = line.split_whitespace().collect();
        let (size, name) = (f[3].parse::<u64>().unwrap(), f[9..].join(" "));
        let e = apk.entry(&name).unwrap_or_else(|| panic!("{name} missing"));
        assert_eq!(e.size, size, "{name}");
        assert_eq!(e.compressed_size > 0 || size == 0, true);
        assert_eq!(apk.read(&name).unwrap().len() as u64, size);
        n += 1;
    }
    assert_eq!(n, apk.entries().len());
}

#[test]
fn dex_listing() {
    let apk = open("MyFirstApp.apk");
    let d = apk.dex_files().unwrap();
    assert_eq!(d.len(), 1);
    assert_eq!(d[0].name, "classes.dex");
    assert!(d[0].version.as_deref().is_some_and(|v| v.starts_with("03")));
    assert!(d[0].method_ids.unwrap() > 0 && d[0].class_defs.unwrap() > 0);
}

// ---------------------------------------------------------------------------------------
// signatures

fn leaf_sha256(s: &rbapk::SigningInfo) -> Vec<String> {
    s.signer_cert_sha256()
}

#[test]
fn ime_is_signed_with_v1_v2_v3() {
    let s = open("rubisco-ime.apk").signatures();
    assert_eq!(s.schemes, vec![Scheme::V1, Scheme::V2, Scheme::V3]);
    assert!(s.verified, "{:?}", s.errors);
    // same digest apksigner prints
    assert_eq!(
        leaf_sha256(&s),
        vec!["7748b81f105d1be6e4cee71c0d5a441cd48b76c7f3fcadb1b44815915deb3255".to_string()]
    );
    assert_eq!(s.signers.len(), 1);
    assert_eq!(s.signature_chars().len(), 1);
    assert_eq!(s.scheme(Scheme::V3).unwrap().signers[0].min_sdk, Some(24));
}

#[test]
fn algorithms_ec_rsa() {
    for (name, alg) in [
        ("ec256.apk", 0x0201u32),
        ("ec384.apk", 0x0202),
        ("rsa4096.apk", 0x0104),
    ] {
        let s = open(name).signatures();
        assert!(s.verified, "{name}: {:?}", s.errors);
        assert_eq!(
            s.scheme(Scheme::V2).unwrap().signers[0].signature_algorithms,
            vec![alg],
            "{name}"
        );
    }
    // PKCS#7 issuer names encoded as PrintableString vs UTF8String must still match
    let s = open("original.apk").signatures();
    assert!(s.verified, "{:?}", s.errors);
}

#[test]
fn dsa_is_reported_unverified() {
    let s = open("dsa.apk").signatures();
    assert!(!s.verified);
    assert_eq!(s.signers.len(), 1, "certificates are still extracted");
    assert!(
        s.errors
            .iter()
            .any(|e| e.contains("no signature with a supported algorithm"))
    );
    assert!(!s.notes.is_empty());
}

#[test]
fn rotation_lineage_v31() {
    let s = open("rotated-v31.apk").signatures();
    assert_eq!(
        s.schemes,
        vec![Scheme::V1, Scheme::V2, Scheme::V3, Scheme::V31]
    );
    assert!(s.verified, "{:?}", s.errors);
    let r = s.scheme(Scheme::V31).unwrap();
    assert_eq!(r.signers[0].lineage.len(), 2);
    assert_eq!(&r.signers[0].lineage[1], &r.signers[0].certs[0]);
    // the newest scheme names the rotated key; v1/v2/v3 carry the original
    assert_ne!(
        s.scheme(Scheme::V2).unwrap().signers[0].certs[0],
        r.signers[0].certs[0]
    );
    assert_eq!(s.signers[0][0], r.signers[0].certs[0]);
}

#[test]
fn unsigned_apk() {
    let s = open("basic.apk").signatures();
    assert!(!s.verified && s.schemes.is_empty());
}

fn tamper(name: &str, f: impl FnOnce(&mut Vec<u8>)) -> Apk {
    let mut d = bytes(name);
    f(&mut d);
    Apk::from_bytes(d).unwrap()
}

#[test]
fn tampered_content_fails_v2_and_v1() {
    // flip a byte inside the stored AndroidManifest.xml: the v2 digest and the v1 entry
    // digest both break, the (unverified) CRC does too
    let apk = open("rubisco-ime.apk");
    let e = apk.entry("classes.dex").unwrap().clone();
    let off = apk.zip().data_offset(&e).unwrap() as usize + 40;
    let s = tamper("rubisco-ime.apk", |d| d[off] ^= 0x55).signatures();
    assert!(!s.verified);
    let v2 = s.scheme(Scheme::V2).unwrap();
    assert!(
        !v2.verified && v2.errors.iter().any(|e| e.contains("digest")),
        "{:?}",
        v2.errors
    );
    let v1 = s.scheme(Scheme::V1).unwrap();
    assert!(!v1.verified);
    assert!(s.scheme(Scheme::V3).is_some_and(|r| !r.verified));
}

#[test]
fn tampered_signed_data_fails() {
    // the content digest recorded in the signed data is covered by the signature
    let orig = open("ec256.apk").signatures();
    let digest = orig.scheme(Scheme::V2).unwrap().signers[0].digests[0]
        .1
        .clone();
    let mut d = bytes("ec256.apk");
    let pos = d
        .windows(digest.len())
        .position(|w| w == digest.as_slice())
        .expect("digest present");
    d[pos + 3] ^= 1;
    let s = Apk::from_bytes(d).unwrap().signatures();
    assert!(!s.verified);
    let v2 = s.scheme(Scheme::V2).unwrap();
    assert!(
        !v2.verified && v2.errors.iter().any(|e| e.contains("did not verify")),
        "{:?}",
        v2.errors
    );
}

#[test]
fn padding_of_the_signing_block_is_not_covered() {
    // the block itself is not part of the digests: flipping a padding byte keeps it valid
    let apk = open("ec256.apk");
    let l = apk.zip().layout();
    let s = tamper("ec256.apk", |d| d[l.cd_offset as usize - 30] ^= 1).signatures();
    assert!(s.scheme(Scheme::V2).unwrap().verified);
}

#[test]
fn eocd_and_cd_edits_change_digest() {
    // changing the zip comment is not covered; changing the central directory is
    let apk = open("rubisco-ime.apk");
    let l = apk.zip().layout();
    let mut d = bytes("rubisco-ime.apk");
    // flip a bit in the external attributes of the first CD record
    d[l.cd_offset as usize + 38] ^= 1;
    let s = Apk::from_bytes(d).unwrap().signatures();
    let v2 = s.scheme(Scheme::V2).unwrap();
    assert!(!v2.verified);
}

// ---------------------------------------------------------------------------------------
// robustness

#[test]
fn mutated_manifest_and_arsc_never_panic() {
    for (apk, name) in [
        ("gsf-8.apk", "AndroidManifest.xml"),
        ("gsf-8.apk", "resources.arsc"),
        ("basic.apk", "resources.arsc"),
        ("rubisco-ime.apk", "AndroidManifest.xml"),
    ] {
        let data = open(apk).read(name).unwrap();
        let step = (data.len() / 700).max(1);
        for i in (0..data.len()).step_by(step) {
            for v in [0x00u8, 0xff, 0x7f, 0x80, data[i].wrapping_add(1)] {
                let mut m = data.clone();
                m[i] = v;
                if name.ends_with(".xml") {
                    if let Ok(doc) = rbapk::XmlDocument::parse(&m) {
                        let _ = doc.to_xml();
                        let _ = doc.dump_tree();
                        let _ = rbapk::ApkManifest::parse(&doc);
                    }
                } else if let Ok(t) = rbapk::ResourceTable::parse(&m) {
                    let c = Config::phone(480, 33);
                    for id in t.all_ids().into_iter().take(500) {
                        let _ = t.resolve(id, &c);
                        let _ = t.entries_for(id);
                    }
                    let _ = t.dump();
                }
            }
        }
        // truncations
        for n in (0..data.len()).step_by((data.len() / 200).max(1)) {
            let _ = rbapk::XmlDocument::parse(&data[..n]);
            let _ = rbapk::ResourceTable::parse(&data[..n]);
        }
    }
}

#[test]
fn mutated_apk_never_panics() {
    // (debug builds verify slowly, so sample the file: dense over the last 4 KiB, which
    // holds the signing block's tail, the central directory and the end record)
    for name in ["rubisco-ime.apk", "rotated-v31.apk", "ec256.apk"] {
        let data = bytes(name);
        let mut positions: Vec<usize> = (0..data.len()).step_by((data.len() / 80).max(1)).collect();
        positions.extend((data.len().saturating_sub(4096)..data.len()).step_by(61));
        for i in positions {
            for v in [0u8, data[i] ^ 0x10] {
                let mut m = data.clone();
                m[i] = v;
                if let Ok(apk) = Apk::from_bytes(m) {
                    let _ = apk.manifest();
                    let _ = apk.signatures();
                    let _ = apk.native_libs();
                    let _ = apk.dex_files();
                    let _ = apk.resources();
                }
            }
        }
        for n in (0..data.len()).step_by((data.len() / 60).max(1)) {
            if let Ok(apk) = Apk::from_bytes(data[..n].to_vec()) {
                let _ = apk.signatures();
            }
        }
    }
}

#[test]
fn bogus_files_are_errors() {
    assert!(Apk::from_bytes(vec![]).is_err());
    assert!(Apk::from_bytes(b"PK\x05\x06".to_vec()).is_err());
    assert!(Apk::from_bytes(vec![0x50; 100_000]).is_err());
    assert!(Apk::open("/definitely/not/here.apk").is_err());
    // a zip that is not an APK
    let apk = open("rubisco-ime.apk");
    assert!(apk.read("nope").is_err());
    assert!(apk.xml("classes.dex").is_err());
}

// ---------------------------------------------------------------------------------------
// classes of APK found in the Android 16 image

#[test]
fn dynamic_reference_label() {
    // a shared-library APK whose label is a dynamic reference (package id 0): aapt2 prints it
    // as a plain `@0x00010000`
    let apk = open("GoogleExtShared.apk");
    let tree = apk.manifest_xml().unwrap().dump_tree();
    assert!(tree.contains("label(0x01010001)=@0x00010000"), "{tree}");
    let m = apk.manifest().unwrap();
    assert!(m.application.label.as_ref().unwrap().is_reference());
    assert!(apk.app_label(&m, &Config::phone(160, 36)).is_some());
}

#[test]
fn grammatical_gender_configs() {
    let apk = open("DeviceConfigServiceResourcesGoogle.apk");
    let t = apk.resources().unwrap().unwrap();
    let quals: Vec<String> = t
        .entries_for(0x7f040000)
        .unwrap()
        .iter()
        .map(|e| e.config.qualifiers())
        .collect();
    for want in ["ar-rXB-feminine", "ar-rXB-masculine", "ar-rXB-neuter"] {
        assert!(quals.iter().any(|q| q == want), "{want} not in {quals:?}");
    }
}

#[test]
fn native_library_names_need_not_start_with_lib() {
    // lib/x86_64/MicrodroidEmptyPayloadJniLib.so: counted since android-16's ApkParsing.cpp
    let n = open("EmptyPayloadApp.apk").native_libs().unwrap();
    assert_eq!(n.abis(), vec!["x86_64"]);
    assert_eq!(n.libs[0].name, "MicrodroidEmptyPayloadJniLib.so");
    assert!(n.libs[0].stored);
}

#[test]
fn unverified_signatures_have_the_same_certificates() {
    for name in NAMES {
        let apk = open(name);
        let (v, u) = (apk.signatures(), apk.signatures_unverified());
        assert!(!u.verified, "{name}");
        assert_eq!(u.schemes, v.schemes, "{name}");
        assert_eq!(u.signers, v.signers, "{name}");
        assert_eq!(u.results.len(), v.results.len(), "{name}");
        for (a, b) in u.results.iter().zip(&v.results) {
            assert_eq!(a.signers.len(), b.signers.len(), "{name} {}", a.scheme);
            for (x, y) in a.signers.iter().zip(&b.signers) {
                assert_eq!(x.certs, y.certs, "{name} {}", a.scheme);
                assert_eq!(x.lineage, y.lineage, "{name} {}", a.scheme);
                assert_eq!(x.lineage_flags, y.lineage_flags, "{name} {}", a.scheme);
                if y.verified {
                    assert_eq!((x.min_sdk, x.max_sdk), (y.min_sdk, y.max_sdk), "{name}");
                }
            }
        }
    }
    // a tampered APK still yields its certificates (nothing is checked)
    let apk = open("rubisco-ime.apk");
    let e = apk.entry("classes.dex").unwrap().clone();
    let off = apk.zip().data_offset(&e).unwrap() as usize + 40;
    let t = tamper("rubisco-ime.apk", |d| d[off] ^= 0x55);
    assert!(!t.signatures().verified);
    assert_eq!(t.signatures_unverified().signers, apk.signatures().signers);
}

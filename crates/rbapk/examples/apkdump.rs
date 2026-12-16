//! `apkdump`: inspect an APK (a small `aapt2 dump badging` / `dump xmltree` / `apksigner verify`).
//!
//! ```text
//! apkdump APK                  summary, aapt2 dump badging style
//! apkdump APK --xmltree NAME   binary XML file as `aapt2 dump xmltree` (default AndroidManifest.xml)
//! apkdump APK --xml NAME       binary XML file as textual XML
//! apkdump APK --resources      resources.arsc dump
//! apkdump APK --sig            signature schemes, signer certificates, verification
//! apkdump APK --zip            zip entries (like `unzip -l`)
//! apkdump APK --libs           native libraries
//! ```

use rbapk::config::Config;
use rbapk::manifest::HasAttributes;
use rbapk::{Apk, Value};

fn q(s: &str) -> String {
    s.replace('\'', "\\'")
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(path) = args.first() else {
        eprintln!(
            "usage: apkdump APK [--xmltree [NAME]|--xml [NAME]|--resources|--sig|--zip|--libs]"
        );
        std::process::exit(2);
    };
    let apk = match Apk::open(path) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{path}: {e}");
            std::process::exit(1);
        }
    };
    let opt = args.get(1).map(|s| s.as_str());
    let name = args
        .get(2)
        .map(|s| s.as_str())
        .unwrap_or("AndroidManifest.xml");
    let r: Result<(), rbapk::Error> = (|| {
        match opt {
            Some("--xmltree") => print!("{}", apk.xml(name)?.dump_tree()),
            Some("--attrs") => {
                fn walk(e: &rbapk::axml::Element) {
                    for a in &e.attributes {
                        println!("{} {}={:?} raw={:?}", e.name, a.name, a.value, a.raw);
                    }
                    for c in e.elements() {
                        walk(c);
                    }
                }
                walk(&apk.xml(name)?.root)
            }
            Some("--xml") => print!("{}", apk.xml(name)?.to_xml()),
            Some("--resources") => match apk.resources()? {
                Some(t) => print!("{}", t.dump()),
                None => println!("(no resources.arsc)"),
            },
            Some("--zip") => {
                for e in apk.entries() {
                    println!(
                        "{:>10} {:>10} {} {}",
                        e.size,
                        e.compressed_size,
                        if e.is_stored() { "stor" } else { "defl" },
                        e.name
                    );
                }
            }
            Some("--libs") => {
                for l in apk.native_libs()?.libs {
                    println!(
                        "{} stored={} offset={} 4k={} 16k={} size={}",
                        l.path, l.stored, l.data_offset, l.aligned_4k, l.aligned_16k, l.size
                    );
                }
            }
            Some("--sig") => {
                let s = apk.signatures();
                println!(
                    "schemes: {}",
                    s.schemes
                        .iter()
                        .map(|x| x.to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                );
                println!("verified: {}", s.verified);
                for r in &s.results {
                    println!(
                        "{}: verified={} signers={}",
                        r.scheme,
                        r.verified,
                        r.signers.len()
                    );
                    for (i, sg) in r.signers.iter().enumerate() {
                        for (j, c) in sg.certs.iter().enumerate() {
                            let cert = rbapk::der::parse_certificate(c).ok();
                            println!(
                                "  signer #{i} cert #{j}: sha256={} subject={}",
                                rbapk::error::hex_digest(c),
                                cert.map(|c| rbapk::der::name_to_string(&c.subject))
                                    .unwrap_or_default()
                            );
                        }
                        if !sg.signature_algorithms.is_empty() {
                            println!(
                                "  signer #{i} algorithms: {}",
                                sg.signature_algorithms
                                    .iter()
                                    .map(|a| format!("0x{a:04x}"))
                                    .collect::<Vec<_>>()
                                    .join(",")
                            );
                        }
                        if !sg.lineage.is_empty() {
                            println!("  lineage of {} certificates", sg.lineage.len());
                        }
                    }
                }
                for e in &s.errors {
                    println!("error: {e}");
                }
                for n in &s.notes {
                    println!("note: {n}");
                }
            }
            _ => summary(&apk)?,
        }
        Ok(())
    })();
    if let Err(e) = r {
        eprintln!("{path}: {e}");
        std::process::exit(1);
    }
}

fn summary(apk: &Apk) -> Result<(), rbapk::Error> {
    let m = apk.manifest()?;
    let dpi: u16 = std::env::var("APKDUMP_DPI")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(160);
    let sdk: u16 = std::env::var("APKDUMP_SDK")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(36);
    let cfg = Config::phone(dpi, sdk).with_locale("en-US");
    let vname = m
        .version_name
        .as_ref()
        .and_then(|v| apk.string(v, &cfg))
        .unwrap_or_default();
    print!(
        "package: name='{}' versionCode='{}' versionName='{}'",
        m.package,
        m.version_code,
        q(&vname)
    );
    if let Some(v) = &m.platform_build_version_name {
        print!(" platformBuildVersionName='{v}'");
    }
    if let Some(v) = &m.platform_build_version_code {
        print!(" platformBuildVersionCode='{v}'");
    }
    if let Some(v) = m.compile_sdk_version {
        print!(" compileSdkVersion='{v}'");
    }
    if let Some(v) = &m.compile_sdk_version_codename {
        print!(" compileSdkVersionCodename='{v}'");
    }
    println!();
    if let Some(s) = &m.split {
        println!("split: name='{s}'");
    }
    if let Some(s) = &m.config_for_split {
        println!("configForSplit: '{s}'");
    }
    if let Some(s) = &m.shared_user_id {
        println!("sharedUserId: '{s}'");
    }
    if let Some(v) = m.uses_sdk.min.version {
        println!("minSdkVersion:'{v}'");
    }
    if let Some(c) = &m.uses_sdk.min.codename {
        println!("minSdkVersion:'{c}'");
    }
    if m.uses_sdk.target.is_set() {
        match (&m.uses_sdk.target.version, &m.uses_sdk.target.codename) {
            (Some(v), _) => println!("targetSdkVersion:'{v}'"),
            (_, Some(c)) => println!("targetSdkVersion:'{c}'"),
            _ => {}
        }
    }
    if let Some(v) = m.uses_sdk.max {
        println!("maxSdkVersion:'{v}'");
    }
    for p in &m.uses_permissions {
        match p.max_sdk_version {
            Some(max) => println!("uses-permission: name='{}' maxSdkVersion='{max}'", p.name),
            None => println!("uses-permission: name='{}'", p.name),
        }
    }
    for p in &m.permissions {
        println!(
            "permission: name='{}' protectionLevel=0x{:x}",
            p.name, p.protection_level
        );
    }
    let a = &m.application;
    let label = a
        .label
        .as_ref()
        .and_then(|v| apk.string(v, &cfg))
        .unwrap_or_default();
    if a.label.is_some() {
        println!("application-label:'{}'", q(&label));
    }
    let icon = apk.app_icon(&m, &cfg, false).unwrap_or_default();
    println!("application: label='{}' icon='{}'", q(&label), icon);
    if a.debuggable {
        println!("application-debuggable");
    }
    for act in m.launcher_activities() {
        let l = act
            .label
            .as_ref()
            .and_then(|v| apk.string(v, &cfg))
            .unwrap_or_default();
        // aapt2 only lists real activities as launchable; Android also launches aliases
        let kind = if act.is_alias {
            "launchable-alias"
        } else {
            "launchable-activity"
        };
        println!("{kind}: name='{}'  label='{}' icon=''", act.name, q(&l));
    }
    for act in &a.activities {
        println!(
            "activity: name='{}' exported={} filters={}",
            act.name,
            act.exported,
            act.intent_filters.len()
        );
    }
    for x in &a.activity_aliases {
        println!(
            "activity-alias: name='{}' target='{}' exported={}",
            x.name,
            x.target_activity.as_deref().unwrap_or(""),
            x.exported
        );
    }
    for s in &a.services {
        println!(
            "service: name='{}' exported={} fgsType={:?}",
            s.name,
            s.exported,
            rbapk::manifest::foreground_service_type_names(s.foreground_service_type)
        );
    }
    for r in &a.receivers {
        println!("receiver: name='{}' exported={}", r.name, r.exported);
    }
    for p in &a.providers {
        println!(
            "provider: name='{}' authorities='{}' exported={}",
            p.name,
            p.authorities.join(";"),
            p.exported
        );
    }
    for f in &m.uses_features {
        match (&f.name, f.gl_es_version) {
            (Some(n), _) => println!(
                "uses-feature{}: name='{n}'",
                if f.required { "" } else { "-not-required" }
            ),
            (None, Some(v)) => println!("uses-gl-es: '0x{v:x}'"),
            _ => {}
        }
    }
    for l in &m.uses_libraries {
        println!(
            "uses-library{}:'{}'",
            if l.required { "" } else { "-not-required" },
            l.name
        );
    }
    for l in &m.uses_native_libraries {
        println!(
            "uses-native-library{}:'{}'",
            if l.required { "" } else { "-not-required" },
            l.name
        );
    }
    let libs = apk.native_libs()?;
    if !libs.is_empty() {
        println!(
            "native-code: {}",
            libs.abis()
                .iter()
                .map(|a| format!("'{a}'"))
                .collect::<Vec<_>>()
                .join(" ")
        );
    }
    let dex = apk.dex_files()?;
    println!("dex: {} file(s), hasCode={}", dex.len(), a.has_code);
    for w in &m.warnings {
        println!("warning: {w}");
    }
    let _ = Value::Null(0);
    let _ = a.attr("name");
    Ok(())
}

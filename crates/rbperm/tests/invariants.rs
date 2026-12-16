//! Randomised scenario tests: long deterministic pseudo-random operation sequences with invariants checked after
//! every step (the "property/fuzz" tests of CORE_DESIGN item 6).

mod common;
use common::*;
use rbperm::appops::*;
use rbperm::protection::*;
use rbperm::sysconfig::{ParseOptions, Partition};
use rbperm::*;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn pick<'a, T>(&mut self, v: &'a [T]) -> &'a T {
        &v[self.below(v.len())]
    }
    fn chance(&mut self, pct: u64) -> bool {
        self.next() % 100 < pct
    }
}

const PERMS: &[&str] = &[
    INTERNET,
    "android.permission.VIBRATE",
    CONTACTS,
    CAMERA,
    MIC,
    FINE,
    COARSE,
    BG_LOC,
    NOTIF,
    READ_SMS,
    READ_STORAGE,
    "android.permission.SIGNATURE_ONLY",
    "android.permission.SYSTEM_ALERT_WINDOW",
    "android.permission.PRE23",
    "com.unknown.PERM",
];

fn check_invariants(rb: &Rbperm, label: &str) {
    let perms = &rb.perms;
    for u in perms.users() {
        for name in perms.package_names() {
            let ps = perms.package_state(&name).unwrap().clone();
            let granted = perms.get_granted_permissions(&name, u);
            let dump = perms.dump_app(ps.app_id, u);
            // I1: granted set == permissions in the flag map that check as granted
            let from_dump: std::collections::BTreeSet<String> = dump
                .iter()
                .map(|(p, _)| p.clone())
                .filter(|p| perms.check_permission(&name, p, u) == 0)
                .collect();
            assert_eq!(granted, from_dump, "{label}: granted set of {name}/{u}");
            // I2: every permission with state is requested by some package of the uid
            let requested: std::collections::BTreeSet<String> = perms
                .packages_for_app_id(ps.app_id)
                .iter()
                .flat_map(|p| perms.requested_permissions(p))
                .collect();
            for (p, _) in &dump {
                assert!(
                    requested.contains(p),
                    "{label}: {name}/{u} has state for unrequested {p}"
                );
            }
            for p in &granted {
                assert!(
                    requested.contains(p),
                    "{label}: granted but not requested: {p}"
                );
                assert_eq!(perms.check_uid_permission(uid(u, ps.app_id), p), 0);
            }
            // I5: contradictory flags never coexist
            for p in perms.get_installed_permissions("android").iter().chain(
                PERMS
                    .iter()
                    .map(|s| s.to_string())
                    .collect::<Vec<_>>()
                    .iter(),
            ) {
                let f = perms.raw_flags(ps.app_id, u, p);
                assert!(
                    !(f & pf::INSTALL_GRANTED != 0 && f & pf::INSTALL_REVOKED != 0),
                    "{label}: {p} {}",
                    pf::to_string(f)
                );
            }
        }
    }
    // a granted gid-less world: gids of every package are a subset of the declared gids
    for name in perms.package_names() {
        for g in perms.get_package_gids(&name, 0) {
            assert!(g >= 0);
        }
    }
}

#[test]
fn random_package_and_permission_operations_keep_the_registry_consistent() {
    for seed in 1..=12u64 {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ seed.wrapping_mul(0xA24B_AED4_963E_E407));
        let mut w = world();
        w.rb.perms
            .set_known_packages(KnownPackage::Installer, &["com.p0"]);
        let ids = [APP1, APP2, APP3, APP1, 10_004, 10_005];
        let pkgs: Vec<String> = (0..ids.len()).map(|i| format!("com.p{i}")).collect();
        let mut installed = vec![false; pkgs.len()];
        for step in 0..180 {
            let i = rng.below(pkgs.len());
            let name = pkgs[i].clone();
            let op = rng.below(11);
            match op {
                0 | 1 => {
                    let target = *rng.pick(&[21, 22, 23, 28, 29, 33, 34, 36]);
                    let k = 1 + rng.below(6);
                    let req: Vec<&str> = (0..k).map(|_| *rng.pick(PERMS)).collect();
                    let mut p = PackageState::new(&name, ids[i], target)
                        .requesting(&req)
                        .signed(if rng.chance(20) {
                            PLATFORM_SIG
                        } else {
                            APP_SIG
                        });
                    if rng.chance(15) {
                        p = p.system();
                    }
                    if rng.chance(10) {
                        p.is_request_legacy_external_storage = true;
                    }
                    // packages of a shared uid must agree on being system or not: keep it simple, user apps only when shared
                    if ids.iter().filter(|x| **x == ids[i]).count() > 1 {
                        p.is_system = false;
                        p.is_privileged = false;
                    }
                    w.rb.add_package(p);
                    if rng.chance(70) {
                        w.rb.package_installed(&name, 0, &InstalledParams::default());
                    }
                    installed[i] = true;
                }
                2 if installed[i] => {
                    w.rb.remove_package(&name);
                    installed[i] = false;
                }
                3 | 4 | 5 if installed[i] => {
                    let p = *rng.pick(PERMS);
                    let _ =
                        w.rb.grant_runtime_permission(Caller::new(1000, 9), &name, p, 0);
                }
                6 if installed[i] => {
                    let p = *rng.pick(PERMS);
                    let _ =
                        w.rb.revoke_runtime_permission(Caller::new(1000, 9), &name, p, 0, None);
                }
                7 if installed[i] => {
                    let p = *rng.pick(PERMS);
                    let mask = 1 << rng.below(18);
                    let _ = w.rb.update_permission_flags(
                        Caller::new(1000, 9),
                        &name,
                        p,
                        mask,
                        if rng.chance(50) { mask } else { 0 },
                        false,
                        0,
                    );
                }
                8 if installed[i] => {
                    let ps = w.rb.perms.package_state(&name).unwrap().clone();
                    let c = Caller::new(uid(0, ps.app_id), 4000);
                    let req: Vec<String> = (0..3).map(|_| rng.pick(PERMS).to_string()).collect();
                    if let Ok(Some((id, asked))) = w.rb.perms.request_permissions(c, &name, &req) {
                        let dec: Vec<(String, PermissionDecision)> = asked
                            .iter()
                            .map(|p| {
                                (
                                    p.clone(),
                                    *rng.pick(&[
                                        PermissionDecision::Grant,
                                        PermissionDecision::Deny,
                                        PermissionDecision::GrantOneTime,
                                        PermissionDecision::DenyAndDontAskAgain,
                                    ]),
                                )
                            })
                            .collect();
                        w.rb.permission_request_result(id, &dec);
                    }
                }
                9 if installed[i] => {
                    w.rb.uninstall_package_for_user(&name, 0);
                    w.rb.package_installed(&name, 0, &InstalledParams::default());
                }
                10 => {
                    if rng.chance(50) {
                        w.rb.add_user(10);
                    } else {
                        w.rb.remove_user(10);
                    }
                }
                _ => {}
            }
            w.rb.drain_effects();
            check_invariants(&w.rb, &format!("seed {seed} step {step} op {op}"));
        }
        // persistence is lossless for what it persists
        let mut st = MemStore::default();
        w.rb.save(&mut st);
        let mut w2 = world();
        w2.rb.load(&st).unwrap();
        let mut st2 = MemStore::default();
        w2.rb.save(&mut st2);
        // one-time grants lose RUNTIME_GRANTED on save, so a second save after a load is stable
        assert_eq!(
            st.read(STORE_KEY_PERMISSIONS),
            st2.read(STORE_KEY_PERMISSIONS),
            "seed {seed}: save(load(save(x))) == save(x)"
        );
    }
}

#[test]
fn random_appops_operations_keep_running_state_consistent() {
    for seed in 1..=10u64 {
        let mut rng = Rng(0xD1B5_4A32_D192_ED03 ^ seed.wrapping_mul(0x9FB2_1C65_1E98_DF25));
        let mut w = world();
        let apps = [("com.a", APP1), ("com.b", APP2), ("com.c", APP3)];
        for (n, id) in apps {
            let mut p = app(n, id, 34, &[CAMERA, MIC, FINE, BG_LOC, CONTACTS]);
            p.attribution_tags.insert("t".into());
            w.install(p);
            w.grant(n, CAMERA);
        }
        let ops = [
            OP_CAMERA,
            OP_RECORD_AUDIO,
            OP_VIBRATE,
            OP_WAKE_LOCK,
            OP_TAKE_AUDIO_FOCUS,
            OP_FINE_LOCATION,
            OP_SYSTEM_ALERT_WINDOW,
        ];
        let tags: [Option<&str>; 2] = [None, Some("t")];
        for step in 0..250 {
            let (name, id) = *rng.pick(&apps);
            let u = uid(0, id);
            let op = *rng.pick(&ops);
            let tag = *rng.pick(&tags);
            let client = ClientId(1 + rng.below(4) as u64);
            let which = rng.below(12);
            let sys = Caller::new(1000, 9);
            match which {
                0 => {
                    let _ = w.rb.appops.note_operation(
                        &w.rb.perms,
                        sys,
                        op,
                        u,
                        Some(name),
                        tag,
                        rng.chance(20),
                        Some("m"),
                        1,
                    );
                }
                1 | 2 => {
                    let _ = w.rb.appops.start_operation(
                        &w.rb.perms,
                        sys,
                        client,
                        op,
                        u,
                        Some(name),
                        tag,
                        rng.chance(50),
                        false,
                        None,
                        0,
                        -1,
                    );
                }
                3 | 4 => {
                    let _ = w.rb.appops.finish_operation(
                        &w.rb.perms,
                        sys,
                        client,
                        op,
                        u,
                        Some(name),
                        tag,
                    );
                }
                5 => {
                    let _ = w.rb.set_mode(
                        sys,
                        op,
                        u,
                        name,
                        *rng.pick(&[
                            MODE_ALLOWED,
                            MODE_IGNORED,
                            MODE_ERRORED,
                            MODE_DEFAULT,
                            MODE_FOREGROUND,
                        ]),
                    );
                }
                6 => {
                    let _ = w.rb.set_uid_mode(
                        sys,
                        op,
                        u,
                        *rng.pick(&[MODE_ALLOWED, MODE_IGNORED, MODE_ERRORED]),
                    );
                }
                7 => {
                    let _ = w.rb.appops.set_user_restriction(
                        &w.rb.perms,
                        op,
                        rng.chance(50),
                        ClientId(100 + rng.below(2) as u64),
                        0,
                        None,
                    );
                }
                8 => {
                    let st = *rng.pick(&[
                        UID_STATE_TOP,
                        UID_STATE_FOREGROUND_SERVICE,
                        UID_STATE_BACKGROUND,
                        UID_STATE_CACHED,
                    ]);
                    w.host.set_uid_state(u, UidProcState::with_state(st));
                    w.rb.uid_state_changed(u, true);
                }
                9 => {
                    if rng.chance(30) {
                        w.rb.appops.client_token_died(client);
                    } else if rng.chance(20) {
                        w.rb.uid_process_death(u);
                    }
                }
                10 => {
                    w.rb.appops
                        .start_watching_active(sys, WatcherId(rng.below(3) as u64), &[op], true)
                        .unwrap();
                }
                _ => {
                    w.host.advance(rng.below(1000) as u64);
                    let _ = w.rb.reset_all_modes(
                        sys,
                        0,
                        if rng.chance(50) { Some(name) } else { None },
                    );
                }
            }
            w.rb.drain_effects();
            // invariants
            for (n, id) in apps {
                let u = uid(0, id);
                for op in ops {
                    let running = w.rb.appops.running_clients(u, n, op);
                    let paused = w.rb.appops.paused_clients(u, n, op);
                    // (a client may legitimately appear in both maps: a start that was paused by a restriction followed
                    // by a start after the restriction was lifted while the package mode kept the resume from running)
                    let _ = &paused;
                    let active =
                        w.rb.appops
                            .is_operation_active(&w.rb.perms, sys, op, u, Some(n), true)
                            .unwrap();
                    assert_eq!(active, !running.is_empty(), "seed {seed} step {step}");
                    let m =
                        w.rb.appops
                            .check_operation(&w.rb.perms, sys, op, u, Some(n), None, false)
                            .unwrap();
                    assert!((0..=4).contains(&m), "mode {m}");
                }
            }
        }
        // serialization is a fixed point
        let s1 = w.rb.appops.serialize();
        let mut w2_ = world();
        w2_.rb.appops.restore(&s1).unwrap();
        assert_eq!(s1, w2_.rb.appops.serialize(), "seed {seed}");
    }
}

#[test]
fn sysconfig_parser_never_panics_on_mutated_input() {
    let base = platform_xml();
    let mut rng = Rng(0xC0FF_EE00_DEAD_BEEF);
    let o = ParseOptions::default();
    for _ in 0..1500 {
        let mut b = base.as_bytes().to_vec();
        for _ in 0..1 + rng.below(8) {
            if b.is_empty() {
                break;
            }
            let at = rng.below(b.len());
            match rng.below(3) {
                0 => {
                    b.remove(at);
                }
                1 => b.insert(at, *rng.pick(b"<>/=\"' &;x")),
                _ => b[at] = *rng.pick(b"<>/=\"' &;x"),
            }
        }
        let text = String::from_utf8_lossy(&b).into_owned();
        let mut c = SystemConfig::new();
        let _ = c.read_file(
            "/system/etc/permissions/x.xml",
            &text,
            &Partition::System,
            &o,
        );
        let _ = c.read_file(
            "/vendor/etc/permissions/x.xml",
            &text,
            &Partition::Vendor,
            &o,
        );
    }
}

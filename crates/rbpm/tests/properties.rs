//! Property / fuzz style tests: random operation sequences keep the database consistent; the parsers
//! never panic on garbage; matching functions obey their algebraic properties.

use rbpm::consts::*;
use rbpm::intent::*;
use rbpm::json::Json;
use rbpm::model::*;
use rbpm::settings::*;
use rbpm::signing::*;
use rbpm::testing::*;
use rbpm::{Caller, Config};
use std::collections::{BTreeMap, BTreeSet};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn pick<'a, T>(&mut self, v: &'a [T]) -> &'a T {
        &v[self.below(v.len() as u64) as usize]
    }
    fn string(&mut self, alphabet: &str, max: usize) -> String {
        let a: Vec<char> = alphabet.chars().collect();
        (0..self.below(max as u64 + 1)).map(|_| a[self.below(a.len() as u64) as usize]).collect()
    }
}

const SYS: Caller = Caller { uid: 1000, pid: 0 };

fn check_invariants(e: &TestEnv) {
    let s = e.pm.settings();
    let mut ids: BTreeMap<i32, String> = BTreeMap::new();
    for (name, ps) in &s.packages {
        assert_eq!(&ps.name, name);
        match &ps.shared_user {
            Some(su) => {
                let sus = s.shared_users.get(su).unwrap_or_else(|| panic!("{name}: shared user {su} missing"));
                assert_eq!(sus.app_id, ps.app_id, "{name} shares the uid of {su}");
                assert!(sus.packages.contains(name), "{su} lists its member {name}");
            }
            None => {
                if ps.app_id >= FIRST_APPLICATION_UID {
                    assert!(ids.insert(ps.app_id, name.clone()).is_none(), "uid {} used by {} and {}", ps.app_id, name, ids[&ps.app_id]);
                }
                assert_eq!(s.owner_of_app_id(ps.app_id), Some(&IdOwner::Package(name.clone())), "{name}");
            }
        }
        assert!(ps.app_id >= FIRST_APPLICATION_UID && ps.app_id <= LAST_APPLICATION_UID || ps.app_id < FIRST_APPLICATION_UID, "{name}: {}", ps.app_id);
    }
    for (su, sus) in &s.shared_users {
        for m in &sus.packages {
            assert_eq!(s.packages.get(m).and_then(|p| p.shared_user.clone()).as_deref(), Some(su.as_str()), "{su} lists {m}");
        }
        if sus.app_id >= FIRST_APPLICATION_UID {
            assert_eq!(s.owner_of_app_id(sus.app_id), Some(&IdOwner::SharedUser(su.clone())));
            assert!(!sus.packages.is_empty() || !sus.disabled_packages.is_empty(), "empty shared user {su} was not pruned");
        }
    }
    // listings agree with point queries and have no duplicates
    let listed = e.pm.get_installed_packages(SYS, 0, 0);
    let names: Vec<&str> = listed.iter().map(|p| p.package_name.as_str()).collect();
    let uniq: BTreeSet<&str> = names.iter().copied().collect();
    assert_eq!(names.len(), uniq.len());
    for p in &listed {
        let single = e.pm.get_package_info(SYS, &p.package_name, 0, 0).unwrap();
        assert_eq!(single.version_code, p.version_code);
        assert_eq!(e.pm.get_package_uid(SYS, &p.package_name, 0, 0), p.application_info.as_ref().unwrap().uid);
    }
    // settings JSON round trip
    let j = s.to_json();
    assert_eq!(Settings::from_json(&Json::parse(&j.to_string_pretty()).unwrap()).to_json(), j);
}

#[test]
fn random_operation_sequences_keep_the_database_consistent() {
    for seed in 1..=12u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E3779B97F4A7C15) | 1);
        let mut cfg = Config::default();
        cfg.users = vec![0, 10];
        let mut e = TestEnv::with_config(cfg);
        e.put_system_app("/system/app", &PkgBuilder::new("com.sys.one").launcher_activity("com.sys.one.M").build());
        e.put_system_app("/system/priv-app", &PkgBuilder::new("com.sys.two").shared_user("android.uid.system").signed_by(b"PLATFORM").build());
        e.boot();
        let pool = ["com.p.a", "com.p.b", "com.p.c", "com.p.d", "com.p.e", "com.sys.one"];
        let signers: [&[u8]; 2] = [b"S1", b"S2"];
        let mut ok_installs = 0;
        for step in 0..60 {
            let name = *rng.pick(&pool);
            match rng.below(10) {
                0..=3 => {
                    let mut b = PkgBuilder::new(name).version(1 + rng.below(5) as i64).signed_by(rng.pick(&signers)).launcher_activity(&format!("{name}.M"));
                    if rng.below(3) == 0 {
                        b = b.shared_user(if rng.below(2) == 0 { "com.shared.x" } else { "com.shared.y" });
                    }
                    if rng.below(4) == 0 {
                        b = b.native_lib(if rng.below(2) == 0 { "arm64-v8a" } else { "x86_64" }, "lib.so");
                    }
                    let user = *rng.pick(&[USER_ALL, 0, 10]);
                    let r = e.install_with(&b.build(), &[], |p| p.user_id = user);
                    if r.ok() {
                        ok_installs += 1;
                    } else {
                        assert!(r.return_code < 0, "step {step}: {r:?}");
                    }
                }
                4 | 5 => {
                    let flags = *rng.pick(&[0, DELETE_KEEP_DATA, DELETE_ALL_USERS, DELETE_SYSTEM_APP, DELETE_KEEP_DATA | DELETE_ALL_USERS]);
                    let user = *rng.pick(&[USER_ALL, 0, 10]);
                    e.pm.delete_package(SYS, name, -1, user, flags);
                }
                6 => {
                    let _ = e.pm.set_application_enabled_setting(SYS, name, *rng.pick(&[0, 1, 2, 3, 4]), DONT_KILL_APP, 0, None);
                }
                7 => {
                    let _ = e.pm.set_application_hidden_setting(SYS, name, rng.below(2) == 0, 0);
                    let _ = e.pm.set_package_stopped_state(SYS, name, rng.below(2) == 0, 0);
                }
                8 => {
                    e.pm.install_existing_package(SYS, name, 10, 0, INSTALL_REASON_USER);
                }
                _ => {
                    e.reboot();
                    e.boot();
                }
            }
            check_invariants(&e);
        }
        // a final reboot preserves the visible state
        let before: Vec<(String, i64, i32)> = e.pm.get_installed_packages(SYS, MATCH_UNINSTALLED_PACKAGES, 0).iter().map(|p| (p.package_name.clone(), p.version_code, p.application_info.as_ref().unwrap().uid)).collect();
        e.reboot();
        e.boot();
        let after: Vec<(String, i64, i32)> = e.pm.get_installed_packages(SYS, MATCH_UNINSTALLED_PACKAGES, 0).iter().map(|p| (p.package_name.clone(), p.version_code, p.application_info.as_ref().unwrap().uid)).collect();
        let (mut b, mut a) = (before.clone(), after.clone());
        b.sort();
        a.sort();
        assert_eq!(b, a, "seed {seed}");
        check_invariants(&e);
        assert!(ok_installs > 0, "seed {seed} never installed anything");
    }
}

#[test]
fn json_parser_never_panics_on_garbage_and_round_trips_structures() {
    let mut rng = Rng(0xDEADBEEF);
    for _ in 0..3000 {
        let s = rng.string("{}[]\",:0123456789-tfnul\\ \n\u{e9}", 40);
        let _ = Json::parse(&s);
    }
    fn gen_json(rng: &mut Rng, depth: u32) -> Json {
        match rng.below(if depth > 3 { 4 } else { 6 }) {
            0 => Json::Null,
            1 => Json::Bool(rng.below(2) == 0),
            2 => Json::Int(rng.next() as i64),
            3 => Json::Str(rng.string("abc\"\\\n\t\u{1}é😀 /", 8)),
            4 => Json::Arr((0..rng.below(4)).map(|_| gen_json(rng, depth + 1)).collect()),
            _ => {
                let mut m = BTreeMap::new();
                for _ in 0..rng.below(4) {
                    m.insert(rng.string("abcde", 4), gen_json(rng, depth + 1));
                }
                Json::Obj(m)
            }
        }
    }
    for _ in 0..500 {
        let j = gen_json(&mut rng, 0);
        assert_eq!(Json::parse(&j.to_compact()).unwrap(), j);
        assert_eq!(Json::parse(&j.to_string_pretty()).unwrap(), j);
    }
}

#[test]
fn uri_and_pattern_matchers_never_panic() {
    let mut rng = Rng(42);
    for _ in 0..5000 {
        let s = rng.string("abc:/?#@%0123456789.*[]{}+-\\ _é", 30);
        let u = Uri::parse(&s);
        let _ = (u.scheme(), u.host.clone(), u.port, u.path.clone());
        for kind in [PATTERN_LITERAL, PATTERN_PREFIX, PATTERN_SIMPLE_GLOB, PATTERN_ADVANCED_GLOB, PATTERN_SUFFIX] {
            let pat = rng.string("abc.*[]{},+-\\0123^", 10);
            let _ = PatternMatcher::new(&pat, kind).matches(&s);
        }
        let f = IntentFilter::new().action("a").scheme("http").authority(&rng.string("ab*.", 5), None).path("/x", PATTERN_PREFIX);
        let _ = f.matches(Some("a"), None, Some("http"), Some(&u), &[]);
    }
}

#[test]
fn pattern_properties() {
    let mut rng = Rng(7);
    for _ in 0..2000 {
        let lit = rng.string("abcxyz/_-09", 12);
        // literal / prefix / suffix / simple glob without specials all match the string itself
        for kind in [PATTERN_LITERAL, PATTERN_PREFIX, PATTERN_SIMPLE_GLOB, PATTERN_SUFFIX, PATTERN_ADVANCED_GLOB] {
            assert!(PatternMatcher::new(&lit, kind).matches(&lit), "{kind} {lit:?}");
        }
        // `.*` matches anything, with a suffix after it only strings containing the suffix char
        let other = rng.string("abcxyz/_-09", 12);
        assert!(PatternMatcher::new(".*", PATTERN_SIMPLE_GLOB).matches(&other));
        assert!(PatternMatcher::new(&format!("{lit}.*"), PATTERN_SIMPLE_GLOB).matches(&format!("{lit}{other}")));
        assert!(PatternMatcher::new(&lit, PATTERN_PREFIX).matches(&format!("{lit}{other}")));
        assert!(PatternMatcher::new(&lit, PATTERN_SUFFIX).matches(&format!("{other}{lit}")));
        if other != lit {
            assert!(!PatternMatcher::new(&lit, PATTERN_LITERAL).matches(&other));
        }
    }
}

#[test]
fn filter_match_is_monotonic_in_intent_categories_and_actions() {
    let mut rng = Rng(99);
    let cats = ["c1", "c2", "c3", "c4"];
    for _ in 0..2000 {
        let mut f = IntentFilter::new().action("A");
        for c in &cats {
            if rng.below(2) == 0 {
                f = f.category(c);
            }
        }
        // a subset of the filter's categories always matches; one category outside it never does
        let sub: Vec<String> = f.categories.iter().filter(|_| rng.below(2) == 0).cloned().collect();
        assert!(f.matches(Some("A"), None, None, None, &sub) >= 0);
        if let Some(out) = cats.iter().find(|c| !f.has_category(c)) {
            let mut bad = sub.clone();
            bad.push(out.to_string());
            assert_eq!(f.matches(Some("A"), None, None, None, &bad), NO_MATCH_CATEGORY);
        }
        assert_eq!(f.matches(Some("B"), None, None, None, &sub), NO_MATCH_ACTION);
    }
}

#[test]
fn resolve_results_are_sorted_and_unique_for_random_filter_sets() {
    let mut rng = Rng(5);
    for round in 0..40 {
        let mut e = TestEnv::new();
        e.boot();
        let n = 2 + rng.below(6);
        for i in 0..n {
            let mut b = PkgBuilder::new(&format!("com.r{round}.p{i}"));
            for j in 0..1 + rng.below(3) {
                let mut f = IntentFilter::new().action("com.x.A").priority(rng.below(5) as i32 - 2);
                if rng.below(2) == 0 {
                    f = f.category(CATEGORY_DEFAULT);
                }
                if rng.below(3) == 0 {
                    f = f.scheme("https");
                    if rng.below(2) == 0 {
                        f = f.authority("x.org", None);
                    }
                }
                b = b.activity(&format!("com.r{round}.p{i}.A{j}"), true, &[f]);
            }
            e.must_install(&b.build());
        }
        for intent in [Intent::new("com.x.A"), Intent::new("com.x.A").with_data("https://x.org/"), Intent::new("com.x.A").with_data("https://other.org/").with_category(CATEGORY_DEFAULT)] {
            for flags in [0, MATCH_DEFAULT_ONLY] {
                let r = e.pm.query_intent_activities(SYS, &intent, None, flags, 0);
                let comps: BTreeSet<_> = r.iter().map(|x| x.component_name().unwrap()).collect();
                assert_eq!(comps.len(), r.len(), "a component appears once");
                for w in r.windows(2) {
                    assert!(rbpm::resolve::resolve_priority_cmp(&w[0], &w[1]) != std::cmp::Ordering::Greater);
                }
                if flags & MATCH_DEFAULT_ONLY != 0 {
                    assert!(r.iter().all(|x| x.is_default));
                }
                // resolveIntent returns the head when it strictly outranks the rest, else a chooser or a preference
                if let Some(best) = e.pm.resolve_intent(SYS, &intent, None, flags, 0) {
                    if r.len() == 1 {
                        assert_eq!(best.component_name(), r[0].component_name());
                    }
                    assert_eq!(best.is_resolver, r.len() > 1 && r[0].priority == r[1].priority && r[0].is_default == r[1].is_default);
                } else {
                    assert!(r.is_empty());
                }
            }
        }
    }
}

#[test]
fn signing_details_properties() {
    let mut rng = Rng(3);
    let certs: [&[u8]; 5] = [b"c0", b"c1", b"c2", b"c3", b"c4"];
    for _ in 0..1000 {
        let n = 1 + rng.below(4) as usize;
        let start = rng.below(2) as usize;
        let lin: Vec<&[u8]> = certs[start..start + n].to_vec();
        let a = SigningDetails::lineage(&lin);
        // every ancestor is an ancestor-or-self, the signer is not a strict ancestor of itself
        for c in &lin {
            assert!(a.has_ancestor_or_self(&SigningDetails::single(c)));
        }
        assert!(!a.has_ancestor(&SigningDetails::single(lin[n - 1])));
        if n > 1 {
            assert!(a.has_ancestor(&SigningDetails::single(lin[0])));
            assert!(!SigningDetails::single(lin[0]).has_ancestor_or_self(&a));
        }
        // a prefix lineage shares an ancestor with the full one, in both directions
        let p = SigningDetails::lineage(&lin[..1 + rng.below(n as u64) as usize]);
        assert!(a.has_common_ancestor(&p) && p.has_common_ancestor(&a));
        // json round trip
        assert_eq!(SigningDetails::from_json(&a.to_json()), a);
        // check_capability with all caps along a lineage
        assert!(a.check_capability(&SigningDetails::single(lin[0]), cap::INSTALLED_DATA));
    }
}

#[test]
fn parsed_package_json_round_trip_for_random_packages() {
    let mut rng = Rng(11);
    for i in 0..200 {
        let mut b = PkgBuilder::new(&format!("com.fuzz.p{i}")).version(rng.below(1000) as i64).signed_by(rng.string("ab", 3).as_bytes());
        for j in 0..rng.below(4) {
            let mut f = IntentFilter::new().action(&rng.string("abc.", 8)).category(&rng.string("xyz", 4)).priority(rng.below(10) as i32 - 5);
            if rng.below(2) == 0 {
                f = f.scheme(&rng.string("abc", 4)).authority(&rng.string("a.b*", 6), if rng.below(2) == 0 { Some("80") } else { None }).path(&rng.string("/ab", 5), rng.below(5) as i32);
            }
            if rng.below(2) == 0 {
                f = f.mime(&rng.string("a/*b", 5));
            }
            b = b.activity(&format!("A{j}"), rng.below(2) == 0, &[f]);
        }
        b = b.queries_intent(Intent::new(&rng.string("abc.", 6)).with_data(&format!("{}://{}/", rng.string("abc", 3), rng.string("ab", 3))));
        let p = b.build();
        assert_eq!(ParsedPackage::from_json(&Json::parse(&p.to_json().to_compact()).unwrap()), p);
    }
}

//! `rbtest`: a tiny `am`/`input` of ours, the client of the boot stages (run as the shell uid 2000 inside the Android
//! root, like `adb shell am ...`). It talks binder to rbserver exactly as the real tools do:
//!
//! ```text
//! rbtest [--device /dev/binder] am startservice pkg/cls        IActivityManager.startService   (code 40)
//! rbtest am stopservice pkg/cls                                IActivityManager.stopService    (code 41)
//! rbtest am broadcast pkg/cls ACTION [text]                    IActivityManager.broadcastIntentWithFeature (code 26)
//! rbtest am provider AUTHORITY                                 IActivityManager.getContentProviderExternal (code 135)
//! rbtest am start pkg/cls [--es K V | --ei K V | --ez K true|false]...   IActivityTaskManager.startActivity (code 1 of activity_task), with string/int/bool extras
//! rbtest pm grant PKG PERMISSION                               IPermissionManager.grantRuntimePermission (code 15)
//! rbtest input tap X Y | text STRING | key KEYCODE            the Rubisco input shell service (com.rubisco.IInputShell)
//! ```
//! Exit status: 0 when the call returned without an exception; the result code is printed.

use rbabi_intent::{ComponentName, Intent};
use rbbinder::parcelable::{read_typed_object, write_typed_object};
use rbbinder::{Parcel, ProcessState, SpIBinder, Status};
use rbifaces::r#gen::android::accessibilityservice::i_accessibility_service_client::{AccessibilityServiceClientProxy, IAccessibilityServiceClient};
use rbifaces::r#gen::android::accessibilityservice::i_accessibility_service_connection::{AccessibilityServiceConnectionStub, IAccessibilityServiceConnection};
use rbifaces::r#gen::android::app::i_activity_manager::{ActivityManagerProxy, IActivityManager};
use rbifaces::r#gen::android::app::i_ui_automation_connection::{IUiAutomationConnection, UiAutomationConnectionStub};
use rbifaces::r#gen::android::view::accessibility::i_accessibility_interaction_connection_callback::IAccessibilityInteractionConnectionCallback;

fn component(arg: &str) -> ComponentName {
    let (pkg, cls) = arg.split_once('/').unwrap_or_else(|| die("component must be pkg/cls"));
    let cls = if let Some(rest) = cls.strip_prefix('.') { format!("{pkg}.{rest}") } else { cls.to_string() };
    ComponentName::new(pkg, &cls)
}

/// CLOCK_MONOTONIC in ns (the clock of rbsf's SFSTAT lines and of `System.nanoTime()`): tools/bench correlates them.
fn mono_ns() -> i64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: clock_gettime with a valid out pointer.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as i64 * 1_000_000_000 + ts.tv_nsec as i64
}

fn die(m: &str) -> ! {
    eprintln!("rbtest: {m}");
    std::process::exit(2);
}

/// `am start`'s options: -a ACTION | -d URI | -t MIMETYPE | --es key value | --ei key value | --ez key true|false
fn apply_extras(i: &mut Intent, extras: &[&str]) {
    let mut it = extras.iter();
    let (mut data, mut mime): (Option<rbabi_intent::Uri>, Option<String>) = (None, None);
    while let Some(flag) = it.next() {
        match *flag {
            "-a" => {
                let v = it.next().unwrap_or_else(|| die("-a needs an action"));
                i.set_action(Some(v));
                continue;
            }
            "-d" => {
                let v = it.next().unwrap_or_else(|| die("-d needs a URI"));
                data = Some(rbabi_intent::Uri::parse(v));
                continue;
            }
            "-t" => {
                let v = it.next().unwrap_or_else(|| die("-t needs a MIME type"));
                mime = Some(v.to_string());
                continue;
            }
            _ => {}
        }
        let (k, v) = (it.next().unwrap_or_else(|| die("extra without key")), it.next().unwrap_or_else(|| die("extra without value")));
        match *flag {
            "--es" => {
                i.extras_mut().put_string(*k, *v);
            }
            "--ei" => {
                i.extras_mut().put_int(*k, v.parse().unwrap_or_else(|_| die("--ei needs an integer")));
            }
            "--ez" => {
                i.extras_mut().put_bool(*k, *v == "true");
            }
            _ => die("options: -a ACTION | -d URI | -t TYPE | --es K V | --ei K V | --ez K true|false"),
        }
    }
    if data.is_some() || mime.is_some() {
        i.set_data_and_type(data, mime.as_deref());
    }
}

fn get(cm: &SpIBinder, name: &str) -> SpIBinder {
    let mut d = Parcel::new();
    d.write_interface_token("android.os.IServiceManager");
    d.write_str16(name);
    let mut r = cm.transact(1, &d, 0).unwrap_or_else(|e| die(&format!("getService({name}): {e:?}")));
    Status::read_header(&mut r).unwrap_or_else(|e| die(&format!("getService({name}): {e}")));
    r.read_strong_binder().ok().flatten().unwrap_or_else(|| die(&format!("service {name} not found")))
}

fn call(svc: &SpIBinder, descriptor: &str, code: u32, build: impl FnOnce(&mut Parcel)) -> Result<Parcel, Status> {
    let mut d = Parcel::new();
    d.write_interface_token(descriptor);
    build(&mut d);
    let mut r = svc.transact(code, &d, 0).map_err(Status::Transport)?;
    Status::read_header(&mut r)?;
    Ok(r)
}

const AM: &str = "android.app.IActivityManager";
const ATM: &str = "android.app.IActivityTaskManager";
const SHELL_PKG: &str = "com.android.shell";
const REMOVE_ALL_VISIBLE_RECENT_TASKS: u32 = 24;

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut device = String::from("/dev/binder");
    if args.first().map(String::as_str) == Some("--device") {
        device = args.get(1).cloned().unwrap_or_else(|| die("--device needs a path"));
        args.drain(..2);
    }
    let ps = std::sync::Arc::new(ProcessState::open(&device, 0).unwrap_or_else(|e| die(&format!("cannot open {device}: {e}"))));
    let cm = ps.context_manager();
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    match a.as_slice() {
        ["am", "startservice", c] => {
            let svc = get(&cm, "activity");
            let mut i = Intent::new();
            i.set_component(Some(component(c)));
            let r = call(&svc, AM, 40, |d| {
                d.write_strong_binder(None);
                write_typed_object(d, Some(&i));
                d.write_string16(None);
                d.write_bool(false);
                d.write_str16(SHELL_PKG);
                d.write_string16(None);
                d.write_i32(0);
            });
            match r {
                Ok(mut r) => {
                    let cn = read_typed_object::<ComponentName>(&mut r).ok().flatten();
                    println!("Starting service: {cn:?}");
                    if cn.as_ref().map(|c| c.package_name() == "!" || c.package_name() == "?" || c.package_name() == "!!").unwrap_or(true) {
                        std::process::exit(1);
                    }
                }
                Err(e) => die(&format!("startService: {e}")),
            }
        }
        ["am", "stopservice", c] => {
            let svc = get(&cm, "activity");
            let mut i = Intent::new();
            i.set_component(Some(component(c)));
            let mut r = call(&svc, AM, 41, |d| {
                d.write_strong_binder(None);
                write_typed_object(d, Some(&i));
                d.write_string16(None);
                d.write_i32(0);
            })
            .unwrap_or_else(|e| die(&format!("stopService: {e}")));
            println!("stopService -> {}", r.read_i32().unwrap_or(-99));
        }
        ["am", "broadcast", c, action, rest @ ..] => {
            let svc = get(&cm, "activity");
            let mut i = Intent::with_action(action);
            i.set_component(Some(component(c)));
            i.add_flags(0x20 /* FLAG_INCLUDE_STOPPED_PACKAGES: what `am broadcast` adds */);
            if rest.first().is_some_and(|m| m.starts_with("--e")) {
                apply_extras(&mut i, rest);
            } else if let Some(m) = rest.first() {
                i.extras_mut().put_string("msg", *m);
            }
            let mut r = call(&svc, AM, 26, |d| {
                d.write_strong_binder(None);
                d.write_string16(None);
                write_typed_object(d, Some(&i));
                d.write_string16(None);
                d.write_strong_binder(None);
                d.write_i32(-1);
                d.write_string16(None);
                d.write_i32(0); // map: null Bundle
                d.write_string_array(None);
                d.write_string_array(None);
                d.write_string_array(None);
                d.write_i32(-1);
                d.write_i32(0); // options
                d.write_bool(false);
                d.write_bool(false);
                d.write_i32(0);
            })
            .unwrap_or_else(|e| die(&format!("broadcastIntent: {e}")));
            let code = r.read_i32().unwrap_or(-99);
            println!("Broadcast completed: result code {code} (0 = BROADCAST_SUCCESS)");
            if code != 0 {
                std::process::exit(1);
            }
        }
        ["am", "provider", authority] => {
            let svc = get(&cm, "activity");
            let token = SpIBinder::new_local(rbbinder::binder::FnService { descriptor: "rbtest.token".into(), f: (|_, _, _, _| 0) as fn(u32, &mut Parcel, &mut Parcel, u32) -> i32 });
            let mut r = call(&svc, AM, 135, |d| {
                d.write_str16(authority);
                d.write_i32(0);
                d.write_strong_binder(Some(&token));
                d.write_string16(Some("rbtest"));
            })
            .unwrap_or_else(|e| die(&format!("getContentProviderExternal: {e}")));
            let holder = read_typed_object::<rbabi_am::ContentProviderHolder>(&mut r).ok().flatten();
            println!("provider holder: {}", holder.as_ref().map(|h| format!("{:?}", h.info.authority.clone())).unwrap_or("null".into()));
            if holder.is_none() {
                std::process::exit(1);
            }
        }
        // `am view PKG|- URI [MIME]`: ACTION_VIEW of a link or document (what `xdg-open` of an Android app's `.desktop` entry runs, docs/core/desktop-bridges.md)
        ["am", "view", pkg, uri, rest @ ..] => {
            let svc = get(&cm, "activity_task");
            let mut i = Intent::with_action("android.intent.action.VIEW");
            i.add_category("android.intent.category.DEFAULT");
            if uri.starts_with("http:") || uri.starts_with("https:") {
                i.add_category("android.intent.category.BROWSABLE");
            }
            let u = rbabi_intent::Uri::parse(uri);
            match rest.first() {
                Some(m) => i.set_data_and_type(Some(u), Some(m)),
                None => i.set_data(Some(u)),
            };
            if *pkg != "-" {
                i.set_package(Some(pkg));
            }
            i.add_flags(0x1000_0000 | 1 /* FLAG_ACTIVITY_NEW_TASK | FLAG_GRANT_READ_URI_PERMISSION */);
            let mut r = call(&svc, ATM, 1, |d| {
                d.write_strong_binder(None);
                d.write_str16(SHELL_PKG);
                d.write_string16(None);
                write_typed_object(d, Some(&i));
                d.write_string16(None);
                d.write_strong_binder(None);
                d.write_string16(None);
                d.write_i32(0);
                d.write_i32(0);
                d.write_i32(0);
                d.write_i32(0);
            })
            .unwrap_or_else(|e| die(&format!("startActivity: {e}")));
            let code = r.read_i32().unwrap_or(-99);
            println!("Viewing: {uri} in {pkg} -> result {code} (0 = START_SUCCESS, 3 = TASK_TO_FRONT...)");
            if code < 0 {
                std::process::exit(1);
            }
        }
        // `am action ACTION [URI]`: an implicit activity intent (Settings' App info page: android.settings.APPLICATION_DETAILS_SETTINGS package:PKG)
        ["am", "action", action, rest @ ..] => {
            let svc = get(&cm, "activity_task");
            let mut i = Intent::with_action(action);
            i.add_category("android.intent.category.DEFAULT");
            if let Some(uri) = rest.first() {
                i.set_data(Some(rbabi_intent::Uri::parse(uri)));
            }
            i.add_flags(0x1000_0000 /* FLAG_ACTIVITY_NEW_TASK */);
            let mut r = call(&svc, ATM, 1, |d| {
                d.write_strong_binder(None);
                d.write_str16(SHELL_PKG);
                d.write_string16(None);
                write_typed_object(d, Some(&i));
                d.write_string16(None);
                d.write_strong_binder(None);
                d.write_string16(None);
                d.write_i32(0);
                d.write_i32(0);
                d.write_i32(0);
                d.write_i32(0);
            })
            .unwrap_or_else(|e| die(&format!("startActivity: {e}")));
            let code = r.read_i32().unwrap_or(-99);
            println!("Started {action}: result {code} (0 = START_SUCCESS, 3 = TASK_TO_FRONT...)");
            if code < 0 {
                std::process::exit(1);
            }
        }
        ["am", "launch", pkg, extras @ ..] => {
            // what the launcher does: MAIN + LAUNCHER restricted to a package, resolved by the package manager
            let svc = get(&cm, "activity_task");
            let mut i = Intent::with_action("android.intent.action.MAIN");
            i.add_category("android.intent.category.LAUNCHER");
            match pkg.split_once('/') {
                Some((p, _)) => {
                    i.set_package(Some(p));
                    i.set_component(Some(component(pkg)));
                }
                None => {
                    i.set_package(Some(pkg));
                }
            }
            i.add_flags(0x1000_0000 /* FLAG_ACTIVITY_NEW_TASK */);
            apply_extras(&mut i, extras);
            let t_call = mono_ns();
            let mut r = call(&svc, ATM, 1, |d| {
                d.write_strong_binder(None);
                d.write_str16(SHELL_PKG);
                d.write_string16(None);
                write_typed_object(d, Some(&i));
                d.write_string16(None);
                d.write_strong_binder(None);
                d.write_string16(None);
                d.write_i32(0);
                d.write_i32(0);
                d.write_i32(0);
                d.write_i32(0);
            })
            .unwrap_or_else(|e| die(&format!("startActivity: {e}")));
            println!("rbtest-time call={t_call} ret={}", mono_ns());
            let mut code = r.read_i32().unwrap_or(-99);
            if code == -91 {
                // START_INTENT_NOT_RESOLVED: a home app has no LAUNCHER activity
                let mut h = Intent::with_action("android.intent.action.MAIN");
                h.add_category("android.intent.category.HOME");
                h.set_package(Some(pkg));
                h.add_flags(0x1000_0000);
                let mut r2 = call(&svc, ATM, 1, |d| {
                    d.write_strong_binder(None);
                    d.write_str16(SHELL_PKG);
                    d.write_string16(None);
                    write_typed_object(d, Some(&h));
                    d.write_string16(None);
                    d.write_strong_binder(None);
                    d.write_string16(None);
                    d.write_i32(0);
                    d.write_i32(0);
                    d.write_i32(0);
                    d.write_i32(0);
                })
                .unwrap_or_else(|e| die(&format!("startActivity(HOME): {e}")));
                code = r2.read_i32().unwrap_or(-99);
            }
            println!("Launching {pkg}: result {code}");
            if code < 0 {
                std::process::exit(1);
            }
        }
        ["am", "remove-tasks"] => {
            let svc = get(&cm, "activity_task");
            call(&svc, ATM, REMOVE_ALL_VISIBLE_RECENT_TASKS, |_| {}).unwrap_or_else(|e| die(&format!("removeAllVisibleRecentTasks: {e}")));
            println!("removed all tasks");
        }
        ["am", "force-stop", pkg] => {
            let svc = get(&cm, "activity");
            call(&svc, AM, 90, |d| {
                d.write_str16(pkg);
                d.write_i32(0);
            })
            .unwrap_or_else(|e| die(&format!("forceStopPackage: {e}")));
            println!("force-stopped {pkg}");
        }
        // docs/GOOGLE.md: the location manager as the shell (a mock-location client, like the Waydroid bridge app): `location set LAT LON [ACC_M]`
        // adds the `gps` and `network` test providers and gives both a fix; `location enabled on|off`; `location providers`
        ["location", "set", lat, lon, rest @ ..] => {
            const LM: &str = "android.location.ILocationManager";
            let (lat, lon): (f64, f64) = (lat.parse().unwrap_or_else(|_| die("LAT")), lon.parse().unwrap_or_else(|_| die("LON")));
            let acc: f32 = rest.first().and_then(|a| a.parse().ok()).unwrap_or(8.0);
            let svc = get(&cm, "location");
            for provider in ["gps", "network"] {
                call(&svc, LM, 54, |d| {
                    // addTestProvider(name, ProviderProperties, List<String> tags, packageName, attributionTag)
                    d.write_string16(Some(provider));
                    d.write_i32(1);
                    for b in [provider == "network", provider == "gps", false, false, provider == "gps", provider == "gps", provider == "gps"] {
                        d.write_bool(b);
                    }
                    d.write_i32(if provider == "gps" { 3 } else { 1 });
                    d.write_i32(if provider == "gps" { 1 } else { 2 });
                    d.write_i32(0);
                    d.write_string16(Some(SHELL_PKG));
                    d.write_string16(None);
                })
                .unwrap_or_else(|e| die(&format!("addTestProvider({provider}): {e}")));
                call(&svc, LM, 56, |d| {
                    // setTestProviderLocation(name, Location, packageName, attributionTag)
                    d.write_string16(Some(provider));
                    d.write_i32(1);
                    d.write_string8(Some(provider));
                    d.write_i32(1 << 3); // HAS_ACCURACY
                    d.write_i64(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|t| t.as_millis() as i64).unwrap_or(0));
                    d.write_i64(0);
                    d.write_f64(lat);
                    d.write_f64(lon);
                    d.write_f32(acc);
                    d.write_i32(-1);
                    d.write_string16(Some(SHELL_PKG));
                    d.write_string16(None);
                })
                .unwrap_or_else(|e| die(&format!("setTestProviderLocation({provider}): {e}")));
            }
            println!("location {lat} {lon} acc {acc}: gps + network");
        }
        ["location", "enabled", v] => {
            let svc = get(&cm, "location");
            call(&svc, "android.location.ILocationManager", 49, |d| {
                d.write_bool(*v == "on");
                d.write_i32(0);
            })
            .unwrap_or_else(|e| die(&format!("setLocationEnabledForUser: {e}")));
            println!("location {v}");
        }
        ["location", "providers"] => {
            let svc = get(&cm, "location");
            let mut r = call(&svc, "android.location.ILocationManager", 37, |_| {}).unwrap_or_else(|e| die(&format!("getAllProviders: {e}")));
            let n = r.read_i32().unwrap_or(0);
            for _ in 0..n {
                let name = r.read_string16().ok().flatten().unwrap_or_default();
                let mut q = call(&svc, "android.location.ILocationManager", 47, |d| {
                    d.write_string16(Some(&name));
                    d.write_i32(0);
                })
                .unwrap_or_else(|e| die(&format!("isProviderEnabledForUser: {e}")));
                println!("provider:{name} enabled:{}", q.read_bool().unwrap_or(false));
            }
        }
        // the autofill service's control binder (docs/core/autofill.md): `autofill set-service pkg/cls|rubisco|none`, `choose SET INDEX`
        // (SET 0 = the latest suggestions), `state`, `services`, `save yes|no`
        ["autofill", rest @ ..] => {
            const CTL: &str = "com.rubisco.IAutofillControl";
            let svc = get(&cm, "rbautofill_ctl");
            match rest {
                ["set-service", v] => {
                    let v = if *v == "rubisco" { "com.rubisco.autofill/com.rubisco.autofill.Provider" } else { v };
                    let mut r = call(&svc, CTL, 1, |d| d.write_string16(Some(v))).unwrap_or_else(|e| die(&format!("setService: {e}")));
                    let msg = r.read_string16().ok().flatten().unwrap_or_default();
                    println!("autofill set-service: {msg}");
                    if msg != "ok" {
                        std::process::exit(1);
                    }
                }
                ["choose", set, index] => {
                    let (set, index): (i32, i32) = (set.parse().unwrap_or(0), index.parse().unwrap_or(0));
                    let mut r = call(&svc, CTL, 2, |d| {
                        d.write_i32(set);
                        d.write_i32(index);
                    })
                    .unwrap_or_else(|e| die(&format!("choose: {e}")));
                    let ok = r.read_bool().unwrap_or(false);
                    println!("autofill choose: {ok}");
                    if !ok {
                        std::process::exit(1);
                    }
                }
                ["state"] => {
                    let mut r = call(&svc, CTL, 3, |_| {}).unwrap_or_else(|e| die(&format!("state: {e}")));
                    println!("{}", r.read_string16().ok().flatten().unwrap_or_default());
                }
                ["services"] => {
                    let mut r = call(&svc, CTL, 4, |_| {}).unwrap_or_else(|e| die(&format!("services: {e}")));
                    println!("{}", r.read_string16().ok().flatten().unwrap_or_default());
                }
                ["credential-state"] => {
                    let mut r = call(&svc, CTL, 6, |_| {}).unwrap_or_else(|e| die(&format!("credential-state: {e}")));
                    println!("{}", r.read_string16().ok().flatten().unwrap_or_default());
                }
                ["credential-pick", req, index] => {
                    let (req, index): (i64, i32) = (req.parse().unwrap_or(0), index.parse().unwrap_or(0));
                    let mut r = call(&svc, CTL, 7, |d| {
                        d.write_i64(req);
                        d.write_i32(index);
                    })
                    .unwrap_or_else(|e| die(&format!("credential-pick: {e}")));
                    let ok = r.read_bool().unwrap_or(false);
                    println!("autofill credential-pick: {ok}");
                    if !ok {
                        std::process::exit(1);
                    }
                }
                ["credential-enable", csv] => {
                    let mut r = call(&svc, CTL, 8, |d| d.write_string16(Some(csv))).unwrap_or_else(|e| die(&format!("credential-enable: {e}")));
                    println!("autofill credential-enable: {}", r.read_bool().unwrap_or(false));
                }
                ["save", v] => {
                    call(&svc, CTL, 5, |d| d.write_bool(*v == "yes")).unwrap_or_else(|e| die(&format!("save: {e}")));
                    println!("autofill save: {v}");
                }
                _ => die("autofill set-service pkg/cls|rubisco|none | choose SET INDEX | state | services | save yes|no | credential-state | credential-pick REQ INDEX | credential-enable pkg/cls,..."),
            }
        }
        // the account manager as the shell: `account list [TYPE]`, `account types`
        ["account", "types"] => {
            let svc = get(&cm, "account");
            let mut r = call(&svc, "android.accounts.IAccountManager", 3, |d| d.write_i32(0)).unwrap_or_else(|e| die(&format!("getAuthenticatorTypes: {e}")));
            let n = r.read_i32().unwrap_or(0);
            for _ in 0..n.max(0) {
                let _present = r.read_i32();
                let (ty, pkg) = (r.read_string16().ok().flatten().unwrap_or_default(), r.read_string16().ok().flatten().unwrap_or_default());
                for _ in 0..4 {
                    let _ = r.read_i32();
                }
                let custom = r.read_i32().unwrap_or(0);
                println!("authenticator:{ty} package:{pkg} customTokens:{}", custom != 0);
            }
        }
        ["account", "list", rest @ ..] => {
            let svc = get(&cm, "account");
            let mut r = call(&svc, "android.accounts.IAccountManager", 6, |d| {
                d.write_string16(rest.first().copied());
                d.write_i32(0);
                d.write_string16(Some(SHELL_PKG));
            })
            .unwrap_or_else(|e| die(&format!("getAccountsAsUser: {e}")));
            let n = r.read_i32().unwrap_or(0);
            for _ in 0..n.max(0) {
                let _present = r.read_i32();
                let (name, ty) = (r.read_string16().ok().flatten().unwrap_or_default(), r.read_string16().ok().flatten().unwrap_or_default());
                let _ = r.read_string16();
                println!("account:{name} type:{ty}");
            }
        }
        ["pm", "grant", pkg, perm] => {
            // `pm grant`: IPermissionManager.grantRuntimePermission(packageName, permissionName, persistentDeviceId, userId) (code 15)
            let svc = get(&cm, "permissionmgr");
            call(&svc, "android.permission.IPermissionManager", 15, |d| {
                d.write_str16(pkg);
                d.write_str16(perm);
                d.write_string16(None);
                d.write_i32(0);
            })
            .unwrap_or_else(|e| die(&format!("grantRuntimePermission: {e}")));
            println!("granted {perm} to {pkg}");
        }
        ["appops", "set-mode", code, uid, pkg, mode] => {
            // IAppOpsService.setMode(code, uid, packageName, mode) (code 31; the shell holds MANAGE_APPOPS): the user's toggle in Settings
            // (66 = REQUEST_INSTALL_PACKAGES, mode 0 = allow, 1 = ignore, 2 = errored, 3 = default)
            let svc = get(&cm, "appops");
            let n = |s: &str| s.parse::<i32>().unwrap_or_else(|_| die(&format!("not a number: {s}")));
            call(&svc, "com.android.internal.app.IAppOpsService", 31, |d| {
                d.write_i32(n(code));
                d.write_i32(n(uid));
                d.write_str16(pkg);
                d.write_i32(n(mode));
            })
            .unwrap_or_else(|e| die(&format!("setMode: {e}")));
            println!("appops: op {code} uid {uid} {pkg} -> mode {mode}");
        }
        ["pm", "revoke", pkg, perm] => {
            // `pm revoke`: IPermissionManager.revokeRuntimePermission(packageName, permissionName, persistentDeviceId, userId, reason) (code 16)
            let svc = get(&cm, "permissionmgr");
            call(&svc, "android.permission.IPermissionManager", 16, |d| {
                d.write_str16(pkg);
                d.write_str16(perm);
                d.write_string16(None);
                d.write_i32(0);
                d.write_string16(None);
            })
            .unwrap_or_else(|e| die(&format!("revokeRuntimePermission: {e}")));
            println!("revoked {perm} from {pkg}");
        }
        ["pm", "reset-flags", pkg, perm] => {
            // IPermissionManager.updatePermissionFlags(pkg, perm, flagMask = USER_SET|USER_FIXED, flagValues = 0, checkAdjustPolicy, deviceId, userId) (code 8)
            let svc = get(&cm, "permissionmgr");
            call(&svc, "android.permission.IPermissionManager", 8, |d| {
                d.write_str16(pkg);
                d.write_str16(perm);
                d.write_i32(0x3);
                d.write_i32(0);
                d.write_i32(0);
                d.write_string16(None);
                d.write_i32(0);
            })
            .unwrap_or_else(|e| die(&format!("updatePermissionFlags: {e}")));
            println!("cleared USER_SET|USER_FIXED of {perm} for {pkg}");
        }
        // `pm disable PKG` (IPackageManager.setApplicationEnabledSetting(pkg, COMPONENT_ENABLED_STATE_DISABLED, 0, user 0)) and `pm enable PKG`
        ["pm", verb @ ("disable" | "enable"), pkg] => {
            use rbifaces::r#gen::android::content::pm::i_package_manager::{IPackageManager, PackageManagerProxy};
            PackageManagerProxy::from(get(&cm, "package"))
                .set_application_enabled_setting(pkg, if *verb == "disable" { 2 } else { 1 }, 0, 0, "com.android.shell")
                .unwrap_or_else(|e| die(&format!("setApplicationEnabledSetting: {e}")));
            println!("{verb}d {pkg}");
        }
        ["pm", "check", pkg, perm] => {
            // IPermissionManager.checkPermission(packageName, permissionName, persistentDeviceId, userId) (code 30): 0 granted, -1 denied
            let svc = get(&cm, "permissionmgr");
            let mut r = call(&svc, "android.permission.IPermissionManager", 30, |d| {
                d.write_str16(pkg);
                d.write_str16(perm);
                d.write_string16(None);
                d.write_i32(0);
            })
            .unwrap_or_else(|e| die(&format!("checkPermission: {e}")));
            let v = r.read_i32().unwrap_or(-99);
            println!("check {perm} {pkg} = {v} ({})", if v == 0 { "GRANTED" } else { "DENIED" });
        }
        ["pm", "flags", pkg, perm] => {
            // IPermissionManager.getPermissionFlags(packageName, permissionName, persistentDeviceId, userId) (code 7): PackageManager.FLAG_PERMISSION_*
            let svc = get(&cm, "permissionmgr");
            let mut r = call(&svc, "android.permission.IPermissionManager", 7, |d| {
                d.write_str16(pkg);
                d.write_str16(perm);
                d.write_string16(None);
                d.write_i32(0);
            })
            .unwrap_or_else(|e| die(&format!("getPermissionFlags: {e}")));
            println!("flags {perm} {pkg} = {:#x}", r.read_i32().unwrap_or(-99));
        }
        // `vpn authorize PKG [USER]`: what VpnDialogs' ConfirmDialog does when the user taps OK: `IVpnManager.prepareVpn(null, pkg, user)` (prepare the
        // package; the caller needs CONTROL_VPN) and `setVpnPackageAuthorization(pkg, user, TYPE_VPN_SERVICE)` (the AppOps ACTIVATE_VPN consent).
        ["vpn", "authorize", pkg, rest @ ..] => {
            let user: i32 = rest.first().and_then(|u| u.parse().ok()).unwrap_or(0);
            let svc = get(&cm, "vpn_management");
            let d = "android.net.IVpnManager";
            // IVpnManager.aidl: prepareVpn = FIRST_CALL_TRANSACTION (1), setVpnPackageAuthorization = 2
            call(&svc, d, 2, |p| {
                p.write_str16(pkg);
                p.write_i32(user);
                p.write_i32(1); // VpnManager.TYPE_VPN_SERVICE
            })
            .unwrap_or_else(|e| die(&format!("setVpnPackageAuthorization: {e}")));
            let mut r = call(&svc, d, 1, |p| {
                p.write_string16(None);
                p.write_str16(pkg);
                p.write_i32(user);
            })
            .unwrap_or_else(|e| die(&format!("prepareVpn: {e}")));
            println!("vpn authorize {pkg} user {user}: prepareVpn -> {}", r.read_bool().unwrap_or(false));
        }
        ["debug", "counts", uid] => {
            let svc = get(&cm, "com.rubisco.Debug");
            let mut r = call(&svc, "com.rubisco.IDebug", 1, |d| d.write_i32(uid.parse().unwrap_or(-1))).unwrap_or_else(|e| die(&format!("counts: {e}")));
            println!("counts: {} rows", r.read_i32().unwrap_or(-1));
        }
        ["am", "instrument", rest @ ..] => am_instrument(&ps, &cm, rest),
        ["am", "start", c, extras @ ..] => {
            let svc = get(&cm, "activity_task");
            let mut i = Intent::with_action("android.intent.action.MAIN");
            i.set_component(Some(component(c)));
            i.add_flags(0x1000_0000 /* FLAG_ACTIVITY_NEW_TASK: what `am start` adds */);
            apply_extras(&mut i, extras);
            let t_call = mono_ns();
            let mut r = call(&svc, ATM, 1, |d| {
                d.write_strong_binder(None); // caller
                d.write_str16(SHELL_PKG);
                d.write_string16(None); // callingFeatureId
                write_typed_object(d, Some(&i));
                d.write_string16(None); // resolvedType
                d.write_strong_binder(None); // resultTo
                d.write_string16(None); // resultWho
                d.write_i32(0); // requestCode
                d.write_i32(0); // flags
                d.write_i32(0); // profilerInfo: null typed object
                d.write_i32(0); // options: null Bundle
            })
            .unwrap_or_else(|e| die(&format!("startActivity: {e}")));
            println!("rbtest-time call={t_call} ret={}", mono_ns());
            let code = r.read_i32().unwrap_or(-99);
            println!("Starting: {c} -> result {code} (0 = START_SUCCESS, 3 = TASK_TO_FRONT...)");
            if code < 0 {
                std::process::exit(1);
            }
        }
        ["input", rest @ ..] => {
            let svc = get(&cm, "com.rubisco.InputShell");
            let desc = "com.rubisco.IInputShell";
            match rest {
                ["tap", x, y] => {
                    let (x, y): (f32, f32) = (x.parse().unwrap_or(0.0), y.parse().unwrap_or(0.0));
                    for (action, t) in [(0, 0), (1, 40)] {
                        let mut r = call(&svc, desc, 1, |d| {
                            d.write_i32(action);
                            d.write_f32(x);
                            d.write_f32(y);
                            d.write_i64(t);
                        })
                        .unwrap_or_else(|e| die(&format!("injectTouch: {e}")));
                        println!("injectTouch(action {action}, {x}, {y}) -> {}", r.read_i32().unwrap_or(-99));
                        std::thread::sleep(std::time::Duration::from_millis(40));
                    }
                }
                ["swipe", x1, y1, x2, y2, rest @ ..] => {
                    // a finger drag, DOWN + MOVEs every ~8 ms + UP, linear (the speed at the lift is distance / duration: a fast one flings)
                    let p = |v: &str| v.parse::<f32>().unwrap_or_else(|_| die("swipe X1 Y1 X2 Y2 [MS]"));
                    let (x1, y1, x2, y2) = (p(x1), p(y1), p(x2), p(y2));
                    let ms: f32 = rest.first().map(|m| p(m)).unwrap_or(250.0);
                    let down = mono_ns();
                    let steps = ((ms / 8.0).round() as i32).max(1);
                    let send = |action: i32, x: f32, y: f32| {
                        let _ = call(&svc, desc, 1, |d| {
                            d.write_i32(action);
                            d.write_f32(x);
                            d.write_f32(y);
                            d.write_i64(down);
                        })
                        .unwrap_or_else(|e| die(&format!("injectTouch: {e}")));
                    };
                    send(0, x1, y1);
                    for i in 1..=steps {
                        std::thread::sleep(std::time::Duration::from_micros((ms * 1000.0 / steps as f32) as u64));
                        let f = i as f32 / steps as f32;
                        send(if i == steps { 1 } else { 2 }, x1 + (x2 - x1) * f, y1 + (y2 - y1) * f);
                    }
                    println!("swipe done {x1},{y1} -> {x2},{y2} in {ms} ms t_down={down} t_up={}", mono_ns());
                }
                ["key", code] => {
                    for action in [0, 1] {
                        let mut r = call(&svc, desc, 2, |d| {
                            d.write_i32(action);
                            d.write_i32(code.parse().unwrap_or(0));
                        })
                        .unwrap_or_else(|e| die(&format!("injectKey: {e}")));
                        println!("injectKey(action {action}, {code}) -> {}", r.read_i32().unwrap_or(-99));
                    }
                }
                ["text", words @ ..] if !words.is_empty() => {
                    // Android's `input text`: several words are joined by a space and "%s" is a space (the shell cannot carry one in an argument)
                    let s = words.join(" ").replace("%s", " ");
                    let mut r = call(&svc, desc, 3, |d| d.write_str16(&s)).unwrap_or_else(|e| die(&format!("injectText: {e}")));
                    println!("injectText({s:?}) -> {}", r.read_i32().unwrap_or(-99));
                }
                _ => die("input tap X Y | swipe X1 Y1 X2 Y2 [MS] | key CODE | text STRING"),
            }
        }
        _ => die("usage: rbtest [--device D] am startservice|stopservice|start pkg/cls | am broadcast pkg/cls ACTION [text] | am provider AUTHORITY | input tap X Y|key CODE|text S | vpn authorize PKG"),
    }
}

// ---------------------------------------------------------------------------------------------------------------- am instrument

/// `IInstrumentationWatcher` served by this process: prints what `am instrument -r` prints, then lets main exit when `instrumentationFinished` arrives.
struct Watcher {
    raw: bool,
    done: std::sync::Arc<(std::sync::Mutex<Option<i32>>, std::sync::Condvar)>,
}

fn fmt_value(v: &rbabi_intent::Value) -> String {
    use rbabi_intent::Value as V;
    match v {
        V::Null => "null".into(),
        V::String(s) | V::CharSequence(s) => s.clone(),
        V::Int(i) => i.to_string(),
        V::Long(i) => i.to_string(),
        V::Boolean(b) => b.to_string(),
        V::Float(f) => f.to_string(),
        V::Double(f) => f.to_string(),
        other => format!("{other:?}"),
    }
}

fn print_bundle(prefix: &str, b: &Option<rbabi_intent::Bundle>) {
    if let Some(b) = b {
        let mut keys = b.keys();
        keys.sort();
        for k in keys {
            if let Some(v) = b.get(&k) {
                println!("{prefix}: {k}={}", fmt_value(v));
            }
        }
    }
}

impl rbbinder::Remotable for Watcher {
    fn descriptor(&self) -> String {
        "android.app.IInstrumentationWatcher".to_string()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, _reply: &mut Parcel, _flags: u32) -> rbbinder::StatusT {
        let _ = data.enforce_interface("android.app.IInstrumentationWatcher");
        let _name = read_typed_object::<ComponentName>(data).ok().flatten();
        let rc = data.read_i32().unwrap_or(0);
        let results = read_typed_object::<rbabi_intent::Bundle>(data).ok().flatten();
        match code {
            1 => {
                // instrumentationStatus
                if self.raw {
                    print_bundle("INSTRUMENTATION_STATUS", &results);
                    println!("INSTRUMENTATION_STATUS_CODE: {rc}");
                } else if let Some(s) = results.as_ref().and_then(|b| b.get("stream")) {
                    print!("{}", fmt_value(s));
                }
                use std::io::Write;
                let _ = std::io::stdout().flush();
            }
            2 => {
                // instrumentationFinished
                if self.raw {
                    print_bundle("INSTRUMENTATION_RESULT", &results);
                    println!("INSTRUMENTATION_CODE: {rc}");
                } else if let Some(s) = results.as_ref().and_then(|b| b.get("stream")) {
                    print!("\n{}", fmt_value(s));
                }
                use std::io::Write;
                let _ = std::io::stdout().flush();
                let (m, c) = &*self.done;
                *m.lock().unwrap() = Some(rc);
                c.notify_all();
            }
            _ => return rbbinder::status::UNKNOWN_TRANSACTION,
        }
        0
    }
}

fn am_instrument(ps: &std::sync::Arc<ProcessState>, cm: &SpIBinder, rest: &[&str]) {
    let (mut raw, mut flags) = (false, 4i32); // INSTR_FLAG_DISABLE_TEST_API_CHECKS unless --no-test-api-access (Instrument.java)
    let mut extras: Vec<(String, String)> = vec![];
    let mut comp = None;
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        match *a {
            "-w" => {}
            "-r" => raw = true,
            "--no-hidden-api-checks" => flags |= 1,
            "--no-test-api-access" => flags &= !4,
            "--no-test-api-checks" => {}
            "--no-isolated-storage" | "--no-window-animation" | "--no-restart" => {}
            "-e" | "--es" => {
                let (k, v) = (it.next().unwrap_or_else(|| die("-e K V")), it.next().unwrap_or_else(|| die("-e K V")));
                extras.push((k.to_string(), v.to_string()));
            }
            c if !c.starts_with('-') => comp = Some(c.to_string()),
            other => eprintln!("rbtest: am instrument: ignoring option {other}"),
        }
    }
    let comp = comp.unwrap_or_else(|| die("am instrument [-w] [-r] [-e K V]... pkg/runner"));
    let svc = get(cm, "activity");
    let done = std::sync::Arc::new((std::sync::Mutex::new(None), std::sync::Condvar::new()));
    let watcher = SpIBinder::new_local(Watcher { raw, done: done.clone() });
    ps.start_thread_pool();
    let mut args = rbabi_intent::Bundle::new();
    for (k, v) in &extras {
        args.put_string(k.as_str(), v.as_str());
    }
    let uia = SpIBinder::new_local(UiAutoRaw { inner: UiAutomationConnectionStub::new(UiAuto { cm: cm.clone() }) });
    let cn = component(&comp);
    let r = call(&svc, AM, 51, |d| {
        write_typed_object(d, Some(&cn));
        d.write_str16(""); // profileFile (non-null String)
        d.write_i32(flags);
        write_typed_object(d, Some(&args));
        d.write_strong_binder(Some(&watcher));
        d.write_strong_binder(Some(&uia)); // IUiAutomationConnection: the shell side of UiAutomation (connect / adopt shell identity / executeShellCommand)
        d.write_i32(0);
        d.write_str16("");
    });
    match r {
        Ok(mut r) => {
            if !r.read_bool().unwrap_or(false) {
                println!("INSTRUMENTATION_FAILED: {comp}");
                std::process::exit(1);
            }
        }
        Err(e) => {
            println!("INSTRUMENTATION_FAILED: {comp}");
            die(&format!("startInstrumentation: {e}"));
        }
    }
    let (m, c) = &*done;
    let mut g = m.lock().unwrap();
    while g.is_none() {
        g = c.wait(g).unwrap();
    }
    std::process::exit(0);
}

// ---------------------------------------------------------------------------------------------------------------- UiAutomation (the shell side)

/// `IAccessibilityServiceConnection` the UiAutomation client is told about: no window content (nothing answers an accessibility query).
#[derive(Default)]
struct NoA11y {
    info: std::sync::Mutex<rbabi_window::a11y::AccessibilityServiceInfo>,
}
impl IAccessibilityServiceConnection for NoA11y {
    // UiAutomation / UiDevice read the service info back and set its event types, flags and timeouts
    fn set_service_info(&self, info: &rbabi_window::a11y::AccessibilityServiceInfo) -> rbbinder::Result<()> {
        *self.info.lock().unwrap() = info.clone();
        Ok(())
    }
    fn get_service_info(&self) -> rbbinder::Result<rbabi_window::a11y::AccessibilityServiceInfo> {
        Ok(self.info.lock().unwrap().clone())
    }
    // There are no windows behind this connection (nothing feeds an accessibility tree): every query is answered at once with "no node", so the
    // client does not sit out its 5 s wait (`AccessibilityInteractionClient.waitForResultTimedLocked`).
    fn find_accessibility_node_info_by_accessibility_id(&self, _w: i32, _n: i64, interaction_id: i32, callback: &SpIBinder, _flags: i32, _t: i64, _a: Option<&rbabi_intent::Bundle>) -> rbbinder::Result<Vec<String>> {
        no_node(callback, 1, interaction_id);
        Ok(Vec::new())
    }
    fn find_focus(&self, _w: i32, _n: i64, _ft: i32, interaction_id: i32, callback: &SpIBinder, _t: i64) -> rbbinder::Result<Vec<String>> {
        no_node(callback, 1, interaction_id);
        Ok(Vec::new())
    }
    fn focus_search(&self, _w: i32, _n: i64, _d: i32, interaction_id: i32, callback: &SpIBinder, _t: i64) -> rbbinder::Result<Vec<String>> {
        no_node(callback, 1, interaction_id);
        Ok(Vec::new())
    }
    fn find_accessibility_node_infos_by_text(&self, _w: i32, _n: i64, _text: &str, interaction_id: i32, callback: &SpIBinder, _t: i64) -> rbbinder::Result<Vec<String>> {
        no_node(callback, 2, interaction_id);
        Ok(Vec::new())
    }
    fn find_accessibility_node_infos_by_view_id(&self, _w: i32, _n: i64, _id: &str, interaction_id: i32, callback: &SpIBinder, _t: i64) -> rbbinder::Result<Vec<String>> {
        no_node(callback, 2, interaction_id);
        Ok(Vec::new())
    }
    fn perform_accessibility_action(&self, _w: i32, _n: i64, _action: i32, _a: Option<&rbabi_intent::Bundle>, interaction_id: i32, callback: &SpIBinder, _t: i64) -> rbbinder::Result<bool> {
        let _ = rbifaces::r#gen::android::view::accessibility::i_accessibility_interaction_connection_callback::AccessibilityInteractionConnectionCallbackProxy::from(callback.clone())
            .set_perform_accessibility_action_result(false, interaction_id);
        Ok(false)
    }
}

/// `IAccessibilityInteractionConnectionCallback.setFindAccessibilityNodeInfoResult` (code 1: null info) / `...InfosResult` (code 2: null list), oneway.
fn no_node(callback: &SpIBinder, code: u32, interaction_id: i32) {
    let mut d = Parcel::new();
    d.write_interface_token("android.view.accessibility.IAccessibilityInteractionConnectionCallback");
    d.write_i32(0); // a null AccessibilityNodeInfo / ParceledListSlice
    d.write_i32(interaction_id);
    let _ = callback.transact(code, &d, rbbinder::FLAG_ONEWAY);
}

/// `com.android.server.am.UiAutomationConnection` of the real `am instrument`: this process plays the shell. `connect` hands the client its
/// accessibility connection (`IAccessibilityServiceClient.init`), `adoptShellPermissionIdentity` asks the activity manager to delegate the shell's
/// permissions to the instrumented uid, `executeShellCommand` runs `sh -c` and streams its output into the given pipe.
struct UiAuto {
    cm: SpIBinder,
}

impl UiAuto {
    fn am(&self) -> ActivityManagerProxy {
        ActivityManagerProxy::new(get(&self.cm, "activity"))
    }
}

type Fd<'a> = Option<&'a std::os::fd::OwnedFd>;

fn run_shell(command: &str, sink: Fd, source: Fd, stderr: Fd) -> rbbinder::Result<()> {
    use std::process::{Command, Stdio};
    let dup = |f: Fd| -> rbbinder::Result<Stdio> {
        match f {
            Some(f) => Ok(Stdio::from(f.try_clone().map_err(|e| Status::illegal_state(e.to_string()))?)),
            None => Ok(Stdio::null()),
        }
    };
    let (out, inp, err) = (dup(sink)?, dup(source)?, dup(stderr)?);
    let cmd = command.to_string();
    std::thread::spawn(move || {
        let _ = Command::new("/system/bin/sh").arg("-c").arg(&cmd).stdin(inp).stdout(out).stderr(err).status();
    });
    Ok(())
}

impl IUiAutomationConnection for UiAuto {
    fn connect(&self, client: &SpIBinder, _flags: i32) -> rbbinder::Result<()> {
        let conn = SpIBinder::new_local(A11yRaw { inner: AccessibilityServiceConnectionStub::new(NoA11y::default()) });
        let token = SpIBinder::new_local(rbbinder::FnService { descriptor: "android.os.Binder".into(), f: |_c: u32, _d: &mut Parcel, _r: &mut Parcel, _f: u32| 0 });
        AccessibilityServiceClientProxy::from(client.clone()).init(&conn, 1, &token)
    }
    fn disconnect(&self) -> rbbinder::Result<()> {
        Ok(())
    }
    fn sync_input_transactions(&self, _w: bool) -> rbbinder::Result<()> {
        Ok(())
    }
    fn set_rotation(&self, _r: i32) -> rbbinder::Result<bool> {
        Ok(true)
    }
    fn clear_window_animation_frame_stats(&self) -> rbbinder::Result<()> {
        Ok(())
    }
    fn execute_shell_command(&self, command: &str, sink: Fd, source: Fd) -> rbbinder::Result<()> {
        run_shell(command, sink, source, None)
    }
    fn execute_shell_command_with_stderr(&self, command: &str, sink: Fd, source: Fd, stderr_sink: Fd) -> rbbinder::Result<()> {
        run_shell(command, sink, source, stderr_sink)
    }
    fn execute_shell_command_array_with_stderr(&self, command: &[String], sink: Fd, source: Fd, stderr_sink: Fd) -> rbbinder::Result<()> {
        // argv without a shell: quote every word for `sh -c`
        let q: Vec<String> = command.iter().map(|w| format!("'{}'", w.replace('\'', "'\\''"))).collect();
        run_shell(&q.join(" "), sink, source, stderr_sink)
    }
    fn grant_runtime_permission(&self, package_name: &str, permission: &str, user_id: i32) -> rbbinder::Result<()> {
        let svc = get(&self.cm, "permissionmgr");
        call(&svc, "android.permission.IPermissionManager", 15, |d| {
            d.write_str16(package_name);
            d.write_str16(permission);
            d.write_string16(None);
            d.write_i32(user_id);
        })
        .map(|_| ())
    }
    fn revoke_runtime_permission(&self, package_name: &str, permission: &str, user_id: i32) -> rbbinder::Result<()> {
        let svc = get(&self.cm, "permissionmgr");
        call(&svc, "android.permission.IPermissionManager", 16, |d| {
            d.write_str16(package_name);
            d.write_str16(permission);
            d.write_string16(None);
            d.write_i32(user_id);
            d.write_string16(None);
        })
        .map(|_| ())
    }
    fn adopt_shell_permission_identity(&self, uid: i32, permissions: &[String]) -> rbbinder::Result<()> {
        self.am().start_delegate_shell_permission_identity(uid, permissions)
    }
    fn drop_shell_permission_identity(&self) -> rbbinder::Result<()> {
        self.am().stop_delegate_shell_permission_identity()
    }
    fn shutdown(&self) -> rbbinder::Result<()> {
        Ok(())
    }
    fn get_adopted_shell_permissions(&self) -> rbbinder::Result<Vec<String>> {
        Ok(Vec::new())
    }
}

/// The transactions of `IUiAutomationConnection` the generated stub cannot carry (`InputEvent` is not a mapped parcelable): `injectInputEvent` /
/// `injectInputEventToInputFilter` are answered "accepted" without reading the event (no input device exists in this rig: a test that needs the
/// effect of the event fails on its own assertion, one that only needs the call not to throw passes); everything else goes to the stub.
struct UiAutoRaw {
    inner: UiAutomationConnectionStub<UiAuto>,
}

impl rbbinder::Remotable for UiAutoRaw {
    fn descriptor(&self) -> String {
        self.inner.descriptor()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, flags: u32) -> rbbinder::StatusT {
        use rbifaces::r#gen::android::app::i_ui_automation_connection::transactions as tx;
        if code == tx::INJECT_INPUT_EVENT || code == tx::INJECT_INPUT_EVENT_TO_INPUT_FILTER {
            let _ = data.enforce_interface("android.app.IUiAutomationConnection");
            if code == tx::INJECT_INPUT_EVENT {
                reply.write_no_exception();
                reply.write_bool(true);
            } else {
                reply.write_no_exception(); // injectInputEventToInputFilter is void
            }
            return rbbinder::status::OK;
        }
        self.inner.on_transact(code, data, reply, flags)
    }
}

/// `getWindow` / `getWindows` / `getSystemActions` of `IAccessibilityServiceConnection`: their results (`AccessibilityWindowInfo`, its sparse array,
/// `AccessibilityAction`) are not mapped parcelables, and with no window behind the connection the honest answers are empty: no window, no windows, no actions.
struct A11yRaw {
    inner: AccessibilityServiceConnectionStub<NoA11y>,
}

impl rbbinder::Remotable for A11yRaw {
    fn descriptor(&self) -> String {
        self.inner.descriptor()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, flags: u32) -> rbbinder::StatusT {
        match code {
            9 | 10 | 13 => {
                let _ = data.enforce_interface("android.accessibilityservice.IAccessibilityServiceConnection");
                reply.write_no_exception();
                match code {
                    9 => reply.write_i32(0),  // getWindow: a null AccessibilityWindowInfo
                    10 => {
                        reply.write_i32(1); // getWindows: a (typed) WindowListSparseArray ...
                        reply.write_i32(0); // ... with no display
                    }
                    _ => reply.write_i32(0), // getSystemActions: an empty typed list
                }
                rbbinder::status::OK
            }
            _ => self.inner.on_transact(code, data, reply, flags),
        }
    }
}

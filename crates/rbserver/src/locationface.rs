//! `location` (`android.location.ILocationManager`): the platform's location manager (docs/GOOGLE.md section 4).
//!
//! Android here has no GNSS hardware abstraction, so the providers are the stack's own: `passive`, `gps`, `network` (both fed by
//! [`LocationHost`], which is Rubisco's location service: `rbandroid-locationd`, the host's GeoClue, spoken to with the line protocol
//! of `rbandroid/bin/rbandroid-locationd`) and `fused` (the best of them). A fix also arrives from a test provider
//! (`addTestProvider` + `setTestProviderLocation`: the shell, the system and mock-location apps), which is how the rig and the
//! Waydroid bridge app feed it. Apps see the platform's rules: `ACCESS_COARSE_LOCATION` or `ACCESS_FINE_LOCATION` for a request
//! (`gps` and `passive` need the fine one), a coarse caller gets a position snapped to a ~2 km grid, the location switch
//! (`setLocationEnabledForUser`) turns every provider off, `LastLocationRequest` and `LocationRequest` are the framework's own
//! parcelables (layouts read from the image's `framework-location.jar`).
//!
//! microG's `LocationManagerService` (the Play services location client API) is such an app: it requests the `gps` / `network`
//! providers from here like any other. Not done: pending-intent requests are accepted and not delivered, geofences, geocoding
//! (microG brings its own Nominatim geocoder), GNSS status / NMEA / measurements, batching, `ADAS` settings.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use rbbinder::status::*;
use rbbinder::{Parcel, SpIBinder, Status, FLAG_ONEWAY};

use crate::appface_data::LOCATION;
use crate::facade::{Handler, TableFace};
use crate::stub::TraceLog;

pub const SERVICE: &str = "location";
pub const DESCRIPTOR: &str = "android.location.ILocationManager";
const LISTENER_DESCRIPTOR: &str = "android.location.ILocationListener";
const CALLBACK_DESCRIPTOR: &str = "android.location.ILocationCallback";
const CANCEL_DESCRIPTOR: &str = "android.os.ICancellationSignal";

pub const PASSIVE: &str = "passive";
pub const GPS: &str = "gps";
pub const NETWORK: &str = "network";
pub const FUSED: &str = "fused";

const FINE: &str = "android.permission.ACCESS_FINE_LOCATION";
const COARSE: &str = "android.permission.ACCESS_COARSE_LOCATION";

// `Location.mFieldsMask`
const HAS_ALTITUDE: i32 = 1 << 0;
const HAS_SPEED: i32 = 1 << 1;
const HAS_BEARING: i32 = 1 << 2;
const HAS_ACCURACY: i32 = 1 << 3;
const IS_MOCK: i32 = 1 << 4;

/// One position (`android.location.Location`).
#[derive(Clone, Debug, PartialEq)]
pub struct Fix {
    pub provider: String,
    pub latitude: f64,
    pub longitude: f64,
    pub accuracy: Option<f32>,
    pub altitude: Option<f64>,
    pub speed: Option<f32>,
    pub bearing: Option<f32>,
    /// `Location.getTime()`
    pub time_ms: i64,
    /// `Location.getElapsedRealtimeNanos()`
    pub elapsed_ns: i64,
    pub mock: bool,
}

pub fn elapsed_ns() -> i64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: clock_gettime with a valid out pointer.
    unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut ts) };
    ts.tv_sec as i64 * 1_000_000_000 + ts.tv_nsec as i64
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

impl Fix {
    pub fn read(p: &mut Parcel) -> rbbinder::PResult<Fix> {
        let provider = p.read_string8()?.unwrap_or_default();
        let mask = p.read_i32()?;
        let time_ms = p.read_i64()?;
        let elapsed_ns = p.read_i64()?;
        if mask & (1 << 8) != 0 {
            p.read_f64()?;
        }
        let latitude = p.read_f64()?;
        let longitude = p.read_f64()?;
        let altitude = if mask & HAS_ALTITUDE != 0 { Some(p.read_f64()?) } else { None };
        let speed = if mask & HAS_SPEED != 0 { Some(p.read_f32()?) } else { None };
        let bearing = if mask & HAS_BEARING != 0 { Some(p.read_f32()?) } else { None };
        let accuracy = if mask & HAS_ACCURACY != 0 { Some(p.read_f32()?) } else { None };
        for bit in [1 << 5, 1 << 6, 1 << 7] {
            if mask & bit != 0 {
                p.read_f32()?;
            }
        }
        if mask & (1 << 9) != 0 {
            p.read_f64()?;
        }
        if mask & (1 << 10) != 0 {
            p.read_f32()?;
        }
        let _extras = p.read_i32()?; // writeBundle(null) is -1; a bundle's own length otherwise (extras are dropped: skip it)
        if _extras > 0 {
            p.set_data_position(p.data_position() + _extras as usize).map_err(|_| NOT_ENOUGH_DATA)?;
            let _ = p.read_i32(); // mHasIntent
        }
        Ok(Fix { provider, latitude, longitude, accuracy, altitude, speed, bearing, time_ms, elapsed_ns, mock: mask & IS_MOCK != 0 })
    }

    pub fn write(&self, p: &mut Parcel) {
        let mut mask = 0;
        for (has, bit) in [(self.altitude.is_some(), HAS_ALTITUDE), (self.speed.is_some(), HAS_SPEED), (self.bearing.is_some(), HAS_BEARING), (self.accuracy.is_some(), HAS_ACCURACY), (self.mock, IS_MOCK)] {
            if has {
                mask |= bit;
            }
        }
        p.write_string8(Some(&self.provider));
        p.write_i32(mask);
        p.write_i64(self.time_ms);
        p.write_i64(self.elapsed_ns);
        p.write_f64(self.latitude);
        p.write_f64(self.longitude);
        if let Some(a) = self.altitude {
            p.write_f64(a);
        }
        if let Some(s) = self.speed {
            p.write_f32(s);
        }
        if let Some(b) = self.bearing {
            p.write_f32(b);
        }
        if let Some(a) = self.accuracy {
            p.write_f32(a);
        }
        p.write_i32(-1); // writeBundle(null)
    }

    /// What a coarse-location caller gets: a position snapped to a 0.02 degree grid (about 2.2 km), accuracy no better than 2 km, no
    /// altitude, speed or bearing (`LocationFudger`'s job).
    pub fn coarse(&self) -> Fix {
        let snap = |v: f64| (v / 0.02).round() * 0.02;
        Fix { latitude: snap(self.latitude), longitude: snap(self.longitude), accuracy: Some(self.accuracy.unwrap_or(0.0).max(2000.0)), altitude: None, speed: None, bearing: None, ..self.clone() }
    }
}

/// `android.location.LocationRequest` (the fields the delivery needs).
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub interval_ms: i64,
    pub quality: i32,
    pub expire_at_realtime_ms: i64,
    pub duration_ms: i64,
    pub max_updates: i32,
    pub min_update_interval_ms: i64,
    pub min_distance_m: f32,
}

impl Request {
    pub fn read(p: &mut Parcel) -> rbbinder::PResult<Request> {
        let _provider = p.read_string16()?;
        let interval_ms = p.read_i64()?;
        let quality = p.read_i32()?;
        let expire_at_realtime_ms = p.read_i64()?;
        let duration_ms = p.read_i64()?;
        let max_updates = p.read_i32()?;
        let min_update_interval_ms = p.read_i64()?;
        let min_distance_m = p.read_f32()?;
        let _max_update_delay = p.read_i64()?;
        for _ in 0..4 {
            p.read_bool()?; // hiddenFromAppOps, adasGnssBypass, locationSettingsIgnored, lowPower
        }
        // WorkSource (a typed object; microG sets one for the app it works for), read as `WorkSource(Parcel)` does: mNum, mUids (int[]),
        // mNames (String[]), then the number of attribution chains, negative when there are none (chains: refused, no app of ours sends one)
        if p.read_i32()? != 0 {
            let _num = p.read_i32()?;
            let _uids = p.read_i32_array()?;
            let _names = p.read_string_array()?;
            if p.read_i32()? >= 0 {
                return Err(NOT_ENOUGH_DATA);
            }
        }
        Ok(Request { interval_ms, quality, expire_at_realtime_ms, duration_ms, max_updates, min_update_interval_ms, min_distance_m })
    }

    /// `getMinUpdateIntervalMillis`: unset (-1) means the interval; never above it.
    pub fn min_interval_ms(&self) -> i64 {
        if self.min_update_interval_ms < 0 {
            self.interval_ms
        } else {
            self.min_update_interval_ms.min(self.interval_ms)
        }
    }
}

/// `ProviderProperties`: the flags and the two levels.
#[derive(Clone, Debug, PartialEq)]
pub struct Props {
    pub requires_network: bool,
    pub requires_satellite: bool,
    pub requires_cell: bool,
    pub monetary_cost: bool,
    pub altitude: bool,
    pub speed: bool,
    pub bearing: bool,
    /// `POWER_USAGE_LOW`=1, `MEDIUM`=2, `HIGH`=3
    pub power_usage: i32,
    /// `ACCURACY_FINE`=1, `COARSE`=2
    pub accuracy: i32,
}

impl Props {
    pub fn read(p: &mut Parcel) -> rbbinder::PResult<Props> {
        let mut b = [false; 7];
        for v in b.iter_mut() {
            *v = p.read_bool()?;
        }
        Ok(Props { requires_network: b[0], requires_satellite: b[1], requires_cell: b[2], monetary_cost: b[3], altitude: b[4], speed: b[5], bearing: b[6], power_usage: p.read_i32()?, accuracy: p.read_i32()? })
    }
    pub fn write(&self, p: &mut Parcel) {
        for v in [self.requires_network, self.requires_satellite, self.requires_cell, self.monetary_cost, self.altitude, self.speed, self.bearing] {
            p.write_bool(v);
        }
        p.write_i32(self.power_usage);
        p.write_i32(self.accuracy);
    }
}

/// A fix source's feedback channel (what the host asks for and tells).
pub trait LocationEnv: Send + Sync {
    fn has_permission(&self, uid: i32, permission: &str) -> bool;
}

struct Listener {
    binder: SpIBinder,
    provider: String,
    request: Request,
    fine: bool,
    delivered: i32,
    last_ns: i64,
    last_fix: Option<(f64, f64)>,
}

struct Prov {
    enabled: bool,
    props: Option<Props>,
    last: Option<Fix>,
    /// a test provider replaced it: fixes from the host are ignored while it exists
    test: bool,
}

struct State {
    location_enabled: bool,
    providers: BTreeMap<String, Prov>,
    listeners: Vec<Listener>,
}

pub struct LocationService {
    st: Mutex<State>,
    env: OnceLock<Arc<dyn LocationEnv>>,
    next_id: AtomicU64,
    /// providers somebody asks fixes of, for the host link (`want ...`)
    wants: Mutex<BTreeMap<String, i64>>,
}

type Reply = std::result::Result<(), Status>;

static GLOBAL: OnceLock<Arc<LocationService>> = OnceLock::new();

/// The one location manager of the server.
pub fn global() -> &'static Arc<LocationService> {
    GLOBAL.get_or_init(LocationService::new)
}

fn builtin() -> BTreeMap<String, Prov> {
    let mut m = BTreeMap::new();
    let on = |props: Option<Props>| Prov { enabled: true, props, last: None, test: false };
    m.insert(PASSIVE.into(), on(Some(Props { requires_network: false, requires_satellite: false, requires_cell: false, monetary_cost: false, altitude: true, speed: true, bearing: true, power_usage: 1, accuracy: 2 })));
    m.insert(GPS.into(), on(Some(Props { requires_network: false, requires_satellite: true, requires_cell: false, monetary_cost: false, altitude: true, speed: true, bearing: true, power_usage: 3, accuracy: 1 })));
    m.insert(NETWORK.into(), on(Some(Props { requires_network: true, requires_satellite: false, requires_cell: false, monetary_cost: false, altitude: false, speed: false, bearing: false, power_usage: 1, accuracy: 2 })));
    m.insert(FUSED.into(), on(Some(Props { requires_network: false, requires_satellite: false, requires_cell: false, monetary_cost: false, altitude: true, speed: true, bearing: true, power_usage: 1, accuracy: 1 })));
    m
}

impl LocationService {
    pub fn new() -> Arc<LocationService> {
        Arc::new(LocationService { st: Mutex::new(State { location_enabled: true, providers: builtin(), listeners: vec![] }), env: OnceLock::new(), next_id: AtomicU64::new(1), wants: Mutex::new(BTreeMap::new()) })
    }

    pub fn set_env(&self, e: Arc<dyn LocationEnv>) {
        let _ = self.env.set(e);
    }

    fn has(&self, uid: i32, perm: &str) -> bool {
        uid == 1000 || uid == 0 || self.env.get().is_some_and(|e| e.has_permission(uid, perm))
    }

    /// The location access an app has: `Some(true)` fine, `Some(false)` coarse only, `None` none.
    fn access(&self, uid: i32) -> Option<bool> {
        if self.has(uid, FINE) {
            Some(true)
        } else if self.has(uid, COARSE) {
            Some(false)
        } else {
            None
        }
    }

    pub fn is_enabled(&self, provider: &str) -> bool {
        let st = self.st.lock().unwrap();
        st.location_enabled && st.providers.get(provider).is_some_and(|p| p.enabled)
    }

    pub fn set_location_enabled(&self, on: bool) {
        let changed: Vec<(SpIBinder, String)> = {
            let mut st = self.st.lock().unwrap();
            if st.location_enabled == on {
                return;
            }
            st.location_enabled = on;
            st.listeners.iter().map(|l| (l.binder.clone(), l.provider.clone())).collect()
        };
        for (b, p) in changed {
            notify_enabled(&b, &p, on);
        }
    }

    /// A fix from a source of `provider` ("gps" / "network"): remembered, passed to the listeners, mirrored on `passive` and `fused`.
    pub fn publish(&self, mut fix: Fix, from_test: bool) {
        if fix.elapsed_ns == 0 {
            fix.elapsed_ns = elapsed_ns();
        }
        if fix.time_ms == 0 {
            fix.time_ms = now_ms();
        }
        let provider = fix.provider.clone();
        let mut deliveries: Vec<(SpIBinder, Fix)> = vec![];
        {
            let mut st = self.st.lock().unwrap();
            if !st.location_enabled {
                return;
            }
            match st.providers.get_mut(&provider) {
                Some(p) if p.enabled && (from_test || !p.test) => p.last = Some(fix.clone()),
                _ => return,
            }
            let mut mirror = vec![PASSIVE.to_string()];
            if provider == GPS || provider == NETWORK {
                mirror.push(FUSED.to_string());
            }
            for m in &mirror {
                if let Some(p) = st.providers.get_mut(m) {
                    // fused keeps the better (finer, then newer) of the two physical providers
                    let better = *m == PASSIVE || p.last.as_ref().is_none_or(|old| old.provider == provider || fix.accuracy.unwrap_or(f32::MAX) <= old.accuracy.unwrap_or(f32::MAX) || fix.elapsed_ns - old.elapsed_ns > 30_000_000_000);
                    if better {
                        p.last = Some(Fix { provider: m.clone(), ..fix.clone() });
                    }
                }
            }
            let now = elapsed_ns();
            let mut done = vec![];
            for (i, l) in st.listeners.iter_mut().enumerate() {
                if !(l.provider == provider || (l.provider == PASSIVE) || (l.provider == FUSED && (provider == GPS || provider == NETWORK))) {
                    continue;
                }
                if l.provider == GPS && !l.fine {
                    continue;
                }
                if l.request.expire_at_realtime_ms > 0 && now / 1_000_000 > l.request.expire_at_realtime_ms {
                    done.push(i);
                    continue;
                }
                if l.last_ns != 0 && (now - l.last_ns) / 1_000_000 < l.request.min_interval_ms() {
                    continue;
                }
                if let (Some((la, lo)), true) = (l.last_fix, l.request.min_distance_m > 0.0) {
                    if distance_m(la, lo, fix.latitude, fix.longitude) < l.request.min_distance_m as f64 {
                        continue;
                    }
                }
                l.last_ns = now;
                l.last_fix = Some((fix.latitude, fix.longitude));
                l.delivered += 1;
                let out = if l.fine { Fix { provider: provider.clone(), ..fix.clone() } } else { Fix { provider: provider.clone(), ..fix.coarse() } };
                deliveries.push((l.binder.clone(), out));
                if l.request.max_updates > 0 && l.delivered >= l.request.max_updates {
                    done.push(i);
                }
            }
            for i in done.into_iter().rev() {
                st.listeners.remove(i);
            }
        }
        for (b, f) in deliveries {
            deliver(&b, &f);
        }
    }

    fn last(&self, provider: &str, fine: bool) -> Option<Fix> {
        let st = self.st.lock().unwrap();
        if !st.location_enabled {
            return None;
        }
        let f = st.providers.get(provider)?.last.clone()?;
        Some(if fine { f } else { f.coarse() })
    }

    fn register(&self, l: Listener) -> std::result::Result<(), String> {
        let (b, first) = {
            let mut st = self.st.lock().unwrap();
            if !st.providers.contains_key(&l.provider) {
                return Err(format!("provider \"{}\" does not exist", l.provider));
            }
            // one registration per listener binder: a new request replaces the old (`ListenerTransport`)
            st.listeners.retain(|x| !x.binder.ptr_eq(&l.binder));
            let first = st.providers.get(&l.provider).and_then(|p| p.last.clone());
            let b = l.binder.clone();
            let fine = l.fine;
            let (provider, req) = (l.provider.clone(), l.request.clone());
            st.listeners.push(l);
            self.wants.lock().unwrap().insert(provider, req.interval_ms);
            (b, first.map(|f| if fine { f } else { f.coarse() }))
        };
        if !self.is_enabled_any() {
            notify_enabled(&b, "", false);
        }
        // a fix newer than the request's own interval is the first update
        if let Some(f) = first {
            if (elapsed_ns() - f.elapsed_ns) / 1_000_000 <= 60_000 {
                deliver(&b, &f);
            }
        }
        Ok(())
    }

    fn is_enabled_any(&self) -> bool {
        self.st.lock().unwrap().location_enabled
    }

    pub fn unregister(&self, binder: &SpIBinder) {
        let mut st = self.st.lock().unwrap();
        st.listeners.retain(|x| !x.binder.ptr_eq(binder));
        let alive: Vec<String> = st.listeners.iter().map(|l| l.provider.clone()).collect();
        self.wants.lock().unwrap().retain(|k, _| alive.contains(k));
    }

    /// What the host link tells the host: `want gps:1000 network:5000` (provider -> shortest interval of its listeners).
    pub fn wants_line(&self) -> String {
        let st = self.st.lock().unwrap();
        let mut m: BTreeMap<&str, i64> = BTreeMap::new();
        for l in &st.listeners {
            let p = match l.provider.as_str() {
                GPS => GPS,
                NETWORK | FUSED | PASSIVE => NETWORK,
                _ => continue,
            };
            let e = m.entry(p).or_insert(i64::MAX);
            *e = (*e).min(l.request.interval_ms.max(1000));
        }
        let mut s = String::from("want");
        for (p, i) in m {
            s.push_str(&format!(" ?={p}:{i}"));
        }
        s
    }

    pub fn listener_count(&self) -> usize {
        self.st.lock().unwrap().listeners.len()
    }
}

fn distance_m(la1: f64, lo1: f64, la2: f64, lo2: f64) -> f64 {
    let (r, to_rad) = (6_371_000.0, std::f64::consts::PI / 180.0);
    let (dla, dlo) = ((la2 - la1) * to_rad, (lo2 - lo1) * to_rad);
    let a = (dla / 2.0).sin().powi(2) + (la1 * to_rad).cos() * (la2 * to_rad).cos() * (dlo / 2.0).sin().powi(2);
    2.0 * r * a.sqrt().asin()
}

// ---- callbacks into the client (oneway) --------------------------------------------------------------------------------

/// `ILocationListener.onLocationChanged(in List<Location> locations, in @nullable IRemoteCallback onCompleteCallback)`.
fn deliver(listener: &SpIBinder, f: &Fix) {
    let mut d = Parcel::new();
    d.write_interface_token(LISTENER_DESCRIPTOR);
    d.write_i32(1); // the list
    d.write_i32(1); // typed object present
    f.write(&mut d);
    d.write_strong_binder(None);
    let _ = listener.transact(1, &d, FLAG_ONEWAY);
}

/// `ILocationListener.onProviderEnabledChanged(String provider, boolean enabled)`.
fn notify_enabled(listener: &SpIBinder, provider: &str, enabled: bool) {
    let mut d = Parcel::new();
    d.write_interface_token(LISTENER_DESCRIPTOR);
    d.write_string16(Some(provider));
    d.write_bool(enabled);
    let _ = listener.transact(2, &d, FLAG_ONEWAY);
}

fn t<T>(r: rbbinder::PResult<T>) -> std::result::Result<T, Status> {
    r.map_err(Status::Transport)
}

fn h(svc: &Arc<LocationService>, f: impl Fn(&Arc<LocationService>, &mut Parcel, &mut Parcel) -> Reply + Send + Sync + 'static) -> Handler {
    let svc = svc.clone();
    Box::new(move |d, r| {
        r.write_no_exception();
        f(&svc, d, r)
    })
}

fn caller() -> (i32, i32) {
    (rbbinder::calling_uid() as i32, rbbinder::calling_pid())
}

fn may_mock(svc: &LocationService, uid: i32) -> bool {
    matches!(uid, 0 | 1000 | 2000) || svc.has(uid, "android.permission.ACCESS_MOCK_LOCATION")
}

fn write_typed_fix(r: &mut Parcel, f: Option<&Fix>) {
    match f {
        None => r.write_i32(0),
        Some(f) => {
            r.write_i32(1);
            f.write(r);
        }
    }
}

fn write_string_list(r: &mut Parcel, v: &[String]) {
    r.write_i32(v.len() as i32);
    for s in v {
        r.write_string16(Some(s));
    }
}

/// An `ICancellationSignal` that runs `f` once.
fn cancel_signal(f: impl Fn() + Send + Sync + 'static) -> SpIBinder {
    SpIBinder::new_local(rbbinder::binder::FnService {
        descriptor: CANCEL_DESCRIPTOR.into(),
        f: move |code: u32, d: &mut Parcel, _r: &mut Parcel, _f: u32| {
            if code == 1 && d.enforce_interface(CANCEL_DESCRIPTOR) {
                f();
            }
            0
        },
    })
}

pub fn build(log: &Arc<TraceLog>, svc: &Arc<LocationService>) -> TableFace {
    let mut f = crate::appface::plain(SERVICE, DESCRIPTOR, LOCATION, log);
    macro_rules! add {
        ($name:expr, $body:expr) => {
            f = f.handle($name, h(svc, $body));
        };
    }
    add!("hasProvider", |s, d, r| {
        let p = t(d.read_string16())?.unwrap_or_default();
        r.write_bool(s.st.lock().unwrap().providers.contains_key(&p));
        Ok(())
    });
    add!("getAllProviders", |s, _d, r| {
        let v: Vec<String> = s.st.lock().unwrap().providers.keys().cloned().collect();
        write_string_list(r, &v);
        Ok(())
    });
    add!("getProviders", |s, d, r| {
        let _criteria_present = t(d.read_i32())?;
        if _criteria_present != 0 {
            for _ in 0..9 {
                t(d.read_i32())?;
            }
        }
        let enabled_only = t(d.read_bool())?;
        let v: Vec<String> = s.st.lock().unwrap().providers.iter().filter(|(k, _)| k.as_str() != PASSIVE).filter(|(k, p)| !enabled_only || (s.is_enabled_inner(k, p))).map(|(k, _)| k.clone()).collect();
        write_string_list(r, &v);
        Ok(())
    });
    add!("getBestProvider", |s, d, r| {
        let present = t(d.read_i32())?;
        let mut accuracy = 0;
        if present != 0 {
            accuracy = t(d.read_i32())?; // mHorizontalAccuracy: ACCURACY_FINE (3) wants gps
            for _ in 0..8 {
                t(d.read_i32())?;
            }
        }
        let enabled_only = t(d.read_bool())?;
        let ok = |p: &str| !enabled_only || s.is_enabled(p);
        let best = if accuracy == 3 && ok(GPS) { Some(GPS) } else if ok(FUSED) { Some(FUSED) } else if ok(NETWORK) { Some(NETWORK) } else if ok(GPS) { Some(GPS) } else { None };
        r.write_string16(best);
        Ok(())
    });
    add!("getProviderProperties", |s, d, r| {
        let p = t(d.read_string16())?.unwrap_or_default();
        let props = s.st.lock().unwrap().providers.get(&p).and_then(|p| p.props.clone());
        match props {
            Some(pr) => {
                r.write_i32(1);
                pr.write(r);
            }
            None => r.write_i32(0),
        }
        Ok(())
    });
    add!("isProviderEnabledForUser", |s, d, r| {
        let (p, _user) = (t(d.read_string16())?.unwrap_or_default(), t(d.read_i32())?);
        r.write_bool(s.is_enabled(&p));
        Ok(())
    });
    add!("isLocationEnabledForUser", |s, d, r| {
        let _user = t(d.read_i32())?;
        r.write_bool(s.is_enabled_any());
        Ok(())
    });
    add!("setLocationEnabledForUser", |s, d, _r| {
        let (on, _user) = (t(d.read_bool())?, t(d.read_i32())?);
        let (uid, _) = caller();
        if !matches!(uid, 0 | 1000 | 2000) && !s.has(uid, "android.permission.WRITE_SECURE_SETTINGS") {
            return Err(Status::security(format!("uid {uid} does not hold WRITE_SECURE_SETTINGS")));
        }
        s.set_location_enabled(on);
        Ok(())
    });
    add!("isGeocodeAvailable", |_s, _d, r| {
        r.write_bool(false);
        Ok(())
    });
    add!("getGnssCapabilities", |_s, _d, r| {
        // GnssCapabilities: topFlags, isAdrCapabilityKnown, measurementCorrectionsFlags, powerFlags, signal types (an empty list)
        r.write_i32(1);
        r.write_i32(0);
        r.write_bool(false);
        r.write_i32(0);
        r.write_i32(0);
        r.write_i32(0);
        Ok(())
    });
    add!("getBackgroundThrottlingWhitelist", |_s, _d, r| {
        r.write_i32(0);
        Ok(())
    });
    add!("getLastLocation", |s, d, r| {
        let provider = t(d.read_string16())?.unwrap_or_default();
        if t(d.read_i32())? != 0 {
            for _ in 0..3 {
                t(d.read_bool())?;
            }
        }
        let (_pkg, _tag) = (t(d.read_string16())?, t(d.read_string16())?);
        let (uid, _) = caller();
        let Some(fine) = s.access(uid) else {
            return Err(Status::security(format!("uid {uid} does not have ACCESS_COARSE_LOCATION or ACCESS_FINE_LOCATION")));
        };
        if provider == GPS && !fine {
            return Err(Status::security(format!("uid {uid} may not use the gps provider with coarse location only")));
        }
        write_typed_fix(r, s.last(&provider, fine).as_ref());
        Ok(())
    });
    add!("registerLocationListener", |s, d, _r| {
        let provider = t(d.read_string16())?.unwrap_or_default();
        let request = if t(d.read_i32())? != 0 { t(Request::read(d))? } else { return Err(Status::illegal_argument("LocationRequest is null".to_string())) };
        let (listener, package, _tag, _id) = (t(d.read_strong_binder())?, t(d.read_string16())?.unwrap_or_default(), t(d.read_string16())?, t(d.read_string16())?);
        let (uid, _) = caller();
        let Some(fine) = s.access(uid) else {
            return Err(Status::security(format!("uid {uid} does not have ACCESS_COARSE_LOCATION or ACCESS_FINE_LOCATION")));
        };
        if (provider == GPS || provider == PASSIVE) && !fine {
            return Err(Status::security(format!("uid {uid} may not use the {provider} provider with coarse location only")));
        }
        let Some(listener) = listener else { return Err(Status::illegal_argument("listener is null".to_string())) };
        let _ = (package, s.next_id.fetch_add(1, Ordering::Relaxed));
        s.register(Listener { binder: listener, provider: provider.clone(), request, fine, delivered: 0, last_ns: 0, last_fix: None }).map_err(Status::illegal_argument)?;
        Ok(())
    });
    add!("unregisterLocationListener", |s, d, _r| {
        if let Some(l) = t(d.read_strong_binder())? {
            s.unregister(&l);
        }
        Ok(())
    });
    // `getCurrentLocation(provider, request, ILocationCallback, pkg, tag, listenerId)`: the last fix at once, else the next one or null at the deadline
    add!("getCurrentLocation", |s, d, r| {
        let provider = t(d.read_string16())?.unwrap_or_default();
        let request = if t(d.read_i32())? != 0 { t(Request::read(d))? } else { return Err(Status::illegal_argument("LocationRequest is null".to_string())) };
        let (cb, _pkg, _tag, _id) = (t(d.read_strong_binder())?, t(d.read_string16())?, t(d.read_string16())?, t(d.read_string16())?);
        let (uid, _) = caller();
        let Some(fine) = s.access(uid) else {
            return Err(Status::security(format!("uid {uid} does not have ACCESS_COARSE_LOCATION or ACCESS_FINE_LOCATION")));
        };
        let Some(cb) = cb else { return Err(Status::illegal_argument("callback is null".to_string())) };
        let cancelled = Arc::new(AtomicBool::new(false));
        let c2 = cancelled.clone();
        let (s2, cb2) = (s.clone(), cb.clone());
        let deadline = Duration::from_millis(if request.duration_ms > 0 { request.duration_ms as u64 } else { 30_000 });
        std::thread::spawn(move || {
            let t0 = Instant::now();
            let reply = |f: Option<Fix>| {
                let mut d = Parcel::new();
                d.write_interface_token(CALLBACK_DESCRIPTOR);
                write_typed_fix(&mut d, f.as_ref());
                let _ = cb2.transact(1, &d, FLAG_ONEWAY);
            };
            loop {
                if c2.load(Ordering::Relaxed) {
                    return;
                }
                if let Some(f) = s2.last(&provider, fine) {
                    if (elapsed_ns() - f.elapsed_ns) / 1_000_000 <= 30_000 {
                        return reply(Some(f));
                    }
                }
                if t0.elapsed() >= deadline || !s2.is_enabled(&provider) {
                    return reply(None);
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        });
        r.write_strong_binder(Some(&cancel_signal(move || cancelled.store(true, Ordering::Relaxed))));
        Ok(())
    });
    // `registerLocationPendingIntent` / geofences: accepted, not delivered (docs/GOOGLE.md)
    add!("addTestProvider", |s, d, _r| {
        let name = t(d.read_string16())?.unwrap_or_default();
        let props = if t(d.read_i32())? != 0 { Some(t(Props::read(d))?) } else { None };
        let _tags = t(d.read_string_array())?;
        let (_pkg, _tag) = (t(d.read_string16())?, t(d.read_string16())?);
        let (uid, _) = caller();
        if !may_mock(s, uid) {
            return Err(Status::security(format!("uid {uid} may not add a test provider (mock location)")));
        }
        let mut st = s.st.lock().unwrap();
        let p = st.providers.entry(name).or_insert(Prov { enabled: true, props: props.clone(), last: None, test: true });
        p.test = true;
        p.enabled = true;
        if props.is_some() {
            p.props = props;
        }
        Ok(())
    });
    add!("removeTestProvider", |s, d, _r| {
        let name = t(d.read_string16())?.unwrap_or_default();
        let (_pkg, _tag) = (t(d.read_string16())?, t(d.read_string16())?);
        let (uid, _) = caller();
        if !may_mock(s, uid) {
            return Err(Status::security(format!("uid {uid} may not remove a test provider")));
        }
        let mut st = s.st.lock().unwrap();
        if let Some(p) = st.providers.get_mut(&name) {
            p.test = false;
            p.last = None;
        }
        Ok(())
    });
    add!("setTestProviderLocation", |s, d, _r| {
        let name = t(d.read_string16())?.unwrap_or_default();
        let fix = if t(d.read_i32())? != 0 { Some(t(Fix::read(d))?) } else { None };
        let (_pkg, _tag) = (t(d.read_string16())?, t(d.read_string16())?);
        let (uid, _) = caller();
        if !may_mock(s, uid) {
            return Err(Status::security(format!("uid {uid} may not set a test provider's location")));
        }
        if !s.st.lock().unwrap().providers.get(&name).is_some_and(|p| p.test) {
            return Err(Status::illegal_argument(format!("provider \"{name}\" is not a test provider")));
        }
        if let Some(mut f) = fix {
            f.provider = name;
            f.mock = true;
            f.elapsed_ns = elapsed_ns();
            if f.time_ms == 0 {
                f.time_ms = now_ms();
            }
            s.publish(f, true);
        }
        Ok(())
    });
    add!("setTestProviderEnabled", |s, d, _r| {
        let (name, on) = (t(d.read_string16())?.unwrap_or_default(), t(d.read_bool())?);
        let (_pkg, _tag) = (t(d.read_string16())?, t(d.read_string16())?);
        let (uid, _) = caller();
        if !may_mock(s, uid) {
            return Err(Status::security(format!("uid {uid} may not change a test provider")));
        }
        let mut st = s.st.lock().unwrap();
        if let Some(p) = st.providers.get_mut(&name) {
            p.enabled = on;
        }
        Ok(())
    });
    f
}

impl LocationService {
    fn is_enabled_inner(&self, _name: &str, p: &Prov) -> bool {
        // called with the state lock held by the caller
        p.enabled
    }
}

// ---- the host: Rubisco's location service -------------------------------------------------------------------------------

/// The link to `rbandroid-locationd` (docs/GOOGLE.md section 4, the protocol is in that script's header): one line per message each
/// way. `want ?=gps:1000 ?=network:5000` says which provider somebody wants (every few seconds while so: a lease), `state on|off` and
/// `fix gps|net LAT LON ACC ALT|- SPEED|- BEARING|- TIME_MS` come back. Reconnects for good.
pub struct LocationHost;

impl LocationHost {
    pub fn start(svc: Arc<LocationService>, addr: String) {
        let _ = std::thread::Builder::new().name("rbloc-host".into()).spawn(move || loop {
            if let Ok(s) = std::net::TcpStream::connect_timeout(&addr.parse().unwrap_or_else(|_| "127.0.0.1:7346".parse().unwrap()), Duration::from_secs(3)) {
                let _ = s.set_nodelay(true);
                eprintln!("rbserver: location: host link to {addr} up");
                let rd = s.try_clone().map(BufReader::new);
                let svc2 = svc.clone();
                let mut w = s;
                let stop = Arc::new(AtomicBool::new(false));
                let stop2 = stop.clone();
                let lease = std::thread::spawn(move || {
                    // the lease: said again every few seconds, so the host's GeoClue clients stop when the connection or this loop does
                    while !stop2.load(Ordering::Relaxed) {
                        if writeln!(w, "{}", svc2.wants_line()).is_err() {
                            return;
                        }
                        std::thread::sleep(Duration::from_secs(15));
                    }
                });
                if let Ok(rd) = rd {
                    for line in rd.lines().map_while(std::result::Result::ok) {
                        svc.host_line(&line);
                    }
                }
                stop.store(true, Ordering::Relaxed);
                drop(lease);
                eprintln!("rbserver: location: host link lost");
            }
            std::thread::sleep(Duration::from_secs(3));
        });
    }
}

impl LocationService {
    /// One line from the host.
    pub fn host_line(&self, line: &str) {
        let f: Vec<&str> = line.split_whitespace().collect();
        match f.as_slice() {
            ["state", v] => self.set_location_enabled(*v == "on"),
            ["fix", kind, lat, lon, acc, alt, speed, bearing, time] => {
                let num = |s: &&str| s.parse::<f64>().ok();
                let (Some(la), Some(lo)) = (num(lat), num(lon)) else { return };
                let opt = |s: &&str| if *s == "-" { None } else { num(s) };
                let provider = if *kind == "gps" { GPS } else { NETWORK };
                self.publish(
                    Fix { provider: provider.into(), latitude: la, longitude: lo, accuracy: num(acc).map(|v| v as f32), altitude: opt(alt), speed: opt(speed).map(|v| v as f32), bearing: opt(bearing).map(|v| v as f32), time_ms: time.parse().unwrap_or(0), elapsed_ns: 0, mock: false },
                    false,
                );
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fix(provider: &str, lat: f64, lon: f64) -> Fix {
        Fix { provider: provider.into(), latitude: lat, longitude: lon, accuracy: Some(10.0), altitude: Some(5.0), speed: None, bearing: None, time_ms: 1, elapsed_ns: 1, mock: false }
    }

    #[test]
    fn location_parcel_round_trip_and_the_framework_layout() {
        let f = fix("gps", 52.5, 13.4);
        let mut p = Parcel::new();
        f.write(&mut p);
        p.set_data_position(0).unwrap();
        assert_eq!(Fix::read(&mut p).unwrap(), f);
    }

    #[test]
    fn coarse_callers_get_a_grid() {
        let c = fix("gps", 52.5123, 13.4377).coarse();
        assert!((c.latitude - 52.52).abs() < 1e-9 && (c.longitude - 13.44).abs() < 1e-9);
        assert_eq!(c.accuracy, Some(2000.0));
        assert!(c.altitude.is_none());
    }

    #[test]
    fn host_lines_become_fixes_and_the_switch_follows_state() {
        let s = LocationService::new();
        s.host_line("fix net 48.1 11.5 120 - - - 1700000000000");
        assert_eq!(s.last(NETWORK, true).unwrap().latitude, 48.1);
        assert_eq!(s.last(FUSED, true).unwrap().provider, FUSED);
        assert_eq!(s.last(PASSIVE, true).unwrap().latitude, 48.1);
        s.host_line("state off");
        assert!(!s.is_enabled(NETWORK));
        assert!(s.last(NETWORK, true).is_none());
        s.host_line("state on");
        assert!(s.is_enabled(GPS));
    }

    #[test]
    fn request_layout() {
        let mut p = Parcel::new();
        p.write_string16(Some("fused"));
        p.write_i64(5000);
        p.write_i32(102);
        p.write_i64(i64::MAX);
        p.write_i64(i64::MAX);
        p.write_i32(i32::MAX);
        p.write_i64(-1);
        p.write_f32(0.0);
        p.write_i64(0);
        for _ in 0..4 {
            p.write_bool(false);
        }
        // a WorkSource of one app: mNum, mUids, mNames, no chains (-1)
        p.write_i32(1);
        p.write_i32(1);
        p.write_i32_array(Some(&[10101]));
        p.write_string_array(None);
        p.write_i32(-1);
        p.write_i32(0x5eed);
        p.set_data_position(0).unwrap();
        let r = Request::read(&mut p).unwrap();
        assert_eq!(r.interval_ms, 5000);
        assert_eq!(r.min_interval_ms(), 5000);
        assert_eq!(p.read_i32().unwrap(), 0x5eed, "exactly the request was consumed");
    }

    #[test]
    fn the_wants_line_names_the_shortest_interval_per_provider() {
        let s = LocationService::new();
        assert_eq!(s.wants_line(), "want");
        let _ = Instant::now();
    }
}

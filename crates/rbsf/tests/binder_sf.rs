//! The binder face against the real kernel binder driver (runs in the rootless VM through the
//! cargo runner): a Rust client doing what `libgui` does: look the services up, create a
//! connection, create layers, send `setTransactionState` with a buffer, receive the transaction
//! callbacks on its own listener binder, read vsync events from the BitTube, and so on.

use std::os::fd::{AsFd, FromRawFd, OwnedFd};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rbbinder::status::*;
use rbbinder::*;
use rbsf::aidl::*;
use rbsf::callbacks::*;
use rbsf::codes;
use rbsf::events::*;
use rbsf::gbuf::*;
use rbsf::host::*;
use rbsf::layer_state::*;
use rbsf::service::*;
use rbsf::txn::*;
use rbsf::wire::*;

static DEV_N: AtomicU32 = AtomicU32::new(0);
const PERIOD: i64 = 16_666_666;

fn device() -> PathBuf {
    let m = binderfs::sandbox_mount().expect("RB_BINDERFS not set: run through the VM runner (cargo test does)");
    let name = format!("sf{}-{}", std::process::id(), DEV_N.fetch_add(1, Ordering::Relaxed));
    binderfs::create_device(&m, &name).expect("create binder device")
}

#[derive(Clone, Default)]
struct SharedHost(Arc<Mutex<Vec<HostEffect>>>);
impl Host for SharedHost {
    fn apply(&mut self, e: HostEffect) {
        self.0.lock().unwrap().push(e);
    }
}

struct Rig {
    _server: Arc<ProcessState>,
    client: Arc<ProcessState>,
    sf: SurfaceFlinger,
    fx: Arc<Mutex<Vec<HostEffect>>>,
    legacy: SpIBinder,
    aidl: SpIBinder,
}

fn rig() -> Rig {
    let dev = device();
    let server = ProcessState::open(&dev, 8).unwrap();
    let host = SharedHost::default();
    let fx = host.0.clone();
    let sf = SurfaceFlinger::new(ServerConfig::default(), Box::new(host));
    let (l, a) = (sf.legacy_service(), sf.aidl_service());
    // a mini service manager: code 1 = getService(name)
    let sm = FnService {
        descriptor: "test.ServiceManager".into(),
        f: move |code: u32, data: &mut Parcel, reply: &mut Parcel, _f: u32| -> StatusT {
            if code != 1 || !data.enforce_interface("test.ServiceManager") {
                return UNKNOWN_TRANSACTION;
            }
            let name = data.read_str16().unwrap();
            reply.write_no_exception();
            match name.as_str() {
                SERVICE_NAME_LEGACY => reply.write_strong_binder(Some(&l)),
                SERVICE_NAME_AIDL => reply.write_strong_binder(Some(&a)),
                _ => reply.write_strong_binder(None),
            }
            OK
        },
    };
    server.become_context_manager(Arc::new(sm)).unwrap();
    server.start_thread_pool();
    let client = ProcessState::open(&dev, 4).unwrap();
    client.start_thread_pool();
    let cm = client.context_manager();
    let get = |n: &str| -> SpIBinder {
        let mut d = Parcel::new();
        d.write_interface_token("test.ServiceManager");
        d.write_str16(n);
        let mut r = cm.transact(1, &d, 0).unwrap();
        Status::read_header(&mut r).unwrap();
        r.read_strong_binder().unwrap().expect("service")
    };
    let legacy = get(SERVICE_NAME_LEGACY);
    let aidl = get(SERVICE_NAME_AIDL);
    Rig { _server: server, client, sf, fx, legacy, aidl }
}

fn call(b: &SpIBinder, desc: &str, code: u32, build: impl FnOnce(&mut Parcel)) -> std::result::Result<Parcel, Status> {
    let mut d = Parcel::new();
    d.write_interface_token(desc);
    build(&mut d);
    let mut r = b.transact(code, &d, 0).map_err(Status::Transport)?;
    Status::read_header(&mut r)?;
    Ok(r)
}

fn anon() -> SpIBinder {
    SpIBinder::new_local(FnService {
        descriptor: String::new(),
        f: |_c: u32, _d: &mut Parcel, _r: &mut Parcel, _f: u32| -> StatusT { OK },
    })
}

fn now() -> i64 {
    monotonic_ns()
}

#[derive(Debug)]
enum Cb {
    Completed(ListenerStats),
    Released(ReleaseCallbackId, bool, u32),
    Stalled(String),
    Capture(i32),
}

/// A client side `ITransactionCompletedListener` / `IScreenCaptureListener` binder.
fn listener() -> (SpIBinder, Receiver<Cb>) {
    let (tx, rx) = channel::<Cb>();
    let tx = Mutex::new(tx);
    let svc = FnService {
        descriptor: "android.gui.ITransactionComposerListener".into(),
        f: move |code: u32, d: &mut Parcel, _r: &mut Parcel, _f: u32| -> StatusT {
            let cfg = WireConfig::default();
            let tx: &Sender<Cb> = &tx.lock().unwrap();
            let token = d.read_interface_token().unwrap();
            if token == DESCRIPTOR_SCREEN_CAPTURE_LISTENER {
                assert!(d.read_marker().unwrap());
                // ScreenCaptureResults: bool buffer, bool fence, int32 status ...
                assert!(!d.read_bool().unwrap());
                assert!(!d.read_bool().unwrap());
                tx.send(Cb::Capture(d.read_i32().unwrap())).unwrap();
                return OK;
            }
            assert_eq!(token, DESCRIPTOR_TRANSACTION_COMPLETED_LISTENER);
            match code {
                ON_TRANSACTION_COMPLETED => {
                    assert!(d.read_marker().unwrap());
                    tx.send(Cb::Completed(ListenerStats::read_from_parcel(d, &cfg).unwrap())).unwrap();
                }
                ON_RELEASE_BUFFER => {
                    assert!(d.read_marker().unwrap());
                    let id = ReleaseCallbackId::read_from_parcel(d).unwrap();
                    let f = read_fence(d).unwrap();
                    let n = d.read_u32().unwrap();
                    tx.send(Cb::Released(id, f.is_valid(), n)).unwrap();
                }
                ON_TRANSACTION_QUEUE_STALLED => {
                    let len = d.read_i32().unwrap();
                    let b = d.read_byte_array_raw(len as usize);
                    tx.send(Cb::Stalled(String::from_utf8_lossy(&b).into())).unwrap();
                }
                _ => return UNKNOWN_TRANSACTION,
            }
            OK
        },
    };
    (SpIBinder::new_local(svc), rx)
}

trait RawBytes {
    fn read_byte_array_raw(&mut self, n: usize) -> Vec<u8>;
}
impl RawBytes for Parcel {
    fn read_byte_array_raw(&mut self, n: usize) -> Vec<u8> {
        self.read_raw(n).unwrap()
    }
}

fn memfd_like() -> OwnedFd {
    let mut p = [0i32; 2];
    // SAFETY: pipe(2).
    unsafe { libc::pipe(p.as_mut_ptr()) };
    // SAFETY: fresh descriptors.
    unsafe {
        libc::close(p[1]);
        OwnedFd::from_raw_fd(p[0])
    }
}

fn gbuf(id: u64) -> GraphicBuffer {
    GraphicBuffer {
        width: 1080,
        height: 2340,
        stride: 1088,
        format: 1,
        layer_count: 1,
        usage: 0x933,
        id,
        generation: 0,
        handle: Some(NativeHandle {
            fds: vec![Arc::new(memfd_like())],
            ints: RubiscoGralloc::make_ints(u32::from_le_bytes(*b"AB24"), &[(4352, 0, 10_000_000)], 0, 1088, 1, 0x933, false, id),
        }),
    }
}

struct App {
    rig: Rig,
    client_binder: SpIBinder,
}

fn app() -> App {
    let rig = rig();
    let mut r = call(&rig.aidl, DESC_SF_AIDL, codes::sf::CREATE_CONNECTION, |_| {}).unwrap();
    let client_binder = r.read_strong_binder().unwrap().expect("client");
    App { rig, client_binder }
}

impl App {
    fn create_surface(&self, name: &str, flags: i32, parent: Option<&SpIBinder>) -> std::result::Result<CreateSurfaceResult, Status> {
        let mut md = LayerMetadata::default();
        md.set_i32(METADATA_TASK_ID, 7);
        let mut r = call(&self.client_binder, DESC_CLIENT, codes::client::CREATE_SURFACE, |d| {
            d.write_str16(name);
            d.write_i32(flags);
            d.write_strong_binder(parent);
            d.write_marker(true);
            md.write(d);
        })?;
        assert!(r.read_marker().unwrap());
        Ok(CreateSurfaceResult::read_from_parcel(&mut r).unwrap())
    }

    fn set_transaction_state(&self, t: &TransactionState, token: &SpIBinder) {
        let mut d = Parcel::new();
        write_set_transaction_state(&mut d, t, Some(token), &WireConfig::default()).unwrap();
        let r = self.rig.legacy.transact(SET_TRANSACTION_STATE, &d, 0);
        assert!(r.is_ok(), "{r:?}");
    }

    fn vsync(&self) -> i64 {
        let t = now();
        self.rig.sf.vsync(t, t, PERIOD);
        t
    }

    fn commits(&self) -> Vec<u64> {
        self.rig
            .fx
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| if let HostEffect::Commit(c) = e { Some(c.commit_id) } else { None })
            .collect()
    }
}

fn recv<T>(rx: &Receiver<T>) -> T {
    rx.recv_timeout(Duration::from_secs(5)).expect("callback within 5 s")
}

// ---------------------------------------------------------------------------------------------------

#[test]
fn display_queries_like_surface_control_does_at_startup() {
    let a = app();
    // getPhysicalDisplayIds -> long[]
    let mut r = call(&a.rig.aidl, DESC_SF_AIDL, codes::sf::GET_PHYSICAL_DISPLAY_IDS, |_| {}).unwrap();
    let n = r.read_i32().unwrap();
    assert_eq!(n, 1);
    let id = r.read_u64().unwrap();
    assert_eq!(id, 0x1_0000_0001);
    // getPhysicalDisplayToken(id) -> IBinder
    let mut r = call(&a.rig.aidl, DESC_SF_AIDL, codes::sf::GET_PHYSICAL_DISPLAY_TOKEN, |d| d.write_u64(id)).unwrap();
    let tok = r.read_strong_binder().unwrap().expect("display token");
    // unknown id -> null
    let mut r = call(&a.rig.aidl, DESC_SF_AIDL, codes::sf::GET_PHYSICAL_DISPLAY_TOKEN, |d| d.write_u64(99)).unwrap();
    assert!(r.read_strong_binder().unwrap().is_none());
    // getStaticDisplayInfo / getDynamicDisplayInfoFromId / FromToken
    let mut r = call(&a.rig.aidl, DESC_SF_AIDL, codes::sf::GET_STATIC_DISPLAY_INFO, |d| d.write_u64(id)).unwrap();
    assert!(r.read_marker().unwrap());
    let s = StaticDisplayInfo::read_from_parcel(&mut r).unwrap();
    assert_eq!(s.density, 420.0 / 160.0);
    let mut r = call(&a.rig.aidl, DESC_SF_AIDL, codes::sf::GET_DYNAMIC_DISPLAY_INFO_FROM_ID, |d| d.write_u64(id)).unwrap();
    assert!(r.read_marker().unwrap());
    let dd = DynamicDisplayInfo::read_from_parcel(&mut r).unwrap();
    assert_eq!(dd.supported_display_modes[0].resolution, Size { width: 1080, height: 2340 });
    let mut r = call(&a.rig.aidl, DESC_SF_AIDL, codes::sf::GET_DYNAMIC_DISPLAY_INFO_FROM_TOKEN, |d| d.write_strong_binder(Some(&tok))).unwrap();
    assert!(r.read_marker().unwrap());
    assert_eq!(DynamicDisplayInfo::read_from_parcel(&mut r).unwrap(), dd);
    // getDisplayState(token)
    let mut r = call(&a.rig.aidl, DESC_SF_AIDL, codes::sf::GET_DISPLAY_STATE, |d| d.write_strong_binder(Some(&tok))).unwrap();
    assert!(r.read_marker().unwrap());
    let ds = DisplayStateInfo::read_from_parcel(&mut r).unwrap();
    assert_eq!((ds.orientation, ds.layer_stack_space_rect.width), (0, 1080));
    // an unknown token: NAME_NOT_FOUND as a service specific exception
    let bogus = anon();
    let e = call(&a.rig.aidl, DESC_SF_AIDL, codes::sf::GET_DISPLAY_STATE, |d| d.write_strong_binder(Some(&bogus))).unwrap_err();
    assert_eq!(e.exception_code(), Some(EX_SERVICE_SPECIFIC));
    // the rest of what libgui asks at startup
    let mut r = call(&a.rig.aidl, DESC_SF_AIDL, codes::sf::GET_MAX_ACQUIRED_BUFFER_COUNT, |_| {}).unwrap();
    assert_eq!(r.read_i32().unwrap(), 2);
    let mut r = call(&a.rig.aidl, DESC_SF_AIDL, codes::sf::GET_COMPOSITION_PREFERENCE, |_| {}).unwrap();
    assert!(r.read_marker().unwrap());
    let mut r = call(&a.rig.aidl, DESC_SF_AIDL, codes::sf::GET_SUPPORTED_FRAME_TIMESTAMPS, |_| {}).unwrap();
    assert_eq!(r.read_i32().unwrap(), 9);
    let mut r = call(&a.rig.aidl, DESC_SF_AIDL, codes::sf::GET_PROTECTED_CONTENT_SUPPORT, |_| {}).unwrap();
    assert!(!r.read_bool().unwrap());
}

#[test]
fn wrong_interface_or_unknown_code_is_refused() {
    let a = app();
    let e = call(&a.rig.aidl, "android.gui.Other", codes::sf::BOOT_FINISHED, |_| {}).unwrap_err();
    assert_eq!(e, Status::Transport(BAD_TYPE));
    let e = call(&a.rig.aidl, DESC_SF_AIDL, 81, |_| {}).unwrap_err();
    assert_eq!(e, Status::Transport(UNKNOWN_TRANSACTION));
    let e = call(&a.rig.legacy, "android.ui.Other", SET_TRANSACTION_STATE, |_| {}).unwrap_err();
    assert_eq!(e, Status::Transport(PERMISSION_DENIED));
    assert!(a.rig.legacy.ping() && a.rig.aidl.ping());
    assert_eq!(a.rig.aidl.interface_descriptor().unwrap(), DESC_SF_AIDL);
    assert_eq!(a.rig.legacy.interface_descriptor().unwrap(), DESCRIPTOR_UI_SURFACE_COMPOSER);
}

#[test]
fn create_surfaces_and_children() {
    let a = app();
    let w = a.create_surface("Window", rbsf::core::create_flags::E_FX_SURFACE_BUFFER_STATE, None).unwrap();
    assert_eq!(w.layer_name, format!("Window#{}", w.layer_id));
    assert!(w.handle.is_some());
    let h = w.handle.clone().unwrap();
    let c = a.create_surface("Child", rbsf::core::create_flags::E_FX_SURFACE_EFFECT, Some(&h)).unwrap();
    assert_ne!(c.layer_id, w.layer_id);
    a.rig.sf.with_core(|core| {
        assert!(core.has_layer(w.layer_id));
        assert_eq!(core.layer_parent(c.layer_id), Some(w.layer_id));
    });
    // a bad surface type is an IllegalArgumentException
    let e = a.create_surface("x", 0x30000, None).unwrap_err();
    assert_eq!(e.exception_code(), Some(EX_ILLEGAL_ARGUMENT));
    // frame stats on the handle, scheduling policy
    call(&a.client_binder, DESC_CLIENT, codes::client::CLEAR_LAYER_FRAME_STATS, |d| d.write_strong_binder(Some(&h))).unwrap();
    let mut r = call(&a.client_binder, DESC_CLIENT, codes::client::GET_LAYER_FRAME_STATS, |d| d.write_strong_binder(Some(&h))).unwrap();
    assert!(r.read_marker().unwrap());
    let mut r = call(&a.client_binder, DESC_CLIENT, codes::client::GET_SCHEDULING_POLICY, |_| {}).unwrap();
    assert!(r.read_marker().unwrap());
    // mirror
    let mut r = call(&a.client_binder, DESC_CLIENT, codes::client::MIRROR_SURFACE, |d| {
        d.write_strong_binder(Some(&h));
        d.write_strong_binder(None);
    })
    .unwrap();
    assert!(r.read_marker().unwrap());
    assert!(CreateSurfaceResult::read_from_parcel(&mut r).unwrap().handle.is_some());
}

#[test]
fn dropping_the_handle_destroys_the_layer() {
    let a = app();
    let id = {
        let w = a.create_surface("Window", rbsf::core::create_flags::E_FX_SURFACE_BUFFER_STATE, None).unwrap();
        w.layer_id
        // the handle proxy is dropped here
    };
    let mut gone = false;
    for _ in 0..100 {
        a.vsync();
        if !a.rig.sf.with_core(|c| c.has_layer(id)) {
            gone = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(gone, "the layer must go when the last reference to its handle goes");
}

#[test]
fn transaction_with_a_buffer_end_to_end() {
    let a = app();
    let (lis, rx) = listener();
    let w = a.create_surface("Window", rbsf::core::create_flags::E_FX_SURFACE_BUFFER_STATE, None).unwrap();
    let h = w.handle.clone().unwrap();
    let token = anon();

    let mut ls = LayerState::default();
    ls.surface = Some(h.clone());
    ls.layer_id = w.layer_id;
    ls.what = what::E_BUFFER_CHANGED | what::E_HAS_LISTENER_CALLBACKS_CHANGED | what::E_POSITION_CHANGED | what::E_LAYER_CHANGED;
    ls.x = 10.0;
    ls.y = 20.0;
    ls.z = 3;
    ls.listeners = vec![ListenerCallbacks {
        listener: Some(lis.clone()),
        callback_ids: vec![CallbackId { id: 1, kind: CALLBACK_ON_COMMIT }, CallbackId { id: 2, kind: CALLBACK_ON_COMPLETE }],
    }];
    ls.buffer_data = Some(BufferData {
        flags: buffer_flags::FRAME_NUMBER_CHANGED,
        buffer: Some(gbuf(0x100)),
        acquire_fence: None,
        frame_number: 1,
        release_buffer_listener: Some(lis.clone()),
        release_buffer_endpoint: Some(lis.clone()),
        producer_id: 9,
        dequeue_time: 5,
        ..Default::default()
    });
    let t = TransactionState {
        id: (1234u64 << 32) | 1,
        flags: 0,
        desired_present_time: now(),
        is_auto_timestamp: true,
        has_listener_callbacks: true,
        composer_states: vec![ls],
        ..Default::default()
    };
    a.set_transaction_state(&t, &token);
    assert!(a.commits().is_empty(), "applied at the next vsync, not at the call");
    a.vsync();

    // ON_COMMIT callback arrives at the listener
    let Cb::Completed(stats) = recv(&rx) else { panic!() };
    let ts = &stats.transaction_stats[0];
    assert_eq!(ts.callback_ids, vec![CallbackId { id: 1, kind: CALLBACK_ON_COMMIT }]);
    assert!(ts.latch_time > 0);
    assert_eq!(ts.surface_stats.len(), 1);
    assert!(ts.surface_stats[0].surface_control.is_some(), "the layer handle comes back as surfaceControl");

    // the host got the import and the commit
    let fx = a.rig.fx.lock().unwrap();
    let import = fx.iter().find_map(|e| if let HostEffect::ImportBuffer(i) = e { Some(i) } else { None }).expect("import");
    assert_eq!(import.buffer.id, 0x100);
    assert_eq!(RubiscoGralloc.parse(&import.buffer).unwrap().planes[0].stride, 4352);
    let commit = fx.iter().find_map(|e| if let HostEffect::Commit(c) = e { Some(c.clone()) } else { None }).unwrap();
    drop(fx);
    assert_eq!(commit.changed[0].task_id, 7);
    assert_eq!(commit.changed[0].transform.apply(0.0, 0.0), (10.0, 20.0));
    assert_eq!(commit.z_order, Some(vec![(0, vec![w.layer_id])]));

    // present: the ON_COMPLETE callback carries the latch time and the present fence
    a.rig.sf.frame_presented(commit.commit_id, now(), Fence::NO_FENCE);
    let Cb::Completed(stats) = recv(&rx) else { panic!() };
    let ts = &stats.transaction_stats[0];
    assert_eq!(ts.callback_ids, vec![CallbackId { id: 2, kind: CALLBACK_ON_COMPLETE }]);
    assert!(ts.latch_time > 0);
    assert!(ts.present_fence.is_some());
    assert_eq!(ts.surface_stats[0].event_stats.frame_number, 1);
    assert_eq!(ts.surface_stats[0].current_max_acquired_buffer_count, 2);

    // a second buffer; the first is released through the listener after the host lets go
    let mut ls = LayerState::default();
    ls.surface = Some(h.clone());
    ls.what = what::E_BUFFER_CHANGED;
    ls.buffer_data = Some(BufferData {
        flags: buffer_flags::FRAME_NUMBER_CHANGED,
        buffer: Some(gbuf(0x101)),
        frame_number: 2,
        release_buffer_listener: Some(lis.clone()),
        producer_id: 9,
        ..Default::default()
    });
    let t2 = TransactionState { id: (1234u64 << 32) | 2, is_auto_timestamp: true, composer_states: vec![ls], ..Default::default() };
    a.set_transaction_state(&t2, &token);
    a.vsync();
    let c2 = *a.commits().last().unwrap();
    a.rig.sf.frame_presented(c2, now(), Fence::NO_FENCE);
    assert!(a.rig.sf.buffer_released(w.layer_id, 0x100, Fence::NO_FENCE));
    let Cb::Released(id, has_fence, max) = recv(&rx) else { panic!("expected release") };
    assert_eq!(id, ReleaseCallbackId { buffer_id: 0x100, frame_number: 1 });
    assert!(!has_fence);
    assert_eq!(max, 2);
}

#[test]
fn buffer_release_channel_receives_the_release() {
    let a = app();
    let (lis, rx) = listener();
    let w = a.create_surface("Window", rbsf::core::create_flags::E_FX_SURFACE_BUFFER_STATE, None).unwrap();
    let h = w.handle.clone().unwrap();
    let token = anon();
    let tube = BitTube::new().unwrap(); // SOCK_SEQPACKET pair, like BufferReleaseChannel::open
    let producer = Arc::new(tube.send.try_clone().unwrap());
    let mut ls = LayerState::default();
    ls.surface = Some(h.clone());
    ls.what = what::E_BUFFER_RELEASE_CHANNEL_CHANGED;
    ls.buffer_release_channel = Some(ReleaseChannelEndpoint { name: "bbq".into(), fd: producer });
    a.set_transaction_state(&TransactionState { id: 1, is_auto_timestamp: true, composer_states: vec![ls], ..Default::default() }, &token);
    for n in 1..=2u64 {
        let mut ls = LayerState::default();
        ls.surface = Some(h.clone());
        ls.what = what::E_BUFFER_CHANGED;
        ls.buffer_data = Some(BufferData {
            flags: buffer_flags::FRAME_NUMBER_CHANGED,
            buffer: Some(gbuf(0x200 + n)),
            frame_number: n,
            release_buffer_listener: Some(lis.clone()),
            producer_id: 1,
            ..Default::default()
        });
        a.set_transaction_state(&TransactionState { id: 10 + n, is_auto_timestamp: true, composer_states: vec![ls], ..Default::default() }, &token);
        a.vsync();
        let c = *a.commits().last().unwrap();
        a.rig.sf.frame_presented(c, now(), Fence::NO_FENCE);
    }
    assert!(a.rig.sf.buffer_released(w.layer_id, 0x201, Fence::NO_FENCE));
    // both paths: the binder listener and the socket
    let Cb::Released(id, _, _) = recv(&rx) else { panic!() };
    assert_eq!(id.buffer_id, 0x201);
    let mut got = None;
    for _ in 0..100 {
        if let Some(m) = read_release_fence(&tube.recv).unwrap() {
            got = Some(m);
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let (id, _f, max) = got.expect("a message on the release channel");
    assert_eq!(id, ReleaseCallbackId { buffer_id: 0x201, frame_number: 1 });
    assert_eq!(max, 2);
}

#[test]
fn vsync_events_through_the_bit_tube() {
    let a = app();
    let mut r = call(&a.rig.aidl, DESC_SF_AIDL, codes::sf::CREATE_DISPLAY_EVENT_CONNECTION, |d| {
        d.write_i32(0); // eVsyncSourceApp
        d.write_i32(0); // no event registration
        d.write_strong_binder(None);
    })
    .unwrap();
    let conn = r.read_strong_binder().unwrap().expect("connection");
    // stealReceiveChannel: [1][fd][fd]
    let mut r = call(&conn, DESC_CONN, codes::conn::STEAL_RECEIVE_CHANNEL, |_| {}).unwrap();
    assert!(r.read_marker().unwrap());
    let recv_fd = r.read_file_descriptor().unwrap();
    let _send_fd = r.read_file_descriptor().unwrap();
    // a second steal is an error (the channel was moved)
    assert!(call(&conn, DESC_CONN, codes::conn::STEAL_RECEIVE_CHANNEL, |_| {}).is_err());

    // nothing before a request
    a.vsync();
    assert!(recv_event(&recv_fd).unwrap().is_none());
    // requestNextVsync is one way
    let mut d = Parcel::new();
    d.write_interface_token(DESC_CONN);
    conn.transact(codes::conn::REQUEST_NEXT_VSYNC, &d, FLAG_ONEWAY).unwrap();
    let mut ev = None;
    for _ in 0..200 {
        a.vsync();
        if let Some(e) = recv_event(&recv_fd).unwrap() {
            ev = Some(e);
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let ev = ev.expect("one vsync event");
    let EventBody::VSync { count, data } = ev.body else { panic!("{ev:?}") };
    assert!(count >= 1);
    assert_eq!(data.frame_interval, PERIOD);
    assert!(data.frame_timelines_length >= 1);
    assert!(data.preferred().expected_presentation_time > ev.timestamp);
    assert_eq!(ev.display_id, 0x1_0000_0001);

    // getLatestVsyncEventData
    let mut r = call(&conn, DESC_CONN, codes::conn::GET_LATEST_VSYNC_EVENT_DATA, |_| {}).unwrap();
    assert!(r.read_marker().unwrap());
    let latest = VsyncEventData::read_parcelable(&mut r).unwrap();
    assert!(latest.frame_timelines_length >= 1);

    // setVsyncRate(1): every vsync
    call(&conn, DESC_CONN, codes::conn::SET_VSYNC_RATE, |d| d.write_i32(1)).unwrap();
    while recv_event(&recv_fd).unwrap().is_some() {}
    for _ in 0..3 {
        a.vsync();
    }
    let mut n = 0;
    while recv_event(&recv_fd).unwrap().is_some() {
        n += 1;
    }
    assert_eq!(n, 3);
}

#[test]
fn screen_capture_gets_an_error_callback() {
    let a = app();
    let (lis, rx) = listener();
    // captureLayers(in LayerCaptureArgs, IScreenCaptureListener) is one way; args as an empty parcelable
    let mut d = Parcel::new();
    d.write_interface_token(DESC_SF_AIDL);
    d.write_marker(true);
    d.write_structured(|_| {});
    d.write_strong_binder(Some(&lis));
    a.rig.aidl.transact(codes::sf::CAPTURE_LAYERS, &d, FLAG_ONEWAY).unwrap();
    let Cb::Capture(status) = recv(&rx) else { panic!() };
    assert!(status < 0);
    // the synchronous variant returns results with an error status
    let mut r = call(&a.rig.aidl, DESC_SF_AIDL, codes::sf::CAPTURE_LAYERS_SYNC, |d| {
        d.write_marker(true);
        d.write_structured(|_| {});
    })
    .unwrap();
    assert!(r.read_marker().unwrap());
    assert!(!r.read_bool().unwrap());
    assert!(!r.read_bool().unwrap());
    assert!(r.read_i32().unwrap() < 0);
}

#[test]
fn every_surface_composer_method_answers() {
    // One call per method of android.gui.ISurfaceComposer with plausible arguments: no transport
    // error, and the exception (if any) is the documented one.
    let a = app();
    let mut r = call(&a.rig.aidl, DESC_SF_AIDL, codes::sf::GET_PHYSICAL_DISPLAY_TOKEN, |d| d.write_u64(0x1_0000_0001)).unwrap();
    let tok = r.read_strong_binder().unwrap().unwrap();
    let (lis, _rx) = listener();
    type B<'a> = Box<dyn Fn(&mut Parcel) + 'a>;
    let none: B = Box::new(|_| {});
    let t = |tok: &SpIBinder| -> B<'static> {
        let tok = tok.clone();
        Box::new(move |d| d.write_strong_binder(Some(&tok)))
    };
    let tl = |tok: &SpIBinder, l: &SpIBinder| -> B<'static> {
        let (tok, l) = (tok.clone(), l.clone());
        Box::new(move |d| {
            d.write_strong_binder(Some(&tok));
            d.write_strong_binder(Some(&l));
        })
    };
    let l1 = |l: &SpIBinder| -> B<'static> {
        let l = l.clone();
        Box::new(move |d| d.write_strong_binder(Some(&l)))
    };
    use codes::sf::*;
    // (code, args, expect_ok)
    let cases: Vec<(u32, B, bool)> = vec![
        (BOOT_FINISHED, Box::new(|_| {}), true),
        (CREATE_VIRTUAL_DISPLAY, Box::new(|d| { d.write_str16("v"); d.write_bool(false); d.write_i32(0); d.write_str16("u"); d.write_f32(0.0); }), true),
        (DESTROY_VIRTUAL_DISPLAY, t(&tok), false),
        (GET_PHYSICAL_DISPLAY_IDS, Box::new(|_| {}), true),
        (GET_SUPPORTED_FRAME_TIMESTAMPS, Box::new(|_| {}), true),
        (SET_POWER_MODE, { let tok = tok.clone(); Box::new(move |d| { d.write_strong_binder(Some(&tok)); d.write_i32(2); }) }, true),
        (GET_DISPLAY_STATS, t(&tok), true),
        (GET_DISPLAY_NATIVE_PRIMARIES, t(&tok), true),
        (SET_ACTIVE_COLOR_MODE, { let tok = tok.clone(); Box::new(move |d| { d.write_strong_binder(Some(&tok)); d.write_i32(0); }) }, true),
        (SET_BOOT_DISPLAY_MODE, { let tok = tok.clone(); Box::new(move |d| { d.write_strong_binder(Some(&tok)); d.write_i32(0); }) }, false),
        (CLEAR_BOOT_DISPLAY_MODE, t(&tok), false),
        (GET_BOOT_DISPLAY_MODE_SUPPORT, Box::new(|_| {}), true),
        (GET_HDR_CONVERSION_CAPABILITIES, Box::new(|_| {}), true),
        (SET_HDR_CONVERSION_STRATEGY, Box::new(|d| { d.write_marker(true); d.write_structured(|_| {}); }), false),
        (GET_HDR_OUTPUT_CONVERSION_SUPPORT, Box::new(|_| {}), true),
        (SET_AUTO_LOW_LATENCY_MODE, { let tok = tok.clone(); Box::new(move |d| { d.write_strong_binder(Some(&tok)); d.write_bool(true); }) }, true),
        (SET_GAME_CONTENT_TYPE, { let tok = tok.clone(); Box::new(move |d| { d.write_strong_binder(Some(&tok)); d.write_bool(true); }) }, true),
        (GET_MAX_LAYER_PICTURE_PROFILES, t(&tok), true),
        (CLEAR_ANIMATION_FRAME_STATS, Box::new(|_| {}), true),
        (GET_ANIMATION_FRAME_STATS, Box::new(|_| {}), true),
        (OVERRIDE_HDR_TYPES, { let tok = tok.clone(); Box::new(move |d| { d.write_strong_binder(Some(&tok)); d.write_i32_array(Some(&[])); }) }, true),
        (ON_PULL_ATOM, Box::new(|d| d.write_i32(1)), false), // only AID_SYSTEM; the VM runs as root
        (GET_COMPOSITION_PREFERENCE, Box::new(|_| {}), true),
        (GET_DISPLAYED_CONTENT_SAMPLING_ATTRIBUTES, t(&tok), false),
        (SET_DISPLAY_CONTENT_SAMPLING_ENABLED, { let tok = tok.clone(); Box::new(move |d| { d.write_strong_binder(Some(&tok)); d.write_bool(true); d.write_i8(1); d.write_i64(1); }) }, false),
        (GET_DISPLAYED_CONTENT_SAMPLE, { let tok = tok.clone(); Box::new(move |d| { d.write_strong_binder(Some(&tok)); d.write_i64(1); d.write_i64(1); }) }, false),
        (GET_PROTECTED_CONTENT_SUPPORT, Box::new(|_| {}), true),
        (IS_WIDE_COLOR_DISPLAY, t(&tok), true),
        (ADD_REGION_SAMPLING_LISTENER, { let l = lis.clone(); Box::new(move |d| { d.write_marker(true); d.write_structured(|p| { for v in [0, 0, 10, 10] { p.write_i32(v); } }); d.write_strong_binder(None); d.write_strong_binder(Some(&l)); }) }, true),
        (ADD_REGION_SAMPLING_LISTENER_WITH_STOP_LAYER_ID, { let l = lis.clone(); Box::new(move |d| { d.write_marker(true); d.write_structured(|p| { for v in [0, 0, 10, 10] { p.write_i32(v); } }); d.write_i32(-1); d.write_strong_binder(Some(&l)); }) }, true),
        (REMOVE_REGION_SAMPLING_LISTENER, l1(&lis), true),
        (GET_REGION_SAMPLING_LISTENERS, Box::new(|_| {}), true),
        (ADD_FPS_LISTENER, { let l = lis.clone(); Box::new(move |d| { d.write_i32(1); d.write_strong_binder(Some(&l)); }) }, true),
        (REMOVE_FPS_LISTENER, l1(&lis), true),
        (ADD_TUNNEL_MODE_ENABLED_LISTENER, l1(&lis), true),
        (REMOVE_TUNNEL_MODE_ENABLED_LISTENER, l1(&lis), true),
        (SET_DESIRED_DISPLAY_MODE_SPECS, { let tok = tok.clone(); Box::new(move |d| { d.write_strong_binder(Some(&tok)); d.write_marker(true); d.write_structured(|_| {}); }) }, true),
        (GET_DESIRED_DISPLAY_MODE_SPECS, t(&tok), true),
        (GET_DISPLAY_BRIGHTNESS_SUPPORT, t(&tok), true),
        (SET_DISPLAY_BRIGHTNESS, { let tok = tok.clone(); Box::new(move |d| { d.write_strong_binder(Some(&tok)); d.write_marker(true); d.write_structured(|_| {}); }) }, false),
        (ADD_HDR_LAYER_INFO_LISTENER, tl(&tok, &lis), true),
        (REMOVE_HDR_LAYER_INFO_LISTENER, tl(&tok, &lis), true),
        (SET_GLOBAL_SHADOW_SETTINGS, Box::new(|d| { for _ in 0..2 { d.write_marker(true); d.write_structured(|p| { for _ in 0..4 { p.write_f32(0.0); } }); } d.write_f32(0.0); d.write_f32(0.0); d.write_f32(0.0); }), true),
        (GET_DISPLAY_DECORATION_SUPPORT, t(&tok), true),
        (SET_GAME_MODE_FRAME_RATE_OVERRIDE, Box::new(|d| { d.write_i32(1); d.write_f32(30.0); }), true),
        (SET_GAME_DEFAULT_FRAME_RATE_OVERRIDE, Box::new(|d| { d.write_i32(1); d.write_f32(30.0); }), true),
        (ENABLE_REFRESH_RATE_OVERLAY, Box::new(|d| d.write_bool(false)), true),
        (SET_DEBUG_FLASH, Box::new(|d| d.write_i32(0)), true),
        (SCHEDULE_COMPOSITE, Box::new(|_| {}), true),
        (SCHEDULE_COMMIT, Box::new(|_| {}), true),
        (FORCE_CLIENT_COMPOSITION, Box::new(|d| d.write_bool(false)), true),
        (GET_GPU_CONTEXT_PRIORITY, Box::new(|_| {}), true),
        (GET_MAX_ACQUIRED_BUFFER_COUNT, Box::new(|_| {}), true),
        (ADD_WINDOW_INFOS_LISTENER, l1(&lis), true),
        (REMOVE_WINDOW_INFOS_LISTENER, l1(&lis), true),
        (GET_OVERLAY_SUPPORT, Box::new(|_| {}), true),
        (GET_STALLED_TRANSACTION_INFO, Box::new(|d| d.write_i32(1)), true),
        (GET_SCHEDULING_POLICY, Box::new(|_| {}), true),
        (ADD_JANK_LISTENER, tl(&tok, &lis), true),
        (FORCE_PACESETTER, Box::new(|d| d.write_i64(1)), true),
        (RESET_FORCED_PACESETTER, Box::new(|_| {}), true),
    ];
    let _ = none;
    for (code, args, ok) in cases {
        let r = call(&a.rig.aidl, DESC_SF_AIDL, code, |d| args(d));
        match (r, ok) {
            (Ok(_), true) => {}
            (Err(Status::Exception { .. }) | Err(Status::ServiceSpecific { .. }), false) => {}
            (other, _) => panic!("method {code}: unexpected {other:?} (expected ok={ok})"),
        }
    }
    // the one way methods: accepted, and the service stays alive
    let one_way: Vec<(u32, Box<dyn Fn(&mut Parcel)>)> = vec![
        (NOTIFY_POWER_BOOST, Box::new(|d| d.write_i32(0))),
        (UPDATE_SMALL_AREA_DETECTION, Box::new(|d| { d.write_i32_array(Some(&[])); d.write_i32(0); })),
        (SET_SMALL_AREA_DETECTION_THRESHOLD, Box::new(|d| { d.write_i32(1); d.write_f32(0.1); })),
        (NOTIFY_SHUTDOWN, Box::new(|_| {})),
        (FLUSH_JANK_DATA, Box::new(|d| d.write_i32(1))),
        (REMOVE_JANK_LISTENER, { let l = lis.clone(); Box::new(move |d| { d.write_i32(1); d.write_strong_binder(Some(&l)); d.write_i64(0); }) }),
        (ADD_ACTIVE_PICTURE_LISTENER, l1(&lis)),
        (REMOVE_ACTIVE_PICTURE_LISTENER, l1(&lis)),
    ];
    for (code, args) in one_way {
        let mut d = Parcel::new();
        d.write_interface_token(DESC_SF_AIDL);
        args(&mut d);
        a.rig.aidl.transact(code, &d, FLAG_ONEWAY).unwrap();
    }
    assert!(a.rig.aidl.ping());
    // getSchedulingPolicy on the legacy service: raw ints
    let mut d = Parcel::new();
    d.write_interface_token(DESCRIPTOR_UI_SURFACE_COMPOSER);
    let mut r = a.rig.legacy.transact(GET_SCHEDULING_POLICY_LEGACY, &d, 0).unwrap();
    let _policy = r.read_i32().unwrap();
    let _prio = r.read_i32().unwrap();
    let _ = (a.rig.client.max_threads(), a.client_binder.ping());
    let _ = std::os::fd::OwnedFd::as_fd;
}

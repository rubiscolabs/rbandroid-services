//! `sensorservice` (libsensor's hand-written binder interface, descriptors `android.gui.SensorServer` and
//! `android.gui.SensorEventConnection`): a real sensor service over [`rbsensor::SensorHub`].
//!
//! Everything on the wire was read from the image's `libsensor.so` (Android 16 QPR2, x86_64 disassembly of `BnSensorServer::onTransact`,
//! `BnSensorEventConnection::onTransact` and `Sensor::unflatten`), not from memory; plain `Parcel`s, NO exception header:
//!
//! `ISensorServer` codes 1 `getSensorList(String16 opPackage)` -> `uint32 n`, then per sensor `int32 size` + the flattened bytes padded to 4;
//! 2 `createSensorEventConnection(String8 package, int32 mode, String16 opPackage, String16 attributionTag)` -> strong binder (null for the
//! data-injection mode: not supported); 3 `enableDataInjection(int32)` -> `int32 status`; 4 `getDynamicSensorList(String16)` -> `uint32 0`;
//! 5 `createSensorDirectConnection(...)` -> null binder (direct channels are not supported); 6 `setOperationParameter` -> `int32 status`;
//! 7 `getRuntimeSensorList(String16, int32 deviceId)` -> `uint32 0`; 8 / 9 -> `int32 status`.
//! `ISensorEventConnection` codes 1 `getSensorChannel` -> BitTube = TWO file descriptors (receive end, send end of a `SOCK_SEQPACKET`
//! socketpair; the events are 104-byte `ASensorEvent`s sent by the service on the send end, up to 8 per datagram); 2 `enableDisable(int32
//! handle, int32 enabled, int64 samplingPeriodNs, int64 maxBatchReportLatencyNs, int32 reservedFlags)` -> `int32 status`; 3 `setEventRate(int32,
//! int64)` -> status; 4 `flushSensor()` -> status (a META_DATA flush-complete event per enabled sensor follows on the channel); 5
//! `configureChannel(int32, int32)` -> status (`-EINVAL`: no direct channels); 6 no reply.
//!
//! Policy (the real service's, `SensorService.cpp`): `HIGH_SAMPLING_RATE_SENSORS` lifts the 200 Hz cap, checked through `miscface::env()`
//! at connection time; the connection (and with it the hardware request) ends when the last binder reference goes (the object is dropped)
//! or when the client's end of the socket is gone (the first failed `send`).

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::{Arc, OnceLock};

use rbbinder::status::*;
use rbbinder::{Parcel, Remotable, SpIBinder, StatusT};
use rbsensor::{EventSink, SensorEvent, SensorHub};

pub const SERVICE: &str = "sensorservice";
pub const DESCRIPTOR: &str = "android.gui.SensorServer";
pub const CONNECTION_DESCRIPTOR: &str = "android.gui.SensorEventConnection";

const GET_SENSOR_LIST: u32 = 1;
const CREATE_SENSOR_EVENT_CONNECTION: u32 = 2;
const ENABLE_DATA_INJECTION: u32 = 3;
const GET_DYNAMIC_SENSOR_LIST: u32 = 4;
const CREATE_SENSOR_DIRECT_CONNECTION: u32 = 5;
const SET_OPERATION_PARAMETER: u32 = 6;
const GET_RUNTIME_SENSOR_LIST: u32 = 7;
const SERVER_8: u32 = 8;
const SERVER_9: u32 = 9;

const GET_SENSOR_CHANNEL: u32 = 1;
const ENABLE_DISABLE: u32 = 2;
const SET_EVENT_RATE: u32 = 3;
const FLUSH_SENSOR: u32 = 4;
const CONFIGURE_CHANNEL: u32 = 5;

pub const HIGH_SAMPLING_RATE_PERMISSION: &str = "android.permission.HIGH_SAMPLING_RATE_SENSORS";
const MAX_EVENTS_PER_DATAGRAM: usize = 8;
const SOCKET_BUFFER: libc::c_int = 64 * 1024;

static HUB: OnceLock<Arc<SensorHub>> = OnceLock::new();

/// The hub of this process (built from `RB_SENSORS` on first use, see `rbsensor::backends_from_env`).
pub fn hub() -> Arc<SensorHub> {
    HUB.get_or_init(|| {
        let hub = SensorHub::new(rbsensor::backends_from_env(), Arc::new(rbsensor::BootClock));
        eprintln!("rbserver: sensors: {} sensors ({:?})", hub.list().len(), hub.list().iter().map(|s| s.string_type.trim_start_matches("android.sensor.").to_string()).collect::<Vec<_>>());
        hub
    })
    .clone()
}

/// `android.hardware.sensor.*` features this machine backs (for the package manager's feature list).
pub fn features() -> Vec<&'static str> {
    hub().features()
}

/// The service end of the BitTube: a non-blocking `send` on the socket's send end.
struct SocketSink {
    fd: OwnedFd,
}

impl EventSink for SocketSink {
    fn send(&self, events: &[SensorEvent]) -> bool {
        for chunk in events.chunks(MAX_EVENTS_PER_DATAGRAM) {
            let mut buf = Vec::with_capacity(chunk.len() * rbsensor::types::EVENT_SIZE);
            for e in chunk {
                buf.extend_from_slice(&e.to_bytes());
            }
            // SAFETY: send on our own socket with a valid buffer.
            let n = unsafe { libc::send(self.fd.as_raw_fd(), buf.as_ptr().cast(), buf.len(), libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL) };
            if n < 0 {
                match std::io::Error::last_os_error().raw_os_error() {
                    // the client is not reading fast enough: drop (the real service drops the oldest)
                    Some(libc::EAGAIN) => {}
                    Some(libc::EINTR) => {}
                    // the other end is gone
                    _ => return false,
                }
            }
        }
        true
    }
}

/// A `SOCK_SEQPACKET` socketpair like `BitTube::init`: (receive end for the client, send end).
fn bit_tube() -> std::io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0 as libc::c_int; 2];
    // SAFETY: socketpair writes two fds.
    if unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK, 0, fds.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    for (i, fd) in fds.iter().enumerate() {
        for opt in [libc::SO_RCVBUF, libc::SO_SNDBUF] {
            let size = if (i == 0) == (opt == libc::SO_RCVBUF) { SOCKET_BUFFER } else { 4096 };
            // SAFETY: setsockopt on our fd with a c_int.
            unsafe { libc::setsockopt(*fd, libc::SOL_SOCKET, opt, (&size as *const libc::c_int).cast(), 4) };
        }
    }
    // SAFETY: the fds are fresh and ours.
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

pub struct SensorServer {
    hub: Arc<SensorHub>,
}

impl SensorServer {
    pub fn new(hub: Arc<SensorHub>) -> SensorServer {
        SensorServer { hub }
    }

    fn write_list(&self, reply: &mut Parcel) {
        let list = self.hub.list();
        reply.write_u32(list.len() as u32);
        for s in &list {
            let b = s.flatten();
            reply.write_i32(b.len() as i32);
            reply.write_bytes_padded(&b);
        }
    }
}

impl Remotable for SensorServer {
    fn descriptor(&self) -> String {
        DESCRIPTOR.into()
    }

    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, _flags: u32) -> StatusT {
        if !data.enforce_interface(DESCRIPTOR) {
            return BAD_TYPE;
        }
        match code {
            GET_SENSOR_LIST => {
                let _op_package = data.read_string16();
                self.write_list(reply);
            }
            GET_DYNAMIC_SENSOR_LIST | GET_RUNTIME_SENSOR_LIST => reply.write_u32(0),
            CREATE_SENSOR_EVENT_CONNECTION => {
                let package = data.read_string8().ok().flatten().unwrap_or_default();
                let mode = data.read_i32().unwrap_or(0);
                if mode != 0 {
                    // data injection (CTS) is not offered
                    reply.write_strong_binder(None);
                    return OK;
                }
                let Ok((recv, send)) = bit_tube() else {
                    reply.write_strong_binder(None);
                    return OK;
                };
                let uid = rbbinder::calling_uid();
                let pid = rbbinder::calling_pid();
                let high = crate::miscface::env().has_permission(uid as i32, pid, HIGH_SAMPLING_RATE_PERMISSION);
                let server_fd = match send.try_clone() {
                    Ok(f) => f,
                    Err(_) => {
                        reply.write_strong_binder(None);
                        return OK;
                    }
                };
                let id = self.hub.create_connection(Arc::new(SocketSink { fd: server_fd }), &package, uid, high);
                let conn = EventConnection { hub: self.hub.clone(), id, recv, send };
                reply.write_strong_binder(Some(&SpIBinder::new_local(conn)));
            }
            CREATE_SENSOR_DIRECT_CONNECTION => reply.write_strong_binder(None),
            ENABLE_DATA_INJECTION | SET_OPERATION_PARAMETER | SERVER_8 | SERVER_9 => reply.write_i32(INVALID_OPERATION),
            _ => return UNKNOWN_TRANSACTION,
        }
        OK
    }
}

/// One `SensorEventConnection` (one app's queue). Dropping it (last reference) disables everything it enabled.
pub struct EventConnection {
    hub: Arc<SensorHub>,
    id: u64,
    recv: OwnedFd,
    send: OwnedFd,
}

impl Drop for EventConnection {
    fn drop(&mut self) {
        self.hub.close_connection(self.id);
    }
}

fn status(r: std::result::Result<(), i32>) -> i32 {
    r.err().unwrap_or(0)
}

impl Remotable for EventConnection {
    fn descriptor(&self) -> String {
        CONNECTION_DESCRIPTOR.into()
    }

    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, _flags: u32) -> StatusT {
        if !data.enforce_interface(CONNECTION_DESCRIPTOR) {
            return BAD_TYPE;
        }
        match code {
            GET_SENSOR_CHANNEL => {
                use std::os::fd::AsFd;
                if reply.write_file_descriptor(self.recv.as_fd()).is_err() || reply.write_file_descriptor(self.send.as_fd()).is_err() {
                    return BAD_VALUE;
                }
            }
            ENABLE_DISABLE => {
                let (Ok(handle), Ok(enabled), Ok(period), Ok(latency), Ok(_flags)) = (data.read_i32(), data.read_i32(), data.read_i64(), data.read_i64(), data.read_i32()) else {
                    return BAD_VALUE;
                };
                reply.write_i32(status(self.hub.enable_disable(self.id, handle, enabled != 0, period, latency)));
            }
            SET_EVENT_RATE => {
                let (Ok(handle), Ok(period)) = (data.read_i32(), data.read_i64()) else { return BAD_VALUE };
                reply.write_i32(status(self.hub.set_event_rate(self.id, handle, period)));
            }
            FLUSH_SENSOR => reply.write_i32(status(self.hub.flush(self.id).map(|_| ()))),
            CONFIGURE_CHANNEL => reply.write_i32(-22),
            6 => {}
            _ => return UNKNOWN_TRANSACTION,
        }
        OK
    }
}

/// The `sensorservice` binder (what `system.rs` registers).
pub fn binder() -> SpIBinder {
    SpIBinder::new_local(SensorServer::new(hub()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbsensor::backend::fake::{FakeBackend, G};
    use rbsensor::{ty, BootClock, RawKind, SensorInfo};
    use std::time::Duration;

    fn server() -> (SensorServer, Arc<FakeBackend>) {
        let f = FakeBackend::new();
        let hub = SensorHub::new(vec![f.clone()], Arc::new(BootClock));
        (SensorServer::new(hub), f)
    }

    fn call(s: &dyn Remotable, desc: &str, code: u32, args: impl FnOnce(&mut Parcel)) -> (StatusT, Parcel) {
        let mut d = Parcel::new();
        d.write_interface_token(desc);
        args(&mut d);
        d.rewind();
        let mut r = Parcel::new();
        let st = s.on_transact(code, &mut d, &mut r, 0);
        r.rewind();
        (st, r)
    }

    #[test]
    fn the_sensor_list_has_the_wire_format_libsensor_reads() {
        let (srv, _f) = server();
        let (st, mut r) = call(&srv, DESCRIPTOR, GET_SENSOR_LIST, |d| d.write_str16("com.example"));
        assert_eq!(st, OK);
        let n = r.read_u32().unwrap();
        assert!(n >= 5);
        let mut types = vec![];
        for _ in 0..n {
            let size = r.read_i32().unwrap() as usize;
            let start = r.data_position();
            let bytes = r.data()[start..start + size].to_vec();
            let s = SensorInfo::unflatten(&bytes).expect("unflatten");
            types.push(s.ty);
            r.set_data_position(start + (size + 3) / 4 * 4).unwrap();
        }
        assert!(types.contains(&ty::ACCELEROMETER) && types.contains(&ty::GYROSCOPE) && types.contains(&ty::LIGHT) && types.contains(&ty::ROTATION_VECTOR));
        assert_eq!(r.data_avail(), 0, "nothing after the last sensor");
        // other queries
        for code in [GET_DYNAMIC_SENSOR_LIST, GET_RUNTIME_SENSOR_LIST] {
            let (st, mut r) = call(&srv, DESCRIPTOR, code, |d| {
                d.write_str16("com.example");
                d.write_i32(0);
            });
            assert_eq!((st, r.read_u32().unwrap()), (OK, 0));
        }
        // a wrong descriptor is refused
        assert_eq!(call(&srv, "android.gui.ISensorServer", GET_SENSOR_LIST, |d| d.write_str16("x")).0, BAD_TYPE);
    }

    fn connect(srv: &SensorServer) -> (SpIBinder, OwnedFd, OwnedFd) {
        let (st, mut r) = call(srv, DESCRIPTOR, CREATE_SENSOR_EVENT_CONNECTION, |d| {
            d.write_string8(Some("com.example.game"));
            d.write_i32(0);
            d.write_str16("com.example.game");
            d.write_string16(None);
        });
        assert_eq!(st, OK);
        let b = r.read_strong_binder().unwrap().expect("a connection");
        // `getSensorChannel` through the local binder
        let mut d = Parcel::new();
        d.write_interface_token(CONNECTION_DESCRIPTOR);
        let mut rep = b.transact(GET_SENSOR_CHANNEL, &d, 0).expect("getSensorChannel");
        rep.rewind();
        let recv = rep.read_file_descriptor().unwrap();
        let send = rep.read_file_descriptor().unwrap();
        (b, recv, send)
    }

    fn enable(b: &SpIBinder, handle: i32, on: bool, period: i64) -> i32 {
        let mut d = Parcel::new();
        d.write_interface_token(CONNECTION_DESCRIPTOR);
        d.write_i32(handle);
        d.write_i32(on as i32);
        d.write_i64(period);
        d.write_i64(0);
        d.write_i32(0);
        let mut r = b.transact(ENABLE_DISABLE, &d, 0).unwrap();
        r.rewind();
        r.read_i32().unwrap()
    }

    fn recv_events(fd: &OwnedFd, wait_ms: u64) -> Vec<SensorEvent> {
        std::thread::sleep(Duration::from_millis(wait_ms));
        let mut out = vec![];
        loop {
            let mut buf = [0u8; 104 * 16];
            // SAFETY: recv into a local buffer.
            let n = unsafe { libc::recv(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), libc::MSG_DONTWAIT) };
            if n <= 0 {
                break;
            }
            assert_eq!(n as usize % 104, 0, "whole events only");
            for c in buf[..n as usize].chunks(104) {
                out.push(SensorEvent::from_bytes(c).unwrap());
            }
        }
        out
    }

    #[test]
    fn events_travel_over_the_bit_tube_and_the_connection_cleans_up() {
        let (srv, f) = server();
        let (conn, recv, _send) = connect(&srv);
        let acc = srv.hub.list().iter().find(|s| s.ty == ty::ACCELEROMETER).unwrap().handle;
        assert_eq!(enable(&conn, acc, true, 20_000_000), 0);
        let ev = recv_events(&recv, 300);
        assert!(ev.len() >= 5, "{} events", ev.len());
        assert!(ev.iter().all(|e| e.sensor == acc && e.ty == ty::ACCELEROMETER && e.data[..3] == [0.0, 0.0, G]));
        // an unknown handle is -EINVAL, as a status in the reply
        assert_eq!(enable(&conn, 999, true, 20_000_000), -22);
        // flushSensor: the META_DATA event follows
        let mut d = Parcel::new();
        d.write_interface_token(CONNECTION_DESCRIPTOR);
        let mut r = conn.transact(FLUSH_SENSOR, &d, 0).unwrap();
        r.rewind();
        assert_eq!(r.read_i32().unwrap(), 0);
        let after = recv_events(&recv, 20);
        assert!(after.iter().any(|e| e.is_flush_complete() == Some(acc)), "{after:?}");
        assert_eq!(f.period_of(RawKind::Accelerometer).is_some(), true);
        // dropping the connection (the last binder reference) releases the hardware
        drop(conn);
        assert_eq!(srv.hub.connections(), 0);
        assert_eq!(f.period_of(RawKind::Accelerometer), None);
    }

    #[test]
    fn data_injection_and_direct_channels_are_refused_with_a_null_binder() {
        let (srv, _f) = server();
        let (st, mut r) = call(&srv, DESCRIPTOR, CREATE_SENSOR_EVENT_CONNECTION, |d| {
            d.write_string8(Some("p"));
            d.write_i32(1);
            d.write_str16("p");
            d.write_string16(None);
        });
        assert_eq!(st, OK);
        assert!(r.read_strong_binder().unwrap().is_none());
        let (st, mut r) = call(&srv, DESCRIPTOR, CREATE_SENSOR_DIRECT_CONNECTION, |d| d.write_str16("p"));
        assert_eq!(st, OK);
        assert!(r.read_strong_binder().unwrap().is_none());
    }
}

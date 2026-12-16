//! Rebuilding parcels: replace the binder objects in a parcel, keep everything else.
//!
//! Written for `rbtap` (the binder man-in-the-middle recorder, see `docs/core/rbtap.md`): a tap
//! has to forward a transaction to the real service with every binder object it carries swapped
//! for a tap of that object, and the same for the reply, while all the other bytes, the object
//! offsets, the file descriptors and the ordering stay exactly as they were.
//!
//! * [`Parcel::map_binders`]: the rebuild. A flat binder object is 24 bytes whatever it holds
//!   (local node or handle), so replacing one never moves any other byte: offsets are preserved,
//!   except that an object replaced by `None` becomes a *null* binder, which (libbinder's rule,
//!   see `Parcel::write_strong_binder`) is plain data and is not listed in the offsets array.
//!   File descriptors are `dup`ed into the new parcel (it owns its copies, the old parcel keeps
//!   its own) and the objects' fd numbers patched.
//! * [`Parcel::binder_object_offsets`], [`Parcel::raw_object_kinds`], [`Parcel::object_records`]:
//!   read-only views for logging.
//! * [`Parcel::from_recording`]: the reverse trip, used by `rbtap`'s replayer: a parcel built
//!   from recorded bytes + offsets, the binder and fd objects substituted by live ones.

use std::os::fd::{AsRawFd, OwnedFd};

use crate::binder::{local_id, SpIBinder, STABILITY_UNDECLARED};
use crate::parcel::{read_flat, PResult, Parcel};
use crate::status::*;
use crate::sys::*;

const OBJ_SIZE: usize = std::mem::size_of::<FlatBinderObject>();

/// What a flat object in a parcel is, from its `type` word.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectKind {
    /// `BINDER_TYPE_BINDER`: a node of the receiving process (a local object).
    Binder,
    WeakBinder,
    /// `BINDER_TYPE_HANDLE`: a reference to another process's node.
    Handle,
    WeakHandle,
    Fd,
    /// Scatter-gather objects (hwbinder style); passed through untouched.
    Fda,
    Ptr,
    Unknown(u32),
}

impl ObjectKind {
    pub fn from_raw(t: u32) -> ObjectKind {
        match t {
            BINDER_TYPE_BINDER => ObjectKind::Binder,
            BINDER_TYPE_WEAK_BINDER => ObjectKind::WeakBinder,
            BINDER_TYPE_HANDLE => ObjectKind::Handle,
            BINDER_TYPE_WEAK_HANDLE => ObjectKind::WeakHandle,
            BINDER_TYPE_FD => ObjectKind::Fd,
            BINDER_TYPE_FDA => ObjectKind::Fda,
            BINDER_TYPE_PTR => ObjectKind::Ptr,
            other => ObjectKind::Unknown(other),
        }
    }
    pub fn raw(self) -> u32 {
        match self {
            ObjectKind::Binder => BINDER_TYPE_BINDER,
            ObjectKind::WeakBinder => BINDER_TYPE_WEAK_BINDER,
            ObjectKind::Handle => BINDER_TYPE_HANDLE,
            ObjectKind::WeakHandle => BINDER_TYPE_WEAK_HANDLE,
            ObjectKind::Fd => BINDER_TYPE_FD,
            ObjectKind::Fda => BINDER_TYPE_FDA,
            ObjectKind::Ptr => BINDER_TYPE_PTR,
            ObjectKind::Unknown(t) => t,
        }
    }
    /// True for the four kinds that name a binder (strong/weak, local/remote).
    pub fn is_binder(self) -> bool {
        matches!(
            self,
            ObjectKind::Binder | ObjectKind::WeakBinder | ObjectKind::Handle | ObjectKind::WeakHandle
        )
    }
    pub fn name(self) -> &'static str {
        match self {
            ObjectKind::Binder => "binder",
            ObjectKind::WeakBinder => "weak_binder",
            ObjectKind::Handle => "handle",
            ObjectKind::WeakHandle => "weak_handle",
            ObjectKind::Fd => "fd",
            ObjectKind::Fda => "fda",
            ObjectKind::Ptr => "ptr",
            ObjectKind::Unknown(_) => "unknown",
        }
    }
}

/// One listed object: where it is and its fields. For `Fd` objects `binder` is the fd number,
/// for `Handle` the handle, for `Binder` the node pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ObjectRecord {
    pub offset: usize,
    pub kind: ObjectKind,
    pub flags: u32,
    pub binder: u64,
    pub cookie: u64,
}

/// What `Parcel::from_recording` puts in place of a recorded object.
pub enum Substitute {
    /// For a binder-kind object: this binder (`None` = a null binder, which is delisted).
    Binder(Option<SpIBinder>),
    /// For an fd object: this descriptor (the parcel takes ownership).
    Fd(OwnedFd),
}

/// A binder object is followed by an int32 stability word (libbinder `finishFlattenBinder`):
/// 0 for a null binder, the declared level for a local object, the learned one for a proxy.
/// It is part of the object as far as replacing goes. (Parcels built with
/// `write_flat_object_raw` have none; the word is only rewritten when the data is long enough.)
fn put_stability(data: &mut [u8], off: usize, stability: i32) {
    if let Some(w) = data.get_mut(off + OBJ_SIZE..off + OBJ_SIZE + 4) {
        w.copy_from_slice(&stability.to_le_bytes());
    }
}

fn put_flat(dst: &mut [u8], type_: u32, flags: u32, binder: u64, cookie: u64) {
    dst[0..4].copy_from_slice(&type_.to_le_bytes());
    dst[4..8].copy_from_slice(&flags.to_le_bytes());
    dst[8..16].copy_from_slice(&binder.to_le_bytes());
    dst[16..24].copy_from_slice(&cookie.to_le_bytes());
}

impl Parcel {
    /// The offsets (into [`Parcel::data`]) of every object in the parcel's offsets array:
    /// binders, handles and file descriptors, ascending. (Null binders are not listed.)
    pub fn binder_object_offsets(&self) -> Vec<usize> {
        self.objects().to_vec()
    }

    /// The kind of every listed object, in the order of [`Parcel::binder_object_offsets`].
    pub fn raw_object_kinds(&self) -> Vec<ObjectKind> {
        self.object_records().iter().map(|r| r.kind).collect()
    }

    /// Every listed object with its fields. An offset that does not hold a whole object (a corrupt
    /// parcel) is skipped.
    pub fn object_records(&self) -> Vec<ObjectRecord> {
        self.objects()
            .iter()
            .filter_map(|&off| {
                let o = read_flat(self.data(), off)?;
                Some(ObjectRecord {
                    offset: off,
                    kind: ObjectKind::from_raw(o.type_),
                    flags: o.flags,
                    binder: o.binder,
                    cookie: o.cookie,
                })
            })
            .collect()
    }

    /// The binder an object stands for, as `read_strong_binder` would resolve it.
    fn resolve_binder(&self, o: &FlatBinderObject) -> PResult<SpIBinder> {
        match o.type_ {
            BINDER_TYPE_BINDER | BINDER_TYPE_WEAK_BINDER => {
                if let Some(l) = self
                    .keep
                    .iter()
                    .find(|b| matches!(b, SpIBinder::Local(l) if local_id(l) == o.binder))
                {
                    return Ok(l.clone());
                }
                let ps = self.ps.as_ref().ok_or(NO_INIT)?;
                ps.local_by_id(o.binder).map(SpIBinder::Local).ok_or(BAD_TYPE)
            }
            BINDER_TYPE_HANDLE | BINDER_TYPE_WEAK_HANDLE => {
                // A handle written by this process is in `keep` (its proxy); one received
                // is turned into a proxy by the process it came through.
                if let Some(r) = self.keep.iter().find(|b| {
                    matches!(b, SpIBinder::Remote(p) if p.handle() as u64 == (o.binder & 0xffff_ffff))
                }) {
                    return Ok(r.clone());
                }
                let ps = self.ps.as_ref().ok_or(NO_INIT)?;
                Ok(SpIBinder::Remote(ps.proxy_for_handle(o.binder as u32)))
            }
            _ => Err(BAD_TYPE),
        }
    }

    /// A copy of this parcel in which every binder object (local nodes and handles, strong or
    /// weak) is replaced by `f(Some(binder))`; `None` turns it into a null binder.
    ///
    /// All other bytes are copied verbatim, the object offsets are the same (minus objects that
    /// became null), file descriptors are `dup`ed (the copies are owned by the new parcel and the
    /// fd numbers inside it patched). Objects of other kinds (`PTR`, `FDA`) are copied as they are.
    /// The new parcel is at position 0 and holds strong references to the binders it carries
    /// (a parcel must keep its proxies alive until it is sent), so it can be written to a
    /// transaction or reply as it is.
    ///
    /// Errors: `NO_INIT`/`BAD_TYPE` if an object cannot be resolved to a binder (a parcel that
    /// never saw a driver but lists a handle), `BAD_VALUE` for a corrupt offsets array or when
    /// the descriptors do not match the fd objects, or a failing `dup`.
    pub fn map_binders(
        &self,
        mut f: impl FnMut(Option<SpIBinder>) -> Option<SpIBinder>,
    ) -> PResult<Parcel> {
        let mut data = self.data().to_vec();
        let mut objects = Vec::with_capacity(self.objects().len());
        let mut fds: Vec<OwnedFd> = Vec::new();
        let mut keep: Vec<SpIBinder> = Vec::new();
        let mut ps = self.ps.clone();
        let mut owned = self.edit_fds().iter();
        for &off in self.objects() {
            let o = read_flat(&data, off).ok_or(BAD_VALUE)?;
            match o.type_ {
                BINDER_TYPE_BINDER | BINDER_TYPE_WEAK_BINDER | BINDER_TYPE_HANDLE
                | BINDER_TYPE_WEAK_HANDLE => {
                    let b = self.resolve_binder(&o)?;
                    match f(Some(b)) {
                        None => {
                            put_flat(&mut data[off..off + OBJ_SIZE], BINDER_TYPE_BINDER, o.flags, 0, 0);
                            put_stability(&mut data, off, STABILITY_UNDECLARED);
                        }
                        Some(nb) => {
                            let stab = match &nb {
                                SpIBinder::Local(l) => {
                                    let id = local_id(l);
                                    put_flat(&mut data[off..off + OBJ_SIZE], BINDER_TYPE_BINDER, o.flags, id, id);
                                    l.stability()
                                }
                                SpIBinder::Remote(p) => {
                                    if ps.is_none() {
                                        ps = Some(p.process().clone());
                                    }
                                    put_flat(&mut data[off..off + OBJ_SIZE], BINDER_TYPE_HANDLE, o.flags, p.handle() as u64, 0);
                                    p.mark_stability()
                                }
                            };
                            put_stability(&mut data, off, stab);
                            objects.push(off);
                            keep.push(nb);
                        }
                    }
                }
                BINDER_TYPE_FD => {
                    let orig = owned.next().ok_or(BAD_VALUE)?;
                    let dup = orig.try_clone().map_err(|_| BAD_VALUE)?;
                    data[off + 8..off + 16].copy_from_slice(&(dup.as_raw_fd() as u64).to_le_bytes());
                    fds.push(dup);
                    objects.push(off);
                }
                _ => objects.push(off),
            }
        }
        Ok(Parcel::edit_from_parts(data, objects, fds, keep, ps))
    }

    /// Builds a parcel from recorded bytes and the recorded offsets array, replacing each binder
    /// and fd object by what `subst(index, record)` returns (the index counts listed objects).
    /// Binder-kind objects must get `Substitute::Binder`, fd objects `Substitute::Fd`
    /// (`BAD_TYPE` otherwise); other kinds are kept as recorded. Offsets must be ascending,
    /// inside the data, and not overlap (`BAD_VALUE`).
    pub fn from_recording(
        mut data: Vec<u8>,
        offsets: &[usize],
        mut subst: impl FnMut(usize, &ObjectRecord) -> Substitute,
    ) -> PResult<Parcel> {
        let mut objects = Vec::with_capacity(offsets.len());
        let mut fds = Vec::new();
        let mut keep = Vec::new();
        let mut prev_end = 0usize;
        for (i, &off) in offsets.iter().enumerate() {
            // (a stability word may follow the object: it is not an object, so no overlap check)
            if off < prev_end || off.checked_add(OBJ_SIZE).is_none_or(|e| e > data.len()) {
                return Err(BAD_VALUE);
            }
            prev_end = off + OBJ_SIZE;
            let o = read_flat(&data, off).ok_or(BAD_VALUE)?;
            let rec = ObjectRecord {
                offset: off,
                kind: ObjectKind::from_raw(o.type_),
                flags: o.flags,
                binder: o.binder,
                cookie: o.cookie,
            };
            if rec.kind.is_binder() {
                let Substitute::Binder(b) = subst(i, &rec) else { return Err(BAD_TYPE) };
                match b {
                    None => {
                        put_flat(&mut data[off..off + OBJ_SIZE], BINDER_TYPE_BINDER, o.flags, 0, 0);
                        put_stability(&mut data, off, STABILITY_UNDECLARED);
                    }
                    Some(SpIBinder::Local(l)) => {
                        let id = local_id(&l);
                        put_flat(&mut data[off..off + OBJ_SIZE], BINDER_TYPE_BINDER, o.flags, id, id);
                        put_stability(&mut data, off, l.stability());
                        objects.push(off);
                        keep.push(SpIBinder::Local(l));
                    }
                    Some(SpIBinder::Remote(p)) => {
                        put_flat(&mut data[off..off + OBJ_SIZE], BINDER_TYPE_HANDLE, o.flags, p.handle() as u64, 0);
                        put_stability(&mut data, off, p.mark_stability());
                        objects.push(off);
                        keep.push(SpIBinder::Remote(p));
                    }
                }
            } else if rec.kind == ObjectKind::Fd {
                let Substitute::Fd(fd) = subst(i, &rec) else { return Err(BAD_TYPE) };
                data[off + 8..off + 16].copy_from_slice(&(fd.as_raw_fd() as u64).to_le_bytes());
                fds.push(fd);
                objects.push(off);
            } else {
                objects.push(off);
            }
        }
        let ps = keep.iter().find_map(|b| match b {
            SpIBinder::Remote(p) => Some(p.process().clone()),
            _ => None,
        });
        Ok(Parcel::edit_from_parts(data, objects, fds, keep, ps))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binder::FnService;
    use crate::proc::ProcessState;
    use std::os::fd::{AsFd, FromRawFd};
    use std::sync::Arc;

    fn svc(name: &str) -> SpIBinder {
        SpIBinder::Local(Arc::new(FnService {
            descriptor: name.to_string(),
            f: |_c: u32, _d: &mut Parcel, _r: &mut Parcel, _f: u32| OK,
        }))
    }

    fn ino(fd: impl AsFd) -> (u64, u64) {
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        assert_eq!(unsafe { libc::fstat(fd.as_fd().as_raw_fd(), &mut st) }, 0);
        (st.st_dev as u64, st.st_ino as u64)
    }

    /// i32 7, binder A, "hi", null binder, fd(/dev/null), binder B, i32 99.
    fn sample() -> (Parcel, SpIBinder, SpIBinder, std::fs::File) {
        let a = svc("A");
        let b = svc("B");
        let null = std::fs::File::open("/dev/null").unwrap();
        let mut p = Parcel::new();
        p.write_i32(7);
        p.write_strong_binder(Some(&a));
        p.write_str16("hi");
        p.write_strong_binder(None);
        p.write_file_descriptor(null.as_fd()).unwrap();
        p.write_strong_binder(Some(&b));
        p.write_i32(99);
        (p, a, b, null)
    }

    #[test]
    fn views_list_objects_and_kinds() {
        let (p, ..) = sample();
        // null binder is data, not listed
        let offs = p.binder_object_offsets();
        assert_eq!(offs.len(), 3);
        assert_eq!(
            p.raw_object_kinds(),
            vec![ObjectKind::Binder, ObjectKind::Fd, ObjectKind::Binder]
        );
        assert!(offs.windows(2).all(|w| w[0] + 24 <= w[1]));
        let recs = p.object_records();
        assert_eq!(recs[1].kind, ObjectKind::Fd);
        assert_eq!(recs[0].offset, offs[0]);
        assert_eq!(ObjectKind::from_raw(BINDER_TYPE_HANDLE).name(), "handle");
        assert_eq!(ObjectKind::Unknown(5).raw(), 5);
    }

    #[test]
    fn identity_map_preserves_bytes_offsets_and_dups_fds() {
        let (p, a, b, null) = sample();
        let q = p.map_binders(|x| x).unwrap();
        assert_eq!(q.binder_object_offsets(), p.binder_object_offsets());
        assert_eq!(q.data_size(), p.data_size());
        // identical except the fd number inside the fd object
        let fd_off = p.object_records()[1].offset;
        for i in 0..p.data_size() {
            if (fd_off + 8..fd_off + 12).contains(&i) {
                continue;
            }
            assert_eq!(q.data()[i], p.data()[i], "byte {i}");
        }
        let mut q = q;
        assert_eq!(q.read_i32().unwrap(), 7);
        assert!(q.read_strong_binder().unwrap().unwrap().ptr_eq(&a));
        assert_eq!(q.read_str16().unwrap(), "hi");
        assert!(q.read_strong_binder().unwrap().is_none());
        let fd = q.read_file_descriptor().unwrap();
        assert_eq!(ino(&fd), ino(&null));
        assert!(q.read_strong_binder().unwrap().unwrap().ptr_eq(&b));
        assert_eq!(q.read_i32().unwrap(), 99);
        // the new parcel's fd is its own dup
        let newfd = q.object_records()[1].binder as i32;
        assert_ne!(newfd, p.object_records()[1].binder as i32);
    }

    #[test]
    fn replaces_binders_and_nulls_become_unlisted() {
        let (p, _a, _b, _null) = sample();
        let c = svc("C");
        let mut seen = Vec::new();
        let c2 = c.clone();
        let mut first = true;
        let q = p
            .map_binders(|b| {
                seen.push(b.is_some());
                if std::mem::replace(&mut first, false) {
                    Some(c2.clone())
                } else {
                    None // B -> null
                }
            })
            .unwrap();
        assert_eq!(seen, vec![true, true], "f is called for listed (non-null) binders only");
        assert_eq!(q.raw_object_kinds(), vec![ObjectKind::Binder, ObjectKind::Fd]);
        assert_eq!(q.data_size(), p.data_size());
        // the stability word after each binder object follows the replacement
        let word = |q: &Parcel, off: usize| i32::from_le_bytes(q.data()[off + 24..off + 28].try_into().unwrap());
        let (a_off, b_off) = (p.object_records()[0].offset, p.object_records()[2].offset);
        assert_eq!(word(&q, a_off), crate::binder::STABILITY_SYSTEM, "local replacement: its own level");
        assert_eq!(word(&q, b_off), 0, "null binder: UNDECLARED");
        let mut q = q;
        q.read_i32().unwrap();
        assert!(q.read_strong_binder().unwrap().unwrap().ptr_eq(&c));
        q.read_str16().unwrap();
        assert!(q.read_strong_binder().unwrap().is_none());
        q.read_file_descriptor().unwrap();
        assert!(q.read_strong_binder().unwrap().is_none(), "B became a null binder");
        assert_eq!(q.read_i32().unwrap(), 99);
    }

    #[test]
    fn parcel_without_objects_and_corrupt_fd_lists() {
        let mut p = Parcel::new();
        p.write_i32(1);
        p.write_str16("x");
        let q = p.map_binders(|_| panic!("no binders")).unwrap();
        assert_eq!(q.data(), p.data());
        assert!(q.binder_object_offsets().is_empty());
        // a handle in a parcel that never saw a driver cannot be resolved
        let mut raw = Parcel::new();
        raw.write_flat_object_raw(BINDER_TYPE_HANDLE, 0x7f, 3, 0);
        assert_eq!(raw.map_binders(|b| b).unwrap_err(), NO_INIT);
    }

    #[test]
    fn from_recording_substitutes_objects() {
        let (p, _a, _b, _null) = sample();
        let offsets = p.binder_object_offsets();
        let x = svc("X");
        let tmp = std::fs::File::open("/dev/zero").unwrap();
        let x2 = x.clone();
        let mut q = Parcel::from_recording(p.data().to_vec(), &offsets, |i, r| match r.kind {
            ObjectKind::Binder => Substitute::Binder(if i == 0 { Some(x2.clone()) } else { None }),
            ObjectKind::Fd => Substitute::Fd(tmp.try_clone().unwrap().into()),
            _ => unreachable!(),
        })
        .unwrap();
        assert_eq!(q.raw_object_kinds(), vec![ObjectKind::Binder, ObjectKind::Fd]);
        assert_eq!(q.read_i32().unwrap(), 7);
        assert!(q.read_strong_binder().unwrap().unwrap().ptr_eq(&x));
        assert_eq!(q.read_str16().unwrap(), "hi");
        assert!(q.read_strong_binder().unwrap().is_none());
        let fd = q.read_file_descriptor().unwrap();
        assert_eq!(ino(&fd), ino(&tmp));
        assert!(q.read_strong_binder().unwrap().is_none());
        assert_eq!(q.read_i32().unwrap(), 99);

        // wrong substitute kind, overlapping and out-of-range offsets
        let bad = Parcel::from_recording(p.data().to_vec(), &offsets, |_, _| {
            Substitute::Binder(None)
        });
        assert_eq!(bad.unwrap_err(), BAD_TYPE);
        let o0 = offsets[0];
        assert_eq!(
            Parcel::from_recording(p.data().to_vec(), &[o0, o0 + 4], |_, _| Substitute::Binder(None)).unwrap_err(),
            BAD_VALUE
        );
        assert_eq!(
            Parcel::from_recording(vec![0; 8], &[0], |_, _| Substitute::Binder(None)).unwrap_err(),
            BAD_VALUE
        );
    }

    // ---- against the real driver (cargo test runs these inside the VM, see docs/VM.md) ----

    #[test]
    fn driver_binders_are_mapped_in_the_receiver_and_survive_the_return_trip() {
        use std::io::{Read, Write};
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        let Some(mount) = crate::binderfs::sandbox_mount() else {
            eprintln!("RB_BINDERFS not set: skipping");
            return;
        };
        let name = format!("pe{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed));
        let dev = crate::binderfs::create_device(&mount, &name).unwrap();

        // Server (context manager): maps the binders of the request and returns the mapped parcel.
        let server = ProcessState::open(&dev, 4).unwrap();
        let wrapper_calls = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let wc = wrapper_calls.clone();
        let kinds_seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let ks = kinds_seen.clone();
        server
            .become_context_manager(Arc::new(FnService {
                descriptor: "test.IMap".into(),
                f: move |_code: u32, data: &mut Parcel, reply: &mut Parcel, _f: u32| {
                    *ks.lock().unwrap() = data.raw_object_kinds();
                    let wc = wc.clone();
                    let mapped = data
                        .map_binders(|b| {
                            let real = b.unwrap();
                            assert!(matches!(real, SpIBinder::Remote(_)), "a client's callback is a handle here");
                            let wc = wc.clone();
                            Some(SpIBinder::Local(Arc::new(FnService {
                                descriptor: "test.Wrapper".into(),
                                f: move |c: u32, d: &mut Parcel, r: &mut Parcel, fl: u32| {
                                    wc.fetch_add(1, Ordering::SeqCst);
                                    match real.transact(c, d, fl) {
                                        Ok(rep) => {
                                            *r = rep;
                                            OK
                                        }
                                        Err(s) => s,
                                    }
                                },
                            })))
                        })
                        .unwrap();
                    *reply = mapped;
                    OK
                },
            }))
            .unwrap();
        server.start_thread_pool();

        let client = ProcessState::open(&dev, 4).unwrap();
        client.start_thread_pool();
        let cm = client.context_manager();
        let cb = svc_echo("test.ICb");
        let mut fds = [0i32; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let (mut rd, wr) = unsafe { (std::fs::File::from_raw_fd(fds[0]), std::fs::File::from_raw_fd(fds[1])) };

        let mut d = Parcel::new();
        d.write_interface_token("test.IMap");
        d.write_strong_binder(Some(&cb));
        d.write_file_descriptor(wr.as_fd()).unwrap();
        d.write_str16("tail");
        let mut r = cm.transact(1, &d, 0).unwrap();
        assert_eq!(*kinds_seen.lock().unwrap(), vec![ObjectKind::Handle, ObjectKind::Fd]);

        assert_eq!(r.read_i32().unwrap(), i32::MIN);
        r.read_i32().unwrap();
        r.read_i32().unwrap();
        r.read_str16().unwrap();
        let w = r.read_strong_binder().unwrap().unwrap();
        // the client gets a handle to the server's wrapper, not its own object back
        assert!(!w.ptr_eq(&cb));
        assert!(matches!(w, SpIBinder::Remote(_)));
        let mut fd_file = std::fs::File::from(r.read_file_descriptor().unwrap());
        fd_file.write_all(b"dup'd fd works").unwrap();
        assert_eq!(r.read_str16().unwrap(), "tail");
        drop(fd_file);
        drop(wr);
        drop(d);
        drop(r);
        let mut s = String::new();
        rd.read_to_string(&mut s).unwrap();
        assert_eq!(s, "dup'd fd works");

        // calling the wrapper reaches the client's real callback, through the server
        let mut cd = Parcel::new();
        cd.write_interface_token("test.ICb");
        cd.write_i32(21);
        let mut rep = w.transact(1, &cd, 0).unwrap();
        assert_eq!(rep.read_i32().unwrap(), 42);
        assert_eq!(wrapper_calls.load(Ordering::SeqCst), 1);
    }

    fn svc_echo(name: &str) -> SpIBinder {
        SpIBinder::Local(Arc::new(FnService {
            descriptor: name.to_string(),
            f: |_c: u32, d: &mut Parcel, r: &mut Parcel, _f: u32| {
                assert!(d.enforce_interface("test.ICb"));
                let v = d.read_i32().unwrap();
                r.write_i32(v * 2);
                OK
            },
        }))
    }
}

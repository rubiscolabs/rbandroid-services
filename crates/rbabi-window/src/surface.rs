//! `android.view.SurfaceControl` and `android.view.InputChannel` as Parcelables.
//!
//! # SurfaceControl (Java part + libgui part)
//!
//! * `SurfaceControl.writeToParcel` (frameworks/base/core/java/android/view/SurfaceControl.java:1618):
//!   `writeInt(mWidth)`, `writeInt(mHeight)`, `writeInt(mNativeObject == 0 ? 0 : 1)`, then
//!   `nativeWriteToParcel(mNativeObject, dest)` which (core/jni/android_view_SurfaceControl.cpp:2117)
//!   does nothing for a null native object, else
//! * `android::SurfaceControl::writeToParcel` (frameworks/native/libs/gui/SurfaceControl.cpp:242):
//!   `writeStrongBinder(ISurfaceComposerClient binder)`, `writeStrongBinder(handle)`,
//!   `writeInt32(layerId)`, `writeUtf8AsUtf16(name)`, `writeUint32(transformHint)`,
//!   `writeUint32(width)`, `writeUint32(height)`, `writeUint32(format)`.
//!
//! The *client* binder is the `ISurfaceComposerClient` the layer was created through: whoever
//! hands such a SurfaceControl to an app must have created the layer through a SurfaceFlinger
//! connection it owns, since the app's `BLASTBufferQueue` creates its child layer through that
//! very binder (SurfaceControl.cpp `readFromParcel` -> `SurfaceComposerClient(client)`).
//!
//! `SurfaceControl.readFromParcel` (SurfaceControl.java:1597) is the exact mirror.
//!
//! # InputChannel
//!
//! `InputChannel.writeToParcel` (InputChannel.java) -> JNI `nativeWriteToParcel`
//! (core/jni/android_view_InputChannel.cpp:198): `writeInt32(0)` for an unset channel, else
//! `writeInt32(1)` then `android::os::InputChannelCore::writeToParcel`, an AIDL structured
//! parcelable (frameworks/native/libs/input/android/os/InputChannelCore.aidl):
//! `@utf8InCpp String name; ParcelFileDescriptor fd; IBinder token;`, i.e. the sized struct
//! `[size][name String16][1][ParcelFileDescriptor][token binder]` with the
//! ParcelFileDescriptor as `[int32 hasComm = 0][flat_binder_object BINDER_TYPE_FD]`
//! (libs/binder/Parcel.cpp `writeParcelFileDescriptor`). UNVERIFIED: the leading `1`
//! (the non-null flag `Parcel::writeParcelable` writes for a parcelable member); the AIDL C++
//! generator's output is not in the checkout. Everything else is from source.

use std::os::fd::{AsFd, OwnedFd};

use rbbinder::status::BAD_VALUE;
use rbbinder::{PResult, Parcel, Parcelable, SpIBinder};

use crate::util::{read_aidl_struct, write_aidl_struct};

/// The native half of a `SurfaceControl` (`android::SurfaceControl`).
#[derive(Debug, Clone)]
pub struct NativeSurfaceControl {
    /// `ISurfaceComposerClient` binder of the connection that created the layer.
    pub client: Option<SpIBinder>,
    /// `Layer::Handle` binder (also the id other transactions use).
    pub handle: Option<SpIBinder>,
    pub layer_id: i32,
    pub name: String,
    pub transform_hint: u32,
    pub width: u32,
    pub height: u32,
    pub format: u32,
}

/// `android.view.SurfaceControl`.
#[derive(Debug, Clone, Default)]
pub struct SurfaceControl {
    pub width: i32,
    pub height: i32,
    pub native: Option<NativeSurfaceControl>,
}

impl SurfaceControl {
    /// An invalid SurfaceControl (`new SurfaceControl()`): what `relayout` leaves in the out
    /// parameter when the window has no surface.
    pub fn empty() -> Self {
        Self::default()
    }
    pub fn is_valid(&self) -> bool {
        self.native.as_ref().is_some_and(|n| n.handle.is_some())
    }
}

impl Parcelable for SurfaceControl {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(self.width);
        p.write_i32(self.height);
        match &self.native {
            None => p.write_i32(0),
            Some(n) => {
                p.write_i32(1);
                p.write_strong_binder(n.client.as_ref());
                p.write_strong_binder(n.handle.as_ref());
                p.write_i32(n.layer_id);
                p.write_str16(&n.name);
                p.write_u32(n.transform_hint);
                p.write_u32(n.width);
                p.write_u32(n.height);
                p.write_u32(n.format);
            }
        }
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let width = p.read_i32()?;
        let height = p.read_i32()?;
        let native = if p.read_i32()? != 0 {
            Some(NativeSurfaceControl {
                client: p.read_strong_binder()?,
                handle: p.read_strong_binder()?,
                layer_id: p.read_i32()?,
                name: p.read_str16()?,
                transform_hint: p.read_u32()?,
                width: p.read_u32()?,
                height: p.read_u32()?,
                format: p.read_u32()?,
            })
        } else {
            None
        };
        Ok(SurfaceControl { width, height, native })
    }
}

/// `android.view.InputChannel` (one end of the input socketpair + the connection token).
#[derive(Debug, Default)]
pub struct InputChannel {
    pub inner: Option<InputChannelCore>,
}

/// `android::os::InputChannelCore`.
#[derive(Debug)]
pub struct InputChannelCore {
    pub name: String,
    /// The `SOCK_SEQPACKET` end (not closed on write: the parcel dups it).
    pub fd: OwnedFd,
    /// The connection token, shared by the server and client ends
    /// (`InputChannel::openInputChannelPair`: `sp<IBinder> token = new BBinder()`).
    pub token: Option<SpIBinder>,
}

impl InputChannel {
    pub fn new(name: &str, fd: OwnedFd, token: SpIBinder) -> Self {
        InputChannel { inner: Some(InputChannelCore { name: name.to_string(), fd, token: Some(token) }) }
    }
}

impl Parcelable for InputChannel {
    fn write_to_parcel(&self, p: &mut Parcel) {
        match &self.inner {
            None => p.write_i32(0), // android_view_InputChannel.cpp:209 "not initialized"
            Some(c) => {
                p.write_i32(1);
                write_aidl_struct(p, |p| {
                    p.write_str16(&c.name);
                    p.write_i32(1); // Parcel::writeParcelable non-null flag (UNVERIFIED, see module doc)
                    p.write_i32(0); // ParcelFileDescriptor: no comm channel
                    p.write_file_descriptor(c.fd.as_fd()).expect("dup of a valid fd");
                    p.write_strong_binder(c.token.as_ref());
                });
            }
        }
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        if p.read_i32()? == 0 {
            return Ok(InputChannel { inner: None });
        }
        let core = read_aidl_struct(p, |p, _end| {
            let name = p.read_str16()?;
            if p.read_i32()? != 1 {
                return Err(BAD_VALUE);
            }
            let has_comm = p.read_i32()?;
            let fd = p.read_file_descriptor()?;
            if has_comm != 0 {
                let _comm = p.read_file_descriptor()?;
            }
            let token = p.read_strong_binder()?;
            Ok(InputChannelCore { name, fd, token })
        })?;
        Ok(InputChannel { inner: Some(core) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::{s16, test_binder as binder, words};
    use std::os::fd::{AsRawFd, FromRawFd};

    #[test]
    fn surface_control_null_native() {
        // writeInt(width) writeInt(height) writeInt(0)
        let mut p = Parcel::new();
        SurfaceControl { width: 0, height: 0, native: None }.write_to_parcel(&mut p);
        assert_eq!(words(&p), vec![0, 0, 0]);
        p.rewind();
        let sc = SurfaceControl::read_from_parcel(&mut p).unwrap();
        assert!(!sc.is_valid());
    }

    #[test]
    fn surface_control_full_layout() {
        let client = binder("android.gui.ISurfaceComposerClient");
        let handle = binder("android.gui.LayerHandle");
        let sc = SurfaceControl {
            width: 1080,
            height: 2340,
            native: Some(NativeSurfaceControl {
                client: Some(client.clone()),
                handle: Some(handle.clone()),
                layer_id: 77,
                name: "w".into(),
                transform_hint: 1,
                width: 1080,
                height: 2340,
                format: 1,
            }),
        };
        let mut p = Parcel::new();
        sc.write_to_parcel(&mut p);
        // 3 ints, then two strong binders, then layerId, name, 4 u32.
        let w = words(&p);
        let bw = crate::util::binder_words();
        assert_eq!(&w[0..3], &[1080, 2340, 1]);
        assert_eq!(w.len(), 3 + 2 * bw + 1 + s16("w").len() + 4);
        let tail = &w[3 + 2 * bw..];
        let mut expect = vec![77];
        expect.extend(s16("w"));
        expect.extend([1, 1080, 2340, 1]);
        assert_eq!(tail, &expect[..]);
        p.rewind();
        let back = SurfaceControl::read_from_parcel(&mut p).unwrap();
        let n = back.native.unwrap();
        assert!(n.client.unwrap().ptr_eq(&client));
        assert!(n.handle.unwrap().ptr_eq(&handle));
        assert_eq!((n.layer_id, n.name.as_str(), n.format), (77, "w", 1));
    }

    #[test]
    fn input_channel_uninitialized_and_roundtrip() {
        let mut p = Parcel::new();
        InputChannel::default().write_to_parcel(&mut p);
        assert_eq!(words(&p), vec![0]);

        let mut sv = [0i32; 2];
        // SAFETY: valid out array of two ints for socketpair(2).
        let r = unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_SEQPACKET, 0, sv.as_mut_ptr()) };
        assert_eq!(r, 0);
        // SAFETY: both descriptors were just created and are owned here.
        let (a, b) = unsafe { (OwnedFd::from_raw_fd(sv[0]), OwnedFd::from_raw_fd(sv[1])) };
        let tok = binder("InputChannelToken");
        let ch = InputChannel::new("win", a, tok.clone());
        let mut p = Parcel::new();
        ch.write_to_parcel(&mut p);
        let w = words(&p);
        // [1][size][name "win"][1][0][fd object (6 words)][token binder]
        assert_eq!(w[0], 1);
        let name = s16("win");
        let body_words = 1 + name.len() + 1 + 1 + 6 + crate::util::binder_words();
        assert_eq!(w[1], (body_words * 4) as i32);
        assert_eq!(&w[2..2 + name.len()], &name[..]);
        let after = 2 + name.len();
        assert_eq!(&w[after..after + 2], &[1, 0]);
        // the parcel owns a dup of the fd, not the original
        p.rewind();
        let back = InputChannel::read_from_parcel(&mut p).unwrap();
        let core = back.inner.unwrap();
        assert_eq!(core.name, "win");
        assert_ne!(core.fd.as_raw_fd(), b.as_raw_fd());
        assert!(core.token.unwrap().ptr_eq(&tok));
        // the received end talks to the other end
        // SAFETY: `b` is a valid socket and the buffer is 2 bytes long.
        let n = unsafe { libc::send(b.as_raw_fd(), b"hi".as_ptr().cast(), 2, 0) };
        assert_eq!(n, 2);
        let mut buf = [0u8; 8];
        // SAFETY: the received fd is valid and `buf` is 8 writable bytes.
        let n = unsafe { libc::recv(core.fd.as_raw_fd(), buf.as_mut_ptr().cast(), 8, 0) };
        assert_eq!(&buf[..n as usize], b"hi");
    }
}

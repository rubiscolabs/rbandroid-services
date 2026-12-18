//! `media.camera` (`android.hardware.ICameraService`): the camera service of a device WITHOUT cameras (docs/CAMERA.md section 0).
//!
//! Why it exists although "no service" would be the same answer for `CameraManager`: with the service manager answering `registerForNotifications` (it must,
//! libaudioclient needs it), a native client that finds NO `media.camera` waits for it: `Camera.getNumberOfCameras()` of the legacy API blocked for more than 8 s
//! in the hw test app. With this face it answers 0 at once, `CameraManager.addListener` returns no cameras, and every attempt to open or describe one fails with
//! the service-specific `ERROR_ILLEGAL_ARGUMENT` (3) the real `CameraService` uses for an unknown id (`Camera.open()` then throws "Fail to connect to camera service",
//! camera2 raises `CameraAccessException`/`IllegalArgumentException` for ids that do not exist). The transaction table (25 methods) is the image's `framework.jar`.

use std::sync::Arc;

use rbbinder::Status;

use crate::facade::TableFace;
use crate::stub::TraceLog;

#[path = "camface_data.rs"]
mod data;

/// With the host-backed camera stack (rbinit `--camera-shim`, docs/CAMERA.md "Implemented") the real `cameraserver` registers `media.camera` AFTER this face and replaces it
/// (a later addService of a name wins); this face only answers until then, and on a machine without that stack.
pub const SERVICE: &str = "media.camera";
pub const DESCRIPTOR: &str = "android.hardware.ICameraService";
/// `ICameraService.ERROR_ILLEGAL_ARGUMENT`
const ERROR_ILLEGAL_ARGUMENT: i32 = 3;

fn no_such_camera() -> crate::facade::Handler {
    Box::new(|_d, _r| Err(Status::service_specific(ERROR_ILLEGAL_ARGUMENT, "no cameras on this device".to_string())))
}

pub fn build(log: &Arc<TraceLog>) -> TableFace {
    let mut f = TableFace::new(SERVICE, DESCRIPTOR, log.clone());
    for (i, (name, ret, oneway)) in data::CAMERA.iter().enumerate() {
        let reply = if *oneway || *ret == "void" { Some(rbmisc::binder::Reply::Void) } else { None };
        f = f.method(i as u32 + 1, name, ret, *oneway, reply);
    }
    f = f
        .handle("getNumberOfCameras", Box::new(|_d, r| {
            r.write_no_exception();
            r.write_i32(0);
            Ok(())
        }))
        // CameraStatus[] / ConcurrentCameraIdCombination[]: empty arrays (not null: a null array makes the Java client throw)
        .handle("addListener", Box::new(|_d, r| {
            r.write_no_exception();
            r.write_i32(0);
            Ok(())
        }))
        .handle("getConcurrentCameraIds", Box::new(|_d, r| {
            r.write_no_exception();
            r.write_i32(0);
            Ok(())
        }));
    for n in ["getCameraInfo", "connect", "connectDevice", "getCameraCharacteristics", "createDefaultRequest", "getSessionCharacteristics", "setTorchMode", "turnOnTorchWithStrengthLevel", "getTorchStrengthLevel", "getLegacyParameters", "injectCamera"] {
        f = f.handle(n, no_such_camera());
    }
    f
}

/// `android.hardware.camera*` features: only when the host-backed camera stack runs (`RB_CAMERA=1`, set by rbinit's `--camera-shim`). The cameras are a back and a front one
/// with the emulator HAL's auto focus emulation: an app that requires `camera.autofocus` (QR scanners) installs.
pub fn features() -> Vec<&'static str> {
    features_for(std::env::var("RB_CAMERA").is_ok_and(|v| v == "1"))
}

fn features_for(host_cameras: bool) -> Vec<&'static str> {
    if host_cameras {
        vec!["android.hardware.camera", "android.hardware.camera.any", "android.hardware.camera.front", "android.hardware.camera.autofocus"]
    } else {
        vec![]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbbinder::{Parcel, Remotable};

    fn call(f: &TableFace, name: &str) -> (rbbinder::StatusT, Parcel) {
        let code = data::CAMERA.iter().position(|m| m.0 == name).unwrap() as u32 + 1;
        let mut d = Parcel::new();
        d.write_interface_token(DESCRIPTOR);
        d.rewind();
        let mut r = Parcel::new();
        let st = f.on_transact(code, &mut d, &mut r, 0);
        r.rewind();
        (st, r)
    }

    #[test]
    fn camera_features_only_with_the_host_cameras() {
        assert!(features_for(false).is_empty());
        let f = features_for(true);
        assert!(f.contains(&"android.hardware.camera.any") && f.contains(&"android.hardware.camera.front"));
    }

    #[test]
    fn a_device_without_cameras_answers_at_once_and_refuses_to_open_one() {
        let f = build(&Arc::new(TraceLog::to(Box::new(std::io::sink()))));
        let (_, mut r) = call(&f, "getNumberOfCameras");
        assert_eq!((r.read_i32().unwrap(), r.read_i32().unwrap()), (0, 0));
        let (_, mut r) = call(&f, "addListener");
        assert_eq!((r.read_i32().unwrap(), r.read_i32().unwrap()), (0, 0), "no exception, an empty CameraStatus[]");
        let (st, mut r) = call(&f, "connect");
        assert_eq!(st, rbbinder::status::OK);
        assert_ne!(r.read_i32().unwrap(), 0, "an exception header: ServiceSpecificException");
        assert_eq!(data::CAMERA.len(), 25);
    }
}

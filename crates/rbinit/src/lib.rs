//! rbinit: the init of the Rubisco Android runtime. See `docs/BOOT.md`.
//!
//! * [`android_fs`]: stage 1, the Android filesystem view, properties, linkerconfig, classpaths.
//! * [`logd`]: `rblogd`, the log sink for liblog's `/dev/socket/logdw`.
//! * [`rc`]: the subset of Android's init language we execute from the real `init.rc`.
//! * [`svc`]: starting processes (chroot, ids, sockets, reaping).
//! * [`boot`]: the stages (zygote, services, app) as used by `tools/android/boot/run-stage.sh`.

pub mod aid;
pub mod android_fs;
pub mod audio;
pub mod boot;
pub mod bridge;
pub mod camera;
pub mod ctl;
pub mod gfx;
pub mod identity;
pub mod logd;
pub mod net;
pub mod rc;
pub mod smtrace;
pub mod stage5;
pub mod stage8;
pub mod stage10;
pub mod svc;
pub mod sys;

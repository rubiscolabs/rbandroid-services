// The method tables of the eight networking services (service name, descriptor, [(method, return type, oneway)] in
// declaration order: code = index + 1), generated from the Android 16 QPR2 AIDL by tools/android/boot/gen_netface.py,
// now live in `rbsvc-net` (`rbsvc_net::tables`, same file content) so the stand-alone faces and these share them.
pub use rbsvc_net::tables::*;

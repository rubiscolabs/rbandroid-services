//! `sec_key_att_app_id_provider` (`android.security.keystore.IKeyAttestationApplicationIdProvider`): what `KeyAttestationApplicationIdProviderService` of
//! system_server answers keystore2 (and credstore) when a key is generated with an attestation challenge: the packages of the calling uid, with their
//! version codes and signing certificates, which keystore2 hashes into the `attestationApplicationId` of the attestation extension. Without it
//! `KeystoreSecurityLevel::add_required_parameters: calling get_aaid` waits for the service for ever and the key generation (and the app's thread) hangs.
//!
//! Wire (`frameworks/base/keystore/aaid/aidl/android/security/keystore/*.aidl`, structured parcelables: each starts with its own size):
//! `KeyAttestationApplicationId { KeyAttestationPackageInfo[] packageInfos }`, `KeyAttestationPackageInfo { String packageName; long versionCode;
//! Signature[] signatures }`, `Signature { byte[] data }` (the DER certificate). Only keystore (1017) and credstore (1075) may ask.

use std::sync::Arc;

use rbbinder::status::*;
use rbbinder::{calling_uid, Parcel, Remotable, FIRST_CALL_TRANSACTION as F};
use rbpm::consts::*;
use rbpm::pm::Caller;

use crate::pmglue::Pkgs;

pub const SERVICE_NAME: &str = "sec_key_att_app_id_provider";
const DESCRIPTOR: &str = "android.security.keystore.IKeyAttestationApplicationIdProvider";
const KEYSTORE_UID: u32 = 1017;
const CREDSTORE_UID: u32 = 1075;
/// `IKeyAttestationApplicationIdProvider.ERROR_GET_ATTESTATION_APPLICATION_ID_FAILED`.
const ERROR_GET_ATTESTATION_APPLICATION_ID_FAILED: i32 = 1;

pub struct KeyAttestationAppId {
    pub pkgs: Arc<Pkgs>,
}

/// One package: (name, version code, DER signing certificates).
type Pkg = (String, i64, Vec<Vec<u8>>);

/// A structured AIDL parcelable: its size first (patched when the body is written).
fn parcelable(p: &mut Parcel, body: impl FnOnce(&mut Parcel)) {
    let start = p.data_position();
    p.write_i32(0);
    body(p);
    let end = p.data_position();
    let _ = p.set_data_position(start);
    p.write_i32((end - start) as i32);
    let _ = p.set_data_position(end);
}

/// `KeyAttestationApplicationId` as `writeTypedObject` writes it: a non-null marker, then the parcelable.
pub fn write_application_id(p: &mut Parcel, pkgs: &[Pkg]) {
    p.write_i32(1);
    parcelable(p, |p| {
        p.write_i32(pkgs.len() as i32);
        for (name, version, sigs) in pkgs {
            p.write_i32(1);
            parcelable(p, |p| {
                p.write_string16(Some(name));
                p.write_i64(*version);
                p.write_i32(sigs.len() as i32);
                for s in sigs {
                    p.write_i32(1);
                    parcelable(p, |p| p.write_byte_array(Some(s)));
                }
            });
        }
    });
}

impl KeyAttestationAppId {
    fn packages(&self, uid: i32) -> Option<Vec<Pkg>> {
        let names = self.pkgs.pm.with_pm(|pm| pm.get_packages_for_uid(Caller::system(), uid))?;
        let user = uid / 100_000;
        Some(
            names
                .into_iter()
                .map(|n| {
                    let info = self.pkgs.pm.with_pm(|pm| pm.get_package_info(Caller::system(), &n, GET_SIGNING_CERTIFICATES, user));
                    let version = info.as_ref().map(|i| i.version_code).unwrap_or(0);
                    let sigs = info.and_then(|i| i.signing_info).map(|s| s.signatures).unwrap_or_default();
                    (n, version, sigs)
                })
                .collect(),
        )
    }
}

impl Remotable for KeyAttestationAppId {
    fn descriptor(&self) -> String {
        DESCRIPTOR.to_string()
    }

    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, _flags: u32) -> StatusT {
        if code != F {
            return UNKNOWN_TRANSACTION;
        }
        if !data.enforce_interface(DESCRIPTOR) {
            return PERMISSION_DENIED;
        }
        let Ok(uid) = data.read_i32() else { return BAD_VALUE };
        let caller = calling_uid();
        if caller != KEYSTORE_UID && caller != CREDSTORE_UID {
            rbbinder::Status::security("This service can only be used by Keystore or Credstore".to_string()).write_header(reply);
            return OK;
        }
        match self.packages(uid) {
            Some(p) => {
                reply.write_no_exception();
                write_application_id(reply, &p);
            }
            None => rbbinder::Status::service_specific(ERROR_GET_ATTESTATION_APPLICATION_ID_FAILED, format!("No package for uid: {uid}")).write_header(reply),
        }
        OK
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_application_id_is_a_nest_of_sized_parcelables() {
        let mut p = Parcel::new();
        write_application_id(&mut p, &[("org.example".into(), 7, vec![vec![1, 2, 3]])]);
        p.rewind();
        assert_eq!(p.read_i32().unwrap(), 1, "non-null");
        let (start, size) = (p.data_position(), p.read_i32().unwrap());
        assert_eq!(p.read_i32().unwrap(), 1, "one package");
        assert_eq!(p.read_i32().unwrap(), 1, "package non-null");
        let _pkg_size = p.read_i32().unwrap();
        assert_eq!(p.read_string16().unwrap().as_deref(), Some("org.example"));
        assert_eq!(p.read_i64().unwrap(), 7);
        assert_eq!(p.read_i32().unwrap(), 1, "one signature");
        assert_eq!(p.read_i32().unwrap(), 1, "signature non-null");
        let _sig_size = p.read_i32().unwrap();
        assert_eq!(p.read_byte_array().unwrap().as_deref(), Some(&[1u8, 2, 3][..]));
        assert_eq!(p.data_position() - start, size as usize, "the outer size covers the whole parcelable, from its own size field");
    }
}

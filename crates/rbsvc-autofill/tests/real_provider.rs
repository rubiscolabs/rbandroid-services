//! A `FillResponse` as a real provider wrote it: KeePassDX 46001 (F-Droid, `com.kunzisoft.keepass.libre`) on the Android 16 QPR2
//! userland of the stage-8 VM, dumped by `--rbserver-env RB_AUTOFILL_DUMP=1` (test data only: the locked-database answer holds no
//! secret). The binder / fd objects of the dump are rebuilt as real objects (a binder object is followed by its stability word).
//! It is an authentication response whose `RemoteViews` carries a bitmap cache with one ashmem bitmap (the app icon).

use std::os::fd::AsFd;

use rbbinder::binder::FnService;
use rbbinder::{Parcel, SpIBinder};
use rbsvc_autofill::fill::read_fill_response;
use rbsvc_autofill::handles::Handles;

const BINDER_TYPE_BINDER: u32 = 0x73622a85;
const BINDER_TYPE_HANDLE: u32 = 0x73682a85;
const BINDER_TYPE_FD: u32 = 0x66642a85;

fn rebuild(hex: &str) -> Parcel {
    let bytes: Vec<u8> = (0..hex.len() / 2).map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap()).collect();
    let words: Vec<u32> = bytes.chunks(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
    let null = std::fs::File::open("/dev/null").unwrap();
    let local = SpIBinder::new_local(FnService { descriptor: "x".into(), f: |_: u32, _: &mut Parcel, _: &mut Parcel, _: u32| 0 });
    let mut p = Parcel::new();
    let mut i = 0;
    while i < words.len() {
        match words[i] {
            BINDER_TYPE_FD => {
                p.write_file_descriptor(null.as_fd()).unwrap();
                i += 6;
            }
            BINDER_TYPE_BINDER | BINDER_TYPE_HANDLE => {
                p.write_strong_binder(Some(&local));
                i += 7;
            }
            w => {
                p.write_i32(w as i32);
                i += 1;
            }
        }
    }
    p.rewind();
    p
}

#[test]
fn a_keepassdx_locked_database_response_is_read_whole() {
    let mut p = rebuild(include_str!("fixtures/keepassdx-46001-fill-response.hex").trim());
    let size = p.data_size();
    let mut store = Handles::new().for_session(1);
    let r = read_fill_response(&mut p, &mut store).unwrap_or_else(|e| panic!("status {e}, gave up at {}", rbsvc_autofill::remoteviews::why()));
    assert!(r.datasets.is_empty());
    let auth = r.authentication.expect("an authentication response");
    assert_eq!(auth.ids.len(), 2, "the two fields");
    assert_eq!(p.data_position(), size, "every byte is consumed");
}

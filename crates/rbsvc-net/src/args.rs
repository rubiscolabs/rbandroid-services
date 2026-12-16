//! Argument readers and reply writers for the hand-written handlers.

use rbabi_net::util::{read_string_list, write_string_list};
use rbabi_net::{self as w, Network, UidRange};
use rbbinder::parcelable::{read_typed_list, read_typed_object, write_typed_list, write_typed_object};
use rbbinder::status::*;
use rbbinder::{FLAG_ONEWAY, Parcel, Parcelable, SpIBinder, Status};
use rbnet::host::NetError;
use rbnet::{caps as core_caps, link as core_link, model as core_model};

pub type R<T> = std::result::Result<T, Status>;

/// A core exception as the binder exception the Java service would throw.
pub fn ne(e: NetError) -> Status {
    match e {
        NetError::Security(m) => Status::security(m),
        NetError::IllegalArgument(m) => Status::illegal_argument(m),
        NetError::IllegalState(m) => Status::illegal_state(m),
        NetError::UnsupportedOperation(m) => Status::unsupported(m),
        NetError::ServiceSpecific(c) => Status::service_specific(c, ""),
    }
}

pub fn st(c: StatusT) -> Status {
    Status::from(c)
}

/// Positional reader over the arguments of a call (the interface token is already consumed).
pub struct Args<'a>(pub &'a mut Parcel);

impl Args<'_> {
    pub fn i32(&mut self) -> R<i32> {
        self.0.read_i32().map_err(st)
    }
    pub fn i64(&mut self) -> R<i64> {
        self.0.read_i64().map_err(st)
    }
    pub fn bool(&mut self) -> R<bool> {
        self.0.read_bool().map_err(st)
    }
    pub fn string(&mut self) -> R<Option<String>> {
        self.0.read_string16().map_err(st)
    }
    pub fn str(&mut self) -> R<String> {
        Ok(self.string()?.unwrap_or_default())
    }
    pub fn bytes(&mut self) -> R<Vec<u8>> {
        Ok(self.0.read_byte_array().map_err(st)?.unwrap_or_default())
    }
    pub fn binder(&mut self) -> R<Option<SpIBinder>> {
        self.0.read_strong_binder().map_err(st)
    }
    pub fn ints(&mut self) -> R<Vec<i32>> {
        Ok(self.0.read_i32_array().map_err(st)?.unwrap_or_default())
    }
    pub fn strings(&mut self) -> R<Option<Vec<String>>> {
        read_string_list(self.0).map_err(st)
    }
    /// `[1][data]` or `[0]`.
    pub fn typed<T: Parcelable>(&mut self) -> R<Option<T>> {
        read_typed_object(self.0).map_err(st)
    }
    pub fn network(&mut self) -> R<Option<core_model::Network>> {
        Ok(self.typed::<Network>()?.map(|n| n.0))
    }
    pub fn nc(&mut self) -> R<Option<core_caps::NetworkCapabilities>> {
        Ok(self.typed::<w::NetworkCapabilities>()?.map(|n| n.0))
    }
    pub fn lp(&mut self) -> R<Option<core_link::LinkProperties>> {
        Ok(self.typed::<w::LinkProperties>()?.map(|n| n.0))
    }
    pub fn proxy(&mut self) -> R<Option<core_model::ProxyInfo>> {
        Ok(self.typed::<w::ProxyInfo>()?.map(|n| n.0))
    }
    pub fn request(&mut self) -> R<Option<core_caps::NetworkRequest>> {
        Ok(self.typed::<w::NetworkRequest>()?.map(|n| n.0))
    }
    /// A `Messenger` parcelable: `[1][strong binder]` (or `[0]`).
    pub fn messenger(&mut self) -> R<Option<SpIBinder>> {
        if self.0.read_i32().map_err(st)? == 0 {
            return Ok(None);
        }
        self.binder()
    }
    pub fn uid_ranges(&mut self) -> R<Vec<core_model::UidRange>> {
        Ok(read_typed_list::<UidRange>(self.0).map_err(st)?.unwrap_or_default().into_iter().map(|r| r.0).collect())
    }
    pub fn networks(&mut self) -> R<Option<Vec<core_model::Network>>> {
        Ok(read_typed_list::<Network>(self.0).map_err(st)?.map(|v| v.into_iter().map(|n| n.0).collect()))
    }
}

// ---- replies ---------------------------------------------------------------------------------------------------

pub fn ok(r: &mut Parcel) {
    r.write_no_exception();
}
pub fn r_void(r: &mut Parcel) -> R<()> {
    r.write_no_exception();
    Ok(())
}
pub fn r_bool(r: &mut Parcel, v: bool) -> R<()> {
    r.write_no_exception();
    r.write_bool(v);
    Ok(())
}
pub fn r_i32(r: &mut Parcel, v: i32) -> R<()> {
    r.write_no_exception();
    r.write_i32(v);
    Ok(())
}
pub fn r_i64(r: &mut Parcel, v: i64) -> R<()> {
    r.write_no_exception();
    r.write_i64(v);
    Ok(())
}
pub fn r_string(r: &mut Parcel, v: Option<&str>) -> R<()> {
    r.write_no_exception();
    r.write_string16(v);
    Ok(())
}
pub fn r_typed<T: Parcelable>(r: &mut Parcel, v: Option<&T>) -> R<()> {
    r.write_no_exception();
    write_typed_object(r, v);
    Ok(())
}
/// A parcelable array / `List<Parcelable>`: count then typed objects.
pub fn r_typed_list<T: Parcelable>(r: &mut Parcel, v: &[T]) -> R<()> {
    r.write_no_exception();
    write_typed_list(r, Some(v));
    Ok(())
}
pub fn r_strings(r: &mut Parcel, v: &[String]) -> R<()> {
    r.write_no_exception();
    write_string_list(r, Some(v));
    Ok(())
}
pub fn r_string_array(r: &mut Parcel, v: &[String]) -> R<()> {
    r.write_no_exception();
    let o: Vec<Option<String>> = v.iter().cloned().map(Some).collect();
    r.write_string_array(Some(&o));
    Ok(())
}
pub fn r_ints(r: &mut Parcel, v: &[i32]) -> R<()> {
    r.write_no_exception();
    r.write_i32_array(Some(v));
    Ok(())
}
/// An empty `ParceledListSlice<T>`: typed marker `1`, zero elements.
pub fn r_empty_slice(r: &mut Parcel) -> R<()> {
    r.write_no_exception();
    r.write_i32(1);
    r.write_i32(0);
    Ok(())
}

/// The last strong binder in the call's arguments (a callback, by AIDL convention).
pub fn last_binder(d: &mut Parcel) -> Option<SpIBinder> {
    let offs = d.binder_object_offsets();
    let save = d.data_position();
    let mut found = None;
    for o in offs {
        if d.set_data_position(o).is_ok() {
            if let Ok(Some(b)) = d.read_strong_binder() {
                found = Some(b);
            }
        }
    }
    let _ = d.set_data_position(save);
    found
}

/// `IIntResultListener.onResult(code)` (oneway).
pub fn int_result(b: &SpIBinder, code: i32) {
    let mut d = Parcel::new();
    d.write_interface_token("android.net.IIntResultListener");
    d.write_i32(code);
    let _ = b.transact(1, &d, FLAG_ONEWAY);
}

/// `ISocketKeepaliveCallback.onError(error)` (oneway, code 3).
pub fn keepalive_error(b: &SpIBinder, error: i32) {
    let mut d = Parcel::new();
    d.write_interface_token("android.net.ISocketKeepaliveCallback");
    d.write_i32(error);
    let _ = b.transact(3, &d, FLAG_ONEWAY);
}

/// `IResultReceiver.send(code, null)` (oneway, code 1).
pub fn result_receiver_send(b: &SpIBinder, code: i32) {
    let mut d = Parcel::new();
    d.write_interface_token("com.android.internal.os.IResultReceiver");
    d.write_i32(code);
    d.write_i32(0);
    let _ = b.transact(1, &d, FLAG_ONEWAY);
}

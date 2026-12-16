//! The client side of `android.os.IServiceManager` (the few calls rbserver makes).
//! (Replaced by generated proxies from rbifaces once those exist.)

use rbbinder::{Parcel, SpIBinder, Status};

pub const DESCRIPTOR: &str = "android.os.IServiceManager";
const ADD_SERVICE: u32 = 5;
const LIST_SERVICES: u32 = 6;
const GET_SERVICE: u32 = 1;

fn call(cm: &SpIBinder, code: u32, build: impl FnOnce(&mut Parcel)) -> Result<Parcel, Status> {
    let mut d = Parcel::new();
    d.write_interface_token(DESCRIPTOR);
    build(&mut d);
    let mut r = cm.transact(code, &d, 0).map_err(Status::Transport)?;
    Status::read_header(&mut r)?;
    Ok(r)
}

pub fn add_service(
    cm: &SpIBinder,
    name: &str,
    service: &SpIBinder,
    allow_isolated: bool,
    dump_priority: i32,
) -> Result<(), Status> {
    call(cm, ADD_SERVICE, |d| {
        d.write_str16(name);
        d.write_strong_binder(Some(service));
        d.write_bool(allow_isolated);
        d.write_i32(dump_priority);
    })
    .map(|_| ())
}

pub fn get_service(cm: &SpIBinder, name: &str) -> Result<Option<SpIBinder>, Status> {
    let mut r = call(cm, GET_SERVICE, |d| d.write_str16(name))?;
    r.read_strong_binder().map_err(Status::Transport)
}

pub fn list_services(cm: &SpIBinder, priority: i32) -> Result<Vec<String>, Status> {
    let mut r = call(cm, LIST_SERVICES, |d| d.write_i32(priority))?;
    Ok(r.read_string_array().map_err(Status::Transport)?.unwrap_or_default().into_iter().flatten().collect())
}

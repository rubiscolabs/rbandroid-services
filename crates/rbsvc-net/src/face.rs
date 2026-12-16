//! [`NetFace`]: a stand-alone binder face (descriptor + method table + handlers) for `rbsvc_net::install` and tests.
//! In `rbserver` the same handler tables are plugged into its `TableFace`s instead, which also give the neutral value
//! for every method nobody implements.

use std::collections::HashMap;

use rbbinder::status::*;
use rbbinder::{FLAG_ONEWAY, Parcel, Remotable, Status};

use crate::handlers::Table;
use crate::tables::MethodRow;

pub struct NetFace {
    pub service: &'static str,
    descriptor: &'static str,
    rows: &'static [MethodRow],
    handlers: HashMap<&'static str, crate::handlers::Handler>,
}

impl NetFace {
    pub fn new(service: &'static str, descriptor: &'static str, rows: &'static [MethodRow], table: Table) -> NetFace {
        NetFace { service, descriptor, rows, handlers: table.into_iter().collect() }
    }
}

impl Remotable for NetFace {
    fn descriptor(&self) -> String {
        self.descriptor.to_string()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, flags: u32) -> StatusT {
        let oneway = flags & FLAG_ONEWAY != 0;
        let Some((name, _ret, ow)) = code.checked_sub(1).and_then(|i| self.rows.get(i as usize)) else {
            return UNKNOWN_TRANSACTION;
        };
        if !data.enforce_interface(self.descriptor) {
            return rbaidl::rt::wrong_interface(reply, oneway);
        }
        let out = match self.handlers.get(name) {
            Some(h) => h(data, reply),
            None if *ow => Ok(()),
            None => Err(Status::unsupported(format!("{}.{name}", self.service))),
        };
        if let Err(e) = out {
            if !oneway {
                let mut r2 = Parcel::new();
                e.write_header(&mut r2);
                *reply = r2;
            }
        }
        OK
    }
}

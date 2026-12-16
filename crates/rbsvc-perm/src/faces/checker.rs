//! `android.permission.IPermissionChecker` (service `permission_checker`): three methods, written by hand because
//! `IPermissionChecker.aidl` is not in the checkout (fetched singly, see `rbabi_perm::tables`). The logic is
//! `rbperm::checker` (`PermissionCheckerService`); this file is the wire and the token death handling.
//!
//! Wire (AIDL Java backend): request = interface token, then the arguments in order, `in AttributionSourceState` as a
//! typed object; reply = no-exception header + the `int` result (or nothing for `finishDataDelivery`).

use std::sync::Arc;

use rbabi_perm::AttributionSourceState;
use rbabi_perm::tables::permission_checker as t;
use rbbinder::{FLAG_ONEWAY, Parcel, Remotable, SpIBinder, Status, StatusT};

use super::*;

pub(crate) fn binder(svc: &Arc<PermService>) -> SpIBinder {
    SpIBinder::Local(Arc::new(PermissionCheckerFace { svc: svc.clone() }))
}

struct PermissionCheckerFace {
    svc: Arc<PermService>,
}

impl Remotable for PermissionCheckerFace {
    fn descriptor(&self) -> String {
        t::DESCRIPTOR.to_string()
    }

    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, flags: u32) -> StatusT {
        let oneway = flags & FLAG_ONEWAY != 0;
        if !(t::CHECK_PERMISSION..=t::CHECK_OP).contains(&code) {
            return rbbinder::status::UNKNOWN_TRANSACTION;
        }
        if !data.enforce_interface(t::DESCRIPTOR) {
            return rbaidl::rt::wrong_interface(reply, oneway);
        }
        finish(self.serve(code, data, reply), reply, oneway)
    }
}

impl PermissionCheckerFace {
    fn serve(&self, code: u32, data: &mut Parcel, reply: &mut Parcel) -> R<()> {
        let svc = &self.svc;
        match code {
            // int checkPermission(String permission, in AttributionSourceState attributionSource, @nullable String message,
            //     boolean forDataDelivery, boolean startDataDelivery, boolean fromDatasource, int attributedOp)
            t::CHECK_PERMISSION => {
                let permission = rd(data.read_string16())?.ok_or_else(|| Status::null_pointer("permission"))?;
                let st: AttributionSourceState = typed_nn(data, "attributionSource")?;
                let message = rd(data.read_string16())?;
                let for_data_delivery = rd(data.read_bool())?;
                let start_data_delivery = rd(data.read_bool())?;
                let from_datasource = rd(data.read_bool())?;
                let attributed_op = rd(data.read_i32())?;
                if start_data_delivery {
                    svc.link_chain_tokens(&st);
                }
                let src = svc.core_source(&st);
                let r = svc.with_rbperm(|rb| {
                    rb.permission_checker_check_permission(
                        &permission,
                        &src,
                        message.as_deref(),
                        for_data_delivery,
                        start_data_delivery,
                        from_datasource,
                        attributed_op,
                    )
                });
                reply.write_no_exception();
                reply.write_i32(r);
                Ok(())
            }
            // void finishDataDelivery(int op, in AttributionSourceState attributionSource, boolean fromDatasource)
            t::FINISH_DATA_DELIVERY => {
                let op = rd(data.read_i32())?;
                let st: AttributionSourceState = typed_nn(data, "attributionSource")?;
                let from_datasource = rd(data.read_bool())?;
                let src = svc.core_source(&st);
                svc.with_rbperm(|rb| rb.permission_checker_finish_data_delivery(op, &src, from_datasource));
                reply.write_no_exception();
                Ok(())
            }
            // int checkOp(int op, in AttributionSourceState attributionSource, String message, boolean forDataDelivery,
            //     boolean startDataDelivery)
            t::CHECK_OP => {
                let op = rd(data.read_i32())?;
                let st: AttributionSourceState = typed_nn(data, "attributionSource")?;
                let message = rd(data.read_string16())?;
                let for_data_delivery = rd(data.read_bool())?;
                let start_data_delivery = rd(data.read_bool())?;
                if start_data_delivery {
                    svc.link_chain_tokens(&st);
                }
                let src = svc.core_source(&st);
                let r = svc.with_rbperm(|rb| {
                    rb.permission_checker_check_op(op, &src, message.as_deref(), for_data_delivery, start_data_delivery)
                });
                reply.write_no_exception();
                reply.write_i32(r);
                Ok(())
            }
            _ => unreachable!(),
        }
    }
}

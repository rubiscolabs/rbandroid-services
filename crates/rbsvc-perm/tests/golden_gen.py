#!/usr/bin/env python3
"""Independent derivation of the request / reply / callback byte vectors of tests/wire_goldens.rs.

Re-implements, with plain struct packing, what the AIDL Java backend (generate_java_binder.cpp: Proxy writes
`writeInterfaceToken` + arguments, Stub writes `writeNoException` + result) and the framework `writeToParcel`s produce, using
the type encoders of ../rbabi-perm/tests/golden_gen.py. Run `python3 -I golden_gen.py > golden/vectors.rs`.
"""
import os, struct, sys, importlib.util

here = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location('g', os.path.join(here, '..', '..', 'rbabi-perm', 'tests', 'golden_gen.py'))
g = importlib.util.module_from_spec(spec)
spec.loader.exec_module(g)
i32, s16, s8, i64, boolean = g.i32, g.s16, g.s8, g.i64, g.boolean

def header(desc):   # Parcel.writeInterfaceToken: StrictMode policy (PENALTY_GATHER), work source -1, 'SYST', descriptor
    return i32(-2**31) + i32(-1) + i32(0x53595354) + s16(desc)

def ok(body=b''):   # Parcel.writeNoException
    return i32(0) + body

def typed(b): return i32(1) + b

AO = 'com.android.internal.app.IAppOpsService'
PM = 'android.permission.IPermissionManager'
CK = 'android.permission.IPermissionChecker'

V = {}
# ---- requests the hand-written clients write -----------------------------------------------------------------
V['REQ_NOTE_OPERATION'] = header(AO) + i32(26) + i32(10001) + s16('com.app1') + s16('tag') + boolean(True) + s16('msg') + boolean(False)
V['REQ_GET_OPS_FOR_PACKAGE'] = header(AO) + i32(10001) + s16('com.app1') + i32(2) + i32(26) + i32(27)
V['REQ_GET_OPS_FOR_PACKAGE_ALL'] = header(AO) + i32(10001) + s16('com.app1') + i32(-1)
src = g.attribution_source_state(-1, 10002, 0, 'com.app2', None, None, None, [
    g.attribution_source_state(-1, 10001, 0, 'com.app1', None, None, None, [])])
V['REQ_NOTE_PROXY_WITH_STATE'] = header(AO) + i32(26) + typed(src) + boolean(True) + s16('m') + boolean(False) + boolean(True)
V['REQ_CHECK_PERMISSION'] = header(CK) + s16('android.permission.CAMERA') + typed(src) + s16('m') + boolean(True) + boolean(False) + boolean(False) + i32(-1)
V['REQ_CHECK_OP'] = header(CK) + i32(26) + typed(src) + s16('m') + boolean(False) + boolean(True)
V['REQ_FINISH_DATA_DELIVERY'] = header(CK) + i32(26) + typed(src) + boolean(False)
perm = g.permission_info(g.package_item_info('p.PERM', 'p', 0x7f010001, 'L'), 0, 0, None, None, 0, 0, None, [], False, 0, [])
V['REQ_ADD_PERMISSION'] = header(PM) + typed(perm) + boolean(True)
V['REQ_GET_PERMISSION_INFO'] = header(PM) + s16('p.PERM') + s16('com.p') + i32(128)
V['REQ_NOTE_BATCH'] = header(AO) + g.noted_batch([((26, 10001, 'com.app1', None, 0, 'm', False, False), 2)])

# ---- callbacks the service sends ---------------------------------------------------------------------------------
V['CB_OP_CHANGED'] = header('com.android.internal.app.IAppOpsCallback') + i32(3) + i32(10001) + s16('com.app1') + s16('default:0')
V['CB_OP_CHANGED_NULL_PACKAGE'] = header('com.android.internal.app.IAppOpsCallback') + i32(3) + i32(10001) + s16(None) + s16('default:0')
V['CB_ACTIVE'] = header('com.android.internal.app.IAppOpsActiveCallback') + i32(27) + i32(10001) + s16('com.app1') + s16(None) + i32(0) + boolean(True) + i32(0) + i32(-1)
V['CB_STARTED'] = header('com.android.internal.app.IAppOpsStartedCallback') + i32(27) + i32(10001) + s16('com.app1') + s16('f') + i32(0) + i32(1) + i32(0) + i32(1) + i32(0) + i32(-1)
V['CB_NOTED'] = header('com.android.internal.app.IAppOpsNotedCallback') + i32(26) + i32(10001) + s16('com.app1') + s16(None) + i32(0) + i32(1) + i32(0)
V['CB_ASYNC'] = header('com.android.internal.app.IAppOpsAsyncNotedCallback') + typed(g.async_noted(26, 10001, 'f', 'stack', 1700000000000))
V['CB_PERMISSIONS_CHANGED'] = header('android.permission.IOnPermissionsChangeListener') + i32(10001) + s16('default:0')

# (PermissionInfo.FLAG_INSTALLED = 1 << 30 is set on the infos of installed packages: PermissionInfo.java:441)
# ---- replies the faces write ---------------------------------------------------------------------------------------
V['REP_NOTE_OPERATION'] = ok(typed(g.sync_noted(0, 26, None, 'com.app1')))
V['REP_NOTE_OPERATION_ERROR_TAG'] = ok(typed(g.sync_noted(1, 26, 'tag', 'com.app1')))
V['REP_CHECK_PERMISSION'] = ok(i32(2))
V['REP_FINISH'] = ok()
V['REP_GROUP_INFO'] = ok(typed(g.permission_group_info(g.package_item_info('android.permission-group.CAMERA', 'android'), 0, 0, 0, 0, 0, None, 0, 100)))
V['REP_PERMISSION_INFO'] = ok(typed(g.permission_info(g.package_item_info('android.permission.CAMERA', 'android'), 1, 1 << 30, 'android.permission-group.CAMERA', None, 0, 0, None, [], False, 0, [])))
V['REP_NULL_PERMISSION_INFO'] = ok(i32(0))
V['REP_NULL_PACKAGE_OPS'] = ok(i32(-1))
V['REP_NULL_SLICE'] = ok(i32(0))
V['REP_COLLECT_MESSAGE_NULL'] = ok(i32(0))
V['REP_SAMPLING'] = ok(typed(g.message_sampling(-1, 0, 1700000000000 + 3600000)))
V['REP_EXCEPTION_SECURITY'] = i32(-1) + s16('uid 10002 does not have android.permission.MANAGE_APPOPS.') + i32(0)

for k, v in V.items():
    print(f'pub const {k}: &str = "{v.hex()}";')

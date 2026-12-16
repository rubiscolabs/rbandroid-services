#!/usr/bin/env python3
"""Independent derivation of the golden byte vectors of tests/golden.rs.

Each function re-implements the Java `writeToParcel` named in its comment (android16-qpr2-release) with plain struct
packing, with no code shared with the Rust crate. Run `python3 -I golden_gen.py` to print the vectors as Rust
`const NAME: &str = "hex";` lines; the Rust test must match them byte for byte.
"""
import struct

def i32(v): return struct.pack('<i', v)
def i64(v): return struct.pack('<q', v)
def pad(b): return b + b'\0' * ((-len(b)) % 4)
def s16(s):                      # Parcel.writeString
    if s is None: return i32(-1)
    u = s.encode('utf-16-le')
    return i32(len(u) // 2) + pad(u + b'\0\0')
def s8(s):                       # Parcel.writeString8
    if s is None: return i32(-1)
    b = s.encode('utf-8')
    return i32(len(b)) + pad(b + b'\0')
def byte(v): return i32(v)       # Parcel.writeByte == writeInt
def boolean(v): return i32(1 if v else 0)
def cs(s): return i32(1) + s8(s)  # TextUtils.writeToParcel, non-Spanned
def string_array(v):
    if v is None: return i32(-1)
    return i32(len(v)) + b''.join(s16(x) for x in v)
def typed_obj(b): return i32(1) + b
def val_string(s): return i32(-1) if s is None else i32(0) + s16(s)
def val_parcelable(cls, body):   # Parcel.writeValue(Parcelable): VAL_PARCELABLE, length-prefixed
    inner = s16(cls) + body
    return i32(4) + i32(len(inner)) + inner

BUNDLE_MAGIC = 0x4C444E42

def bundle(entries):             # Parcel.writeBundle / BaseBundle.writeToParcelInner
    if not entries: return i32(0)
    m = i32(len(entries)) + b''.join(s16(k) + v for k, v in entries)
    return i32(len(m)) + i32(BUNDLE_MAGIC) + m + boolean(False)

def package_item_info(name, pkg, label_res=0, label=None, icon=0, logo=0, meta=None, banner=0, show_user_icon=-10000, archived=False):
    # PackageItemInfo.java:460
    return (s8(name) + s8(pkg) + i32(label_res) + cs(label) + i32(icon) + i32(logo)
            + (i32(-1) if meta is None else meta) + i32(banner) + i32(show_user_icon) + boolean(archived))

def permission_info(item, prot, flags, group, bg, desc_res, req_res, desc, certs, rp, rp_sdk, purposes):
    # PermissionInfo.java:765
    return (item + i32(prot) + i32(flags) + s8(group) + s8(bg) + i32(desc_res) + i32(req_res) + cs(desc)
            + (i32(-1) if certs is None else i32(len(certs)) + b''.join(s16(c) for c in certs))
            + boolean(rp) + i32(rp_sdk) + bundle(purposes))

def permission_group_info(item, desc_res, req_res, req_detail, bg_req, bg_req_detail, desc, flags, prio):
    # PermissionGroupInfo.java:192
    return (item + i32(desc_res) + i32(req_res) + i32(req_detail) + i32(bg_req) + i32(bg_req_detail)
            + cs(desc) + i32(flags) + i32(prio))

def split_permission(split, new, sdk):   # SplitPermissionInfoParcelable.java:161
    return s16(split) + i32(len(new)) + b''.join(s16(x) for x in new) + i32(sdk)

def permission_state(granted, flags): return boolean(granted) + i32(flags)   # PermissionManager.java:2183

def runtime_presentation(label, granted, standard):   # RuntimePermissionPresentationInfo.java:94
    return cs(label) + i32((1 if granted else 0) | (2 if standard else 0))

NULL_BINDER = struct.pack('<IIQQ', 0x73622a85, 0x17f, 0, 0) + i32(0)   # flat_binder_object (null) + stability word

def attribution_source_state(pid, uid, dev, pkg, tag, token, renounced, nxt):
    # AIDL Java backend for AttributionSourceState.aidl: size word counted from itself, fields in declaration order.
    body = (i32(pid) + i32(uid) + i32(dev) + s16(pkg) + s16(tag) + (NULL_BINDER if token is None else token)
            + string_array(renounced)
            + (i32(-1) if nxt is None else i32(len(nxt)) + b''.join(typed_obj(n) for n in nxt)))
    return i32(len(body) + 4) + body

def op_event_proxy_info(uid, pkg, tag, dev):   # AppOpsManager.java:3990
    flg = 0x8 | (0x2 if pkg is not None else 0) | (0x4 if tag is not None else 0)
    return byte(flg) + i32(uid) + (s16(pkg) if pkg is not None else b'') + (s16(tag) if tag is not None else b'') + s16(dev)

def note_op_event(t, dur, proxy):   # AppOpsManager.java:4177
    return byte(0x4 if proxy is not None else 0) + i64(t) + i64(dur) + (typed_obj(proxy) if proxy is not None else b'')

def sparse(events):   # LongSparseArrayParceling.parcel, AppOpsManager.java:4653
    if events is None: return i32(-1)
    return i32(len(events)) + b''.join(i64(k) + s16('android.app.AppOpsManager$NoteOpEvent') + v for k, v in sorted(events))

def attributed_op_entry(op, running, acc, rej):   # AppOpsManager.java:4764
    flg = (0x2 if running else 0) | (0x4 if acc is not None else 0) | (0x8 if rej is not None else 0)
    return byte(flg) + i32(op) + sparse(acc) + sparse(rej)

def op_entry(op, mode, attributed):   # AppOpsManager.java:5392 (Parcel.writeMap -> writeValue key, writeValue value)
    return i32(op) + i32(mode) + i32(len(attributed)) + b''.join(
        val_string(k) + val_parcelable('android.app.AppOpsManager$AttributedOpEntry', v) for k, v in attributed)

def package_ops(pkg, uid, entries):   # AppOpsManager.java:3819
    return s16(pkg) + i32(uid) + i32(len(entries)) + b''.join(entries)

def sync_noted(mode, op, tag, pkg):   # SyncNotedAppOp.java:208
    flg = (0x4 if tag is not None else 0) | (0x8 if pkg is not None else 0)
    return byte(flg) + i32(mode) + i32(op) + (s16(tag) if tag is not None else b'') + (s16(pkg) if pkg is not None else b'')

def async_noted(op, uid, tag, msg, t):   # AsyncNotedAppOp.java:218
    return byte(0x4 if tag is not None else 0) + i32(op) + i32(uid) + (s16(tag) if tag is not None else b'') + s16(msg) + i64(t)

def jhash(s):
    h = 0
    for u in struct.unpack('<%dH' % (len(s.encode('utf-16-le')) // 2), s.encode('utf-16-le')) if s else ():
        h = (h * 31 + u) & 0xffffffff
    return h - (1 << 32) if h >= 1 << 31 else h

def package_tags_list(pk):   # PackageTagsList.java:207: ArrayMap<String, ArraySet<String>> in hash order
    out = i32(len(pk))
    for name, tags in sorted(pk, key=lambda e: jhash(e[0])):
        out += s8(name) + i32(len(tags)) + b''.join(val_string(t) for t in sorted(tags, key=lambda t: jhash(t) if t else 0))
    return out

def message_sampling(op, dist, exp): return i32(op) + i32(dist) + i64(exp)   # MessageSamplingConfig.java:119

def runtime_message(uid, op, pkg, tag, msg, strat):   # RuntimeAppOpAccessMessage.java:160
    return byte(0x8 if tag is not None else 0) + i32(uid) + i32(op) + s16(pkg) + (s16(tag) if tag is not None else b'') + s16(msg) + i32(strat)

def noted_op(op, uid, pkg, tag, dev, msg, a, m):   # AppOpsManager.java:7828
    return i32(op) + i32(uid) + s16(pkg) + s16(tag) + i32(dev) + s16(msg) + boolean(a) + boolean(m)

def noted_batch(entries):   # Parcel.writeMap of Map<NotedOp, Integer> (AppOpsManager.java:9862)
    return i32(len(entries)) + b''.join(
        val_parcelable('android.app.AppOpsManager$NotedOp', noted_op(*k)) + i32(1) + i32(n) for k, n in entries)

vectors = {}
item = package_item_info('com.x.PERM', 'com.x', 0x7f010001, 'Perm')
vectors['PERMISSION_INFO'] = permission_info(item, 1, 4, 'android.permission-group.CAMERA', None, 0x7f010002, 0, None, ['AB', 'CD'], False, 0, [])
vectors['PERMISSION_INFO_PURPOSES'] = permission_info(
    package_item_info('p.Q', 'p', show_user_icon=-10000), 0x1002, 0, None, 'p.BG', 0, 7, 'desc', None, True, 36,
    [('pur', val_parcelable('android.content.pm.ValidPurposeInfo', s16('pur') + i32(34)))])
vectors['PERMISSION_GROUP_INFO'] = permission_group_info(
    package_item_info('android.permission-group.CAMERA', 'android', 0x1040001, None, 0x10800a1), 0x1040002, 0x1040003, 0x1040004, 0x1040005, 0x1040006, None, 1, 100)
vectors['SPLIT_PERMISSION'] = split_permission('android.permission.ACCESS_COARSE_LOCATION', ['android.permission.ACCESS_BACKGROUND_LOCATION'], 29)
vectors['PERMISSION_STATE'] = permission_state(True, 0x4010)
vectors['RUNTIME_PRESENTATION'] = runtime_presentation('Camera', True, False)
vectors['ATTRIBUTION_SIMPLE'] = attribution_source_state(-1, 10123, 0, 'com.x', None, None, None, [])
chain_tail = attribution_source_state(4242, 10200, 0, 'com.y', 'tag', None, ['android.permission.CAMERA'], [])
vectors['ATTRIBUTION_CHAIN'] = attribution_source_state(4141, 10123, 0, 'com.x', 'feat', None, None, [chain_tail])
vectors['ATTRIBUTION_NULL_NEXT'] = attribution_source_state(-1, -1, 0, None, None, None, None, None)
px = op_event_proxy_info(10200, 'com.y', None, 'default:0')
vectors['PROXY_INFO'] = px
vectors['NOTE_OP_EVENT'] = note_op_event(1700000000000, -1, px)
vectors['NOTE_OP_EVENT_PLAIN'] = note_op_event(5, 250, None)
acc = [(((200 << 31) | 1), note_op_event(1700000000000, -1, px)), (((600 << 31) | 1), note_op_event(5, 250, None))]
vectors['ATTRIBUTED_OP_ENTRY'] = attributed_op_entry(26, True, acc, [])
vectors['OP_ENTRY'] = op_entry(26, 0, [('feature', attributed_op_entry(26, False, None, None)), (None, attributed_op_entry(26, True, [], None))])
vectors['PACKAGE_OPS'] = package_ops('com.x', 10123, [op_entry(27, 3, [])])
vectors['SYNC_NOTED_FULL'] = sync_noted(0, 26, 'feat', 'com.x')
vectors['SYNC_NOTED_BARE'] = sync_noted(1, 0, None, None)
vectors['ASYNC_NOTED'] = async_noted(27, 10123, None, 'camera opened', 1700000000000)
vectors['PACKAGE_TAGS'] = package_tags_list([('com.b', ['t1', None]), ('com.a', [])])
vectors['SAMPLING'] = message_sampling(-1, 0, 3600000)
vectors['RUNTIME_MESSAGE'] = runtime_message(10123, 26, 'com.x', 'feat', 'stack', 2)

vectors['NOTED_BATCH'] = noted_batch([((26, 10123, 'com.x', None, 0, 'msg', True, False), 3), ((27, 10200, 'com.y', 'feat', 2, None, False, True), 1)])

if __name__ == '__main__':
    for k, v in vectors.items():
        print(f'pub const {k}: &str = "{v.hex()}";')

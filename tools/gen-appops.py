#!/usr/bin/env python3 -I
"""Generate crates/rbperm/src/ops_table.rs and crates/rbperm/src/aid_table.rs.

  python3 -I tools/gen-appops.py [--android-src android/src] [--out crates/rbperm/src]
                                 [--proto app_op_enums.proto]

Inputs (read-only AOSP checkout, Android 16 QPR2):
  frameworks_base/core/java/android/app/AppOpsManager.java   sAppOpInfos[], OPSTR_*, RUNTIME_PERMISSION_OPS,
                                                              APP_OP_PERMISSION_PACKAGE_OPS, APP_OP_PERMISSION_UID_OPS
  frameworks_base/core/java/android/os/UserManager.java      DISALLOW_* user restriction strings
  frameworks_base/core/res/AndroidManifest.xml               to resolve android.Manifest.permission.X constants
  system_core/libcutils/include/private/android_filesystem_config.h   AID_* names -> ids (SystemConfig uses them)

The op *code* of an app op is its index in sAppOpInfos[] (AppOpsManager's static initialiser throws unless
sAppOpInfos.length == _NUM_OP and every lookup is sAppOpInfos[op]).  The numeric OP_* constants themselves live in
frameworks/proto_logging/stats/enums/app_shared/app_op_enums.proto (not part of the sparse checkout); when --proto
is given the script cross-checks every index against it and fails on a mismatch.

Stdlib only; deterministic output.
"""
import argparse
import os
import re
import sys

# aconfig flags that gate part of the table in AppOpsManager.java. Values verified against the official Android 16.1
# image with `python3 -I tools/android/aconfig.py get android/rootfs <package.flag>`: ranging_permission_enabled,
# ui_rich_ongoing, recording_overlay, write_system_preference_permission_enabled = true;
# access_local_network_permission_enabled = false; android.xr.xr_manifest_entries is not in the image (= false).
# The production OnePlus build may differ: rbperm's `FeatureFlags` can override them at run time.
FLAGS = {
    "rangingPermissionEnabled": ("ranging_permission_enabled", True),
    "accessLocalNetworkPermissionEnabled": ("access_local_network_permission_enabled", False),
    "writeSystemPreferencePermissionEnabled": ("write_system_preference_permission_enabled", True),
    "xrManifestEntries": ("xr_manifest_entries", False),
    "uiRichOngoing": ("ui_rich_ongoing", True),
    "recordingOverlay": ("recording_overlay", True),
}

MODES = {"MODE_ALLOWED": 0, "MODE_IGNORED": 1, "MODE_ERRORED": 2, "MODE_DEFAULT": 3, "MODE_FOREGROUND": 4}


def die(msg):
    sys.stderr.write("gen-appops: " + msg + "\n")
    sys.exit(1)


def balanced(s, i):
    """s[i] == '(' ; return index just after the matching ')'."""
    depth = 0
    j = i
    in_str = False
    while j < len(s):
        c = s[j]
        if in_str:
            if c == "\\":
                j += 1
            elif c == '"':
                in_str = False
        elif c == '"':
            in_str = True
        elif c == "(":
            depth += 1
        elif c == ")":
            depth -= 1
            if depth == 0:
                return j + 1
        j += 1
    die("unbalanced parenthesis")


def split_top(s, sep=","):
    out, depth, cur, in_str = [], 0, [], False
    i = 0
    while i < len(s):
        c = s[i]
        if in_str:
            cur.append(c)
            if c == "\\":
                i += 1
                cur.append(s[i])
            elif c == '"':
                in_str = False
        elif c == '"':
            in_str = True
            cur.append(c)
        elif c in "([{":
            depth += 1
            cur.append(c)
        elif c in ")]}":
            depth -= 1
            cur.append(c)
        elif c == sep and depth == 0:
            out.append("".join(cur).strip())
            cur = []
        else:
            cur.append(c)
        i += 1
    tail = "".join(cur).strip()
    if tail:
        out.append(tail)
    return out


def strip_comments(s):
    s = re.sub(r"/\*.*?\*/", "", s, flags=re.S)
    return re.sub(r"(?m)//.*$", "", s)


def rs_str(v):
    return "None" if v is None else 'Some("%s")' % v.replace("\\", "\\\\").replace('"', '\\"')


def main():
    ap = argparse.ArgumentParser()
    here = os.path.dirname(os.path.abspath(__file__))
    root = os.path.dirname(here)
    ap.add_argument("--android-src", default=os.path.join(root, "android", "src"))
    ap.add_argument("--out", default=os.path.join(root, "crates", "rbperm", "src"))
    ap.add_argument("--proto", default=None)
    a = ap.parse_args()

    fb = os.path.join(a.android_src, "frameworks_base")
    java = open(os.path.join(fb, "core/java/android/app/AppOpsManager.java"), encoding="utf-8").read()
    usermgr = open(os.path.join(fb, "core/java/android/os/UserManager.java"), encoding="utf-8").read()
    manifest = open(os.path.join(fb, "core/res/AndroidManifest.xml"), encoding="utf-8").read()
    jc = strip_comments(java)

    # --- constants --------------------------------------------------------------------------------
    opstr = dict(re.findall(r'String\s+(OPSTR_\w+)\s*=\s*"([^"]*)"', jc))
    disallow = dict(re.findall(r'String\s+(DISALLOW_\w+)\s*=\s*"([^"]*)"', strip_comments(usermgr)))
    declared = set(re.findall(r'<permission\s+android:name="([^"]+)"', manifest))
    op_to_proto = dict(re.findall(r"int\s+(OP_\w+)\s*=\s*AppOpEnums\.(APP_OP_\w+)\s*;", jc))
    num_op = int(re.search(r"_NUM_OP\s*=\s*(\d+)\s*;", jc).group(1))

    def manifest_perm(const):
        full = "android.permission." + const
        if full in declared:
            return full
        cands = [p for p in declared if p.endswith("." + const)]
        if len(cands) == 1:
            return cands[0]
        if const in ("RANGING", "WRITE_SYSTEM_PREFERENCES", "ACCESS_LOCAL_NETWORK", "POST_PROMOTED_NOTIFICATIONS",
                     "SYSTEM_APPLICATION_OVERLAY") or const.split("_")[0] in ("EYE", "FACE", "HAND", "HEAD", "SCENE"):
            return full  # flag-gated: not necessarily present in core/res/AndroidManifest.xml
        die("cannot resolve Manifest.permission.%s (candidates %r)" % (const, cands))

    def perm_expr(expr):
        """-> (permission or None, flag-name or None)"""
        expr = " ".join(expr.split())
        m = re.match(r"^(?:[\w.]*\.)?(\w+)\(\)\s*\?\s*(.*?)\s*:\s*null$", expr)
        flag = None
        if m:
            if m.group(1) not in FLAGS:
                die("unknown flag %s" % m.group(1))
            flag = FLAGS[m.group(1)][0]
            expr = m.group(2)
        m = re.match(r"^(?:android\.)?Manifest\.permission\.(\w+)$", expr)
        if m:
            return manifest_perm(m.group(1)), flag
        m = re.match(r"^HealthPermissions\.(\w+)$", expr)
        if m:
            return "android.permission.health." + m.group(1), flag
        die("unhandled permission expression %r" % expr)

    # --- sAppOpInfos --------------------------------------------------------------------------------
    start = jc.index("static final AppOpInfo[] sAppOpInfos")
    end = jc.index("\n    };", start)
    table = jc[start:end]
    entries = []
    pos = 0
    while True:
        k = table.find("new AppOpInfo.Builder(", pos)
        if k < 0:
            break
        p = k + len("new AppOpInfo.Builder")
        q = balanced(table, p)
        bargs = split_top(table[p + 1:q - 1])
        if len(bargs) != 3:
            die("Builder args %r" % bargs)
        op_const, opstr_const, simple = bargs[0], bargs[1], bargs[2].strip('"')
        # one slot of the table is `new AppOpInfo.Builder(OP_NONE, "", "")`: a retired op code kept as a hole.
        e = dict(op_const=op_const, name=(opstr[opstr_const] if opstr_const != '""' else ""), simple=simple,
                 switch=None, permission=None,
                 flag=None, restriction=None, bypass=None, mode="MODE_DEFAULT", disable_reset=False,
                 restrict_read=False, force_collect=False)
        pos = q
        while True:
            m = re.compile(r"\s*\.(\w+)\(").match(table, pos)
            if not m:
                die("unexpected text after builder %s: %r" % (op_const, table[pos:pos + 60]))
            meth = m.group(1)
            q2 = balanced(table, m.end() - 1)
            arg = " ".join(table[m.end():q2 - 1].split())
            pos = q2
            if meth == "build":
                break
            if meth == "setSwitchCode":
                e["switch"] = arg
            elif meth == "setPermission":
                e["permission"], e["flag"] = perm_expr(arg)
            elif meth == "setRestriction":
                e["restriction"] = disallow[arg.split(".")[-1]]
            elif meth == "setAllowSystemRestrictionBypass":
                m2 = re.match(r"new RestrictionBypass\((\w+),\s*(\w+),\s*(\w+)\)", arg)
                e["bypass"] = tuple(x == "true" for x in m2.groups())
            elif meth == "setDefaultMode":
                if arg == "getSystemAlertWindowDefault()":
                    # AppOpsManager.getSystemAlertWindowDefault(): MODE_IGNORED only on low-RAM non-leanback devices
                    e["mode"] = "MODE_DEFAULT"
                else:
                    e["mode"] = arg.split(".")[-1]
            elif meth == "setDisableReset":
                e["disable_reset"] = arg == "true"
            elif meth == "setRestrictRead":
                e["restrict_read"] = arg == "true"
            elif meth == "setForceCollectNotes":
                e["force_collect"] = arg == "true"
            else:
                die("unknown builder method " + meth)
        entries.append(e)
    if len(entries) != num_op:
        die("%d entries, _NUM_OP=%d" % (len(entries), num_op))
    code_of = {e["op_const"]: i for i, e in enumerate(entries) if e["op_const"] != "OP_NONE"}
    code_of["OP_NONE"] = -1

    if a.proto:
        proto = dict((n, int(v)) for n, v in re.findall(r"(APP_OP_\w+)\s*=\s*(-?\d+)\s*(?:\[[^\]]*\])?\s*;", open(a.proto).read()))
        for c, i in code_of.items():
            if c == "OP_NONE":
                continue
            if proto[op_to_proto[c]] != i:
                die("%s: index %d != proto %d" % (c, i, proto[op_to_proto[c]]))
        sys.stderr.write("gen-appops: %d op codes cross-checked against %s\n" % (len(code_of), a.proto))

    # --- permission op lists -------------------------------------------------------------------------
    def op_list(name):
        m = re.search(r"int\[\]\s+%s\s*=\s*\{(.*?)\n    \};" % name, jc, re.S)
        res = []
        for item in split_top(m.group(1)):
            item = " ".join(item.split())
            fm = re.match(r"^(?:[\w.]*\.)?(\w+)\(\)\s*\?\s*(OP_\w+)\s*:\s*OP_NONE$", item)
            if fm:
                res.append((code_of[fm.group(2)], FLAGS[fm.group(1)][0]))
            else:
                res.append((code_of[item], None))
        return res

    kinds = {}
    for lst, kind in (("RUNTIME_PERMISSION_OPS", "Runtime"), ("APP_OP_PERMISSION_PACKAGE_OPS", "AppOpPackage"),
                      ("APP_OP_PERMISSION_UID_OPS", "AppOpUid")):
        for code, flag in op_list(lst):
            kinds[code] = (kind, flag)

    # --- emit ops_table.rs ---------------------------------------------------------------------------
    o = []
    o.append("// @generated by tools/gen-appops.py from AppOpsManager.java (android16-qpr2-release). DO NOT EDIT.")
    o.append("// Regenerate: python3 -I tools/gen-appops.py [--proto app_op_enums.proto]")
    o.append("")
    o.append("use crate::appops::{OpInfo, OpPermKind, RestrictionBypass};")
    o.append("")
    o.append("/// `AppOpsManager._NUM_OP`.")
    o.append("pub const NUM_OP: usize = %d;" % num_op)
    o.append("")
    o.append("/// aconfig flags referenced by the table, with the state assumed by default (see `FeatureFlags`).")
    o.append("pub const FLAG_DEFAULTS: [(&str, bool); %d] = [" % len(FLAGS))
    for _, (n, d) in sorted(FLAGS.items(), key=lambda kv: kv[1][0]):
        o.append('    ("%s", %s),' % (n, "true" if d else "false"))
    o.append("];")
    o.append("")
    o.append("/// Named op codes (`AppOpsManager.OP_*`), index into [`OPS`].")
    for i, e in enumerate(entries):
        if e["op_const"] != "OP_NONE":
            o.append("pub const %s: i32 = %d;" % (e["op_const"], i))
    o.append("pub const OP_NONE: i32 = -1;")
    o.append("")
    o.append("/// `AppOpsManager.sAppOpInfos`, indexed by op code.")
    o.append("pub static OPS: [OpInfo; NUM_OP] = [")
    for i, e in enumerate(entries):
        sw = i if e["switch"] is None else code_of[e["switch"]]
        byp = "None"
        if e["bypass"]:
            byp = "Some(RestrictionBypass { is_system_uid: %s, is_privileged: %s, is_record_audio_restriction_except: %s })" % tuple(
                "true" if x else "false" for x in e["bypass"])
        kind, kflag = kinds.get(i, ("None", None))
        o.append("    OpInfo {")
        o.append("        code: %d, switch_code: %d, name: \"%s\", simple_name: \"%s\"," % (i, sw, e["name"], e["simple"]))
        o.append("        permission: %s, permission_flag: %s," % (rs_str(e["permission"]), rs_str(e["flag"])))
        o.append("        restriction: %s, bypass: %s," % (rs_str(e["restriction"]), byp))
        o.append("        default_mode: %d, disable_reset: %s, restrict_read: %s, force_collect_notes: %s,"
                 % (MODES[e["mode"]], str(e["disable_reset"]).lower(), str(e["restrict_read"]).lower(),
                    str(e["force_collect"]).lower()))
        o.append("        perm_kind: OpPermKind::%s, perm_kind_flag: %s," % (kind, rs_str(kflag)))
        o.append("    },")
    o.append("];")
    o.append("")
    with open(os.path.join(a.out, "ops_table.rs"), "w") as f:
        f.write("\n".join(o))

    # --- emit aid_table.rs ---------------------------------------------------------------------------
    hdr = open(os.path.join(a.android_src, "system_core/libcutils/include/private/android_filesystem_config.h")).read()
    hdr = strip_comments(hdr)
    defs = {}
    for m in re.finditer(r"(?m)^#define\s+(AID_\w+)\s+(.+?)\s*$", hdr):
        defs[m.group(1)] = m.group(2).strip()

    def ev(expr, seen=()):
        expr = expr.strip()
        expr = re.sub(r"\s*/\*.*", "", expr).strip()
        while expr.startswith("(") and expr.endswith(")") and balanced(expr, 0) == len(expr):
            expr = expr[1:-1].strip()
        if re.fullmatch(r"-?\d+", expr):
            return int(expr)
        m = re.fullmatch(r"(AID_\w+)\s*\+\s*(\d+)", expr)
        if m:
            return ev(defs[m.group(1)]) + int(m.group(2))
        if re.fullmatch(r"AID_\w+", expr):
            return ev(defs[expr])
        return None

    names = {}
    for k, v in sorted(defs.items()):
        if k in ("AID_USER", "AID_USER_OFFSET", "AID_APP", "AID_ISOLATED_START", "AID_ISOLATED_END",
                 "AID_SHARED_GID_START", "AID_SHARED_GID_END", "AID_CACHE_GID_START", "AID_CACHE_GID_END",
                 "AID_EXT_GID_START", "AID_EXT_GID_END", "AID_EXT_CACHE_GID_START", "AID_EXT_CACHE_GID_END",
                 "AID_APP_START", "AID_APP_END", "AID_SDK_SANDBOX_PROCESS_START", "AID_SDK_SANDBOX_PROCESS_END",
                 "AID_OVERFLOWUID", "AID_ROOT_ALIAS"):
            continue
        val = ev(v)
        if val is None:
            continue
        names[k[4:].lower()] = val
    # android_ids[] in the header maps the name used in the XML files (e.g. "sdcard_rw", "inet") to the id; names are
    # AID_<NAME> lower-cased except a few that differ: take the explicit table when it exists.
    ids_tbl = re.search(r"android_ids\[\]\s*=\s*\{(.*?)\n\};", hdr, re.S)
    if ids_tbl:
        for nm, aid in re.findall(r'\{\s*"([^"]+)"\s*,\s*(AID_\w+)\s*,?\s*\}', ids_tbl.group(1)):
            val = ev(aid)
            if val is not None:
                names[nm] = val
    o = ["// @generated by tools/gen-appops.py from system/core android_filesystem_config.h. DO NOT EDIT.", "",
         "/// `android_name_to_id`: Process.getUidForName / Process.getGidForName name table (sorted by name).",
         "pub static AID_NAMES: [(&str, i32); %d] = [" % len(names)]
    for n in sorted(names):
        o.append('    ("%s", %d),' % (n, names[n]))
    o.append("];")
    o.append("")
    with open(os.path.join(a.out, "aid_table.rs"), "w") as f:
        f.write("\n".join(o))
    sys.stderr.write("gen-appops: wrote %d ops, %d aid names\n" % (num_op, len(names)))


if __name__ == "__main__":
    main()

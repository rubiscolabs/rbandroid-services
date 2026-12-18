#!/usr/bin/env python3
"""Generates crates/rbwayland/src/proto.rs from the Wayland protocol XMLs.

    python3 -I crates/rbwayland/gen/gen_proto.py            # rewrite src/proto.rs
    python3 -I crates/rbwayland/gen/gen_proto.py --check    # fail if src/proto.rs is stale

The output is deterministic (interfaces in the order of WANTED, messages in XML order). The header
records the SHA-256 of every XML used; `--check` prints SKIP (exit 0) when the installed XMLs differ
from those hashes, because then a diff proves nothing about the generator.
"""
import hashlib
import os
import re
import sys
import xml.etree.ElementTree as ET

HERE = os.path.dirname(os.path.abspath(__file__))
OUT = os.path.join(HERE, "..", "src", "proto.rs")
WP = "/usr/share/wayland-protocols"
WANTED = [
    ("/usr/share/wayland/wayland.xml", ["wl_display", "wl_registry", "wl_callback", "wl_compositor", "wl_shm_pool", "wl_shm",
        "wl_buffer", "wl_surface", "wl_region", "wl_subcompositor", "wl_subsurface", "wl_output",
        "wl_seat", "wl_pointer", "wl_keyboard", "wl_touch",
        "wl_data_offer", "wl_data_source", "wl_data_device", "wl_data_device_manager"]),
    (WP + "/stable/xdg-shell/xdg-shell.xml", ["xdg_wm_base", "xdg_surface", "xdg_toplevel"]),
    (WP + "/stable/viewporter/viewporter.xml", ["wp_viewporter", "wp_viewport"]),
    (WP + "/stable/presentation-time/presentation-time.xml", ["wp_presentation", "wp_presentation_feedback"]),
    (WP + "/stable/linux-dmabuf/linux-dmabuf-v1.xml", ["zwp_linux_dmabuf_v1", "zwp_linux_buffer_params_v1", "zwp_linux_dmabuf_feedback_v1"]),
    (WP + "/staging/fractional-scale/fractional-scale-v1.xml", ["wp_fractional_scale_manager_v1", "wp_fractional_scale_v1"]),
    (WP + "/unstable/idle-inhibit/idle-inhibit-unstable-v1.xml", ["zwp_idle_inhibit_manager_v1", "zwp_idle_inhibitor_v1"]),
    (WP + "/staging/alpha-modifier/alpha-modifier-v1.xml", ["wp_alpha_modifier_v1", "wp_alpha_modifier_surface_v1"]),
    (WP + "/unstable/text-input/text-input-unstable-v3.xml", ["zwp_text_input_manager_v3", "zwp_text_input_v3"]),
    (os.path.join(HERE, "extra", "wlr-virtual-pointer-unstable-v1.xml"), ["zwlr_virtual_pointer_manager_v1", "zwlr_virtual_pointer_v1"]),
    (os.path.join(HERE, "extra", "virtual-keyboard-unstable-v1.xml"), ["zwp_virtual_keyboard_manager_v1", "zwp_virtual_keyboard_v1"]),
    (WP + "/unstable/xdg-decoration/xdg-decoration-unstable-v1.xml", ["zxdg_decoration_manager_v1", "zxdg_toplevel_decoration_v1"]),
    (WP + "/staging/cursor-shape/cursor-shape-v1.xml", ["wp_cursor_shape_manager_v1", "wp_cursor_shape_device_v1"]),
    (WP + "/staging/xdg-toplevel-icon/xdg-toplevel-icon-v1.xml", ["xdg_toplevel_icon_manager_v1", "xdg_toplevel_icon_v1"]),
    # clipboard and drag and drop (docs/core/desktop-bridges.md): the data-control protocols need no keyboard focus
    (WP + "/staging/ext-data-control/ext-data-control-v1.xml", ["ext_data_control_manager_v1", "ext_data_control_device_v1", "ext_data_control_source_v1", "ext_data_control_offer_v1"]),
    (os.path.join(HERE, "extra", "wlr-data-control-unstable-v1.xml"), ["zwlr_data_control_manager_v1", "zwlr_data_control_device_v1", "zwlr_data_control_source_v1", "zwlr_data_control_offer_v1"]),
    (WP + "/unstable/primary-selection/primary-selection-unstable-v1.xml", ["zwp_primary_selection_device_manager_v1", "zwp_primary_selection_device_v1", "zwp_primary_selection_source_v1", "zwp_primary_selection_offer_v1"]),
    # picture-in-picture on wlroots compositors (sway, Hyprland, river...) and KWin: an overlay layer surface in a corner (docs/core/rbshell.md "Picture-in-picture")
    (os.path.join(HERE, "extra", "wlr-layer-shell-unstable-v1.xml"), ["zwlr_layer_shell_v1", "zwlr_layer_surface_v1"]),
    # pointer capture (docs/core/rbwayland.md "Pointer capture"): lock the pointer to a window, raw relative motion
    (WP + "/unstable/pointer-constraints/pointer-constraints-unstable-v1.xml", ["zwp_pointer_constraints_v1", "zwp_locked_pointer_v1", "zwp_confined_pointer_v1"]),
    (WP + "/unstable/relative-pointer/relative-pointer-unstable-v1.xml", ["zwp_relative_pointer_manager_v1", "zwp_relative_pointer_v1"]),
]


def argkind(a):
    t = a.get("type")
    null = a.get("allow-null") == "true"
    iface = a.get("interface")
    if t == "int":
        return "Arg::Int"
    if t == "uint":
        return "Arg::Uint"
    if t == "fixed":
        return "Arg::Fixed"
    if t == "string":
        return "Arg::StrNull" if null else "Arg::Str"
    if t == "array":
        return "Arg::Array"
    if t == "fd":
        return "Arg::Fd"
    if t == "object":
        return 'Arg::ObjectNull(%s)' % rs_opt(iface) if null else 'Arg::Object(%s)' % rs_opt(iface)
    if t == "new_id":
        return 'Arg::NewId(%s)' % rs_opt(iface)
    raise SystemExit("unknown arg type " + str(t))


def rs_opt(s):
    return "None" if s is None else 'Some("%s")' % s


def const_name(s):
    return re.sub(r"[^A-Za-z0-9]", "_", s).upper()


def gen():
    out = []
    hashes = []
    ifaces = []
    for path, names in WANTED:
        data = open(path, "rb").read()
        hashes.append((os.path.relpath(path, "/usr/share") if path.startswith("/usr/share") else os.path.relpath(path, HERE), hashlib.sha256(data).hexdigest()))
        root = ET.fromstring(data)
        by_name = {i.get("name"): i for i in root.findall("interface")}
        for n in names:
            if n not in by_name:
                raise SystemExit("%s: no interface %s" % (path, n))
            ifaces.append(by_name[n])
    out.append("// @generated by crates/rbwayland/gen/gen_proto.py: DO NOT EDIT (run the script instead).")
    for p, h in hashes:
        out.append("// source %s sha256 %s" % (p, h))
    out.append("//! Wayland interface tables: opcodes, argument signatures and enum values of every interface rbwayland speaks.")
    out.append("//!")
    out.append("//! Generated from the protocol XMLs (see the header). `req::*` are request opcodes, `ev::*` event opcodes,")
    out.append("//! the other submodules are the XML enums. Both the client and the test compositor decode with these tables.")
    out.append("")
    out.append("#![allow(dead_code)]")
    out.append("")
    out.append("/// One argument of a message, as on the wire. `Object(Some(i))` names the interface the XML says.")
    out.append("#[derive(Clone, Copy, Debug, PartialEq, Eq)]")
    out.append("pub enum Arg {")
    out.append("    Int,")
    out.append("    Uint,")
    out.append("    Fixed,")
    out.append("    Str,")
    out.append("    StrNull,")
    out.append("    Array,")
    out.append("    Fd,")
    out.append("    Object(Option<&'static str>),")
    out.append("    ObjectNull(Option<&'static str>),")
    out.append("    /// `new_id`; `NewId(None)` is the untyped form of `wl_registry.bind` (string, version, id).")
    out.append("    NewId(Option<&'static str>),")
    out.append("}")
    out.append("")
    out.append("#[derive(Debug)]")
    out.append("pub struct MsgDesc {")
    out.append("    pub name: &'static str,")
    out.append("    pub args: &'static [Arg],")
    out.append("    pub destructor: bool,")
    out.append("    /// Interface version that introduced the message.")
    out.append("    pub since: u32,")
    out.append("}")
    out.append("")
    out.append("#[derive(Debug)]")
    out.append("pub struct Interface {")
    out.append("    pub name: &'static str,")
    out.append("    pub version: u32,")
    out.append("    pub requests: &'static [MsgDesc],")
    out.append("    pub events: &'static [MsgDesc],")
    out.append("}")
    out.append("")
    for i in ifaces:
        name = i.get("name")
        out.append("pub mod %s {" % name)
        out.append("    use super::*;")
        out.append('    pub const NAME: &str = "%s";' % name)
        out.append("    pub const VERSION: u32 = %s;" % i.get("version"))
        for kind, mod in (("request", "req"), ("event", "ev")):
            out.append("    pub mod %s {" % mod)
            for n, m in enumerate(i.findall(kind)):
                out.append("        pub const %s: u16 = %d;" % (const_name(m.get("name")), n))
            out.append("    }")
        for e in i.findall("enum"):
            out.append("    pub mod %s {" % e.get("name"))
            for en in e.findall("entry"):
                nm = const_name(en.get("name"))
                if nm[0].isdigit():
                    nm = "V" + nm
                out.append("        pub const %s: u32 = %s;" % (nm, en.get("value")))
            out.append("    }")
        for kind, field in (("request", "REQUESTS"), ("event", "EVENTS")):
            out.append("    pub static %s: &[MsgDesc] = &[" % field)
            for m in i.findall(kind):
                args = ", ".join(argkind(a) for a in m.findall("arg"))
                out.append('        MsgDesc { name: "%s", args: &[%s], destructor: %s, since: %s },' % (
                    m.get("name"), args, "true" if m.get("type") == "destructor" else "false", m.get("since", "1")))
            out.append("    ];")
        out.append("    pub static INTERFACE: Interface = Interface { name: NAME, version: VERSION, requests: REQUESTS, events: EVENTS };")
        out.append("}")
        out.append("")
    out.append("/// Every interface above, by name.")
    out.append("pub fn interface_by_name(name: &str) -> Option<&'static Interface> {")
    out.append("    Some(match name {")
    for i in ifaces:
        out.append('        "%s" => &%s::INTERFACE,' % (i.get("name"), i.get("name")))
    out.append("        _ => return None,")
    out.append("    })")
    out.append("}")
    out.append("")
    out.append("pub static ALL: &[&Interface] = &[")
    for i in ifaces:
        out.append("    &%s::INTERFACE," % i.get("name"))
    out.append("];")
    out.append("")
    return "\n".join(out), hashes


def main():
    text, hashes = gen()
    if "--check" in sys.argv:
        cur = open(OUT).read() if os.path.exists(OUT) else ""
        if cur != text:
            recorded = re.findall(r"// source (\S+) sha256 (\w+)", cur)
            if recorded != hashes:
                print("SKIP: the installed protocol XMLs differ from the ones proto.rs was generated from")
                return 0
            print("proto.rs is stale: run python3 -I crates/rbwayland/gen/gen_proto.py")
            return 1
        print("proto.rs is up to date")
        return 0
    with open(OUT, "w") as f:
        f.write(text)
    print("wrote", OUT, len(text.splitlines()), "lines")
    return 0


if __name__ == "__main__":
    sys.exit(main())

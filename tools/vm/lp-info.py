#!/usr/bin/env python3
"""lp-info.py IMG: list the GPT partitions of a disk image and, for an Android "super"
partition, its dynamic-partition (LP) logical partitions, with ready-to-paste
`--mount` specs for run.sh. Read-only; stdlib only.

  tools/vm/lp-info.py ~/Android/Sdk/system-images/android-36.1/google_apis_playstore/x86_64/system.img
"""
import struct
import sys


def sniff(f, off):
    def rd(o, n):
        f.seek(off + o)
        return f.read(n)
    if rd(1080, 2) == b"\x53\xef":
        return "ext4"
    if rd(1024, 4) == b"\xe2\xe1\xf5\xe0":
        return "erofs"
    if rd(0, 4) == b"hsqs":
        return "squashfs"
    if rd(1024, 4) == struct.pack("<I", 0xF2F52010):
        return "f2fs"
    return "?"


def main(path, idx=1):
    f = open(path, "rb")
    f.seek(512)
    h = f.read(512)
    if h[:8] != b"EFI PART":
        print(f"{path}: no GPT; filesystem at 0: {sniff(f, 0)}")
        return
    lba, cnt, sz = struct.unpack("<QII", h[72:88])
    for i in range(cnt):
        f.seek(lba * 512 + i * sz)
        e = f.read(sz)
        if e[:16] == bytes(16):
            continue
        first, last = struct.unpack("<QQ", e[32:48])
        name = e[56:128].decode("utf-16le").strip("\0")
        size = (last - first + 1) * 512
        fs = sniff(f, first * 512)
        print(f"disk{idx}/{i+1}  {name:10s} start={first*512} size={size} fs={fs}")
        if fs == "?" and name.startswith("super"):
            lp(f, first * 512, idx, i + 1)


def lp(f, base, idx, part):
    f.seek(base + 4096)
    if f.read(4) != b"gDla":
        return
    f.seek(base + 12288)
    m = f.read(1 << 16)
    magic, _maj, _min, hsz = struct.unpack("<IHHI", m[:12])
    if magic != 0x414C5030:
        return
    off = 12 + 32 + 4 + 32
    tabs = [struct.unpack("<III", m[off + 12 * i:off + 12 * i + 12]) for i in range(4)]
    tb = m[hsz:]
    (po, pn, pe), (eo, en, ee), _, _ = tabs
    ex = []
    for i in range(en):
        e = tb[eo + i * ee:eo + (i + 1) * ee]
        ns, tt, td = struct.unpack("<QIQ", e[:20])
        ex.append((ns, tt, td))
    for i in range(pn):
        p = tb[po + i * pe:po + (i + 1) * pe]
        name = p[:36].split(b"\0")[0].decode()
        _attrs, fe, ne, _gi = struct.unpack("<IIII", p[36:52])
        if ne != 1 or ex[fe][1] != 0:
            print(f"    {name}: {ne} extents (not a single linear extent, use device-mapper)")
            continue
        ns, _, td = ex[fe]
        fs = sniff(f, base + td * 512)
        print(f"    lp:{name:12s} offset={td*512} size={ns*512} fs={fs}"
              f"   --mount 'disk{idx}/{part}@{td*512}+{ns*512}:/mnt/{name}:{fs}:ro'")


if __name__ == "__main__":
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    for n, p in enumerate(sys.argv[1:], 1):
        main(p, n)

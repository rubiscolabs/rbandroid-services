#!/usr/bin/env python3
"""Fetch single files out of the (23 GB) CTS zip with HTTP range requests; nothing else is downloaded.
   cts-fetch.py list [GLOB]                  list entries of the zip (cached central directory)
   cts-fetch.py get GLOB... [--out DIR]      download the matching entries into DIR (default android/work/oracle/cts/files)
Environment: ORACLE_CTS_URL (default Android 16.1 r5 x86 build, the one matching the 36.1 emulator image)."""
import os as _os
_os.environ["TMPDIR"] = _os.path.normpath(_os.path.join(_os.path.dirname(_os.path.abspath(__file__)), "../../.work/tmp")); _os.makedirs(_os.environ["TMPDIR"], exist_ok=True)
import fnmatch, os, struct, sys, urllib.request, zlib, json, hashlib
root = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), '../..'))
URL = os.environ.get('ORACLE_CTS_URL', 'https://dl.google.com/dl/android/cts/android-cts-16.1_r5-linux_x86-x86.zip')
WORK = os.path.join(root, 'android/work/oracle/cts')
os.makedirs(WORK, exist_ok=True)

def rng(a, b):
    req = urllib.request.Request(URL, headers={'Range': 'bytes=%d-%d' % (a, b)})
    with urllib.request.urlopen(req, timeout=120) as r:
        return r.read()

def size():
    req = urllib.request.Request(URL, method='HEAD')
    with urllib.request.urlopen(req, timeout=60) as r:
        return int(r.headers['Content-Length'])

def central():
    cache = os.path.join(WORK, 'central.json')
    if os.path.exists(cache):
        return json.load(open(cache))
    n = size()
    tail = rng(n - 200000, n - 1)
    e = tail.rfind(b'PK\x05\x06')
    _, _, _, _, nent, cdsize, cdoff, _ = struct.unpack('<IHHHHIIH', tail[e:e + 22])
    z64 = tail.rfind(b'PK\x06\x07', 0, e)
    if z64 >= 0 and (nent == 0xffff or cdoff == 0xffffffff):
        _, _, off64, _ = struct.unpack('<IIQI', tail[z64:z64 + 20])
        rec = rng(off64, off64 + 55)
        _, _, _, _, _, _, nent, _, cdsize, cdoff = struct.unpack('<IQHHIIQQQQ', rec[:56])
    cd = rng(cdoff, cdoff + cdsize - 1)
    ents, p = [], 0
    while p < len(cd) and cd[p:p + 4] == b'PK\x01\x02':
        (_, _, _, flag, meth, _, _, crc, csz, usz, nl, el, cl, _, _, _, lho) = struct.unpack('<IHHHHHHIIIHHHHHII', cd[p:p + 46])
        name = cd[p + 46:p + 46 + nl].decode('utf8', 'replace')
        ex = cd[p + 46 + nl:p + 46 + nl + el]
        q = 0
        while q + 4 <= len(ex):
            tid, ts = struct.unpack('<HH', ex[q:q + 4])
            if tid == 1:
                f = ex[q + 4:q + 4 + ts]; k = 0
                if usz == 0xffffffff: usz = struct.unpack('<Q', f[k:k + 8])[0]; k += 8
                if csz == 0xffffffff: csz = struct.unpack('<Q', f[k:k + 8])[0]; k += 8
                if lho == 0xffffffff: lho = struct.unpack('<Q', f[k:k + 8])[0]; k += 8
            q += 4 + ts
        ents.append([name, meth, csz, usz, lho])
        p += 46 + nl + el + cl
    json.dump(ents, open(cache, 'w'))
    return ents

def get(ent, out):
    name, meth, csz, usz, lho = ent
    hdr = rng(lho, lho + 29)
    nl, el = struct.unpack('<HH', hdr[26:30])
    data = rng(lho + 30 + nl + el, lho + 30 + nl + el + csz - 1) if csz else b''
    if meth == 8: data = zlib.decompress(data, -15)
    assert len(data) == usz, (name, len(data), usz)
    dst = os.path.join(out, name)
    os.makedirs(os.path.dirname(dst), exist_ok=True)
    open(dst, 'wb').write(data)
    return dst

if __name__ == '__main__':
    cmd = sys.argv[1]
    ents = central()
    if cmd == 'list':
        g = sys.argv[2] if len(sys.argv) > 2 else '*'
        for e in ents:
            if fnmatch.fnmatch(e[0], g): print('%10d %s' % (e[3], e[0]))
    elif cmd == 'get':
        out = os.path.join(WORK, 'files')
        args = sys.argv[2:]
        if '--out' in args:
            i = args.index('--out'); out = args[i + 1]; del args[i:i + 2]
        for g in args:
            for e in ents:
                if fnmatch.fnmatch(e[0], g):
                    dst = os.path.join(out, e[0])
                    if os.path.exists(dst) and os.path.getsize(dst) == e[3]: print('have', dst); continue
                    print(get(e, out))

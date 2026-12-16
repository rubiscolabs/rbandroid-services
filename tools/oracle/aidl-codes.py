#!/usr/bin/env python3
"""Extract every `IXxx$Stub.TRANSACTION_*` constant of the image's framework.jar (= the real interfaces' wire codes).
   aidl-codes.py [--jar android/rootfs/system/framework/framework.jar] [--out android/work/oracle/aidl-codes.json]
Output: {"android.app.IActivityManager": {"startActivity": 1, ...}, ...}  (interface descriptor -> method -> code)"""
import os as _os
_os.environ["TMPDIR"] = _os.path.normpath(_os.path.join(_os.path.dirname(_os.path.abspath(__file__)), "../../.work/tmp")); _os.makedirs(_os.environ["TMPDIR"], exist_ok=True)
import json, os, re, subprocess, sys, tempfile, zipfile, argparse
root = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), '../..'))
ap = argparse.ArgumentParser()
ap.add_argument('--jar', default=os.path.join(root, 'android/rootfs/system/framework/framework.jar'))
ap.add_argument('--out', default=os.path.join(root, 'android/work/oracle/aidl-codes.json'))
a = ap.parse_args()
sdk = os.environ.get('ANDROID_SDK_ROOT', os.path.expanduser('~/Android/Sdk'))
bt = sorted(d for d in os.listdir(os.path.join(sdk, 'build-tools')) if d.startswith('36'))[-1]
dexdump = os.path.join(sdk, 'build-tools', bt, 'dexdump')
work = os.path.join(root, 'android/work/oracle/fw'); os.makedirs(work, exist_ok=True)
res = {}
with zipfile.ZipFile(a.jar) as z:
    for n in z.namelist():
        if not re.match(r'classes\d*\.dex$', n): continue
        p = os.path.join(work, n); open(p, 'wb').write(z.read(n))
        txt = subprocess.run([dexdump, p], capture_output=True, text=True, errors='replace').stdout.split('\n')
        for i, l in enumerate(txt):
            m = re.match(r"\s+#\d+\s+: \(in L([\w/$]+)\$Stub;\)", l)
            if m and i + 4 < len(txt):
                n1 = re.match(r"\s+name\s+: 'TRANSACTION_(\w+)'", txt[i + 1])
                if n1:
                    v = re.match(r'\s+value\s+: (\d+)', txt[i + 5] if 'hiddenapi' in txt[i + 4] else txt[i + 4])
                    if v:
                        res.setdefault(m.group(1).replace('/', '.').replace('$', '.'), {})[n1.group(1)] = int(v.group(1))
json.dump(res, open(a.out, 'w'), indent=0, sort_keys=True)
print('%d interfaces, %d transactions -> %s' % (len(res), sum(len(v) for v in res.values()), a.out))

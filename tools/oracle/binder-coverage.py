#!/usr/bin/env python3
"""What did the REAL system_server serve in a recorded scenario (rbtrace JSON lines) and how much of it does our stack handle?
   binder-coverage.py REC.jsonl [--svc-diff android/work/oracle/out/svc-diff.json] [--codes aidl-codes.json] [--out FILE.md]
For every (interface descriptor, transaction code) the recording's server side received: the count, the method name (from framework.jar's
TRANSACTION_ constants), and the state in OUR stack from the per-transaction probe (handled / neutral / unsupported / service missing)."""
import argparse, collections, json, os, re
root = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), '../..'))
ap = argparse.ArgumentParser(); ap.add_argument('rec')
ap.add_argument('--svc-diff', default=os.path.join(root, 'android/work/oracle/out/svc-diff.json'))
ap.add_argument('--codes', default=os.path.join(root, 'android/work/oracle/aidl-codes.json')); ap.add_argument('--out')
a = ap.parse_args()
codes = json.load(open(a.codes)); byname = {d: {c: m for m, c in ms.items()} for d, ms in codes.items()}
svc = json.load(open(a.svc_diff)) if os.path.exists(a.svc_diff) else {'rows': []}
rows = {r['ref_descriptor']: r for r in svc['rows'] if r['ref_descriptor']}
def descriptor(hexs):
    b = bytes.fromhex(hexs[:400])
    if len(b) < 16 or b[8:12] != b'TSYS': return None
    n = int.from_bytes(b[12:16], 'little', signed=True)
    if n <= 0 or n > 200: return None
    return b[16:16 + 2 * n].decode('utf-16-le', 'replace')
cnt = collections.Counter(); skip = 0
for l in open(a.rec):
    try: e = json.loads(l)
    except ValueError: continue
    if e.get('ev') != 'tx_in': continue
    d = descriptor(e.get('data', ''))
    if d is None: skip += 1; continue
    cnt[(d, e['code'])] += 1
out = ['| interface | method (code) | calls | ours |', '|---|---|---|---|']
tot = collections.Counter()
for (d, c), n in sorted(cnt.items(), key=lambda kv: -kv[1]):
    m = byname.get(d, {}).get(c, '?')
    r = rows.get(d)
    if r is None: st = 'service not registered' if d in byname else 'not in framework.jar'
    elif m in r.get('unsupported_methods', []): st = 'unsupported'
    elif m in r.get('neutral_methods', []): st = 'neutral'
    else: st = 'handled'
    tot[st] += n
    out.append('| %s | %s (%d) | %d | %s |' % (d.split('.')[-1], m, c, n, st))
summary = 'tx_in events with an interface token: %d (%d other), distinct (interface, code): %d; by state in ours (calls): %s' % (sum(cnt.values()), skip, len(cnt), dict(tot))
print(summary)
if a.out: open(a.out, 'w').write(summary + '\n\n' + '\n'.join(out) + '\n')

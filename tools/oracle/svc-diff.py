#!/usr/bin/env python3
"""Service-level diff: `service list` of the reference vs ours, plus the transaction coverage of every service we register.
   svc-diff.py --ref REF_SERVICE_LIST.txt --ours OURS_SERVICE_LIST.txt [--calls OURS_SVC_CALLS.txt] [--json OUT] [--md OUT]
 `service list` line: `NN<TAB>name: [descriptor]`.  svc-calls.txt line: `name code method FIRSTWORD snippet` (first word of the reply parcel;
 fffffff7 = UnsupportedOperationException = the catch-all stub / a method our face does not implement)."""
import os as _os
_os.environ["TMPDIR"] = _os.path.normpath(_os.path.join(_os.path.dirname(_os.path.abspath(__file__)), "../../.work/tmp")); _os.makedirs(_os.environ["TMPDIR"], exist_ok=True)
import argparse, json, os, re, collections
root = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), '../..'))

def parse_list(path):
    d = {}
    if not path or not os.path.exists(path): return d
    for l in open(path, errors='replace'):
        m = re.match(r'\s*\d+\s+([^:\s]+):\s*\[([^\]]*)\]', l.strip().replace('\t', ' '))
        if m: d[m.group(1)] = m.group(2)
    return d

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--ref'); ap.add_argument('--ours'); ap.add_argument('--calls'); ap.add_argument('--json'); ap.add_argument('--md'); ap.add_argument('--log', help='the console log of the oracle run: `FACE svc (desc) method code=N: NEUTRAL` and `UNIMPLEMENTED svc () code=N` lines classify each code')
    ap.add_argument('--codes', default=os.path.join(root, 'android/work/oracle/aidl-codes.json'))
    a = ap.parse_args()
    ref, ours = parse_list(a.ref), parse_list(a.ours)
    codes = json.load(open(a.codes)) if os.path.exists(a.codes) else {}
    calls = collections.defaultdict(dict)
    if a.calls and os.path.exists(a.calls):
        for l in open(a.calls, errors='replace'):
            p = l.split()
            if len(p) >= 4: calls[p[0]][int(p[1])] = (p[2], p[3])
    state = {}   # (service, code) -> 'neutral' | 'stub'
    if a.log and os.path.exists(a.log):
        for l in open(a.log, errors='replace'):
            m = re.search(r'rbserver: FACE (\S+) \([^)]*\) \S+ code=(\d+): NEUTRAL', l)
            if m: state.setdefault((m.group(1), int(m.group(2))), 'neutral')
            m = re.search(r'rbserver: UNIMPLEMENTED (\S+) \([^)]*\) code=(\d+)', l)
            if m: state[(m.group(1), int(m.group(2)))] = 'stub'
    rows = []
    for name in sorted(set(ref) | set(ours)):
        rd, od = ref.get(name), ours.get(name)
        total = len(codes.get(rd or od or '', {}))
        c = calls.get(name, {})
        def kind(code, w):
            k = state.get((name, code))
            if k == 'stub' or w.lower() == 'fffffff7': return 'unsupported'
            if k == 'neutral': return 'neutral'
            return 'handled' if not w.startswith('rc') else 'unsupported'
        kinds = {code: kind(code, w) for code, (m, w) in c.items()}
        handled = sum(1 for v in kinds.values() if v == 'handled')
        neutral = sum(1 for v in kinds.values() if v == 'neutral')
        unsup = sum(1 for v in kinds.values() if v == 'unsupported')
        status = 'both' if rd is not None and od is not None else ('MISSING in ours' if od is None else 'extra in ours')
        if status == 'both' and rd != od and od: status = 'descriptor differs'
        rows.append({'service': name, 'ref_descriptor': rd, 'ours_descriptor': od, 'status': status, 'transactions': total, 'probed': len(c), 'handled': handled, 'neutral': neutral, 'unsupported': unsup,
                     'unsupported_methods': sorted(m for code, (m, w) in c.items() if kinds[code] == 'unsupported')[:80], 'neutral_methods': sorted(m for code, (m, w) in c.items() if kinds[code] == 'neutral')[:80]})
    s = collections.Counter(r['status'] for r in rows)
    summ = {'ref_services': len(ref), 'ours_services': len(ours), 'both': s['both'], 'missing_in_ours': s['MISSING in ours'], 'extra_in_ours': s['extra in ours'], 'descriptor_differs': s['descriptor differs'],
            'transactions_probed': sum(r['probed'] for r in rows), 'transactions_handled': sum(r['handled'] for r in rows), 'transactions_neutral': sum(r['neutral'] for r in rows), 'transactions_unsupported': sum(r['unsupported'] for r in rows)}
    if a.json: json.dump({'summary': summ, 'rows': rows}, open(a.json, 'w'), indent=1)
    md = ['| service | descriptor (real) | status | real transactions | probed | handled (real core) | neutral (face, core not wired) | unsupported (stub / not implemented) |', '|---|---|---|---|---|---|---|---|']
    for r in sorted(rows, key=lambda r: (r['status'] != 'both', -r['transactions'])):
        md.append('| %s | %s | %s | %d | %d | %d | %d | %d |' % (r['service'], (r['ref_descriptor'] or r['ours_descriptor'] or '').split('.')[-1], r['status'], r['transactions'], r['probed'], r['handled'], r['neutral'], r['unsupported']))
    out = '\n'.join(md)
    if a.md: open(a.md, 'w').write(out + '\n')
    print(json.dumps(summ))

if __name__ == '__main__':
    main()

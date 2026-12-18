#!/usr/bin/env python3
"""Oracle report: probe diff + service coverage + CTS diff -> markdown + JSON under android/work/oracle/reports/ (and a short summary appended to STATUS.md).
   report.py [--label NAME] [--status]   (--status appends the summary to STATUS.md)
Inputs (all optional, produced by the other tools): out/ref-oracle.txt, out/ours-oracle.txt, out/ref-service-list.txt, out/ours-out/service-list.txt,
out/ours-out/svc-calls.txt, cts/results/{ref,ours}/*.json."""
import os as _os
_os.environ["TMPDIR"] = _os.path.normpath(_os.path.join(_os.path.dirname(_os.path.abspath(__file__)), "../../.work/tmp")); _os.makedirs(_os.environ["TMPDIR"], exist_ok=True)
import argparse, collections, datetime, glob, json, os, subprocess, sys
here = os.path.dirname(os.path.abspath(__file__))
root = os.path.normpath(os.path.join(here, '../..'))
W = os.path.join(root, 'android/work/oracle')
sys.path.insert(0, here)
import importlib.util
def load(name):
    spec = importlib.util.spec_from_file_location(name.replace('-', '_'), os.path.join(here, name + '.py')); m = importlib.util.module_from_spec(spec); spec.loader.exec_module(m); return m
dif = load('diff')

def probes():
    ref, ours = dif.load(os.path.join(W, 'out/ref-oracle.txt')), dif.load(os.path.join(W, 'out/ours-oracle.txt'))
    if not ref: return None
    rows = dif.classify(ref, ours, dif.load_expected(os.path.join(here, 'expected-diffs.txt')))
    cnt = collections.Counter(r[1] for r in rows)
    bugs = [r for r in rows if r[1] in ('BUG', 'VALUE', 'MISSING')]
    cl = collections.defaultdict(list)
    for r in bugs: cl[dif.cluster_key(r)].append(r)
    groups = collections.Counter(r[0].split('.')[0] for r in bugs)
    return {'ref_total': len(ref), 'ref_pass': sum(1 for v in ref.values() if v[0] == 'PASS'), 'ref_fail': sum(1 for v in ref.values() if v[0] == 'FAIL'),
            'ours_total': len(ours), 'ours_pass': sum(1 for v in ours.values() if v[0] == 'PASS'), 'ours_fail': sum(1 for v in ours.values() if v[0] == 'FAIL'),
            'counts': dict(cnt), 'clusters': sorted(([k, len(v), [r[0] for r in v[:6]]] for k, v in cl.items()), key=lambda x: -x[1]),
            'by_group': groups.most_common(), 'diffs': [dict(zip(('name', 'class', 'ref_status', 'ref', 'ours', 'why'), r)) for r in bugs]}

def services():
    ref = os.path.join(W, 'out/ref-service-list.txt'); ours = os.path.join(W, 'out/ours-out/service-list.txt'); calls = os.path.join(W, 'out/ours-out/svc-calls.txt')
    if not os.path.exists(ref): return None
    js, md = os.path.join(W, 'out/svc-diff.json'), os.path.join(W, 'out/svc-diff.md')
    cmd = [sys.executable, os.path.join(here, 'svc-diff.py'), '--ref', ref, '--ours', ours, '--calls', calls, '--log', os.path.join(W, 'out/ours-oracle.log'), '--json', js, '--md', md]
    subprocess.run(cmd, capture_output=True)
    return json.load(open(js)) if os.path.exists(js) else None

def cts():
    out = {}
    for f in sorted(glob.glob(os.path.join(W, 'cts/results/ref/*.json'))):
        mod = os.path.basename(f)[:-5]
        r = json.load(open(f)); o = os.path.join(W, 'cts/results/ours', mod + '.json')
        ours = json.load(open(o)) if os.path.exists(o) else {'tests': {}}
        rt, ot = r['tests'], ours['tests']
        bugs = [(n, ot.get(n, {}).get('status', 'not run'), ot.get(n, {}).get('msg', '')) for n, v in rt.items() if v['status'] == 'pass' and ot.get(n, {}).get('status') != 'pass']
        bycls = collections.Counter(n.split('#')[0] for n, _, _ in bugs)
        bymsg = collections.Counter((m.split('\n')[0][:110] or s) for _, s, m in bugs)
        out[mod] = {'ref': dict(collections.Counter(v['status'] for v in rt.values())), 'ours': dict(collections.Counter(v['status'] for v in ot.values())), 'ref_pass_ours_not': len(bugs),
                    'by_class': bycls.most_common(15), 'by_failure': bymsg.most_common(12), 'ours_ran': bool(ot), 'ref_tests': len(rt)}
    return out or None

def md_report(P, S, C, label):
    L = ['# Oracle report %s' % label, '', 'Generated %s by tools/oracle/report.py.' % datetime.datetime.now().strftime('%Y-%m-%d %H:%M'), '']
    if P:
        L += ['## 1. Differential probes (suite app, same APK on real Android 16 and on our stack)', '',
              '| | probes | PASS | FAIL |', '|---|---|---|---|', '| reference (Android 16 emulator) | %d | %d | %d |' % (P['ref_total'], P['ref_pass'], P['ref_fail']),
              '| ours | %d | %d | %d |' % (P['ours_total'], P['ours_pass'], P['ours_fail']), '',
              'Classes: ' + ', '.join('%s=%d' % kv for kv in sorted(P['counts'].items())) + '. (BUG = real passes / ours fails, VALUE = both pass, answers differ, MISSING = ours never reported, MSG = same exception class, other message, EXPECTED = environment, BADTEST = fails on real Android.)', '',
              '### Bug clusters, most common first', '', '| count | kind | examples |', '|---|---|---|']
        for k, n, ex in P['clusters'][:25]: L.append('| %d | %s | %s |' % (n, k.replace('|', '/'), ', '.join(ex[:3])))
        L += ['', '### By probe group', '', ', '.join('%s %d' % g for g in P['by_group']), '', '### First differences', '']
        for d in P['diffs'][:60]:
            L += ['* `%s` [%s]' % (d['name'], d['class']), '  * real: `%s`' % d['ref'][:220].replace('`', "'"), '  * ours: `%s`' % d['ours'][:220].replace('`', "'")]
    if S:
        s = S['summary']
        L += ['', '## 2. Services (`service list` + transaction coverage)', '', 'reference %d services, ours %d; both %d, missing in ours %d, extra in ours %d, descriptor differs %d.' % (
            s['ref_services'], s['ours_services'], s['both'], s['missing_in_ours'], s['extra_in_ours'], s['descriptor_differs']),
            'Transactions probed on ours (`service call NAME CODE` for every real code of the real interface): %d handled by a real core, %d answered neutrally by a face whose core is not wired, %d unsupported (catch-all stub / method not implemented).' % (s['transactions_handled'], s['transactions_neutral'], s['transactions_unsupported']), '',
            'Full table: android/work/oracle/out/svc-diff.md', '', '| service | status | real transactions | handled | neutral | unsupported |', '|---|---|---|---|---|---|']
        for r in sorted(S['rows'], key=lambda r: -r['transactions'])[:40]: L.append('| %s | %s | %d | %d | %d | %d |' % (r['service'], r['status'], r['transactions'], r['handled'], r['neutral'], r['unsupported']))
    if C:
        L += ['', '## 3. CTS (real conformance tests, `am instrument` on both)', '', '| module | ref | ours | ref-pass & ours-not |', '|---|---|---|---|']
        for m, c in C.items(): L.append('| %s | %s | %s | %d |' % (m, c['ref'], c['ours'] if c['ours_ran'] else 'not run', c['ref_pass_ours_not']))
        for m, c in C.items():
            L += ['', '### %s: where ours fails what real Android passes' % m, '', 'by class: ' + ', '.join('%s %d' % x for x in c['by_class']), '', 'by failure:']
            L += ['* %d x `%s`' % (n, k.replace('`', "'")) for k, n in c['by_failure']]
    return '\n'.join(L) + '\n'

def main():
    ap = argparse.ArgumentParser(); ap.add_argument('--label', default=datetime.datetime.now().strftime('%Y%m%d-%H%M')); ap.add_argument('--status', action='store_true')
    a = ap.parse_args()
    P, S, C = probes(), services(), cts()
    os.makedirs(os.path.join(W, 'reports'), exist_ok=True)
    base = os.path.join(W, 'reports', 'oracle-' + a.label)
    json.dump({'label': a.label, 'probes': P, 'services': S, 'cts': C}, open(base + '.json', 'w'), indent=1, default=str)
    md = md_report(P, S, C, a.label)
    open(base + '.md', 'w').write(md)
    for ext in ('md', 'json'):
        try:
            os.replace(base + '.' + ext, base + '.' + ext) ; lat = os.path.join(W, 'reports', 'latest.' + ext)
            (os.remove(lat) if os.path.lexists(lat) else None); os.symlink(os.path.basename(base) + '.' + ext, lat)
        except OSError: pass
    summ = []
    if P: summ.append('probes: ref %d (%d PASS) vs ours %d (%d PASS, %d FAIL); SAME %d, BUG %d, VALUE %d, MISSING %d, MSG %d, EXPECTED %d' % (P['ref_total'], P['ref_pass'], P['ours_total'], P['ours_pass'], P['ours_fail'],
          *[P['counts'].get(k, 0) for k in ('SAME', 'BUG', 'VALUE', 'MISSING', 'MSG', 'EXPECTED')]))
    if S: summ.append('services: ref %d, ours %d, missing %d; transactions handled %d / neutral %d / unsupported %d' % (S['summary']['ref_services'], S['summary']['ours_services'], S['summary']['missing_in_ours'], S['summary']['transactions_handled'], S['summary']['transactions_neutral'], S['summary']['transactions_unsupported']))
    if C:
        for m, c in C.items(): summ.append('CTS %s: ref %s, ours %s, ref-pass/ours-not %d' % (m, c['ref'], c['ours'] if c['ours_ran'] else 'not run', c['ref_pass_ours_not']))
    print(base + '.md'); print('\n'.join(summ))
    if a.status:
        with open(os.path.join(root, 'STATUS.md'), 'a') as f:
            f.write('\n## Oracle run %s (tools/oracle, docs/ORACLE.md)\n%s\nFull report: android/work/oracle/reports/oracle-%s.md\n' % (a.label, '\n'.join('* ' + s for s in summ), a.label))

main()

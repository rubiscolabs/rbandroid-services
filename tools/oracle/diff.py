#!/usr/bin/env python3
"""Diff two oracle result files (`RESULT oracle.NAME PASS|FAIL value`): real Android (ref) vs our stack (ours).

  diff.py REF.txt OURS.txt [--json OUT.json] [--expected tools/oracle/expected-diffs.txt] [--show N]

Classes per probe:
  SAME        same PASS/FAIL and same canonical value
  BUG         ref PASS, ours FAIL                       (our bug)
  VALUE       both pass but the value differs           (our bug unless listed in expected-diffs.txt)
  MSG         same value class, only the exception message differs (informational)
  BADTEST     ref FAIL                                   (a bad test, or a flaky one: fix the probe)
  MISSING     ref has it, ours never reported it         (app died / hang / probe not reached)
  EXPECTED    differs, but a pattern in expected-diffs.txt explains it (environment, not a bug)
"""
import json, re, sys, os, collections, argparse

def load(path):
    d = {}
    if not os.path.exists(path):
        return d
    for l in open(path, errors='replace'):
        m = re.match(r'RESULT oracle\.(\S+) (PASS|FAIL)(?: (.*))?$', l.rstrip('\n'))
        if m:
            d[m.group(1)] = (m.group(2), m.group(3) or '')
    return d

def split_msg(v):
    if ' ## ' in v:
        a, b = v.split(' ## ', 1)
        return a, b
    return v, ''

def load_expected(path):
    pats = []
    if path and os.path.exists(path):
        for l in open(path):
            l = l.split('#', 1)[0].strip() if not l.lstrip().startswith('#') else ''
            if not l:
                continue
            p, _, why = l.partition(' ')
            pats.append((re.compile(p), why.strip() or 'environment'))
    return pats

def norm_value(v):
    v = re.sub(r'\b1[0-9]{4}\b', 'N', v) if False else v
    return v

def classify(ref, ours, expected):
    rows = []
    for name in sorted(ref):
        rs, rv = ref[name]
        if name not in ours:
            rows.append((name, 'MISSING', rs, rv, '-', ''))
            continue
        os_, ov = ours[name]
        why = next((w for p, w in expected if p.search(name)), None)
        if rs == 'FAIL':
            rows.append((name, 'BADTEST', rs, rv, ov, ''))
            continue
        if os_ == 'FAIL':
            rows.append((name, 'EXPECTED' if why else 'BUG', rs, rv, ov, why or ''))
            continue
        ra, rm = split_msg(rv)
        oa, om = split_msg(ov)
        if ra == oa and rm == om:
            rows.append((name, 'SAME', rs, rv, ov, ''))
        elif ra == oa:
            rows.append((name, 'EXPECTED' if why else 'MSG', rs, rv, ov, why or ''))
        else:
            rows.append((name, 'EXPECTED' if why else 'VALUE', rs, rv, ov, why or ''))
    return rows

def cluster_key(row):
    """What kind of difference this is (to rank bug classes): our exception class / null / different value shape."""
    name, cls, rs, rv, ov, _ = row
    if cls == 'MISSING':
        return 'ours never reported the probe (app hung or died before it)'
    ra, _ = split_msg(rv)
    oa, om = split_msg(ov)
    if oa.startswith('!'):
        if ra.startswith('!'):
            return 'ours throws %s, real throws %s' % (oa[1:], ra[1:])
        return 'ours throws %s, real answers' % oa[1:] + (' (%s)' % om[:60] if om else '')
    if ra.startswith('!'):
        return 'real throws %s, ours answers' % ra[1:]
    if oa in ('null', '') and ra not in ('null', ''):
        return 'ours null/empty, real has a value'
    if ra in ('null', '') and oa not in ('null', ''):
        return 'real null/empty, ours has a value'
    return 'different value'

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('ref'); ap.add_argument('ours')
    ap.add_argument('--json'); ap.add_argument('--expected', default=os.path.join(os.path.dirname(os.path.abspath(__file__)), 'expected-diffs.txt'))
    ap.add_argument('--show', type=int, default=40)
    a = ap.parse_args()
    ref, ours = load(a.ref), load(a.ours)
    rows = classify(ref, ours, load_expected(a.expected))
    cnt = collections.Counter(r[1] for r in rows)
    print('probes on reference: %d (PASS %d, FAIL %d); on ours: %d (PASS %d, FAIL %d)' % (
        len(ref), sum(1 for v in ref.values() if v[0] == 'PASS'), sum(1 for v in ref.values() if v[0] == 'FAIL'),
        len(ours), sum(1 for v in ours.values() if v[0] == 'PASS'), sum(1 for v in ours.values() if v[0] == 'FAIL')))
    print('  '.join('%s=%d' % (k, cnt[k]) for k in ('SAME', 'BUG', 'VALUE', 'MSG', 'EXPECTED', 'BADTEST', 'MISSING')))
    bugs = [r for r in rows if r[1] in ('BUG', 'VALUE', 'MISSING')]
    cl = collections.defaultdict(list)
    for r in bugs:
        cl[cluster_key(r)].append(r)
    print('\nbug clusters (ranked):')
    for k, v in sorted(cl.items(), key=lambda kv: -len(kv[1])):
        print('  %3d  %s   e.g. %s' % (len(v), k, ', '.join(r[0] for r in v[:3])))
    print('\nfirst %d differences:' % a.show)
    for r in bugs[:a.show]:
        print('  [%s] %s\n      ref : %s\n      ours: %s' % (r[1], r[0], r[3][:200], r[4][:200]))
    if a.json:
        json.dump({'counts': cnt, 'rows': [dict(zip(('name', 'class', 'ref_status', 'ref', 'ours', 'why'), r)) for r in rows],
                   'clusters': {k: [r[0] for r in v] for k, v in cl.items()}}, open(a.json, 'w'), indent=1)

if __name__ == '__main__':
    main()

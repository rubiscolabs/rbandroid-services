#!/usr/bin/env python3
"""Parse `am instrument -w -r` output into per-test results.
   cts-parse.py RAW... [--json OUT]  ->  {"tests": {"pkg.Class#method": {"status": "pass|fail|error|ignored|assumption|incomplete", "msg": "..."}}, "summary": {...}}"""
import re, sys, json
STATUS = {'0': 'pass', '-1': 'error', '-2': 'fail', '-3': 'ignored', '-4': 'assumption'}

def parse(text):
    tests, cur, key, started = {}, {}, None, set()
    result = {}
    for line in text.split('\n'):
        line = line.rstrip('\r')
        m = re.match(r'INSTRUMENTATION_STATUS: (\w[\w-]*)=(.*)$', line)
        if m:
            key = m.group(1); cur[key] = m.group(2); continue
        m = re.match(r'INSTRUMENTATION_STATUS_CODE: (-?\d+)', line)
        if m:
            code = m.group(1)
            name = '%s#%s' % (cur.get('class', '?'), cur.get('test', '?'))
            if code == '1':
                started.add(name)
            elif 'test' in cur:
                tests[name] = {'status': STATUS.get(code, 'code' + code), 'msg': (cur.get('stack') or cur.get('stream') or '').strip()[:400]}
                started.discard(name)
            cur, key = {}, None
            continue
        m = re.match(r'INSTRUMENTATION_(RESULT|CODE|FAILED|ABORTED): ?(.*)$', line)
        if m:
            result[m.group(1)] = (result.get(m.group(1), '') + m.group(2)).strip(); key = None; continue
        if re.match(r'(Time: |OK \(|FAILURES|Tests run)', line):
            continue
        if key is not None and cur is not None and not line.startswith('INSTRUMENTATION'):
            cur[key] = cur.get(key, '') + '\n' + line
    for n in started:
        tests[n] = {'status': 'incomplete', 'msg': 'started but never finished (process died or timeout)'}
    return tests, result

def main():
    a = sys.argv[1:]
    out = None
    if '--json' in a:
        i = a.index('--json'); out = a[i + 1]; del a[i:i + 2]
    tests, result = {}, {}
    for f in a:
        t, r = parse(open(f, errors='replace').read())
        tests.update(t); result.update(r)
    cnt = {}
    for v in tests.values(): cnt[v['status']] = cnt.get(v['status'], 0) + 1
    doc = {'tests': tests, 'summary': dict(cnt, total=len(tests)), 'result': result}
    if out: json.dump(doc, open(out, 'w'), indent=1, sort_keys=True)
    print(json.dumps(doc['summary']), result.get('FAILED', '') or result.get('CODE', ''))

if __name__ == '__main__':
    main()

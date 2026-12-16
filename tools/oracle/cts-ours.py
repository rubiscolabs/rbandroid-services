#!/usr/bin/env python3
"""Run the class sets of SEVERAL CTS modules on our stack in ONE stage-8 boot (the per-module cts-run.sh --target ours boots once per module).
   cts-ours.py MODULE[,MODULE...] [--timeout SECS] [--runner vm|native]       classes = the module's line in cts-sets.txt
Results land where cts-run.py puts them: android/work/oracle/cts/results/ours/MODULE.json (+ raw per class)."""
import os as _os
_os.environ["TMPDIR"] = _os.path.normpath(_os.path.join(_os.path.dirname(_os.path.abspath(__file__)), "../../.work/tmp")); _os.makedirs(_os.environ["TMPDIR"], exist_ok=True)
import argparse, json, os, re, shutil, subprocess, sys
here = os.path.dirname(os.path.abspath(__file__))
root = os.path.normpath(os.path.join(here, '../..'))
W = os.path.join(root, 'android/work/oracle')
safe = lambda c: re.sub(r'[^\w.#]', '_', c)

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('modules'); ap.add_argument('--timeout', type=int, default=150); ap.add_argument('--runner', default='vm')
    a = ap.parse_args()
    sets = {}
    for l in open(os.path.join(here, 'cts-sets.txt')):
        w = l.split()
        if w and not l.startswith('#'): sets[w[0]] = w[1:]
    apks, lines, owners = [], [], {}
    for m in a.modules.split(','):
        plan = json.loads(subprocess.run([sys.executable, os.path.join(here, 'cts-plan.py'), 'plan', m], capture_output=True, text=True).stdout)
        comp = '%s/%s' % (plan['package'], plan['runner'])
        flags = ['--no-hidden-api-checks'] if plan.get('no_hidden_api_checks') else []
        extra = []
        for k, v in (plan.get('args') or {}).items(): extra += ['-e', k, v]
        for p in plan['apks']:
            if p.startswith('MISSING') or p in apks: continue
            apks.append(p); lines.append('install /rbs/ext/ext%d.apk' % (len(apks) - 1))
        for c in sets[m]:
            lines.append('instrument %s %d %s %s %s' % (safe(c), a.timeout, comp, c, ' '.join(flags + extra)))
            owners[safe(c)] = (m, c)
    planf = os.path.join(W, 'cts/plan-ours-all.txt'); open(planf, 'w').write('\n'.join(lines) + '\n')
    ours = os.path.join(W, 'ours-cts'); os.makedirs(ours, exist_ok=True)
    ninst = sum(1 for l in lines if l.startswith('instrument'))
    env = dict(os.environ, RB_STAGE_WORK=ours, RB_OUT_DIR=os.path.join(W, 'out/ours-cts-out'), RB_EXT_APKS=' '.join(apks), RB_RUNNER=a.runner, CARGO_BUILD_JOBS='4',
               RB_EXTRA_ADD='%s:/rbs/cts-plan.txt' % planf, RBVM_TIMEOUT=str(300 + (a.timeout + 60) * ninst + 40 * len(apks)))
    shutil.rmtree(env['RB_OUT_DIR'], ignore_errors=True)
    log = os.path.join(W, 'cts/ours-all.log')
    cmd = ['flock', os.path.join(root, '.work/vm.lock' if a.runner == 'vm' else '.work/native.lock'), os.path.join(root, 'tools/android/boot/run-stage.sh'), '8', '--fresh-data', '--', '--oracle', '--oracle-no-probes']
    print('ours: %d apks, %d classes, log %s' % (len(apks), ninst, log), flush=True)
    with open(log, 'w') as f: subprocess.run(cmd, env=env, cwd=root, stdout=f, stderr=subprocess.STDOUT)
    per = {}
    for key, (m, c) in owners.items():
        out = os.path.join(W, 'cts/results/ours', m); os.makedirs(out, exist_ok=True)
        src = os.path.join(env['RB_OUT_DIR'], 'cts-%s.raw' % key)
        dst = os.path.join(out, key + '.raw')
        if os.path.exists(src): shutil.copy(src, dst)
        else: open(dst, 'w').write('NO OUTPUT (see %s)\n' % log)
        r = subprocess.run([sys.executable, os.path.join(here, 'cts-parse.py'), dst, '--json', dst[:-4] + '.json'], capture_output=True, text=True)
        d = json.load(open(dst[:-4] + '.json'))
        e = per.setdefault(m, {'module': m, 'target': 'ours', 'classes': {}, 'tests': {}})
        e['classes'][c] = {'summary': d['summary'], 'result': d['result']}; e['tests'].update(d['tests'])
    for m, e in per.items():
        json.dump(e, open(os.path.join(W, 'cts/results/ours', m + '.json'), 'w'), indent=1, sort_keys=True)
        cnt = {}
        for v in e['tests'].values(): cnt[v['status']] = cnt.get(v['status'], 0) + 1
        print('ours %s: %d tests %s' % (m, len(e['tests']), cnt))

main()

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
    ap.add_argument('modules', nargs='?', default=''); ap.add_argument('--timeout', type=int, default=150); ap.add_argument('--runner', default='vm'); ap.add_argument('--shell', help='run these shell commands (separated by ;;) on our stack and print their output, no CTS'); ap.add_argument('--shards', type=int, default=1, help='split every class into N AndroidJUnitRunner shards (numShards/shardIndex), each its own instrument run: classes that take longer than one batch'); ap.add_argument('--keep-systemui', action='store_true', help='do not disable SystemUI for the run'); ap.add_argument('--only', help='comma list of CLASS or CLASS#METHOD to run instead of the module set (single module)'); ap.add_argument('--vmtimeout', type=int, help='hard limit of the VM boot in seconds'); ap.add_argument('--batch', type=int, default=6, help='classes per boot / per vm.lock hold'); ap.add_argument('--force', action='store_true', help='re-run classes that already have results')
    ap.add_argument('--probes', action='store_true', help='ALSO run the suite probes + the service coverage in the same boot (ours-suite.sh outputs)')
    a = ap.parse_args()
    sets = {}
    for l in open(os.path.join(here, 'cts-sets.txt')):
        w = l.split()
        if w and not l.startswith('#'): sets[w[0]] = w[1:]
    if a.shell:
        lines = (['keep-systemui', 'start-systemui'] if a.keep_systemui else []) + ['shell ' + c.strip() for c in a.shell.split(';;')]
        planf = os.path.join(W, 'cts/plan-ours-all.txt'); open(planf, 'w').write('\n'.join(lines) + '\n')
        ours = os.path.join(W, 'ours-cts'); os.makedirs(ours, exist_ok=True)
        env = dict(os.environ, RB_STAGE_WORK=ours, RB_OUT_DIR=os.path.join(W, 'out/ours-cts-out'), RB_RUNNER=a.runner, CARGO_BUILD_JOBS='4',
                   RB_EXTRA_ADD='%s:/rbs/cts-plan.txt' % planf, RBVM_TIMEOUT=str(a.vmtimeout or 900 + 120 * len(lines)))
        log = os.path.join(W, 'cts/ours-shell.log')
        cmd = ['flock', os.path.join(root, '.work/vm.lock' if a.runner == 'vm' else '.work/native.lock'), os.path.join(root, 'tools/android/boot/run-stage.sh'), '8', '--fresh-data', '--', '--oracle', '--oracle-secs', '3000', '--oracle-no-probes']
        with open(log, 'w') as f: subprocess.run(cmd, env=env, cwd=root, stdout=f, stderr=subprocess.STDOUT)
        txt = open(log, errors='replace').read().replace('\r', '')
        for m in re.finditer(r'^ORACLE-SHELL (?!-END)(.*?)\nORACLE-SHELL-END', txt, re.M | re.S): print(m.group(0).replace('ORACLE-SHELL-END', '').rstrip() + '\n')
        return
    # one entry per class; a BATCH = at most --batch classes of ONE module (their APKs only): one stage-8 boot, and .work/vm.lock is held only while
    # that boot runs (coordinator rule: every lock is per batch of ~10 minutes, so other workers interleave). Finished classes are skipped (resume).
    entries = []   # (module, class, comp, flags+extra, apks)
    for m in a.modules.split(','):
        plan = json.loads(subprocess.run([sys.executable, os.path.join(here, 'cts-plan.py'), 'plan', m], capture_output=True, text=True).stdout)
        comp = '%s/%s' % (plan['package'], plan['runner'])
        flags = ['--no-hidden-api-checks'] if plan.get('no_hidden_api_checks') else []
        extra = []
        for k, v in (plan.get('args') or {}).items(): extra += ['-e', k, v]
        mapks = [p for p in plan['apks'] if not p.startswith('MISSING')]
        for c in (a.only.split(',') if a.only else sets[m]):
            entries.append((m, c, comp, flags + extra, mapks))
    def done(m, c):
        f = os.path.join(W, 'cts/results/ours', m, safe(c) + '.raw')
        return os.path.exists(f) and not open(f, errors='replace').read(40).startswith('NO OUTPUT')
    todo = [e for e in entries if a.force or not done(e[0], e[1])]
    print('ours: %d classes, %d to run (batches of %d)' % (len(entries), len(todo), a.batch), flush=True)
    batches = []
    for e in todo:
        if batches and batches[-1][0][0] == e[0] and len(batches[-1]) < a.batch: batches[-1].append(e)
        else: batches.append([e])
    ours = os.path.join(W, 'ours-cts'); os.makedirs(ours, exist_ok=True)
    log = os.path.join(W, 'cts/ours-all.log')
    for bi, batch in enumerate(batches):
        apks, lines, owners = [], [], {}
        for (m, c, comp, fx, mapks) in batch:
            for p in mapks:
                if p not in apks: apks.append(p); lines.append('install /rbs/ext/ext%d.apk' % (len(apks) - 1))
        for (m, c, comp, fx, mapks) in batch:
            for sh in range(a.shards):
                extra_sh = fx + (['-e', 'numShards', str(a.shards), '-e', 'shardIndex', str(sh)] if a.shards > 1 else [])
                key = safe(c) + ('-s%d' % sh if a.shards > 1 else '')
                lines.append('instrument %s %d %s %s %s' % (key, a.timeout, comp, c, ' '.join(extra_sh)))
                owners[key] = (m, c)
        if a.keep_systemui: lines[0:0] = ['keep-systemui', 'start-systemui']
        planf = os.path.join(W, 'cts/plan-ours-all.txt'); open(planf, 'w').write('\n'.join(lines) + '\n')
        env = dict(os.environ, RB_STAGE_WORK=ours, RB_OUT_DIR=os.path.join(W, 'out/ours-cts-out'), RB_EXT_APKS=' '.join(apks), RB_RUNNER=a.runner, CARGO_BUILD_JOBS='4',
                   RB_EXTRA_ADD='%s:/rbs/cts-plan.txt' % planf + ((' %s:/rbs/svc-codes.txt' % os.path.join(W, 'svc-codes.txt')) if a.probes else ''),
                   RBVM_TIMEOUT=str(a.vmtimeout or (900 + (a.timeout + 30) * len(batch) + 40 * len(apks))))
        shutil.rmtree(env['RB_OUT_DIR'], ignore_errors=True)
        sync_keystore()
        cmd = ['flock', os.path.join(root, '.work/vm.lock' if a.runner == 'vm' else '.work/native.lock'), os.path.join(root, 'tools/android/boot/run-stage.sh'), '8', '--fresh-data', '--', '--oracle', '--oracle-secs', '3000'] + ([] if a.probes else ['--oracle-no-probes'])
        print('batch %d/%d: %s, %d classes, %d apks' % (bi + 1, len(batches), batch[0][0], len(batch), len(apks)), flush=True)
        with open(log, 'w') as f: subprocess.run(cmd, env=env, cwd=root, stdout=f, stderr=subprocess.STDOUT)
        collect(env, owners, log)
        try:   # keep every batch's console log (gzip): the diagnosis of a failing class needs the server's side
            os.makedirs(os.path.join(W, 'cts/logs'), exist_ok=True)
            subprocess.run('gzip -c %s > %s' % (log, os.path.join(W, 'cts/logs', '%s-%s.log.gz' % (batch[0][0], safe(batch[0][1])))), shell=True)
        except OSError: pass
    finish()

def sync_keystore():
    ks = os.path.join(W, 'ours-cts/apk/debug.keystore')   # the reference's signing key (package signatures are part of the probes' answers)
    os.makedirs(os.path.dirname(ks), exist_ok=True)
    if not os.path.exists(ks) or open(ks, 'rb').read() != open(os.path.join(W, 'apk/debug.keystore'), 'rb').read():
        shutil.copy(os.path.join(W, 'apk/debug.keystore'), ks)
        for n in ('suite', 'peer', 'hello'):
            try: os.remove(os.path.join(W, 'ours-cts/apk', n + '.apk'))
            except OSError: pass

def collect(env, owners, log):
    for key, (m, c) in owners.items():   # a sharded class replaces its unsharded result
        if key != safe(c):
            try: os.remove(os.path.join(W, 'cts/results/ours', m, safe(c) + '.raw'))
            except OSError: pass
    for key, (m, c) in owners.items():
        out = os.path.join(W, 'cts/results/ours', m); os.makedirs(out, exist_ok=True)
        src = os.path.join(env['RB_OUT_DIR'], 'cts-%s.raw' % key)
        dst = os.path.join(out, key + '.raw')
        if os.path.exists(src): shutil.copy(src, dst)
        else: open(dst, 'w').write('NO OUTPUT (see %s)\n' % log)
        print('  ours %s:' % c, subprocess.run([sys.executable, os.path.join(here, 'cts-parse.py'), dst], capture_output=True, text=True).stdout.strip(), flush=True)

def finish():
    # merge every class result of every module into MODULE.json (the shape cts-run.py writes)
    for m in sorted(os.listdir(os.path.join(W, 'cts/results/ours'))):
        d = os.path.join(W, 'cts/results/ours', m)
        if not os.path.isdir(d): continue
        e = {'module': m, 'target': 'ours', 'classes': {}, 'tests': {}}
        for f in sorted(os.listdir(d)):
            if not f.endswith('.raw'): continue
            dst = os.path.join(d, f)
            subprocess.run([sys.executable, os.path.join(here, 'cts-parse.py'), dst, '--json', dst[:-4] + '.json'], capture_output=True, text=True)
            j = json.load(open(dst[:-4] + '.json'))
            e['classes'][f[:-4]] = {'summary': j['summary'], 'result': j['result']}; e['tests'].update(j['tests'])
        json.dump(e, open(os.path.join(W, 'cts/results/ours', m + '.json'), 'w'), indent=1, sort_keys=True)
        cnt = {}
        for v in e['tests'].values(): cnt[v['status']] = cnt.get(v['status'], 0) + 1
        print('ours %s: %d tests %s' % (m, len(e['tests']), cnt))

main()

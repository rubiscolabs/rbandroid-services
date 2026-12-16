#!/usr/bin/env python3
"""Run CTS test classes on the reference emulator or on our stack and collect per-test results.
   cts-run.sh MODULE [CLASS[#METHOD]...] --target ref|ours [--timeout SECS] [--all-classes REGEX] [--max-classes N]
Results: android/work/oracle/cts/results/TARGET/MODULE.json (tests: name -> {status,msg}) + raw `am instrument -r` files next to it.
ref : adb (private server, tools/oracle/ref-up.sh must be running): installs the module's APKs, one `am instrument -w -r -e class C` per class.
ours: ONE stage-8 oracle boot (VM): installs the APKs through the real package path, runs every class through `rbtest am instrument` (docs/ORACLE.md 4)."""
import os as _os
_os.environ["TMPDIR"] = _os.path.normpath(_os.path.join(_os.path.dirname(_os.path.abspath(__file__)), "../../.work/tmp")); _os.makedirs(_os.environ["TMPDIR"], exist_ok=True)
import argparse, json, os, re, subprocess, sys, time, shutil
here = os.path.dirname(os.path.abspath(__file__))
root = os.path.normpath(os.path.join(here, '../..'))
W = os.path.join(root, 'android/work/oracle')
sys.path.insert(0, here)

def sh(cmd, **k):
    return subprocess.run(cmd, capture_output=True, text=True, errors='replace', **k)

def adb_env():
    e = dict(os.environ)
    e['ANDROID_ADB_SERVER_PORT'] = os.environ.get('ORACLE_ADB_PORT', '5538')
    e.pop('ANDROID_SERIAL', None)
    return e

def pkg_name(apk):
    sdk = os.environ.get('ANDROID_SDK_ROOT', os.path.expanduser('~/Android/Sdk'))
    bt = sorted(d for d in os.listdir(os.path.join(sdk, 'build-tools')) if d.startswith('36'))[-1]
    r = sh([os.path.join(sdk, 'build-tools', bt, 'aapt2'), 'dump', 'packagename', apk])
    return r.stdout.strip()

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('module'); ap.add_argument('classes', nargs='*')
    ap.add_argument('--target', required=True, choices=['ref', 'ours'])
    ap.add_argument('--timeout', type=int, default=300)
    ap.add_argument('--all-classes'); ap.add_argument('--max-classes', type=int, default=0)
    ap.add_argument('--runner', default='vm'); ap.add_argument('--set', action='store_true', help='the module\'s class set from cts-sets.txt')
    a = ap.parse_args()
    plan = json.loads(sh([sys.executable, os.path.join(here, 'cts-plan.py'), 'plan', a.module]).stdout)
    classes = a.classes
    if a.set:
        for l in open(os.path.join(here, 'cts-sets.txt')):
            w = l.split()
            if w and w[0] == a.module: classes = w[1:]
    if a.all_classes:
        classes = sh([sys.executable, os.path.join(here, 'cts-plan.py'), 'classes', a.module, a.all_classes]).stdout.split()
    if a.max_classes: classes = classes[:a.max_classes]
    if not classes: sys.exit('no test classes')
    missing = [p for p in plan['apks'] if p.startswith('MISSING')]
    if missing: print('warning: helper APKs not found in the CTS zip:', missing)
    apks = [p for p in plan['apks'] if not p.startswith('MISSING')]
    outdir = os.path.join(W, 'cts/results', a.target, a.module); os.makedirs(outdir, exist_ok=True)
    comp = '%s/%s' % (plan['package'], plan['runner'])
    flags = ['--no-hidden-api-checks'] if plan.get('no_hidden_api_checks') else []
    extra = []
    for k, v in (plan.get('args') or {}).items(): extra += ['-e', k, v]
    safe = lambda c: re.sub(r'[^\w.#]', '_', c)
    if a.target == 'ref':
        env = adb_env(); adb = [os.path.expanduser('~/Android/Sdk/platform-tools/adb'), '-s', 'emulator-' + os.environ.get('ORACLE_EMU_PORT', '5680')]
        if sh(adb + ['get-state'], env=env).stdout.strip() != 'device': sys.exit('reference not up: tools/oracle/ref-up.sh')
        installed = []
        for p in apks:
            r = sh(adb + ['install', '-r', '-t', '-d'] + [x for x in plan['install_args'] if x.startswith('-')] + [p], env=env)
            ok = 'Success' in r.stdout
            if not ok: print('install failed:', os.path.basename(p), (r.stdout + r.stderr).strip()[-200:])
            installed.append(pkg_name(p))
        for c in plan['run_commands']:
            if c.startswith(('input ', 'wm ', 'settings ', 'cmd ', 'am compat')): sh(adb + ['shell', c], env=env)
        for c in classes:
            t0 = time.time()
            cmd = adb + ['shell', 'am', 'instrument', '-w', '-r'] + flags + ['-e', 'class', c] + extra + [comp]
            try:
                r = sh(cmd, env=env, timeout=a.timeout); out = r.stdout + r.stderr
            except subprocess.TimeoutExpired as e:
                out = (e.stdout.decode(errors='replace') if isinstance(e.stdout, bytes) else (e.stdout or '')) + '\nTIMEOUT'
            open(os.path.join(outdir, safe(c) + '.raw'), 'w').write(out)
            print('ref %s: %.0fs' % (c, time.time() - t0), sh([sys.executable, os.path.join(here, 'cts-parse.py'), os.path.join(outdir, safe(c) + '.raw')]).stdout.strip())
        for pk in reversed(installed):
            if pk: sh(adb + ['uninstall', pk], env=env)
    else:
        ours = os.path.join(W, 'ours-cts'); os.makedirs(ours, exist_ok=True)
        lines = []
        for i, p in enumerate(apks): lines.append('install /rbs/ext/ext%d.apk' % i)
        for c in classes: lines.append('instrument %s %d %s %s %s' % (safe(c), a.timeout, comp, c, ' '.join(flags + extra)))
        planf = os.path.join(W, 'cts/plan-%s.txt' % a.module); open(planf, 'w').write('\n'.join(lines) + '\n')
        env = dict(os.environ, RB_STAGE_WORK=ours, RB_OUT_DIR=os.path.join(W, 'out/ours-cts-out'), RB_EXT_APKS=' '.join(apks), RB_RUNNER=a.runner, CARGO_BUILD_JOBS='4',
                   RB_EXTRA_ADD='%s:/rbs/cts-plan.txt' % planf, RBVM_TIMEOUT=str(120 + (a.timeout + 60) * len(classes) + 60 * len(apks)))
        shutil.rmtree(env['RB_OUT_DIR'], ignore_errors=True)
        log = os.path.join(W, 'cts/ours-%s.log' % a.module)
        cmd = ['flock', os.path.join(root, '.work/vm.lock' if a.runner == 'vm' else '.work/native.lock'), os.path.join(root, 'tools/android/boot/run-stage.sh'), '8', '--fresh-data',
               '--', '--oracle', '--oracle-no-probes']
        print('ours: booting (log %s)' % log)
        with open(log, 'w') as f: subprocess.run(cmd, env=env, cwd=root, stdout=f, stderr=subprocess.STDOUT)
        for c in classes:
            src = os.path.join(env['RB_OUT_DIR'], 'cts-%s.raw' % safe(c))
            if os.path.exists(src):
                shutil.copy(src, os.path.join(outdir, safe(c) + '.raw'))
                print('ours %s:' % c, sh([sys.executable, os.path.join(here, 'cts-parse.py'), src]).stdout.strip())
            else:
                open(os.path.join(outdir, safe(c) + '.raw'), 'w').write('NO OUTPUT (see %s)\n' % log); print('ours %s: no output' % c)
    tests, res = {}, {}
    sub = {}
    for c in classes:
        f = os.path.join(outdir, safe(c) + '.raw')
        r = sh([sys.executable, os.path.join(here, 'cts-parse.py'), f, '--json', f[:-4] + '.json'])
        d = json.load(open(f[:-4] + '.json')); tests.update(d['tests']); sub[c] = {'summary': d['summary'], 'result': d['result']}
    json.dump({'module': a.module, 'target': a.target, 'classes': sub, 'tests': tests}, open(os.path.join(W, 'cts/results', a.target, a.module + '.json'), 'w'), indent=1, sort_keys=True)
    cnt = {}
    for v in tests.values(): cnt[v['status']] = cnt.get(v['status'], 0) + 1
    print('%s %s: %d tests %s' % (a.target, a.module, len(tests), cnt))

main()

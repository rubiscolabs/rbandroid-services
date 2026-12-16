#!/usr/bin/env python3
"""Plan a CTS module run from the (downloaded) module config.
   cts-plan.py plan MODULE            -> JSON: package, runner, apks (install order, local paths), install args, run-commands
   cts-plan.py classes MODULE [PATT]  -> test classes found in the module APK (dexdump), one per line
Missing helper APKs are fetched with tools/oracle/cts-fetch.py."""
import os as _os
_os.environ["TMPDIR"] = _os.path.normpath(_os.path.join(_os.path.dirname(_os.path.abspath(__file__)), "../../.work/tmp")); _os.makedirs(_os.environ["TMPDIR"], exist_ok=True)
import json, os, re, subprocess, sys, xml.etree.ElementTree as ET
root = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), '../..'))
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
FILES = os.path.join(root, 'android/work/oracle/cts/files/android-cts/testcases')

def find_apk(module, name):
    for base in (os.path.join(FILES, module), os.path.join(FILES, module, 'x86_64'), os.path.join(FILES, name[:-4])):
        for sub in ('', 'x86_64'):
            p = os.path.join(base, sub, name)
            if os.path.exists(p): return p
    # fetch by name
    import importlib.util
    spec = importlib.util.spec_from_file_location('ctsfetch', os.path.join(os.path.dirname(os.path.abspath(__file__)), 'cts-fetch.py'))
    cf = importlib.util.module_from_spec(spec); spec.loader.exec_module(cf)
    out = os.path.join(root, 'android/work/oracle/cts/files')
    for e in cf.central():
        if e[0].startswith('android-cts/testcases/') and e[0].endswith('/' + name) and e[0].count('/') <= 5:
            return cf.get(e, out)
    return None

def plan(module):
    cfg = os.path.join(FILES, module, module + '.config')
    t = ET.parse(cfg).getroot()
    apks, install_args, cmds, pkg, runner, extra = [], [], [], None, 'androidx.test.runner.AndroidJUnitRunner', {}
    for prep in t.iter('target_preparer'):
        cls = prep.get('class', '')
        for o in prep.findall('option'):
            n, v = o.get('name'), o.get('value')
            if n == 'test-file-name' and ('Installer' in cls or 'AppInstall' in cls): apks.append(v)
            if n == 'install-arg': install_args.append(v)
            if n == 'run-command': cmds.append(v)
    for test in t.iter('test'):
        for o in test.findall('option'):
            if o.get('name') == 'package': pkg = o.get('value')
            if o.get('name') == 'runner': runner = o.get('value')
            if o.get('name') == 'hidden-api-checks' and o.get('value') == 'false': extra['no_hidden_api_checks'] = True
            if o.get('name') == 'instrumentation-arg': extra.setdefault('args', {})[o.get('key')] = o.get('value')
    paths = []
    for a in apks:
        p = find_apk(module, a)
        paths.append(p or ('MISSING:' + a))
    return {'module': module, 'package': pkg, 'runner': runner, 'apks': paths, 'install_args': install_args, 'run_commands': cmds, **extra}

def classes(module, patt):
    p = find_apk(module, module + '.apk')
    sdk = os.environ.get('ANDROID_SDK_ROOT', os.path.expanduser('~/Android/Sdk'))
    bt = sorted(d for d in os.listdir(os.path.join(sdk, 'build-tools')) if d.startswith('36'))[-1]
    import zipfile, tempfile
    res = set()
    with zipfile.ZipFile(p) as z:
        for n in z.namelist():
            if re.match(r'classes\d*\.dex$', n):
                d = os.path.join(root, 'android/work/oracle/cts', module + '-' + n)
                open(d, 'wb').write(z.read(n))
                out = subprocess.run([os.path.join(sdk, 'build-tools', bt, 'dexdump'), d], capture_output=True, text=True, errors='replace').stdout
                for m in re.finditer(r"Class descriptor\s+: 'L([\w/$]+Test);'", out):
                    c = m.group(1).replace('/', '.')
                    if '$' not in c and (not patt or re.search(patt, c)): res.add(c)
    return sorted(res)

if __name__ == '__main__':
    if sys.argv[1] == 'plan': print(json.dumps(plan(sys.argv[2]), indent=1))
    else: print('\n'.join(classes(sys.argv[2], sys.argv[3] if len(sys.argv) > 3 else None)))

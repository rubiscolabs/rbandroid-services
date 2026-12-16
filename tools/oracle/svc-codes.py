#!/usr/bin/env python3
"""Build the guest's /rbs/svc-codes.txt: `name code method` for every transaction of every roster service whose AIDL interface is in framework.jar.
   svc-codes.py [--out android/work/oracle/svc-codes.txt]"""
import json, os, re, argparse
root = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), '../..'))
ap = argparse.ArgumentParser()
ap.add_argument('--out', default=os.path.join(root, 'android/work/oracle/svc-codes.txt'))
ap.add_argument('--cap', type=int, default=500)
a = ap.parse_args()
codes = json.load(open(os.path.join(root, 'android/work/oracle/aidl-codes.json')))
roster = re.findall(r'\("([\w.\-:]+)", "([\w.$]*)", "[^"]*"\)', open(os.path.join(root, 'crates/rbserver/src/roster.rs')).read())
danger = re.compile(r'reboot|shutdown|crash|suspend|factoryReset|wipe|powerOff|goToSleep|killProcess|forceStop|killAll|setSystemProperty|dumpHeap|bugreport|scheduleApplicationInfoChanged|setLockScreen|clearApplicationUserData|deletePackage|uninstall|stopUser|switchUser|removeUser', re.I)
n = 0
with open(a.out, 'w') as f:
    for name, desc in roster:
        if not desc or desc not in codes: continue
        for m, c in sorted(codes[desc].items(), key=lambda kv: kv[1])[:a.cap]:
            if danger.search(m): continue
            f.write('%s %d %s\n' % (name, c, m)); n += 1
print('%d (service, code) pairs -> %s' % (n, a.out))

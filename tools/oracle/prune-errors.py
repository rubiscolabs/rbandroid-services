#!/usr/bin/env python3
"""Dev helper: delete the oracle probes whose source line fails to compile (hidden / missing API on this SDK). Usage: javac-check.sh | prune-errors.py"""
import re, sys, collections, os
base = os.path.join(os.path.dirname(os.path.abspath(__file__)), '../android/boot/suite-apk/src/com/rubisco/test/suite')
base = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), '../../tools/android/boot/suite-apk/src/com/rubisco/test/suite'))
errs = collections.defaultdict(set)
for l in sys.stdin:
    m = re.match(r'(\w+\.java):(\d+): error', l)
    if m and m.group(1).startswith('Oracle'):
        errs[m.group(1)].add(int(m.group(2)))
start_re = re.compile(r'^(\s*)o\.[pa]\(')
for f, lines in errs.items():
    p = os.path.join(base, f)
    L = open(p).read().split('\n')
    kill = set()
    for ln in lines:
        i = ln - 1
        while i >= 0 and not start_re.match(L[i]):
            i -= 1
        if i < 0:
            print('no probe start for', f, ln); continue
        indent = start_re.match(L[i]).group(1)
        j = i
        if not L[i].rstrip().endswith(';'):
            j = i + 1
            while j < len(L) and not (L[j].startswith(indent + '}') and L[j].rstrip().endswith(';') and len(L[j]) - len(L[j].lstrip()) == len(indent)):
                j += 1
        if j < ln - 1:
            print('range does not cover', f, ln, i + 1, j + 1); continue
        for k in range(i, j + 1):
            kill.add(k)
        print('drop', f, i + 1, '-', j + 1, L[i].strip()[:70])
    open(p, 'w').write('\n'.join(l for k, l in enumerate(L) if k not in kill))

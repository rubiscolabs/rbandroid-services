#!/usr/bin/env python3
"""CPU and memory of the native Android sandbox of tools/host/rbandroid-show.sh (docs/NATIVE.md "Performance").

    tools/host/perf-show.py [--secs N] [--name show-PID] [--top K] [--wait CMD ...]

Samples the sandbox's cgroup (rbnative-<name>, found next to the supervisor's own cgroup) for N seconds and prints
  * the sandbox's total CPU (cgroup cpu.stat: user + system, as % of ONE core) and the resident memory of all its processes,
  * the K busiest threads (process name / thread name, % of one core), from /proc/PID/task/TID/stat.
Reads only what the kernel shows to your own user; nothing is touched."""
import argparse, os, sys, time, glob


def cgroup_root():
    # the supervisor (rbnative) lives in the caller's cgroup; the sandbox is its child rbnative-<name>
    for d in glob.glob("/sys/fs/cgroup/**/rbnative-*", recursive=True):
        if os.path.isdir(d) and os.path.exists(d + "/cgroup.procs"):
            yield d


def pids_of(d):
    out = []
    for root, dirs, files in os.walk(d):
        if "cgroup.procs" in files:
            try:
                out += [int(x) for x in open(root + "/cgroup.procs").read().split()]
            except OSError:
                pass
    return out


def cpu_usec(d):
    for l in open(d + "/cpu.stat"):
        if l.startswith("usage_usec"):
            return int(l.split()[1])
    return 0


def threads(pids):
    res = {}
    for pid in pids:
        try:
            comm = open(f"/proc/{pid}/comm").read().strip()
            for t in os.listdir(f"/proc/{pid}/task"):
                st = open(f"/proc/{pid}/task/{t}/stat").read()
                name = st[st.index("(") + 1: st.rindex(")")]
                f = st[st.rindex(")") + 2:].split()
                res[(pid, int(t))] = (comm, name, int(f[11]) + int(f[12]))  # utime + stime (clock ticks)
        except (OSError, ValueError):
            pass
    return res


def rss_mb(pids):
    page = os.sysconf("SC_PAGE_SIZE")
    tot = 0
    for p in pids:
        try:
            tot += int(open(f"/proc/{p}/statm").read().split()[1]) * page
        except (OSError, ValueError):
            pass
    return tot / 1048576


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--secs", type=float, default=10)
    ap.add_argument("--name")
    ap.add_argument("--top", type=int, default=12)
    a = ap.parse_args()
    roots = [d for d in cgroup_root() if not a.name or d.endswith("rbnative-" + a.name)]
    if not roots:
        sys.exit("perf-show: no rbnative sandbox cgroup found")
    d = roots[0]
    hz = os.sysconf("SC_CLK_TCK")
    pids0 = pids_of(d)
    t0, c0, th0 = time.monotonic(), cpu_usec(d), threads(pids0)
    time.sleep(a.secs)
    pids1 = pids_of(d)
    t1, c1, th1 = time.monotonic(), cpu_usec(d), threads(pids1)
    wall = t1 - t0
    print(f"sandbox {os.path.basename(d)}: CPU {100 * (c1 - c0) / 1e6 / wall:.1f}% of one core over {wall:.1f} s ({len(pids1)} processes, RSS {rss_mb(pids1):.0f} MB)")
    rows = []
    for k, (comm, name, ticks) in th1.items():
        prev = th0.get(k, (comm, name, 0))[2]
        rows.append(((ticks - prev) / hz / wall * 100, comm, name, k[0], k[1]))
    rows.sort(reverse=True)
    for pct, comm, name, pid, tid in rows[: a.top]:
        print(f"  {pct:6.1f}%  {comm:<18} {name:<18} pid {pid} tid {tid}")
    by = {}
    for pct, comm, name, pid, tid in rows:
        by[(comm, pid)] = by.get((comm, pid), 0) + pct
    print("by process:", ", ".join(f"{c}[{p}] {v:.1f}%" for (c, p), v in sorted(by.items(), key=lambda x: -x[1])[:8]))


main()

#!/bin/bash
# What to check after booting a test kernel (tools/phone/kernel-entry.sh): prints a block that is compared against the same block of the control boot.
#   tools/phone/kernel-verify.sh        -> stdout; keep it: .work/phone/kernel-verify-<uname>-<time>.txt
set -uo pipefail
. "$(dirname "$0")/_common.sh"
out="$proj/.work/phone/kernel-verify-$(date +%Y%m%d-%H%M%S).txt"
phone 'bash -s' <<'REMOTE' | tee "$out"
echo "uname:      $(uname -r) $(uname -v | cut -c1-60)"
echo "boot entry: $(tr ' ' '\n' </proc/cmdline | grep -E 'BOOT_IMAGE|rbtest_mods' | tr '\n' ' ')"
echo "uptime:     $(uptime -p)"
echo "modules:    $(lsmod | wc -l) loaded, overlay: $(findmnt -no FSTYPE /usr/lib/modules)"
echo "network:    $(ip -br link | awk '{printf "%s:%s ", $1, $2}')  wlan0 ip: $(ip -4 -br addr show wlan0 | awk '{print $3}')"
echo "display/gpu: $(ls /dev/dri | tr '\n' ' ') $(cat /sys/class/devfreq/5000000.gpu/cur_freq 2>&1)"
echo "cpufreq:    $(ls /sys/devices/system/cpu/cpu0/cpufreq 2>/dev/null | head -3 | tr '\n' ' ') gov=$(cat /sys/devices/system/cpu/cpu0/cpufreq/scaling_governor 2>&1 | head -1) cur0=$(cat /sys/devices/system/cpu/cpu0/cpufreq/scaling_cur_freq 2>&1) cur4=$(cat /sys/devices/system/cpu/cpu4/cpufreq/scaling_cur_freq 2>&1)"
echo "cpufreq-hw: $(sudo -n journalctl -k -b --no-pager | grep -c 'CPUFreq HW driver failed')  failure lines"
echo "userfaultfd: $(python3 -c "
import ctypes, os
libc = ctypes.CDLL(None, use_errno=True)
fd = libc.syscall(282, os.O_CLOEXEC | 1)   # __NR_userfaultfd on arm64 = 282, flags UFFD_USER_MODE_ONLY=1
print('works (fd %d)' % fd if fd >= 0 else 'ENOSYS/EPERM errno %d' % ctypes.get_errno())")"
echo "dmesg:      err $(sudo -n journalctl -k -b --no-pager -p err | wc -l), warn(WARNING:|BUG:|Oops|Call trace) $(sudo -n journalctl -k -b --no-pager | grep -vi ramoops | grep -cE 'WARNING:|BUG:|Oops|Call trace')"
echo "failed units: $(systemctl --failed --no-legend | wc -l) $(systemctl --failed --no-legend | awk '{print $2}' | tr '\n' ' ')"
echo "desktop:    rubisco-de $(systemctl is-active rubisco-de.service 2>&1)  compositor socket: $(ls /run/user/1000 | grep -c wayland-1)"
echo "cpu bench:  $(taskset -c 4 python3 -c "
import time
t=time.perf_counter(); x=0
for i in range(3000000): x+=i*i
print('%.2f s (3M loop on cpu4; ~10x slower than a 2.8 GHz core = no cpufreq)' % (time.perf_counter()-t))")"
REMOTE
echo "(saved $out)"

#!/bin/bash
# Makes the next crash diagnosable (docs/INTEGRATION.md 7.7): journald keeps its journal on disk and syncs every 5 s, and a boot-time unit copies what systemd-pstore
# archived (the console of the PREVIOUS boot: the panic text) into /var/log/rubisco-crashes/ under a name with the content hash, so the next boot cannot overwrite it.
#   tools/phone/crash-archive-setup.sh
set -euo pipefail
. "$(dirname "$0")/_common.sh"
phone 'sudo -n bash -s' <<'REMOTE'
set -e
mkdir -p /etc/systemd/journald.conf.d /var/log/rubisco-crashes
cat > /etc/systemd/journald.conf.d/rubisco-crash.conf <<'CONF'
# a crash must leave its last seconds on disk (the default syncs every 5 minutes)
[Journal]
Storage=persistent
SyncIntervalSec=5s
CONF
cat > /etc/rubisco-crash-archive.sh <<'SH'
#!/bin/sh
# copy the pstore files systemd-pstore archived (console/dmesg of the previous boot, if it crashed) to a place nothing overwrites
d=/var/log/rubisco-crashes
mkdir -p $d
for f in /var/lib/systemd/pstore/* /var/lib/systemd/pstore/*/*; do
	[ -f "$f" ] || continue
	h=$(sha256sum "$f" | cut -c1-12)
	n=$d/$(echo "$f" | sed 's|^/var/lib/systemd/pstore/||; s|/|_|g').$h
	[ -e "$n" ] && continue
	cp -p "$f" "$n"
	echo "boot $(cat /proc/sys/kernel/random/boot_id) kernel $(uname -r): archived $f as $n" >> $d/INDEX
done
SH
cat > /etc/systemd/system/rubisco-crash-archive.service <<'UNIT'
[Unit]
Description=Keep the pstore console of a crashed boot (rubisco)
After=systemd-pstore.service var.mount
Wants=systemd-pstore.service
RequiresMountsFor=/var/log

[Service]
Type=oneshot
ExecStart=/bin/sh /etc/rubisco-crash-archive.sh

[Install]
WantedBy=multi-user.target
UNIT
chcon -t systemd_unit_file_t /etc/systemd/system/rubisco-crash-archive.service
chcon -t etc_t /etc/rubisco-crash-archive.sh /etc/systemd/journald.conf.d/rubisco-crash.conf 2>/dev/null || true
systemctl daemon-reload
systemctl enable rubisco-crash-archive.service 2>&1 | tail -1
systemctl restart systemd-journald
systemctl start rubisco-crash-archive.service
ls -la /var/log/rubisco-crashes; cat /var/log/rubisco-crashes/INDEX 2>/dev/null
journalctl --header 2>/dev/null | head -0
REMOTE

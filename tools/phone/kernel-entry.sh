#!/bin/bash
# Test kernels on the OnePlus 6T WITHOUT touching the OS image or its default boot entry (docs/INTEGRATION.md 7.7). Everything is added next to the
# ostree entries and can be removed again; the default entry stays the first ostree one unless `default` is used on purpose.
#
#   tools/phone/kernel-entry.sh setup                       one-shot support in GRUB (custom.cfg) + the unit that overlays the test kernel's modules
#   tools/phone/kernel-entry.sh entry NAME KDIR INITRAMFS   install entry rbtest-NAME. KDIR = .../oneplus6t/usr/lib/modules/<kver> of the kernel build
#                                                           (vmlinuz + modules), INITRAMFS = the file tools/phone/kernel-initramfs.sh made for it
#   tools/phone/kernel-entry.sh oneshot NAME                boot rbtest-NAME on the NEXT boot only (grubenv next_entry, cleared by GRUB itself)
#   tools/phone/kernel-entry.sh default NAME|ostree         make rbtest-NAME the default (grubenv rbtest_default), or go back to the ostree order
#   tools/phone/kernel-entry.sh status                      entries, grubenv, running kernel
#   tools/phone/kernel-entry.sh remove NAME                 delete the entry and its files
# Why the modules are an overlay: the root is a read-only composefs; the test kernel has its own release string (e.g. 7.3.7-rubisco-uffd), so the OS's
# modules (vermagic 7.3.7-rubisco) can never be loaded into it by mistake, and rbtest-modules.service overlays /usr/lib/modules with the test kernel's
# tree only when the command line has rbtest_mods=NAME.
set -euo pipefail
. "$(dirname "$0")/_common.sh"
cmd=${1:-status}; shift || true
sshs() { ssh -o BatchMode=yes -o ConnectTimeout=10 "$PUSER@$PHONE" "$@"; }
# /boot is mounted read-only: writable only while a command that changes it runs
bootrw() { sshs 'sudo -n mount -o remount,rw /boot'; trap 'sshs "sync; sudo -n mount -o remount,ro /boot" || true' EXIT; }
case $cmd in setup|entry|oneshot|default|remove) bootrw ;; esac
case $cmd in
setup)
	sshs 'sudo -n bash -s' <<'REMOTE'
set -e
mkdir -p /var/lib/rbtest /boot/rbtest
cat > /boot/grub2/custom.cfg <<'GRUB'
# rbtest (rbandroid-services tools/phone/kernel-entry.sh): one-shot boot of a test entry, and an optional default override
if [ -n "${next_entry}" ]; then
  set default="${next_entry}"
  set next_entry=
  save_env next_entry
elif [ -n "${rbtest_default}" ]; then
  set default="${rbtest_default}"
fi
GRUB
cat > /etc/rbtest-mods.sh <<'SH'
#!/bin/sh
n=$(tr ' ' '\n' </proc/cmdline | sed -n 's/^rbtest_mods=//p')
mount -t overlay overlay -o lowerdir=/var/lib/rbtest/modules-$n:/usr/lib/modules /usr/lib/modules
SH
cat > /etc/systemd/system/rbtest-modules.service <<'UNIT'
[Unit]
Description=Overlay the modules of the TEST kernel (command line rbtest_mods=NAME)
DefaultDependencies=no
ConditionKernelCommandLine=rbtest_mods
RequiresMountsFor=/var/lib/rbtest
Before=systemd-udevd.service systemd-udev-trigger.service systemd-modules-load.service sysinit.target
After=systemd-remount-fs.service

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/bin/sh /etc/rbtest-mods.sh

[Install]
WantedBy=sysinit.target
UNIT
mkdir -p /etc/systemd/system/sysinit.target.wants
ln -sf /etc/systemd/system/rbtest-modules.service /etc/systemd/system/sysinit.target.wants/rbtest-modules.service
chcon -t systemd_unit_file_t /etc/systemd/system/rbtest-modules.service
chcon -t boot_t /boot/grub2/custom.cfg
systemctl daemon-reload
echo "setup done"; grub2-editenv list
REMOTE
	;;
entry)
	name=${1:?NAME}; kdir=$(realpath "${2:?KDIR}"); initrd=$(realpath "${3:?INITRAMFS}")
	kver=$(basename "$kdir"); [ -f "$kdir/vmlinuz" ] || die "no $kdir/vmlinuz"; [ -f "$initrd" ] || die "no $initrd"
	say "installing rbtest-$name ($kver) on $PHONE"
	sshs "sudo -n mkdir -p /boot/rbtest/$name /var/lib/rbtest/modules-$name/$kver && sudo -n chown rubisco /boot/rbtest/$name /var/lib/rbtest/modules-$name/$kver"
	cat "$kdir/vmlinuz" | sshs "cat > /boot/rbtest/$name/vmlinuz"
	cat "$initrd" | sshs "cat > /boot/rbtest/$name/initramfs.img"
	# modules: everything of the kernel directory but the kernel image and the device trees (the DTB stays the ESP's, shared by all entries)
	tar -C "$kdir" --exclude=vmlinuz --exclude=initramfs.img --exclude=dtb -cf - . | sshs "tar -C /var/lib/rbtest/modules-$name/$kver -xf - --no-same-owner"
	sshs "sudo -n bash -s" <<REMOTE
set -e
cd /var/lib/rbtest/modules-$name/$kver
chown -R root:root . /boot/rbtest/$name
chmod 755 /boot/rbtest/$name/vmlinuz; chmod 600 /boot/rbtest/$name/initramfs.img
chcon -R -t modules_object_t . ; for f in modules.*; do chcon -t modules_dep_t \$f; done
chcon -R -t boot_t /boot/rbtest
O=\$(sed -n 's/^options //p' /boot/loader/entries/ostree-2.conf | head -1)
F=\$(sed -n 's/^fdtdir //p' /boot/loader/entries/ostree-2.conf | head -1)
cat > /boot/loader/entries/rbtest-$name.conf <<CONF
title Rubisco TEST kernel $name ($kver)
version 0
options \$O rbtest_mods=$name panic=10
linux /boot/rbtest/$name/vmlinuz
initrd /boot/rbtest/$name/initramfs.img
fdtdir \$F
CONF
chcon -t boot_t /boot/loader/entries/rbtest-$name.conf
sha256sum /boot/rbtest/$name/vmlinuz | cut -c1-20
cat /boot/loader/entries/rbtest-$name.conf
REMOTE
	;;
oneshot) sshs "sudo -n grub2-editenv - set next_entry=rbtest-${1:?NAME}; sudo -n grub2-editenv - list" ;;
default)
	if [ "${1:?NAME|ostree}" = ostree ]; then sshs "sudo -n grub2-editenv - unset rbtest_default; sudo -n grub2-editenv - list"
	else sshs "sudo -n grub2-editenv - set rbtest_default=rbtest-$1; sudo -n grub2-editenv - list"; fi ;;
status) sshs 'uname -r; cat /proc/cmdline | tr " " "\n" | grep -E "rbtest|ostree=" ; sudo -n grub2-editenv - list; sudo -n ls /boot/loader/entries; findmnt /usr/lib/modules -o TARGET,FSTYPE 2>&1 | tail -1; systemctl is-enabled rbtest-modules.service' ;;
remove) n=${1:?NAME}; sshs "sudo -n rm -rf /boot/rbtest/$n /var/lib/rbtest/modules-$n /boot/loader/entries/rbtest-$n.conf; sudo -n grub2-editenv - unset next_entry rbtest_default; echo removed $n" ;;
*) die "usage: see the header" ;;
esac

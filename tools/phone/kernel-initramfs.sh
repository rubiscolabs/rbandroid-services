#!/bin/bash
# Makes the initramfs for a kernel tree the way rbimage/Containerfile.oneplus6t does (copy the tree over /usr, depmod, dracut with the image's own dracut
# settings), inside the phone image under qemu-user, rootless. For a kernel that is NOT installed by building the whole OS image.
#   tools/phone/kernel-initramfs.sh KERNEL_OUT/oneplus6t OUTDIR      (KERNEL_OUT/oneplus6t has usr/lib/modules/<kver>/)
set -euo pipefail
k=$(realpath "${1:?kernel dir (…/oneplus6t)}"); o=$(realpath -m "${2:?out dir}"); mkdir -p "$o"
export TMPDIR="${TMPDIR:-$(dirname "$0")/../../.work/tmp}"
podman run --rm --arch arm64 --security-opt label=disable -v "$k":/k:ro -v "$o":/out localhost/rubisco-oneplus6t:latest bash -c '
set -e
kver=$(ls /k/usr/lib/modules); echo "kver $kver"
rm -rf /usr/lib/modules/*
cp -a --no-preserve=ownership /k/usr/. /usr/
depmod -a "$kver"
mkdir -p /var/roothome
dracut --force --kver "$kver" "/out/initramfs-$kver.img"
cp "/usr/lib/modules/$kver/vmlinuz" "/out/vmlinuz-$kver"
ls -l /out'

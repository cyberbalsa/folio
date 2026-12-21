#!/bin/bash
set -euo pipefail
[[ -f /run/.containerenv && -d /build && -d /export ]]
export BR2_DL_DIR=/downloads/br
make -C /lab/source/buildroot O=/build BR2_EXTERNAL=/chroot pw1_chroot_defconfig
if [[ ${1:-} == sysroot ]]; then
    make -C /lab/source/buildroot O=/build BR2_EXTERNAL=/chroot BR2_JLEVEL=12 \
        toolchain host-cmake wayland wayland-protocols libxkbcommon pango dbus foot
    exit
fi
# Local packages must pick up edited source, not just their old completion stamps.
make -C /lab/source/buildroot O=/build BR2_EXTERNAL=/chroot pw1-tools-dirclean
make -C /lab/source/buildroot O=/build BR2_EXTERNAL=/chroot BR2_JLEVEL=10 > /export/chroot-build.log 2>&1 || {
    tail -40 /export/chroot-build.log; exit 1;
}
cp /build/images/rootfs.ext4.gz /build/images/rootfs.tar /build/images/rootfs.cpio.gz /build/images/rootfs.squashfs /export/
gzip -dc /export/rootfs.ext4.gz > /export/rootfs.ext4
gzip -dc /export/rootfs.cpio.gz > /export/rootfs.cpio
cp /build/.config /export/chroot.config
cd /export
for image in rootfs.ext4 rootfs.squashfs rootfs.tar rootfs.cpio; do
    (( $(stat -c %s "$image") < 512000000 )) || exit 1
done
sha256sum rootfs.ext4 rootfs.ext4.gz rootfs.squashfs rootfs.tar rootfs.cpio chroot.config >chroot.sha256

#!/bin/bash
# SPDX-License-Identifier: GPL-2.0-only
# Execute inside the builder container. Keep device data out of the image.
set -euo pipefail
export ARCH=arm TYPE=prod
cd /results
export CROSS_COMPILE=/lab/source/gcc48/bin/arm-linux-gnueabihf-
mkdir -p legacy module kernel
cp /config/legacy.config legacy/.config
cp /chainload/{Kbuild,handoff.c,transition.S} module/
km() { make -C /lab/source/lab126 O=/results/legacy HOSTCFLAGS="-O2 -fcommon" -j6 "$@"; }
km oldconfig </dev/null
km modules_prepare
km M=/results/module modules
modinfo -F vermagic module/pw1-chain.ko |grep '^2.6.31-rt11-lab126 mod_unload ARMv7'
cp module/pw1-chain.ko .
export CROSS_COMPILE=/build/host/bin/arm-linux-
export KBUILD_BUILD_USER=buildroot KBUILD_BUILD_HOST=buildroot KBUILD_BUILD_VERSION=1
export KBUILD_BUILD_TIMESTAMP='Sun Dec 20 17:00:00 UTC 2026'
${CROSS_COMPILE}gcc -static -Os -Wall -Wextra -Werror -o chain-client /chainload/client.c
cp /config/linux.config kernel/.config
cp /build/target/{bin/busybox,lib/libc.so,lib/libgcc_s.so.1} .
sha256sum system.sfs | cut -d' ' -f1 >folio-base
echo 7260 >folio-seconds
gcc -O2 -o /tmp/gen_init_cpio /kernel-source/usr/gen_init_cpio.c
/tmp/gen_init_cpio /config/initramfs.list >bringup.cpio
make -C /kernel-source O=/results/kernel -j10 olddefconfig zImage
cat >/tmp/board.dts <<'DTS'
#include "/chainload/display/ey21-folio.dts"
#include "/chainload/ey21-governors.dtsi"
DTS
${CROSS_COMPILE}gcc -E -nostdinc -undef -D__DTS__ -x assembler-with-cpp \
    -I/probe -I/kernel-source/arch/arm/boot/dts/nxp/imx -I/kernel-source/include \
    /tmp/board.dts >/tmp/board.pp
truncate -s 1572864 /tmp/blank
cat >>/tmp/board.pp <<'DTS'
&esdhc2 { status = "disabled"; };
&{/chosen} { folio,session-seconds = <0xf013ad1e>; };
&epdc { amazon,vcom-microvolt = <0xf013ca1b>; amazon,local-waveform = <0xf013ab1e>, /incbin/("/tmp/blank"); };
&i2c2 {
    battery@55 {
        compatible = "ti,bq27210";
        reg = <0x55>;
    };
};
DTS
dtc -q -I dts -O dtb -o bringup.dtb /tmp/board.pp
cat kernel/arch/arm/boot/zImage bringup.dtb >bringup.payload
(( $(stat -c %s bringup.payload) < 8388608 ))
# The destination address is 1 MiB aligned. head.S maps only two sections.
zbytes=$(stat -c %s kernel/arch/arm/boot/zImage)
(( (zbytes % 1048576) + $(stat -c %s bringup.dtb) <= 2097152 ))

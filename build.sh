#!/bin/bash
# Start with the corresponding source archives in sources/. See BUILD.md.
set -euo pipefail
cd "$(dirname "$0")"
root=$PWD
work=$PWD/.lab/work
out=$PWD/.lab/release
mkdir -p .lab/dl/br "$work/source" "$out"
unpack() {
    local dst="$work/source/$1"
    if [[ ! -d $dst ]]; then
        mkdir "$dst.tmp"
        tar -xf "sources/$2" --strip-components="$3" -C "$dst.tmp"
        mv "$dst.tmp" "$dst"
    fi
}
echo '2b4b29bcfed26948b654088aabbd7e5357691f66f0ba4864df63b2c00f054152  sources/gcc48.tar.xz' |sha256sum -c -
unpack gcc48 gcc48.tar.xz 1
unpack lab126 linux-2.6.31.tar.gz 0
unpack linux linux-6.18.69.tar.xz 1
unpack buildroot buildroot-2026.11.tar.xz 1
if [[ ! -d .lab/kernel-source ]]; then
    cp -a --reflink=auto "$work/source/linux" .lab/kernel-source
fi
python3 chainload/prepare-kernel.py "$work/source/linux" .lab/kernel-source --mmc-mode pio --ddr-wait --governors
python3 chainload/display/prepare.py "$work/source/linux" .lab/kernel-source
bash chroot/build-host.sh sysroot
bash chroot/build-host.sh
cp .lab/wayland-export/rootfs.squashfs "$out/system.sfs"
cp .lab/wayland-cargo/armv7-unknown-linux-musleabihf/release/folio-boot "$out/"
podman run --rm --pull=never --userns=keep-id --cap-drop=ALL --network=none \
    --security-opt=no-new-privileges --read-only --tmpfs /tmp:rw,exec,size=256m \
    -v "$work:/lab:ro,z" -v "$root/.lab/wayland-build:/build:ro,z" \
    -v "$root/chainload:/chainload:ro,z" -v "$root/config:/config:ro,z" \
    -v "$root/serial-kernel:/probe:ro,z" -v "$root/.lab/kernel-source:/kernel-source:ro,z" \
    -v "$out:/results:rw,z" localhost/pw1-lab:trixie bash /chainload/build-release.sh
(
    cd "$out"
    truncate -s 128M data.ext4
    mke2fs -q -F -t ext4 -m 0 -b 4096 -L folio-state -E lazy_itable_init=0,lazy_journal_init=0 data.ext4
    e2fsck -fn data.ext4
    sha256sum data.ext4 >state.sha256
    gzip -fn -3 data.ext4
)
bash kual/build.sh "$out"
python3 kual/notices.py sources "$out/LICENSES.txt"
python3 kual/package.py "$out" dist/Folio-EY21.zip

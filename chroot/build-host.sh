#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."
root=$PWD
work="$root/.lab/work"
output="$root/.lab/wayland-export"
mkdir -p "$root/.lab/wayland-build" "$output"
chmod +x "$root/chroot/package-catalog.sh"
if [[ ${1:-} == sysroot ]]; then
    podman run --rm --pull=never --userns=keep-id --cap-drop=ALL \
        --security-opt=no-new-privileges --read-only --network=pasta \
        --memory=9g --cpus=12 --pids-limit=1024 --tmpfs /tmp:rw,exec,size=512m \
        -v "$work:/lab:ro,z" -v "$root/chroot:/chroot:ro,z" \
        -v "$root/.lab/wayland-build:/build:rw,z" -v "$root/.lab/dl:/downloads:rw,z" \
        -v "$output:/export:rw,z" localhost/pw1-lab:trixie bash /chroot/build.sh sysroot
    exit
fi
bash tablet/build-arm.sh lint
bash tablet/build-arm.sh build
mkdir -p "$output/icons"
for icon in tablet/icons/*.svg; do
    name=$(basename "$icon" .svg)
    .lab/rust/cargo/bin/resvg "$icon" "$output/icons/folio-$name.png"
done
podman run --rm --pull=never --userns=keep-id --cap-drop=ALL \
    --security-opt=no-new-privileges --read-only --network=pasta \
    --memory=7g --cpus=10 --pids-limit=768 --tmpfs /tmp:rw,exec,size=512m \
    -v "$work:/lab:ro,z" -v "$root/chroot:/chroot:ro,z" \
    -v "$root/chainload:/chainload:ro,z" \
    -v "$root/tablet:/tablet:ro,z" \
    -v "$root/.lab/wayland-cargo/armv7-unknown-linux-musleabihf/release:/arm:ro,z" \
    -v "$root/.lab/wayland-build:/build:rw,z" -v "$root/.lab/dl:/downloads:rw,z" \
    -v "$output:/export:rw,z" localhost/pw1-lab:trixie bash /chroot/build.sh

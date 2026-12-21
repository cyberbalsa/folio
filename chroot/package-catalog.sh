#!/bin/bash
# Runs against Buildroot's per-image copy after stripping.
set -euo pipefail
root=$(realpath "$1")
[[ -d $root/usr/bin && $root != / ]]
[[ $root == /build/build/buildroot-fs/*/target ]]
# Drop any diagnostic cached in an incremental Buildroot target.
rm -f "$root/usr/sbin/pw1-panel-test"
feed=$root/usr/share/folio/packages
cp -a /tablet/root/. "$root/"
# The clock uses POSIX time. Retain the city database and omit leap-second duplicates.
if [[ -d $root/usr/share/zoneinfo/right ]]; then
    rm -rf -- "$root/usr/share/zoneinfo/right"
fi
install -d "$root/usr/share/pixmaps" "$root/usr/share/folio"
install -m 0644 /tablet/protocol/folio-eink-v1.xml "$root/usr/share/folio/"
install -m 0755 /arm/folioctl "$root/usr/bin/"
install -m 0644 /export/icons/*.png "$root/usr/share/pixmaps/"
for app in home packages compositor reader session settings status navigation keyboard; do
    install -m 0755 "/arm/folio-$app" "$root/usr/bin/"
done
for item in lua nano; do install -m 0644 "/tablet/catalog/org.folio.$item.desktop" "$root/usr/share/applications/"; done
rm -f "$root/usr/share/applications/foot.desktop" "$root/usr/share/applications/foot-server.desktop" "$root/usr/share/applications/footclient.desktop"
mkdir -p "$root/usr/local/share/applications"
install -d -m 0755 "$root/var/lib/opkg" "$root/usr/lib/opkg" "$root/var/cache" "$root/var/log"
mkdir -p "$feed" "$root/etc/opkg"
printf 'arch all 1\narch armv7hf 10\ndest root /\n' >"$root/etc/opkg/tablet.conf"
package() (
    name=$1 version=$2 description=$3
    shift 3
    tmp=$(mktemp -d)
    trap 'rm -rf -- "$tmp"' EXIT
    mkdir "$tmp/data" "$tmp/meta"
    for file in "$@"; do
        [[ $file == usr/* && -e $root/$file ]]
        mkdir -p "$tmp/data/$(dirname "$file")"
        mv "$root/$file" "$tmp/data/$file"
    done
    cd "$tmp"
    printf '2.0\n' >debian-binary
    cat >meta/control <<EOF
Package: $name
Version: $version
Architecture: armv7hf
Maintainer: Tablet image builder
Description: $description
EOF
    for part in control:meta data:data; do
        tar --format=gnu --sort=name --owner=0 --group=0 --mtime=@0 \
            -C "${part#*:}" -cf - . | gzip -n -9 >"${part%:*}.tar.gz"
    done
    ar crD "$feed/$name.ipk" debian-binary control.tar.gz data.tar.gz
)
# Versions pinned by this project's Buildroot 2026.11 tree.
package nano 9.2 "Text editor" usr/bin/nano usr/share/applications/org.folio.nano.desktop
package pv 1.10.5 "Pipe progress and speed" usr/bin/pv
package lua 5.4.9 "Lua interpreter and compiler" \
    usr/bin/lua usr/bin/luac usr/lib/liblua.so usr/lib/liblua.so.5.4.9 usr/share/applications/org.folio.lua.desktop
(cd "$feed"; sha256sum *.ipk >SHA256SUMS)

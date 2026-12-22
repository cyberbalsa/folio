#!/bin/bash
# Runs against Buildroot's per-image copy after stripping.
set -euo pipefail
root=$(realpath "$1")
[[ -d $root/usr/bin && $root != / ]]
[[ $root == /build/build/buildroot-fs/*/target ]]
# Drop any diagnostic cached in an incremental Buildroot target.
rm -f "$root/usr/sbin/pw1-panel-test"
feed=$root/usr/share/folio/packages
opkg_db=$root/var/lib/opkg
cp -a /tablet/root/. "$root/"
# The clock uses POSIX time. Retain the city database and omit leap-second duplicates.
if [[ -d $root/usr/share/zoneinfo/right ]]; then
    rm -rf -- "$root/usr/share/zoneinfo/right"
fi
install -d "$root/usr/share/pixmaps" "$root/usr/share/folio"
install -m 0644 /tablet/protocol/folio-eink-v1.xml "$root/usr/share/folio/"
install -m 0755 /arm/folioctl "$root/usr/bin/"
install -m 0644 /export/icons/*.png "$root/usr/share/pixmaps/"
for app in home packages compositor reader session settings status navigation keyboard notes files sketch opds clock browser; do
    install -m 0755 "/arm/folio-$app" "$root/usr/bin/"
done
for item in lua nano; do install -m 0644 "/tablet/catalog/org.folio.$item.desktop" "$root/usr/share/applications/"; done
rm -f "$root/usr/share/applications/foot.desktop" "$root/usr/share/applications/foot-server.desktop" "$root/usr/share/applications/footclient.desktop"
mkdir -p "$root/usr/local/share/applications"
install -d -m 0755 "$opkg_db" "$opkg_db/info" "$root/usr/lib/opkg" "$root/var/cache" "$root/var/log" \
    "$root/mnt/kindle-books" "$root/mnt/kindle-notes" "$root/mnt/kindle-downloads" "$root/mnt/kindle-docs"
mkdir -p "$feed" "$root/etc/opkg"
printf 'arch all 1\narch armv7hf 10\ndest root /\n' >"$root/etc/opkg/tablet.conf"
: >"$feed/CATALOG"
: >"$opkg_db/status"
build_ipk() (
    mode=$1 name=$2 version=$3 description=$4
    shift 4
    tmp=$(mktemp -d)
    trap 'rm -rf -- "$tmp"' EXIT
    mkdir "$tmp/data" "$tmp/meta"
    installed_size=0
    for file in "$@"; do
        [[ $file == usr/* && -e $root/$file ]]
        mkdir -p "$tmp/data/$(dirname "$file")"
        if [[ $mode == installed ]]; then
            installed_size=$(( installed_size + $(stat -c %s "$root/$file") ))
            cp -a "$root/$file" "$tmp/data/$file"
        else
            mv "$root/$file" "$tmp/data/$file"
        fi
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
    rm -f "$feed/$name.ipk"
    ar crD "$feed/$name.ipk" debian-binary control.tar.gz data.tar.gz
    printf '%s|%s|%s\n' "$name" "$version" "$description" >>"$feed/CATALOG"
    if [[ $mode == installed ]]; then
        install -m 0644 meta/control "$opkg_db/info/$name.control"
        printf '/%s\n' "$@" | LC_ALL=C sort >"$opkg_db/info/$name.list"
        chmod 0644 "$opkg_db/info/$name.list"
        cat >>"$opkg_db/status" <<EOF
Package: $name
Version: $version
Status: install user installed
Architecture: armv7hf
Installed-Size: $installed_size

EOF
    fi
)
package() {
    build_ipk optional "$@"
}
package_installed() {
    build_ipk installed "$@"
}
# Versions pinned by this project's Buildroot 2026.11 tree.
package nano 9.2 "Text editor" usr/bin/nano usr/share/applications/org.folio.nano.desktop
package pv 1.10.5 "Pipe progress and speed" usr/bin/pv
package lua 5.4.9 "Lua interpreter and compiler" \
    usr/bin/lua usr/bin/luac usr/lib/liblua.so usr/lib/liblua.so.5.4.9 usr/share/applications/org.folio.lua.desktop
# Modular Folio userspace apps, kept installed and pre-registered in opkg.
package_installed folio-reader 0.2.0 "E-book, CBZ and PDF reader" \
    usr/bin/folio-reader usr/share/applications/org.folio.reader.desktop usr/share/pixmaps/folio-reader.png
package_installed folio-notes 0.2.0 "Markdown and text notebook" \
    usr/bin/folio-notes usr/share/applications/org.folio.notes.desktop usr/share/pixmaps/folio-notes.png
package_installed folio-files 0.2.0 "Touch file manager and viewer" \
    usr/bin/folio-files usr/share/applications/org.folio.files.desktop usr/share/pixmaps/folio-files.png
package_installed folio-sketch 0.2.0 "Fast e-ink touch whiteboard" \
    usr/bin/folio-sketch usr/share/applications/org.folio.sketch.desktop usr/share/pixmaps/folio-sketch.png
package_installed folio-opds 0.2.0 "Wireless OPDS book catalog" \
    usr/bin/folio-opds usr/share/applications/org.folio.opds.desktop usr/share/pixmaps/folio-opds.png
package_installed folio-clock 0.2.0 "Desk clock and reading timer" \
    usr/bin/folio-clock usr/share/applications/org.folio.clock.desktop usr/share/pixmaps/folio-clock.png
browser_files=(
    usr/bin/folio-browser
    usr/share/applications/org.folio.browser.desktop
    usr/share/pixmaps/folio-browser.png
)
if [[ -e $root/usr/lib/folio/netsurf-folio ]]; then
    browser_files+=(usr/lib/folio/netsurf-folio)
fi
if [[ -d $root/usr/share/netsurf ]]; then
    while IFS= read -r rel; do
        browser_files+=("$rel")
    done < <(cd "$root" && find usr/share/netsurf \( -type f -o -type l \) | LC_ALL=C sort)
fi
package_installed folio-browser 0.2.0 "Sandboxed touch web browser (NetSurf 3.11)" \
    "${browser_files[@]}"
if [[ -d /downloads/opendyslexic ]]; then
    install -d -m 0755 "$root/usr/share/fonts/opendyslexic"
    for font in /downloads/opendyslexic/OpenDyslexic-*.otf; do
        if [[ -f $font ]]; then
            install -m 0644 "$font" "$root/usr/share/fonts/opendyslexic/"
        fi
    done
fi
# Ensure unprivileged UID 65534 (sandboxed NetSurf) can traverse system dirs and read fonts/TLS certs.
chmod 0755 "$root/etc" "$root/usr" "$root/usr/lib" "$root/usr/share" 2>/dev/null || true
if [[ -d $root/usr/share/fonts ]]; then
    find "$root/usr/share/fonts" -type d -exec chmod 0755 {} +
    find "$root/usr/share/fonts" -type f -exec chmod 0644 {} +
fi
if [[ -d $root/etc/ssl ]]; then
    find "$root/etc/ssl" -type d -exec chmod 0755 {} +
    find "$root/etc/ssl" -type f -exec chmod 0644 {} +
fi
cp "$opkg_db/status" "$feed/status.seed"
chmod 0644 "$feed/CATALOG" "$feed/status.seed" "$opkg_db/status"
(cd "$feed"; LC_ALL=C sha256sum *.ipk >SHA256SUMS)

#!/bin/bash
# Host-only smoke test. Run against the finished Buildroot export.
set -euo pipefail
cd "$(dirname "$0")/.."
root=$(mktemp -d "$PWD/.lab/folio-test.XXXXXXXX")
trap 'rm -rf -- "$root"' EXIT
tar -xf .lab/wayland-export/rootfs.tar -C "$root" --exclude='./dev/*'
readelf=.lab/wayland-build/host/bin/arm-linux-readelf
# QEMU can execute NEON even though this i.MX50 cannot. Check the ELF tags
# separately on graphics and PDF/image libraries that Buildroot may configure
# for NEON.
check_no_neon() {
    local library=$1
    local attrs
    attrs=$("$readelf" -A "$library")
    grep -q 'Tag_FP_arch: VFPv3' <<<"$attrs"
    if grep -q 'Tag_Advanced_SIMD_arch' <<<"$attrs"; then
        echo "Unexpected SIMD requirement in $library" >&2
        exit 1
    fi
}
for library in "$root"/usr/lib/{libpng16.so.16,libpixman-1.so.0}; do
    check_no_neon "$library"
done
shopt -s nullglob
for library in "$root"/usr/lib/libjpeg.so* "$root"/usr/lib/libturbojpeg.so* "$root"/usr/lib/libmupdf.so*; do
    [[ -f $library && ! -L $library ]] || continue
    check_no_neon "$library"
done
if [[ -f "$root/usr/bin/mutool" ]]; then
    check_no_neon "$root/usr/bin/mutool"
fi
shopt -u nullglob
timeout 70 podman unshare bwrap --unshare-pid --unshare-net --unshare-ipc \
    --cap-add CAP_SETGID --cap-add CAP_SETUID --cap-add CAP_CHOWN --die-with-parent \
    --bind "$root" / --tmpfs /run --tmpfs /tmp --proc /proc --dev /dev \
    --clearenv --setenv HOME /root --setenv PATH /bin:/sbin:/usr/bin:/usr/sbin \
    --setenv WAYLAND_DISPLAY wayland-0 --setenv XDG_RUNTIME_DIR /run/user/0 /bin/sh -ec '
mkdir -p /run/user/0 /var/log
chmod 700 /run/user/0
for pattern in "" ":family=system-ui" ":family=sans-serif" serif "Times:bold" Helvetica MissingFamily; do
    test "$(fc-match -f "%{family[0]}" "$pattern")" = "Atkinson Hyperlegible Next"
done
for pattern in monospace fixed Courier ":family=ui-monospace" "monospace:italic"; do
    test "$(fc-match -f "%{family[0]}" "$pattern")" = "Atkinson Hyperlegible Mono"
done
test "$(fc-match -f "%{family[0]}" "Atkinson Hyperlegible")" = "Atkinson Hyperlegible"
test "$(fc-match -f "%{family[0]}" "Liberation Serif")" = "Liberation Serif"
grep -q "font=Atkinson Hyperlegible Mono" /etc/xdg/foot/foot.ini
test -z "${DISPLAY:-}"
test ! -e /usr/bin/Xwayland
test ! -e /usr/bin/Xvfb
test ! -e /usr/lib/libX11.so.6
test "$(busybox --list | wc -l)" -ge 400
test -x /usr/sbin/ntpd
test -f /usr/share/zoneinfo/America/New_York
echo "Font defaults passed"
FOLIO_SESSION_LIMIT=7200 folio-session >/tmp/session.log 2>&1 &
for n in $(seq 1 30); do
    test -f /run/user/0/folio/started && break
    sleep 1
done
test -f /run/user/0/folio/started || { cat /tmp/session.log; exit 1; }
sleep 2
wayland-info >/tmp/protocols
grep -q folio_eink_manager_v1 /tmp/protocols
grep -q xdg_wm_base /tmp/protocols
rt=/run/user/0/folio
snapshot() {
    rm -f "$rt/screen.pgm"
    folioctl capture
    for attempt in $(seq 1 30); do
        if test -e "$rt/screen.pgm" && test "$(wc -c <"$rt/screen.pgm")" -eq 776208; then
            cp "$rt/screen.pgm" "/tmp/$1.pgm"
            return
        fi
        sleep 0.2
    done
    tail -12 /tmp/session.log
    exit 1
}
snapshot home
folioctl "{\"tap\":[645,580]}"
sleep 3
snapshot settings
folioctl "{\"tap\":[540,858]}"
sleep 1
snapshot return_page
! cmp -s /tmp/settings.pgm /tmp/return_page.pgm || exit 1
test ! -e "$rt/return-to-kindle"
folioctl "{\"tap\":[385,790]}"
sleep 1
test ! -e "$rt/return-to-kindle"
folioctl "{\"tap\":[540,858]}"
sleep 1
folioctl "{\"tap\":[382,690]}"
sleep 1
test -f "$rt/return-to-kindle" || { tail -20 /tmp/session.log; exit 1; }
rm -f "$rt/return-to-kindle"
folioctl "{\"tap\":[630,99]}"
sleep 1
folioctl "{\"tap\":[350,320]}"
sleep 1
snapshot wake_choices
! cmp -s /tmp/settings.pgm /tmp/wake_choices.pgm || exit 1
folioctl close
sleep 1
folioctl sleep
sleep 2
snapshot sleep
! cmp -s /tmp/home.pgm /tmp/sleep.pgm || exit 1
folioctl "{\"tap\":[250,500]}"
sleep 1
snapshot wake
! cmp -s /tmp/sleep.pgm /tmp/wake.pgm || exit 1
folioctl "{\"tap\":[320,320]}"
sleep 3
snapshot reader
folioctl "{\"fullscreen\":true}"
sleep 1
snapshot full
! cmp -s /tmp/reader.pgm /tmp/full.pgm || exit 1
if grep -q "Optional e-paper hints unavailable" /tmp/session.log; then cat /tmp/session.log; exit 1; fi
folioctl home
sleep 1
folioctl "{\"tap\":[285,585]}"
sleep 3
pidof foot
pidof folio-keyboard
folioctl "{\"tap\":[568,681]}"
sleep 1
folioctl "{\"tap\":[189,754]}"
sleep 1
snapshot typing
folioctl "{\"tap\":[701,827]}"
sleep 2
snapshot output
grep -q "Partial " /tmp/session.log
! cmp -s /tmp/typing.pgm /tmp/output.pgm || exit 1
folioctl close
sleep 2
if pidof folio-keyboard; then exit 1; fi
test -x /usr/bin/mutool
test -x /usr/bin/folio-notes
test -f /usr/share/applications/org.folio.notes.desktop
for app in files sketch opds clock browser; do
    test -x "/usr/bin/folio-$app"
    test -f "/usr/share/applications/org.folio.$app.desktop"
done
test -d /mnt/kindle-downloads
test -x /usr/sbin/folio-transfer
test -f /usr/share/folio/packages/CATALOG
folio-packages install nano
test -x /usr/bin/nano
test -f /usr/share/applications/org.folio.nano.desktop
folio-packages remove nano
test ! -e /usr/bin/nano
echo "Home, capture and Opkg passed"
'

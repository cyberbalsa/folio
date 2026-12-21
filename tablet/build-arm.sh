#!/bin/bash
# Use the project's own rustup installation and the Buildroot musl sysroot.
set -euo pipefail
cd "$(dirname "$0")/.."
export CARGO_HOME=$PWD/.lab/rust/cargo RUSTUP_HOME=$PWD/.lab/rust/rustup
export PATH=$CARGO_HOME/bin:$PATH
export target=armv7-unknown-linux-musleabihf
export host=$PWD/.lab/wayland-build/host
export sysroot=$host/arm-buildroot-linux-musleabihf/sysroot
export CFLTK_WAYLAND_ONLY=1
export LD_LIBRARY_PATH="$host/lib:${LD_LIBRARY_PATH:-}"
export PKG_CONFIG=/usr/bin/pkg-config
export PATH="$host/bin:$PATH"
# fltk-sys 1.5.24 emits this unused library even for Wayland-only Pango.
export CARGO_TARGET_ARMV7_UNKNOWN_LINUX_MUSLEABIHF_LINKER=$PWD/tablet/link-arm.sh
chmod +x "$CARGO_TARGET_ARMV7_UNKNOWN_LINUX_MUSLEABIHF_LINKER"
export CARGO_TARGET_ARMV7_UNKNOWN_LINUX_MUSLEABIHF_RUSTFLAGS="-C target-feature=-crt-static"

export CARGO_TARGET_DIR=$PWD/.lab/wayland-cargo
mkdir -p "$CARGO_TARGET_DIR"
mkdir -p "$CARGO_TARGET_DIR/bin"
for tool in gcc g++; do
    printf '#!/bin/sh\nexec "%s/bin/arm-linux-%s" "$@"\n' "$host" "$tool" >"$CARGO_TARGET_DIR/bin/musl-$tool"
    chmod +x "$CARGO_TARGET_DIR/bin/musl-$tool"
done
export PATH="$CARGO_TARGET_DIR/bin:$PATH"
export CMAKE_TOOLCHAIN_FILE="$CARGO_TARGET_DIR/arm.cmake"
cat >"$CMAKE_TOOLCHAIN_FILE" <<EOF
set(PKG_CONFIG_EXECUTABLE "/usr/bin/pkg-config" CACHE FILEPATH "" FORCE)
set(CMAKE_C_COMPILER "$host/bin/arm-linux-gcc" CACHE FILEPATH "" FORCE)
set(CMAKE_CXX_COMPILER "$host/bin/arm-linux-g++" CACHE FILEPATH "" FORCE)
include("$host/share/buildroot/toolchainfile.cmake")
EOF
export CFLTK_TOOLCHAIN="$CMAKE_TOOLCHAIN_FILE"
export CMAKE_POLICY_VERSION_MINIMUM=3.5
export CMAKE="$host/bin/cmake"
export CC_armv7_unknown_linux_musleabihf="$host/bin/arm-linux-gcc"
export CXX_armv7_unknown_linux_musleabihf="$host/bin/arm-linux-g++"
export AR_armv7_unknown_linux_musleabihf="$host/bin/arm-linux-ar"
export PKG_CONFIG_ALLOW_CROSS=1
export PKG_CONFIG_SYSROOT_DIR="$sysroot"
export PKG_CONFIG_LIBDIR="$sysroot/usr/lib/pkgconfig:$sysroot/usr/share/pkgconfig"
cd tablet
case ${1:-build} in
    fetch) cargo fetch --target "$target" ;;
    check) cargo check --release -p folio-compositor --target "$target" ;;
    build) cargo build --release --target "$target" -j6 ;;
    fmt) cargo fmt --all ;;
    lint) cargo fmt --check --all && cargo clippy --release --target "$target" --all-targets -- -D warnings ;;
    test)
        export CARGO_TARGET_ARMV7_UNKNOWN_LINUX_MUSLEABIHF_RUNNER="qemu-arm-static -L $sysroot"
        cargo test --release --target "$target" -j6 ;;
    *) echo "Unknown operation: $1" >&2; exit 2 ;;
esac

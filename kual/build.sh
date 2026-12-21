#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."
export CARGO_HOME=$PWD/.lab/rust/cargo RUSTUP_HOME=$PWD/.lab/rust/rustup
export PATH=$CARGO_HOME/bin:$PATH
export CARGO_TARGET_DIR=$PWD/.lab/loader-build
export CARGO_TARGET_ARMV7_UNKNOWN_LINUX_MUSLEABIHF_LINKER=$PWD/.lab/wayland-build/host/bin/arm-linux-gcc
export CARGO_TARGET_ARMV7_UNKNOWN_LINUX_MUSLEABIHF_RUSTFLAGS="-C target-feature=+crt-static"
target=armv7-unknown-linux-musleabihf
cd "$1"
out=$PWD
hash() { sha256sum "$1" | cut -d' ' -f1; }
export FOLIO_BASE=$(hash system.sfs) FOLIO_STATE=$(cut -d' ' -f1 state.sha256)
export FOLIO_GZ=$(hash data.ext4.gz) FOLIO_KERNEL=$(hash bringup.payload)
export FOLIO_MODULE=$(hash pw1-chain.ko) FOLIO_CLIENT=$(hash chain-client)
test "$FOLIO_BASE" = "$(cat folio-base)"
cd "$OLDPWD/kual"
cargo fmt --check
cargo clippy --target "$target" --all-targets -- -D warnings
cargo test
cargo build --release --target "$target"
cp "$CARGO_TARGET_DIR/$target/release/folio-loader" "$out/"
file "$out/folio-loader"
! readelf -d "$out/folio-loader" | grep -q NEEDED
if [[ ${2:-} == test ]]; then
    cargo build --release --locked --target x86_64-unknown-linux-gnu
    python3 package.py "$out" "$out/fixture.zip"
    python3 test-archive.py "$out/fixture.zip" "$CARGO_TARGET_DIR/x86_64-unknown-linux-gnu/release/folio-loader"
fi

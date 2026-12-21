# Building the EY21 preview

Use a Linux x86-64 host with rootless Podman, Python 3, Bash, coreutils, tar, e2fsprogs, clang, pkg-config, ninja, rustup and normal C/C++ build tools. The release used Rust 1.100.1 and a Debian trixie container. Reserve about 20 GiB for source and build directories. The build runs without a Kindle.

Put all six source archives from the release (Linux 6.18.69, Amazon Linux 2.6.31, Buildroot 2026.11, musl 1.2.6, buildroot-packages and rust-packages) in `sources/` using their original filenames. The legacy kernel archive is the inner linux-2.6.31.tar.gz published in Amazon's 5.6.1.1 GPL bundle. The old stock module compiler is needed only on the host. The driver and device tree are prepared in a disposable copy of Linux.

```sh
mkdir -p sources .lab/dl/br
curl -fL https://mirror.twds.com.tw/armbian-dl/_toolchain/gcc-linaro-arm-linux-gnueabihf-4.8-2014.04_linux.tar.xz -o sources/gcc48.tar.xz
# build.sh verifies the pinned SHA-256 before extraction.
podman build -t localhost/pw1-lab:trixie -f Containerfile .
export CARGO_HOME="$PWD/.lab/rust/cargo" RUSTUP_HOME="$PWD/.lab/rust/rustup"
mkdir -p "$CARGO_HOME/bin"
for tool in rustup rustc rustdoc cargo cargo-clippy clippy-driver rustfmt cargo-fmt; do
    ln -sf "$(command -v rustup)" "$CARGO_HOME/bin/$tool"
done
export PATH="$CARGO_HOME/bin:$PATH"
rustup toolchain install 1.100.1 --profile minimal --component clippy,rustfmt --target armv7-unknown-linux-musleabihf
rustup default 1.100.1
cargo install resvg --locked
bash build.sh
```

The result is `dist/Folio-EY21.zip`. The build needs network access for tools and dependencies. Use a fresh checkout when changing toolchains or Buildroot package selection. Do not reuse a release loader with a different kernel or base. The loader embeds hashes for every binary component. New ext4 images have their own UUID and timestamps.

## Source layout

* `tablet/` contains the Rust workspace, Wayland protocol, desktop entries, font notices and default settings. The compositor uses Smithay. The GUI clients use the FLTK Wayland backend. The ARM linker wrapper removes an unused PangoXft link argument.
* `chroot/` is a Buildroot external tree. `package-catalog.sh` assembles local IPKs from the built packages. Buildroot downloads the specified Bootlin ARM musl toolchain. The release's buildroot-packages archive contains the target sources and manifest from Buildroot legal-info, excluding the external compiler. The separate rust-packages archive contains the Cargo vendor tree for both workspaces.
* `chainload/build-release.sh` builds the stock module and client, minimal initramfs, Linux and blank device tree. See `config/` for both kernel configurations and the complete initramfs file list. The KUAL profile contains no development console over USB.
* `kual/` builds a static ARM loader, checks package consistency and writes an allowlisted ZIP. The menu's check operation stops before module insertion. For development, the loader also accepts `stage` to insert the module with jumping disabled, verify RAM readback, clear staging and unload.
* The public build assembles the same source components as the development build. Paths and timestamps can change binary hashes.

## Testing

```sh
bash tablet/build-arm.sh lint
bash tablet/build-arm.sh test
bash kual/build.sh .lab/release test
# Requires registered qemu-arm-static binfmt and bubblewrap
bash tablet/test-image.sh
```

The loader build runs rustfmt, Clippy and host tests before producing the ARM executable. The optional test argument checks the host build of the same loader in an isolated synthetic stock filesystem. It tests battery refusal, missing calibration, a valid WBF/WRF pair, new and existing state files and a corrupt kernel. It cannot reach the hardware. The image test runs the desktop against a simulated panel and exercises the package manager and return controls. On hardware start with Check installation and the five-minute trial. Verify automatic stock recovery before using the longer session.

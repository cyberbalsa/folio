FROM docker.io/library/debian:trixie-slim@sha256:110eb7328fd5fe79e6ffe98b9049db1d444f645f6978f5b3575aefdf998d4dea

# Cross build tools run inside a rootless container. Never pass host devices.
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    bc bison build-essential ca-certificates cpio device-tree-compiler dosfstools \
    e2fsprogs file flex gcc-arm-linux-gnueabihf git kmod libarchive-dev \
    libc6-dev-armhf-cross libelf-dev libfdt-dev libglib2.0-dev libgmp-dev \
    libpixman-1-dev libslirp-dev libssl-dev meson mtools nettle-dev ninja-build \
    pkg-config python3 python3-setuptools python3-venv python3-wheel ripgrep \
    shellcheck u-boot-tools xz-utils zlib1g-dev zstd \
    && apt-get clean
RUN DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    libc6-i386 lib32stdc++6 lib32z1 && apt-get clean
RUN DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    curl gawk gdb-multiarch locales patch perl rsync unzip wget bzip2 \
    && apt-get clean
RUN DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    netpbm && apt-get clean
WORKDIR /lab

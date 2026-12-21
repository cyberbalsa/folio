#!/bin/bash
set -euo pipefail
args=()
for arg in "$@"; do
    [[ $arg == -lpangoxft-1.0 ]] || args+=("$arg")
done
exec "$host/bin/arm-linux-gcc" "${args[@]}"

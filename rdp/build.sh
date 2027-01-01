#!/usr/bin/env bash
# Build from the vendored protocol definitions using the system development packages.
set -euo pipefail
cd "$(dirname "$0")"
packages=(freerdp-shadow3 winpr3 pangocairo libsystemd libpulse-simple wayland-client)
cflags=$(pkg-config --cflags "${packages[@]}" | sed -E 's/(^| )-I/\1-isystem /g')
libs=$(pkg-config --libs "${packages[@]}")
mkdir -p build
sources=()
for xml in proto/*.xml; do
    name=${xml##*/}
    base=build/${name%.xml}
    wayland-scanner client-header "$xml" "$base.h"
    wayland-scanner private-code "$xml" "$base.c"
    sources+=("$base.c")
done

# shellcheck disable=SC2086
"${CC:-cc}" -O2 -g -Wall -Wextra -Wno-unused-parameter -Wno-missing-field-initializers \
    -Wno-sign-compare -fstack-protector-strong -fstack-clash-protection -D_FORTIFY_SOURCE=3 \
    -D_GNU_SOURCE -fPIE -pie -Wl,-z,relro,-z,now -Isrc -Ibuild $cflags \
    -o "${1:-niri-rdp}" src/*.c "${sources[@]}" $libs -lpam -pthread -lm -ldl

#!/bin/bash
# build.sh : makes ../src/yuv.ptx.h from yuv.c. Needs clang, and only after a change of yuv.c.
cd "$(dirname "$0")"
clang --target=nvptx64-nvidia-cuda -march=sm_50 -O3 -S -nostdlib -ffreestanding -x c yuv.c -o - | sed 's/[[:space:]]*\/\/.*//; /^[[:space:]]*$/d; s/"/\\"/g; s/^/"/; s/$/\\n"/' > ../src/yuv.ptx.h

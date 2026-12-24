#!/bin/bash
# From the repository root. Optional first argument is a text file of peaks.
set -euo pipefail
work=$(mktemp -d /private/tmp/winmac-measure.XXXXXXXX)
trap 'rm -f "$work"/{pad,settings}; rmdir "$work"' EXIT
/usr/bin/clang -arch arm64 -arch x86_64 -mmacosx-version-min=15.0 -O2 -fobjc-arc -Wall -Werror \
    tools/metal/bridge/bench-dualsense.m -framework AppKit -framework QuartzCore \
    -framework CoreHaptics -framework CoreAudio -framework GameController -o "$work/pad"
export CLANG_MODULE_CACHE_PATH="$PWD/target/launcher-cache"
swiftc -O -D BENCH tools/macos/launcher/Launch.swift tools/macos/tests/Launcher.swift -o "$work/settings"
# Objective-C columns: name, wall ns/op, CPU ns/op, net bytes and blocks.
# Callback columns: name, median, p95, p99 (ns) and an output checksum.
# Swift columns: name, wall ns/op and a result checksum.
for i in {1..5}; do
    for arch in arm64 x86_64; do
        /usr/bin/arch -"$arch" "$work/pad" < "${1:-/dev/null}" 2>/dev/null | sed "s/^/$arch /"
    done
    "$work/settings" | sed 's/^/settings /'
done

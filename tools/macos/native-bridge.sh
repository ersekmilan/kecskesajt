#!/bin/sh
# Checks the Metal library the native shader preparation loads:
#   tools/macos/native-bridge.sh .../target/<bridge>/arm64-unix/winmac_metal.dylib
# A bridge folder holds the library twice, for Wine (x86_64-unix or aarch64-unix, winmac_metal.so) and for the native
# program (arm64-unix, winmac_metal.dylib). The updater up to v0.1.16 replaced only the first, so after an update the
# second was of the version before: "the library has ABI 38 and the caller 41", and every pipeline failed (#664). An
# installed app updates with the script it came with, so the leftover is put right here, where it is used.
# Exit 0: the library is as new as its twin, or was made again. Otherwise the caller prepares through Wine.
set -eu
dylib=$1
cd "$(dirname "$0")/../.."
root=$(cd "$(dirname "$dylib")/.." && pwd -P)
name=${root##*/}
arm=$root/aarch64-unix/winmac_metal.so
intel=$root/x86_64-unix/winmac_metal.so
if [ -f "$arm" ]; then
    [ "$arm" -nt "$dylib" ] || exit 0
    # On the ARM64 bridge the two are the same file (metal-bridge.sh copies it).
    echo "The native Metal library in $name is older than its bridge: copying the bridge's." >&2
    cp -f "$arm" "$dylib.$$"
    mv -f "$dylib.$$" "$dylib"
    exit 0
fi
[ "$intel" -nt "$dylib" ] || exit 0
[ "$root" = "$(pwd -P)/target/$name" ] || exit 1
echo "The native Metal library in $name is older than its bridge: building it again." >&2
case "$name" in
    metal) sh tools/macos/metal-bridge.sh "target/$name" none ;;
    metal-speaker-trial) sh tools/macos/metal-bridge.sh "target/$name" none --speaker-trial ;;
    metal-fsr4)
        noted=$(cat "$root/fsr4-root" 2>/dev/null || true)
        WINMAC_FSR4_ROOT="${noted:-${WINMAC_FSR4_ROOT:-$HOME/Library/Application Support/fsr4-native-macos}}" WINMAC_BUILD_FSR4=1 \
            sh tools/macos/metal-bridge.sh "target/$name" none ;;
    *) exit 1 ;;
esac >&2

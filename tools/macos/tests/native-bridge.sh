#!/bin/bash
# The native shader preparation's Metal library is brought up to date when its bridge is newer (tools/macos/native-bridge.sh).
# No Wine, compiler or GPU: metal-bridge.sh is a stand-in.
set -euo pipefail
cd "$(dirname "$0")/../../.."
root=$(cd "$(mktemp -d)" && pwd -P)
trap 'rm -rf "$root"' EXIT
mkdir -p "$root/tools/macos"
cp tools/macos/native-bridge.sh "$root/tools/macos/"
cat > "$root/tools/macos/metal-bridge.sh" <<'STUB'
echo "$* fsr4=${WINMAC_BUILD_FSR4:-0} root=${WINMAC_FSR4_ROOT:-}" >> built
[ "${FAIL:-0}" = 0 ] || exit 1
echo new > "$1/arm64-unix/winmac_metal.dylib"
STUB
seed() { # bridge, unix folder, which is older
    rm -rf "$root/target" "$root/built"
    mkdir -p "$root/target/$1/$2" "$root/target/$1/arm64-unix"
    so="$root/target/$1/$2/winmac_metal.so" dylib="$root/target/$1/arm64-unix/winmac_metal.dylib"
    echo new > "$so"; echo old > "$dylib"
    if [[ $3 == dylib ]]; then touch -t 202612010000 "$dylib"; else touch -t 202612010000 "$so"; fi
}
run() { sh "$root/tools/macos/native-bridge.sh" "$dylib" 2>/dev/null; }

for bridge in metal metal-speaker-trial metal-fsr4; do
    seed "$bridge" x86_64-unix so; run
    [[ $(cat "$dylib") == old && ! -e $root/built ]]            # as new as its bridge: left alone
    seed "$bridge" x86_64-unix dylib
    [[ $bridge != metal-fsr4 ]] || echo "/fsr runtime" > "$root/target/$bridge/fsr4-root"
    run
    [[ $(cat "$dylib") == new ]]
    case "$bridge" in                                           # built with the flags of its kind
        metal) want='target/metal none fsr4=0 root=' ;;
        metal-speaker-trial) want='target/metal-speaker-trial none --speaker-trial fsr4=0 root=' ;;
        metal-fsr4) want='target/metal-fsr4 none fsr4=1 root=/fsr runtime' ;;
    esac
    [[ $(cat "$root/built") == "$want" ]]
done
for bridge in metal-arm64 metal-arm64-fsr4; do
    seed "$bridge" aarch64-unix dylib; run
    [[ $(cat "$dylib") == new && ! -e $root/built ]]            # the same file there: copied
done
# Where it cannot be built, or the folder is of no known kind, the caller has to use Wine.
seed metal x86_64-unix dylib; if FAIL=1 run; then exit 1; fi
seed somebody x86_64-unix dylib; if run; then exit 1; fi
# A library on its own has nothing to be older than.
seed metal x86_64-unix dylib; rm "$so"; run; [[ $(cat "$dylib") == old ]]
echo 'Native bridge tests passed'

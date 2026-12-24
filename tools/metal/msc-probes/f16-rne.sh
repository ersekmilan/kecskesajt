#!/bin/bash
# Compare actual translated DXIL on the Apple GPU. Set MSC_LIB or WINE.
set -eu
cd "$(dirname "$0")/../../.."
res="$(dirname "${WINE:-/nonexistent/bin/wine}")/../lib/external/D3DMetal.framework/Versions/A/Resources"
export MSC_LIB="${MSC_LIB:-$res/libmetalirconverter.dylib}"
test -r "$MSC_LIB" || { echo "Set MSC_LIB to libmetalirconverter.dylib" >&2; exit 1; }
out=$(mktemp -d)
trap 'rm -rf "$out"' EXIT
WINMAC_F16_HOST=0 WINMAC_F16_TEST_DIR="$out" cargo test --locked -p winmac-shader --lib native_rne_flags_hashes_and_modes
xcrun clang -arch x86_64 -fobjc-arc -O2 -framework Metal -framework Foundation \
    tools/metal/msc-probes/f16_rne.m -o "$out/probe"
cd "$out"
./probe rne rne-integer.dxil rne-native.dxil
./probe arithmetic arithmetic-integer.dxil arithmetic-native.dxil

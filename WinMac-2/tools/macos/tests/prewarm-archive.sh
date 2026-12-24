#!/bin/bash
# On a Mac after building the bridge and release binary, supply a local
# pipeline pack and optionally a second pack with distinct runtime variants.
# Small standalone packs with supported compute programs work too.
set -euo pipefail
[[ $# -ge 1 && $# -le 2 ]] || { echo "usage: $0 pack [different-pack]" >&2; exit 2; }
pack=$(realpath "$1")
other=
if [[ $# == 2 ]]; then other=$(realpath "$2"); fi
cd "$(dirname "$0")/../../.."
tmp=$(mktemp -d /private/tmp/winmac-archive.XXXXXXXX)
trap 'rm -rf "$tmp"' EXIT
wine=${WINE:-"$PWD/target/wine-cx/bin/wine"}
exe="$PWD/target/x86_64-pc-windows-gnullvm/release/winmac.exe"
export WINEPREFIX=${WINEPREFIX:-"$PWD/target/wineprefix-play"} WINEDEBUG=-all
export WINEDLLOVERRIDES="mscoree,mshtml=;winedbg.exe=d;d3d12,d3d12core,dxgi=b" ROSETTA_ADVERTISE_AVX=1
export WINMAC_GPU=metal WINEDLLPATH="$PWD/target/metal" WINMAC_METAL_DLL="Z:$PWD/target/metal/x86_64-windows/winmac_metal.dll"
export WINMAC_MSC_LIB=${WINMAC_MSC_LIB:-"$PWD/target/wine-cx/lib/external/D3DMetal.framework/Versions/A/Resources/libmetalirconverter.dylib"}
# Exercise the Wine path handed to the bridge by WinMac. Either cache
# environment override would mask a missing default Metal directory.
unset WINMAC_CACHE_DIR WINMAC_METAL_CACHE
printf 'cache_dir = "Z:%s/cache"\n' "$tmp" > "$tmp/config.toml"
export WINMAC_CONFIG="Z:$tmp/config.toml"
unset WINMAC_PREBUILD_KEYS WINMAC_METAL_NO_CACHE WINMAC_OFFLINE_PIPELINES
run() {
    "$wine" "$exe" translate --cache --pipelines --jobs 3 "Z:$2" 2>&1 | tee "$tmp/$1.log"
}
check_reuse() {
    local count
    count=$(sed -n 's/^Metal pipelines: \([0-9]*\) of .*/\1/p' "$tmp/$1.log")
    [[ $count =~ ^[1-9][0-9]*$ ]]
    run reuse "$2"
    grep -Eq "^Metal pipelines: $count of .* $count archive hits, 0 added, 0 write failures, saved=1$" "$tmp/reuse.log"
}
WINMAC_OFFLINE_PIPELINES=1 run cold "$pack"
grep -q '0 pipeline archives read' "$tmp/cold.log"
grep -Eq '^Metal pipelines: .* 0 archive hits, [1-9][0-9]* added, 0 write failures, saved=1$' "$tmp/cold.log"
files=("$tmp"/cache/metal/*/pipelines-*.metallib)
for file in "${files[@]}"; do [[ -s "$file" ]]; done
shasum -a 256 "${files[@]}" > "$tmp/prepared.sha"
check_reuse cold "$pack"
if [[ -n $other ]]; then
    # Same translation command, but exercise the gameplay writer and final flush.
    run runtime "$other"
    grep -Eq '^Metal pipelines: .* [1-9][0-9]* added, 0 write failures, saved=1$' "$tmp/runtime.log"
    for file in "$tmp"/cache/metal/*/pipelines-*.metallib; do [[ -s "$file" ]]; done
    check_reuse runtime "$other"
fi
shasum -a 256 -c "$tmp/prepared.sha"

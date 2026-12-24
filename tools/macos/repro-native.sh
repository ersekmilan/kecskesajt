#!/bin/bash
# Starts the title on the native Metal backend. Use WINMAC_UPSCALER_MODE=quality
# for the original M5 Pro measurements (docs/REPRODUCE.md).
#   tools/macos/repro-native.sh <full path of the title's executable> [more winmac arguments]
# Any WINMAC_* switch you set before running this wins over the values below (play-main-mac.sh sets the rest).
set -u
[ -n "${1:-}" ] || { echo "usage: $0 <the game's executable> [winmac arguments]" >&2; exit 2; }
exe="$1"; shift
REPO="$(cd "$(dirname "$0")/../.." && pwd)"
# Match setup.sh for both halves of the optional bridge. The controller and
# capture code are compiled into the same library as the upscaler adapter.
fsr_stale() {
    local input
    for input in "$REPO/tools/macos/metal-bridge.sh" "$REPO/tools/macos/fsr4/build.sh" \
                 "$REPO/tools/metal/bridge"/dualsense*.m "$REPO/tools/metal/bridge"/*.h \
                 "$REPO/tools/metal/bridge/msc-worker.c" \
                 "$REPO/tools/metal/fg-projection/projected.h" "$REPO/tools/metal/frame-replay"/*capture.h; do
        [[ $input -nt $1 || $input -nt $2 ]] && return 0
    done
    return 1
}
WINE_IS_ARM64=0
if [ "${WINMAC_WINE_ARM64:-0}" = 1 ]; then
    WINE_IS_ARM64=1
elif [ -n "${WINE:-}" ] && file -bL "$WINE" 2>/dev/null | head -n 1 | grep -q 'arm64'; then
    WINE_IS_ARM64=1
fi
# WINMAC_FSR4=1 (or 412): FSR 4.1.2 INT8 Lite upscales in MetalFX temporal's place (tools/macos/fsr4/README.md). It
# needs the optional bridge in target/metal-fsr4 and its runtime folder, which sh tools/macos/fsr4/install.sh makes.
# WINMAC_FSR4_MODE picks the model (lite, lite-pixfix, full, full-exact, full-lossy,
# plus lite-rg and full-rg with the port's v4.7 release).
# The launcher's wired speaker bridge is the fallback for a missing or stale
# FSR build. Other explicit bridge directories and DLL overrides still win.
case "${WINMAC_FSR4:-0}" in
    1|412)
        if [ "$WINE_IS_ARM64" = 1 ]; then
            fsr_dir=metal-arm64-fsr4
            fsr_win=aarch64-windows
            fsr_unix=aarch64-unix
        else
            fsr_dir=metal-fsr4
            fsr_win=x86_64-windows
            fsr_unix=x86_64-unix
        fi
        if [ -z "${WINMAC_METAL_DLL:-}" ] && {
            [ -z "${BRIDGE_DIR:-}" ] ||
            { [ "${BRIDGE_DIR:-}" = metal-speaker-trial ] && [ "${WINMAC_DUALSENSE_SPEAKER:-0}" = 1 ]; }
        }; then
            fsr_dll="$REPO/target/$fsr_dir/$fsr_win/winmac_metal.dll"
            fsr_so="$REPO/target/$fsr_dir/$fsr_unix/winmac_metal.so"
            if [ -s "$fsr_dll" ] && fsr_stale "$fsr_dll" "$fsr_so"; then
                # A bridge older than the program reads the wrong fields (docs/tuning.md, "When something is wrong").
                echo "repro-native: the FSR 4 bridge is older than its source (sh tools/macos/fsr4/install.sh builds it again); MetalFX temporal upscales" >&2
            elif [ -s "$fsr_so" ] && [ -s "$fsr_dll" ]; then
                BRIDGE_DIR="$fsr_dir"
            else
                echo "repro-native: FSR 4 is not installed (WinMac.app: System, FSR 4 upscaler; or sh tools/macos/fsr4/install.sh); MetalFX temporal upscales" >&2
            fi
        fi
        # The runtime folder install.sh built the bridge against (an install from before it noted one used the
        # folder below).
        fsr_root=$(cat "$REPO/target/$fsr_dir/fsr4-root" 2>/dev/null || cat "$REPO/target/metal-fsr4/fsr4-root" 2>/dev/null || true)
        if [ -n "$fsr_root" ] || [ -n "${HOME:-}" ]; then
            export WINMAC_FSR4_ROOT="${WINMAC_FSR4_ROOT:-${fsr_root:-$HOME/Library/Application Support/fsr4-native-macos}}"
        fi
        ;;
esac
d() { eval "[ -n \"\${$1+x}\" ]" || export "$1=$2"; }
# Pre-load a named switch set before launcher defaults so sets can configure
# console profile, output size, and Metal switches while explicit caller env vars still win.
if [ -n "${WINMAC_SET:-}" ]; then
    case "$WINMAC_SET" in
        *[!A-Za-z0-9_-]*) echo "WINMAC_SET names a file in tools/macos/sets: $WINMAC_SET" >&2; exit 1 ;;
    esac
    _set_file="$REPO/tools/macos/sets/$WINMAC_SET.txt"
    [ -f "$_set_file" ] || { echo "no switch set $WINMAC_SET: the sets are $(ls "$REPO/tools/macos/sets" | sed 's/\.txt$//' | tr '\n' ' ')" >&2; exit 1; }
    while IFS= read -r _line || [ -n "$_line" ]; do
        case "$_line" in
            ''|'#'*) continue ;;
        esac
        _name=${_line%%=*}
        case "$_name" in
            WINMAC_*|WINE*) d "$_name" "${_line#*=}" ;;
            *) echo "$_set_file: not a WINMAC_ or WINE variable: $_line" >&2; exit 1 ;;
        esac
    done < "$_set_file"
fi
d WINMAC_GPU metal
if [ "$WINE_IS_ARM64" = 1 ]; then
    BRIDGE_DIR="${BRIDGE_DIR:-metal-arm64}"
    WIN_SUB=aarch64-windows
    UNIX_SUB=aarch64-unix
    bridge_root="$REPO/target/$BRIDGE_DIR"
    if [ "$BRIDGE_DIR" = metal-arm64 ] && { [ ! -f "$bridge_root/$WIN_SUB/winmac_metal.dll" ] ||
       [ ! -f "$bridge_root/$UNIX_SUB/winmac_metal.so" ] ||
       [ "$REPO/tools/macos/metal-bridge.sh" -nt "$bridge_root/$UNIX_SUB/winmac_metal.so" ] ||
       [ "$REPO/tools/metal/bridge/arm64-wine.h" -nt "$bridge_root/$UNIX_SUB/winmac_metal.so" ]; }; then
        if [ -n "${WINMAC_METAL_CC:-}" ]; then
            CC_WIN="$WINMAC_METAL_CC"
        elif [ -n "${WINMAC_LLVM_MINGW:-}" ] && [ -x "$WINMAC_LLVM_MINGW/bin/arm64ec-w64-mingw32-clang" ]; then
            CC_WIN="$WINMAC_LLVM_MINGW/bin/arm64ec-w64-mingw32-clang"
        elif [ -x "$REPO/target/llvm-mingw/bin/arm64ec-w64-mingw32-clang" ]; then
            CC_WIN="$REPO/target/llvm-mingw/bin/arm64ec-w64-mingw32-clang"
        elif [ -n "${HOME:-}" ] && [ -x "$HOME/Library/Caches/winmac-macos-arm64/target/llvm-mingw/bin/arm64ec-w64-mingw32-clang" ]; then
            CC_WIN="$HOME/Library/Caches/winmac-macos-arm64/target/llvm-mingw/bin/arm64ec-w64-mingw32-clang"
        else
            CC_WIN="arm64ec-w64-mingw32-clang"
        fi
        WINMAC_BRIDGE_ARCH=arm64 sh "$REPO/tools/macos/metal-bridge.sh" "$bridge_root" "$CC_WIN" || exit 1
    fi
    d WINMAC_METAL_DLL "Z:$(echo "$REPO" | tr '/' '\\')\\target\\$BRIDGE_DIR\\$WIN_SUB\\winmac_metal.dll"
    d WINMAC_METAL_DYLIB "$bridge_root/arm64-unix/winmac_metal.dylib"
    export WINEDLLPATH="$bridge_root:${WINEDLLPATH:-}"
    if [ -z "${WINMAC_MSC_LIB:-}" ]; then
        if [ -f /usr/local/lib/libmetalirconverter.dylib ] && file -bL /usr/local/lib/libmetalirconverter.dylib 2>/dev/null | head -n 1 | grep -q 'arm64'; then
            export WINMAC_MSC_LIB=/usr/local/lib/libmetalirconverter.dylib
        else
            for _cx_app in "/Applications/CrossOver Preview.app" "${HOME:+$HOME/Applications/CrossOver Preview.app}"; do
                [ -n "$_cx_app" ] || continue
                _cx_msc="$_cx_app/Contents/SharedSupport/CrossOver/lib/apple_gptk/external/D3DMetal.framework/Versions/A/Resources/libmetalirconverter.dylib"
                if [ -f "$_cx_msc" ] && file -bL "$_cx_msc" 2>/dev/null | head -n 1 | grep -q 'arm64'; then
                    export WINMAC_MSC_LIB="$_cx_msc"
                    break
                fi
            done
            d WINMAC_MSC_LIB /usr/local/lib/libmetalirconverter.dylib
        fi
    fi
else
    BRIDGE_DIR="${BRIDGE_DIR:-metal}"                       # a folder under target/ made by tools/macos/metal-bridge.sh
    d WINMAC_METAL_DLL "Z:$(echo "$REPO" | tr '/' '\\')\\target\\$BRIDGE_DIR\\x86_64-windows\\winmac_metal.dll"
    d WINMAC_METAL_DYLIB "$REPO/target/$BRIDGE_DIR/arm64-unix/winmac_metal.dylib"
    export WINEDLLPATH="$REPO/target/$BRIDGE_DIR:${WINEDLLPATH:-}"
    if [ -z "${WINMAC_MSC_LIB+x}" ]; then
        _msc_default="$REPO/target/wine-cx/lib/external/D3DMetal.framework/Versions/A/Resources/libmetalirconverter.dylib"
        if [ -n "${WINE:-}" ]; then
            _msc_wine="$(dirname "$WINE")/../lib/external/D3DMetal.framework/Versions/A/Resources/libmetalirconverter.dylib"
            [ -f "$_msc_wine" ] && _msc_default="$_msc_wine"
        fi
        export WINMAC_MSC_LIB="$_msc_default"
    fi
fi
d WINMAC_NATIVE_CLEAR_LOOPS 1
d WINMAC_NATIVE_SSE4A 1
d WINMAC_METAL_MEMLOG 1
# Memory: 24 GB Macs get a 10.8 GB Metal budget; play-main-mac.sh derives the budget for other sizes (45 % of the
# memory). No mip level is left out (see play-main-mac.sh). The step limit is empty (the title's own
# 1/15 s limit applies).
d WINMAC_TIME_STEP_MAX ""
if [ "${WINMAC_APPLE78:-0}" = 1 ] && [ "$WINMAC_GPU" = metal ]; then
    family=$("$REPO/target/$BRIDGE_DIR/gpu-family") || family=0
    case "$family" in
        1007|1008)
            d WINMAC_OUTPUT 1280x720
            d WINMAC_METAL_RETINA 0
            # On M2, keep fences across barriers but batch indirect reads of the same buffer.
            if [ "$family" = 1008 ]; then d WINMAC_METAL_DIRECT_INDIRECT_COMPUTE 4; fi
            echo "WinMac: Apple GPU family $family, M1/M2 profile enabled" >&2 ;;
        0|'') echo "WinMac: GPU family unavailable, skipping M1/M2 profile. Rebuild the Metal bridge." >&2 ;;
    esac
fi
if { [ "${WINMAC_SET:-}" = m4max-seriesx ] || [ "${WINMAC_APPLE9_MAX:-0}" = 1 ]; } && [ "$WINMAC_GPU" = metal ]; then
    family=$("$REPO/target/$BRIDGE_DIR/gpu-family" 2>/dev/null) || family=0
    case "$family" in
        1009|1010)
            # Measured on Apple family 9 (M4 Max, 36 GB) and Apple family 10 (M5) with 0 GPU errors.
            # Keep Apple 9's LOD-bias (8) and sample-NaN-to-zero (32) converter workarounds (0x6be on
            # Apple 9, 0x696 on Apple 10) while disabling converter bounds checks and loop yield.
            # Families 7 and 8 (M1/M2) keep converter bounds checks, legacy sample workarounds, and yield.
            d WINMAC_METAL_BOUNDS 0
            d WINMAC_METAL_IR_YIELD 0 ;;
    esac
fi
d WINMAC_METAL_TEX_MIP_DROP 0
cd "$REPO" || exit 1
# WINMAC_CONSOLE=series-x plays the Series X profile (more memory and GPU load; not measured on 24 GB).
exec bash tools/macos/play-main-mac.sh "$exe" --console "${WINMAC_CONSOLE:-series-s}" "$@"

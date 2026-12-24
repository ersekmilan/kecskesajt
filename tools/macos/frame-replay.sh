#!/bin/sh
set -eu
root=$(cd "$(dirname "$0")/../.." && pwd)
bridge="$root/tools/macos/metal-bridge.sh"
source_dir="$root/tools/metal/frame-replay"
binary="$root/target/frame-replay"
rebuild=0
for input in "$bridge" "$0" "$source_dir/../bridge/shadow-blur.h" "$source_dir/../bridge/shadow-mask.h" "$source_dir"/*.h "$source_dir/main.m" "$source_dir"/*.metal; do
    if [ ! -x "$binary" ] || [ "$input" -nt "$binary" ]; then
        rebuild=1
        break
    fi
done
if [ "$rebuild" = 1 ]; then
    mkdir -p "$root/target"
    work=$(mktemp -d "$root/target/replay.XXXXXX")
    trap 'rm -f "$work/bridge-source.h" "$work/tool"; rmdir "$work"' EXIT
    {
        sed -n '/^static NSString \*const PRESENT_SOURCE =/,/^    ".*";$/p
                /^static MTLViewport picture_viewport(/,/^}/p
                /^static void set_picture_viewport(/,/^}/p' "$bridge"
        sed -n '/^    static NSString \*const src =$/,/^    NSError \*err = nil;/{ /^    NSError/!p; }' "$bridge"
        embed_shader() {
            sed 's/\\/\\\\/g; s/"/\\"/g; s/^/"/; s/$/\\n"/' "$@"
        }
        printf '\nstatic NSString *const lightingSource = @""\n'
        embed_shader "$source_dir/lighting.metal"
        printf ';\nstatic NSString *const layoutSource = @""\n'
        embed_shader "$source_dir/matmul-layout.metal"
        printf ';\nstatic NSString *const mm25Source = @""\n'
        sed '/^kernel void layout_reference/,$d' "$source_dir/matmul-layout.metal" | embed_shader
        embed_shader "$source_dir/matmul-guard.metal"
        printf ';\n'
    } > "$work/bridge-source.h"
    /usr/bin/clang -O2 -fobjc-arc -Wall -framework AppKit -framework Metal -I"$work" "$source_dir/main.m" -o "$work/tool"
    mv "$work/tool" "$binary"
    rm -f "$work/bridge-source.h"
    rmdir "$work"
    trap - EXIT
fi
if [ "${1:-}" = trace ]; then export MTL_CAPTURE_ENABLED=1; fi
if [ "${1:-}" = compare-exchange ] || [ "${1:-}" = compare-ballot ]; then
    mode=$1
    if [ $# -lt 3 ] || [ $# -gt 5 ]; then
        echo "$mode HAIR_VSH2 MASK_FILE [iterations [new-output-directory]]" >&2
        exit 1
    fi
    temporary=$(mktemp -d "${TMPDIR:-/tmp}/winmac-exchange.XXXXXX")
    trap 'rm -f "$temporary/convert" "$temporary"/*.metallib; rmdir "$temporary"' EXIT
    /bin/bash "$root/tools/macos/matmul-convert.sh" "$2" "$temporary" hair "${mode#compare-}"
    shift 2
    WINMAC_REPLAY_METALLIB="$temporary/original.metallib" "$binary" "$mode" hair "$@"
    exit 0
fi
if [ "${1:-}" = compare-shadow ] || [ "${1:-}" = compare-masks ]; then
    mode=$1
    if [ $# -lt 4 ] || [ $# -gt 6 ]; then
        echo 'compare-shadow VSH2_FILE horizontal|vertical FILE ... or compare-masks VSH2_FILE hair|nohair FILE ...' >&2
        exit 1
    fi
    case "$mode-$3" in
        compare-shadow-horizontal|compare-shadow-vertical|compare-masks-hair|compare-masks-nohair) ;;
        *) echo "Invalid shader variant" >&2; exit 1 ;;
    esac
    temporary=$(mktemp -d "${TMPDIR:-/tmp}/winmac-shadow.XXXXXX")
    trap 'rm -f "$temporary/convert" "$temporary/original.metallib"; rmdir "$temporary"' EXIT
    /bin/bash "$root/tools/macos/matmul-convert.sh" "$2" "$temporary" "$3"
    shift 2
    WINMAC_REPLAY_METALLIB="$temporary/original.metallib" "$binary" "$mode" "$@"
    exit 0
fi
if [ "${1:-}" = compare-dxil ] || [ "${1:-}" = compare-mixed ]; then
    if [ $# -lt 3 ] || [ $# -gt 5 ]; then
        echo 'compare-dxil|compare-mixed VSH2_FILE ALIGNED_FILE [iterations [new-output-directory]]' >&2
        exit 1
    fi
    if [ "$1" = compare-mixed ]; then export WINMAC_REPLAY_MIXED=1; else export WINMAC_REPLAY_MIXED=0; fi
    temporary=$(mktemp -d "${TMPDIR:-/tmp}/winmac-matrix.XXXXXX")
    trap 'rm -f "$temporary/convert" "$temporary/original.metallib"; rmdir "$temporary"' EXIT
    /bin/bash "$root/tools/macos/matmul-convert.sh" "$2" "$temporary"
    shift 2
    WINMAC_REPLAY_METALLIB="$temporary/original.metallib" "$binary" compare-dxil "$@"
    exit 0
fi
exec "$binary" "$@"

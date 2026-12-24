#!/bin/sh
# Starts the title on a 24 GB Mac with the settings the published 24 GB numbers
# were measured with (prison cell, Mac mini M5 Pro 24 GB, Series X profile:
# 163-164 ms a frame, ~6.1 fps). Everything play-main-mac.sh sets, plus the
# memory and output settings below. Any switch you set yourself wins.
#
#   tools/macos/play-24gb.sh <title executable>          start the title
#   tools/macos/play-24gb.sh <title executable> warmup   shader cache + pipeline
#                                                        library first (once, and
#                                                        after a translator change)
#
# <title executable> is the full macOS path of the title's executable. Without
# it, WINMAC_GAME_EXE is used (a macOS path or a Z:\ path).
case "${1:-}" in
    ''|warmup) exe_path="${WINMAC_GAME_EXE:-}"; mode="${1:-}" ;;
    *) exe_path="$1"; mode="${2:-}" ;;
esac
[ -n "$exe_path" ] || { echo "usage: $0 <full path of the title's executable> [warmup]  (or set WINMAC_GAME_EXE)" >&2; exit 2; }
# A Z:\ path (Wine's Z: drive is the Mac's /) is taken as the macOS path it names.
case "$exe_path" in
    [Zz]:*) exe_path=$(printf '%s' "${exe_path#??}" | tr '\\' '/') ;;
esac
[ -f "$exe_path" ] || { echo "no such file: $exe_path" >&2; exit 2; }
exe_name=$(basename "$exe_path")
game=$(cd "$(dirname "$exe_path")" 2>/dev/null && pwd) || { echo "no such folder: $(dirname "$exe_path")" >&2; exit 2; }
root=$(cd "$(dirname "$0")/../.." && pwd)
# Wine's Z: drive is the Mac's /.
wine_game="Z:$(printf '%s' "$game" | tr '/' '\\')"
d() { eval "[ -n \"\${$1+x}\" ]" || export "$1=$2"; }
# Memory on 24 GB: aliasing off (it took free memory to 15 % with ~4 GB of
# swap here); low-memory marks 0.12/0.16 (Wine reads free memory lower than
# macOS does: at 0.20/0.26 copies were given up and remade all the time).
d WINMAC_ALIAS_BUFFERS 0;          d WINMAC_SMALL_LOOSE_WINDOWS 1
d WINMAC_RAM_LOW 0.12;             d WINMAC_RAM_FREE 0.16
d WINMAC_EVICT_HEAP_UAV 1;         d WINMAC_SPILL_SHADERS 1
d WINMAC_STEP_OVER pool;           d WINMAC_NO_HANG_WATCHDOG 1
# Host textures peak at 3.3-3.9 GB here; 3000 MB made them churn.
d WINMAC_GPU_BUDGET_MB 4500
# Ray tracing: the ray-traced pass (reflection shading, screen probes) is left
# out while the BVH builder is held back. Prison cell: 193 ms without, 178 ms
# with. WINMAC_RAY_SKIP=0 puts it back.
d WINMAC_RAY_SKIP 1
d WINMAC_CENSUS_BATCH 1
if [ "$mode" = warmup ]; then
    # The same translation switches as the run, so the cache keys match:
    # play-main-mac.sh's defaults, without starting the title.
    env_file=$(mktemp "${TMPDIR:-/tmp}/winmac-play-env.XXXXXX")
    sed '$d' "$root/tools/macos/play-main-mac.sh" | sed 's/^exe="\$1"; shift$/exe=x/; s/^\[ -n "\$1" \].*$//' > "$env_file"
    . "$env_file"; rm -f "$env_file"
    exec "$root/tools/macos/winmac.sh" translate --cache --pipelines "$wine_game"
fi
# WINMAC_SERIES_S=1: the title sees an Xbox Series S (its lighter settings), with
# the ray-traced passes left out unless WINMAC_RAY_SKIP says otherwise.
if [ "${WINMAC_SERIES_S:-0}" = 1 ]; then
    export WINMAC_RAY_SKIP="${WINMAC_RAY_SKIP:-1}"
    exec "$root/tools/macos/play-main-mac.sh" "$wine_game\\$exe_name" --console series-s
fi
exec "$root/tools/macos/play-main-mac.sh" "$wine_game\\$exe_name"

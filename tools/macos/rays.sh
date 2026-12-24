# Ray-traced lighting on the Mac GPU's ray-tracing hardware. The title's own ray programs trace by their
# translation (WINMAC_RAY_QUERIES, crates/winmac-gpu/src/mac_switches.rs): no shader files are needed. A folder
# of replacement shaders of your own is taken with WINMAC_SHADERS_DIR=<folder> (shaders/replace/README.md).
# Not run by itself: play-main-mac.sh reads it first, on the native Metal backend (WINMAC_GPU=metal, as
# repro-native.sh and play-logged.sh start it), with RAYS=1 or RAYS=hybrid, or when a folder is given, unless RAYS=0.
# It uses play-main-mac.sh's d() and arguments. Any switch set before the launcher wins.
# The mixed, far-field screen-probe pass needs the title's BVH and its
# address views. Metal builds the other representation alongside it.
if [ "${RAYS:-}" = hybrid ]; then
  d WINMAC_BVH_BUILDER 1
  d WINMAC_STRUCTURE_VIEWS 1
  d WINMAC_BVH_BRANCH 3
  d WINMAC_METAL_RT 1
  case "$WINMAC_METAL_RT/$WINMAC_STRUCTURE_VIEWS/$WINMAC_BVH_BUILDER" in
    1/1/1|1/1/keep) ;;
    *) echo 'RAYS=hybrid requires both BVH builders and structure views. Unset WINMAC_METAL_RT, WINMAC_BVH_BUILDER and WINMAC_STRUCTURE_VIEWS.' >&2
       exit 1 ;;
  esac
else
  d WINMAC_METAL_RT only
fi
# WINMAC_RAY_EMPTY_PROGRAMS stays unset. On 22 Dec 2026 it held the world radiance cache's second tier
# (b58eb3ca6ee46427) for about 0.9 fps, but rays that miss see the sky: indoors by day people glowed white and rooms
# went dark (parking garage, 15:00, Apple family 10, M5 Pro).
d WINMAC_METAL_RT_FREE 1
d WINMAC_METAL_RT_REFIT 1
d WINMAC_METAL_RT_COPY 1
d WINMAC_METAL_RT_COMPACT 1
d WINMAC_METAL_RT_ORDERED 1
# The positions' pool: 512 MiB on Macs with 24 GB or more, 256 MiB below. At full crowd, traffic and draw scale a
# city drive peaked at 276 MiB (#250, M4 Max 36 GB): 256 refused 141 copies, frames took 106-261 ms for minutes and
# interiors went black on return; 512 refused none. The Series X profile also passes 256 (#230, ~360 MiB peak).
if [ "$(sysctl -n hw.memsize 2> /dev/null || echo 0)" -ge 25769803776 ]; then
  d WINMAC_METAL_RT_POSITIONS_MB 512
else
  d WINMAC_METAL_RT_POSITIONS_MB 256
fi
# Replacements are taken only from a folder you give: WINMAC_SHADERS_DIR=<folder of sources>, which the build
# compiles (apps/winmac/build.rs; build again after changing it). Every program with a tracing replacement there
# (each <hash>.compute.views, in the folder or its rt/) is taken, or, with RAYS_PLUS=1, every replacement there.
# WINMAC_SHADER_REPLACE=<hash>[,<hash>...] set before the launcher names them yourself (needed with a folder of
# compiled shaders, WINMAC_SHADER_REPLACE_DIR). A program with a replacement taken runs it; every other ray
# program traces by its translation.
replace_dir="${WINMAC_SHADERS_DIR:-}"
picked=$(
  [ -n "$replace_dir" ] || exit 0
  for source in "$replace_dir"/*.compute.views "$replace_dir"/rt/*.compute.views; do
    [ -f "$source" ] || continue
    name=${source##*/}
    printf '%s\n' "${name%%.*}"
  done
  if [ "${RAYS_PLUS:-}" = 1 ]; then
    for source in "$replace_dir"/*.hlsl "$replace_dir"/rt/*.hlsl; do
      [ -f "$source" ] || continue
      name=${source##*/}
      printf '%s\n' "${name%%.*}"
    done
  fi
)
# Apply after both discovery paths so RAYS_PLUS cannot add the probe back.
if [ "${RAYS:-}" = hybrid ]; then
  picked=$(printf '%s\n' "$picked" | sed '/^f22a76fcb967ee59$/d')
fi
picked=$(printf '%s\n' "$picked" | sort -u | paste -sd, -)
# Eight more compute programs that do not trace are taken too where the folder holds a replacement for them.
if [ "${RAYS_PLUS:-}" != 1 ] && [ -n "$picked" ]; then
  for more in 34fb51b8a0312e82 2dc364df5d3278b8 940c2635dc1312f4 f0c91b4d2578f5bf 0908c3a85098c08c a25ed0e3d4d521ba eae3498e6553afa8 b1317a69b11072be; do
    [ -f "$replace_dir/$more.compute.hlsl" ] && picked="$picked,$more"
  done
fi
[ -n "$picked" ] && d WINMAC_SHADER_REPLACE "$picked"
# The title's ray programs as host ray queries. Not for RAYS=hybrid, where one pass walks the title's own structure
# and the rest need replacements. WINMAC_RAY_QUERIES=0 set before the launcher leaves tracing to replacements alone.
if [ "${RAYS:-}" != hybrid ]; then
  d WINMAC_RAY_QUERIES 1
fi
# With the console's structure builder not called, tracing counts as held back, so the launcher's WINMAC_RAY_SKIP
# (default activate,shadow) would leave out the screen probes' ray choice in every frame; 0 runs it. And the two
# stand-ins for rays that never hit are off: WINMAC_AMBIENT (an even fill light) and WINMAC_ALPHA_LIGHT (clears the
# fog and glass light volume). WINMAC_AMBIENT=estimate WINMAC_ALPHA_LIGHT=0 put the launcher's back.
d WINMAC_RAY_SKIP 0
d WINMAC_AMBIENT ''
d WINMAC_ALPHA_LIGHT ''

# The title traces rays by its own programs as translated compute. Its BVH builder
# runs on the Mac and the title's ray programs walk its structures as translated compute. No Metal ray queries, and
# the ray traversal remains in compute. Not run by itself: play-main-mac.sh reads it in
# rays.sh's place with RAYS=compute, on the native Metal backend (WINMAC_GPU=metal, as repro-native.sh and
# play-logged.sh start it):
#   RAYS=compute tools/macos/repro-native.sh <the title's executable>
# It uses play-main-mac.sh's d(): any switch set before the launcher wins. WINMAC_COMPUTE_PACK=0 leaves out the
# non-tracing helpers of a folder you give (WINMAC_SHADERS_DIR). An explicit WINMAC_SHADER_REPLACE list wins.
#  - WINMAC_BVH_BUILDER=1: the title's structure builder runs its own programs (crates/winmac-gpu/src/pipeline/builder.rs).
#  - WINMAC_STRUCTURE_VIEWS=1: a structure's view gives the walking programs the structure's address; without it every
#    ray misses.
#  - WINMAC_BVH_BRANCH=3: reuse direction signs and simplify parallel ray tests.
#  - WINMAC_RAY_SKIP=0, and the two stand-ins for rays that never hit (WINMAC_AMBIENT, WINMAC_ALPHA_LIGHT) empty, as
#    in rays.sh: the ray passes run and their light is the title's.
# The title keeps its own quality settings and output size (its saved settings); the F10 menu stays, as it holds
# WinMac's own options only.
d WINMAC_BVH_BUILDER 1
d WINMAC_STRUCTURE_VIEWS 1
d WINMAC_BVH_BRANCH 3
d WINMAC_RAY_SKIP 0
d WINMAC_AMBIENT ''
d WINMAC_ALPHA_LIGHT ''
if [ -n "${WINMAC_METAL_RT:-}" ]; then
  echo "rays-compute.sh: unset WINMAC_METAL_RT to run compute rays alone" >&2
fi
if [ "${WINMAC_COMPUTE_PACK:-1}" = 1 ]; then
  # Eight compute programs that do not trace take a replacement where the folder you give has one
  # (WINMAC_SHADERS_DIR=<folder>, tools/macos/rays.sh).
  helpers=
  for more in 34fb51b8a0312e82 2dc364df5d3278b8 940c2635dc1312f4 f0c91b4d2578f5bf 0908c3a85098c08c a25ed0e3d4d521ba eae3498e6553afa8 b1317a69b11072be; do
    [ -n "${WINMAC_SHADERS_DIR:-}" ] && [ -f "$WINMAC_SHADERS_DIR/$more.compute.hlsl" ] && helpers="${helpers:+$helpers,}$more"
  done
  [ -n "$helpers" ] && d WINMAC_SHADER_REPLACE "$helpers"
elif [ -n "${WINMAC_SHADER_REPLACE:-}" ]; then
  echo "rays-compute.sh: using the explicit WINMAC_SHADER_REPLACE setting" >&2
fi

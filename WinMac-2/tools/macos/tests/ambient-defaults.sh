#!/bin/sh
# Inspect the native launcher's lighting switches without starting Wine.
set -eu
root="$(cd "$(dirname "$0")/../../.." && pwd)"
fixture="$(mktemp -d "${TMPDIR:-/tmp}/winmac-lighting.XXXXXX")"
trap 'rm -rf "$fixture"' EXIT
dir="$fixture/tools/macos"
# A folder of replacements as a user gives one: three tracing programs in rt/, and (below) the eight helpers.
mkdir -p "$dir" "$fixture/shaders/replace/rt"
for hash in 0873f80dd84a3c5c 3592426e3e9142d8 f22a76fcb967ee59; do
    echo 'void main() {}' > "$fixture/shaders/replace/rt/$hash.compute.hlsl"
    echo '0 1 8' > "$fixture/shaders/replace/rt/$hash.compute.views"
done
for name in repro-native play-main-mac rays rays-compute; do
    cp "$root/tools/macos/$name.sh" "$dir/"
done
cat >"$dir/winmac.sh" <<'STUB'
#!/bin/sh
printf '%s/%s/%s/%s/%s/%s\n' "${WINMAC_METAL_AMBIENT_DEPTH_CACHE-unset}" "$WINMAC_AMBIENT" "${WINMAC_METAL_AMBIENT_RECIP-unset}" "${WINMAC_METAL_AMBIENT_SHADE-unset}" "${WINMAC_METAL_AMBIENT_LARGE_GROUPS-unset}" "${WINMAC_METAL_AMBIENT_UNROLL-unset}"
STUB
chmod +x "$dir/winmac.sh"

check_lighting() {
    expected=$1
    shift
    env -i PATH=/usr/bin:/bin:/usr/sbin:/sbin "$@" bash "$dir/repro-native.sh" test.exe > /dev/null 2>"$fixture/log"
    grep -Fxq "play-main-mac.sh: selected lighting: $expected" "$fixture/log" || {
        cat "$fixture/log" >&2
        exit 1
    }
}
check_lighting 'stand-in (default). Use RAYS=1 for hardware rays.'
check_lighting 'stand-in (RAYS=0)' RAYS=0
check_lighting 'compute (RAYS=compute)' RAYS=compute
check_lighting hardware RAYS=1
check_lighting hybrid RAYS=hybrid WINMAC_SHADERS_DIR="$fixture/shaders/replace"
check_lighting hardware WINMAC_SHADERS_DIR="$fixture/shaders/replace"
check_lighting hardware WINMAC_SHADER_REPLACE_DIR="$fixture"

check() {
    expected=$1
    shift
    actual=$(env -i PATH=/usr/bin:/bin:/usr/sbin:/sbin "$@" bash "$dir/repro-native.sh" test.exe)
    if [ "$actual" != "$expected" ]; then
        echo "Expected $expected for $*, got $actual" >&2
        exit 1
    fi
}
check 1/estimate/1/1/1/1
check 1/estimate/1/1/1/1 RAYS=0
check 0/estimate/1/1/1/1 RAYS=0 WINMAC_METAL_AMBIENT_DEPTH_CACHE=0
check 1/estimate/1/1/1/0 WINMAC_METAL_AMBIENT_UNROLL=0
check 1/estimate/1/1/0/1 WINMAC_METAL_AMBIENT_LARGE_GROUPS=0
check 1/estimate/0/1/1/1 WINMAC_METAL_AMBIENT_RECIP=0
check 1/estimate/1/0/1/1 WINMAC_METAL_AMBIENT_SHADE=0
check 1/estimate/0/0/1/1 WINMAC_METAL_AMBIENT_RECIP=0 WINMAC_METAL_AMBIENT_SHADE=0
check unset//unset/unset/unset/unset WINMAC_AMBIENT=
check unset//unset/unset/unset/unset RAYS=compute
check unset//unset/unset/unset/unset RAYS=1 WINMAC_SHADER_REPLACE_DIR="$fixture"
cat >"$dir/winmac.sh" <<'STUB'
#!/bin/sh
printf '%s/%s/%s\n' "${WINMAC_BVH_BRANCH-unset}" "${WINMAC_SHADER_REPLACE-unset}" "${WINMAC_METAL_RT-unset}"
STUB
pack=34fb51b8a0312e82,2dc364df5d3278b8,940c2635dc1312f4,f0c91b4d2578f5bf,0908c3a85098c08c,a25ed0e3d4d521ba,eae3498e6553afa8,b1317a69b11072be
for hash in $(echo "$pack" | tr ',' ' '); do
    echo 'void main() {}' > "$fixture/shaders/replace/$hash.compute.hlsl"
done
given="WINMAC_SHADERS_DIR=$fixture/shaders/replace"
# The helpers are taken only from a folder given.
check 3/unset/unset RAYS=compute
check "3/$pack/unset" RAYS=compute "$given"
check "2/$pack/unset" RAYS=compute WINMAC_BVH_BRANCH=2 "$given"
check "4/$pack/unset" RAYS=compute WINMAC_BVH_BRANCH=4 "$given"
check 3/unset/unset RAYS=compute WINMAC_COMPUTE_PACK=0 "$given"
check unset/unset/unset
check unset/unset/unset RAYS=0 WINMAC_COMPUTE_PACK=1
check 3/0123456789abcdef/unset RAYS=compute WINMAC_SHADER_REPLACE=0123456789abcdef
check 3/0/unset RAYS=compute WINMAC_SHADER_REPLACE=0
check "3/$pack/unset" RAYS=compute WINMAC_COMPUTE_PACK=1 "$given"
tracing=0873f80dd84a3c5c,3592426e3e9142d8,f22a76fcb967ee59
# Hardware rays need no folder: the title's ray programs trace by their translation. A folder given is taken.
check "unset/unset/only" RAYS=1
check "unset/$tracing,$pack/only" RAYS=1 "$given"
check "unset/0123456789abcdef/only" RAYS=1 WINMAC_SHADER_REPLACE=0123456789abcdef
cat >"$dir/winmac.sh" <<'STUB'
#!/bin/sh
printf '%s/%s\n' "${WINMAC_RAY_QUERIES-unset}" "${WINMAC_SHADER_REPLACE:+some}"
STUB
check 1/ RAYS=1
check 1/some RAYS=1 "$given"
check 1/some "$given"
check unset/some RAYS=hybrid "$given"
check unset/ RAYS=compute
check unset/some RAYS=compute "$given"
for needs in RAYS=hybrid 'RAYS=1 WINMAC_RAY_QUERIES=0'; do
    if env -i PATH=/usr/bin:/bin:/usr/sbin:/sbin $needs bash "$dir/repro-native.sh" test.exe >/dev/null 2>"$fixture/error"; then
        exit 1
    fi
    grep -Fq 'this lighting needs tracing shaders' "$fixture/error"
done
cat >"$dir/winmac.sh" <<'STUB'
#!/bin/sh
printf '%s/%s/%s\n' "${WINMAC_BVH_BRANCH-unset}" "${WINMAC_SHADER_REPLACE-unset}" "${WINMAC_METAL_RT-unset}"
STUB
probe=f22a76fcb967ee59
hybrid=$(echo "$tracing" | tr ',' '\n' | grep -vx "$probe" | paste -sd, -)
test "$(echo "$hybrid" | tr ',' '\n' | wc -l)" -eq 2
check "3/$hybrid,$pack/1" RAYS=hybrid "$given"
plus=$(echo "$hybrid,$pack" | tr ',' '\n' | sort -u | paste -sd, -)
check "3/$plus/1" RAYS=hybrid RAYS_PLUS=1 "$given"
check "2/$probe/1" RAYS=hybrid WINMAC_BVH_BRANCH=2 WINMAC_SHADER_REPLACE="$probe"
cat >"$dir/winmac.sh" <<'STUB'
#!/bin/sh
printf '%s/%s/%s/%s/%s\n' "$WINMAC_BVH_BUILDER" "$WINMAC_STRUCTURE_VIEWS" "$WINMAC_RAY_SKIP" "$WINMAC_AMBIENT" "$WINMAC_ALPHA_LIGHT"
STUB
check 1/1/0// RAYS=hybrid "$given"
for conflict in WINMAC_METAL_RT=only WINMAC_BVH_BUILDER=0 WINMAC_STRUCTURE_VIEWS=0; do
    if env -i PATH=/usr/bin:/bin:/usr/sbin:/sbin RAYS=hybrid "$given" "$conflict" bash "$dir/repro-native.sh" test.exe 2>"$fixture/error"; then
        exit 1
    fi
    grep -q 'requires both BVH builders' "$fixture/error"
done
cat >"$dir/winmac.sh" <<'STUB'
#!/bin/sh
echo "$WINMAC_UPSCALER_MODE"
STUB
check balanced
for rays in 0 compute 1 hybrid; do
    check balanced RAYS="$rays" "$given"
    check balanced RAYS="$rays" "$given" WINMAC_UPSCALER_MODE=
    check quality RAYS="$rays" "$given" WINMAC_UPSCALER_MODE=quality
    check 62% RAYS="$rays" "$given" WINMAC_UPSCALER_MODE=62%
done
cat >"$dir/winmac.sh" <<'STUB'
#!/bin/sh
echo "$WINMAC_METALFX_FG/$WINMAC_METALFX_FG_CLEAN/$WINMAC_METALFX_FG_PRESERVE/$WINMAC_METALFX_FG_GUARD"
STUB
for rays in 0 compute 1 hybrid; do
    check 1/1/1/1 RAYS="$rays" "$given"
    check 1/1/1/0 RAYS="$rays" "$given" WINMAC_METALFX_FG_GUARD=0
    check 1/1/0/1 RAYS="$rays" "$given" WINMAC_METALFX_FG_PRESERVE=0
done
echo 'Lighting, render scale and frame generation defaults and overrides passed'

# Use stand-ins for bridge discovery. The stub never loads them.
cat >"$dir/winmac.sh" <<'STUB'
#!/bin/sh
bridge=${WINEDLLPATH%%:*}
echo "${bridge##*/}/$WINMAC_FIDELITYFX_METALFX"
STUB
fsr="$fixture/target/metal-fsr4"
check metal-speaker-trial/temporal BRIDGE_DIR=metal-speaker-trial WINMAC_DUALSENSE_SPEAKER=1
check metal-speaker-trial/temporal HOME="$fixture" BRIDGE_DIR=metal-speaker-trial WINMAC_DUALSENSE_SPEAKER=1 WINMAC_FSR4=412
mkdir -p "$fsr/x86_64-unix" "$fsr/x86_64-windows"
echo stub >"$fsr/x86_64-unix/winmac_metal.so"
echo stub >"$fsr/x86_64-windows/winmac_metal.dll"
check metal-fsr4/temporal HOME="$fixture" WINMAC_FSR4=412
check metal-fsr4/temporal HOME="$fixture" WINMAC_FSR4=412 BRIDGE_DIR=metal-speaker-trial WINMAC_DUALSENSE_SPEAKER=1
check custom/temporal HOME="$fixture" WINMAC_FSR4=412 BRIDGE_DIR=custom WINMAC_DUALSENSE_SPEAKER=1
check metal-speaker-trial/temporal HOME="$fixture" WINMAC_FSR4=412 BRIDGE_DIR=metal-speaker-trial \
    WINMAC_DUALSENSE_SPEAKER=1 WINMAC_METAL_DLL=custom
mkdir -p "$fixture/tools/metal/bridge"
touch -t 200001010000 "$fsr/x86_64-unix/winmac_metal.so"
touch "$fixture/tools/metal/bridge/test-dualsense.m"
check metal-fsr4/temporal HOME="$fixture" WINMAC_FSR4=412
for input in dualsense.m dualsense-usb.h; do
    touch "$fixture/tools/metal/bridge/$input"
    check metal/temporal HOME="$fixture" WINMAC_FSR4=412
    rm "$fixture/tools/metal/bridge/$input"
done
touch -t 200001010000 "$fsr/x86_64-windows/winmac_metal.dll"
touch "$dir/metal-bridge.sh"
check metal-speaker-trial/temporal HOME="$fixture" WINMAC_FSR4=412 BRIDGE_DIR=metal-speaker-trial WINMAC_DUALSENSE_SPEAKER=1
echo 'DualSense speaker bridge selection and FSR fallback passed'

#!/bin/sh
# Check the launcher's shared buffer heap size, and alias visibility on Apple family 9, without starting Wine.
set -eu
cd "$(dirname "$0")/../../.."
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
mkdir -p "$root/tools/macos"
cp tools/macos/play-main-mac.sh "$root/tools/macos/"
cat > "$root/tools/macos/winmac.sh" <<'STUB'
#!/bin/sh
printf '%s\n' "${WINMAC_METAL_BUF_HEAP_MB-unset}${SHOW_ALIAS:+ ${WINMAC_MTL4_ALIAS_VISIBILITY-unset}}"
STUB
chmod +x "$root/tools/macos/winmac.sh"
check() {
    expected=$1
    shift
    actual=$(env -i PATH=/usr/bin:/bin:/usr/sbin:/sbin WINMAC_GPU=metal RAYS=0 "$@" sh "$root/tools/macos/play-main-mac.sh" test.exe 2>/dev/null)
    [ "$actual" = "$expected" ] || { echo "Expected $expected for '$*', got $actual" >&2; exit 1; }
}
check 32
check 256 WINMAC_METAL_BUF_HEAP_MB=256
check 64 WINMAC_SET=16gb
check 32 WINMAC_SET=16gb WINMAC_METAL_BUF_HEAP_MB=32
# By family: 9 keeps the values of v0.1.15 (#663), and what is set by hand wins.
mkdir -p "$root/target/metal"
for family in 1007 1008 1009 1010; do
    printf '#!/bin/sh\necho %s\n' "$family" > "$root/target/metal/gpu-family"
    chmod +x "$root/target/metal/gpu-family"
    if [ "$family" = 1009 ]; then check '256 0' SHOW_ALIAS=1; else check '32 unset' SHOW_ALIAS=1; fi
    check '32 1' SHOW_ALIAS=1 WINMAC_METAL_BUF_HEAP_MB=32 WINMAC_MTL4_ALIAS_VISIBILITY=1
    check 64 WINMAC_SET=16gb
done
# The 16 GB set says the same, for a start without the launcher.
grep -qx 'WINMAC_METAL_BUF_HEAP_MB=64' tools/macos/sets/16gb.txt || { echo "The 16gb set has another buffer heap size" >&2; exit 1; }
echo 'Buffer heap defaults passed'

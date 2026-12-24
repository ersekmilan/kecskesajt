#!/bin/sh
# Check the launcher's compute barrier switches without starting Wine: the value meant is the one that arrives.
set -eu
cd "$(dirname "$0")/../../.."
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
mkdir -p "$root/tools/macos"
cp tools/macos/play-main-mac.sh "$root/tools/macos/"
cat > "$root/tools/macos/winmac.sh" <<'STUB'
#!/bin/sh
printf '%s\n' "${WINMAC_METAL_SERIAL_COMPUTE-unset} ${WINMAC_METAL_BARRIER_AFTER_PIPES-unset}"
STUB
chmod +x "$root/tools/macos/winmac.sh"
check() {
    expected=$1
    shift
    actual=$(env -i PATH=/usr/bin:/bin:/usr/sbin:/sbin WINMAC_GPU=metal RAYS=0 "$@" sh "$root/tools/macos/play-main-mac.sh" test.exe 2>/dev/null)
    [ "$actual" = "$expected" ] || { echo "Expected $expected for '$*', got $actual" >&2; exit 1; }
}
check '0 d511f57ab09c0a90'
check 'direct d511f57ab09c0a90' WINMAC_METAL_SERIAL_COMPUTE=direct
check '1 d511f57ab09c0a90' WINMAC_METAL_SERIAL_COMPUTE=1
# Without the barrier after the histogram clear 0 shows a white screen.
check 'direct ' WINMAC_METAL_BARRIER_AFTER_PIPES=
check '0 ' WINMAC_METAL_BARRIER_AFTER_PIPES= WINMAC_METAL_SERIAL_COMPUTE=0
check '0 0123456789abcdef' WINMAC_METAL_BARRIER_AFTER_PIPES=0123456789abcdef
echo 'Compute barrier defaults passed'

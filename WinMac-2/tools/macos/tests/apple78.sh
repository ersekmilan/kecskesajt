#!/bin/bash
# Run the actual launcher with a stub device and capture its exported defaults.
set -eu
cd "$(dirname "$0")/../../.."
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
mkdir -p "$root/tools/macos" "$root/target/metal"
cp tools/macos/repro-native.sh "$root/tools/macos/"
cat > "$root/target/metal/gpu-family" <<'END'
#!/bin/sh
echo "$FAMILY"
END
chmod +x "$root/target/metal/gpu-family"
cat > "$root/tools/macos/play-main-mac.sh" <<'END'
test "${WINMAC_METAL_DIRECT_INDIRECT_COMPUTE:-_}" = "${EXPECT_INDIRECT:-_}" || exit 1
echo "${WINMAC_OUTPUT:-_} ${WINMAC_UPSCALER_MODE:-_} ${WINMAC_METAL_RETINA:-_}"
END
launch() {
    env -i PATH="$PATH" "$@" bash "$root/tools/macos/repro-native.sh" test.exe
}
for f in 1007 1008; do
    indirect=_
    if [ "$f" = 1008 ]; then indirect=4; fi
    test "$(launch FAMILY=$f)" = '_ _ _'
    test "$(launch FAMILY=$f EXPECT_INDIRECT=$indirect WINMAC_APPLE78=1)" = '1280x720 _ 0'
    test "$(launch FAMILY=$f EXPECT_INDIRECT=2 WINMAC_METAL_DIRECT_INDIRECT_COMPUTE=2 WINMAC_APPLE78=1)" = '1280x720 _ 0'
    test "$(launch FAMILY=$f EXPECT_INDIRECT=1 WINMAC_METAL_DIRECT_INDIRECT_COMPUTE=1 WINMAC_APPLE78=1 WINMAC_OUTPUT=1664x936 WINMAC_UPSCALER_MODE=quality WINMAC_METAL_RETINA=1)" = '1664x936 quality 1'
done
for f in 0 1006 1009 1010 1011; do
    test "$(launch FAMILY=$f WINMAC_APPLE78=1)" = '_ _ _'
done
test "$(launch FAMILY=1008 WINMAC_APPLE78=1 WINMAC_GPU=other)" = '_ _ _'

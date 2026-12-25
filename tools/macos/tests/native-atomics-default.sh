#!/bin/sh
# 64-bit image atomics are Metal's own on Apple family 10 and later, and stay under locks on 7 to 9 and an unknown GPU.
# Captures the launcher defaults without running Wine, with a stand-in for the GPU probe.
set -eu
cd "$(dirname "$0")/../../.."
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
mkdir -p "$dir/tools/macos" "$dir/target/metal"
cp tools/macos/play-main-mac.sh "$dir/tools/macos/"
cat > "$dir/tools/macos/winmac.sh" <<'STUB'
#!/bin/sh
echo "${WINMAC_NATIVE_ATOMICS-unset}"
STUB
cat > "$dir/target/metal/gpu-family" <<'STUB'
#!/bin/sh
[ -n "$TEST_FAMILY" ] || exit 1
echo "$TEST_FAMILY"
STUB
chmod +x "$dir/tools/macos/winmac.sh" "$dir/target/metal/gpu-family"
launch() {
    family=$1; shift
    env -i PATH="$PATH" TEST_FAMILY="$family" WINMAC_GPU=metal RAYS=0 "$@" \
        sh "$dir/tools/macos/play-main-mac.sh" test.exe --console series-s
}
for family in 1007 1008 1009 ''; do test "$(launch "$family")" = unset; done
for family in 1010 1011; do test "$(launch "$family")" = 1; done
test "$(launch 1010 WINMAC_NATIVE_ATOMICS=0)" = 0
for family in 1008 1009; do test "$(launch "$family" WINMAC_NATIVE_ATOMICS=1)" = 1; done
# A Mac set up with setup-arm64.sh alone has the probe in the ARM64 bridge's folder only.
mv "$dir/target/metal" "$dir/target/metal-arm64"
test "$(launch 1010)" = 1
test "$(launch 1008)" = unset
rm -r "$dir/target/metal-arm64"
test "$(launch 1010)" = unset
echo "native-atomics-default: ok"

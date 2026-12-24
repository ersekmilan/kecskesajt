#!/bin/sh
# The clean-up passes from 64 up are on by default on Apple families 9 and 10 only, where they were measured, and the refit
# of the top-level ray structures on family 10 with hardware rays only.
# Captures the launcher defaults without running Wine, with a stand-in for the GPU probe.
set -eu
cd "$(dirname "$0")/../../.."
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
mkdir -p "$dir/tools/macos" "$dir/target/metal"
cp tools/macos/play-main-mac.sh tools/macos/rays*.sh "$dir/tools/macos/"
cat > "$dir/tools/macos/winmac.sh" <<'STUB'
#!/bin/sh
echo "${WINMAC_SHADER_CLEAN-unset} ${WINMAC_SHADER_CLEAN_PASSES-unset}${SHOW_REFIT:+ ${WINMAC_METAL_RT_TOP_REFIT-unset}}"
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
for family in 1007 1008 ''; do test "$(launch "$family")" = '1 31'; done
for family in 1009 1010; do test "$(launch "$family")" = '1 unset'; done
test "$(launch 1010 SHOW_REFIT=1 RAYS=1)" = '1 unset 12'
test "$(launch 1010 SHOW_REFIT=1 RAYS=1 WINMAC_METAL_RT_TOP_REFIT=0)" = '1 unset 0'
test "$(launch 1010 SHOW_REFIT=1)" = '1 unset unset'
test "$(launch 1009 SHOW_REFIT=1 RAYS=1)" = '1 unset unset'
test "$(launch 1009 WINMAC_SHADER_CLEAN_PASSES=31)" = '1 31'
test "$(launch 1010 WINMAC_SHADER_CLEAN_PASSES=95)" = '1 95'
echo "shader-clean-default: ok"

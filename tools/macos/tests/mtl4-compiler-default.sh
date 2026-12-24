#!/bin/sh
# The Metal 4 pipeline compiler is on by default, except on macOS 26 (#484). A value given by the user wins.
# Captures the launcher defaults without running Wine, with a stand-in for sw_vers.
set -eu
cd "$(dirname "$0")/../../.."
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
cp tools/macos/play-main-mac.sh "$dir/"
mkdir "$dir/bin"
cat > "$dir/winmac.sh" <<'STUB'
#!/bin/sh
echo "${WINMAC_METAL_MTL4_COMPILER-unset}"
STUB
cat > "$dir/bin/sw_vers" <<'STUB'
#!/bin/sh
[ -n "$TEST_MACOS" ] || exit 1
echo "$TEST_MACOS"
STUB
chmod +x "$dir/winmac.sh" "$dir/bin/sw_vers"
launch() {
    version=$1; shift
    env -i PATH="$dir/bin:$PATH" TEST_MACOS="$version" WINMAC_GPU=metal RAYS=0 "$@" \
        sh "$dir/play-main-mac.sh" test.exe --console series-s
}
test "$(launch 26.2)" = 0
test "$(launch 26.0.1)" = 0
test "$(launch 16.2)" = 0
test "$(launch 26.2 WINMAC_METAL_MTL4_COMPILER=1)" = 1
test "$(launch 27.0)" = 1
test "$(launch 27.2.1)" = 1
test "$(launch 27.2.1 WINMAC_METAL_MTL4_COMPILER=0)" = 0
test "$(launch 28.0)" = 1
test "$(launch '')" = 1
echo "mtl4-compiler-default: ok"

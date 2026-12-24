#!/bin/sh
# Capture the launcher defaults without running Wine or changing settings.ini.
set -eu
cd "$(dirname "$0")/../../.."
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
cp tools/macos/play-main-mac.sh "$dir/"
cat > "$dir/winmac.sh" <<'STUB'
#!/bin/sh
set -u
echo "$WINMAC_METALFX_FG/$WINMAC_METALFX_FG_EXPLICIT/$WINMAC_METALFX_FG_CLEAN/$WINMAC_METALFX_FG_CLEAN_EXPLICIT"
STUB
chmod +x "$dir/winmac.sh"
launch() {
    env -i PATH="$PATH" WINMAC_GPU=metal RAYS=0 "$@" sh "$dir/play-main-mac.sh" test.exe
}
test "$(launch)" = '1//1/'
test "$(launch WINMAC_METALFX_FG=0)" = '0/1/1/'
test "$(launch WINMAC_METALFX_FG_CLEAN=0)" = '1//0/1'
test "$(launch WINMAC_METALFX_FG=1 WINMAC_METALFX_FG_CLEAN=1)" = '1/1/1/1'

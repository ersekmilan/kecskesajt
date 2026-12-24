#!/bin/bash
# Verify the M4 Max / Apple family 9 Series X ray-tracing preset and family gating.
set -eu
cd "$(dirname "$0")/../../.."
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
mkdir -p "$root/tools/macos/sets" "$root/target/metal"
cp tools/macos/repro-native.sh "$root/tools/macos/"
cp tools/macos/play-seriesx-rt.sh "$root/tools/macos/"
cp tools/macos/sets/m4max-seriesx.txt "$root/tools/macos/sets/"
cat > "$root/target/metal/gpu-family" <<'END'
#!/bin/sh
echo "$FAMILY"
END
chmod +x "$root/target/metal/gpu-family" "$root/tools/macos/play-seriesx-rt.sh"
cat > "$root/tools/macos/play-main-mac.sh" <<'END'
echo "${WINMAC_CONSOLE:-_} ${WINMAC_OUTPUT:-_} ${WINMAC_METAL4_CMD:-_} ${WINMAC_NATIVE_F16:-_} ${WINMAC_DXIL_FAST_MATH:-_} ${WINMAC_METAL_SCOPED_BARRIERS:-_} ${WINMAC_METAL_DIRECT_INDIRECT_COMPUTE:-_} ${WINMAC_METAL_BOUNDS:-_} ${WINMAC_METAL_IR_FLAGS:-_} ${WINMAC_METAL_IR_YIELD:-_} ${RAYS:-_} $*"
END
launch() {
    env -i PATH="$PATH" "$@" bash "$root/tools/macos/repro-native.sh" test.exe
}
# Default launch without WINMAC_SET is untouched on every family.
for f in 1007 1008 1009 1010; do
    test "$(launch FAMILY=$f)" = '_ _ _ _ _ _ _ _ _ _ _ test.exe --console series-s'
done
# m4max-seriesx on Apple family 9 (M4/M3) and 10 (M5) enables Series X, Metal 4, native f16, fast-math, scoped barriers, direct indirect compute, bounds=0, and yield=0 (keeping Apple 9's default IR flags).
for f in 1009 1010; do
    test "$(launch FAMILY=$f WINMAC_SET=m4max-seriesx)" = 'series-x 2560x1440 1 1 1 1 1 0 _ 0 _ test.exe --console series-x'
done
# Apple families 7 and 8 (M1/M2) keep converter bounds checks, default IR flags, and yield on even if the set is selected.
for f in 1007 1008; do
    test "$(launch FAMILY=$f WINMAC_SET=m4max-seriesx)" = 'series-x 2560x1440 1 1 1 1 1 _ _ _ _ test.exe --console series-x'
done
# Explicit caller overrides always win.
test "$(launch FAMILY=1009 WINMAC_SET=m4max-seriesx WINMAC_OUTPUT=1920x1080 WINMAC_METAL_BOUNDS=1 WINMAC_METAL_IR_YIELD=1)" = 'series-x 1920x1080 1 1 1 1 1 1 _ 1 _ test.exe --console series-x'
# play-seriesx-rt.sh selects RAYS=1 and m4max-seriesx by default.
out=$(env -i PATH="$PATH" FAMILY=1009 sh "$root/tools/macos/play-seriesx-rt.sh" test.exe)
test "$out" = 'series-x 2560x1440 1 1 1 1 1 0 _ 0 1 test.exe --console series-x'
echo "apple9-seriesx.sh: passed"

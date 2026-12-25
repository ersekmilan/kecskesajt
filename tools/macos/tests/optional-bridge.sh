#!/bin/bash
# Run the setup bridge step in a disposable tree. Never start Wine or install an upscaler.
set -euo pipefail
cd "$(dirname "$0")/../../.."
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
sed -n '/^# 8\. The native Metal bridge/,/^# Leave the running app/p' setup.sh > "$work/build-step"
# Substitute a compiler failure in the actual optional helper build.
sed -n '/^guard=/,/^fi$/p' tools/macos/metal-bridge.sh | sed 's|/usr/bin/clang|./clang|' > "$work/guard-step"
cd "$work"
mkdir -p tools/macos/fsr4 tools/metal/{bridge,frame-replay,fg-projection} bin
touch tools/metal/bridge/{dualsense.m,dualsense-volume.m,dualsense-usb.h} tools/metal/frame-replay/frame-capture.h
touch tools/macos/fsr4/build.sh bin/x86_64-w64-mingw32-gcc
chmod +x bin/x86_64-w64-mingw32-gcc
cat > clang <<'SH'
#!/bin/sh
echo "$@" > flags
exit 1
SH
chmod +x clang
mkdir -p out/x86_64-unix
echo old > out/x86_64-unix/dualsense-volume
out=out unix_dir=x86_64-unix bridge=tools/metal/bridge /bin/sh -eu guard-step 2> error
test ! -e out/x86_64-unix/dualsense-volume
grep -q 'Temporary DualSense volume is unavailable' error
if grep -q -- -Werror flags; then exit 1; fi

cat > tools/macos/metal-bridge.sh <<'SH'
set -eu
echo "$1" >> builds
mkdir -p "$1/x86_64-windows" "$1/x86_64-unix" "$1/arm64-unix"
echo partial > "$1/x86_64-windows/winmac_metal.dll"
if [ "${3:-}" = --speaker-trial ] && [ "$FAIL" = speaker ]; then exit 1; fi
if [ "$1" = target/metal ] && [ "$FAIL" = metal ]; then exit 1; fi
echo complete > "$1/x86_64-unix/winmac_metal.so"
echo complete > "$1/arm64-unix/winmac_metal.dylib"
echo complete > "$1/x86_64-windows/winmac_metal.dll"
SH
echo 'sh tools/macos/metal-bridge.sh target/metal-fsr4' > tools/macos/fsr4/install.sh
run_setup() {
    : > builds
    BREW="$work" FAIL=$1 /bin/zsh -efuc 'say() { :; }; die() { exit 1; }; source ./build-step' 2>error
}
if run_setup metal; then exit 1; fi
run_setup speaker
test "$(cat target/metal/x86_64-windows/winmac_metal.dll)" = complete
test ! -e target/metal-speaker-trial/x86_64-windows/winmac_metal.dll
grep -q 'optional DualSense speaker bridge failed' error
run_setup ok
test "$(cat builds)" = target/metal-speaker-trial
FAIL=ok sh tools/macos/fsr4/install.sh
touch tools/metal/bridge/test-dualsense.m
run_setup ok
test ! -s builds
touch -t 200001010000 target/metal-fsr4/x86_64-unix/winmac_metal.so
run_setup ok
test "$(cat builds)" = target/metal-fsr4
# An old library of the native shader preparation alone is reason enough (#664).
touch -t 200001010000 target/metal-speaker-trial/arm64-unix/winmac_metal.dylib
run_setup ok
test "$(cat builds)" = target/metal-speaker-trial
touch -t 203501010000 tools/metal/fg-projection/projected.h
run_setup ok
test "$(cat builds)" = $'target/metal\ntarget/metal-speaker-trial\ntarget/metal-fsr4'
touch -t 200001010000 tools/metal/fg-projection/projected.h
touch -t 203501010000 tools/metal/bridge/dualsense.m
run_setup ok
test "$(cat builds)" = $'target/metal\ntarget/metal-speaker-trial\ntarget/metal-fsr4'
echo 'PASS optional helper, speaker failure and FSR source tracking'

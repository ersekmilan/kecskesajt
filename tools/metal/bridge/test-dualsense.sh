#!/bin/sh
# Exercise the GameController bridge without a title. Only --wine needs Wine.
# With --live, squeeze L2/R2 for a light pulse. With --live-notch, compare
# R2 alone, with Cross and with Circle. Options ends either check.
set -eu
cd "$(dirname "$0")/../../.."
mkdir -p target
if [ "${1:-}" = --wine ]; then
    out=target/metal-dualsense-test
    sh tools/macos/metal-bridge.sh "$out" "${WINDOWS_CC:-/opt/homebrew/bin/x86_64-w64-mingw32-gcc}" --test-dualsense
    export WINMAC_GPU=metal WINEDLLPATH="$PWD/$out"
    export WINMAC_METAL_DLL="Z:$(printf '%s' "$WINEDLLPATH/x86_64-windows/winmac_metal.dll" | tr / '\\')"
    export WINMAC_MSC_LIB="${WINMAC_MSC_LIB:-$PWD/target/wine-cx/lib/external/D3DMetal.framework/Versions/A/Resources/libmetalirconverter.dylib}"
    export WINEDLLOVERRIDES="d3d12,d3d12core,dxgi=b"
    test_name=dualsense::tests::scripted_pad_over_wine
    # A misspelled or renamed filter would otherwise succeed with zero tests.
    if ! tools/macos/test-wine.sh -p winmac-gpu --lib -- --ignored --exact "$test_name" >"$out/result.log"; then
        cat "$out/result.log"
        exit 1
    fi
    cat "$out/result.log"
    grep -q 'test result: ok. 1 passed' "$out/result.log"
    exit 0
fi
# Match the optimized Metal bridge. Neither fixture disables assertions.
build_fixture() {
    /usr/bin/clang -arch arm64 -arch x86_64 -mmacosx-version-min=15.0 -O2 -fobjc-arc -Wall -Werror \
        ${3:-} "$1" -framework AppKit -framework QuartzCore -framework CoreHaptics \
        -framework CoreAudio -framework GameController -o "$2"
}

# Keep concurrent offline runs separate and execute outside synced folders.
binary=target/test-dualsense
if [ "$#" -eq 0 ]; then
    tmp=$(mktemp -d /private/tmp/winmac-pad.XXXXXXXX)
    binary="$tmp/test"
    trap 'rm -f "$binary" "$tmp/devices" "$tmp/dualsense-volume" "$tmp/guard.log"; rmdir "$tmp"' EXIT
    build_fixture tools/metal/bridge/test-dualsense-volume.m "$tmp/dualsense-volume" -Wno-unused-function
    # The child inherits stderr. Wait for its assertion after the parent closes the pipe.
    for arch in arm64 x86_64; do
        /usr/bin/arch -"$arch" "$tmp/dualsense-volume" 2>"$tmp/guard.log" || { cat "$tmp/guard.log" >&2; exit 1; }
        n=0
        until grep -q 'Mock DualSense guard restored on EOF' "$tmp/guard.log"; do
            n=$((n+1))
            if [ "$n" -gt 50 ]; then cat "$tmp/guard.log" >&2; exit 1; fi
            sleep .05
        done
    done
    for flag in "" -DWM_USB_AUDIO_TRIAL; do
        build_fixture tools/metal/bridge/test-dualsense-devices.m "$tmp/devices" "$flag"
        /usr/bin/arch -arm64 "$tmp/devices"
        /usr/bin/arch -x86_64 "$tmp/devices"
    done
fi
build_fixture tools/metal/bridge/test-dualsense.m "$binary"
case "${1:-}" in
    --probe-usb|--probe-usb-output) exec target/test-dualsense "$1" ;;
esac
if [ "${1:-}" = --live ]; then exec target/test-dualsense --live; fi
if [ "${1:-}" = --live-notch ]; then
    # Give GameController a foreground application of its own. A background
    # Terminal client can receive input while the trigger stays off.
    tmp=$(mktemp -d "/private/tmp/WinMac-R2.XXXXXXXX")
    trap 'rm -rf "$tmp"' EXIT
    app="$tmp/R2 Comparison.app"
    mkdir -p "$app/Contents/MacOS" target/controller-tests
    cp -X target/test-dualsense "$app/Contents/MacOS/R2Comparison"
    cat >"$app/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>local.winmac.dualsense.r2</string>
<key>CFBundleName</key><string>R2 Comparison</string>
<key>CFBundleExecutable</key><string>R2Comparison</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleVersion</key><string>1</string>
<key>NSHighResolutionCapable</key><true/>
</dict></plist>
PLIST
    codesign --force --sign - "$app"
    # launchd may be unable to open a log in a protected Documents folder.
    # Let the parent launcher copy the results when the comparison closes.
    echo "R2 test in progress. Live log in $tmp/session.log"
    open -n -W --stdout "$tmp/session.log" --stderr "$tmp/messages" "$app" --args --live-notch "${2:-unavailable}"
    log=$(mktemp "$PWD/target/controller-tests/r2-XXXXXX")
    cat "$tmp/session.log" "$tmp/messages" > "$log"
    echo "R2 test log saved to $log"
    tail -5 "$log"
    exit 0
fi
/usr/bin/arch -arm64 "$binary"
/usr/bin/arch -x86_64 "$binary"

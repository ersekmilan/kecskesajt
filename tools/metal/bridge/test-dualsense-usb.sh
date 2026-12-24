#!/bin/sh
# By default run offline assertions only. --inspect reads device metadata.
# --compare sends the six cues to one wired DualSense with the game closed.
set -eu
cd "$(dirname "$0")/../../.."
work=$(mktemp -d /private/tmp/winmac-pad-usb.XXXXXXXX)
trap 'rm -f "$work/check"; rmdir "$work"' EXIT
/usr/bin/clang -arch arm64 -arch x86_64 -mmacosx-version-min=15.0 -O2 -fobjc-arc -Wall -Werror \
    tools/metal/bridge/test-dualsense-usb.m -framework AppKit -framework QuartzCore \
    -framework CoreHaptics -framework CoreAudio -framework GameController -framework IOKit -o "$work/check"
if [ "$#" = 0 ]; then
    /usr/bin/arch -arm64 "$work/check"
    /usr/bin/arch -x86_64 "$work/check"
else
    "$work/check" "$@"
fi

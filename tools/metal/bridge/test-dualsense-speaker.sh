#!/bin/sh
set -eu
cd "$(dirname "$0")/../../.."
out=target/test-dualsense-speaker
mkdir -p target
/usr/bin/clang -arch arm64 -arch x86_64 -mmacosx-version-min=15.0 -O2 -fobjc-arc -Wall -Werror \
    tools/metal/bridge/test-dualsense-speaker.m -framework AppKit -framework QuartzCore \
    -framework CoreHaptics -framework CoreAudio -framework GameController -framework IOKit -o "$out"
/usr/bin/arch -arm64 "$out"
/usr/bin/arch -x86_64 "$out"

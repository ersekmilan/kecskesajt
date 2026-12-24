#!/bin/sh
set -eu
cd "$(dirname "$0")/../../.."
work=$(mktemp -d)
trap 'rm -f "$work/test" && rmdir "$work"' EXIT
{
    sed -n "/^cat > .*winmac-family.h.*'HEADER'$/,/^HEADER$/ {/^cat >/d; /^HEADER$/!p; }" tools/macos/metal-bridge.sh
    sed -n '/^#import <AppKit\/AppKit.h>/,/^OBJC$/ { /^OBJC$/!p; }' tools/macos/metal-bridge.sh
    cat <<'TEST'
#include <assert.h>
int main(void)
{
    @autoreleasepool {
        struct mfx_temporal_key key;
        assert(!mfx_hint(NULL, &key));
        assert(!mfx_hint("0", &key));
        assert(!mfx_hint("0x720,1920x1080", &key));
        assert(!mfx_hint("1280x720,1920x1080!", &key));
        assert(!mfx_hint("1280x720,640x480", &key));
        assert(!mfx_hint("1280x720,9999x9999", &key));
        assert(mfx_hint("853x480,1280x720", &key));
        assert(key.in_w == 853 && key.in_h == 480 && key.out_w == 1280 && key.out_h == 720);
        assert(!mfx_take_prewarmed(key));
        id<MTLFXTemporalScaler> standin = (id)[NSObject new];
        prewarm_key = key;
        prewarmed = standin;
        struct mfx_temporal_key changed = key;
        changed.cfg_flags = 1;
        assert(!mfx_take_prewarmed(changed));
        assert(!prewarmed);
        prewarmed = standin;
        changed = key;
        changed.in_w++;
        assert(!mfx_take_prewarmed(changed));
        prewarmed = standin;
        assert(mfx_take_prewarmed(key) == standin);
        assert(!mfx_take_prewarmed(key));
    }
    return 0;
}
TEST
} | /usr/bin/clang -arch x86_64 -mmacosx-version-min=15.0 -fobjc-arc -x objective-c - \
    -iquote tools/metal/frame-replay -iquote tools/metal/bridge \
    tools/metal/bridge/dualsense.m -framework CoreAudio -framework GameController -framework CoreHaptics \
    -framework Metal -framework MetalFX -framework QuartzCore -framework Foundation -framework AppKit -o "$work/test"
"$work/test"

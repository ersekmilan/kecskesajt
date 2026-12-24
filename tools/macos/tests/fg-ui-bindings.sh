#!/bin/sh
# Count UI setter calls in each native interpolation path without a display.
set -eu
ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

for name in fg fg4; do
    file="$ROOT/tools/macos/metal-bridge.sh"
    if [ "$name" = fg4 ]; then file="$ROOT/tools/metal/bridge/mtl4-fx.h"; fi
    # A non-split interpolator must never inherit a split texture.
    grep -q 'e->ui_fmt == (u64)ui_fmt' "$file"
    grep -q 'split ? src.pixelFormat : MTLPixelFormatInvalid' "$file"
    {
        cat <<'OBJC'
#import <Foundation/Foundation.h>
#include <stdio.h>
static int binds, clears, flags;
static BOOL composited;
@interface Spy : NSObject
@property(nonatomic, strong) id outputTexture;
@end
@implementation Spy
- (void)setUiTexture:(id)t { if (t) ++binds; else ++clears; }
- (void)setUiTextureComposited:(BOOL)b { ++flags; composited = b; }
@end
int main(void) {
    @autoreleasepool {
        NSObject *src = [NSObject new];
        for (int split = 1; split >= 0; --split) {
            binds = clears = flags = 0;
            composited = NO;
OBJC
        echo "Spy *$name = [Spy new];"
        sed -n "/$name\\.motionTexture = fg_motion_snap;/,/$name\\.outputTexture = out_c;/{ /motionTexture =/d; /outputTexture =/d; p; }" "$file"
        echo 'int valid = binds == split && flags == split && composited == split && !clears;'
        sed -n "/$name\\.motionTexture = nil;/,/$name\\.outputTexture = nil;/{ /motionTexture =/d; p; }" "$file"
        cat <<'OBJC'
            if (!valid || clears != split || binds != split || flags != split) {
                fprintf(stderr, "split=%d binds=%d flags=%d clears=%d\n", split, binds, flags, clears);
                return 1;
            }
        }
    }
    return 0;
}
OBJC
    } > "$TMP/test.m"
    /usr/bin/clang -fobjc-arc -Wall -Werror -framework Foundation "$TMP/test.m" -o "$TMP/test"
    "$TMP/test"
    echo "$name: split bind, composite and release passed, no unsplit UI writes"
done

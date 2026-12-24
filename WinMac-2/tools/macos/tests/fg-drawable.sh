#!/bin/sh
set -eu
cd "$(dirname "$0")/../../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/winmac-drawable.XXXXXX")
trap 'rm -f "$work/check"; rmdir "$work"' EXIT
{
    cat <<'OBJC'
#import <QuartzCore/QuartzCore.h>
#include <assert.h>

@interface TestLayer : NSObject
@property(nonatomic, strong) id<CAMetalDrawable> first;
@property(nonatomic, strong) id<CAMetalDrawable> second;
@property(nonatomic) unsigned calls;
@end
@implementation TestLayer
- (id<CAMetalDrawable>)nextDrawable {
    return self.calls++ == 0 ? self.first : self.second;
}
@end

typedef unsigned long long u64;
static uint64_t now_ns(void) { return 42; }
OBJC
    sed -n '/^static BOOL fg_drawable_fallback(void)/,/^}/p' tools/macos/metal-bridge.sh
    cat <<'OBJC'
int main(int argc, char **argv) {
    @autoreleasepool {
        assert(argc == 2);
        BOOL enabled = atoi(argv[1]) != 0;
        assert(fg_drawable_fallback() == enabled);
        for (unsigned mask = 0; mask < 8; mask++) {
            TestLayer *layer = [TestLayer new];
            layer.first = mask & 1 ? (id)[NSObject new] : nil;
            layer.second = mask & 2 ? (id)[NSObject new] : nil;
            BOOL want_fg = (mask & 4) != 0;
            struct { uint64_t waited_ns; } args = {0}, *a = &args;
            uint64_t asked = 10, before_fg = 0;
OBJC
    sed -n '/id<CAMetalDrawable> drawable_interp = want_fg/,/^        if (!drawable) {$/ {
        /^        if (!drawable) {$/!p
    }' tools/macos/metal-bridge.sh
    cat <<'OBJC'
            BOOL rescue = enabled && want_fg && layer.first && !layer.second;
            assert(layer.calls == (want_fg ? 2 : 1));
            assert(args.waited_ns == 32);
            assert(drawable == (want_fg && !rescue ? layer.second : layer.first));
            assert(drawable_interp == (want_fg && !rescue ? layer.first : nil));
        }
    }
}
OBJC
} | /usr/bin/clang -arch x86_64 -fobjc-arc -framework Foundation -framework QuartzCore \
    -x objective-c - -o "$work/check"
unset WINMAC_METALFX_FG_FALLBACK
"$work/check" 0
WINMAC_METALFX_FG_FALLBACK=0 "$work/check" 0
WINMAC_METALFX_FG_FALLBACK=1 "$work/check" 1
WINMAC_METALFX_FG_FALLBACK=invalid "$work/check" 0
echo 'Drawable fallback checks passed'

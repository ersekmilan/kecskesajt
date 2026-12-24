#!/bin/sh
# Inspect the descriptor the alias pool passes to Metal, before any allocation.
set -eu
root="$(cd "$(dirname "$0")/../../.." && pwd)"
tmp="$(mktemp -d "${TMPDIR:-/tmp}/winmac-placed.XXXXXX")"
trap 'rm -f "$tmp/check.m" "$tmp/check"; rmdir "$tmp"' EXIT
{
    cat <<'OBJC'
#import <Metal/Metal.h>
#include <assert.h>
#include <stdatomic.h>

typedef uint64_t u64;
typedef int NTSTATUS;
static int family;
static int winmac_family(id gpu) { return family; }
static id<MTLDevice> device;
static MTLTextureUsage seen;
static _Atomic long long placed_heaps, placed_heap_bytes;
static void make_resident(id obj) { abort(); }
static u64 hand_out(id obj) { abort(); }
#define OBJ(handle) ((__bridge id)(void *)(uintptr_t)(handle))

@interface Probe : NSObject
@end
@implementation Probe
- (MTLSizeAndAlign)heapTextureSizeAndAlignWithDescriptor:(MTLTextureDescriptor *)d
{
    seen = d.usage;
    return (MTLSizeAndAlign){256, 256};
}
@end
OBJC
    bridge="$root/tools/macos/metal-bridge.sh"
    sed -n '/^static int format_supports_shader_atomic(/,/^}/p
            /^static MTLTextureUsage sanitize_texture_usage(/,/^}/p
            /^struct placed_args {/,/^}/p' "$bridge"
    cat <<'OBJC'
int main(void)
{
    @autoreleasepool {
        device = (id)[Probe new];
        const MTLTextureUsage base = MTLTextureUsageShaderRead | MTLTextureUsageShaderWrite;
        const MTLTextureUsage atomic = 0x20;
        const MTLPixelFormat formats[] = { MTLPixelFormatR32Uint, MTLPixelFormatR32Sint,
            MTLPixelFormatRG32Uint, MTLPixelFormatRG32Sint, MTLPixelFormatRGBA8Unorm };
        for (family = 1007; family <= 1009; family++)
        for (int i = 0; i < 5; i++)
        for (int samples = 1; samples <= 2; samples++)
        for (int requested = 0; requested <= 1; requested++) {
            struct placed_args a = {
                .type = samples == 1 ? MTLTextureType2D : MTLTextureType2DMultisample,
                .format = formats[i], .width = 16, .height = 16, .samples = samples,
                .usage = base | (requested ? atomic : 0),
            };
            seen = 0;
            placed(&a);
            assert(a.ok);
            int allow = 0;
            if (@available(macOS 14.0, *))
                allow = requested && samples == 1 && (i < 2 || (i < 4 && family >= 1009));
            assert(seen == (base | (allow ? atomic : 0)));
        }
    }
}
OBJC
} > "$tmp/check.m"
/usr/bin/clang -fobjc-arc -framework Metal -framework Foundation "$tmp/check.m" -o "$tmp/check"
"$tmp/check"

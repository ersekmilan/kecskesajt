#!/bin/sh
# Compile the production shader directly from the Metal bridge, without Wine.
set -eu
cd "$(dirname "$0")/../../.."
bridge=tools/macos/metal-bridge.sh
bin=$(mktemp -t winmac-fg-snapshot)
trap 'unlink "$bin"' EXIT
{
    cat <<'HEAD'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <assert.h>
#include <math.h>
static id<MTLDevice> device;
HEAD
    sed -n '
        /^struct fg_snap_args /p
        /^static id<MTLComputePipelineState> fg_snap_pso/p
        /^static int fg_snap_pso_failed;/p
        /^static id<MTLComputePipelineState> mfx_fg_snap_pipeline(/,/^}/p
    ' "$bridge"
    cat <<'TEST'
static id<MTLCommandQueue> queue;
static id<MTLTexture> tex(MTLPixelFormat fmt, int w, int h) {
    MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:fmt
                                                                                 width:w
                                                                                height:h
                                                                             mipmapped:NO];
    d.storageMode = MTLStorageModeShared;
    d.usage = MTLTextureUsageShaderRead | MTLTextureUsageShaderWrite;
    id<MTLTexture> t = [device newTextureWithDescriptor:d];
    assert(t);
    return t;
}
static double finish(id<MTLCommandBuffer> cb) {
    [cb commit];
    [cb waitUntilCompleted];
    if (cb.status != MTLCommandBufferStatusCompleted) {
        NSLog(@"%@", cb.error);
        exit(2);
    }
    return (cb.GPUEndTime - cb.GPUStartTime) * 1e6;
}
static void check_motion(void) {
    enum { w = 19, h = 17 };
    float d[h][w], mv[h][w][2], out[h][w][2], z[h][w];
    id<MTLTexture> t[4];
    for (int k = 0; k < 4; k++)
        t[k] = tex(k % 2 ? MTLPixelFormatRG32Float : MTLPixelFormatR32Float, w, h);
    for (int y = 0; y < h; y++)
        for (int x = 0; x < w; x++) {
            d[y][x] = 0.5;
            mv[y][x][0] = 2;
            mv[y][x][1] = -1;
        }
    d[3][3] = NAN;
    d[4][4] = INFINITY;
    mv[0][0][0] = NAN;
    mv[9][7][1] = INFINITY;
    mv[h - 1][w - 1][1] = -10000;
    // The middle pixel has no valid candidate in its radius-three search.
    for (int y = 5; y <= 11; y++)
        for (int x = 9; x <= 15; x++)
            mv[y][x][0] = NAN;
    [t[0] replaceRegion:MTLRegionMake2D(0, 0, w, h) mipmapLevel:0 withBytes:d bytesPerRow:w * 4];
    [t[1] replaceRegion:MTLRegionMake2D(0, 0, w, h) mipmapLevel:0 withBytes:mv bytesPerRow:w * 8];
    for (int reverse = 0; reverse < 2; reverse++) {
        struct fg_snap_args a = {w, h, 1, 1, reverse, 2};
        id<MTLCommandBuffer> cb = [queue commandBuffer];
        id<MTLComputeCommandEncoder> e = [cb computeCommandEncoder];
        [e setComputePipelineState:mfx_fg_snap_pipeline(1)];
        for (int i = 0; i < 4; i++)
            [e setTexture:t[i] atIndex:i];
        [e setBytes:&a length:sizeof a atIndex:0];
        [e dispatchThreadgroups:MTLSizeMake(2, 2, 1) threadsPerThreadgroup:MTLSizeMake(16, 16, 1)];
        [e endEncoding];
        finish(cb);
        [t[2] getBytes:z bytesPerRow:w * 4 fromRegion:MTLRegionMake2D(0, 0, w, h) mipmapLevel:0];
        [t[3] getBytes:out bytesPerRow:w * 8 fromRegion:MTLRegionMake2D(0, 0, w, h) mipmapLevel:0];
        for (int y = 0; y < h; y++)
            for (int x = 0; x < w; x++) {
                assert(z[y][x] == (isfinite(d[y][x]) ? 0.5f : (reverse ? 0.f : 1.f)));
                if (y == 8 && x == 12)
                    assert(out[y][x][0] == 0 && out[y][x][1] == 0);
                else
                    assert(out[y][x][0] == 2 && out[y][x][1] == -1);
            }
    }
    puts("motion and depth edge cases passed in both depth directions");
}

int main(void) {
    @autoreleasepool {
        device = MTLCreateSystemDefaultDevice();
        queue = [device newCommandQueue];
        assert(queue);
        puts(device.name.UTF8String);
        setenv("WINMAC_METALFX_FG_SAFE_MATH", "1", 0);
        assert(mfx_fg_snap_pipeline(1) && mfx_fg_snap_pipeline(0));
        check_motion();
    }
    return 0;
}
TEST
} | /usr/bin/clang -O2 -fobjc-arc -Wall -fblocks -x objective-c - -framework Metal -framework Foundation -o "$bin"
"$bin"

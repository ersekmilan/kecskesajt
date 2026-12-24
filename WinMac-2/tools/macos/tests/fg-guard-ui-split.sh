#!/bin/sh
# Verifies UI-split-aware FG color/edge guard shaders (fg_guard_split_fragment
# and fg_edge_split_fragment) on a real Metal device with MTL_DEBUG_LAYER=1,
# plus static wiring checks in both Metal 3 and Metal 4 present paths.
set -eu

ROOT="$(cd "$(dirname "$0")/../../.." && pwd)"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/winmac-fg-guard-split.XXXXXX")"
trap 'rm -rf "$TMP"' EXIT

# 1. Static wiring checks (Metal 3 + Metal 4).
grep -q 'fg_guard_split_fragment' "$ROOT/tools/metal/bridge/layer-hud.h"
grep -q 'fg_edge_split_fragment' "$ROOT/tools/metal/bridge/layer-hud.h"
grep -q 'fg_guard_split_pipeline' "$ROOT/tools/macos/metal-bridge.sh"
grep -q 'fg_edge_split_pipeline' "$ROOT/tools/macos/metal-bridge.sh"
grep -q 'fg_guard_split_pipeline' "$ROOT/tools/metal/bridge/mtl4-fx.h"
grep -q 'fg_edge_split_pipeline' "$ROOT/tools/metal/bridge/mtl4-fx.h"
! grep -q 'fg_guard_pipeline && !reset_fg && !split' "$ROOT/tools/macos/metal-bridge.sh"
! grep -q 'fg_guard_pipeline && !disp_reset_fg && !split' "$ROOT/tools/metal/bridge/mtl4-fx.h"

# 2. Extract PRESENT_SOURCE from tools/metal/bridge/layer-hud.h and run GPU tests.
awk '/^static NSString \*const PRESENT_SOURCE = @/{on=1} on{print; if (/";$/) exit}' "$ROOT/tools/metal/bridge/layer-hud.h" > "$TMP/present_src.h"

cat > "$TMP/test.m" <<'OBJC'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "present_src.h"

static id<MTLTexture> make_tex(id<MTLDevice> dev, MTLPixelFormat fmt, NSUInteger w, NSUInteger h, MTLTextureUsage u) {
    MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:fmt width:w height:h mipmapped:NO];
    d.storageMode = MTLStorageModeShared;
    d.usage = u;
    return [dev newTextureWithDescriptor:d];
}

static void fill_px(uint8_t *buf, int w, int x, int y, uint8_t v) {
    size_t off = (size_t)(y * w + x) * 4;
    buf[off + 0] = v; buf[off + 1] = v; buf[off + 2] = v; buf[off + 3] = 255;
}

static uint8_t read_px(const uint8_t *buf, int w, int x, int y) {
    return buf[(size_t)(y * w + x) * 4];
}

static void check(int cond, const char *msg) {
    if (!cond) {
        fprintf(stderr, "fg-guard-ui-split: FAIL: %s\n", msg);
        exit(1);
    }
}

int main(void) {
    @autoreleasepool {
        id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
        check(dev != nil, "no Metal device");
        id<MTLCommandQueue> q = [dev newCommandQueue];
        check(q != nil, "no command queue");

        NSError *err = nil;
        id<MTLLibrary> lib = [dev newLibraryWithSource:PRESENT_SOURCE options:nil error:&err];
        if (!lib) {
            fprintf(stderr, "fg-guard-ui-split: shader compile error: %s\n", err.localizedDescription.UTF8String);
            return 1;
        }

        MTLRenderPipelineDescriptor *pd = [MTLRenderPipelineDescriptor new];
        pd.vertexFunction = [lib newFunctionWithName:@"present_vertex"];
        pd.colorAttachments[0].pixelFormat = MTLPixelFormatBGRA8Unorm;

        pd.fragmentFunction = [lib newFunctionWithName:@"fg_guard_split_fragment"];
        id<MTLRenderPipelineState> pso_guard = [dev newRenderPipelineStateWithDescriptor:pd error:&err];
        check(pso_guard != nil, "fg_guard_split_fragment PSO failed");

        pd.fragmentFunction = [lib newFunctionWithName:@"fg_edge_split_fragment"];
        id<MTLRenderPipelineState> pso_edge = [dev newRenderPipelineStateWithDescriptor:pd error:&err];
        check(pso_edge != nil, "fg_edge_split_fragment PSO failed");

        // 8x8 scene grid:
        //  - (1,1): scene disocclusion white halo: prev=90, curr=94, ui=94 (no HUD), mid=200 -> clamped near 92
        //  - (5,1): bright HUD pixel over agreeing scene: prev=90, curr=94, ui=250, mid=250 -> stays 250
        //  - (1,5): translucent dark HUD box over bright sky: prev=200, curr=200, ui=140, mid=140 -> stays 140
        //  - (6,1) and (6,2): cardinal & diagonal neighbors of HUD at (5,1) with halo mid=200:
        //      linear=0, 1:1 -> clamped near 92
        //      linear=1 or upscaled mid -> protected (stays near 200)
        enum { W = 8, H = 8, MW = 16, MH = 16 };
        uint8_t prev_px[W * H * 4], curr_px[W * H * 4], ui_px[W * H * 4], mid_px[W * H * 4];
        for (int y = 0; y < H; ++y) {
            for (int x = 0; x < W; ++x) {
                fill_px(prev_px, W, x, y, 90);
                fill_px(curr_px, W, x, y, 94);
                fill_px(ui_px,   W, x, y, 94);
                fill_px(mid_px,  W, x, y, 200);
            }
        }
        // Bright HUD at (5,1)
        fill_px(ui_px, W, 5, 1, 250);
        fill_px(mid_px, W, 5, 1, 250);
        // Translucent dark HUD box at (1,5) over bright sky
        fill_px(prev_px, W, 1, 5, 200);
        fill_px(curr_px, W, 1, 5, 200);
        fill_px(ui_px,   W, 1, 5, 140);
        fill_px(mid_px,  W, 1, 5, 140);

        id<MTLTexture> t_prev = make_tex(dev, MTLPixelFormatBGRA8Unorm, W, H, MTLTextureUsageShaderRead);
        id<MTLTexture> t_curr = make_tex(dev, MTLPixelFormatBGRA8Unorm, W, H, MTLTextureUsageShaderRead);
        id<MTLTexture> t_ui   = make_tex(dev, MTLPixelFormatBGRA8Unorm, W, H, MTLTextureUsageShaderRead);
        id<MTLTexture> t_mid  = make_tex(dev, MTLPixelFormatBGRA8Unorm, W, H, MTLTextureUsageShaderRead);
        id<MTLTexture> t_out  = make_tex(dev, MTLPixelFormatBGRA8Unorm, W, H, MTLTextureUsageRenderTarget);

        MTLRegion r8 = MTLRegionMake2D(0, 0, W, H);
        [t_prev replaceRegion:r8 mipmapLevel:0 withBytes:prev_px bytesPerRow:W * 4];
        [t_curr replaceRegion:r8 mipmapLevel:0 withBytes:curr_px bytesPerRow:W * 4];
        [t_ui   replaceRegion:r8 mipmapLevel:0 withBytes:ui_px   bytesPerRow:W * 4];
        [t_mid  replaceRegion:r8 mipmapLevel:0 withBytes:mid_px  bytesPerRow:W * 4];

        // Test 1: fg_guard_split_fragment (linear=0, 1:1)
        {
            uint32_t linear = 0;
            id<MTLCommandBuffer> cb = [q commandBuffer];
            MTLRenderPassDescriptor *rp = [MTLRenderPassDescriptor renderPassDescriptor];
            rp.colorAttachments[0].texture = t_out;
            rp.colorAttachments[0].loadAction = MTLLoadActionDontCare;
            rp.colorAttachments[0].storeAction = MTLStoreActionStore;
            id<MTLRenderCommandEncoder> enc = [cb renderCommandEncoderWithDescriptor:rp];
            [enc setRenderPipelineState:pso_guard];
            [enc setFragmentTexture:t_mid  atIndex:0];
            [enc setFragmentTexture:t_prev atIndex:1];
            [enc setFragmentTexture:t_curr atIndex:2];
            [enc setFragmentTexture:t_ui   atIndex:3];
            [enc setFragmentBytes:&linear length:sizeof(linear) atIndex:0];
            [enc drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
            [enc endEncoding];
            [cb commit];
            [cb waitUntilCompleted];
            check(cb.status == MTLCommandBufferStatusCompleted, "guard linear=0 CB failed");

            uint8_t out_px[W * H * 4];
            [t_out getBytes:out_px bytesPerRow:W * 4 fromRegion:r8 mipmapLevel:0];
            uint8_t scene_halo = read_px(out_px, W, 1, 1);
            uint8_t bright_hud = read_px(out_px, W, 5, 1);
            uint8_t dark_hud   = read_px(out_px, W, 1, 5);
            uint8_t adj_scene  = read_px(out_px, W, 6, 1);
            check(scene_halo >= 90 && scene_halo <= 94, "linear=0 did not clamp scene halo");
            check(bright_hud == 250, "linear=0 altered bright HUD pixel");
            check(dark_hud == 140, "linear=0 altered translucent dark HUD pixel");
            check(adj_scene >= 90 && adj_scene <= 94, "linear=0 1:1 should clamp adjacent scene pixel");
        }

        // Test 2: fg_guard_split_fragment with 2x upscaled mid (spatial scaler -> expand=true)
        {
            uint8_t mid2_px[MW * MH * 4];
            for (int y = 0; y < MH; ++y) {
                for (int x = 0; x < MW; ++x) {
                    fill_px(mid2_px, MW, x, y, read_px(mid_px, W, x / 2, y / 2));
                }
            }
            id<MTLTexture> t_mid2 = make_tex(dev, MTLPixelFormatBGRA8Unorm, MW, MH, MTLTextureUsageShaderRead);
            [t_mid2 replaceRegion:MTLRegionMake2D(0, 0, MW, MH) mipmapLevel:0 withBytes:mid2_px bytesPerRow:MW * 4];

            uint32_t linear = 0;
            id<MTLCommandBuffer> cb = [q commandBuffer];
            MTLRenderPassDescriptor *rp = [MTLRenderPassDescriptor renderPassDescriptor];
            rp.colorAttachments[0].texture = t_out;
            rp.colorAttachments[0].loadAction = MTLLoadActionDontCare;
            rp.colorAttachments[0].storeAction = MTLStoreActionStore;
            id<MTLRenderCommandEncoder> enc = [cb renderCommandEncoderWithDescriptor:rp];
            [enc setRenderPipelineState:pso_guard];
            [enc setFragmentTexture:t_mid2 atIndex:0];
            [enc setFragmentTexture:t_prev atIndex:1];
            [enc setFragmentTexture:t_curr atIndex:2];
            [enc setFragmentTexture:t_ui   atIndex:3];
            [enc setFragmentBytes:&linear length:sizeof(linear) atIndex:0];
            [enc drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
            [enc endEncoding];
            [cb commit];
            [cb waitUntilCompleted];
            check(cb.status == MTLCommandBufferStatusCompleted, "guard upscaled CB failed");

            uint8_t out_px[W * H * 4];
            [t_out getBytes:out_px bytesPerRow:W * 4 fromRegion:r8 mipmapLevel:0];
            uint8_t far_halo  = read_px(out_px, W, 1, 1);
            uint8_t card_edge = read_px(out_px, W, 6, 1);
            uint8_t diag_edge = read_px(out_px, W, 6, 2);
            check(far_halo >= 90 && far_halo <= 94, "upscaled did not clamp distant scene halo");
            check(card_edge == 200, "upscaled did not protect cardinal HUD fringe");
            check(diag_edge == 200, "upscaled did not protect diagonal HUD fringe");
        }

        // Test 3: fg_edge_split_fragment (all 6 textures + 2 buffers)
        {
            id<MTLTexture> t_mv = make_tex(dev, MTLPixelFormatRG32Float, W, H, MTLTextureUsageShaderRead);
            id<MTLTexture> t_dp = make_tex(dev, MTLPixelFormatR32Float, W, H, MTLTextureUsageShaderRead);
            float mv_zero[W * H * 2]; memset(mv_zero, 0, sizeof(mv_zero));
            float dp_val[W * H]; for (int i = 0; i < W * H; ++i) dp_val[i] = 0.5f;
            [t_mv replaceRegion:r8 mipmapLevel:0 withBytes:mv_zero bytesPerRow:W * 8];
            [t_dp replaceRegion:r8 mipmapLevel:0 withBytes:dp_val  bytesPerRow:W * 4];

            uint32_t linear = 0;
            float params[4] = { 1.0f, 1.0f, 1.0f, 0.0f };
            id<MTLCommandBuffer> cb = [q commandBuffer];
            MTLRenderPassDescriptor *rp = [MTLRenderPassDescriptor renderPassDescriptor];
            rp.colorAttachments[0].texture = t_out;
            rp.colorAttachments[0].loadAction = MTLLoadActionDontCare;
            rp.colorAttachments[0].storeAction = MTLStoreActionStore;
            id<MTLRenderCommandEncoder> enc = [cb renderCommandEncoderWithDescriptor:rp];
            [enc setRenderPipelineState:pso_edge];
            [enc setFragmentTexture:t_mid  atIndex:0];
            [enc setFragmentTexture:t_prev atIndex:1];
            [enc setFragmentTexture:t_curr atIndex:2];
            [enc setFragmentTexture:t_mv   atIndex:3];
            [enc setFragmentTexture:t_dp   atIndex:4];
            [enc setFragmentTexture:t_ui   atIndex:5];
            [enc setFragmentBytes:&linear length:sizeof(linear) atIndex:0];
            [enc setFragmentBytes:params  length:sizeof(params) atIndex:1];
            [enc drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
            [enc endEncoding];
            [cb commit];
            [cb waitUntilCompleted];
            check(cb.status == MTLCommandBufferStatusCompleted, "edge split CB failed");

            uint8_t out_px[W * H * 4];
            [t_out getBytes:out_px bytesPerRow:W * 4 fromRegion:r8 mipmapLevel:0];
            check(read_px(out_px, W, 1, 1) >= 90 && read_px(out_px, W, 1, 1) <= 94, "edge split did not clamp scene halo");
            check(read_px(out_px, W, 5, 1) == 250, "edge split altered bright HUD pixel");
            check(read_px(out_px, W, 1, 5) == 140, "edge split altered translucent dark HUD pixel");
        }

        printf("fg-guard-ui-split: ok\n");
        return 0;
    }
}
OBJC

clang -Wall -Wextra -Werror -fobjc-arc -framework Foundation -framework Metal -I"$TMP" "$TMP/test.m" -o "$TMP/test"
"$TMP/test"

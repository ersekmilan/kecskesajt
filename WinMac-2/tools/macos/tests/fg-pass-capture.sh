#!/bin/sh
# Verifies Metal 3 render-pass depth/MV capture for MetalFX Frame Generation
# (WINMAC_METALFX_FG_PASS_CAPTURE=1): full bridge build + live Metal 3 pass-tracking
# and pre-overwrite detection test without title files.
set -eu
ROOT="$(cd "$(dirname "$0")/../../.." && pwd)"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

WINCC="${WINDOWS_CC:-$(command -v x86_64-w64-mingw32-gcc 2>/dev/null || echo /opt/homebrew/bin/x86_64-w64-mingw32-gcc)}"
if [ -x "$WINCC" ]; then
    sh "$ROOT/tools/macos/metal-bridge.sh" "$TMP/out" "$WINCC"
fi

cat > "$TMP/fg_pass_test.m" <<'OBJC'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef uint64_t u64;
#ifndef WINMAC_HAVE_MTL4
#define WINMAC_HAVE_MTL4 0
#endif
static id<MTLDevice> device;
static id<MTLCommandQueue> queue;
static id<MTLFence> fence;
static id<MTLTexture> fg_depth_r32f, fg_motion_snap;
static u64 fg_depth_w, fg_depth_h, fg_depth_fmt, fg_depth_usage;
static u64 fg_mv_w, fg_mv_h, fg_mv_fmt, fg_mv_usage;
static NSUInteger fg_snap_w, fg_snap_h;
static float fg_snap_mv_sx, fg_snap_mv_sy, fg_snap_near, fg_snap_far, fg_snap_fov, fg_snap_dt;
static int fg_snap_depth_rev, fg_snap_reset;
static _Atomic int fg_snap_valid;
static int fg_mv_scale_custom;
static float fg_mv_sx = 1.0f, fg_mv_sy = 1.0f;
struct fg_snap_args { uint32_t w; uint32_t h; float mv_sx; float mv_sy; uint32_t depth_rev; uint32_t clean; };
static int fg_clean(void) { return 1; }
static id<MTLComputePipelineState> mfx_fg_snap_pipeline(int r) { (void)r; return nil; }
static id<MTLTexture> mfx_ensure_private_tex(
    __strong id<MTLTexture> *s, u64 *w, u64 *h, u64 *f, u64 *u,
    NSUInteger nw, NSUInteger nh, MTLPixelFormat nf, MTLTextureUsage nu, NSMutableArray *r) {
    (void)s; (void)w; (void)h; (void)f; (void)u; (void)nw; (void)nh; (void)nf; (void)nu; (void)r;
    return nil;
}
static id g_objs[4];
#define OBJ(h) g_objs[(h)]
static BOOL fg_project_enabled, fg_project_failed;
static id<MTLComputePipelineState> fg_risk_pso;
static id<MTLBuffer> fg_motion_risk(id<MTLComputeCommandEncoder> e, id<MTLTexture> m, float sx, float sy) {
    (void)e; (void)m; (void)sx; (void)sy; return nil;
}
static void fg_motion_result(BOOL fast) { (void)fast; }

#include "fg-pass-capture.h"

int main(void) {
    @autoreleasepool {
        device = MTLCreateSystemDefaultDevice();
        if (!device) { fprintf(stderr, "no Metal device\n"); return 1; }
        if (!fg_pass_capture_enabled()) { fprintf(stderr, "fg_pass_capture_enabled was 0\n"); return 2; }

        MTLTextureDescriptor *dd = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatDepth32Float width:640 height:360 mipmapped:NO];
        dd.storageMode = MTLStorageModePrivate;
        dd.usage = MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead;
        id<MTLTexture> dtex = [device newTextureWithDescriptor:dd];

        MTLTextureDescriptor *md = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRG16Float width:640 height:360 mipmapped:NO];
        md.storageMode = MTLStorageModePrivate;
        md.usage = MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead;
        id<MTLTexture> mtex = [device newTextureWithDescriptor:md];
        if (!dtex || !mtex) return 3;
        g_objs[1] = mtex;
        g_objs[2] = dtex;

        // Metal 3 render pass descriptor tracking + reverse-Z inference.
        MTLRenderPassDescriptor *p3 = [MTLRenderPassDescriptor renderPassDescriptor];
        p3.colorAttachments[0].texture = mtex;
        p3.colorAttachments[0].loadAction = MTLLoadActionClear;
        p3.colorAttachments[0].storeAction = MTLStoreActionStore;
        p3.depthAttachment.texture = dtex;
        p3.depthAttachment.loadAction = MTLLoadActionClear;
        p3.depthAttachment.storeAction = MTLStoreActionStore;
        p3.depthAttachment.clearDepth = 0.0;
        fg_pass_note_m3_pass(p3, (1u << 0) | FG_DEPTH_WRITE, fg_pass_reverse_for_compare(MTLCompareFunctionGreaterEqual));
        struct fg_pass_targets *found = fg_pass_find_targets(nil);
        if (!found || found->depth != dtex || found->motion != mtex || found->depth_reversed != 1
            || !atomic_load(&fg_pass_ready)) {
            fprintf(stderr, "Metal 3 pass capture failed to record (depth, motion)\n");
            return 4;
        }

        // Pre-overwrite detection: incoming K_PASS clearing mtex (loadAction=1=Clear, storeAction=0=Store).
        u64 kp[52];
        memset(kp, 0, sizeof(kp));
        kp[0] = 1; // motion handle
        kp[2] = 1; // load=Clear, store=Store
        struct fg_pass_targets *ow = NULL;
        if (!fg_pass_will_overwrite(kp, &ow) || ow != found) {
            fprintf(stderr, "fg_pass_will_overwrite missed motion clear\n");
            return 5;
        }
        fg_pass_reset_frame();
        if (atomic_load(&fg_pass_ready) || fg_pass_find_targets(nil) != NULL) {
            fprintf(stderr, "fg_pass_reset_frame did not clear state\n");
            return 6;
        }
#if WINMAC_HAVE_MTL4
        if (@available(macOS 26.0, *)) {
            MTL4RenderPassDescriptor *p4 = [MTL4RenderPassDescriptor new];
            p4.colorAttachments[0].texture = mtex;
            p4.colorAttachments[0].loadAction = MTLLoadActionClear;
            p4.colorAttachments[0].storeAction = MTLStoreActionStore;
            p4.depthAttachment.texture = dtex;
            p4.depthAttachment.loadAction = MTLLoadActionClear;
            p4.depthAttachment.storeAction = MTLStoreActionStore;
            p4.depthAttachment.clearDepth = 0.0;
            fg_pass_note_m4_pass(p4, 640, 360, 1, (1u << 0) | FG_DEPTH_WRITE, fg_pass_reverse_for_compare(MTLCompareFunctionGreaterEqual));
            struct fg_pass_targets *found4 = fg_pass_find_targets(nil);
            if (!found4 || found4->depth != dtex || found4->motion != mtex || found4->depth_reversed != 1
                || !atomic_load(&fg_pass_ready)) {
                fprintf(stderr, "Metal 4 pass capture failed to record (depth, motion)\n");
                return 7;
            }
            struct fg_pass_targets *ow4 = NULL;
            if (!fg_pass_will_overwrite(kp, &ow4) || ow4 != found4) {
                fprintf(stderr, "Metal 4 fg_pass_will_overwrite missed motion clear\n");
                return 8;
            }
            fg_pass_reset_frame();
            if (atomic_load(&fg_pass_ready) || fg_pass_find_targets(nil) != NULL) {
                fprintf(stderr, "Metal 4 fg_pass_reset_frame did not clear state\n");
                return 9;
            }
        }
#endif
        return 0;
    }
}
OBJC

/usr/bin/clang -arch arm64 -mmacosx-version-min=15.0 -O2 -fobjc-arc -Wall -Wno-unused-function \
    -Werror=unguarded-availability-new -iquote "$ROOT/tools/metal/bridge" \
    -framework Foundation -framework Metal -x objective-c "$TMP/fg_pass_test.m" -o "$TMP/fg_pass_test"

WINMAC_METALFX_FG_PASS_CAPTURE=1 "$TMP/fg_pass_test"

/usr/bin/clang -arch arm64 -mmacosx-version-min=15.0 -DWINMAC_HAVE_MTL4=1 -O2 -fobjc-arc -Wall -Wno-unused-function \
    -Werror=unguarded-availability-new -iquote "$ROOT/tools/metal/bridge" \
    -framework Foundation -framework Metal -x objective-c "$TMP/fg_pass_test.m" -o "$TMP/fg_pass_test_m4"
WINMAC_METALFX_FG_PASS_CAPTURE=1 "$TMP/fg_pass_test_m4"
echo "FG render-pass capture checks passed"

#!/bin/sh
# Verifies inline Metal 4 FX (MTL4FXTemporalScaler, MTL4FXSpatialScaler,
# MTL4FXFrameInterpolator, present_mtl4_body):
# 1. Builds the full dual-arch bridge (x86_64 .so + arm64 .dylib).
# 2. Verifies -DWINMAC_HAVE_MTL4=0 compiles cleanly at macOS 15.0 on both arches.
# 3. On macOS 26+ Apple Silicon, runs live GPU tests for:
#    - K_TEMPORAL_UPSCALE mode 0 -> inline MTL4FXTemporalScaler + FG snapshot
#    - K_TEMPORAL_UPSCALE mode 1 -> inline MTL4FXSpatialScaler
#    - Standalone MTL4FXFrameInterpolator creation & inline MTL4CommandBuffer encode.
set -eu

ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
TMP=$(mktemp -d "${TMPDIR:-/tmp}/mtl4-fx-test.XXXXXX")
trap 'rm -rf "$TMP"' EXIT

MINGW_CC=${WINDOWS_CC:-$(command -v x86_64-w64-mingw32-gcc || true)}
if [ -z "$MINGW_CC" ]; then
    echo "mtl4-fx.sh: x86_64-w64-mingw32-gcc not found" >&2
    exit 1
fi

# 1. Full dual-arch bridge build.
sh "$ROOT/tools/macos/metal-bridge.sh" "$TMP/out" "$MINGW_CC"
test -f "$TMP/out/x86_64-unix/winmac_metal.so"
test -f "$TMP/out/arm64-unix/winmac_metal.dylib"
nm -gU "$TMP/out/x86_64-unix/winmac_metal.so" | grep -q ___wine_unix_call_funcs
nm -gU "$TMP/out/arm64-unix/winmac_metal.dylib" | grep -q ___wine_unix_call_funcs

# 2. Verify -DWINMAC_HAVE_MTL4=0 compiles cleanly on both x86_64 and arm64 at macOS 15.0.
sed -n '/^#import <AppKit\/AppKit.h>/,/^OBJC$/p' "$ROOT/tools/macos/metal-bridge.sh" | sed '$d' > "$TMP/bridge.m"
for arch in x86_64 arm64; do
    /usr/bin/clang -include "$TMP/out/winmac-family.h" -arch "$arch" \
        -mmacosx-version-min=15.0 -DWINMAC_HAVE_MTL4=0 -O2 -fobjc-arc -Wall -Wno-unused-function \
        -Werror=unguarded-availability-new \
        -iquote "$ROOT/tools/metal/frame-replay" -iquote "$ROOT/tools/metal/bridge" \
        -I"$ROOT" -c -x objective-c "$TMP/bridge.m" -o "$TMP/bridge-$arch.o"
done

# Fit a saved counter again when the interpolated drawable changes size.
# Exercise the two call sites without opening a display or sampling FPS.
{
    printf '%s\n' '#import <Metal/Metal.h>' '#include <assert.h>' '#include <math.h>'
    sed -n '/^static CGSize hud_window_points;/p; /^struct fps_hud_uniform {/,/^};/p; /^static void fit_fps_hud(/,/^}/p' "$TMP/bridge.m" "$ROOT/tools/metal/bridge/layer-hud.h"
    cat <<'OBJC'
int main(void) {
    struct fps_hud_uniform hud = {0};
    hud.inv_target[2] = 2;
    hud_window_points = (CGSize){1280, 800};
    CGSize target = {2560, 1600}, viewport = {2560, 1440};
OBJC
    sed -n '/^[[:space:]]*fit_fps_hud(&hud,/p' "$ROOT/tools/metal/bridge/mtl4-fx.h"
    cat <<'OBJC'
    assert(fabsf(hud.inv_target[0] * 2560 - 1) < 1e-6f);
    assert(fabsf(hud.inv_target[1] * 1440 - 1) < 1e-6f);
    struct fps_hud_uniform fg_hud_last = hud;
    hud_window_points = (CGSize){960, 540};
    CGSize itarget = {960, 540}, iviewport = itarget;
OBJC
    sed -n '/^[[:space:]]*fit_fps_hud(&fg_hud_last,/p' "$ROOT/tools/metal/bridge/mtl4-fx.h"
    cat <<'OBJC'
    assert(fabsf(fg_hud_last.inv_target[0] * 960 - 0.5f) < 1e-6f);
    assert(fabsf(fg_hud_last.inv_target[1] * 540 - 0.5f) < 1e-6f);
}
OBJC
} > "$TMP/hud.m"
/usr/bin/clang -Wall -Wextra -Werror "$TMP/hud.m" -o "$TMP/hud"
"$TMP/hud"

# 3. Live MetalFX 4 GPU test.
{
    cat <<'HDR'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#import <MetalFX/MetalFX.h>
#include "tools/metal/fg-projection/projected.h"
#include <dlfcn.h>
#include <math.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
typedef uint64_t u64;
HDR
    sed -n '/^#define ABI /p; /^struct init_args /p; /^struct release_args /p; /^struct submit_args /p; /^struct wait_args /p; /^struct texture_args /p; /^struct new_buffer_args /p' "$ROOT/tools/macos/metal-bridge.sh"
    cat <<'OBJC'
static u64 f32_bits(float v) { uint32_t u = 0; memcpy(&u, &v, 4); return (u64)u; }
static uint16_t f32_to_f16(float f) {
    _Float16 h = (_Float16)f;
    uint16_t u = 0;
    memcpy(&u, &h, 2);
    return u;
}
static float f16_to_f32(uint16_t u) {
    _Float16 h = 0;
    memcpy(&h, &u, 2);
    return (float)h;
}

static int test_fg4_direct(void) {
    if (@available(macOS 26.0, *)) {
        id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
        if (!dev || ![MTLFXFrameInterpolatorDescriptor supportsMetal4FX:dev]) return 0;
        NSError *err = nil;
        id<MTL4CommandQueue> q4 = [dev newMTL4CommandQueue];
        id<MTL4Compiler> comp = [dev newCompilerWithDescriptor:[MTL4CompilerDescriptor new] error:&err];
        id<MTL4CommandAllocator> alloc = [dev newCommandAllocator];
        id<MTL4CommandBuffer> cb4 = [dev newCommandBuffer];
        if (!q4 || !comp || !alloc || !cb4) return 30;

        MTLFXFrameInterpolatorDescriptor *d = [MTLFXFrameInterpolatorDescriptor new];
        d.colorTextureFormat = MTLPixelFormatRGBA16Float;
        d.outputTextureFormat = MTLPixelFormatRGBA16Float;
        d.depthTextureFormat = MTLPixelFormatR32Float;
        d.motionTextureFormat = MTLPixelFormatRG16Float;
        d.inputWidth = 64; d.inputHeight = 64;
        d.outputWidth = 128; d.outputHeight = 128;
        id<MTL4FXFrameInterpolator> fg4 = [d newFrameInterpolatorWithDevice:dev compiler:comp];
        if (!fg4) { fprintf(stderr, "direct MTL4FXFrameInterpolator creation failed\n"); return 31; }

        MTLTextureDescriptor *cd = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA16Float width:128 height:128 mipmapped:NO];
        cd.storageMode = MTLStorageModePrivate;
        cd.usage = fg4.colorTextureUsage | fg4.outputTextureUsage | MTLTextureUsageShaderRead;
        id<MTLTexture> c0 = [dev newTextureWithDescriptor:cd];
        id<MTLTexture> c1 = [dev newTextureWithDescriptor:cd];
        id<MTLTexture> cout = [dev newTextureWithDescriptor:cd];

        MTLTextureDescriptor *dd = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatR32Float width:64 height:64 mipmapped:NO];
        dd.storageMode = MTLStorageModePrivate; dd.usage = fg4.depthTextureUsage | MTLTextureUsageShaderRead;
        id<MTLTexture> dtex = [dev newTextureWithDescriptor:dd];

        MTLTextureDescriptor *md = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRG16Float width:64 height:64 mipmapped:NO];
        md.storageMode = MTLStorageModePrivate; md.usage = fg4.motionTextureUsage | MTLTextureUsageShaderRead;
        id<MTLTexture> mtex = [dev newTextureWithDescriptor:md];
        if (!c0 || !c1 || !cout || !dtex || !mtex) return 32;

        MTLResidencySetDescriptor *rsd = [MTLResidencySetDescriptor new];
        rsd.initialCapacity = 16;
        id<MTLResidencySet> rs = [dev newResidencySetWithDescriptor:rsd error:&err];
        if (!rs) return 33;
        [rs addAllocation:c0]; [rs addAllocation:c1]; [rs addAllocation:cout];
        [rs addAllocation:dtex]; [rs addAllocation:mtex];
        [rs commit]; [rs requestResidency];
        [q4 addResidencySet:rs];

        [alloc reset];
        [cb4 beginCommandBufferWithAllocator:alloc];
        fg4.colorTexture = c1; fg4.prevColorTexture = c0;
        fg4.depthTexture = dtex; fg4.motionTexture = mtex;
        fg4.outputTexture = cout;
        fg4.motionVectorScaleX = 1.0f; fg4.motionVectorScaleY = 1.0f;
        fg4.deltaTime = 1.0f / 30.0f;
        fg4.nearPlane = 0.1f; fg4.farPlane = 1000.0f;
        fg4.fieldOfView = 60.0f; fg4.aspectRatio = 1.0f;
        fg4.shouldResetHistory = YES;
        fg4.depthReversed = YES;
        [fg4 encodeToCommandBuffer:cb4];
        [cb4 endCommandBuffer];

        dispatch_semaphore_t sem = dispatch_semaphore_create(0);
        __block NSError *cb_err = nil;
        MTL4CommitOptions *opts = [MTL4CommitOptions new];
        [opts addFeedbackHandler:^(id<MTL4CommitFeedback> fb) {
            cb_err = fb.error;
            dispatch_semaphore_signal(sem);
        }];
        [q4 commit:&cb4 count:1 options:opts];
        if (dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, 10 * NSEC_PER_SEC)) != 0) return 34;
        if (cb_err) { fprintf(stderr, "direct MTL4FXFrameInterpolator GPU error: %s\n", cb_err.localizedDescription.UTF8String ?: "?"); return 35; }

        // Direct Metal 4 projected FG smoke test (1280x720 -> 2560x1440).
        if (!fg_project_compile(dev)) return 36;
        NSUInteger pw = 1280, ph = 720, outW = 2560, outH = 1440;
        MTLTextureDescriptor *pcd = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm width:outW height:outH mipmapped:NO];
        pcd.storageMode = MTLStorageModePrivate;
        pcd.usage = MTLTextureUsageShaderRead | MTLTextureUsageShaderWrite;
        id<MTLTexture> pcur = [dev newTextureWithDescriptor:pcd];
        id<MTLTexture> pprev = [dev newTextureWithDescriptor:pcd];
        id<MTLTexture> pui = [dev newTextureWithDescriptor:pcd];
        id<MTLTexture> pdst = [dev newTextureWithDescriptor:pcd];
        MTLTextureDescriptor *pdd = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatR32Float width:pw height:ph mipmapped:NO];
        pdd.storageMode = MTLStorageModePrivate; pdd.usage = MTLTextureUsageShaderRead;
        id<MTLTexture> pdep = [dev newTextureWithDescriptor:pdd];
        MTLTextureDescriptor *pmd = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRG16Float width:pw height:ph mipmapped:NO];
        pmd.storageMode = MTLStorageModePrivate; pmd.usage = MTLTextureUsageShaderRead;
        id<MTLTexture> pmv = [dev newTextureWithDescriptor:pmd];
        if (!pcur || !pprev || !pui || !pdst || !pdep || !pmv) return 37;
        if (!fg_project_init(dev, pdep, pmv)) return 38;

        id<MTLBuffer> psrcbuf = [dev newBufferWithLength:outW * outH * 4 options:MTLResourceStorageModeShared];
        id<MTLBuffer> pdstbuf = [dev newBufferWithLength:outW * outH * 4 options:MTLResourceStorageModeShared];
        id<MTLBuffer> pargbuf = [dev newBufferWithLength:4096 options:MTLResourceStorageModeShared];
        if (!psrcbuf || !pdstbuf || !pargbuf) return 39;
        uint8_t *sp = (uint8_t *)psrcbuf.contents;
        for (NSUInteger i = 0; i < outW * outH; i++) { sp[4*i] = 180; sp[4*i+1] = 90; sp[4*i+2] = 60; sp[4*i+3] = 255; }
        memset(pdstbuf.contents, 0, outW * outH * 4);

        MTL4ArgumentTableDescriptor *atd = [MTL4ArgumentTableDescriptor new];
        atd.maxBufferBindCount = 4; atd.maxTextureBindCount = 8;
        id<MTL4ArgumentTable> pat = [dev newArgumentTableWithDescriptor:atd error:&err];
        if (!pat) return 40;

        MTLResidencySetDescriptor *prsd = [MTLResidencySetDescriptor new];
        prsd.initialCapacity = 16;
        id<MTLResidencySet> prs = [dev newResidencySetWithDescriptor:prsd error:&err];
        if (!prs) return 41;
        [prs addAllocation:pcur]; [prs addAllocation:pprev]; [prs addAllocation:pui]; [prs addAllocation:pdst];
        [prs addAllocation:pdep]; [prs addAllocation:pmv];
        [prs addAllocation:fg_project_map]; [prs addAllocation:fg_project_camera];
        [prs addAllocation:fg_project_depth]; [prs addAllocation:fg_project_motion];
        [prs addAllocation:psrcbuf]; [prs addAllocation:pdstbuf]; [prs addAllocation:pargbuf];
        [prs commit]; [prs requestResidency];
        [q4 addResidencySet:prs];

        float focal = 0.5f * ph / tanf(60.0f * (float)(M_PI / 360.0));
        FGProjectParams pargs = { (uint32_t)pw, (uint32_t)ph, (uint32_t)outW, (uint32_t)outH,
            1.0f, 1.0f, 1u, 0u, focal, 1.0f / focal, (float)(outW * ph) / (float)(outH * pw), 0 };
        memcpy(pargbuf.contents, &pargs, sizeof(pargs));

        [alloc reset];
        [cb4 beginCommandBufferWithAllocator:alloc];
        id<MTL4ComputeCommandEncoder> pce = [cb4 computeCommandEncoder];
        if (!pce) return 42;
        [pce copyFromBuffer:psrcbuf sourceOffset:0 sourceBytesPerRow:outW * 4 sourceBytesPerImage:outW * outH * 4
                 sourceSize:MTLSizeMake(outW, outH, 1) toTexture:pcur destinationSlice:0 destinationLevel:0 destinationOrigin:MTLOriginMake(0, 0, 0)];
        [pce copyFromBuffer:psrcbuf sourceOffset:0 sourceBytesPerRow:outW * 4 sourceBytesPerImage:outW * outH * 4
                 sourceSize:MTLSizeMake(outW, outH, 1) toTexture:pprev destinationSlice:0 destinationLevel:0 destinationOrigin:MTLOriginMake(0, 0, 0)];
        [pce copyFromBuffer:psrcbuf sourceOffset:0 sourceBytesPerRow:outW * 4 sourceBytesPerImage:outW * outH * 4
                 sourceSize:MTLSizeMake(outW, outH, 1) toTexture:pui destinationSlice:0 destinationLevel:0 destinationOrigin:MTLOriginMake(0, 0, 0)];
        [pce fillBuffer:fg_project_map range:NSMakeRange(0, pw * ph * 8) value:0];
        [pce barrierAfterEncoderStages:MTLStageBlit beforeEncoderStages:MTLStageDispatch visibilityOptions:MTL4VisibilityOptionDevice];
        [pce setArgumentTable:pat];
        [pce setComputePipelineState:fg_camera_pso];
        [pat setTexture:pdep.gpuResourceID atIndex:0];
        [pat setTexture:pmv.gpuResourceID atIndex:1];
        [pat setTexture:pdep.gpuResourceID atIndex:6];
        [pat setTexture:pmv.gpuResourceID atIndex:7];
        [pat setAddress:fg_project_map.gpuAddress atIndex:0];
        [pat setAddress:pargbuf.gpuAddress atIndex:1];
        [pat setAddress:fg_project_camera.gpuAddress atIndex:2];
        [pce dispatchThreadgroups:MTLSizeMake(1, 1, 1) threadsPerThreadgroup:MTLSizeMake(128, 1, 1)];
        [pce barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageDispatch visibilityOptions:MTL4VisibilityOptionDevice];
        [pce setComputePipelineState:fg_project_pso];
        MTLSize pshape = MTLSizeMake(16, 8, 1);
        [pce dispatchThreads:MTLSizeMake(pw, ph, 1) threadsPerThreadgroup:pshape];
        [pce barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageDispatch visibilityOptions:MTL4VisibilityOptionDevice];
        [pce setComputePipelineState:fg_synthesize_pso];
        [pat setTexture:pcur.gpuResourceID atIndex:2];
        [pat setTexture:pprev.gpuResourceID atIndex:3];
        [pat setTexture:pui.gpuResourceID atIndex:4];
        [pat setTexture:pdst.gpuResourceID atIndex:5];
        [pce dispatchThreads:MTLSizeMake(outW, outH, 1) threadsPerThreadgroup:pshape];
        [pce barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageBlit visibilityOptions:MTL4VisibilityOptionDevice];
        [pce copyFromTexture:pdep toTexture:fg_project_depth];
        [pce copyFromTexture:pmv toTexture:fg_project_motion];
        [pce copyFromTexture:pdst sourceSlice:0 sourceLevel:0 sourceOrigin:MTLOriginMake(0, 0, 0)
                  sourceSize:MTLSizeMake(outW, outH, 1) toBuffer:pdstbuf destinationOffset:0
        destinationBytesPerRow:outW * 4 destinationBytesPerImage:outW * outH * 4];
        [pce endEncoding];
        [cb4 endCommandBuffer];

        dispatch_semaphore_t psem = dispatch_semaphore_create(0);
        __block NSError *pcb_err = nil;
        MTL4CommitOptions *popts = [MTL4CommitOptions new];
        [popts addFeedbackHandler:^(id<MTL4CommitFeedback> fb) {
            pcb_err = fb.error;
            dispatch_semaphore_signal(psem);
        }];
        [q4 commit:&cb4 count:1 options:popts];
        if (dispatch_semaphore_wait(psem, dispatch_time(DISPATCH_TIME_NOW, 10 * NSEC_PER_SEC)) != 0) return 43;
        if (pcb_err) { fprintf(stderr, "direct Metal 4 projected FG GPU error: %s\n", pcb_err.localizedDescription.UTF8String ?: "?"); return 44; }
        const uint8_t *dp = (const uint8_t *)pdstbuf.contents;
        NSUInteger pmid = ((outH / 2) * outW + (outW / 2)) * 4;
        if (dp[pmid] < 150 || dp[pmid + 1] < 70 || dp[pmid + 2] < 40) {
            fprintf(stderr, "direct Metal 4 projected FG pixel mismatch: (%u, %u, %u)\n", dp[pmid], dp[pmid+1], dp[pmid+2]);
            return 45;
        }
        fg_project_release();
    }
    return 0;
}

int main(int argc, char **argv) {
    @autoreleasepool {
        int clamp_test = (argc == 3 && strcmp(argv[2], "--clamp-test") == 0);
        if (argc != 2 && !clamp_test) return 2;
        void *lib = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
        if (!lib) { fprintf(stderr, "dlopen failed: %s\n", dlerror()); return 3; }
        uint32_t (**calls)(void *) = dlsym(lib, "__wine_unix_call_funcs");
        if (!calls) return 4;

        _Atomic u64 comp = 0, errs = 0, gpu_ns = 0;
        struct init_args ia;
        memset(&ia, 0, sizeof(ia));
        ia.abi = ABI;
        ia.completion = (u64)(uintptr_t)&comp;
        ia.errors = (u64)(uintptr_t)&errs;
        ia.gpu_ns = (u64)(uintptr_t)&gpu_ns;
        if (calls[0](&ia) || !ia.ok) { fprintf(stderr, "init failed: %s\n", ia.err); return 5; }

        // Buffers: upload color (64x64 RGBA16F = 32 KiB), upload depth (64x64 R32F = 16 KiB),
        // upload motion (64x64 RG16F = 16 KiB), readback dst (128x128 RGBA16F = 128 KiB * 2).
        struct new_buffer_args b_col = { .len = 65536 }, b_dep = { .len = 65536 }, b_mv = { .len = 65536 };
        struct new_buffer_args b_out = { .len = 262144 };
        if (calls[16](&b_col) || !b_col.ok || calls[16](&b_dep) || !b_dep.ok
            || calls[16](&b_mv) || !b_mv.ok || calls[16](&b_out) || !b_out.ok) return 6;

        uint16_t *cp = (uint16_t *)(uintptr_t)b_col.cpu;
        uint16_t h_r = f32_to_f16(0.75f), h_g = f32_to_f16(0.25f), h_b = f32_to_f16(0.50f), h_a = f32_to_f16(1.0f);
        uint16_t h_neg = f32_to_f16(-0.5f), h_inf = 0x7c00u, h_nan = 0x7e00u;
        for (int y = 0; y < 64; y++) {
            for (int x = 0; x < 64; x++) {
                int i = y * 64 + x;
                if (clamp_test && x < 32) {
                    cp[4 * i + 0] = h_neg; cp[4 * i + 1] = h_inf; cp[4 * i + 2] = h_nan; cp[4 * i + 3] = h_a;
                } else {
                    cp[4 * i + 0] = h_r; cp[4 * i + 1] = h_g; cp[4 * i + 2] = h_b; cp[4 * i + 3] = h_a;
                }
            }
        }
        float *dp = (float *)(uintptr_t)b_dep.cpu;
        for (int i = 0; i < 64 * 64; i++) dp[i] = 0.5f;
        memset((void *)(uintptr_t)b_mv.cpu, 0, 65536);
        memset((void *)(uintptr_t)b_out.cpu, 0, 262144);

        // Textures: RGBA16Float=115, R32Float=55, RG16Float=65
        struct texture_args t_col = { .type = 2, .format = 115, .width = 64, .height = 64, .depth = 1, .layers = 1, .levels = 1, .samples = 1, .usage = 7, .storage = 2 };
        struct texture_args t_dep = { .type = 2, .format = 55,  .width = 64, .height = 64, .depth = 1, .layers = 1, .levels = 1, .samples = 1, .usage = 5, .storage = 2 };
        struct texture_args t_mv  = { .type = 2, .format = 65,  .width = 64, .height = 64, .depth = 1, .layers = 1, .levels = 1, .samples = 1, .usage = 5, .storage = 2 };
        struct texture_args t_dst = { .type = 2, .format = 115, .width = 128, .height = 128, .depth = 1, .layers = 1, .levels = 1, .samples = 1, .usage = 7, .storage = 2 };
        if (calls[9](&t_col) || !t_col.ok || calls[9](&t_dep) || !t_dep.ok
            || calls[9](&t_mv) || !t_mv.ok || calls[9](&t_dst) || !t_dst.ok) return 7;

        u64 s[256];
        u64 n = 0;
        // Upload color, depth, motion.
        s[n++] = 17ull | (14ull << 16);
        s[n++] = b_col.handle; s[n++] = 0; s[n++] = 64 * 8; s[n++] = 64 * 64 * 8;
        s[n++] = t_col.handle; s[n++] = 0; s[n++] = 0; s[n++] = 0; s[n++] = 0; s[n++] = 0; s[n++] = 64; s[n++] = 64; s[n++] = 1;
        s[n++] = 17ull | (14ull << 16);
        s[n++] = b_dep.handle; s[n++] = 0; s[n++] = 64 * 4; s[n++] = 64 * 64 * 4;
        s[n++] = t_dep.handle; s[n++] = 0; s[n++] = 0; s[n++] = 0; s[n++] = 0; s[n++] = 0; s[n++] = 64; s[n++] = 64; s[n++] = 1;
        s[n++] = 17ull | (14ull << 16);
        s[n++] = b_mv.handle; s[n++] = 0; s[n++] = 64 * 4; s[n++] = 64 * 64 * 4;
        s[n++] = t_mv.handle; s[n++] = 0; s[n++] = 0; s[n++] = 0; s[n++] = 0; s[n++] = 0; s[n++] = 64; s[n++] = 64; s[n++] = 1;

        // K_TEMPORAL_UPSCALE = 28, len 16: mode 0 (MTL4FXTemporalScaler inline + FG snapshot).
        s[n++] = 28ull | (16ull << 16);
        s[n++] = t_col.handle; s[n++] = t_dep.handle; s[n++] = t_mv.handle; s[n++] = 0; s[n++] = 0; s[n++] = t_dst.handle;
        s[n++] = 64ull | (64ull << 32);
        s[n++] = 128ull | (128ull << 32);
        s[n++] = 64ull | (64ull << 32);
        s[n++] = 0; // jitter 0,0
        s[n++] = f32_bits(1.0f) | (f32_bits(1.0f) << 32);
        s[n++] = f32_bits(1.0f) | (f32_bits(0.0f) << 32);
        s[n++] = (1ull << 16) | 0x8ull; // reset + depthReversed, umode=0
        s[n++] = f32_bits(0.1f) | (f32_bits(1000.0f) << 32);
        s[n++] = f32_bits(60.0f) | (f32_bits(1.0f / 30.0f) << 32);

        // Download temporal output to b_out[0..131072].
        s[n++] = 18ull | (14ull << 16);
        s[n++] = t_dst.handle; s[n++] = 0; s[n++] = 0; s[n++] = 0; s[n++] = 0; s[n++] = 0; s[n++] = 128; s[n++] = 128; s[n++] = 1;
        s[n++] = b_out.handle; s[n++] = 0; s[n++] = 128 * 8; s[n++] = 128 * 128 * 8;

        // K_TEMPORAL_UPSCALE = 28, len 16: mode 1 (MTL4FXSpatialScaler inline).
        s[n++] = 28ull | (16ull << 16);
        s[n++] = t_col.handle; s[n++] = 0; s[n++] = 0; s[n++] = 0; s[n++] = 0; s[n++] = t_dst.handle;
        s[n++] = 64ull | (64ull << 32);
        s[n++] = 128ull | (128ull << 32);
        s[n++] = 64ull | (64ull << 32);
        s[n++] = 0; s[n++] = 0;
        s[n++] = f32_bits(1.0f) | (f32_bits(0.0f) << 32);
        s[n++] = (1ull << 18); // umode=1 (spatial)
        s[n++] = 0; s[n++] = 0;

        // Download spatial output to b_out[131072..262144].
        s[n++] = 18ull | (14ull << 16);
        s[n++] = t_dst.handle; s[n++] = 0; s[n++] = 0; s[n++] = 0; s[n++] = 0; s[n++] = 0; s[n++] = 128; s[n++] = 128; s[n++] = 1;
        s[n++] = b_out.handle; s[n++] = 131072; s[n++] = 128 * 8; s[n++] = 128 * 128 * 8;

        struct submit_args sa = { .stream = (u64)(uintptr_t)s, .words = n };
        if (calls[7](&sa) || !sa.ok) { fprintf(stderr, "submit failed at %llu\n", sa.bad); return 8; }
        struct wait_args wa = { .serial = sa.serial, .timeout_ms = 5000 };
        if (calls[8](&wa) || wa.done < sa.serial) return 9;
        for (int i = 0; i < 100 && atomic_load(&comp) < sa.serial; i++) usleep(1000);
        if (atomic_load(&comp) < sa.serial) return 10;
        if (atomic_load(&errs) != 0) { fprintf(stderr, "GPU error count %llu\n", atomic_load(&errs)); return 11; }

        // Check temporal and spatial outputs.
        const uint16_t *t_out = (const uint16_t *)(uintptr_t)b_out.cpu;
        const uint16_t *s_out = (const uint16_t *)((const uint8_t *)(uintptr_t)b_out.cpu + 131072);
        if (clamp_test) {
            int lmid = (64 * 128 + 32) * 4;
            int rmid = (64 * 128 + 96) * 4;
            float lr = f16_to_f32(t_out[lmid]), lg = f16_to_f32(t_out[lmid + 1]), lb = f16_to_f32(t_out[lmid + 2]);
            float rr = f16_to_f32(t_out[rmid]), rg = f16_to_f32(t_out[rmid + 1]), rb = f16_to_f32(t_out[rmid + 2]);
            if (!isfinite(lr) || !isfinite(lg) || !isfinite(lb)
                || lr < -1e-3f || lg < -1e-3f || lb < -1e-3f
                || lr > 0.05f || lg > 0.05f || lb > 0.05f) {
                fprintf(stderr, "clamped left output invalid: (%.4f, %.4f, %.4f)\n", lr, lg, lb);
                return 14;
            }
            if (!isfinite(rr) || !isfinite(rg) || !isfinite(rb) || (rr + rg + rb) <= 0.1f) {
                fprintf(stderr, "clamped right output invalid: (%.4f, %.4f, %.4f)\n", rr, rg, rb);
                return 15;
            }
        } else {
            int mid = (64 * 128 + 64) * 4;
            float tr = f16_to_f32(t_out[mid]), tg = f16_to_f32(t_out[mid + 1]), tb = f16_to_f32(t_out[mid + 2]);
            float sr = f16_to_f32(s_out[mid]), sg = f16_to_f32(s_out[mid + 1]), sb = f16_to_f32(s_out[mid + 2]);
            if (!isfinite(tr) || !isfinite(tg) || !isfinite(tb) || (tr + tg + tb) <= 0.1f) {
                fprintf(stderr, "temporal output invalid: (%.3f, %.3f, %.3f)\n", tr, tg, tb);
                return 12;
            }
            if (!isfinite(sr) || !isfinite(sg) || !isfinite(sb) || (sr + sg + sb) <= 0.1f) {
                fprintf(stderr, "spatial output invalid: (%.3f, %.3f, %.3f)\n", sr, sg, sb);
                return 13;
            }
        }

        u64 hs[] = { b_col.handle, b_dep.handle, b_mv.handle, b_out.handle, t_col.handle, t_dep.handle, t_mv.handle, t_dst.handle };
        for (size_t i = 0; i < sizeof(hs) / sizeof(hs[0]); i++) {
            struct release_args ra = { .handle = hs[i] };
            calls[5](&ra);
        }
        return clamp_test ? 0 : test_fg4_direct();
    }
}
OBJC
} > "$TMP/fx_smoke.m"

/usr/bin/clang -arch arm64 -O2 -fobjc-arc -I"$ROOT" -framework Foundation -framework Metal -framework MetalFX \
    -x objective-c "$TMP/fx_smoke.m" -o "$TMP/fx_smoke"

WINMAC_METAL4_CMD=1 WINMAC_METAL_GPU_TIMES=1 WINMAC_METALFX_FG=1 WINMAC_METAL_NO_CACHE=1 \
    WINMAC_METALFX_TEMPORAL_CLAMP=0 \
    "$TMP/fx_smoke" "$TMP/out/arm64-unix/winmac_metal.dylib" > "$TMP/fx.log" 2>&1 || {
    cat "$TMP/fx.log"
    exit 1
}

grep -q 'Metal 4 command path active' "$TMP/fx.log"
grep -q 'MetalFX 4 temporal scaler created' "$TMP/fx.log"
grep -q 'MetalFX 4 spatial scaler created' "$TMP/fx.log"
if grep -qE 'mtl4 .* failed|MTL4CommandQueueError' "$TMP/fx.log"; then
    cat "$TMP/fx.log"
    exit 1
fi

# 4. Live GPU tests for WINMAC_METALFX_TEMPORAL_CLAMP=1 across Metal 4 inline, Metal 4->M3 fallback, and Metal 3.
for mode in m4-inline m4-fallback m3; do
    case "$mode" in
        m4-inline)   m4=1; fx4=1 ;;
        m4-fallback) m4=1; fx4=0 ;;
        m3)          m4=0; fx4=0 ;;
    esac
    WINMAC_METAL4_CMD=$m4 WINMAC_MTL4_FX=$fx4 WINMAC_METALFX_TEMPORAL_CLAMP=1 WINMAC_METAL_NO_CACHE=1 \
        "$TMP/fx_smoke" "$TMP/out/arm64-unix/winmac_metal.dylib" --clamp-test > "$TMP/clamp-$mode.log" 2>&1 || {
        echo "temporal clamp test failed ($mode):" >&2
        cat "$TMP/clamp-$mode.log"
        exit 1
    }
    if grep -qE 'mtl4 .* failed|MTL4CommandQueueError|temporal clamp' "$TMP/clamp-$mode.log"; then
        echo "temporal clamp test logged error ($mode):" >&2
        cat "$TMP/clamp-$mode.log"
        exit 1
    fi
done

echo "mtl4-fx.sh: dual-arch build, WINMAC_HAVE_MTL4=0 check, live MetalFX 4 GPU test, and temporal clamp tests passed"

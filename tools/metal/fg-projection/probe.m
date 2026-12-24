// Exercise the bridge kernels against an independent half-time image.
// Test static and moving planes, crossing edges, yaw, pitch and reversals.
// Use both normal and reversed depth. All input is generated here.
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#import <MetalFX/MetalFX.h>
#include <math.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "projected.h"

// Fixed sizes keep the reference calculation cheap under validation.
#if defined(ADAPTIVE)
enum { W = 1920, H = 1080, IW = 960, IH = 544 };
#elif defined(BALANCED)
enum { W = 1920, H = 1080, IW = 1120, IH = 624 };
#elif defined(WQHD_SX)
enum { W = 2560, H = 1440, IW = 1472, IH = 828 };
#elif defined(HD_BAL)
enum { W = 1280, H = 720, IW = 736, IH = 416 };
#elif defined(HD_PLUS)
enum { W = 1664, H = 936, IW = 960, IH = 544 };
#elif defined(TALL_QUAL)
enum { W = 1728, H = 1080, IW = 1152, IH = 720 };
#elif defined(UHD_BAL)
enum { W = 3840, H = 2160, IW = 2240, IH = 1260 };
#elif defined(UHD_HALF)
enum { W = 3840, H = 2160, IW = 1920, IH = 1080 };
#elif defined(TALL_SX_QUAL)
enum { W = 2304, H = 1440, IW = 1552, IH = 970 };
#elif defined(TALL_SX)
enum { W = 2304, H = 1440, IW = 1344, IH = 840 };
#elif defined(TALL)
enum { W = 1728, H = 1080, IW = 1008, IH = 624 };
#elif defined(TALL_44)
enum { W = 2304, H = 1440, IW = 1008, IH = 624 };
#elif defined(TALL_58)
enum { W = 2304, H = 1440, IW = 1344, IH = 848 };
#elif defined(TALL_SX_44)
enum { W = 2304, H = 1440, IW = 1008, IH = 630 };
#elif defined(TALL_50)
enum { W = 2304, H = 1440, IW = 1152, IH = 720 };
#elif defined(QUALITY)
enum { W = 1920, H = 1080, IW = 1280, IH = 720 };
#elif defined(WQHD_BAL)
enum { W = 2560, H = 1440, IW = 1600, IH = 900 };
#elif defined(WQHD_QUAL)
enum { W = 2560, H = 1440, IW = 1706, IH = 960 };
#elif defined(UHD_QUAL)
enum { W = 3840, H = 2160, IW = 2560, IH = 1440 };
#else
enum { W = 2560, H = 1440, IW = 1280, IH = 720 };
#endif
enum { N = W * H, M = IW * IH };
typedef struct {
    uint8_t r, g, b, a;
} RGBA;
typedef struct {
    __fp16 x, y;
} MV;
static RGBA *before, *after, *middle, *out, *composite;
static float *depth;
static MV *vectors;
static BOOL validation, withFx;
static float measuredFov = 60, measuredDt = 1.0f / 24;
static id<MTLDevice> gpu;
static id<MTLCommandQueue> queue;
static id<MTLFence> gate;
static id<MTLTexture> tex[6];
static id<MTLFXFrameInterpolator> fx;
static void check(BOOL ok, const char *reason)
{
    if (!ok) {
        fprintf(stderr, "motion probe: %s\n", reason);
        exit(1);
    }
}
static id<MTLTexture> make(NSUInteger w, NSUInteger h, MTLPixelFormat fmt, MTLTextureUsage usage)
{
    MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:fmt
                                                                                 width:w
                                                                                height:h
                                                                             mipmapped:NO];
    d.usage = usage | MTLTextureUsageShaderRead;
    d.storageMode = MTLStorageModePrivate;
    id<MTLTexture> t = [gpu newTextureWithDescriptor:d];
    check(t != nil, "texture");
    return t;
}
static void finish(id<MTLCommandBuffer> cb)
{
    [cb commit];
    [cb waitUntilCompleted];
    if (cb.status != MTLCommandBufferStatusCompleted) {
        fprintf(stderr, "%s\n", cb.error.localizedDescription.UTF8String);
        exit(2);
    }
}
static void transfer(unsigned index, void *words, BOOL download)
{
    id<MTLTexture> t = tex[index];
    NSUInteger size = t.width * t.height * 4;
    id<MTLBuffer> staging = [gpu newBufferWithLength:size options:MTLResourceStorageModeShared];
    check(staging != nil, "staging");
    if (!download) memcpy(staging.contents, words, size);
    id<MTLCommandBuffer> cmd = [queue commandBuffer];
    id<MTLBlitCommandEncoder> b = [cmd blitCommandEncoder];
    MTLSize shape = MTLSizeMake(t.width, t.height, 1);
    MTLOrigin zero = MTLOriginMake(0, 0, 0);
    if (!download) {
        [b copyFromBuffer:staging
                   sourceOffset:0
              sourceBytesPerRow:t.width * 4
            sourceBytesPerImage:size
                     sourceSize:shape
                      toTexture:t
               destinationSlice:0
               destinationLevel:0
              destinationOrigin:zero];
    } else {
        [b waitForFence:gate];
        [b copyFromTexture:t
                         sourceSlice:0
                         sourceLevel:0
                        sourceOrigin:zero
                          sourceSize:shape
                            toBuffer:staging
                   destinationOffset:0
              destinationBytesPerRow:t.width * 4
            destinationBytesPerImage:size];
    }
    [b updateFence:gate];
    [b endEncoding];
    finish(cmd);
    if (download) memcpy(words, staging.contents, size);
}
static void init(void)
{
    gpu = MTLCreateSystemDefaultDevice();
    queue = [gpu newCommandQueue];
    gate = [gpu newFence];
    check(queue != nil && gate != nil, "device");
    if (withFx) {
        MTLFXFrameInterpolatorDescriptor *d = [MTLFXFrameInterpolatorDescriptor new];
        d.inputWidth = IW;
        d.inputHeight = IH;
        d.outputWidth = W;
        d.outputHeight = H;
        d.colorTextureFormat = d.uiTextureFormat = d.outputTextureFormat = MTLPixelFormatRGBA8Unorm;
        d.depthTextureFormat = MTLPixelFormatR32Float;
        d.motionTextureFormat = MTLPixelFormatRG16Float;
        fx = [d newFrameInterpolatorWithDevice:gpu];
        check(fx != nil, "interpolator");
    }
    tex[0] = make(IW, IH, MTLPixelFormatR32Float, fx.depthTextureUsage);
    tex[1] = make(IW, IH, MTLPixelFormatRG16Float, fx.motionTextureUsage);
    tex[2] = make(W, H, MTLPixelFormatRGBA8Unorm, fx.colorTextureUsage);
    tex[3] = make(W, H, MTLPixelFormatRGBA8Unorm, fx.colorTextureUsage);
    tex[4] = make(W, H, MTLPixelFormatRGBA8Unorm, fx.uiTextureUsage | MTLTextureUsageRenderTarget);
    tex[5] = make(
        W, H, MTLPixelFormatRGBA8Unorm,
        fx.outputTextureUsage | MTLTextureUsageRenderTarget | MTLTextureUsageShaderWrite);
    check(fg_project_init(gpu, tex[0], tex[1]), "MSL compilation");
    printf("GPU=%s validation=%d image=%ux%u motion=%ux%u\n", gpu.name.UTF8String, validation, W, H, IW, IH);
}
static void checkMotionRisk(void)
{
    for (int test = 0; test < 5; ++test) {
        // Still, slow, pan, small passing vehicle, isolated bad vector.
        for (int y = 0; y < IH; ++y)
            for (int x = 0; x < IW; ++x) {
                BOOL car = x >= IW/4 && x < IW/4 + 72 && y >= IH/2 && y < IH/2 + 42;
                float dx = test == 1 ? 3 : test == 2 ? -48 : (test == 3 && car) ? 24 : 0;
                vectors[y*IW+x] = (MV){dx, 0};
            }
        if (test == 4) vectors[5*IW+5] = (MV){100, 100};
        transfer(1, vectors, NO);
        id<MTLCommandBuffer> cb = [queue commandBuffer];
        id<MTLComputeCommandEncoder> enc = [cb computeCommandEncoder];
        id<MTLBuffer> risk = fg_motion_risk(enc, tex[1], 1, 1);
        [enc endEncoding];
        finish(cb);
        check(risk && *(uint32_t *)risk.contents == (test == 2 || test == 3), "motion guard selection");
    }
    puts("Motion guard selection passed");
}
static double encode(BOOL useFx, BOOL reset, BOOL reverse)
{
    id<MTLCommandBuffer> c = [queue commandBuffer];
    if (useFx) {
        fx.prevColorTexture = tex[3];
        fx.colorTexture = tex[2];
        fx.uiTexture = tex[4];
        fx.uiTextureComposited = YES;
        fx.depthTexture = tex[0];
        fx.motionTexture = tex[1];
        fx.outputTexture = tex[5];
        fx.motionVectorScaleX = 1;
        fx.motionVectorScaleY = 1;
        fx.shouldResetHistory = reset;
        fx.jitterOffsetX = fx.jitterOffsetY = 0;
        fx.deltaTime = measuredDt;
        fx.nearPlane = 0.15;
        fx.farPlane = 10000;
        fx.fieldOfView = measuredFov;
        fx.aspectRatio = (float)W / H;
        fx.depthReversed = reverse;
        fx.fence = gate;
        [fx encodeToCommandBuffer:c];
    } else {
        check(
            fg_project_encode(
                c, gate, tex[2], tex[3], tex[4], tex[5], tex[0], tex[1], 1, 1, measuredFov, reverse, reset),
            "motion encode");
    }
    finish(c);
    return 1000.0 * (c.GPUEndTime - c.GPUStartTime);
}

// Each layer has an analytic world-space pattern. Construct the reference
// independently at t=0.5. The shader never sees this target.
typedef struct {
    float dx, dy, z, x, y;
    int layer;
} SceneCoord;
static inline SceneCoord scene(int mode, float x, float y, float t)
{
    if (mode >= 6) {
        // An independent pinhole camera rotating inside a cylinder.
        // RGB uses world angle and elevation. The two motion controls
        // change the direction of rotation as the camera passes t=0.
        const int pitch = mode == 7 || mode == 9;
        float px = x - .5f * W, py = y - .5f * H;
        float u = pitch ? py : px, v = pitch ? px : py;
        float f = .5f * H / tanf(measuredFov * (float)(M_PI / 360.0));
        float angle = atan2f(u, f);
        float speed = (mode == 7   ? -6.0f
                       : mode == 8 ? -9.0f
                       : mode == 9 ? 3.5f
                                   : 8.0f) *
                      (float)(M_PI / 180.0);
        float turn = mode >= 8 && t < 0 ? -speed * t : speed * t;
        float prior = mode >= 8 && t < 1 ? -speed * (t - 1) : speed * (t - 1);
        float relative = angle + turn - prior;
        float px2 = f * tanf(relative);
        float py2 = v * cosf(angle) / cosf(relative);
        return (SceneCoord){pitch ? v - py2 : u - px2, pitch ? u - px2 : v - py2,
                            .005f / cosf(angle),       angle + turn,
                            v * cosf(angle) / f,       4};
    }
    float bx = mode == 0 ? 0 : mode == 1 ? 24 : mode == 4 ? -26 : mode == 5 ? 1.5f : 8;
    float by = mode == 0 ? 0 : mode == 1 ? -8 : mode == 5 ? -0.5f : 4;
    float u = x - t * bx, v = y - t * by;
    SceneCoord s = {bx, by, 0.008f, u, v, 0};
    if (mode >= 2) {
        float dx = mode == 5 ? 23.5f : mode == 4 ? 128 : 48;
        float dy = mode == 5 ? 5.5f : mode == 4 ? 12 : -12;
        float a = x - t * dx, b = y - t * dy;
        if (a >= 704 && a < 1616 && b >= 356 && b < 1176) s = (SceneCoord){dx, dy, 0.1f, a, b, 1};
        if (mode >= 3) {
            dx = mode == 4 ? -136 : -36;
            dy = mode == 4 ? -12 : 16;
            a = x - t * dx;
            b = y - t * dy;
            if (a >= 1104 && a < 2172 && b >= 200 && b < 640) s = (SceneCoord){dx, dy, 0.25f, a, b, 2};
            if (mode >= 4 && a >= 464 && a < 2216 && b > 640 && b < 1112 &&
                ((int)a % 96) < (mode == 5 ? 3 : 12))
                s = (SceneCoord){dx, dy, 0.3f, a, b, 3};
        }
    }
    return s;
}
static inline RGBA surface(SceneCoord p)
{
    if (p.layer == 4) {
        return (RGBA){
            128 + 90 * sinf(p.x * 63 + p.y * 11), 128 + 82 * cosf(p.x * 23 - p.y * 68),
            120 + 83 * sinf(p.x * 95 + p.y * 67), 255};
    }
    int x = (int)floorf(p.x), y = (int)floorf(p.y);
    int line = ((x ^ y) & 32) ? 32 : 2;
    uint8_t u = (uint8_t)(40 + ((x + 3 * y) & 95) + line);
    uint8_t v = (uint8_t)(24 + ((2 * y - x) & 127) + line);
    uint8_t t = (uint8_t)(80 + ((3 * x - y) & 63));
    if (p.layer == 1) return (RGBA){206, u, t, 255};
    if (p.layer == 2) return (RGBA){t, 199, v, 255};
    if (p.layer == 3) return (RGBA){239, 206, 62, 255};
    return (RGBA){v, u, t, 255};
}
static inline BOOL overlay(int x, int y)
{
    return (x > 100 && x < 440 && y > 1060 && y < 1340 && (x + y) % 11 >= 4) ||
           (y >= 210 && y < 260 && x >= 892 && x < 1700 && x % 16 < 5) || (y == 775 && x > 416 && x < 2324);
}
static void prepare(int mode, int now, BOOL reverse)
{
    for (int y = 0; y < IH; y++)
        for (int x = 0; x < IW; x++) {
            SceneCoord p = scene(mode, (x + .5f) * W / IW, (y + .5f) * H / IH, now);
            depth[y * IW + x] = reverse ? p.z : 1.0f - p.z;
            vectors[y * IW + x] = (MV){-p.dx * IW / W, -p.dy * IH / H};
        }
    if (now == -4) {
        for (int y = 0; y < H; y++)
            for (int x = 0; x < W; x++) {
                int i = y * W + x;
                before[i] = surface(scene(mode, x + 0.5f, y + 0.5f, now - 1));
                after[i] = surface(scene(mode, x + 0.5f, y + 0.5f, now));
                composite[i] = after[i];
            }
    } else {
        memcpy(before, after, N * 4);
        for (int y = 0; y < H; y++)
            for (int x = 0; x < W; x++) {
                int i = y * W + x;
                after[i] = surface(scene(mode, x + 0.5f, y + 0.5f, now));
                middle[i] = surface(scene(mode, x + 0.5f, y + 0.5f, 0.5f));
                composite[i] = after[i];
                if (overlay(x, y)) composite[i] = middle[i] = (RGBA){255, 34, 13, 255};
            }
    }
    transfer(0, depth, NO);
    transfer(1, vectors, NO);
    transfer(2, after, NO);
    transfer(3, before, NO);
    transfer(4, composite, NO);
}
static double compare(const char *label, int mode, BOOL reverse, BOOL exact)
{
    uint64_t sum = 0, large = 0, ui = 0, ubad = 0, nonUi = 0;
    uint64_t bad = 0, alpha = 0, visibleBad = 0, unseen = 0;
    for (int i = 0; i < N; i++) {
        int x = i % W, y = i / W;
        RGBA a = out[i], b = middle[i];
        alpha += a.a != 255;
        unsigned r = abs((int)a.r - b.r), g = abs((int)a.g - b.g), bl = abs((int)a.b - b.b);
        unsigned different = r | g | bl;
        if (overlay(x, y)) {
            ui++;
            ubad += different != 0;
            continue;
        }
        nonUi++;
        large += r > 24 || g > 24 || bl > 24;
        sum += r + g + bl;
        bad += different != 0;
        // A diagonal pan exposes two corners containing samples that
        // were outside BOTH images. Count them in the error statistics
        // above. Only demand exact reconstruction where a source exists.
        if (mode == 1) {
            BOOL now = x + 12 < W && y >= 4;
            BOOL prev = x >= 12 && y + 4 < H;
            unseen += !(now || prev);
            visibleBad += (now || prev) && different;
        }
    }
    double mean = sum / (3.0 * nonUi);
    printf(
        "case=%d rev=%d method=%s avg=%.5f large=%.4f%% affected=%llu ui=%llu/%llu alpha=%llu\n", mode,
        reverse, label, mean, 100.0 * large / nonUi, bad, ubad, ui, alpha);
    if (exact) {
        check(!ubad && !alpha, "UI or alpha changed");
        if (mode == 0) check(!bad, "identity mismatch");
        if (mode == 1) {
            check(unseen == 96, "unexpected pan coverage");
            // Quantizing a non-integer input-space displacement to RG16F
            // can affect rounding. Bound error over the whole scene too.
            if (IW * 2 == W) check(!visibleBad, "visible integer motion mismatch");
            check(mean < 0.08, "incorrect motion scale");
        }
        if (mode >= 6) check(mean < 1.0, "incorrect camera reprojection");
        if (mode >= 2 && mode < 6) check(mean < 5.0, "excessive error on moving planes");
    }
    return mean;
}
static void verifyModel(int mode)
{
    id<MTLCommandBuffer> cb = [queue commandBuffer];
    id<MTLBuffer> data = [gpu newBufferWithLength:16 options:MTLResourceStorageModeShared];
    id<MTLBlitCommandEncoder> b = [cb blitCommandEncoder];
    [b waitForFence:gate];
    [b copyFromBuffer:fg_project_camera sourceOffset:0 toBuffer:data destinationOffset:0 size:16];
    [b endEncoding];
    finish(cb);
    float k[4];
    memcpy(k, data.contents, sizeof k);
    check(isfinite(k[0]) && isfinite(k[1]), "nonfinite camera");
    if (mode >= 6) {
        float speed = mode == 7 ? -6.0f : mode == 8 ? -9.0f : mode == 9 ? 3.5f : 8.0f;
        printf(
            "fit mode=%d angle=%.5f axis=%.0f residual=%.6f\n", mode, 2 * atanf(k[0]) * 180 / M_PI, k[2],
            k[3]);
        check(fabsf(2 * atanf(k[0]) * (float)(180 / M_PI) - speed) < .015f, "wrong camera angle");
        check(k[2] == (mode == 7 || mode == 9), "wrong camera axis");
    } else {
        check(k[0] == 0.0f, "spurious pan on moving planes");
    }
}
static void checkGuards(void)
{
    id<MTLCommandBuffer> cb = [queue commandBuffer];
    check(
        !fg_project_encode(cb, gate, tex[2], tex[2], tex[4], tex[5], tex[0], tex[1], 1, 1, 60, YES, NO),
        "history alias");
    check(
        !fg_project_encode(cb, gate, tex[2], tex[3], tex[4], tex[4], tex[0], tex[1], 1, 1, 60, YES, NO),
        "output alias");
    check(
        !fg_project_encode(cb, gate, tex[2], tex[3], tex[4], tex[5], tex[0], tex[1], NAN, 1, 60, YES, NO),
        "invalid scale");
    check(
        !fg_project_encode(cb, gate, tex[2], tex[3], tex[4], tex[5], tex[0], tex[1], 1, 1, INFINITY, YES, NO),
        "invalid FOV");
    check(
        !fg_project_encode(cb, gate, tex[2], tex[3], tex[4], tex[5], tex[0], tex[0], 1, 1, 60, YES, NO),
        "vector format");
    check(!fg_project_ready, "invalid history reused after fallback");
    check(
        !fg_project_size(0, 0, W, H) && !fg_project_size(IW, IH, 1, 1) &&
            !fg_project_size(2560, 1639, 3840, 2160) && !fg_project_size(640, 360, 1920, 1080) &&
            !fg_project_size(1280, 800, 1920, 1080) && !fg_project_size(1920, 1080, 1280, 720),
        "unsupported grid");
    // The launcher's outputs at Quality, Balanced and its lowest, as both console profiles round them.
    static const unsigned grids[][4] = {
        {864, 486, 1280, 720}, {736, 416, 1280, 720}, {736, 414, 1280, 720}, {640, 360, 1280, 720}, {640, 368, 1280, 720}, {784, 432, 1280, 720},
        {1120, 630, 1664, 936}, {960, 544, 1664, 936}, {960, 540, 1664, 936}, {832, 464, 1664, 936},
        {1152, 720, 1728, 1080}, {1008, 624, 1728, 1080}, {1008, 630, 1728, 1080}, {864, 544, 1728, 1080},
        {1280, 720, 1920, 1080}, {1120, 624, 1920, 1080}, {1120, 630, 1920, 1080}, {960, 544, 1920, 1080},
        {1536, 960, 2304, 1440}, {1552, 970, 2304, 1440}, {1344, 840, 2304, 1440}, {1152, 720, 2304, 1440},
        {1728, 972, 2560, 1440}, {1472, 828, 2560, 1440}, {1280, 720, 2560, 1440},
        {2560, 1440, 3840, 2160}, {2240, 1260, 3840, 2160}, {1920, 1080, 3840, 2160}};
    for (unsigned i = 0; i < sizeof grids / sizeof *grids; ++i)
        check(fg_project_size(grids[i][0], grids[i][1], grids[i][2], grids[i][3]), "a size of the launcher's");
    check(fg_project_size(IW, IH, W, H), "supported grid");
    finish(cb);
}
static int cmp(const void *p, const void *q)
{
    double a = *(const double *)p, b = *(const double *)q;
    return (a > b) - (a < b);
}
static void timing(int mode)
{
    // Paired order A B B A. Include map clears and history updates.
    double raw[2][48] = {0};
    int best = 0;
    for (int i = -8; i < 48; i++) {
        for (int j = 0; j < 2; j++)
            @autoreleasepool {
                int k = j ^ (i & 1);
                double ms = encode(k, NO, YES);
                check(ms > 0 && isfinite(ms), "timing");
                if (i >= 0) raw[k][i] = ms;
            }
        if (i >= 0) best += raw[0][i] < raw[1][i];
    }
    qsort(raw[0], 48, sizeof(double), cmp);
    qsort(raw[1], 48, sizeof(double), cmp);
    printf(
        "timing case=%d motion_ms=%.4f fx_ms=%.4f p95_ms=%.4f,%.4f wins=%d/48\n", mode, (raw[0][23] + raw[0][24]) * .5,
        (raw[1][23] + raw[1][24]) * .5, raw[0][45], raw[1][45], best);
}
int main(int argc, char **argv)
{
    @autoreleasepool {
        setbuf(stdout, NULL);
        validation = getenv("MTL_DEBUG_LAYER") && atoi(getenv("MTL_DEBUG_LAYER")) == 1;
        withFx = argc == 2 && atoi(argv[1]);
        before = malloc(4 * N);
        after = malloc(4 * N);
        middle = malloc(4 * N);
        composite = malloc(4 * N);
        out = malloc(4 * N);
        depth = malloc(4 * M);
        vectors = malloc(4 * M);
        check(before && after && middle && composite && out && depth && vectors, "memory");
        init();
        checkMotionRisk();
        checkGuards();
        for (int mode = 0; mode <= 9; mode++)
            for (int rev = 1; rev >= 0; rev--)
                @autoreleasepool {
                    if (rev == 0 && mode != 3 && mode != 6) continue;
                    measuredFov = mode == 6 ? 46.4f : mode == 7 ? 76 : mode == 8 ? 37 : mode == 9 ? 91 : 60;
                    for (int t = -4; t < 1; t++)
                        @autoreleasepool {
                            prepare(mode, t, rev);
                            encode(NO, t == -4, rev);
                            check(fg_project_previous.flags == (t != -4), "history reset");
                            if (withFx) encode(YES, t == -4, rev);
                        }
                    prepare(mode, 1, rev);
                    memcpy(out, composite, N * 4);
                    compare("hold", mode, rev, NO);
                    encode(NO, NO, rev);
                    transfer(5, out, YES);
                    compare("motion", mode, rev, YES);
                    verifyModel(mode);
                    check(fg_project_ready && fg_project_previous.flags, "expected warm history");
                    if (withFx) {
                        encode(YES, NO, rev);
                        transfer(5, out, YES);
                        compare("fx", mode, rev, NO);
                    }
                    if (rev && (mode == 4 || mode == 6) && !validation && withFx) {
                        // Both paths start with valid history. Repeat a single pair
                        // to isolate encoding cost, without timing the CPU model.
                        timing(mode);
                    }
                    checkGuards();
                }
        fg_project_release();
        check(!fg_project_ready && !fg_project_depth && !fg_project_motion &&
              !fg_project_map && !fg_project_camera, "history not released");
        free(before);
        free(after);
        free(middle);
        free(out);
        free(composite);
        free(depth);
        free(vectors);
    }
    return 0;
}

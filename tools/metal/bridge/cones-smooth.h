// WINMAC_CONES_SMOOTH (K_SMOOTH_CONES): the title's contact darkening (its "screen-space bent cones") looks in two directions
// a pixel, other ones each frame, and leaves the noise to its averaging over frames. The road a moving car has just left,
// or the ground at a walking person's feet, has no frames before it, so the noise shows there as dark specks. Right after
// that pass its picture is smoothed over neighbours on the same surface, 7 x 7 pixels in two rounds of 3 x 3.
#pragma once
static NSString *const CONES_SOURCE =
    @"#include <metal_stdlib>\n"
    @"using namespace metal;\n"
    @"struct Args { uint2 size; int step; float tolerance; };\n"
    @"// The cone: a direction, as long as the place is open. Each direction counts alike, as in the title's own filling.\n"
    @"kernel void smooth_cones(texture2d<float, access::read> from [[texture(0)]], texture2d<float, access::read> depth [[texture(1)]],\n"
    @"                         texture2d<float, access::write> to [[texture(2)]], constant Args &a [[buffer(0)]], uint2 p [[thread_position_in_grid]])\n"
    @"{\n"
    @"    if (any(p >= a.size)) return;\n"
    @"    const int2 last = int2(a.size) - 1, c = int2(p);\n"
    @"    const float2 k = float2(depth.get_width(), depth.get_height()) / float2(a.size);\n"
    @"    #define NEAR(q) abs(depth.read(uint2((float2(q) + 0.5f) * k)).x)\n"
    @"    const float4 own = from.read(p);\n"
    @"    const float d = NEAR(c);\n"
    @"    if (d <= 0.0f) { to.write(own, p); return; } // the sky\n"
    @"    // A plane's depth, as stored, is linear over the screen: how it goes on from here, by the nearer of both sides.\n"
    @"    const float r = NEAR(min(c + int2(1, 0), last)) - d, l = d - NEAR(max(c - int2(1, 0), int2(0)));\n"
    @"    const float b = NEAR(min(c + int2(0, 1), last)) - d, t = d - NEAR(max(c - int2(0, 1), int2(0)));\n"
    @"    const float2 slope = float2(abs(r) < abs(l) ? r : l, abs(b) < abs(t) ? b : t);\n"
    @"    float3 way = 0; float open = 0, sum = 0;\n"
    @"    for (int y = -1; y <= 1; ++y) for (int x = -1; x <= 1; ++x) {\n"
    @"        const int2 o = int2(x, y) * a.step, q = c + o;\n"
    @"        if (any(q < 0) || any(q > last)) continue;\n"
    @"        const float off = abs(NEAR(q) - (d + dot(slope, float2(o)))) / d;\n"
    @"        const float w = saturate(1.0f - off / a.tolerance) * (x == 0 ? 2.0f : 1.0f) * (y == 0 ? 2.0f : 1.0f);\n"
    @"        if (w <= 0.0f) continue;\n"
    @"        const float3 v = from.read(uint2(q)).xyz * 2.0f - 1.0f;\n"
    @"        const float n = length(v);\n"
    @"        way += v * (w / max(n, 1e-4f)); open += w * n; sum += w;\n"
    @"    }\n"
    @"    const float n = length(way);\n"
    @"    to.write(sum > 0.0f && n > 1e-4f ? float4(way * (open / sum / n) * 0.5f + 0.5f, own.w) : own, p);\n"
    @"}\n";

struct cones_args { uint32_t size[2]; int32_t step; float tolerance; };
static struct cones_args cones_round(const u64 *o, int i)
{
    struct cones_args a = { { (uint32_t)o[2], (uint32_t)(o[2] >> 32) }, 1 << i, 0 };
    memcpy(&a.tolerance, &o[3], sizeof(float));
    return a;
}
static id<MTLComputePipelineState> cones_pipeline(void)
{
    static id<MTLComputePipelineState> pipeline;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        NSError *e = nil;
        id<MTLLibrary> lib = [device newLibraryWithSource:CONES_SOURCE options:nil error:&e];
        id<MTLFunction> f = [lib newFunctionWithName:@"smooth_cones"];
        if (f) pipeline = [device newComputePipelineStateWithFunction:f error:&e];
        if (!pipeline) fprintf(stderr, "winmac_metal: cones smooth: %s\n", e.localizedDescription.UTF8String ?: "not made");
    });
    return pipeline;
}

// A picture as the cones', for the first round. The presenting side never sees it. Kept while the size stays.
static id<MTLTexture> cones_between(id<MTLTexture> as)
{
    static id<MTLTexture> kept;
    if (kept && kept.width == as.width && kept.height == as.height && kept.pixelFormat == as.pixelFormat) return kept;
    MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:as.pixelFormat width:as.width height:as.height mipmapped:NO];
    d.usage = MTLTextureUsageShaderRead | MTLTextureUsageShaderWrite;
    d.storageMode = MTLStorageModePrivate;
    id<MTLTexture> made = [device newTextureWithDescriptor:d];
    if (!made) return nil;
    if (kept) defer_unresident(kept);
    make_resident(made);
    kept = made;
    fprintf(stderr, "winmac_metal: cones smooth: %lux%lu, format %lu\n", (unsigned long)as.width, (unsigned long)as.height, (unsigned long)as.pixelFormat);
    return kept;
}

// Whether this moment is smoothed: always, or with `swap` (operand 4) 8 s in 16.
static _Atomic int cones_swap; // 1 while the swap has it on, for the dot
static int cones_now(u64 swap)
{
    if (!swap) return 1;
    int on = (now_ns() / 8000000000ull) % 2 == 0;
    if (atomic_exchange(&cones_swap, on) != on) fprintf(stderr, "winmac_metal: cones smooth %s\n", on ? "on" : "off");
    return on;
}

// Operands: the cones, the depth, width | height << 32, tolerance (float bits) | rounds << 32, swap.
static int cones_smooth(id<MTLComputeCommandEncoder> compute, const u64 *o)
{
    id<MTLTexture> cones = o[0] ? OBJ(o[0]) : nil, depth = o[1] ? OBJ(o[1]) : nil, between = cones && depth ? cones_between(cones) : nil;
    if (!between || !cones_pipeline() || !cones_now(o[4])) return 0;
    [compute setComputePipelineState:cones_pipeline()];
    [compute setTexture:depth atIndex:1];
    for (int i = 0; i < 2 * (int)(o[3] >> 32); i++) {
        struct cones_args a = cones_round(o, i);
        [compute setTexture:i & 1 ? between : cones atIndex:0];
        [compute setTexture:i & 1 ? cones : between atIndex:2];
        [compute setBytes:&a length:sizeof(a) atIndex:0];
        [compute dispatchThreadgroups:MTLSizeMake((a.size[0] + 7) / 8, (a.size[1] + 7) / 8, 1) threadsPerThreadgroup:MTLSizeMake(8, 8, 1)];
        [compute memoryBarrierWithScope:MTLBarrierScopeTextures];
    }
    return 1;
}

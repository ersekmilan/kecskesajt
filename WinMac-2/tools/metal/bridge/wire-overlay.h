// `WINMAC_WIRE_OVERLAY` (crates/winmac-gpu/src/metal/wire_overlay.rs): overhead wires drawn again at output
// resolution after the temporal upscale. Adapted from earlier GPL-3.0-or-later projects (see NOTICE).
//
// make_graphics with kind flag WIRE_OVERLAY builds the title's vertex or mesh program with the coverage
// fragment program below in place of the title's: it tests the scene depth (the nearest of the 4 texels
// around the pixel, at `(position - offset) * scale`; reversed when flags bit 0, else forward with k an
// absolute bias) and writes a coverage weight, faded with view distance near / z when fade > 0. Its
// arguments are the fragment root arguments (buffer 2). K_WIRE_RESOLVE then darkens the upscaled output by
// the coverage.

#define WIRE_OVERLAY (1ull << 34)

static const char *WIRE_OVERLAY_SOURCE =
    "#include <metal_stdlib>\n"
    "using namespace metal;\n"
    "struct WireIn { float4 pos [[position]]; };\n"
    "struct WireArgs { depth2d<float, access::read> depth; float2 scale; float2 offset;\n"
    "    float k; float near_z; float fade; float weight; uint flags; uint pad; };\n"
    "fragment half4 winmac_wire_overlay(WireIn in [[stage_in]], constant WireArgs &a [[buffer(2)]]) {\n"
    "    bool rev = (a.flags & 1u) != 0u;\n"
    "    float2 ip = (in.pos.xy - a.offset) * a.scale - 0.5f;\n"
    "    int2 base = int2(floor(ip));\n"
    "    int2 hi = int2(int(a.depth.get_width()) - 1, int(a.depth.get_height()) - 1);\n"
    "    float nearest = rev ? 0.0f : 1.0f;\n"
    "    for (int i = 0; i < 4; i++) {\n"
    "        uint2 t = uint2(clamp(base + int2(i & 1, i >> 1), int2(0), hi));\n"
    "        float d = a.depth.read(t);\n"
    "        nearest = rev ? max(nearest, d) : min(nearest, d);\n"
    "    }\n"
    "    float z = in.pos.z;\n"
    "    if (rev ? (z * a.k < nearest) : (z > nearest + a.k)) discard_fragment();\n"
    "    float w = a.weight;\n"
    "    if (a.fade > 0.0f && z > 0.0f) w *= saturate((a.fade - a.near_z / z) / (0.5f * a.fade));\n"
    "    return half4(half(w), 0.0h, 0.0h, 0.0h);\n"
    "}\n";

static id<MTLFunction> wire_overlay_fragment(char *err, size_t errlen)
{
    static id<MTLFunction> fn;
    static dispatch_once_t once;
    static char why[200];
    dispatch_once(&once, ^{
        MTLCompileOptions *o = [MTLCompileOptions new];
        o.languageVersion = MTLLanguageVersion3_1;
        NSError *e = nil;
        id<MTLLibrary> lib = [device newLibraryWithSource:@(WIRE_OVERLAY_SOURCE) options:o error:&e];
        fn = lib ? [lib newFunctionWithName:@"winmac_wire_overlay"] : nil;
        if (!fn) snprintf(why, sizeof(why), "wire overlay fragment: %s", e.localizedDescription.UTF8String ?: "no function");
    });
    if (!fn) snprintf(err, errlen, "%s", why);
    return fn;
}

// The overlay's render pipeline: `first` (a vertex program, or a mesh program when `mesh`) with the coverage
// fragment program, one R16Float target with additive blending (the caller's colors[0] and blend[0]), no
// depth. Built directly, never through binary archives or the Metal 4 compiler.
static id<MTLRenderPipelineState> wire_overlay_pipeline(id<MTLFunction> first, int mesh, u64 topology,
                                                        const u64 threads[3], u64 color, u64 blend,
                                                        char *err, size_t errlen)
{
    id<MTLFunction> fragment = wire_overlay_fragment(err, errlen);
    if (!fragment) return nil;
    NSError *e = nil;
    id<MTLRenderPipelineState> pipeline = nil;
    void (^target)(MTLRenderPipelineColorAttachmentDescriptor *) = ^(MTLRenderPipelineColorAttachmentDescriptor *c) {
        c.pixelFormat = (MTLPixelFormat)color;
        c.blendingEnabled = blend & 1;
        c.sourceRGBBlendFactor = (MTLBlendFactor)(blend >> 1 & 31);
        c.destinationRGBBlendFactor = (MTLBlendFactor)(blend >> 6 & 31);
        c.rgbBlendOperation = (MTLBlendOperation)(blend >> 11 & 7);
        c.sourceAlphaBlendFactor = (MTLBlendFactor)(blend >> 14 & 31);
        c.destinationAlphaBlendFactor = (MTLBlendFactor)(blend >> 19 & 31);
        c.alphaBlendOperation = (MTLBlendOperation)(blend >> 24 & 7);
        c.writeMask = (MTLColorWriteMask)(blend >> 27 & 15);
    };
    if (!mesh) {
        MTLRenderPipelineDescriptor *d = [MTLRenderPipelineDescriptor new];
        d.vertexFunction = first;
        d.fragmentFunction = fragment;
        target(d.colorAttachments[0]);
        d.rasterSampleCount = 1;
        d.inputPrimitiveTopology = (MTLPrimitiveTopologyClass)topology;
        pipeline = [device newRenderPipelineStateWithDescriptor:d error:&e];
    } else {
        MTLMeshRenderPipelineDescriptor *d = [MTLMeshRenderPipelineDescriptor new];
        d.meshFunction = first;
        d.fragmentFunction = fragment;
        target(d.colorAttachments[0]);
        d.rasterSampleCount = 1;
        u64 mx = threads[0], my = threads[1] ? threads[1] : 1, mz = threads[2] ? threads[2] : 1;
        u64 n = mx * my * mz;
        if (n) {
            d.maxTotalThreadsPerMeshThreadgroup = n;
            if ((n & 31) == 0) d.meshThreadgroupSizeIsMultipleOfThreadExecutionWidth = YES;
            apply_mesh_req_tpg(d, mx, my, mz);
        }
        pipeline = [device newRenderPipelineStateWithMeshDescriptor:d options:MTLPipelineOptionNone reflection:nil error:&e];
    }
    if (!pipeline) snprintf(err, errlen, "wire overlay pipeline: %s", e.localizedDescription.UTF8String ?: "?");
    return pipeline;
}

// K_WIRE_RESOLVE: darkens the output toward the wire colour by the coverage, blending in tone-mapped
// (Reinhard, v / (1 + v)) space so sub-pixel edges against bright linear HDR sky stay smooth after the
// title's tone mapping. The output is float, or RGB9E5 packed in R32Uint (MetalFX's).
static const char *WIRE_RESOLVE_SOURCE =
    "#include <metal_stdlib>\n"
    "using namespace metal;\n"
    "struct P { uint2 size; float gain; float pad; float4 color; };\n"
    "static inline float3 blend_wire(float3 v, float3 target, float c) {\n"
    "    float3 d = min(v, target);\n"
    "    float3 vt = max(v, float3(0.0f));\n"
    "    float3 tv = vt / (1.0f + vt);\n"
    "    float3 td = max(d, float3(0.0f)) / (1.0f + max(d, float3(0.0f)));\n"
    "    float3 tm = mix(tv, min(tv, td), c);\n"
    "    return min(v, tm / max(1.0f - tm, 1e-4f));\n"
    "}\n"
    "static inline float3 unpack_rgb9e5(uint v) {\n"
    "    float s = exp2(float(int(v >> 27u)) - 24.0f);\n"
    "    return float3(float(v & 511u), float((v >> 9u) & 511u), float((v >> 18u) & 511u)) * s;\n"
    "}\n"
    "static inline uint pack_rgb9e5(float3 v) {\n"
    "    float3 c = clamp(select(float3(0.0f), v, isfinite(v)), float3(0.0f), float3(65408.0f));\n"
    "    float max_c = max(c.r, max(c.g, c.b));\n"
    "    int exp_shared = max(-16, (max_c > 0.0f) ? int(floor(log2(max_c))) : -16) + 16;\n"
    "    float denom = exp2(float(exp_shared - 24));\n"
    "    int max_m = int(floor(max_c / denom + 0.5f));\n"
    "    if (max_m == 512) { denom *= 2.0f; exp_shared += 1; }\n"
    "    uint r = min(511u, uint(floor(c.r / denom + 0.5f)));\n"
    "    uint g = min(511u, uint(floor(c.g / denom + 0.5f)));\n"
    "    uint b = min(511u, uint(floor(c.b / denom + 0.5f)));\n"
    "    return r | (g << 9u) | (b << 18u) | (uint(clamp(exp_shared, 0, 31)) << 27u);\n"
    "}\n"
    "kernel void wire_resolve(texture2d<half, access::read> cov [[texture(0)]],\n"
    "    texture2d<float, access::read_write> dst [[texture(1)]], constant P &a [[buffer(0)]],\n"
    "    uint2 p [[thread_position_in_grid]]) {\n"
    "    if (any(p >= a.size)) return;\n"
    "    float c = saturate(float(cov.read(p).r) * a.gain);\n"
    "    if (c <= 0.0f) return;\n"
    "    float4 v = dst.read(p);\n"
    "    v.rgb = blend_wire(v.rgb, a.color.rgb, c);\n"
    "    dst.write(v, p);\n"
    "}\n"
    "kernel void wire_resolve_rgb9e5(texture2d<half, access::read> cov [[texture(0)]],\n"
    "    texture2d<uint, access::read_write> dst [[texture(1)]], constant P &a [[buffer(0)]],\n"
    "    uint2 p [[thread_position_in_grid]]) {\n"
    "    if (any(p >= a.size)) return;\n"
    "    float c = saturate(float(cov.read(p).r) * a.gain);\n"
    "    if (c <= 0.0f) return;\n"
    "    float3 v = unpack_rgb9e5(dst.read(p).r);\n"
    "    v = blend_wire(v, a.color.rgb, c);\n"
    "    dst.write(uint4(pack_rgb9e5(v), 0u, 0u, 0u), p);\n"
    "}\n";

static float wire_f32(u64 bits) { uint32_t b = (uint32_t)bits; float f; memcpy(&f, &b, 4); return f; }

struct wire_resolve_params { uint32_t size[2]; float gain, pad; float color[4]; };

static id<MTLComputePipelineState> wire_resolve_pipeline(int packed)
{
    static id<MTLComputePipelineState> pipelines[2];
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        NSError *e = nil;
        id<MTLLibrary> lib = [device newLibraryWithSource:@(WIRE_RESOLVE_SOURCE) options:nil error:&e];
        NSString *names[2] = { @"wire_resolve", @"wire_resolve_rgb9e5" };
        for (int i = 0; i < 2; i++) {
            id<MTLFunction> f = [lib newFunctionWithName:names[i]];
            if (f) pipelines[i] = [device newComputePipelineStateWithFunction:f error:&e];
            if (!pipelines[i]) fprintf(stderr, "winmac_metal: wire overlay resolve (%s): %s\n",
                names[i].UTF8String, e.localizedDescription.UTF8String ?: "?");
        }
    });
    return pipelines[packed ? 1 : 0];
}

// K_WIRE_RESOLVE's operands `o`: coverage texture, output texture, width | height << 32, gain | 0, red | green,
// blue | 0 (float bits). Encoded on `compute`; 1 when dispatched.
static int wire_resolve(id<MTLComputeCommandEncoder> compute, id<MTLTexture> cov, id<MTLTexture> dst, const u64 *o)
{
    if (!cov || !dst) return 0;
    id<MTLComputePipelineState> pipeline = wire_resolve_pipeline(dst.pixelFormat == MTLPixelFormatR32Uint);
    if (!pipeline) return 0;
    struct wire_resolve_params wp = {
        { (uint32_t)(o[2] & 0xffffffffull), (uint32_t)(o[2] >> 32) },
        wire_f32(o[3] & 0xffffffffull), 0.0f,
        { wire_f32(o[4] & 0xffffffffull), wire_f32(o[4] >> 32), wire_f32(o[5] & 0xffffffffull), 0.0f },
    };
    [compute setComputePipelineState:pipeline];
    [compute setTexture:cov atIndex:0];
    [compute setTexture:dst atIndex:1];
    [compute setBytes:&wp length:sizeof(wp) atIndex:0];
    [compute dispatchThreadgroups:MTLSizeMake((wp.size[0] + 7) / 8, (wp.size[1] + 7) / 8, 1)
            threadsPerThreadgroup:MTLSizeMake(8, 8, 1)];
    [compute memoryBarrierWithScope:MTLBarrierScopeTextures];
    return 1;
}

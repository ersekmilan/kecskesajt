// `WINMAC_WIRE_OVERLAY` (crates/winmac-gpu/src/metal/wire_overlay.rs): overhead wires drawn again at output
// resolution. Adapted from earlier GPL-3.0-or-later projects (see NOTICE).
//
// make_graphics with kind flag WIRE_OVERLAY builds the title's vertex or mesh program with the coverage
// fragment program below in place of the title's. It writes a coverage weight, faded with view distance
// near / z when fade > 0, and the wire's depth (1 - depth unless flags bit 0, reversed: the nearest is the
// largest either way). The title's mesh program hands its pixel program the wire's opacity in TEXCOORD0.w,
// and that one drops pixels by it against a noise pattern, so the weight is also scaled by
// saturate(TEXCOORD0.w * opacity) (opacity > 0), as the title's cable programs (the only ones seen here)
// have it; where the pipeline is refused with it, it is made without. Its arguments are the fragment root
// arguments (buffer 2). K_WIRE_RESOLVE then darkens the upscaled output by the coverage where the wire is
// not behind the scene.

#define WIRE_OVERLAY (1ull << 34)

static const char *WIRE_OVERLAY_SOURCE =
    "#include <metal_stdlib>\n"
    "using namespace metal;\n"
    "constant bool has_opacity [[function_constant(0)]];\n"
    "struct WireIn { float4 pos [[position]]; float4 tex0 [[user(texcoord0), function_constant(has_opacity)]]; };\n"
    "struct WireArgs { float near_z; float fade; float weight; float opacity; uint flags; uint pad[3]; };\n"
    "struct WireOut { half4 coverage [[color(0)]]; float depth [[color(1)]]; };\n"
    "fragment WireOut winmac_wire_overlay(WireIn in [[stage_in]], constant WireArgs &a [[buffer(2)]]) {\n"
    "    float z = in.pos.z;\n"
    "    float w = a.weight;\n"
    "    if (a.fade > 0.0f && z > 0.0f) w *= saturate((a.fade - a.near_z / z) / (0.5f * a.fade));\n"
    "    if (has_opacity && a.opacity > 0.0f) w *= saturate(in.tex0.w * a.opacity);\n"
    "    if (!(w > 0.0f)) discard_fragment();\n"
    "    return { half4(half(w), 0.0h, 0.0h, 0.0h), (a.flags & 1u) != 0u ? z : 1.0f - z };\n"
    "}\n";

static id<MTLFunction> wire_overlay_fragment(int opacity, char *err, size_t errlen)
{
    static id<MTLFunction> fns[2];
    static dispatch_once_t once;
    static char why[200];
    dispatch_once(&once, ^{
        MTLCompileOptions *o = [MTLCompileOptions new];
        o.languageVersion = MTLLanguageVersion3_1;
        NSError *e = nil;
        id<MTLLibrary> lib = [device newLibraryWithSource:@(WIRE_OVERLAY_SOURCE) options:o error:&e];
        for (int i = 0; i < 2; i++) {
            bool on = i != 0;
            MTLFunctionConstantValues *v = [MTLFunctionConstantValues new];
            [v setConstantValue:&on type:MTLDataTypeBool atIndex:0];
            fns[i] = [lib newFunctionWithName:@"winmac_wire_overlay" constantValues:v error:&e];
            if (!fns[i]) snprintf(why, sizeof(why), "wire overlay fragment: %s", e.localizedDescription.UTF8String ?: "no function");
        }
    });
    if (!fns[opacity]) snprintf(err, errlen, "%s", why);
    return fns[opacity];
}

// The overlay's render pipeline: `first` (a vertex program, or a mesh program when `mesh`) with the coverage
// fragment program, the caller's two targets (coverage, wire depth) and blending, no depth. Built directly, never through binary archives or the Metal 4 compiler. `opacity`: the fragment
// program that reads the title's opacity.
static id<MTLRenderPipelineState> wire_overlay_pipeline_of(id<MTLFunction> first, int opacity, int mesh, u64 topology,
                                                           const u64 threads[3], const u64 colors[2], const u64 blends[2],
                                                           char *err, size_t errlen)
{
    id<MTLFunction> fragment = wire_overlay_fragment(opacity, err, errlen);
    if (!fragment) return nil;
    NSError *e = nil;
    id<MTLRenderPipelineState> pipeline = nil;
    void (^target)(MTLRenderPipelineColorAttachmentDescriptor *, int) = ^(MTLRenderPipelineColorAttachmentDescriptor *c, int i) {
        u64 blend = blends[i];
        c.pixelFormat = (MTLPixelFormat)colors[i];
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
        for (int i = 0; i < 2; i++) target(d.colorAttachments[i], i);
        d.rasterSampleCount = 1;
        d.inputPrimitiveTopology = (MTLPrimitiveTopologyClass)topology;
        pipeline = [device newRenderPipelineStateWithDescriptor:d error:&e];
    } else {
        MTLMeshRenderPipelineDescriptor *d = [MTLMeshRenderPipelineDescriptor new];
        d.meshFunction = first;
        d.fragmentFunction = fragment;
        for (int i = 0; i < 2; i++) target(d.colorAttachments[i], i);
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

static id<MTLRenderPipelineState> wire_overlay_pipeline(id<MTLFunction> first, int mesh, u64 topology,
                                                        const u64 threads[3], const u64 colors[2], const u64 blends[2],
                                                        char *err, size_t errlen)
{
    id<MTLRenderPipelineState> p = wire_overlay_pipeline_of(first, 1, mesh, topology, threads, colors, blends, err, errlen);
    if (p) return p;
    fprintf(stderr, "winmac_metal: wire overlay without the title's opacity: %.200s\n", err);
    p = wire_overlay_pipeline_of(first, 0, mesh, topology, threads, colors, blends, err, errlen);
    if (p) err[0] = 0;
    return p;
}

// K_WIRE_RESOLVE: darkens the output toward the wire colour by the coverage. Output pixel p is at p + shift in
// the coverage (read bilinearly; 0 when it was drawn without the upscaler's jitter) and at (p + look + 0.5) * scale
// in the scene depth, which has the jitter, and whose nearest of the 4 texels around hides the wire (reversed: k a factor, else an
// absolute bias). Blending is in tone-mapped
// (Reinhard, v / (1 + v)) space so sub-pixel edges against bright linear HDR sky stay smooth after the
// title's tone mapping. The output is float, or RGB9E5 packed in R32Uint (MetalFX's).
static const char *WIRE_RESOLVE_SOURCE =
    "#include <metal_stdlib>\n"
    "using namespace metal;\n"
    "struct P { uint2 size; float gain; float k; packed_float3 color; uint reversed; float2 shift; float2 scale;\n"
    "    depth2d<float, access::read> depth; float2 look; };\n"
    "static inline float covered(texture2d<half, access::read> cov, texture2d<float, access::read> wire,\n"
    "    constant P &a, uint2 p) {\n"
    "    float2 q = float2(p) + a.shift, f = fract(q);\n"
    "    int2 b = int2(floor(q));\n"
    "    float c = 0.0f, near = 0.0f;\n"
    "    for (int i = 0; i < 4; i++) {\n"
    "        int2 o = int2(i & 1, i >> 1);\n"
    "        float w = (o.x ? f.x : 1.0f - f.x) * (o.y ? f.y : 1.0f - f.y);\n"
    "        uint2 t = uint2(clamp(b + o, int2(0), int2(a.size) - 1));\n"
    "        float v = w > 0.0f ? float(cov.read(t).r) : 0.0f;\n"
    "        if (v > 0.0f) { c += w * v; near = max(near, wire.read(t).r); }\n"
    "    }\n"
    "    c = saturate(c * a.gain);\n"
    "    if (c <= 0.0f) return 0.0f;\n"
    "    int2 base = int2(floor((float2(p) + a.look + 0.5f) * a.scale - 0.5f));\n"
    "    int2 hi = int2(int(a.depth.get_width()) - 1, int(a.depth.get_height()) - 1);\n"
    "    float scene = a.reversed ? 0.0f : 1.0f;\n"
    "    for (int i = 0; i < 4; i++) {\n"
    "        float d = a.depth.read(uint2(clamp(base + int2(i & 1, i >> 1), int2(0), hi)));\n"
    "        scene = a.reversed ? max(scene, d) : min(scene, d);\n"
    "    }\n"
    "    return (a.reversed ? near * a.k < scene : 1.0f - near > scene + a.k) ? 0.0f : c;\n"
    "}\n"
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
    "    texture2d<float, access::read_write> dst [[texture(1)]],\n"
    "    texture2d<float, access::read> wire [[texture(2)]], constant P &a [[buffer(0)]],\n"
    "    uint2 p [[thread_position_in_grid]]) {\n"
    "    if (any(p >= a.size)) return;\n"
    "    float c = covered(cov, wire, a, p);\n"
    "    if (c <= 0.0f) return;\n"
    "    float4 v = dst.read(p);\n"
    "    v.rgb = blend_wire(v.rgb, float3(a.color), c);\n"
    "    dst.write(v, p);\n"
    "}\n"
    "kernel void wire_resolve_rgb9e5(texture2d<half, access::read> cov [[texture(0)]],\n"
    "    texture2d<uint, access::read_write> dst [[texture(1)]],\n"
    "    texture2d<float, access::read> wire [[texture(2)]], constant P &a [[buffer(0)]],\n"
    "    uint2 p [[thread_position_in_grid]]) {\n"
    "    if (any(p >= a.size)) return;\n"
    "    float c = covered(cov, wire, a, p);\n"
    "    if (c <= 0.0f) return;\n"
    "    float3 v = unpack_rgb9e5(dst.read(p).r);\n"
    "    v = blend_wire(v, float3(a.color), c);\n"
    "    dst.write(uint4(pack_rgb9e5(v), 0u, 0u, 0u), p);\n"
    "}\n"
    // K_RAIN_RESOLVE: the layer of the raindrops (rain_layer.rs; colour to add, and in the alpha how much of the picture
    // they let through) over the output. Output pixel p is at (p + 0.5) * scale + jitter in it, read between its pixels.
    // The title makes splashes only up to `edge` metres from the camera and stops there in a line; with edge > 0 what is
    // nearer than that grows faint toward it (reversed depth, metres = near_z / depth, the nearest of the 4 texels around).
    "struct R { uint2 size; float2 jitter; float2 scale; float near_z; float edge; depth2d<float, access::read> depth; float2 look; };\n"
    "static inline float4 rain_at(texture2d<half, access::sample> layer, constant R &a, uint2 p) {\n"
    "    constexpr sampler s(coord::normalized, address::clamp_to_edge, filter::linear);\n"
    "    float2 at = (float2(p) + 0.5f) * a.scale + a.jitter;\n"
    "    float4 l = float4(layer.sample(s, at / float2(layer.get_width(), layer.get_height()), level(0.0f)));\n"
    "    if (a.edge > 0.0f && any(l != float4(0.0f, 0.0f, 0.0f, 1.0f))) {\n"
    "        int2 b = int2(floor(at - 0.5f)), hi = int2(int(a.depth.get_width()), int(a.depth.get_height())) - 1;\n"
    "        float d = 0.0f;\n"
    "        for (int i = 0; i < 4; i++) d = max(d, a.depth.read(uint2(clamp(b + int2(i & 1, i >> 1), int2(0), hi))));\n"
    "        float m = d > 0.0f ? a.near_z / d : a.edge * 2.0f;\n"
    "        float w = m < a.edge ? 1.0f - smoothstep(0.5f * a.edge, 0.97f * a.edge, m) : 1.0f;\n"
    "        l = float4(l.rgb * w, mix(1.0f, l.a, w));\n"
    "    }\n"
    "    return l;\n"
    "}\n"
    // The picture v with the layer over it; what that makes brighter counts look.x, what it makes darker look.y.
    "static inline float3 rain_over(float3 v, float4 l, float2 look) {\n"
    "    float3 d = v * l.a + l.rgb - v;\n"
    "    return max(v + max(d, 0.0f) * look.x + min(d, 0.0f) * look.y, 0.0f);\n"
    "}\n"
    "kernel void rain_resolve(texture2d<half, access::sample> layer [[texture(0)]],\n"
    "    texture2d<float, access::read_write> dst [[texture(1)]], constant R &a [[buffer(0)]],\n"
    "    uint2 p [[thread_position_in_grid]]) {\n"
    "    if (any(p >= a.size)) return;\n"
    "    float4 l = rain_at(layer, a, p);\n"
    "    if (all(l == float4(0.0f, 0.0f, 0.0f, 1.0f))) return;\n"
    "    float4 v = dst.read(p);\n"
    "    v.rgb = rain_over(v.rgb, l, a.look);\n"
    "    dst.write(v, p);\n"
    "}\n"
    "kernel void rain_resolve_rgb9e5(texture2d<half, access::sample> layer [[texture(0)]],\n"
    "    texture2d<uint, access::read_write> dst [[texture(1)]], constant R &a [[buffer(0)]],\n"
    "    uint2 p [[thread_position_in_grid]]) {\n"
    "    if (any(p >= a.size)) return;\n"
    "    float4 l = rain_at(layer, a, p);\n"
    "    if (all(l == float4(0.0f, 0.0f, 0.0f, 1.0f))) return;\n"
    "    dst.write(uint4(pack_rgb9e5(rain_over(unpack_rgb9e5(dst.read(p).r), l, a.look)), 0u, 0u, 0u), p);\n"
    "}\n";

struct wire_resolve_params { uint32_t size[2]; float gain, k; float color[3]; uint32_t reversed; float shift[2], scale[2]; u64 depth; float look[2]; };

// From K_WIRE_RESOLVE's operands `o`: coverage, wire depth and output textures, width | height << 32,
// gain | k, red | green, blue | reversed, shift, scale (float bits), the scene depth's resource id, look.
static struct wire_resolve_params wire_resolve_args(const u64 *o)
{
    struct wire_resolve_params wp = { .depth = o[9] };
    memcpy(wp.size, &o[3], 8);
    memcpy(&wp.gain, &o[4], 8);
    memcpy(wp.color, &o[5], 16);
    memcpy(wp.shift, &o[7], 16);
    memcpy(wp.look, &o[10], 8);
    return wp;
}

// K_RAIN_RESOLVE's operands `o`: the layer, the output, width | height << 32, jitter, scale, near plane | edge (float
// bits), the scene depth's resource id, the look (brighter, darker).
struct rain_resolve_params { uint32_t size[2]; float jitter[2], scale[2], near_z, edge; u64 depth; float look[2]; };

static struct rain_resolve_params rain_resolve_args(const u64 *o)
{
    struct rain_resolve_params rp;
    memcpy(&rp, &o[2], sizeof(rp));
    return rp;
}

static id<MTLComputePipelineState> over_pipeline(int rain, int packed)
{
    static id<MTLComputePipelineState> pipelines[4];
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        NSError *e = nil;
        id<MTLLibrary> lib = [device newLibraryWithSource:@(WIRE_RESOLVE_SOURCE) options:nil error:&e];
        NSString *names[4] = { @"wire_resolve", @"wire_resolve_rgb9e5", @"rain_resolve", @"rain_resolve_rgb9e5" };
        for (int i = 0; i < 4; i++) {
            id<MTLFunction> f = [lib newFunctionWithName:names[i]];
            if (f) pipelines[i] = [device newComputePipelineStateWithFunction:f error:&e];
            if (!pipelines[i]) fprintf(stderr, "winmac_metal: wire overlay resolve (%s): %s\n",
                names[i].UTF8String, e.localizedDescription.UTF8String ?: "?");
        }
    });
    return pipelines[(rain ? 2 : 0) + (packed ? 1 : 0)];
}

static id<MTLComputePipelineState> wire_resolve_pipeline(int packed)
{
    return over_pipeline(0, packed);
}

// Encodes K_WIRE_RESOLVE's operands `o` on `compute`; 1 when dispatched.
static int wire_resolve(id<MTLComputeCommandEncoder> compute, id<MTLTexture> cov, id<MTLTexture> wire, id<MTLTexture> dst, const u64 *o)
{
    if (!cov || !wire || !dst) return 0;
    id<MTLComputePipelineState> pipeline = wire_resolve_pipeline(dst.pixelFormat == MTLPixelFormatR32Uint);
    if (!pipeline) return 0;
    struct wire_resolve_params wp = wire_resolve_args(o);
    [compute setComputePipelineState:pipeline];
    [compute setTexture:cov atIndex:0];
    [compute setTexture:dst atIndex:1];
    [compute setTexture:wire atIndex:2];
    [compute setBytes:&wp length:sizeof(wp) atIndex:0];
    [compute dispatchThreadgroups:MTLSizeMake((wp.size[0] + 7) / 8, (wp.size[1] + 7) / 8, 1)
            threadsPerThreadgroup:MTLSizeMake(8, 8, 1)];
    [compute memoryBarrierWithScope:MTLBarrierScopeTextures];
    return 1;
}

// Encodes K_RAIN_RESOLVE's operands `o` on `compute`; 1 when dispatched.
static int rain_resolve(id<MTLComputeCommandEncoder> compute, id<MTLTexture> layer, id<MTLTexture> dst, const u64 *o)
{
    if (!layer || !dst) return 0;
    id<MTLComputePipelineState> pipeline = over_pipeline(1, dst.pixelFormat == MTLPixelFormatR32Uint);
    if (!pipeline) return 0;
    struct rain_resolve_params rp = rain_resolve_args(o);
    [compute setComputePipelineState:pipeline];
    [compute setTexture:layer atIndex:0];
    [compute setTexture:dst atIndex:1];
    [compute setBytes:&rp length:sizeof(rp) atIndex:0];
    [compute dispatchThreadgroups:MTLSizeMake((rp.size[0] + 7) / 8, (rp.size[1] + 7) / 8, 1)
            threadsPerThreadgroup:MTLSizeMake(8, 8, 1)];
    [compute memoryBarrierWithScope:MTLBarrierScopeTextures];
    return 1;
}

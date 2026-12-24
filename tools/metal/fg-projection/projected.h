// Opt-in frame interpolation. Only the made picture is written.
// The bridge compiles once on first use and holds submit_lock over
// encoding and history changes. Each call uses a retained command buffer.
// The standalone probe includes the same code and uses a single queue.
#pragma once
#import <Metal/Metal.h>
#include <math.h>
#include <stdint.h>
#include <stdio.h>

// Adaptive balanced path, measured on M5 Pro only.
static BOOL fg_project_adaptive;

static BOOL fg_project_size(NSUInteger w, NSUInteger h, NSUInteger outW, NSUInteger outH)
{
    // 10-bit motionRank leaves 22 bits for the source pixel index (up to 4,194,304 px).
    if (!w || !h || w > (1u << 22) / h) return NO;
    if (outW == 1920 && outH == 1080)
        return (w == 1120 && h == 624) || (w == 1280 && h == 720) || (fg_project_adaptive && w == 960 && h == 544);
    if (outW == 1728 && outH == 1080) return w == 1008 && h == 624; // 16:10, Balanced
    if (outW == 2304 && outH == 1440) return w == 1344 && h == 840; // 16:10 on the Series X profile, Balanced
    if (outW == 2560 && outH == 1440)
        return (w == 1280 && h == 720) || (w == 1472 && h == 828) || (w == 1600 && h == 900) || (w == 1706 && h == 960);
    return outW == 3840 && outH == 2160 && w == 2560 && h == 1440;
}

typedef struct {
    uint32_t w, h, outW, outH;
    float sx, sy;
    uint32_t reverse, flags;
    float f, invF, pixelAspect, pad;
} FGProjectParams;
_Static_assert(sizeof(FGProjectParams) == 48, "metal motion layout");
static id<MTLComputePipelineState> fg_project_pso, fg_synthesize_pso, fg_camera_pso, fg_risk_pso;
static id<MTLBuffer> fg_project_map, fg_project_camera;
static id<MTLTexture> fg_project_depth, fg_project_motion;
static BOOL fg_project_failed, fg_project_ready;
static FGProjectParams fg_project_previous;

static id<MTLTexture> fg_project_plane(id<MTLDevice> d, id<MTLTexture> src)
{
    MTLTextureDescriptor *desc = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:src.pixelFormat
                                                                                    width:src.width
                                                                                   height:src.height
                                                                                mipmapped:NO];
    desc.storageMode = MTLStorageModePrivate;
    desc.usage = MTLTextureUsageShaderRead;
    return [d newTextureWithDescriptor:desc];
}

static BOOL fg_project_compile(id<MTLDevice> d)
{
    if (fg_project_failed) return NO;
    if (!fg_project_pso || !fg_synthesize_pso || !fg_camera_pso) {
        NSString *code =
            @"#include <metal_stdlib>\n"
            @"using namespace metal;\n"
            @"// Sample the repaired field in input pixels. A passing vehicle can\n"
            @"// occupy only a small fraction of the frame during a steady drive.\n"
            @"kernel void wmMotionRisk(texture2d<float, access::read> m [[texture(0)]],\n"
            @"                          constant float2 &scale [[buffer(0)]], device uint *risk [[buffer(1)]],\n"
            @"                          uint i [[thread_index_in_threadgroup]])\n"
            @"{\n"
            @"    threadgroup uint2 votes[128];\n"
            @"    uint2 counts = 0;\n"
            @"    float2 size = float2(m.get_width(), m.get_height());\n"
            @"    for (uint j = i; j < 96 * 54; j += 128) {\n"
            @"        uint2 p = uint2((float2(j % 96, j / 96) + 0.5f) * size / float2(96, 54));\n"
            @"        float2 v = m.read(p).xy * scale * (1120.0f / size.x);\n"
            @"        float d = dot(v, v);\n"
            @"        counts += uint2(d > 100.0f, d > 36.0f);\n"
            @"    }\n"
            @"    votes[i] = counts;\n"
            @"    threadgroup_barrier(mem_flags::mem_threadgroup);\n"
            @"    for (uint n = 64; n; n >>= 1) {\n"
            @"        if (i < n) votes[i] += votes[i+n];\n"
            @"        threadgroup_barrier(mem_flags::mem_threadgroup);\n"
            @"    }\n"
            @"    if (!i) *risk = uint(votes[0].x >= 5 || votes[0].y >= 64);\n"
            @"}\n"
            @"struct MotionParams {\n"
            @"    uint w, h, outW, outH;\n"
            @"    float sx, sy;\n"
            @"    uint reverse, flags;\n"
            @"    float f, invF, pixelAspect, pad;\n"
            @"};\n"
            @"// The field already has one value per input pixel. A key is the\n"
            @"// 10-bit monotone depth rank (zero is reserved for an empty cell) and the\n"
            @"// original 22-bit pixel index. Ties are independent of execution order.\n"
            @"inline uint motionRank(float d, uint reverse)\n"
            @"{\n"
            @"    float z = clamp(reverse ? d : 1.0f - d, 0.0f, 1.0f);\n"
            @"    return 1u + ((max(0x30000000u, as_type<uint>(z)) - 0x30000000u) >> 18);\n"
            @"}\n"
            @"inline float2 velocity(texture2d<float, access::read> m, uint2 p, constant MotionParams &a)\n"
            @"{\n"
            @"    float2 v = m.read(p).xy * float2(a.sx, a.sy);\n"
            @"    return all(isfinite(v)) && all(abs(v) <= float2(a.w, a.h)) ? v : float2(0);\n"
            @"}\n"
            @"// For pure axis rotation about a possibly displaced pivot, let k be\n"
            @"// tan(angle/2), f the focal length, and x,y centred pixel coordinates.\n"
            @"// At fixed elevation, f*(y1-y0)=k*(x0*y1+x1*y0). Fit that relation to\n"
            @"// both axes independently. Reject sparse or inconsistent estimates.\n"
            @"kernel void wmCamera(\n"
            @"    texture2d<float, access::read> m [[texture(1)]], device float4 *camera [[buffer(2)]],\n"
            @"    constant MotionParams &a [[buffer(1)]], uint i [[thread_index_in_threadgroup]])\n"
            @"{\n"
            @"    threadgroup float4 sums[128];\n"
            @"    float4 tally = 0;\n"
            @"    for (uint j = i; j < 256; j += 128) {\n"
            @"        uint2 cell = uint2((float2(j & 15u, j >> 4) + 0.5f) * float2(a.w, a.h) / 16.0f);\n"
            @"        float2 metric = float2(a.pixelAspect, 1.0f);\n"
            @"        float2 p = (float2(cell) + 0.5f - 0.5f * float2(a.w, a.h)) * metric;\n"
            @"        float2 v = velocity(m, cell, a) * metric;\n"
            @"        float2 q = p + v;\n"
            @"        float basis = (p.x * q.y + p.y * q.x) * a.invF;\n"
            @"        if (abs(basis) > 90.0f && all(abs(v) < 0.6f * float2(a.w, a.h))) {\n"
            @"            // Sum both least-squares projections, then evaluate their\n"
            @"            // residuals with the same set of points in a second pass.\n"
            @"            tally += float4(basis * basis, basis * v.y, basis * v.x, 1.0f);\n"
            @"        }\n"
            @"    }\n"
            @"    sums[i] = tally;\n"
            @"    threadgroup_barrier(mem_flags::mem_threadgroup);\n"
            @"    for (uint d = 64u; d; d >>= 1) {\n"
            @"        if (i < d) sums[i] += sums[i + d];\n"
            @"        threadgroup_barrier(mem_flags::mem_threadgroup);\n"
            @"    }\n"
            @"    float4 fit = sums[0];\n"
            @"    float2 k = fit.yz / max(fit.x, 1.0f);\n"
            @"    threadgroup_barrier(mem_flags::mem_threadgroup);\n"
            @"    float4 err = 0;\n"
            @"    for (uint j = i; j < 256; j += 128) {\n"
            @"        uint2 cell = uint2((float2(j & 15u, j >> 4) + 0.5f) * float2(a.w, a.h) / 16.0f);\n"
            @"        float2 metric = float2(a.pixelAspect, 1.0f);\n"
            @"        float2 p = (float2(cell) + 0.5f - 0.5f * float2(a.w, a.h)) * metric;\n"
            @"        float2 v = velocity(m, cell, a) * metric;\n"
            @"        float2 q = p + v;\n"
            @"        float basis = (p.x * q.y + p.y * q.x) * a.invF;\n"
            @"        if (abs(basis) > 90.0f && all(abs(v) < 0.6f * float2(a.w, a.h))) {\n"
            @"            float2 diff = v.yx - k * basis;\n"
            @"            err += float4(diff * diff, v.yx * v.yx);\n"
            @"        }\n"
            @"    }\n"
            @"    sums[i] = err;\n"
            @"    threadgroup_barrier(mem_flags::mem_threadgroup);\n"
            @"    for (uint d = 64u; d; d >>= 1) {\n"
            @"        if (i < d) sums[i] += sums[i + d];\n"
            @"        threadgroup_barrier(mem_flags::mem_threadgroup);\n"
            @"    }\n"
            @"    if (i == 0u) {\n"
            @"        float2 miss = sums[0].xy / max(sums[0].zw, float2(1.0f));\n"
            @"        uint axis = miss.y < miss.x ? 1u : 0u;\n"
            @"        float b = k[axis];\n"
            @"        bool ok = fit.w >= 48.0f && miss[axis] < 0.04f && abs(b) > 0.002f && abs(b) < 0.35f;\n"
            @"        *camera = ok ? float4(b, b / (1.0f + sqrt(1.0f + b * b)), float(axis), miss[axis]) : float4(0);\n"
            @"    }\n"
            @"}\n"
            @"// In the XZ plane, rotating halfway puts the point at the chord's\n"
            @"// centre plus the perpendicular displacement tan(angle/4)*chord/2.\n"
            @"// Project back to the original sensor. A moving object whose own\n"
            @"// correspondence violates this camera model retains its linear motion.\n"
            @"inline float2 bend(float2 pos, float2 v, float4 view, constant MotionParams &a)\n"
            @"{\n"
            @"    if (view.x == 0.0f || dot(v, v) < 4.0f) return float2(0);\n"
            @"    float2 metric = float2(a.pixelAspect, 1.0f);\n"
            @"    float2 delta = (pos - 0.5f * float2(a.w, a.h)) * metric;\n"
            @"    v *= metric;\n"
            @"    float2 p = view.z > 0.0f ? delta.yx : delta;\n"
            @"    float2 q = p + (view.z > 0.0f ? v.yx : v);\n"
            @"    float denom = a.f + view.x * q.x;\n"
            @"    if (denom <= 0.4f * a.f) return float2(0);\n"
            @"    float r = (a.f - view.x * p.x) / denom;\n"
            @"    if (r < 0.55f || r > 1.8f) return float2(0);\n"
            @"    float z = 1.0f + r + view.y * (q.x * r - p.x) * a.invF;\n"
            @"    if (z < 0.8f) return float2(0);\n"
            @"    float2 corr = (p + r * q - float2(view.y * (r - 1.0f) * a.f, 0)) / z - 0.5f * (p + q);\n"
            @"    float residual = abs(p.y - r * q.y);\n"
            @"    corr *= 1.0f - smoothstep(1.0f, 4.0f, residual);\n"
            @"    return (view.z > 0.0f ? corr.yx : corr) / metric;\n"
            @"}\n"
            @"// At long range an angular displacement alone predicts where the pixel\n"
            @"// moves. Check this against the actual game vectors before using the\n"
            @"// inverse rotation. This also handles sudden changes of direction at\n"
            @"// a screen edge where there is no forward projection to trust.\n"
            @"inline float2 rotateEye(float2 pixel, float k, float axis, constant MotionParams &a)\n"
            @"{\n"
            @"    float2 center = 0.5f * float2(a.w, a.h);\n"
            @"    float2 metric = float2(a.pixelAspect, 1.0f);\n"
            @"    float2 point = (pixel - center) * metric;\n"
            @"    float2 p = axis > 0.0f ? point.yx : point;\n"
            @"    float c = 1.0f - k * k, s = 2.0f * k;\n"
            @"    float z = c - s * p.x * a.invF;\n"
            @"    if (z < 0.25f) return pixel;\n"
            @"    float2 v = float2(c * p.x + s * a.f, p.y * (1.0f + k * k)) / z;\n"
            @"    return center + (axis > 0.0f ? v.yx : v) / metric;\n"
            @"}\n"
            @"inline bool atInfinity(float2 center, float2 mv, float4 view, constant MotionParams &a)\n"
            @"{\n"
            @"    // Require a coherent turn (RMS residual at most 2 percent)\n"
            @"    // as well as a local match. A mixed pan may include translation.\n"
            @"    if (view.x == 0.0f || view.w > 0.0004f) return false;\n"
            @"    float2 delta = rotateEye(center, view.x, view.z, a) - center - mv;\n"
            @"    return dot(delta, delta) < 1.0f + 0.000144f * dot(mv, mv);\n"
            @"}\n"
            @"kernel void wmProject(\n"
            @"    texture2d<float, access::read> z [[texture(0)]], texture2d<float, access::read> m [[texture(1)]],\n"
            @"    texture2d<float, access::read> oldZ [[texture(6)]], texture2d<float, access::read> oldM [[texture(7)]],\n"
            @"    device atomic_uint *mid [[buffer(0)]], device const float4 *camera [[buffer(2)]],\n"
            @"    constant MotionParams &a [[buffer(1)]], uint2 p [[thread_position_in_grid]])\n"
            @"{\n"
            @"    if (p.x >= a.w || p.y >= a.h) return;\n"
            @"    float4 view = *camera;\n"
            @"    float2 center = float2(p) + 0.5f;\n"
            @"    if (a.flags & 1u) {\n"
            @"        float2 past = velocity(oldM, p, a);\n"
            @"        float2 r = atInfinity(center, velocity(m, p, a), view, a)\n"
            @"                       ? rotateEye(center, -view.y, view.z, a)\n"
            @"                       : center - 0.5f * past - 3.0f * bend(center, past, view, a);\n"
            @"        if (all(r >= 0.0f) && all(r < float2(a.w, a.h))) {\n"
            @"            uint2 hit = uint2(r);\n"
            @"            float oldD = oldZ.read(p).r;\n"
            @"            uint priority = isfinite(oldD) ? motionRank(oldD, a.reverse) : 1u;\n"
            @"            uint slot = a.w * a.h + hit.y * a.w + hit.x;\n"
            @"            atomic_fetch_max_explicit(mid + slot, (priority << 22) | (p.y * a.w + p.x), memory_order_relaxed);\n"
            @"        }\n"
            @"    }\n"
            @"    float2 now = velocity(m, p, a);\n"
            @"    float2 q = center + 0.5f * now + bend(center, now, view, a);\n"
            @"    if (any(q < 0.0f) || any(q >= float2(a.w, a.h))) return;\n"
            @"    uint2 to = uint2(q);\n"
            @"    float d = z.read(p).x;\n"
            @"    uint rank = isfinite(d) ? motionRank(d, a.reverse) : 1u;\n"
            @"    uint key = (rank << 22) | (p.y * a.w + p.x);\n"
            @"    atomic_fetch_max_explicit(mid + to.y * a.w + to.x, key, memory_order_relaxed);\n"
            @"}\n"
            @"inline float nearD(texture2d<float, access::read> tex, uint2 p, constant MotionParams &a)\n"
            @"{\n"
            @"    float z = tex.read(p).r;\n"
            @"    return isfinite(z) ? saturate(a.reverse ? z : 1.0f - z) : 0.0f;\n"
            @"}\n"
            @"inline uint2 bound(float2 p, constant MotionParams &a)\n"
            @"{\n"
            @"    return uint2(clamp(p, 0.0f, float2(a.w - 1u, a.h - 1u)));\n"
            @"}\n"
            @"inline uint2 location(uint key, constant MotionParams &a)\n"
            @"{\n"
            @"    uint id = key & 0x3fffffu;\n"
            @"    return uint2(id % a.w, id / a.w);\n"
            @"}\n"
            @"// This kernel only reads the atlas, after a buffer barrier. The depth\n"
            @"// and velocity of the previous image are stored in independent planes.\n"
            @"kernel void wmSynthesize(\n"
            @"    texture2d<float, access::read> z [[texture(0)]], texture2d<float, access::read> m [[texture(1)]],\n"
            @"    texture2d<half, access::sample> current [[texture(2)]],\n"
            @"    texture2d<half, access::sample> previous [[texture(3)]], texture2d<half, access::read> ui [[texture(4)]],\n"
            @"    texture2d<half, access::write> output [[texture(5)]], texture2d<float, access::read> oldZ [[texture(6)]],\n"
            @"    texture2d<float, access::read> oldM [[texture(7)]], device const uint *mid [[buffer(0)]],\n"
            @"    device const float4 *camera [[buffer(2)]], constant MotionParams &a [[buffer(1)]],\n"
            @"    uint2 p [[thread_position_in_grid]])\n"
            @"{\n"
            @"    if (p.x >= a.outW || p.y >= a.outH) return;\n"
            @"    half4 onTop = ui.read(p);\n"
            @"    half4 actual = current.read(p);\n"
            @"    if (any(onTop != actual)) {\n"
            @"        output.write(onTop, p);\n"
            @"        return;\n"
            @"    }\n"
            @"    float2 scale = float2(a.outW, a.outH) / float2(a.w, a.h);\n"
            @"    float2 sampleAt = (float2(p) + 0.5f) / scale;\n"
            @"    uint2 cell = bound(sampleAt, a);\n"
            @"    uint key = mid[cell.y * a.w + cell.x];\n"
            @"    if (!key) {\n"
            @"        uint kl = cell.x > 0u ? mid[cell.y * a.w + cell.x - 1u] : 0u;\n"
            @"        uint kr = cell.x + 1u < a.w ? mid[cell.y * a.w + cell.x + 1u] : 0u;\n"
            @"        uint ku = cell.y > 0u ? mid[(cell.y - 1u) * a.w + cell.x] : 0u;\n"
            @"        uint kd = cell.y + 1u < a.h ? mid[(cell.y + 1u) * a.w + cell.x] : 0u;\n"
            @"        bool hPair = kl && kr && abs(int(kl >> 22) - int(kr >> 22)) <= 4;\n"
            @"        bool vPair = ku && kd && abs(int(ku >> 22) - int(kd >> 22)) <= 4;\n"
            @"        if (hPair && (!vPair || max(kl >> 22, kr >> 22) >= max(ku >> 22, kd >> 22)))\n"
            @"            key = (kl >> 22) >= (kr >> 22) ? kl : kr;\n"
            @"        else if (vPair)\n"
            @"            key = (ku >> 22) >= (kd >> 22) ? ku : kd;\n"
            @"    }\n"
            @"    constexpr sampler lin(coord::pixel, filter::linear, address::clamp_to_edge);\n"
            @"    float2 uv = float2(p) + 0.5f;\n"
            @"    const bool history = (a.flags & 1u) != 0;\n"
            @"    float2 v;\n"
            @"    float4 view = *camera;\n"
            @"    float2 curve = float2(0);\n"
            @"    half prevWeight = 0.5h;\n"
            @"    uint back = history ? mid[a.w * a.h + cell.y * a.w + cell.x] : 0u;\n"
            @"    bool useHistory = back && (!key || (back >> 22) > (key >> 22) + 4u);\n"
            @"    if (useHistory) {\n"
            @"        uint2 from = location(back, a);\n"
            @"        float2 ov = velocity(oldM, from, a);\n"
            @"        float2 center = float2(from) + 0.5f;\n"
            @"        float2 candidate = atInfinity(center, velocity(m, from, a), view, a)\n"
            @"                               ? rotateEye(center, -view.x, view.z, a)\n"
            @"                               : center - ov - 8.0f * bend(center, ov, view, a);\n"
            @"        float z0 = nearD(oldZ, from, a);\n"
            @"        float z1 = nearD(z, bound(candidate, a), a);\n"
            @"        bool inRange = all(candidate >= 0.0f) && all(candidate < float2(a.w, a.h));\n"
            @"        // A previously visible surface behind a new occluder may\n"
            @"        // still be visible at half time. An object that simply changed\n"
            @"        // direction or left a forward-splat gap must not stamp stale\n"
            @"        // history (such as a car plate) behind it.\n"
            @"        useHistory = !inRange || z1 > z0 * 1.12f + 0.00001f;\n"
            @"    }\n"
            @"    if (useHistory) {\n"
            @"        uint2 from = location(back, a);\n"
            @"        v = velocity(oldM, from, a);\n"
            @"        float2 center = float2(from) + 0.5f;\n"
            @"        if (atInfinity(center, velocity(m, from, a), view, a)) {\n"
            @"            v = 2.0f * (center - rotateEye(center, -view.y, view.z, a));\n"
            @"        } else {\n"
            @"            curve = -6.0f * bend(center, v, view, a);\n"
            @"        }\n"
            @"        prevWeight = 1.0h;\n"
            @"    } else if (key) {\n"
            @"        uint2 from = location(key, a);\n"
            @"        v = velocity(m, from, a);\n"
            @"        float2 center = float2(from) + 0.5f;\n"
            @"        if (atInfinity(center, v, view, a)) {\n"
            @"            float2 a0 = rotateEye(sampleAt, -view.y, view.z, a);\n"
            @"            float2 a1 = rotateEye(sampleAt, view.y, view.z, a);\n"
            @"            v = a1 - a0;\n"
            @"            curve = 2.0f * sampleAt - (a0 + a1);\n"
            @"        } else {\n"
            @"            curve = 2.0f * bend(center, v, view, a);\n"
            @"        }\n"
            @"        if (history) {\n"
            @"            uint2 then = bound(float2(from) + 0.5f + v, a);\n"
            @"            float now = nearD(z, from, a), before = nearD(oldZ, then, a);\n"
            @"            // Do not mix in a foreground object that covered the\n"
            @"            // reprojected surface only in the previous frame.\n"
            @"            if (before > now * 1.12f + 0.00001f) prevWeight = 0.0h;\n"
            @"            if (now > before * 1.12f + 0.00001f) prevWeight = 0.0h;\n"
            @"        }\n"
            @"    } else {\n"
            @"        // Uncovered at the midpoint. Pick the far surface from the two\n"
            @"        // endpoints, including its own velocity. Never read uninitialised history.\n"
            @"        float here = nearD(z, cell, a);\n"
            @"        bool useOld = history && nearD(oldZ, cell, a) + 0.00001f < here;\n"
            @"        if (atInfinity(float2(cell) + 0.5f, velocity(m, cell, a), view, a)) {\n"
            @"            float2 a0 = rotateEye(sampleAt, -view.y, view.z, a);\n"
            @"            float2 a1 = rotateEye(sampleAt, view.y, view.z, a);\n"
            @"            v = a1 - a0;\n"
            @"            curve = 2.0f * sampleAt - (a0 + a1);\n"
            @"        } else if (useOld) {\n"
            @"            v = velocity(oldM, cell, a);\n"
            @"            prevWeight = 1.0h;\n"
            @"        } else {\n"
            @"            v = velocity(m, cell, a);\n"
            @"            prevWeight = 0.0h;\n"
            @"        }\n"
            @"    }\n"
            @"    // Motion points to the previous input pixel. Convert each axis\n"
            @"    // separately (Balanced rounds the two input sizes independently).\n"
            @"    float2 cur = uv - 0.5f * scale * (v + curve);\n"
            @"    float2 old = uv + 0.5f * scale * (v - curve);\n"
            @"    float2 extent = float2(a.outW, a.outH);\n"
            @"    if (any(old < 0.0f) || any(old >= extent)) prevWeight = 0.0h;\n"
            @"    if (any(cur < 0.0f) || any(cur >= extent)) prevWeight = 1.0h;\n"
            @"    half4 b = current.sample(lin, cur);\n"
            @"    half4 c = previous.sample(lin, old);\n"
            @"    half deviation = max(max(abs(c.r - b.r), abs(c.g - b.g)), abs(c.b - b.b));\n"
            @"    // Suppress conspicuous double contours on large photometric changes.\n"
            @"    half confidence = 1.0h - smoothstep(0.10h, 0.38h, deviation);\n"
            @"    if (prevWeight == 0.5h) prevWeight *= confidence;\n"
            @"    half4 rgb = mix(b, c, prevWeight);\n"
            @"    output.write(half4(rgb.rgb, actual.a), p);\n"
            @"}\n";
        MTLCompileOptions *opts = [MTLCompileOptions new];
        opts.mathMode = MTLMathModeSafe;
        NSError *err = nil;
        id<MTLLibrary> lib = [d newLibraryWithSource:code options:opts error:&err];
        id<MTLFunction> first = [lib newFunctionWithName:@"wmProject"];
        id<MTLFunction> second = [lib newFunctionWithName:@"wmSynthesize"];
        fg_project_pso = first ? [d newComputePipelineStateWithFunction:first error:&err] : nil;
        fg_synthesize_pso = second ? [d newComputePipelineStateWithFunction:second error:&err] : nil;
        id<MTLFunction> model = [lib newFunctionWithName:@"wmCamera"];
        fg_camera_pso = model ? [d newComputePipelineStateWithFunction:model error:&err] : nil;
        id<MTLFunction> risk = [lib newFunctionWithName:@"wmMotionRisk"];
        fg_risk_pso = risk ? [d newComputePipelineStateWithFunction:risk error:&err] : nil;
        if (!fg_risk_pso || fg_risk_pso.maxTotalThreadsPerThreadgroup < 128 ||
            !fg_camera_pso || fg_camera_pso.maxTotalThreadsPerThreadgroup < 128 || !fg_project_pso ||
            !fg_synthesize_pso || fg_project_pso.maxTotalThreadsPerThreadgroup < 128 ||
            fg_synthesize_pso.maxTotalThreadsPerThreadgroup < 128) {
            fprintf(
                stderr, "winmac_metal: projection unavailable %s\n",
                err.localizedDescription.UTF8String ?: "shape");
            fg_project_failed = YES;
            return NO;
        }
    }
    return YES;
}

// Keep each result alive until GPU completion. Never wait for the GPU
// from present, and never read a slot another command buffer could reuse.
static id<MTLBuffer> fg_motion_risk(id<MTLComputeCommandEncoder> enc, id<MTLTexture> motion, float sx, float sy)
{
    if (!fg_risk_pso) return nil;
    id<MTLBuffer> result = [motion.device newBufferWithLength:sizeof(uint32_t) options:MTLResourceStorageModeShared];
    if (!result) return nil;
    float scale[] = {sx, sy};
    [enc setComputePipelineState:fg_risk_pso];
    [enc setTexture:motion atIndex:0];
    [enc setBytes:scale length:sizeof scale atIndex:0];
    [enc setBuffer:result offset:0 atIndex:1];
    [enc dispatchThreadgroups:MTLSizeMake(1, 1, 1) threadsPerThreadgroup:MTLSizeMake(128, 1, 1)];
    return result;
}

// Resources bound directly on a retained command buffer. The queue retains
// in-flight allocations, so the settings switch can release our references.
static void fg_project_release(void)
{
    fg_project_ready = NO;
    fg_project_previous = (FGProjectParams){0};
    fg_project_camera = fg_project_map = nil;
    fg_project_depth = fg_project_motion = nil;
}

static BOOL fg_project_init(id<MTLDevice> d, id<MTLTexture> depth, id<MTLTexture> mv)
{
    if (!fg_project_compile(d)) return NO;
    const NSUInteger area = depth.width * depth.height;
    if (!fg_project_camera || !fg_project_map || fg_project_map.length != area * 8 || !fg_project_depth ||
        !fg_project_motion || fg_project_depth.width != depth.width ||
        fg_project_depth.height != depth.height || fg_project_depth.pixelFormat != depth.pixelFormat ||
        fg_project_motion.pixelFormat != mv.pixelFormat) {
        fg_project_release();
        fg_project_map = [d newBufferWithLength:area * 8 options:MTLResourceStorageModePrivate];
        fg_project_camera = [d newBufferWithLength:16 options:MTLResourceStorageModePrivate];
        fg_project_depth = fg_project_plane(d, depth);
        fg_project_motion = fg_project_plane(d, mv);
        if (!fg_project_camera || !fg_project_map || !fg_project_depth || !fg_project_motion) {
            fg_project_release();
            fg_project_failed = YES;
            fprintf(stderr, "winmac_metal: projection allocation failed, using MetalFX\n");
            return NO;
        }
    }
    return YES;
}

static BOOL fg_project_match(id<MTLTexture> tex, MTLPixelFormat fmt, NSUInteger w, NSUInteger h, MTLTextureUsage usage)
{
    return tex && tex.pixelFormat == fmt && tex.textureType == MTLTextureType2D && tex.sampleCount == 1 &&
           tex.width == w && tex.height == h && (tex.usage & usage) == usage && tex.mipmapLevelCount == 1 &&
           tex.storageMode != MTLStorageModeMemoryless && !tex.framebufferOnly;
}

static BOOL fg_project_encode(
    id<MTLCommandBuffer> cb, id<MTLFence> gate, id<MTLTexture> current, id<MTLTexture> previous,
    id<MTLTexture> ui, id<MTLTexture> dst, id<MTLTexture> depth, id<MTLTexture> mv, float sx, float sy,
    float fov, BOOL reverse, BOOL reset)
{
    BOOL valid = fg_project_ready && !reset;
    fg_project_ready = NO;
    NSUInteger w = depth.width, h = depth.height, outW = dst.width, outH = dst.height;
    MTLPixelFormat fmt = MTLPixelFormatRGBA8Unorm;
    MTLTextureUsage read = MTLTextureUsageShaderRead;
    if (!cb || !gate || !isfinite(fov) || fov < 5.0f || fov > 150.0f || !fg_project_size(w, h, outW, outH) ||
        !isfinite(sx) || !isfinite(sy) || fabsf(sx) > w || fabsf(sy) > h || !sx || !sy ||
        previous == current || previous == dst || dst == current || dst == ui || ui == current ||
        previous == ui || !fg_project_match(current, fmt, outW, outH, read) ||
        !fg_project_match(previous, fmt, outW, outH, read) || !fg_project_match(ui, fmt, outW, outH, read) ||
        !fg_project_match(dst, fmt, outW, outH, read | MTLTextureUsageShaderWrite) ||
        !fg_project_match(depth, MTLPixelFormatR32Float, w, h, read) ||
        (mv.pixelFormat != MTLPixelFormatRG16Float && mv.pixelFormat != MTLPixelFormatRG32Float) ||
        !fg_project_match(mv, mv.pixelFormat, w, h, read))
        return NO;
    if (!fg_project_init(cb.device, depth, mv)) return NO;
    valid = valid && fg_project_previous.w == w && fg_project_previous.h == h &&
            fg_project_previous.outW == outW && fg_project_previous.outH == outH &&
            fg_project_previous.reverse == (uint32_t)reverse && fg_project_previous.sx == sx &&
            fg_project_previous.sy == sy;
    float focal = 0.5f * h / tanf(fov * (float)(M_PI / 360.0));
    if (fabsf(focal - fg_project_previous.f) > 0.05f * focal) valid = NO;
    FGProjectParams args = {
        (uint32_t)w,
        (uint32_t)h,
        (uint32_t)outW,
        (uint32_t)outH,
        sx,
        sy,
        (uint32_t)reverse,
        valid ? 1u : 0u,
        focal,
        1.0f / focal,
        (float)(outW * h) / (float)(outH * w),
        0};
    id<MTLBlitCommandEncoder> clear = [cb blitCommandEncoder];
    if (!clear) return NO;
    [clear waitForFence:gate];
    [clear fillBuffer:fg_project_map range:NSMakeRange(0, w * h * 8) value:0];
    [clear updateFence:gate];
    [clear endEncoding];
    id<MTLComputeCommandEncoder> enc = [cb computeCommandEncoderWithDispatchType:MTLDispatchTypeSerial];
    if (!enc) return NO;
    [enc waitForFence:gate];
    [enc setComputePipelineState:fg_camera_pso];
    [enc setTexture:depth atIndex:0];
    [enc setTexture:mv atIndex:1];
    [enc setTexture:valid ? fg_project_depth : depth atIndex:6];
    [enc setTexture:valid ? fg_project_motion : mv atIndex:7];
    [enc setBuffer:fg_project_map offset:0 atIndex:0];
    [enc setBytes:&args length:sizeof args atIndex:1];
    [enc setBuffer:fg_project_camera offset:0 atIndex:2];
    [enc dispatchThreadgroups:MTLSizeMake(1, 1, 1) threadsPerThreadgroup:MTLSizeMake(128, 1, 1)];
    [enc memoryBarrierWithScope:MTLBarrierScopeBuffers];
    [enc setComputePipelineState:fg_project_pso];
    MTLSize shape = MTLSizeMake(16, 8, 1);
    [enc dispatchThreads:MTLSizeMake(w, h, 1) threadsPerThreadgroup:shape];
    [enc memoryBarrierWithScope:MTLBarrierScopeBuffers];
    [enc setComputePipelineState:fg_synthesize_pso];
    [enc setTexture:current atIndex:2];
    [enc setTexture:previous atIndex:3];
    [enc setTexture:ui atIndex:4];
    [enc setTexture:dst atIndex:5];
    [enc dispatchThreads:MTLSizeMake(outW, outH, 1) threadsPerThreadgroup:shape];
    [enc updateFence:gate];
    [enc endEncoding];
    id<MTLBlitCommandEncoder> copy = [cb blitCommandEncoder];
    // If the blit encoder is unavailable, this frame is complete but
    // the next starts cold. Only these copies advance history.
    if (!copy) return YES;
    [copy waitForFence:gate];
    [copy copyFromTexture:depth toTexture:fg_project_depth];
    [copy copyFromTexture:mv toTexture:fg_project_motion];
    [copy updateFence:gate];
    [copy endEncoding];
    fg_project_previous = args;
    fg_project_ready = YES;
    return YES;
}

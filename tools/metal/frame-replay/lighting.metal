#include <metal_stdlib>
using namespace metal;
constant uint CELLS = 2304u, PX = GRID_WIDTH, PY = GRID_HEIGHT, FLOOR_AT = 2u * 2304u + 1u;
struct AmbientSet {
    float level; float strength; float radius; float near_z;
    float tan_y; float follow; float most; uint width;
    uint height; uint flat; float air; uint slices;
    float jump; float fresh; float dt; float held;
    float mean_part; float turn; float least_part; float most_part;
    float sky_gain; float sky_least; float sky_power; float floor_r;
    float floor_g; float floor_b; uint sky_width; uint sky_height;
    float reflect_least;
};
static inline float luma(float3 c) { return dot(c, float3(0.2126f, 0.7152f, 0.0722f)); }
static inline float3 seen(texture2d<float, access::read> depth, int2 p, float2 size, float near_z, float tan_y) {
    int2 c = clamp(p, int2(0, 0), int2(size) - 1);
    float d = depth.read(uint2(c)).x;
    float z = min(near_z / max(d, 1e-7f), 1000.0f);
    float2 ndc = (float2(p) + 0.5f) / size * 2.0f - 1.0f;
    return float3(ndc.x * tan_y * size.x / size.y * z, -ndc.y * tan_y * z, z);
}
static inline float3 unpack9995(uint v) {
    return float3(v & 511u, (v >> 9u) & 511u, (v >> 18u) & 511u) * exp2(float(v >> 27u) - 24.0f);
}
static inline uint pack9995(float3 c) {
    c = clamp(c, 0.0f, 65408.0f);
    float top = max(c.x, max(c.y, c.z));
    int e = clamp(int(floor(log2(max(top, 1e-9f)))) + 16, 0, 31);
    float scale = exp2(float(24 - e));
    if (top * scale >= 511.5f) { e = min(e + 1, 31); scale = exp2(float(24 - e)); }
    uint3 m = min(uint3(c * scale + 0.5f), uint3(511u));
    return m.x | (m.y << 9u) | (m.z << 18u) | (uint(e) << 27u);
}
static inline float3 cached_position(int2 p, float2 size, float tan_y, float z) {
    float2 ndc = (float2(p) + 0.5f) / size * 2.0f - 1.0f;
    return float3(ndc.x * tan_y * size.x / size.y * z, -ndc.y * tan_y * z, z);
}
kernel void ambient_raise_cached(device const float *sample_z [[buffer(3)]], device const float4 *cells [[buffer(0)]], device const float4 *points [[buffer(1)]],
                          constant AmbientSet &s [[buffer(2)]], texture2d<uint, access::read_write> light [[texture(0)]],
                          texture2d<float, access::read> depth [[texture(1)]], uint2 at [[thread_position_in_grid]]) {
    if (at.x >= s.width || at.y >= s.height) return;
    float2 size = float2(s.width, s.height);
    int2 p = int2(at);
    float4 around = cells[CELLS];
    float3 found = around.xyz * s.level;
    float open = 1.0f;
    if (s.flat == 0u) {
        float3 c = seen(depth, p, size, s.near_z, s.tan_y);
        float left_z = seen(depth, p + int2(-1, 0), size, s.near_z, s.tan_y).z;
        float right_z = seen(depth, p + int2(1, 0), size, s.near_z, s.tan_y).z;
        float up_z = seen(depth, p + int2(0, -1), size, s.near_z, s.tan_y).z;
        float down_z = seen(depth, p + int2(0, 1), size, s.near_z, s.tan_y).z;
        bool left = abs(left_z - c.z) < abs(right_z - c.z);
        bool up = abs(up_z - c.z) < abs(down_z - c.z);
        float3 horizontal = cached_position(p + int2(left ? -1 : 1, 0), size, s.tan_y, left ? left_z : right_z);
        float3 vertical = cached_position(p + int2(0, up ? -1 : 1), size, s.tan_y, up ? up_z : down_z);
        float3 dx = left ? c - horizontal : horizontal - c;
        float3 dy = up ? c - vertical : vertical - c;
        float3 n = normalize(cross(dy, dx) + float3(0.0f, 0.0f, -1e-9f));
        if (dot(n, c) > 0.0f) n = -n;
        float px = min(s.radius * size.y / (2.0f * s.tan_y * c.z), 128.0f);
        float noise = fract(52.9829189f * fract(dot(float2(p), float2(0.06711056f, 0.00583715f))));
        if (s.strength > 0.0f && px >= 1.5f && c.z < 400.0f) {
            float shut = 0.0f;
            const int N = 12;
            for (int i = 0; i < N; i++) {
                float a = float(i) * 2.399963f + noise * 6.2831853f;
                float2 o = float2(cos(a), sin(a)) * (sqrt((float(i) + 0.5f) / float(N)) * px);
                float3 v = seen(depth, p + int2(round(o)), size, s.near_z, s.tan_y) - c;
                float vv = dot(v, v);
                float over = dot(v, n) - 0.004f * c.z - 0.005f;
                shut += max(over, 0.0f) / sqrt(vv + 1e-6f) * saturate(1.0f - vv / (s.radius * s.radius));
            }
            open = saturate(1.0f - s.strength * 2.0f * shut / float(N));
        }
        float2 g = (float2(p) + 0.5f) / size * float2(PX, PY) - 0.5f + (noise - 0.5f) * 0.5f;
        int2 g0 = int2(floor(g));
        float2 f = g - float2(g0);
        float4 sr = float4(0.0f), sg = float4(0.0f), sb = float4(0.0f);
        float sum = 0.0f;
        #pragma clang loop unroll(full)
        for (int k = 0; k < 4; k++) {
            int2 q = clamp(g0 + int2(k & 1, k >> 1), int2(0, 0), int2(PX - 1, PY - 1));
            float z = sample_z[uint(q.y) * PX + uint(q.x)];
            float bx = (k & 1) != 0 ? f.x : 1.0f - f.x;
            float by = (k >> 1) != 0 ? f.y : 1.0f - f.y;
            float w = (bx * by + 1e-3f) / (0.02f + abs(z - c.z) / c.z);
            uint at0 = uint(q.y * int(PX) + q.x);
            sr += w * points[at0]; sg += w * points[at0 + PX * PY]; sb += w * points[at0 + 2u * PX * PY]; sum += w;
        }
        float3 all = sr.xyz / sum;
        float3 lit = all + s.turn * float3(dot(float3(sr.w, sg.xy), n), dot(float3(sg.zw, sb.x), n), dot(sb.yzw, n)) / sum;
        lit = clamp(lit, s.least_part * all, s.most_part * all);
        found = mix(lit, around.xyz, s.mean_part) * s.level * open;
    }
    found = max(found, cells[FLOOR_AT].xyz * open);
    float3 written = found;
    if (s.most > 0.0f) {
        float3 was = unpack9995(light.read(at).x);
        float bound = s.most;
        if (s.fresh > 0.0f) bound = mix(1.0f, s.most, saturate(around.w / s.fresh));
        float top = max(luma(found) * bound, 1e-6f);
        was *= min(1.0f, top / max(luma(was), 1e-6f));
        written = max(was, found);
    }
    light.write(uint4(pack9995(written), 0u, 0u, 0u), at);
}
kernel void ambient_hold(device const float4 *cells [[buffer(0)]], device const float4 *points [[buffer(1)]],
                         constant AmbientSet &s [[buffer(2)]], texture2d<uint, access::read_write> light [[texture(0)]],
                         uint2 at [[thread_position_in_grid]]) {
    if (at.x >= s.width || at.y >= s.height) return;
    uint2 q = min(uint2((float2(at) + 0.5f) / float2(s.width, s.height) * float2(PX, PY)), uint2(PX - 1u, PY - 1u));
    float3 seen_there = points[q.y * PX + q.x].xyz;
    float3 mixed_light = mix(seen_there, cells[CELLS].xyz, s.mean_part);
    float floor_luma = luma(cells[FLOOR_AT].xyz);
    float cap = max(luma(mixed_light) * s.level, floor_luma) * s.held;
    float3 there = unpack9995(light.read(at).x);
    float has = luma(there);
    if (has > cap) {
        light.write(uint4(pack9995(there * (cap / has)), 0u, 0u, 0u), at);
    } else if (s.reflect_least > 0.0f) {
        float3 around = mixed_light * s.level;
        if (luma(around) < floor_luma) around = cells[FLOOR_AT].xyz;
        float3 least = around * s.reflect_least;
        if (has < luma(least)) light.write(uint4(pack9995(least), 0u, 0u, 0u), at);
    }
}
kernel void ambient_gather_simd(device float *sample_z [[buffer(3)]], device const float4 *cells [[buffer(0)]], device float4 *points [[buffer(1)]],
                           constant AmbientSet &s [[buffer(2)]], texture2d<float, access::read> depth [[texture(1)]],
                           uint2 at [[thread_position_in_grid]]) {
    uint lane = at.x % 32u;
    at.x /= 32u;
    if (at.x >= PX || at.y >= PY) return;
    float2 size = float2(s.width, s.height);
    float3 p = seen(depth, int2((float2(at) + 0.5f) * size / float2(PX, PY)), size, s.near_z, s.tan_y);
    if (!lane) sample_z[at.y * PX + at.x] = p.z;
    float r2 = 0.25f + 0.0025f * p.z * p.z;
    float whole = 0.0f;
    float3 toward = float3(0.0f), light = float3(0.0f), red = float3(0.0f), green = float3(0.0f), blue = float3(0.0f);
    for (uint i = lane; i < CELLS; i += 32u) {
        float4 c = cells[CELLS + 1u + i];
        float3 L = cells[i].xyz;
        float3 d = c.xyz - p;
        float dd = dot(d, d);
        float w = c.w / (dd + r2);
        float3 dir = d / sqrt(dd + 0.25f * r2);
        whole += w; toward += w * dir; light += w * L;
        red += w * L.x * dir; green += w * L.y * dir; blue += w * L.z * dir;
    }
    whole = simd_sum(whole);
    toward = simd_sum(toward); light = simd_sum(light);
    red = simd_sum(red); green = simd_sum(green); blue = simd_sum(blue);
    if (lane) return;
    whole = max(whole, 1e-6f); light /= whole; toward /= whole;
    uint index = at.y * PX + at.x;
    float3 red_dir = red / whole - light.x * toward;
    float3 green_dir = green / whole - light.y * toward;
    float3 blue_dir = blue / whole - light.z * toward;
    points[index] = float4(light, red_dir.x);
    points[index + PX * PY] = float4(red_dir.yz, green_dir.xy);
    points[index + 2u * PX * PY] = float4(green_dir.z, blue_dir);
}
kernel void ambient_gather_fast(device float *sample_z [[buffer(3)]], device const float4 *cells [[buffer(0)]], device float4 *points [[buffer(1)]],
                           constant AmbientSet &s [[buffer(2)]], texture2d<float, access::read> depth [[texture(1)]],
                           uint2 at [[thread_position_in_grid]]) {
    uint lane = at.x % 32u;
    at.x /= 32u;
    if (at.x >= PX || at.y >= PY) return;
    float2 size = float2(s.width, s.height);
    float3 p = seen(depth, int2((float2(at) + 0.5f) * size / float2(PX, PY)), size, s.near_z, s.tan_y);
    if (!lane) sample_z[at.y * PX + at.x] = p.z;
    float r2 = 0.25f + 0.0025f * p.z * p.z;
    float whole = 0.0f;
    float3 toward = float3(0.0f), light = float3(0.0f), red = float3(0.0f), green = float3(0.0f), blue = float3(0.0f);
    for (uint i = lane; i < CELLS; i += 32u) {
        float4 c = cells[CELLS + 1u + i];
        float3 L = cells[i].xyz;
        float3 d = c.xyz - p;
        float dd = dot(d, d);
        float w = c.w / (dd + r2);
        float3 dir = d * rsqrt(dd + 0.25f * r2);
        whole += w; toward += w * dir; light += w * L;
        red += w * L.x * dir; green += w * L.y * dir; blue += w * L.z * dir;
    }
    whole = simd_sum(whole);
    toward = simd_sum(toward); light = simd_sum(light);
    red = simd_sum(red); green = simd_sum(green); blue = simd_sum(blue);
    if (lane) return;
    whole = max(whole, 1e-6f); light /= whole; toward /= whole;
    uint index = at.y * PX + at.x;
    float3 red_dir = red / whole - light.x * toward;
    float3 green_dir = green / whole - light.y * toward;
    float3 blue_dir = blue / whole - light.z * toward;
    points[index] = float4(light, red_dir.x);
    points[index + PX * PY] = float4(red_dir.yz, green_dir.xy);
    points[index + 2u * PX * PY] = float4(green_dir.z, blue_dir);
}

// Metal 4 live command buffer submission (`submit_mtl4`) covering all 38 WinMac
// bridge opcodes, unified compute/blit/RT encoding, disjoint upload/blit barrier
// coalescing, TBDR fragment-only render pipelining, render-pass UAV barrier
// splits, and MTL4CounterHeap GPU timestamp accounting.
//
// Included by tools/macos/metal-bridge.sh immediately before submit().

#if WINMAC_HAVE_MTL4

#ifndef GT_ACCEL
#define GT_ACCEL 0xACCE10ull
#define GT_DECODE 0xDEC0D0ull
#define GT_POSITIONS 0xC0B1E0ull
#define GT_VIEW 0x51E3E0ull
#define GT_AMBIENT 0xA8B100ull
#endif

#define M4_CE_ALL3 (MTLStageDispatch | MTLStageBlit | MTLStageAccelerationStructure)
#define M4_ALL_RENDER (MTLStageVertex | MTLStageFragment | MTLStageObject | MTLStageMesh)

// Title memory often has more than one GPU address: the wrap of a commit, and the buffer of a span over several commits
// (crates/winmac-gpu/src/metal/memory.rs), are separate MTLBuffers over the same pages. A write through one stays unseen
// through the other behind MTL4VisibilityOptionDevice or a fence alone (measured on Apple10). ResourceAlias makes it seen.
// Without it CS_PackInstances read the instance counts from before the cull that a barrier had it wait for, and trees and
// small props lost their shadows in a quarter of the frames.
// WINMAC_MTL4_ALIAS_VISIBILITY=0 turns it off.
static int mtl4_alias_on(void)
{
    static int on = -1;
    if (on < 0) {
        const char *e = getenv("WINMAC_MTL4_ALIAS_VISIBILITY");
        on = !(e && !strcmp(e, "0"));
    }
    return on;
}
// Work whose writes no encoder since has made visible at other addresses: compute, blit or build work that ended an
// encoder; and render passes with programs that write buffers (the title's light and fog grids), once for the compute
// encoder and once for the render pass that comes next.
static int mtl4_alias_due = 0, mtl4_alias_due_render = 0, mtl4_alias_due_pass = 0;

// Only runs that rt_independent already allows to execute concurrently.
// The private decode buffer belongs to one build call. No reuse across calls,
// no padding dispatches: one map entry for each original 64-thread group.
struct rt_batch_job { u64 src, dst; struct rt_decode_args args; uint32_t pad; };
struct rt_batch_data { uint16_t groups[256]; struct rt_batch_job jobs[32]; };
_Static_assert(sizeof(struct rt_batch_job) == 40, "match Metal Job");
_Static_assert(offsetof(struct rt_batch_data, jobs) == 512, "match Metal Batch");
static _Atomic u64 rt_batches, rt_batched_jobs;

// Four jobs saved host time but increased GPU time on M5 Pro. Check headers
// first so that short runs don't require extra Metal object lookups.
enum { RT_BATCH_MIN = 8 };
static inline int rt_batch_candidate(const u64 *w, u64 words)
{
    if (words < 10 * RT_BATCH_MIN) return 0;
    for (unsigned i = 1; i < RT_BATCH_MIN; i++)
        if (w[10*i] != w[0] || w[10*i + 1] != w[1]) return 0;
    return 1;
}

static int rt_batch_on(void)
{
    static int on;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        const char *v = getenv("WINMAC_METAL_RT_DECODE_BATCH");
        on = v && !strcmp(v, "1");
    });
    return on;
}

// Stop before any unrecognised, unmapped, oversized or dependent job.
// The usual single-job path still handles it, including its diagnostics.
static unsigned rt_collect_batch(const u64 *w, u64 words, struct rt_batch_data *data, unsigned *groups)
{
    struct rt_write_run run = {0};
    unsigned n = 0;
    *groups = 0;
    for (; n < 32 && words >= 10 && w[0] == (K_RT_DECODE | (10ull << 16)); n++, w += 10, words -= 10) {
        const u64 *o = w + 1;
        if (!o[1] || !o[3] || o[1] == o[3] || o[1] == o[8] || !o[5] || o[5] > UINT32_MAX) break;
        if (n && (run.pass != o[0] || run.buffer != o[3])) break;
        u64 threads = (o[0] == 0 || o[0] == 2) ? (o[5] + 1) / 2 : o[5];
        u64 count = (threads + 63) / 64;
        if (count > 256 - *groups) break;
        __unsafe_unretained id<MTLBuffer> src = OBJ(o[1]), dst = OBJ(o[3]);
        u64 base = o[2] & ~15ull;
        if (o[2] >= src.length || o[4] % 4 || o[4] > dst.length || 12 * threads > dst.length - o[4]) break;
        u64 limit = (src.length - base) / 4;
        if (!limit) break;
        if (!rt_independent(&run, o[0], o[3], o[4], o[4] + 12 * threads, 0) && n) break;
        data->jobs[n] = (struct rt_batch_job){
            src.gpuAddress + base, dst.gpuAddress + o[4],
            {(uint32_t)o[5], (uint32_t)o[6], (uint32_t)(o[2] & 15),
             (uint32_t)(limit > 0x3fffffffull ? 0x3fffffffull : limit), (uint32_t)o[7]}, 0
        };
        for (unsigned g = 0; g < count; g++) data->groups[(*groups)++] = (n << 8) | g;
    }
    return n;
}

static void mtl4_dispatch_clamp_batch(
    id<MTL4ComputeCommandEncoder> ce4, id<MTL4ArgumentTable> at_c,
    id<MTLBuffer> scratch, u64 jobs_off, u64 n_jobs) API_AVAILABLE(macos(26.0))
{
    id<MTLComputePipelineState> p = clamp_batch_pipeline();
    if (!p || !scratch || !n_jobs) return;
    uint64_t base = scratch.gpuAddress;
    [ce4 setComputePipelineState:p];
    [at_c setAddress:base + jobs_off atIndex:0];
    [at_c setAddress:base atIndex:1];
    [at_c setAddress:base atIndex:2];
    [ce4 dispatchThreadgroups:MTLSizeMake((NSUInteger)n_jobs, 1, 1)
        threadsPerThreadgroup:MTLSizeMake(64, 1, 1)];
}

static int mtl4_pass_has_inpass_split(const u64 *w, u64 from, u64 words)
{
    int saw_draw = 0;
    for (u64 i = from; i < words;) {
        u64 h = w[i], k = h & 0xffff, l = (h >> 16) & 0xffff;
        if (!l || l > words - i) break;
        if (k == K_END_PASS || k == K_PASS) break;
        if (k == K_DRAW || k == K_DRAW_INDEXED || k == K_DRAW_MESH || k == K_DRAW_GEOMETRY
            || (k == K_INDIRECT && l == 17 && w[i + 1] != 2)) {
            saw_draw = 1;
        } else if (k == K_BARRIER && saw_draw) {
            u64 bf = (l == 2) ? w[i + 1] : (0x0fULL | (0x0fULL << 4) | (1ULL << 8));
            if (!((bf & 8ULL) && (bf & 128ULL))) { i += l; continue; }
            u64 j = i + l;
            while (j < words && (w[j] & 0xffff) == K_BARRIER) {
                u64 jl = (w[j] >> 16) & 0xffff;
                if (!jl || jl > words - j) break;
                j += jl;
            }
            if (j < words) {
                u64 nk = w[j] & 0xffff;
                if (nk != K_END_PASS && nk != K_PASS) return 1;
            }
        }
        i += l;
    }
    return 0;
}

static MTL4RenderPassDescriptor *mtl4_make_render_pass_desc(
    const u64 *o, BOOL reopen_load, BOOL will_split) API_AVAILABLE(macos(26.0))
{
    MTL4RenderPassDescriptor *pass = [MTL4RenderPassDescriptor new];
    static const MTLLoadAction loads[3] = { MTLLoadActionLoad, MTLLoadActionClear, MTLLoadActionDontCare };
    static const MTLStoreAction stores[2] = { MTLStoreActionStore, MTLStoreActionDontCare };
    for (int i = 0; i < 8; i++) {
        const u64 *c = o + 5 * i;
        if (!c[0]) continue;
        __unsafe_unretained MTLRenderPassColorAttachmentDescriptor *d = pass.colorAttachments[i];
        __unsafe_unretained id<MTLTexture> ct = OBJ(c[0]);
        d.texture = ct;
        d.level = c[1] & 0xffff;
        if (ct.textureType == MTLTextureType3D) d.depthPlane = (c[1] >> 16) & 0xffff;
        else d.slice = (c[1] >> 16) & 0xffff;
        d.loadAction = reopen_load ? MTLLoadActionLoad : loads[(c[2] & 0xff) % 3];
        d.storeAction = will_split ? MTLStoreActionStore : stores[((c[2] >> 8) & 0xff) % 2];
        d.clearColor = MTLClearColorMake(as_float(c[3]), as_float(c[3] >> 32),
                                         as_float(c[4]), as_float(c[4] >> 32));
    }
    const u64 *dp = o + 40, *st = o + 44;
    if (dp[0]) {
        __unsafe_unretained MTLRenderPassDepthAttachmentDescriptor *da = pass.depthAttachment;
        da.texture = OBJ(dp[0]);
        da.level = dp[1] & 0xffff;
        da.slice = (dp[1] >> 16) & 0xffff;
        da.loadAction = reopen_load ? MTLLoadActionLoad : loads[(dp[2] & 0xff) % 3];
        da.storeAction = will_split ? MTLStoreActionStore : stores[((dp[2] >> 8) & 0xff) % 2];
        double cd = as_float(dp[3]);
        if (da.loadAction == MTLLoadActionClear
            && da.texture.pixelFormat == MTLPixelFormatDepth16Unorm
            && cd > 0.0 && cd < 1.0) {
            cd = (floor(cd * 65535.0 + 0.5) + 0.25) / 65535.0;
            if (cd > 1.0) cd = 1.0;
        }
        da.clearDepth = cd;
    }
    if (st[0]) {
        __unsafe_unretained MTLRenderPassStencilAttachmentDescriptor *sa = pass.stencilAttachment;
        sa.texture = OBJ(st[0]);
        sa.level = st[1] & 0xffff;
        sa.slice = (st[1] >> 16) & 0xffff;
        sa.loadAction = reopen_load ? MTLLoadActionLoad : loads[(st[2] & 0xff) % 3];
        sa.storeAction = will_split ? MTLStoreActionStore : stores[((st[2] >> 8) & 0xff) % 2];
        sa.clearStencil = (uint32_t)st[3];
    }
    pass.renderTargetWidth = (NSUInteger)o[48];
    pass.renderTargetHeight = (NSUInteger)o[49];
    pass.defaultRasterSampleCount = o[50] ? (NSUInteger)o[50] : 1;
    if (o[51] > 1) pass.renderTargetArrayLength = (NSUInteger)o[51];
    return pass;
}

static int mtl4_shadow_encode(
    id<MTL4ComputeCommandEncoder> ce4, id<MTL4ArgumentTable> at_c,
    id<MTLComputePipelineState> original, id<MTLBuffer> heap, uint32_t vertical,
    uint8_t *tlab_ptr, uint64_t tlab_gpu, size_t tlab_cap, size_t *tlab_used,
    NSMutableArray **cb_retain, NSMutableArray **unres_list,
    NSMutableArray<void (^)(int)> **cb_post_done) API_AVAILABLE(macos(26.0))
{
    if (!shadowPipeline || !heap) return 0;
    id<MTLBuffer> route = [device newBufferWithLength:32
                                              options:MTLResourceStorageModeShared | MTLResourceHazardTrackingModeUntracked];
    if (!route) return 0;
    make_resident(route);
    if (!*cb_retain) *cb_retain = [NSMutableArray new];
    [*cb_retain addObject:route];
    if (!*unres_list) *unres_list = [NSMutableArray new];
    [*unres_list addObject:route];

    [ce4 barrierAfterEncoderStages:MTLStageDispatch
               beforeEncoderStages:MTLStageDispatch
                 visibilityOptions:MTL4VisibilityOptionDevice];
    [ce4 setComputePipelineState:shadowPipeline];
    [at_c setAddress:route.gpuAddress atIndex:3];
    [at_c setAddress:mtl4_tlab_push(tlab_ptr, tlab_gpu, tlab_cap, tlab_used, &vertical, sizeof(vertical), cb_retain, unres_list) atIndex:4];
    [at_c setAddress:heap.gpuAddress atIndex:5];
    [at_c setAddress:heap.gpuAddress atIndex:6];
    [ce4 dispatchThreadgroups:MTLSizeMake(vertical ? 32 : 16, vertical ? 16 : 32, 1)
        threadsPerThreadgroup:MTLSizeMake(8, 8, 1)];
    [ce4 barrierAfterEncoderStages:MTLStageDispatch
               beforeEncoderStages:MTLStageDispatch
                 visibilityOptions:MTL4VisibilityOptionDevice];
    [ce4 setComputePipelineState:original];
    [ce4 dispatchThreadgroupsWithIndirectBuffer:route.gpuAddress
                          threadsPerThreadgroup:MTLSizeMake(8, 8, 1)];
    [ce4 barrierAfterEncoderStages:MTLStageDispatch
               beforeEncoderStages:MTLStageDispatch
                 visibilityOptions:MTL4VisibilityOptionDevice];

    if (!*cb_post_done) *cb_post_done = [NSMutableArray new];
    [*cb_post_done addObject:[^(int ok_done) {
        if (!ok_done) return;
        uint32_t reason = ((const uint32_t *)route.contents)[3];
        if (reason > 3) return;
        shadowFeedback(vertical, reason);
        unsigned index = reason ? reason + 1 : vertical;
        atomic_fetch_add(&shadowCounts[index], 1);
    } copy]];
    return 1;
}

static NTSTATUS submit_mtl4_impl(struct submit_args *a) API_AVAILABLE(macos(26.0))
{
    @autoreleasepool {
        const u64 *w = (const u64 *)(uintptr_t)a->stream;
        pthread_mutex_lock(&submit_lock);
        if (fg_composite_target && fg_tail_target_write_op(fg_composite_target, w, 0, a->words)) fg_composite_target = nil;
        mtl4_check_queue_health_locked();

        if (atomic_load(&mtl4_gpu_halted)) {
            a->serial = last_serial;
            a->ok = 1;
            pthread_mutex_unlock(&submit_lock);
            return 0;
        }

        id<MTL4CommandQueue> q4 = (id<MTL4CommandQueue>)mtl4_queue;
        struct mtl4_trail_entry *cur_trail = mtl4_gpu_trail_on() ? mtl4_trail_begin(last_serial + 1) : NULL;
        id<MTL4ArgumentTable> at_c = (id<MTL4ArgumentTable>)mtl4_at_c;
        id<MTL4ArgumentTable> at_r0 = (id<MTL4ArgumentTable>)mtl4_at_r[0];
        id<MTL4ArgumentTable> at_r1 = (id<MTL4ArgumentTable>)mtl4_at_r[1];
        id<MTL4ArgumentTable> at_r2 = (id<MTL4ArgumentTable>)mtl4_at_r[2];
        id<MTL4ArgumentTable> at_r3 = (id<MTL4ArgumentTable>)mtl4_at_r[3];
        id<MTL4ArgumentTable> at_clear = (id<MTL4ArgumentTable>)mtl4_at_clear;

        const int profile_cpu = ct_on();
        const int reuse_args = bindings_enabled();
        const int rt_overlap = rt_overlap_on();
        const int blit_coal = mtl4_blit_coalesce_mode();
        const int tbdr_pipe = mtl4_tbdr_pipe_on();
        const int mesh_war = mtl4_mesh_war_mode();
        const MTL4VisibilityOptions alias_vis = mtl4_alias_on() ? MTL4VisibilityOptionResourceAlias : 0;
        const int rt_split = mtl4_rt_split_n();
        const int gt_level = gt_env_level();
        const int gt_split = (gt_level >= 2);
        const int rt_batch = rt_overlap && !gt_level && rt_batch_on();

        static int serial_compute = -1;
        if (serial_compute < 0) {
            const char *v = getenv("WINMAC_METAL_SERIAL_COMPUTE");
            if (!v || !v[0]) serial_compute = 1;
            else if (strcmp(v, "pipeline") == 0) serial_compute = 2;
            else if (strcmp(v, "direct") == 0) serial_compute = 3;
            else if (strcmp(v, "0") == 0) serial_compute = 0;
            else serial_compute = 1;
        }
        static int direct_ind_c = -1;
        if (direct_ind_c < 0) {
            const char *v = getenv("WINMAC_METAL_DIRECT_INDIRECT_COMPUTE");
            direct_ind_c = (v && v[0]) ? atoi(v) : 0;
        }
        static id<MTLDepthStencilState> default_depth = nil;
        if (!default_depth) {
            MTLDepthStencilDescriptor *dd = [MTLDepthStencilDescriptor new];
            dd.depthCompareFunction = MTLCompareFunctionAlways;
            dd.depthWriteEnabled = NO;
            default_depth = [device newDepthStencilStateWithDescriptor:dd];
        }

        // Pre-scan stream for TLAB, indirect scratch, rect expansion, and RT scratch budgets.
        u64 indirect = 0, scratch_bytes = 16, tlab_bytes = 0;
        int has_indirect_draws = 0;
        u64 rect_expands = 0, rect_scratch_bytes = 0;
        u64 rt_scratch_bytes = 0, rt_scratch_one = 0;
        for (u64 i = 0; i < a->words;) {
            u64 h = w[i], k = h & 0xffff, l = (h >> 16) & 0xffff;
            if (!l || l > a->words - i) break;
            if (k == K_DISPATCH && l == 12) {
                tlab_bytes += (w[i + 5] + 15) & ~15ull;
            } else if (rt_batch && k == K_RT_DECODE && l == 10) {
                // The group map is shared by at least RT_BATCH_MIN jobs.
                tlab_bytes += (sizeof(struct rt_batch_job) + offsetof(struct rt_batch_data, jobs) / RT_BATCH_MIN + 15) & ~15ull;
            } else if (k == K_ARGS && l == 6) {
                tlab_bytes += (w[i + 3] + 15) & ~15ull;
            } else if (k == K_AMBIENT && l == 10) {
                tlab_bytes += (w[i + 9] + 31) & ~15ull;
            } else if (k == K_INDIRECT && l == 17) {
                indirect++;
                u64 bytes = clamp_bytes(w + i + 1, direct_ind_c);
                scratch_bytes += bytes;
                if (w[i + 1] == 2) tlab_bytes += (w[i + 13] + 15) & ~15ull;
                else has_indirect_draws = 1;
            } else if (k == K_EXPAND_RECTS_INDIRECT && l >= 9) {
                rect_expands++;
                u64 stride = w[i + 4] & 0xffffffffu, max_r = w[i + 5];
                rect_scratch_bytes += (max_r * 6ull * stride + 15) & ~15ull;
            } else if ((k == K_BUILD_BOTTOM && l >= 6) || (k == K_BUILD_TOP && l == 9)) {
                u64 need = (w[i + 3] + 255) & ~255ull;
                rt_scratch_bytes += need;
                if (need > rt_scratch_one) rt_scratch_one = need;
            }
            i += l;
        }

        // Acquire pooled indirect clamping scratch buffer.
        u64 done_serial = mtl4_safe_done_serial();
        static id<MTLBuffer> m4_scratch_buf[32];
        static u64 m4_scratch_serial[32];
        static int m4_scratch_slot = 0;
        id<MTLBuffer> scratch = nil;
        u64 scratch_used = 16;
        u64 *clamped_at = NULL;
        int scratch_used_slot = -1;
        if (indirect > 0) {
            clamped_at = calloc((size_t)indirect, sizeof(u64));
            if (scratch_bytes > 16) {
                u64 want = (scratch_bytes + 65535ull) & ~65535ull;
                int picked = -1;
                for (int i = 0; i < 32; i++) {
                    int idx = (m4_scratch_slot + i) & 31;
                    if (m4_scratch_serial[idx] <= done_serial && m4_scratch_buf[idx] && m4_scratch_buf[idx].length >= want) {
                        picked = idx; break;
                    }
                }
                if (picked < 0) {
                    for (int i = 0; i < 32; i++) {
                        int idx = (m4_scratch_slot + i) & 31;
                        if (m4_scratch_serial[idx] <= done_serial) { picked = idx; break; }
                    }
                }
                if (picked >= 0) {
                    if (!m4_scratch_buf[picked] || m4_scratch_buf[picked].length < want) {
                        if (m4_scratch_buf[picked]) unresident(m4_scratch_buf[picked]);
                        m4_scratch_buf[picked] = [device newBufferWithLength:(NSUInteger)want
                                                                     options:MTLResourceStorageModeShared | MTLResourceHazardTrackingModeUntracked];
                        if (m4_scratch_buf[picked]) make_resident(m4_scratch_buf[picked]);
                    }
                    scratch = m4_scratch_buf[picked];
                    scratch_used_slot = picked;
                    m4_scratch_slot = (picked + 1) & 31;
                } else {
                    scratch = [device newBufferWithLength:(NSUInteger)want
                                                  options:MTLResourceStorageModeShared | MTLResourceHazardTrackingModeUntracked];
                    if (scratch) make_resident(scratch);
                }
                if (scratch) memset(scratch.contents, 0, 16);
            }
        }

        // Acquire pooled private RT build scratch buffer.
        static id<MTLBuffer> m4_rt_buf[8];
        static u64 m4_rt_serial[8];
        id<MTLBuffer> rt_scratch = nil;
        u64 rt_scratch_used = 0;
        int rt_used_slot = -1;
        if (rt_scratch_bytes > 0) {
            u64 want = rt_scratch_bytes < RT_SCRATCH_MOST ? rt_scratch_bytes : (rt_scratch_one > RT_SCRATCH_MOST ? rt_scratch_one : RT_SCRATCH_MOST);
            want = (want + 65535ull) & ~65535ull;
            int picked = -1;
            for (int i = 0; i < 8; i++) {
                if (m4_rt_serial[i] <= done_serial && m4_rt_buf[i] && m4_rt_buf[i].length >= want) { picked = i; break; }
            }
            if (picked < 0) {
                for (int i = 0; i < 8; i++) {
                    if (m4_rt_serial[i] <= done_serial) { picked = i; break; }
                }
            }
            if (picked >= 0) {
                if (!m4_rt_buf[picked] || m4_rt_buf[picked].length < want) {
                    if (m4_rt_buf[picked]) unresident(m4_rt_buf[picked]);
                    m4_rt_buf[picked] = [device newBufferWithLength:(NSUInteger)want
                                                            options:MTLResourceStorageModePrivate | MTLResourceHazardTrackingModeUntracked];
                    if (m4_rt_buf[picked]) make_resident(m4_rt_buf[picked]);
                }
                rt_scratch = m4_rt_buf[picked];
                rt_used_slot = picked;
            } else {
                rt_scratch = [device newBufferWithLength:(NSUInteger)want
                                                 options:MTLResourceStorageModePrivate | MTLResourceHazardTrackingModeUntracked];
                if (rt_scratch) make_resident(rt_scratch);
            }
        }

        NSMutableArray *cb_retain = nil;
        NSMutableArray *unres_list = nil;
        NSMutableArray<void (^)(int)> *cb_post_done = nil;
        if (scratch && scratch_used_slot < 0) {
            if (!cb_retain) cb_retain = [NSMutableArray new];
            [cb_retain addObject:scratch];
            if (!unres_list) unres_list = [NSMutableArray new];
            [unres_list addObject:scratch];
        }
        if (rt_scratch && rt_used_slot < 0) {
            if (!cb_retain) cb_retain = [NSMutableArray new];
            [cb_retain addObject:rt_scratch];
            if (!unres_list) unres_list = [NSMutableArray new];
            [unres_list addObject:rt_scratch];
        }

        id<MTLBuffer> rect_scratch = nil;
        u64 *rect_offs = NULL;
        u64 rect_scratch_used = 0, rect_prepped = 0, rect_seen = 0;
        if (rect_expands > 0 && rect_scratch_bytes > 0) {
            rect_scratch = rect_expand_scratch_buf(rect_scratch_bytes, &cb_retain);
            rect_offs = calloc((size_t)rect_expands, sizeof(u64));
        }

        // Acquire initial command buffer ring slot.
        int slot = (int)(mtl4_ring_idx++ & (MTL4_CMD_RING - 1));
        if (!mtl4_wait_sem(mtl4_sem[slot], "submit_mtl4")) {
            free(clamped_at);
            free(rect_offs);
            a->serial = last_serial;
            a->ok = 1;
            pthread_mutex_unlock(&submit_lock);
            return 0;
        }
        id<MTL4CommandAllocator> alloc = (id<MTL4CommandAllocator>)mtl4_alloc[slot];
        id<MTL4CommandBuffer> cb4 = (id<MTL4CommandBuffer>)mtl4_cb[slot];
        [alloc reset];
        [cb4 beginCommandBufferWithAllocator:alloc];
        int cb_open = 1, mid_committed = 0;

        // Size per-slot TLAB buffer (256 KiB baseline + stream bytes, min 1 MiB).
        size_t want_tlab = (size_t)(((tlab_bytes + (256ull << 10) + 262143ull) & ~262143ull));
        if (want_tlab < (1u << 20)) want_tlab = (1u << 20);
        if (!mtl4_tlab_buf[slot] || mtl4_tlab_cap[slot] < want_tlab) {
            if (mtl4_tlab_buf[slot]) unresident(mtl4_tlab_buf[slot]);
            id<MTLBuffer> tb = [device newBufferWithLength:want_tlab
                                                   options:MTLResourceStorageModeShared | MTLResourceHazardTrackingModeUntracked];
            if (tb) {
                make_resident(tb);
                mtl4_tlab_buf[slot] = tb;
                mtl4_tlab_ptr[slot] = (uint8_t *)tb.contents;
                mtl4_tlab_gpu[slot] = tb.gpuAddress;
                mtl4_tlab_cap[slot] = tb.length;
            }
        }
        uint8_t *tlab_ptr = mtl4_tlab_ptr[slot];
        uint64_t tlab_gpu = mtl4_tlab_gpu[slot];
        size_t tlab_cap = mtl4_tlab_cap[slot];
        size_t tlab_used = 0;

        // GPU timestamp profiler state for this CB.
        id gt4_heap = mtl4_gt_acquire(a->words);
        struct gt_rec gt_rec[GT_MAX];
        int gt_n = 0;
        struct gt_rec *gt_cur = NULL;
        uint32_t gt_pre[3] = { 0, 0, 0 };
        u64 gt_pre_bytes = 0;

        // Active encoder state.
        id<MTL4ComputeCommandEncoder> ce4 = nil;
        id<MTL4RenderCommandEncoder> r4 = nil;
        MTLStages ce4_stages_dirty = 0;
        MTLStages ce4_bar_disp = 0, ce4_bar_blit = 0, ce4_bar_accel = 0;
        int ce4_vis_disp = 0, ce4_vis_blit = 0, ce4_vis_accel = 0;
        int blit_untracked = 0;
        int compute_dirty = 0, render_dirty = 0, rect_expanded_next = 0;
        int compute_wrote_since_enc = 0, ind_c_saw_barrier = 0;
        int render_bar_pending = 0, pass_waited_all_render = 0;
        u64 r_draws = 0;
        int rt_ind_count = 0, blas_cb_count = 0;
        u64 acc_dst[256], acc_src[256];
        u64 acc_sb[256], acc_se[256];
        int acc_n = 0, acc_has_blas = 0, acc_has_tlas = 0;

        // Compute & render CPU shadow caches.
        u64 cur_cpipe = 0, cur_ch0 = 0, cur_ch1 = 0, previous_indirect_buffer = 0;
        struct bound_args compute_args = {0}, render_args[4] = {{0}};
        int cur_ctlab = 0;
        u64 cur_rpipe = 0, cur_rdstate = ~0ull, cur_rh[4][2] = {{0}};
        int cur_rtlab[4] = {0}, at_r_bound[4] = {0};
        const u64 *vertex_slots[25] = {0};
        struct draw_info last_info = {0};
        bool has_info = false;
        u64 cur_raster[7] = {0}, cur_blend[2] = {0}, cur_sref[2] = {0};
        int cur_has_raster = 0, cur_has_blend = 0, cur_has_sref = 0;
        MTLViewport cur_vps[16];
        u64 cur_vp_n = 0;
        MTLScissorRect cur_scs[16];
        u64 cur_sc_n = 0;
        u64 pass_w = 0, pass_h = 0, fp_rp = 0;
        MTL4RenderPassDescriptor *fg_pass_desc = nil;
        NSUInteger fg_pass_w = 0, fg_pass_h = 0, fg_pass_arr = 1;
        unsigned fg_pipe_writes = 0, fg_draw_writes = 0;
        int fg_pipe_rev_z = -1, fg_draw_rev_z = -1;
        const u64 *cur_begin = NULL, *prev_begin = NULL;
        const u64 *depth_gather = NULL;
        int adj = 0;
        struct rt_write_run rt_run = {0};
        u64 indirect_seen = 0;
        int ok = 1;
        u64 at = 0;

#define M4_TLAB(ptr, bytes) mtl4_tlab_push(tlab_ptr, tlab_gpu, tlab_cap, &tlab_used, (ptr), (size_t)(bytes), &cb_retain, &unres_list)
#define M4_GT_PRE() do { \
    if (gt_cur) { \
        gt_cur->pre_copies = gt_pre[0]; gt_cur->pre_fills = gt_pre[1]; \
        gt_cur->pre_tex = gt_pre[2]; gt_cur->pre_bytes = gt_pre_bytes; \
    } \
    gt_pre[0] = gt_pre[1] = gt_pre[2] = 0; gt_pre_bytes = 0; \
} while (0)
#define M4_RESET_C() do { \
    cur_cpipe = 0; cur_ch0 = 0; cur_ch1 = 0; cur_ctlab = 0; previous_indirect_buffer = 0; \
    compute_args = (struct bound_args){0}; \
} while (0)
#define M4_RESET_R() do { \
    cur_rpipe = 0; cur_rdstate = ~0ull; memset(cur_rh, 0, sizeof(cur_rh)); \
    memset(cur_rtlab, 0, sizeof(cur_rtlab)); memset(render_args, 0, sizeof(render_args)); \
    memset(at_r_bound, 0, sizeof(at_r_bound)); memset(vertex_slots, 0, sizeof(vertex_slots)); \
    has_info = false; \
    cur_has_raster = 0; cur_has_blend = 0; cur_has_sref = 0; cur_vp_n = 0; cur_sc_n = 0; \
    fg_pipe_writes = 0; fg_pipe_rev_z = -1; \
} while (0)
#define M4_BLIT_RESET() do { \
    m4_buf_state_reset(&m4_buf_st); m4_tex_state_reset(&m4_tex_st); blit_untracked = 0; \
} while (0)
#define M4_END_R4() do { \
    if (r4) { \
        if (tbdr_pipe) { \
            [r4 updateFence:mtl4_rfence afterEncoderStages:M4_ALL_RENDER]; \
            mtl4_rfence_armed = 1; \
        } else { \
            [r4 updateFence:mtl4_fence afterEncoderStages:M4_ALL_RENDER]; \
            mtl4_rfence_armed = 0; \
        } \
        [r4 endEncoding]; \
        r4 = nil; \
        if (fg_pass_desc) { \
            fg_pass_note_m4_pass(fg_pass_desc, fg_pass_w, fg_pass_h, fg_pass_arr, fg_draw_writes, fg_draw_rev_z); \
            fg_pass_desc = nil; fg_pass_w = 0; fg_pass_h = 0; fg_pass_arr = 1; \
            fg_draw_writes = 0; fg_draw_rev_z = -1; \
        } \
        mtl4_last_was_render = 1; \
        if (gt4_heap && gt_cur) { \
            [cb4 writeTimestampIntoHeap:(id<MTL4CounterHeap>)gt4_heap atIndex:(NSUInteger)(2 * gt_n + 1)]; \
            gt_n++; gt_cur = NULL; \
        } \
        render_dirty = 0; rect_expanded_next = 0; r_draws = 0; pass_w = 0; pass_h = 0; \
        cur_begin = NULL; M4_RESET_R(); \
    } \
} while (0)
#define M4_END_CE4() do { \
    if (ce4) { \
        if ((ce4_bar_disp | ce4_bar_blit | ce4_bar_accel) && profile_cpu) atomic_fetch_add(&bar_skipped, 1); \
        [ce4 updateFence:mtl4_fence afterEncoderStages:M4_CE_ALL3]; \
        [ce4 endEncoding]; \
        ce4 = nil; \
        mtl4_alias_due = 1; \
        mtl4_rfence_armed = 0; \
        mtl4_last_was_render = 0; \
        if (gt4_heap && gt_cur) { \
            [cb4 writeTimestampIntoHeap:(id<MTL4CounterHeap>)gt4_heap atIndex:(NSUInteger)(2 * gt_n + 1)]; \
            gt_n++; gt_cur = NULL; \
        } \
        ce4_stages_dirty = 0; ce4_bar_disp = 0; ce4_bar_blit = 0; ce4_bar_accel = 0; \
        ce4_vis_disp = 0; ce4_vis_blit = 0; ce4_vis_accel = 0; \
        compute_dirty = 0; compute_wrote_since_enc = 0; ind_c_saw_barrier = 0; \
        rt_ind_count = 0; acc_n = 0; acc_has_blas = 0; acc_has_tlas = 0; rt_run.buffer = 0; \
        M4_BLIT_RESET(); M4_RESET_C(); \
    } \
} while (0)
#define M4_OPEN_CE4() do { \
    if (!ce4) { \
        M4_END_R4(); \
        if (profile_cpu) atomic_fetch_add(&enc_compute, 1); \
        if (gt4_heap && gt_n < GT_MAX) { \
            [cb4 writeTimestampIntoHeap:(id<MTL4CounterHeap>)gt4_heap atIndex:(NSUInteger)(2 * gt_n)]; \
            gt_cur = &gt_rec[gt_n]; memset(gt_cur, 0, sizeof(*gt_cur)); M4_GT_PRE(); \
            gt_cur->kind = 0; \
        } else { gt_cur = NULL; } \
        ce4 = [cb4 computeCommandEncoder]; \
        if (!ce4) { ok = 0; break; } \
        [ce4 setArgumentTable:at_c]; \
        [ce4 waitForFence:mtl4_fence beforeEncoderStages:M4_CE_ALL3]; \
        if (mtl4_rfence_armed) [ce4 waitForFence:mtl4_rfence beforeEncoderStages:M4_CE_ALL3]; \
        if (mtl4_need_queue_bar || atomic_exchange(&mtl4_post_fault_bar, 0)) { \
            [ce4 barrierAfterQueueStages:MTLStageAll beforeStages:M4_CE_ALL3 \
                       visibilityOptions:MTL4VisibilityOptionDevice | MTL4VisibilityOptionResourceAlias]; \
            mtl4_need_queue_bar = 0; mtl4_alias_due = 0; mtl4_alias_due_render = 0; \
        } \
        if (alias_vis && (mtl4_alias_due || mtl4_alias_due_render)) { \
            [ce4 barrierAfterQueueStages:M4_CE_ALL3 | (mtl4_alias_due_render ? M4_ALL_RENDER : 0) beforeStages:M4_CE_ALL3 \
                       visibilityOptions:MTL4VisibilityOptionDevice | alias_vis]; \
            mtl4_alias_due = 0; mtl4_alias_due_render = 0; \
        } \
        ce4_stages_dirty = 0; ce4_bar_disp = 0; ce4_bar_blit = 0; ce4_bar_accel = 0; \
        ce4_vis_disp = 0; ce4_vis_blit = 0; ce4_vis_accel = 0; render_bar_pending = 0; M4_BLIT_RESET(); \
    } \
} while (0)
#define M4_PREP_DISPATCH() do { \
    M4_OPEN_CE4(); \
    if (!ok) break; \
    MTLStages _x = ce4_stages_dirty & (MTLStageBlit | MTLStageAccelerationStructure); \
    MTLStages _w = ce4_bar_disp | _x; \
    if (_w) { \
        MTL4VisibilityOptions _v = (_x || ce4_vis_disp) ? (MTL4VisibilityOptionDevice | alias_vis) : MTL4VisibilityOptionNone; \
        [ce4 barrierAfterEncoderStages:_w \
                   beforeEncoderStages:MTLStageDispatch \
                     visibilityOptions:_v]; \
        if (ce4_bar_disp && profile_cpu) atomic_fetch_add(&bar_sent, 1); \
        ce4_bar_disp = 0; ce4_vis_disp = 0; \
        if (_w & MTLStageBlit) { ce4_stages_dirty &= ~MTLStageBlit; M4_BLIT_RESET(); } \
        if (_w & MTLStageAccelerationStructure) { ce4_stages_dirty &= ~MTLStageAccelerationStructure; acc_n = 0; acc_has_blas = 0; acc_has_tlas = 0; } \
    } \
} while (0)
#define M4_PREP_BLIT() do { \
    M4_OPEN_CE4(); \
    if (!ok) break; \
    MTLStages _x = ce4_stages_dirty & (MTLStageDispatch | MTLStageAccelerationStructure); \
    MTLStages _w = ce4_bar_blit | _x; \
    if (_w) { \
        MTL4VisibilityOptions _v = (_x || ce4_vis_blit) ? (MTL4VisibilityOptionDevice | alias_vis) : MTL4VisibilityOptionNone; \
        [ce4 barrierAfterEncoderStages:_w \
                   beforeEncoderStages:MTLStageBlit \
                     visibilityOptions:_v]; \
        if (ce4_bar_blit && profile_cpu) atomic_fetch_add(&bar_sent, 1); \
        ce4_bar_blit = 0; ce4_vis_blit = 0; \
        if (_w & MTLStageDispatch) { ce4_stages_dirty &= ~MTLStageDispatch; compute_dirty = 0; } \
        if (_w & MTLStageAccelerationStructure) { ce4_stages_dirty &= ~MTLStageAccelerationStructure; acc_n = 0; acc_has_blas = 0; acc_has_tlas = 0; } \
        if (_w & MTLStageBlit) { M4_BLIT_RESET(); } \
    } \
} while (0)
#define M4_PREP_ACCEL() do { \
    M4_OPEN_CE4(); \
    if (!ok) break; \
    MTLStages _x = ce4_stages_dirty & (MTLStageDispatch | MTLStageBlit); \
    MTLStages _w = ce4_bar_accel | _x; \
    if (_w) { \
        MTL4VisibilityOptions _v = (_x || ce4_vis_accel) ? (MTL4VisibilityOptionDevice | alias_vis) : MTL4VisibilityOptionNone; \
        [ce4 barrierAfterEncoderStages:_w \
                   beforeEncoderStages:MTLStageAccelerationStructure \
                     visibilityOptions:_v]; \
        if (ce4_bar_accel && profile_cpu) atomic_fetch_add(&bar_sent, 1); \
        ce4_bar_accel = 0; ce4_vis_accel = 0; \
        if (_w & MTLStageDispatch) { ce4_stages_dirty &= ~MTLStageDispatch; compute_dirty = 0; } \
        if (_w & MTLStageBlit) { ce4_stages_dirty &= ~MTLStageBlit; M4_BLIT_RESET(); } \
        if (_w & MTLStageAccelerationStructure) { acc_n = 0; acc_has_blas = 0; acc_has_tlas = 0; } \
    } \
} while (0)
#define M4_BLIT_BARRIER() do { \
    [ce4 barrierAfterEncoderStages:MTLStageBlit beforeEncoderStages:MTLStageBlit \
                 visibilityOptions:MTL4VisibilityOptionDevice]; \
    M4_BLIT_RESET(); \
} while (0)
#define M4_GT_OWN(tag) do { \
    if (gt_split && ce4 && gt_cur && gt_cur->calls > 0 && gt_cur->last_pipe != (tag)) { M4_END_CE4(); } \
} while (0)
#define M4_GT_OWNED(tag) do { \
    if (gt_cur && ce4) { \
        if (gt_cur->calls++ == 0) { gt_cur->pipe = (tag); gt_cur->pipes = 1; } \
        else if (gt_cur->last_pipe != (tag)) gt_cur->pipes++; \
        gt_cur->last_pipe = (tag); \
    } \
} while (0)
#define M4_MESH_DIRTY_WAR(with_obj) do { \
    if (mesh_war && mtl4_mesh_war_gpu) { \
        uint64_t _wa = mtl4_mesh_war_gpu + ((mtl4_mesh_war_tog++ & 1u) ? 16ull : 0ull); \
        if (!at_r_bound[2]) { [r4 setArgumentTable:at_r2 atStages:MTLRenderStageMesh]; at_r_bound[2] = 1; } \
        [at_r2 setAddress:_wa atIndex:30]; \
        if (with_obj) { \
            if (!at_r_bound[3]) { [r4 setArgumentTable:at_r3 atStages:MTLRenderStageObject]; at_r_bound[3] = 1; } \
            [at_r3 setAddress:_wa atIndex:30]; \
        } \
    } \
} while (0)
#define M4_FLUSH_MID_CB(wait_cpu) do { \
    M4_END_CE4(); \
    M4_END_R4(); \
    os_unfair_lock_lock(&residency_lock); \
    drain_pending_residency(); \
    if (residency_dirty) { pace_residency(residency); if (keep_ms() || detach_on()) keep_resident(); residency_dirty = 0; } \
    os_unfair_lock_unlock(&residency_lock); \
    [cb4 endCommandBuffer]; \
    cb_open = 0; \
    int _mid_slot = slot; \
    dispatch_semaphore_t _mid_sem = mtl4_sem[_mid_slot]; \
    NSMutableArray *_mid_ret = cb_retain; cb_retain = nil; \
    NSMutableArray *_mid_unres = unres_list; unres_list = nil; \
    NSMutableArray<void (^)(int)> *_mid_post = cb_post_done; cb_post_done = nil; \
    id _mid_gth = gt4_heap; gt4_heap = nil; \
    int _mid_gtn = gt_n; gt_n = 0; gt_cur = NULL; \
    struct gt_rec *_mid_gtr = NULL; \
    if (_mid_gth && _mid_gtn > 0) { \
        _mid_gtr = malloc((size_t)_mid_gtn * sizeof(struct gt_rec)); \
        if (_mid_gtr) memcpy(_mid_gtr, gt_rec, (size_t)_mid_gtn * sizeof(struct gt_rec)); \
    } \
    uint32_t _mid_qgen = atomic_load_explicit(&mtl4_queue_gen, memory_order_relaxed); \
    MTL4CommitOptions *_mopts = [MTL4CommitOptions new]; \
    u64 _mid_commit_ns = now_ns(); \
    [_mopts addFeedbackHandler:^(id<MTL4CommitFeedback> fb) { \
        atomic_fetch_sub(&cb_inflight, 1); \
        mtl4_slow_note("mid", _mid_commit_ns, 0, 0, fb.GPUStartTime, fb.GPUEndTime); \
        atomic_store(&cb_last_done_ns, now_ns()); \
        int _fb_ok = (fb.error == nil); \
        if (fb.error) { \
            if (error_word) atomic_fetch_add(error_word, 1); \
            mtl4_note_fault_gen("mid_cb", 0, _mid_qgen, fb.error); \
        } else if (gpu_word && fb.GPUEndTime > fb.GPUStartTime && (fb.GPUEndTime - fb.GPUStartTime) < 60.0) { \
            atomic_fetch_add(gpu_word, (u64)((fb.GPUEndTime - fb.GPUStartTime) * 1e9)); \
        } \
        if (_mid_gth) mtl4_gt_account_and_release(_mid_gth, _mid_gtr, _mid_gtr ? _mid_gtn : 0); \
        free(_mid_gtr); \
        if (_mid_post) { for (void (^blk)(int) in _mid_post) blk(_fb_ok); } \
        if (_mid_unres) { for (id<MTLAllocation> _al in _mid_unres) unresident(_al); } \
        (void)_mid_ret; \
        dispatch_semaphore_signal(_mid_sem); \
    }]; \
    atomic_fetch_add(&cb_inflight, 1); \
    atomic_store(&cb_last_commit_ns, now_ns()); \
    [q4 commit:&cb4 count:1 options:_mopts]; \
    mid_committed = 1; \
    mtl4_last_on_m3 = 0; \
    if (wait_cpu) { \
        u64 _wv = ++mtl4_xval; \
        [q4 signalEvent:mtl4_xev value:_wv]; \
        [mtl4_xev waitUntilSignaledValue:_wv timeoutMS:(u64)mtl4_wait_secs() * 1000ull]; \
    } \
    slot = (int)(mtl4_ring_idx++ & (MTL4_CMD_RING - 1)); \
    if (!mtl4_wait_sem(mtl4_sem[slot], "mid_cb")) { ok = 0; break; } \
    alloc = (id<MTL4CommandAllocator>)mtl4_alloc[slot]; \
    cb4 = (id<MTL4CommandBuffer>)mtl4_cb[slot]; \
    [alloc reset]; \
    [cb4 beginCommandBufferWithAllocator:alloc]; \
    cb_open = 1; \
    if (!mtl4_tlab_buf[slot] || mtl4_tlab_cap[slot] < want_tlab) { \
        if (mtl4_tlab_buf[slot]) unresident(mtl4_tlab_buf[slot]); \
        id<MTLBuffer> _tb = [device newBufferWithLength:want_tlab \
                                                options:MTLResourceStorageModeShared | MTLResourceHazardTrackingModeUntracked]; \
        if (_tb) { \
            make_resident(_tb); \
            mtl4_tlab_buf[slot] = _tb; mtl4_tlab_ptr[slot] = (uint8_t *)_tb.contents; \
            mtl4_tlab_gpu[slot] = _tb.gpuAddress; mtl4_tlab_cap[slot] = _tb.length; \
        } \
    } \
    tlab_ptr = mtl4_tlab_ptr[slot]; tlab_gpu = mtl4_tlab_gpu[slot]; tlab_cap = mtl4_tlab_cap[slot]; tlab_used = 0; \
    gt4_heap = mtl4_gt_acquire(a->words - at); \
    blas_cb_count = 0; \
} while (0)

        // WINMAC_MTL4_EARLY_COMMIT: after so long of encoding, the part so far is committed at the next render pass or
        // barrier (or where no encoder is open) and the rest goes on in the next ring slot, so the GPU starts while the
        // rest is encoded. The queue runs the parts in order, as for the other cuts within a submission.
        const u64 ec_ns = mtl4_early_commit_ns();
        u64 ec_began = ec_ns ? now_ns() : 0;
        // Main stream decode loop.
        while (at < a->words) {
            u64 header = w[at];
            u64 kind = header & 0xffff, len = (header >> 16) & 0xffff;
            if (!len || len > a->words - at) { ok = 0; break; }
            const u64 *o = w + at + 1;
            if (ec_ns && (kind == K_PASS || (!r4 && (kind == K_BARRIER || !ce4)))) {
                u64 ec_t = now_ns();
                if (ec_t - ec_began >= ec_ns) {
                    M4_FLUSH_MID_CB(0);
                    if (!ok) break;
                    ec_began = now_ns();
                    atomic_fetch_add(&mtl4_early_parts, 1);
                }
            }
            if (kind != K_RT_DECODE && kind != K_RT_POSITIONS) rt_run.buffer = 0;
            if (kind != K_PASS && kind != K_END_PASS) {
                if (adj && kind == K_BARRIER && profile_cpu) atomic_fetch_add(&bp_bar, 1);
                adj = 0;
            }
            if (gt_cur && r4
                && (kind == K_DRAW || kind == K_DRAW_INDEXED || kind == K_DRAW_MESH || kind == K_DRAW_GEOMETRY))
                gt_cur->calls++;

            switch (kind) {
            case K_DISPATCH: {
                if (len != 12) { ok = 0; break; }
                if (cur_trail) { cur_trail->dispatches++; mtl4_trail_add_pipe(cur_trail, o[0]); }
                if (profile_cpu) atomic_fetch_add(&disp_n, 1);
                FP_COUNT(o[0]);
                M4_GT_OWN(o[0]);
                M4_PREP_DISPATCH();
                if (!ok) break;
                if (compute_dirty) {
                    int need_bar = (serial_compute == 1)
                        || ((serial_compute == 2 || serial_compute == 3) && cur_cpipe && cur_cpipe != o[0]);
                    if (need_bar) {
                        [ce4 barrierAfterEncoderStages:MTLStageDispatch
                                   beforeEncoderStages:MTLStageDispatch
                                     visibilityOptions:MTL4VisibilityOptionDevice];
                        if (profile_cpu && serial_compute != 1) atomic_fetch_add(&bar_auto, 1);
                        compute_dirty = 0;
                    }
                }
                if (gt_cur) {
                    if (gt_cur->calls == 0) {
                        gt_cur->pipe = o[0]; gt_cur->pipes = 1; gt_cur->last_pipe = o[0];
                        gt_cur->gx = (uint32_t)o[5]; gt_cur->gy = (uint32_t)o[6]; gt_cur->gz = (uint32_t)o[7];
                        gt_cur->tx = (uint32_t)o[8]; gt_cur->ty = (uint32_t)o[9]; gt_cur->tz = (uint32_t)o[10];
                    } else if (gt_cur->last_pipe != o[0]) {
                        gt_cur->pipes++; gt_cur->last_pipe = o[0];
                    }
                    gt_cur->calls++;
                }
                if (cur_cpipe != o[0]) {
                    [ce4 setComputePipelineState:OBJ(o[0])];
                    cur_cpipe = o[0];
                }
                if (o[1] && cur_ch0 != o[1]) {
                    [at_c setAddress:((id<MTLBuffer>)OBJ(o[1])).gpuAddress atIndex:0];
                    cur_ch0 = o[1];
                }
                if (o[2] && cur_ch1 != o[2]) {
                    [at_c setAddress:((id<MTLBuffer>)OBJ(o[2])).gpuAddress atIndex:1];
                    cur_ch1 = o[2];
                }
                const void *cbytes = (const void *)(uintptr_t)o[3];
                if (!reuse_args || !cur_ctlab || !same_args(compute_args, cbytes, o[4], 1024)) {
                    uint64_t addr = M4_TLAB(cbytes, o[4]);
                    [at_c setAddress:addr atIndex:2];
                    if (reuse_args && o[4] <= 1024 && addr >= tlab_gpu && addr < tlab_gpu + tlab_cap) {
                        compute_args = (struct bound_args){ tlab_ptr + (addr - tlab_gpu), o[4] };
                        cur_ctlab = 1;
                    } else {
                        cur_ctlab = 0;
                    }
                }
                // Optional shadow-blur fast path (shadow-blur.h).
                int did_shadow = 0;
                if (o[0] && o[1] && o[8] == 8 && o[9] == 8 && o[5] == 32 && o[6] == 32) {
                    int sv = (o[0] == atomic_load(&shadowHandles[0])) ? 0 : ((o[0] == atomic_load(&shadowHandles[1])) ? 1 : -1);
                    if (sv >= 0 && shadowProbe((unsigned)sv) && shadowEligible(o, OBJ(o[1]))) {
                        did_shadow = mtl4_shadow_encode(ce4, at_c, OBJ(o[0]), OBJ(o[1]), (uint32_t)sv,
                                                        tlab_ptr, tlab_gpu, tlab_cap, &tlab_used,
                                                        &cb_retain, &unres_list, &cb_post_done);
                    }
                }
                if (!did_shadow) {
                    [ce4 dispatchThreadgroups:MTLSizeMake((NSUInteger)o[5], (NSUInteger)o[6], (NSUInteger)o[7])
                        threadsPerThreadgroup:MTLSizeMake((NSUInteger)o[8], (NSUInteger)o[9], (NSUInteger)o[10])];
                }
                ce4_stages_dirty |= MTLStageDispatch;
                compute_dirty = 1;
                compute_wrote_since_enc = 1;
                break;
            }
            case K_BARRIER: {
                if (len != 1 && len != 2) { ok = 0; break; }
                u64 bflags = (len == 2) ? o[0] : (0x0fULL | (0x0fULL << 4) | (1ULL << 8));
                MTLStages b_ce = 0, a_ce = 0;
                if (bflags & 1ULL) b_ce |= MTLStageDispatch;
                if (bflags & 2ULL) b_ce |= MTLStageBlit;
                if (bflags & 4ULL) b_ce |= MTLStageAccelerationStructure;
                if (bflags & 16ULL) a_ce |= MTLStageDispatch;
                if (bflags & 32ULL) a_ce |= MTLStageBlit;
                if (bflags & 64ULL) a_ce |= MTLStageAccelerationStructure;
                int vis_dev = (bflags & (1ULL << 8)) ? 1 : 0;
                if (ce4) {
                    if (a_ce & MTLStageDispatch) ind_c_saw_barrier = 1;
                    MTLStages bar_stages = ce4_stages_dirty & b_ce;
                    if (bar_stages && a_ce) {
                        int added = 0;
                        if (a_ce & MTLStageDispatch) {
                            if ((ce4_bar_disp & bar_stages) != bar_stages || (vis_dev && !ce4_vis_disp)) added = 1;
                            ce4_bar_disp |= bar_stages;
                            if (vis_dev) ce4_vis_disp = 1;
                            if (bar_stages & MTLStageDispatch) compute_dirty = 0;
                        }
                        if (a_ce & MTLStageBlit) {
                            if ((ce4_bar_blit & bar_stages) != bar_stages || (vis_dev && !ce4_vis_blit)) added = 1;
                            ce4_bar_blit |= bar_stages;
                            if (vis_dev) ce4_vis_blit = 1;
                        }
                        if (a_ce & MTLStageAccelerationStructure) {
                            if ((ce4_bar_accel & bar_stages) != bar_stages || (vis_dev && !ce4_vis_accel)) added = 1;
                            ce4_bar_accel |= bar_stages;
                            if (vis_dev) ce4_vis_accel = 1;
                        }
                        if (!added && profile_cpu) atomic_fetch_add(&bar_skipped, 1);
                    } else if (profile_cpu) {
                        atomic_fetch_add(&bar_skipped, 1);
                    }
                    if ((bflags & 8ULL) && (bflags & 128ULL)) render_bar_pending = 1;
                } else if (r4) {
                    if (((bflags & 8ULL) && (bflags & 128ULL)) && render_dirty && r_draws > 0) {
                        // Metal 4 TBDR forbids intra-pass fragment barriers; split the render pass.
                        u64 peek = at + len;
                        while (peek < a->words && (w[peek] & 0xffff) == K_BARRIER) {
                            u64 pl = (w[peek] >> 16) & 0xffff;
                            if (!pl || pl > a->words - peek) break;
                            peek += pl;
                        }
                        if (peek >= a->words || (w[peek] & 0xffff) == K_END_PASS || (w[peek] & 0xffff) == K_PASS) {
                            M4_END_R4();
                            render_bar_pending = 1;
                        } else if (cur_begin) {
                            const u64 *saved_begin = cur_begin;
                            u64 saved_pw = pass_w, saved_ph = pass_h;
                            u64 saved_rp = cur_rpipe, saved_rds = cur_rdstate;
                            int saved_hr = cur_has_raster, saved_hb = cur_has_blend, saved_hs = cur_has_sref;
                            u64 saved_ras[7], saved_bl[2], saved_sr[2];
                            memcpy(saved_ras, cur_raster, sizeof(saved_ras));
                            memcpy(saved_bl, cur_blend, sizeof(saved_bl));
                            memcpy(saved_sr, cur_sref, sizeof(saved_sr));
                            MTLViewport saved_vps[16];
                            u64 saved_vpn = cur_vp_n;
                            if (saved_vpn) memcpy(saved_vps, cur_vps, (size_t)saved_vpn * sizeof(MTLViewport));
                            MTLScissorRect saved_scs[16];
                            u64 saved_scn = cur_sc_n;
                            if (saved_scn) memcpy(saved_scs, cur_scs, (size_t)saved_scn * sizeof(MTLScissorRect));
                            int saved_bound[4];
                            memcpy(saved_bound, at_r_bound, sizeof(saved_bound));

                            // Close current sub-pass and reopen with MTLLoadActionLoad.
                            [r4 updateFence:mtl4_fence afterEncoderStages:M4_ALL_RENDER];
                            [r4 endEncoding];
                            r4 = nil;
                            mtl4_rfence_armed = 0;
                            if (gt4_heap && gt_cur) {
                                [cb4 writeTimestampIntoHeap:(id<MTL4CounterHeap>)gt4_heap atIndex:(NSUInteger)(2 * gt_n + 1)];
                                gt_n++; gt_cur = NULL;
                            }
                            BOOL more_splits = mtl4_pass_has_inpass_split(w, peek, a->words) ? YES : NO;
                            MTL4RenderPassDescriptor *reopen = mtl4_make_render_pass_desc(saved_begin, YES, more_splits);
                            if (gt4_heap && gt_n < GT_MAX) {
                                [cb4 writeTimestampIntoHeap:(id<MTL4CounterHeap>)gt4_heap atIndex:(NSUInteger)(2 * gt_n)];
                                gt_cur = &gt_rec[gt_n]; memset(gt_cur, 0, sizeof(*gt_cur)); M4_GT_PRE();
                                gt_cur->kind = 1; gt_cur->w = (uint32_t)saved_pw; gt_cur->h = (uint32_t)saved_ph;
                            }
                            r4 = [cb4 renderCommandEncoderWithDescriptor:reopen];
                            if (!r4) { ok = 0; break; }
                            [r4 waitForFence:mtl4_fence beforeEncoderStages:M4_ALL_RENDER];
                            if (alias_vis) {
                                [r4 barrierAfterQueueStages:M4_ALL_RENDER beforeStages:M4_ALL_RENDER
                                          visibilityOptions:MTL4VisibilityOptionDevice | alias_vis];
                            }
                            pass_waited_all_render = 1;
                            [r4 setArgumentTable:at_r0 atStages:MTLRenderStageVertex];
                            [r4 setArgumentTable:at_r1 atStages:MTLRenderStageFragment];
                            at_r_bound[0] = 1; at_r_bound[1] = 1;
                            if (saved_bound[2]) { [r4 setArgumentTable:at_r2 atStages:MTLRenderStageMesh]; at_r_bound[2] = 1; }
                            if (saved_bound[3]) { [r4 setArgumentTable:at_r3 atStages:MTLRenderStageObject]; at_r_bound[3] = 1; }
                            if (saved_rp) { [r4 setRenderPipelineState:OBJ(saved_rp)]; cur_rpipe = saved_rp; }
                            if (saved_rds != ~0ull) {
                                [r4 setDepthStencilState:saved_rds ? OBJ(saved_rds) : default_depth];
                                cur_rdstate = saved_rds;
                            }
                            if (saved_hr) {
                                [r4 setCullMode:(MTLCullMode)saved_ras[0]];
                                [r4 setFrontFacingWinding:(MTLWinding)saved_ras[1]];
                                [r4 setTriangleFillMode:(MTLTriangleFillMode)saved_ras[2]];
                                [r4 setDepthBias:as_float(saved_ras[3]) slopeScale:as_float(saved_ras[4]) clamp:as_float(saved_ras[5])];
                                [r4 setDepthClipMode:(MTLDepthClipMode)saved_ras[6]];
                            }
                            if (saved_vpn) [r4 setViewports:saved_vps count:(NSUInteger)saved_vpn];
                            if (saved_scn) [r4 setScissorRects:saved_scs count:(NSUInteger)saved_scn];
                            if (saved_hb) {
                                [r4 setBlendColorRed:as_float(saved_bl[0]) green:as_float(saved_bl[0] >> 32)
                                                blue:as_float(saved_bl[1]) alpha:as_float(saved_bl[1] >> 32)];
                            }
                            if (saved_hs) {
                                [r4 setStencilFrontReferenceValue:(uint32_t)saved_sr[0] backReferenceValue:(uint32_t)saved_sr[1]];
                            }
                            render_dirty = 0;
                            r_draws = 0;
                        }
                    } else if (((bflags & 8ULL) && (bflags & 128ULL)) && !pass_waited_all_render && mtl4_rfence_armed) {
                        [r4 waitForFence:mtl4_rfence beforeEncoderStages:M4_ALL_RENDER];
                        pass_waited_all_render = 1;
                    }
                } else {
                    if ((bflags & 8ULL) && (bflags & 128ULL)) render_bar_pending = 1;
                }
                break;
            }
            case K_COPY: {
                if (profile_cpu) atomic_fetch_add(&cmd_copy, 1);
                if (len != 6) { ok = 0; break; }
                FP_COUNT(o[2] | 1);
                gt_pre[0]++; gt_pre_bytes += o[4];
                if (!o[4]) break;
                __unsafe_unretained id<MTLBuffer> sb = OBJ(o[0]), db = OBJ(o[2]);
                M4_PREP_BLIT();
                if (!ok) break;
                u64 slo = sb.gpuAddress + o[1], shi = slo + o[4];
                u64 dlo = db.gpuAddress + o[3], dhi = dlo + o[4];
                if (!blit_coal || blit_untracked
                    || m4_buf_has_hazard(&m4_buf_st, slo, shi, 0)
                    || m4_buf_has_hazard(&m4_buf_st, dlo, dhi, 1)) {
                    if (ce4_stages_dirty & MTLStageBlit) M4_BLIT_BARRIER();
                }
                [ce4 copyFromBuffer:sb sourceOffset:(NSUInteger)o[1]
                           toBuffer:db destinationOffset:(NSUInteger)o[3] size:(NSUInteger)o[4]];
                if (blit_coal) {
                    if (!m4_buf_record(&m4_buf_st, slo, shi, 0) || !m4_buf_record(&m4_buf_st, dlo, dhi, 1))
                        blit_untracked = 1;
                }
                ce4_stages_dirty |= MTLStageBlit;
                break;
            }
            case K_FILL: {
                if (profile_cpu) atomic_fetch_add(&cmd_fill, 1);
                if (len != 5) { ok = 0; break; }
                FP_COUNT(o[0] | 2);
                gt_pre[1]++; gt_pre_bytes += o[2];
                if (!o[2]) break;
                __unsafe_unretained id<MTLBuffer> fb = OBJ(o[0]);
                M4_PREP_BLIT();
                if (!ok) break;
                u64 dlo = fb.gpuAddress + o[1], dhi = dlo + o[2];
                if (!blit_coal || blit_untracked || m4_buf_has_hazard(&m4_buf_st, dlo, dhi, 1)) {
                    if (ce4_stages_dirty & MTLStageBlit) M4_BLIT_BARRIER();
                }
                [ce4 fillBuffer:fb range:NSMakeRange((NSUInteger)o[1], (NSUInteger)o[2]) value:(uint8_t)o[3]];
                if (blit_coal) {
                    if (!m4_buf_record(&m4_buf_st, dlo, dhi, 1)) blit_untracked = 1;
                }
                ce4_stages_dirty |= MTLStageBlit;
                break;
            }
            case K_UPLOAD: {
                if (profile_cpu) atomic_fetch_add(&cmd_upload, 1);
                if (len != 14) { ok = 0; break; }
                FP_COUNT(o[4] | 3);
                gt_pre[2]++;
                __unsafe_unretained id<MTLBuffer> ub = OBJ(o[0]);
                __unsafe_unretained id<MTLTexture> ut = OBJ(o[4]);
                M4_PREP_BLIT();
                if (!ok) break;
                u64 ubytes = o[3] ? o[3] * (o[12] ? o[12] : 1) : (o[2] * (o[11] ? o[11] : 1));
                u64 slo = ub.gpuAddress + o[1], shi = slo + (ubytes ? ubytes : (ub.length - o[1]));
                uintptr_t tb = 0; uint16_t tl = 0, ts = 0;
                int can_track = blit_coal && !blit_untracked && m4_tex_canon(ut, o[5], o[6], &tb, &tl, &ts);
                if (!can_track
                    || m4_buf_has_hazard(&m4_buf_st, slo, shi, 0)
                    || m4_tex_has_hazard(&m4_tex_st, blit_coal, tb, tl, ts, o[7], o[8], o[9], o[10], o[11], o[12], 1)) {
                    if (ce4_stages_dirty & MTLStageBlit) M4_BLIT_BARRIER();
                }
                [ce4 copyFromBuffer:ub sourceOffset:(NSUInteger)o[1]
                  sourceBytesPerRow:(NSUInteger)o[2] sourceBytesPerImage:(NSUInteger)o[3]
                         sourceSize:MTLSizeMake((NSUInteger)o[10], (NSUInteger)o[11], (NSUInteger)o[12])
                          toTexture:ut destinationSlice:(NSUInteger)o[6] destinationLevel:(NSUInteger)o[5]
                  destinationOrigin:MTLOriginMake((NSUInteger)o[7], (NSUInteger)o[8], (NSUInteger)o[9])
                            options:depth_plane_option(ut)];
                if (can_track) {
                    if (!m4_buf_record(&m4_buf_st, slo, shi, 0)
                        || !m4_tex_record(&m4_tex_st, blit_coal, tb, tl, ts, o[7], o[8], o[9], o[10], o[11], o[12], 1))
                        blit_untracked = 1;
                } else if (blit_coal) {
                    blit_untracked = 1;
                }
                ce4_stages_dirty |= MTLStageBlit;
                break;
            }
            case K_DOWNLOAD: {
                if (profile_cpu) atomic_fetch_add(&cmd_download, 1);
                if (len != 14) { ok = 0; break; }
                FP_COUNT(o[0] | 5);
                gt_pre[2]++;
                __unsafe_unretained id<MTLTexture> dt = OBJ(o[0]);
                __unsafe_unretained id<MTLBuffer> db = OBJ(o[9]);
                M4_PREP_BLIT();
                if (!ok) break;
                u64 dbytes = o[12] ? o[12] * (o[8] ? o[8] : 1) : (o[11] * (o[7] ? o[7] : 1));
                u64 dlo = db.gpuAddress + o[10], dhi = dlo + (dbytes ? dbytes : (db.length - o[10]));
                uintptr_t tb = 0; uint16_t tl = 0, ts = 0;
                int can_track = blit_coal && !blit_untracked && m4_tex_canon(dt, o[1], o[2], &tb, &tl, &ts);
                if (!can_track
                    || m4_tex_has_hazard(&m4_tex_st, blit_coal, tb, tl, ts, o[3], o[4], o[5], o[6], o[7], o[8], 0)
                    || m4_buf_has_hazard(&m4_buf_st, dlo, dhi, 1)) {
                    if (ce4_stages_dirty & MTLStageBlit) M4_BLIT_BARRIER();
                }
                [ce4 copyFromTexture:dt sourceSlice:(NSUInteger)o[2] sourceLevel:(NSUInteger)o[1]
                        sourceOrigin:MTLOriginMake((NSUInteger)o[3], (NSUInteger)o[4], (NSUInteger)o[5])
                          sourceSize:MTLSizeMake((NSUInteger)o[6], (NSUInteger)o[7], (NSUInteger)o[8])
                            toBuffer:db destinationOffset:(NSUInteger)o[10]
              destinationBytesPerRow:(NSUInteger)o[11] destinationBytesPerImage:(NSUInteger)o[12]
                             options:depth_plane_option(dt)];
                if (can_track) {
                    if (!m4_tex_record(&m4_tex_st, blit_coal, tb, tl, ts, o[3], o[4], o[5], o[6], o[7], o[8], 0)
                        || !m4_buf_record(&m4_buf_st, dlo, dhi, 1))
                        blit_untracked = 1;
                } else if (blit_coal) {
                    blit_untracked = 1;
                }
                ce4_stages_dirty |= MTLStageBlit;
                break;
            }
            case K_COPY_TEXTURE: {
                if (profile_cpu) atomic_fetch_add(&cmd_copytex, 1);
                if (len != 16) { ok = 0; break; }
                FP_COUNT(o[9] | 4);
                gt_pre[2]++;
                __unsafe_unretained id<MTLTexture> st = OBJ(o[0]), dt = OBJ(o[9]);
                M4_PREP_BLIT();
                if (!ok) break;
                uintptr_t sb = 0, db = 0; uint16_t sl = 0, ss = 0, dl = 0, ds = 0;
                int can_track = blit_coal && !blit_untracked
                    && m4_tex_canon(st, o[2], o[1], &sb, &sl, &ss)
                    && m4_tex_canon(dt, o[11], o[10], &db, &dl, &ds);
                if (!can_track
                    || m4_tex_has_hazard(&m4_tex_st, blit_coal, sb, sl, ss, o[3], o[4], o[5], o[6], o[7], o[8], 0)
                    || m4_tex_has_hazard(&m4_tex_st, blit_coal, db, dl, ds, o[12], o[13], o[14], o[6], o[7], o[8], 1)) {
                    if (ce4_stages_dirty & MTLStageBlit) M4_BLIT_BARRIER();
                }
                [ce4 copyFromTexture:st sourceSlice:(NSUInteger)o[1] sourceLevel:(NSUInteger)o[2]
                        sourceOrigin:MTLOriginMake((NSUInteger)o[3], (NSUInteger)o[4], (NSUInteger)o[5])
                          sourceSize:MTLSizeMake((NSUInteger)o[6], (NSUInteger)o[7], (NSUInteger)o[8])
                           toTexture:dt destinationSlice:(NSUInteger)o[10] destinationLevel:(NSUInteger)o[11]
                   destinationOrigin:MTLOriginMake((NSUInteger)o[12], (NSUInteger)o[13], (NSUInteger)o[14])];
                if (can_track) {
                    if (!m4_tex_record(&m4_tex_st, blit_coal, sb, sl, ss, o[3], o[4], o[5], o[6], o[7], o[8], 0)
                        || !m4_tex_record(&m4_tex_st, blit_coal, db, dl, ds, o[12], o[13], o[14], o[6], o[7], o[8], 1))
                        blit_untracked = 1;
                } else if (blit_coal) {
                    blit_untracked = 1;
                }
                ce4_stages_dirty |= MTLStageBlit;
                break;
            }
            case K_INDIRECT: {
                if (len != 17) { ok = 0; break; }
                if (o[0] != 2 && fg_pass_desc) {
                    fg_draw_writes |= fg_pipe_writes | (fg_pipe_rev_z >= 0 ? FG_DEPTH_WRITE : 0u);
                    if (fg_pipe_rev_z >= 0) fg_draw_rev_z = fg_pipe_rev_z;
                }
                FP_COUNT(o[0] == 2 ? o[8] : fp_rp);
                u64 k = indirect_seen++, records = o[4];
                if (!records) break;
                u64 off = ~0ull;
                if (o[0] == 2) {
                    M4_GT_OWN(o[8]);
                    M4_PREP_DISPATCH();
                    if (!ok) break;
                    int direct = direct_dispatch(o, direct_ind_c);
                    u64 ind_addr = 0;
                    if (direct) {
                        __unsafe_unretained id<MTLBuffer> ind_buf = OBJ(o[1]);
                        ind_addr = ind_buf ? (ind_buf.gpuAddress + o[2]) : o[1];
                        enum indirect_fence reason = indirect_fence_for(direct_ind_c, ind_c_saw_barrier,
                            cur_cpipe && cur_cpipe != o[8], previous_indirect_buffer, ind_addr);
                        if (compute_wrote_since_enc && reason != IND_NONE) {
                            M4_END_CE4();
                            M4_PREP_DISPATCH();
                            if (!ok) break;
                            if (profile_cpu) {
                                atomic_fetch_add(&ind_direct_splits, 1);
                                if (reason == IND_SWITCH) atomic_fetch_add(&ind_switch_splits, 1);
                            }
                        }
                        off = 0;
                    } else if (clamped_at && clamped_at[k]) {
                        off = clamped_at[k];
                    } else if (scratch && clamped_at) {
                        u64 n_jobs = 0;
                        for (u64 si = at, sk = k; si < a->words;) {
                            u64 sh = w[si], sl = (sh >> 16) & 0xffff, skind = sh & 0xffff;
                            if (sl == 0) break;
                            if (skind == K_INDIRECT && sl == 17 && w[si + 1] == 2) {
                                int sdirect = direct_dispatch(w + si + 1, direct_ind_c);
                                if (!clamped_at[sk] && w[si + 5] && w[si + 2] && !sdirect) n_jobs++;
                                sk++;
                            } else if (skind != K_DISPATCH) {
                                break;
                            }
                            si += sl;
                        }
                        if (n_jobs > 0) {
                            u64 jobs_off = scratch_used;
                            scratch_used += n_jobs * sizeof(struct clamp_job);
                            struct clamp_job *jobs = (struct clamp_job *)((uint8_t *)scratch.contents + jobs_off);
                            u64 ji = 0;
                            for (u64 si = at, sk = k; si < a->words && ji < n_jobs;) {
                                u64 sh = w[si], sl = (sh >> 16) & 0xffff, skind = sh & 0xffff;
                                if (sl == 0) break;
                                if (skind == K_INDIRECT && sl == 17 && w[si + 1] == 2) {
                                    const u64 *co = w + si + 1;
                                    int sdirect = direct_dispatch(co, direct_ind_c);
                                    if (!clamped_at[sk] && co[4] && co[1] && !sdirect) {
                                        u64 out_off = scratch_used;
                                        scratch_used += (co[4] * 20 + 15) & ~15ull;
                                        __unsafe_unretained id<MTLBuffer> inb = OBJ(co[1]);
                                        __unsafe_unretained id<MTLBuffer> cntb = co[5] ? OBJ(co[5]) : nil;
                                        jobs[ji++] = (struct clamp_job){
                                            .in_gpu = inb.gpuAddress + co[2],
                                            .count_gpu = cntb ? (cntb.gpuAddress + co[6]) : 0,
                                            .out_off = (uint32_t)out_off,
                                            .kind = 2,
                                            .stride = (uint32_t)co[3],
                                            .records = (uint32_t)co[4],
                                            .counted = co[5] != 0,
                                            .widest = (uint32_t)co[7],
                                            .vertices = 0,
                                            ._pad = 0,
                                        };
                                        clamped_at[sk] = out_off;
                                    }
                                    sk++;
                                } else if (skind != K_DISPATCH) {
                                    break;
                                }
                                si += sl;
                            }
                            if (compute_dirty) {
                                [ce4 barrierAfterEncoderStages:MTLStageDispatch
                                           beforeEncoderStages:MTLStageDispatch
                                             visibilityOptions:MTL4VisibilityOptionDevice | alias_vis];
                                compute_dirty = 0;
                            }
                            mtl4_dispatch_clamp_batch(ce4, at_c, scratch, jobs_off, ji);
                            if (profile_cpu) atomic_fetch_add(&ind_clamp_batches, 1);
                            // End and restart compute encoder so the indirect command processor
                            // sees clamped arguments written to `scratch`.
                            M4_END_CE4();
                            M4_PREP_DISPATCH();
                            if (!ok) break;
                        }
                        off = clamped_at[k] ? clamped_at[k] : ~0ull;
                    }
                    if (off == ~0ull) break;
                    if (profile_cpu) atomic_fetch_add(direct ? &ind_direct : &ind_clamped, 1);
                    if (rt_split > 0 && ++rt_ind_count > rt_split) {
                        M4_END_CE4();
                        M4_PREP_DISPATCH();
                        if (!ok) break;
                        rt_ind_count = 1;
                    }
                    if (gt_cur) {
                        if (gt_cur->calls == 0) {
                            gt_cur->pipe = o[8]; gt_cur->pipes = 1; gt_cur->last_pipe = o[8];
                            gt_cur->tx = (uint32_t)o[13]; gt_cur->ty = (uint32_t)o[14]; gt_cur->tz = (uint32_t)o[15];
                        } else if (gt_cur->last_pipe != o[8]) {
                            gt_cur->pipes++; gt_cur->last_pipe = o[8];
                        }
                        gt_cur->calls += (uint32_t)records;
                    }
                    if (compute_dirty && (serial_compute == 1 || (serial_compute == 2 && cur_cpipe && cur_cpipe != o[8]))) {
                        [ce4 barrierAfterEncoderStages:MTLStageDispatch
                                   beforeEncoderStages:MTLStageDispatch
                                     visibilityOptions:MTL4VisibilityOptionDevice];
                        if (profile_cpu && serial_compute == 2) atomic_fetch_add(&bar_auto, 1);
                        compute_dirty = 0;
                    }
                    if (cur_cpipe != o[8]) {
                        [ce4 setComputePipelineState:OBJ(o[8])];
                        cur_cpipe = o[8];
                    }
                    if (o[9] && cur_ch0 != o[9]) {
                        [at_c setAddress:((id<MTLBuffer>)OBJ(o[9])).gpuAddress atIndex:0];
                        cur_ch0 = o[9];
                    }
                    if (o[10] && cur_ch1 != o[10]) {
                        [at_c setAddress:((id<MTLBuffer>)OBJ(o[10])).gpuAddress atIndex:1];
                        cur_ch1 = o[10];
                    }
                    const void *ibytes = (const void *)(uintptr_t)o[11];
                    if (!reuse_args || !cur_ctlab || !same_args(compute_args, ibytes, o[12], 1024)) {
                        uint64_t addr = M4_TLAB(ibytes, o[12]);
                        [at_c setAddress:addr atIndex:2];
                        if (reuse_args && o[12] <= 1024 && addr >= tlab_gpu && addr < tlab_gpu + tlab_cap) {
                            compute_args = (struct bound_args){ tlab_ptr + (addr - tlab_gpu), o[12] };
                            cur_ctlab = 1;
                        } else {
                            cur_ctlab = 0;
                        }
                    }
                    MTLSize tg = MTLSizeMake((NSUInteger)o[13], (NSUInteger)o[14], (NSUInteger)o[15]);
                    if (direct) {
                        uint64_t iaddr = ((id<MTLBuffer>)OBJ(o[1])).gpuAddress + o[2];
                        [ce4 dispatchThreadgroupsWithIndirectBuffer:iaddr threadsPerThreadgroup:tg];
                    } else {
                        uint64_t sgpu = scratch.gpuAddress;
                        for (u64 r = 0; r < records; r++) {
                            [ce4 dispatchThreadgroupsWithIndirectBuffer:(sgpu + off + 20 * r)
                                                  threadsPerThreadgroup:tg];
                        }
                    }
                    ce4_stages_dirty |= MTLStageDispatch;
                    compute_dirty = 1;
                    previous_indirect_buffer = direct ? ind_addr : 0;
                    compute_wrote_since_enc = 1;
                    break;
                }
                // Render indirect draws (kinds 0, 1, 3, 4, 5).
                if (!r4) { ok = 0; break; }
                off = clamped_at ? clamped_at[k] : 0;
                if (!off || off == ~0ull) break;
                render_dirty = 1;
                r_draws += records;
                uint64_t sgpu = scratch.gpuAddress;
                if (o[0] == 4 || o[0] == 5) {
                    uint32_t vertices = (uint32_t)o[8], prims = (uint32_t)o[9];
                    if (!vertices || !prims) break;
                    struct draw_info info = {
                        .index_type = (uint16_t)(o[0] == 5 ? o[11] : 0), .topology = 3,
                        .primitives_per_mesh_group = (uint16_t)prims, .object_group_vertices = (uint16_t)vertices,
                        .mesh_group_primitives = (uint16_t)prims, .geometry_instances = (uint16_t)(o[10] ? o[10] : 1),
                        .index_buffer = o[0] == 5 ? o[12] : 0,
                    };
                    if (!at_r_bound[2]) { [r4 setArgumentTable:at_r2 atStages:MTLRenderStageMesh]; at_r_bound[2] = 1; }
                    if (!at_r_bound[3]) { [r4 setArgumentTable:at_r3 atStages:MTLRenderStageObject]; at_r_bound[3] = 1; }
                    if (!reuse_args || !has_info || memcmp(&last_info, &info, sizeof(info))) {
                        uint64_t ia = M4_TLAB(&info, sizeof(info));
                        [at_r3 setAddress:ia atIndex:5];
                        [at_r2 setAddress:ia atIndex:5];
                        last_info = info;
                        has_info = true;
                    }
                    for (u64 r = 0; r < records; r++) {
                        u64 rec = off + 32 * r;
                        [at_r3 setAddress:sgpu + rec atIndex:4];
                        M4_MESH_DIRTY_WAR(1);
                        [r4 drawMeshThreadgroupsWithIndirectBuffer:(sgpu + rec + 20)
                                       threadsPerObjectThreadgroup:MTLSizeMake(vertices, 1, 1)
                                         threadsPerMeshThreadgroup:MTLSizeMake(prims, 1, 1)];
                    }
                    break;
                }
                for (u64 r = 0; r < records; r++) {
                    u64 rec = off + 20 * r;
                    if (o[0] == 0 || (o[0] == 1 && rect_expanded_next)) {
                        [r4 drawPrimitives:(MTLPrimitiveType)o[8] indirectBuffer:(sgpu + rec)];
                    } else if (o[0] == 1) {
                        __unsafe_unretained id<MTLBuffer> ib = OBJ(o[10]);
                        int is_u32 = o[9] != 0;
                        u64 ib_align = is_u32 ? 3ull : 1ull;
                        u64 ib_len = (ib && o[11] < ib.length) ? ((ib.length - o[11]) & ~ib_align) : 0;
                        if (ib_len) {
                            [r4 drawIndexedPrimitives:(MTLPrimitiveType)o[8]
                                            indexType:is_u32 ? MTLIndexTypeUInt32 : MTLIndexTypeUInt16
                                          indexBuffer:(ib.gpuAddress + o[11])
                                    indexBufferLength:(NSUInteger)ib_len
                                       indirectBuffer:(sgpu + rec)];
                        }
                    } else {
                        M4_MESH_DIRTY_WAR(0);
                        [r4 drawMeshThreadgroupsWithIndirectBuffer:(sgpu + rec)
                                       threadsPerObjectThreadgroup:MTLSizeMake(1, 1, 1)
                                         threadsPerMeshThreadgroup:MTLSizeMake((NSUInteger)o[8], (NSUInteger)o[9], (NSUInteger)o[10])];
                    }
                }
                rect_expanded_next = 0;
                break;
            }
            case K_PASS: {
                if (len != 53) { ok = 0; break; }
                if (profile_cpu) {
                    atomic_fetch_add(&bp_passes, 1);
                    if (prev_begin && adj) {
                        atomic_fetch_add(&bp_pairs, 1);
                        if (prev_begin[0] == o[0] && prev_begin[40] == o[40]) atomic_fetch_add(&bp_same, 1);
                    }
                }
                // Optional FG single-plane UI split / projection composite snapshot (before pass writes composite).
                if (fg_ui_split_enabled && mfx_fg_enabled
                    && (atomic_load_explicit(&fg_snap_valid, memory_order_acquire)
                        || atomic_load_explicit(&fg_pass_ready, memory_order_acquire))) {
                    u64 cph = fg_composite_pipeline(o, w, at + len, a->words);
                    if (cph && objc_getAssociatedObject(OBJ(cph), &fg_composite_tag) && o[0]) {
                        __unsafe_unretained id<MTLTexture> t = OBJ(o[0]);
                        if (t && t.width && t.height) {
                            if (!cb_retain) cb_retain = [NSMutableArray new];
                            id<MTLTexture> cur_c = mfx_ensure_private_tex(
                                &fg_curr_color, &fg_curr_w, &fg_curr_h, &fg_curr_fmt, &fg_curr_usage,
                                t.width, t.height, t.pixelFormat,
                                MTLTextureUsageShaderRead | fg_ui_color_extra_usage, cb_retain);
                            if (cur_c) {
                                M4_PREP_BLIT();
                                if (ok) {
                                    if (ce4_stages_dirty & MTLStageBlit) M4_BLIT_BARRIER();
                                    [ce4 copyFromTexture:t sourceSlice:0 sourceLevel:0
                                            sourceOrigin:MTLOriginMake(0, 0, 0)
                                              sourceSize:MTLSizeMake(t.width, t.height, 1)
                                               toTexture:cur_c destinationSlice:0 destinationLevel:0
                                       destinationOrigin:MTLOriginMake(0, 0, 0)];
                                    ce4_stages_dirty |= MTLStageBlit;
                                    [cb_retain addObject:cur_c];
                                    fg_composite_target = t;
                                }
                            }
                        }
                    }
                }
                M4_END_R4();
                // Pre-overwrite render-pass depth/MV snapshot for opt-in FG pass capture.
                {
                    struct fg_pass_targets *ow_slot = NULL;
                    if (fg_pass_will_overwrite(o, &ow_slot) && ow_slot) {
                        id<MTLComputePipelineState> spso = mfx_fg_snap_pipeline(0);
                        NSUInteger sw = ow_slot->width, sh = ow_slot->height;
                        if (spso && sw >= 64 && sh >= 64) {
                            if (!cb_retain) cb_retain = [NSMutableArray new];
                            id<MTLTexture> snap_d = mfx_ensure_private_tex(
                                &fg_depth_r32f, &fg_depth_w, &fg_depth_h, &fg_depth_fmt, &fg_depth_usage,
                                sw, sh, MTLPixelFormatR32Float,
                                MTLTextureUsageShaderRead | MTLTextureUsageShaderWrite, cb_retain);
                            id<MTLTexture> snap_m = mfx_ensure_private_tex(
                                &fg_motion_snap, &fg_mv_w, &fg_mv_h, &fg_mv_fmt, &fg_mv_usage,
                                sw, sh, ow_slot->motion.pixelFormat,
                                MTLTextureUsageShaderRead | MTLTextureUsageShaderWrite, cb_retain);
                            if (snap_d && snap_m) {
                                int ov = fg_pass_reverse_z_override();
                                int rev = (ov >= 0) ? ov : (ow_slot->depth_reversed == 1 ? 1 : 0);
                                float smv_sx = fg_mv_scale_custom ? fg_mv_sx : 1.0f;
                                float smv_sy = fg_mv_scale_custom ? fg_mv_sy : 1.0f;
                                struct fg_snap_args sa = {
                                    (uint32_t)sw, (uint32_t)sh, smv_sx, smv_sy,
                                    (uint32_t)(rev ? 1u : 0u), fg_clean() ? 1u : 0u,
                                };
                                M4_PREP_DISPATCH();
                                if (ok) {
                                    if (compute_dirty) {
                                        [ce4 barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageDispatch
                                                     visibilityOptions:MTL4VisibilityOptionDevice];
                                    }
                                    [ce4 setComputePipelineState:spso];
                                    M4_RESET_C();
                                    [at_c setTexture:ow_slot->depth.gpuResourceID atIndex:0];
                                    [at_c setTexture:ow_slot->motion.gpuResourceID atIndex:1];
                                    [at_c setTexture:snap_d.gpuResourceID atIndex:2];
                                    [at_c setTexture:snap_m.gpuResourceID atIndex:3];
                                    [at_c setAddress:M4_TLAB(&sa, sizeof(sa)) atIndex:0];
                                    [ce4 dispatchThreadgroups:MTLSizeMake((sw + 15) / 16, (sh + 15) / 16, 1)
                                        threadsPerThreadgroup:MTLSizeMake(16, 16, 1)];
                                    ce4_stages_dirty |= MTLStageDispatch;
                                    compute_dirty = 1;
                                    if (fg_project_enabled && !fg_project_failed && fg_risk_pso) {
                                        [ce4 barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageDispatch
                                                     visibilityOptions:MTL4VisibilityOptionDevice];
                                        id<MTLBuffer> rbuf = [device newBufferWithLength:sizeof(uint32_t)
                                                                                 options:MTLResourceStorageModeShared | MTLResourceHazardTrackingModeUntracked];
                                        if (rbuf) {
                                            make_resident(rbuf);
                                            [cb_retain addObject:rbuf];
                                            if (!unres_list) unres_list = [NSMutableArray new];
                                            [unres_list addObject:rbuf];
                                            float rscale[2] = { sa.mv_sx, sa.mv_sy };
                                            [ce4 setComputePipelineState:fg_risk_pso];
                                            M4_RESET_C();
                                            [at_c setTexture:snap_m.gpuResourceID atIndex:0];
                                            [at_c setAddress:M4_TLAB(rscale, sizeof(rscale)) atIndex:0];
                                            [at_c setAddress:rbuf.gpuAddress atIndex:1];
                                            [ce4 dispatchThreadgroups:MTLSizeMake(1, 1, 1)
                                                threadsPerThreadgroup:MTLSizeMake(128, 1, 1)];
                                            if (!cb_post_done) cb_post_done = [NSMutableArray new];
                                            [cb_post_done addObject:[^(int ok_done) {
                                                fg_motion_result(!ok_done || *(const uint32_t *)rbuf.contents != 0);
                                            } copy]];
                                        } else {
                                            fg_motion_result(YES);
                                        }
                                    }
                                    [cb_retain addObject:ow_slot->depth];
                                    [cb_retain addObject:ow_slot->motion];
                                    fg_pass_populate_snap_meta(ow_slot, rev);
                                    atomic_store_explicit(&fg_snap_valid, 1, memory_order_release);
                                    fg_pass_log_once("m4-pre-overwrite", ow_slot->depth, ow_slot->motion, rev, smv_sx, smv_sy);
                                }
                            }
                        }
                    }
                }
                // Pre-pass batched indirect draw clamping & rectangle expansion.
                // When WINMAC_MTL4_HOIST_DRAW_CLAMPS=1 (default), hoist indirect draw clamps
                // across consecutive render passes with no intervening buffer writers so back-to-back
                // render passes stay TBDR-pipelined without compute encoder interruptions.
                if (has_indirect_draws && clamped_at && scratch) {
                    static int hoist_draws = -1;
                    if (hoist_draws < 0) {
                        const char *e = getenv("WINMAC_MTL4_HOIST_DRAW_CLAMPS");
                        hoist_draws = (!e || strcmp(e, "0") != 0) ? 1 : 0;
                    }
                    // Scan current pass first; only hoist into subsequent passes if this pass has
                    // unclamped indirect draws or ce4 is already open.
                    u64 pass0_jobs = 0;
                    for (u64 i = at + len, k = indirect_seen; i < a->words;) {
                        u64 h = w[i], l = (h >> 16) & 0xffff, kk = h & 0xffff;
                        if (l == 0 || kk == K_END_PASS || kk == K_PASS) break;
                        if (kk == K_INDIRECT && l == 17) {
                            if (w[i + 1] != 2 && !clamped_at[k] && w[i + 5] && w[i + 2]) pass0_jobs++;
                            k++;
                        }
                        i += l;
                    }
                    u64 n_jobs = 0, scan_end = at + len;
                    if (pass0_jobs > 0 || (hoist_draws && ce4 != nil)) {
                        int in_first = 1, first_saw_barrier = 0;
                        for (u64 i = at + len, k = indirect_seen; i < a->words;) {
                            u64 h = w[i], l = (h >> 16) & 0xffff, kk = h & 0xffff;
                            if (l == 0 || l > a->words - i) break;
                            if (in_first) {
                                if (kk == K_END_PASS || kk == K_PASS) {
                                    if (!hoist_draws || first_saw_barrier) { scan_end = i; break; }
                                    in_first = 0;
                                    if (kk == K_END_PASS) { i += l; scan_end = i; continue; }
                                } else if (kk == K_BARRIER) {
                                    u64 bf = (l == 2) ? w[i + 1] : (0x0fULL | (0x0fULL << 4) | (1ULL << 8));
                                    if ((bf & 8ULL) && (bf & (16ULL | 128ULL)) && (bf & (1ULL << 8)))
                                        first_saw_barrier = 1;
                                }
                            } else {
                                if (kk == K_DISPATCH || kk == K_COPY || kk == K_FILL || kk == K_UPLOAD
                                    || kk == K_DOWNLOAD || kk == K_COPY_TEXTURE || kk == K_CLEAR_UAV
                                    || kk == K_BUILD_BOTTOM || kk == K_BUILD_TOP || kk == K_RT_VIEW
                                    || kk == K_RT_COPY || kk == K_RT_SIZE || kk == K_RT_DECODE
                                    || kk == K_RT_POSITIONS || kk == K_SYNC_DEPTH || kk == K_AMBIENT
                                    || kk == K_TEMPORAL_UPSCALE || kk == K_SPATIAL_UPSCALE
                                    || kk == K_EXPAND_RECTS_INDIRECT || kk == K_DRAIN || kk == K_RESOLVE
                                    || kk == K_CLEAR_RECT || kk == K_WIRE_RESOLVE || kk == K_RAIN_RESOLVE) {
                                    break;
                                }
                                if (kk == K_BARRIER) {
                                    u64 bf = (l == 2) ? w[i + 1] : (0x0fULL | (0x0fULL << 4) | (1ULL << 8));
                                    if ((bf & 8ULL) && (bf & (16ULL | 128ULL)) && (bf & (1ULL << 8))) break;
                                }
                            }
                            if (kk == K_INDIRECT && l == 17) {
                                if (w[i + 1] == 2) {
                                    if (!in_first) break;
                                } else if (!clamped_at[k] && w[i + 5] && w[i + 2]) {
                                    n_jobs++;
                                }
                                k++;
                            }
                            i += l;
                            scan_end = i;
                        }
                    }
                    if (n_jobs > 0) {
                        u64 jobs_off = scratch_used;
                        scratch_used += n_jobs * sizeof(struct clamp_job);
                        struct clamp_job *jobs = (struct clamp_job *)((uint8_t *)scratch.contents + jobs_off);
                        u64 ji = 0;
                        for (u64 i = at + len, k = indirect_seen; i < scan_end && ji < n_jobs;) {
                            u64 h = w[i], l = (h >> 16) & 0xffff, kk = h & 0xffff;
                            if (l == 0) break;
                            if (kk == K_INDIRECT && l == 17) {
                                const u64 *c = w + i + 1;
                                if (c[0] != 2 && !clamped_at[k] && c[4] && c[1]) {
                                    u64 rec_bytes = c[0] >= 4 ? 32 : 20;
                                    u64 out_off = scratch_used;
                                    scratch_used += (c[4] * rec_bytes + 15) & ~15ull;
                                    __unsafe_unretained id<MTLBuffer> inb = OBJ(c[1]);
                                    __unsafe_unretained id<MTLBuffer> cntb = c[5] ? OBJ(c[5]) : nil;
                                    jobs[ji++] = (struct clamp_job){
                                        .in_gpu = inb.gpuAddress + c[2],
                                        .count_gpu = cntb ? (cntb.gpuAddress + c[6]) : 0,
                                        .out_off = (uint32_t)out_off,
                                        .kind = (uint32_t)c[0],
                                        .stride = (uint32_t)c[3],
                                        .records = (uint32_t)c[4],
                                        .counted = c[5] != 0,
                                        .widest = (uint32_t)c[7],
                                        .vertices = (uint32_t)(c[0] >= 4 ? c[8] : 0),
                                        ._pad = 0,
                                    };
                                    clamped_at[k] = out_off;
                                }
                                k++;
                            }
                            i += l;
                        }
                        M4_PREP_DISPATCH();
                        if (!ok) break;
                        if (compute_dirty) {
                            [ce4 barrierAfterEncoderStages:MTLStageDispatch
                                       beforeEncoderStages:MTLStageDispatch
                                         visibilityOptions:MTL4VisibilityOptionDevice | alias_vis];
                            compute_dirty = 0;
                        }
                        mtl4_dispatch_clamp_batch(ce4, at_c, scratch, jobs_off, ji);
                        ce4_stages_dirty |= MTLStageDispatch;
                        M4_RESET_C();
                    }
                    if (rect_scratch && rect_offs) {
                        u64 n_rects_pass = 0;
                        for (u64 i = at + len; i < a->words;) {
                            u64 h = w[i], l = (h >> 16) & 0xffff;
                            if (l == 0 || (h & 0xffff) == K_END_PASS || (h & 0xffff) == K_PASS) break;
                            if ((h & 0xffff) == K_EXPAND_RECTS_INDIRECT && l >= 9) n_rects_pass++;
                            i += l;
                        }
                        if (n_rects_pass > 0) {
                            id<MTLComputePipelineState> ep = expand_rects_pipeline(0);
                            id<MTLComputePipelineState> rp = expand_rects_pipeline(1);
                            M4_PREP_DISPATCH();
                            if (!ok) break;
                            [ce4 barrierAfterEncoderStages:MTLStageDispatch
                                       beforeEncoderStages:MTLStageDispatch
                                         visibilityOptions:MTL4VisibilityOptionDevice | alias_vis];
                            for (u64 i = at + len, k = indirect_seen; i < a->words;) {
                                u64 h = w[i], l = (h >> 16) & 0xffff;
                                if (l == 0 || (h & 0xffff) == K_END_PASS || (h & 0xffff) == K_PASS) break;
                                if ((h & 0xffff) == K_EXPAND_RECTS_INDIRECT && l >= 9) {
                                    u64 group_start = i, group_end = i, min_max_rects = ~0ull;
                                    uint32_t group_indexed = 0;
                                    while (group_end < a->words) {
                                        u64 gh = w[group_end], gl = (gh >> 16) & 0xffff;
                                        if (gl == 0 || (gh & 0xffff) != K_EXPAND_RECTS_INDIRECT || gl < 9) break;
                                        if (w[group_end + 5] < min_max_rects) min_max_rects = w[group_end + 5];
                                        if ((w[group_end + 1] >> 33) & 1u) group_indexed = 1;
                                        group_end += gl;
                                    }
                                    u64 args_off = (k < indirect) ? clamped_at[k] : 0;
                                    for (u64 gi = group_start; gi < group_end;) {
                                        u64 gl = (w[gi] >> 16) & 0xffff;
                                        const u64 *ro = w + gi + 1;
                                        u64 stride = ro[3] & 0xffffffffu, src_verts = ro[3] >> 32;
                                        u64 max_rects = ro[4], elen = ro[5];
                                        uint32_t is_idx = (uint32_t)((ro[0] >> 33) & 1u);
                                        uint32_t wide_idx = (uint32_t)((ro[0] >> 32) & 1u);
                                        if (elen > 16) elen = 16;
                                        u64 out_b = (max_rects * 6ull * stride + 15) & ~15ull;
                                        u64 out_off = rect_scratch_used;
                                        rect_scratch_used += out_b;
                                        if (rect_prepped < rect_expands) rect_offs[rect_prepped++] = out_off;
                                        if (ep && args_off && ro[1] && (!is_idx || ro[6]) && max_rects > 0 && stride > 0) {
                                            struct rect_expand_params prm = {0};
                                            prm.stride = (uint32_t)stride;
                                            prm.max_rects = (uint32_t)max_rects;
                                            prm.elems_len = (uint32_t)elen;
                                            prm.indexed = is_idx ? (wide_idx ? 2u : 1u) : 0u;
                                            prm.src_verts = (uint32_t)src_verts;
                                            for (u64 ei = 0; ei < elen; ei++) {
                                                u64 ew = ro[8 + ei];
                                                prm.elem_off[ei] = (uint32_t)(ew & 0xffffffffu);
                                                prm.elem_kind[ei] = (uint32_t)((ew >> 32) & 0xffu);
                                                prm.elem_n[ei] = (uint32_t)((ew >> 40) & 0xffu);
                                            }
                                            [ce4 setComputePipelineState:ep];
                                            [at_c setAddress:scratch.gpuAddress + args_off atIndex:0];
                                            [at_c setAddress:((id<MTLBuffer>)OBJ(ro[1])).gpuAddress + ro[2] atIndex:1];
                                            [at_c setAddress:rect_scratch.gpuAddress + out_off atIndex:2];
                                            [at_c setAddress:M4_TLAB(&prm, sizeof(prm)) atIndex:3];
                                            [at_c setAddress:(is_idx ? (((id<MTLBuffer>)OBJ(ro[6])).gpuAddress + ro[7]) : scratch.gpuAddress) atIndex:4];
                                            [ce4 dispatchThreadgroups:MTLSizeMake((NSUInteger)((max_rects + 63) / 64), 1, 1)
                                                threadsPerThreadgroup:MTLSizeMake(64, 1, 1)];
                                        }
                                        gi += gl;
                                    }
                                    if (rp && args_off && min_max_rects != ~0ull) {
                                        struct rect_rewrite_params rw = { (uint32_t)min_max_rects, group_indexed };
                                        [ce4 barrierAfterEncoderStages:MTLStageDispatch
                                                   beforeEncoderStages:MTLStageDispatch
                                                     visibilityOptions:MTL4VisibilityOptionDevice];
                                        [ce4 setComputePipelineState:rp];
                                        [at_c setAddress:scratch.gpuAddress + args_off atIndex:0];
                                        [at_c setAddress:M4_TLAB(&rw, sizeof(rw)) atIndex:1];
                                        [ce4 dispatchThreadgroups:MTLSizeMake(1, 1, 1)
                                            threadsPerThreadgroup:MTLSizeMake(1, 1, 1)];
                                        [ce4 barrierAfterEncoderStages:MTLStageDispatch
                                                   beforeEncoderStages:MTLStageDispatch
                                                     visibilityOptions:MTL4VisibilityOptionDevice];
                                    }
                                    ce4_stages_dirty |= MTLStageDispatch;
                                    M4_RESET_C();
                                    i = group_end;
                                    continue;
                                }
                                if ((h & 0xffff) == K_INDIRECT && l == 17) k++;
                                i += l;
                            }
                        }
                    }
                }
                M4_END_CE4();
                BOOL will_split = mtl4_pass_has_inpass_split(w, at + len, a->words) ? YES : NO;
                MTL4RenderPassDescriptor *rpd4 = mtl4_make_render_pass_desc(o, NO, will_split);
                if (gt4_heap && gt_n < GT_MAX) {
                    [cb4 writeTimestampIntoHeap:(id<MTL4CounterHeap>)gt4_heap atIndex:(NSUInteger)(2 * gt_n)];
                    gt_cur = &gt_rec[gt_n]; memset(gt_cur, 0, sizeof(*gt_cur)); M4_GT_PRE();
                    gt_cur->kind = 1; gt_cur->w = (uint32_t)o[48]; gt_cur->h = (uint32_t)o[49];
                } else {
                    gt_cur = NULL;
                }
                r4 = [cb4 renderCommandEncoderWithDescriptor:rpd4];
                if (!r4) { ok = 0; break; }
                M4_RESET_R();
                [r4 waitForFence:mtl4_fence beforeEncoderStages:M4_ALL_RENDER];
                if (tbdr_pipe && mtl4_last_was_render && mtl4_rfence_armed && !render_bar_pending) {
                    // TBDR fragment-only wait on prior render pass; vertex/mesh/object still wait on mtl4_fence.
                    [r4 waitForFence:mtl4_rfence beforeEncoderStages:MTLStageFragment];
                    pass_waited_all_render = 0;
                } else {
                    if (mtl4_rfence_armed) [r4 waitForFence:mtl4_rfence beforeEncoderStages:M4_ALL_RENDER];
                    pass_waited_all_render = 1;
                }
                render_bar_pending = 0;
                if (mtl4_need_queue_bar || atomic_exchange(&mtl4_post_fault_bar, 0)) {
                    [r4 barrierAfterQueueStages:MTLStageAll beforeStages:M4_ALL_RENDER
                              visibilityOptions:MTL4VisibilityOptionDevice | MTL4VisibilityOptionResourceAlias];
                    mtl4_need_queue_bar = 0;
                    mtl4_alias_due = 0; mtl4_alias_due_pass = 0;
                }
                if (alias_vis && (mtl4_alias_due || mtl4_alias_due_pass)) {
                    [r4 barrierAfterQueueStages:M4_CE_ALL3 | (mtl4_alias_due_pass ? M4_ALL_RENDER : 0) beforeStages:M4_ALL_RENDER
                              visibilityOptions:MTL4VisibilityOptionDevice | alias_vis];
                    mtl4_alias_due = 0; mtl4_alias_due_pass = 0;
                }
                [r4 setArgumentTable:at_r0 atStages:MTLRenderStageVertex];
                [r4 setArgumentTable:at_r1 atStages:MTLRenderStageFragment];
                at_r_bound[0] = 1; at_r_bound[1] = 1;
                pass_w = o[48];
                pass_h = o[49];
                cur_begin = o;
                r_draws = 0;
                if (fg_pass_capture_enabled() && !fg_temporal_seen) {
                    fg_pass_desc = will_split ? mtl4_make_render_pass_desc(o, NO, NO) : rpd4;
                    fg_pass_w = (NSUInteger)o[48];
                    fg_pass_h = (NSUInteger)o[49];
                    fg_pass_arr = o[51] > 1 ? (NSUInteger)o[51] : 1;
                    fg_draw_writes = 0;
                    fg_draw_rev_z = -1;
                }
                break;
            }
            case K_END_PASS:
                if (cur_begin) { prev_begin = cur_begin; adj = 1; }
                M4_END_R4();
                if (len > 1 && o[0]) mtl4_alias_due_render = mtl4_alias_due_pass = 1;
                break;
            case K_RENDER_PIPELINE:
                if (len != 3 || !r4) { ok = 0; break; }
                if (cur_trail) mtl4_trail_add_pipe(cur_trail, o[0]);
                fp_rp = o[0];
                if (cur_rpipe != o[0]) { [r4 setRenderPipelineState:OBJ(o[0])]; cur_rpipe = o[0]; }
                if (cur_rdstate != o[1]) {
                    [r4 setDepthStencilState:o[1] ? OBJ(o[1]) : default_depth];
                    cur_rdstate = o[1];
                }
                if (fg_pass_desc) {
                    NSNumber *cw = objc_getAssociatedObject(OBJ(o[0]), &fg_color_writes_key);
                    fg_pipe_writes = cw ? cw.unsignedIntValue : 0u;
                    NSNumber *dc = o[1] ? objc_getAssociatedObject(OBJ(o[1]), &fg_depth_compare_key) : nil;
                    fg_pipe_rev_z = dc ? fg_pass_reverse_for_compare(dc.unsignedIntegerValue) : -1;
                }
                break;
            case K_RASTER:
                if (len != 8 || !r4) { ok = 0; break; }
                if (!cur_has_raster || memcmp(cur_raster, o, sizeof(cur_raster)) != 0) {
                    memcpy(cur_raster, o, sizeof(cur_raster));
                    cur_has_raster = 1;
                    [r4 setCullMode:(MTLCullMode)o[0]];
                    [r4 setFrontFacingWinding:(MTLWinding)o[1]];
                    [r4 setTriangleFillMode:(MTLTriangleFillMode)o[2]];
                    [r4 setDepthBias:as_float(o[3]) slopeScale:as_float(o[4]) clamp:as_float(o[5])];
                    [r4 setDepthClipMode:(MTLDepthClipMode)o[6]];
                }
                break;
            case K_VIEWPORTS: {
                if (len < 2 || !r4 || len != 2 + 3 * o[0] || o[0] > 16) { ok = 0; break; }
                for (u64 i = 0; i < o[0]; i++) {
                    const u64 *x = o + 1 + 3 * i;
                    cur_vps[i] = (MTLViewport){
                        as_float(x[0]), as_float(x[0] >> 32),
                        as_float(x[1]), as_float(x[1] >> 32),
                        as_float(x[2]), as_float(x[2] >> 32),
                    };
                }
                cur_vp_n = o[0];
                [r4 setViewports:cur_vps count:(NSUInteger)o[0]];
                break;
            }
            case K_SCISSORS: {
                if (len < 2 || !r4 || len != 2 + 2 * o[0] || o[0] > 16) { ok = 0; break; }
                for (u64 i = 0; i < o[0]; i++) {
                    const u64 *x = o + 1 + 2 * i;
                    NSUInteger sx = (NSUInteger)(x[0] & 0xffffffff), sy = (NSUInteger)(x[0] >> 32);
                    NSUInteger sw = (NSUInteger)(x[1] & 0xffffffff), sh = (NSUInteger)(x[1] >> 32);
                    if (pass_w && sx > pass_w) sx = (NSUInteger)pass_w;
                    if (pass_h && sy > pass_h) sy = (NSUInteger)pass_h;
                    if (pass_w && sx + sw > pass_w) sw = (NSUInteger)pass_w - sx;
                    if (pass_h && sy + sh > pass_h) sh = (NSUInteger)pass_h - sy;
                    cur_scs[i] = (MTLScissorRect){ sx, sy, sw, sh };
                }
                cur_sc_n = o[0];
                [r4 setScissorRects:cur_scs count:(NSUInteger)o[0]];
                break;
            }
            case K_BLEND_COLOR:
                if (len != 3 || !r4) { ok = 0; break; }
                if (!cur_has_blend || cur_blend[0] != o[0] || cur_blend[1] != o[1]) {
                    cur_blend[0] = o[0]; cur_blend[1] = o[1]; cur_has_blend = 1;
                    [r4 setBlendColorRed:as_float(o[0]) green:as_float(o[0] >> 32)
                                    blue:as_float(o[1]) alpha:as_float(o[1] >> 32)];
                }
                break;
            case K_STENCIL_REF:
                if (len != 3 || !r4) { ok = 0; break; }
                if (!cur_has_sref || cur_sref[0] != o[0] || cur_sref[1] != o[1]) {
                    cur_sref[0] = o[0]; cur_sref[1] = o[1]; cur_has_sref = 1;
                    [r4 setStencilFrontReferenceValue:(uint32_t)o[0] backReferenceValue:(uint32_t)o[1]];
                }
                break;
            case K_ARGS: {
                if (len != 6 || !r4) { ok = 0; break; }
                u64 stage = o[0];
                if (stage >= 4) { ok = 0; break; }
                const void *bytes = (const void *)(uintptr_t)o[1];
                if (reuse_args && cur_rtlab[stage]
                    && (!o[3] || cur_rh[stage][0] == o[3])
                    && (!o[4] || cur_rh[stage][1] == o[4])
                    && same_args(render_args[stage], bytes, o[2], 256)) break;
                id<MTL4ArgumentTable> tbl = (id<MTL4ArgumentTable>)mtl4_at_r[stage];
                if (!at_r_bound[stage]) {
                    static const MTLRenderStages st_map[4] = {
                        MTLRenderStageVertex, MTLRenderStageFragment,
                        MTLRenderStageMesh, MTLRenderStageObject
                    };
                    [r4 setArgumentTable:tbl atStages:st_map[stage]];
                    at_r_bound[stage] = 1;
                }
                if (o[3] && cur_rh[stage][0] != o[3]) {
                    [tbl setAddress:((id<MTLBuffer>)OBJ(o[3])).gpuAddress atIndex:0];
                    cur_rh[stage][0] = o[3];
                }
                if (o[4] && cur_rh[stage][1] != o[4]) {
                    [tbl setAddress:((id<MTLBuffer>)OBJ(o[4])).gpuAddress atIndex:1];
                    cur_rh[stage][1] = o[4];
                }
                uint64_t addr = M4_TLAB(bytes, o[2]);
                [tbl setAddress:addr atIndex:2];
                if (reuse_args && o[2] <= 256 && addr >= tlab_gpu && addr < tlab_gpu + tlab_cap) {
                    render_args[stage] = (struct bound_args){ tlab_ptr + (addr - tlab_gpu), o[2] };
                    cur_rtlab[stage] = 1;
                } else {
                    cur_rtlab[stage] = 0;
                }
                break;
            }
            case K_VERTEX_BUFFERS: {
                if (len < 2 || !r4 || len != 2 + 4 * o[0]) { ok = 0; break; }
                for (u64 i = 0; i < o[0]; i++) {
                    const u64 *b = o + 1 + 4 * i;
                    if (b[0] >= 25) continue;
                    if (reuse_args) {
                        const u64 *prev = vertex_slots[b[0]];
                        vertex_slots[b[0]] = b;
                        if (prev && prev[1] == b[1] && prev[2] == b[2] && prev[3] == b[3]) continue;
                    }
                    __unsafe_unretained id<MTLBuffer> vb = b[1] ? OBJ(b[1]) : nil;
                    [at_r0 setAddress:(vb ? (vb.gpuAddress + b[2]) : 0ull)
                      attributeStride:(NSUInteger)b[3]
                              atIndex:(NSUInteger)(6 + b[0])];
                }
                break;
            }
            case K_DRAW:
                if (len != 6 || !r4) { ok = 0; break; }
                if (fg_pass_desc) {
                    fg_draw_writes |= fg_pipe_writes | (fg_pipe_rev_z >= 0 ? FG_DEPTH_WRITE : 0u);
                    if (fg_pipe_rev_z >= 0) fg_draw_rev_z = fg_pipe_rev_z;
                }
                if (cur_trail) cur_trail->draws++;
                render_dirty = 1; r_draws++;
                FP_COUNT(fp_rp); FP_ADD(fp_rp, o[3]);
                [r4 drawPrimitives:(MTLPrimitiveType)o[0]
                       vertexStart:(NSUInteger)o[1]
                       vertexCount:(NSUInteger)o[2]
                     instanceCount:(NSUInteger)o[3]
                      baseInstance:(NSUInteger)o[4]];
                break;
            case K_DRAW_INDEXED: {
                if (len != 9 || !r4) { ok = 0; break; }
                if (fg_pass_desc) {
                    fg_draw_writes |= fg_pipe_writes | (fg_pipe_rev_z >= 0 ? FG_DEPTH_WRITE : 0u);
                    if (fg_pipe_rev_z >= 0) fg_draw_rev_z = fg_pipe_rev_z;
                }
                if (cur_trail) cur_trail->draws++;
                render_dirty = 1; r_draws++;
                FP_COUNT(fp_rp); FP_ADD(fp_rp, o[5]);
                __unsafe_unretained id<MTLBuffer> ib = OBJ(o[3]);
                int is_u32 = o[2] != 0;
                u64 ib_align = is_u32 ? 3ull : 1ull;
                u64 ib_len = (ib && o[4] < ib.length) ? ((ib.length - o[4]) & ~ib_align) : 0;
                if (ib_len) {
                    [r4 drawIndexedPrimitives:(MTLPrimitiveType)o[0]
                                   indexCount:(NSUInteger)o[1]
                                    indexType:is_u32 ? MTLIndexTypeUInt32 : MTLIndexTypeUInt16
                                  indexBuffer:(ib.gpuAddress + o[4])
                            indexBufferLength:(NSUInteger)ib_len
                                instanceCount:(NSUInteger)o[5]
                                   baseVertex:(NSInteger)o[6]
                                 baseInstance:(NSUInteger)o[7]];
                }
                break;
            }
            case K_DRAW_MESH:
                if (len != 7 || !r4) { ok = 0; break; }
                if (fg_pass_desc) {
                    fg_draw_writes |= fg_pipe_writes | (fg_pipe_rev_z >= 0 ? FG_DEPTH_WRITE : 0u);
                    if (fg_pipe_rev_z >= 0) fg_draw_rev_z = fg_pipe_rev_z;
                }
                if (cur_trail) cur_trail->draws++;
                render_dirty = 1; r_draws++;
                FP_COUNT(fp_rp); FP_ADD(fp_rp, o[0] * o[1] * o[2]);
                M4_MESH_DIRTY_WAR(0);
                [r4 drawMeshThreadgroups:MTLSizeMake((NSUInteger)o[0], (NSUInteger)o[1], (NSUInteger)o[2])
             threadsPerObjectThreadgroup:MTLSizeMake(1, 1, 1)
               threadsPerMeshThreadgroup:MTLSizeMake((NSUInteger)o[3], (NSUInteger)o[4], (NSUInteger)o[5])];
                break;
            case K_DRAW_GEOMETRY: {
                if (len != 11 || !r4) { ok = 0; break; }
                if (fg_pass_desc) {
                    fg_draw_writes |= fg_pipe_writes | (fg_pipe_rev_z >= 0 ? FG_DEPTH_WRITE : 0u);
                    if (fg_pipe_rev_z >= 0) fg_draw_rev_z = fg_pipe_rev_z;
                }
                if (cur_trail) cur_trail->draws++;
                render_dirty = 1; r_draws++;
                FP_COUNT(fp_rp); FP_ADD(fp_rp, o[3]);
                uint32_t vertices = (uint32_t)o[7], prims = (uint32_t)o[8];
                if (!vertices || !prims || !o[2] || !o[3]) break;
                uint32_t gargs[5] = {
                    (uint32_t)o[2], (uint32_t)o[3], (uint32_t)o[4],
                    (uint32_t)(o[0] ? o[5] : o[6]), (uint32_t)(o[0] ? o[6] : 0)
                };
                struct draw_info info = {
                    .index_type = (uint16_t)o[0], .topology = 3,
                    .primitives_per_mesh_group = (uint16_t)prims,
                    .object_group_vertices = (uint16_t)vertices,
                    .mesh_group_primitives = (uint16_t)prims,
                    .geometry_instances = (uint16_t)(o[9] ? o[9] : 1),
                    .index_buffer = o[1],
                };
                if (!at_r_bound[2]) { [r4 setArgumentTable:at_r2 atStages:MTLRenderStageMesh]; at_r_bound[2] = 1; }
                if (!at_r_bound[3]) { [r4 setArgumentTable:at_r3 atStages:MTLRenderStageObject]; at_r_bound[3] = 1; }
                [at_r3 setAddress:M4_TLAB(gargs, sizeof(gargs)) atIndex:4];
                if (!reuse_args || !has_info || memcmp(&last_info, &info, sizeof(info))) {
                    uint64_t ia = M4_TLAB(&info, sizeof(info));
                    [at_r3 setAddress:ia atIndex:5];
                    [at_r2 setAddress:ia atIndex:5];
                    last_info = info;
                    has_info = true;
                }
                M4_MESH_DIRTY_WAR(1);
                u64 groups_x = (o[2] + vertices - 1) / vertices;
                [r4 drawMeshThreadgroups:MTLSizeMake((NSUInteger)groups_x, (NSUInteger)o[3], 1)
             threadsPerObjectThreadgroup:MTLSizeMake(vertices, 1, 1)
               threadsPerMeshThreadgroup:MTLSizeMake(prims, 1, 1)];
                break;
            }
            case K_EXPAND_RECTS_INDIRECT: {
                if (len < 9 || !r4) { ok = 0; break; }
                if (rect_scratch && rect_offs && rect_seen < rect_expands) {
                    u64 rslot = o[0] & 0xffffffffu;
                    if (rslot < 25) {
                        vertex_slots[rslot] = NULL;
                        u64 stride = o[3] & 0xffffffffu;
                        [at_r0 setAddress:rect_scratch.gpuAddress + rect_offs[rect_seen++]
                          attributeStride:(NSUInteger)stride
                                  atIndex:(NSUInteger)(6 + rslot)];
                        rect_expanded_next = 1;
                    }
                }
                break;
            }
            case K_RESOLVE: {
                if (len != 7 || !o[0] || !o[3]) { ok = 0; break; }
                __unsafe_unretained id<MTLTexture> ms = OBJ(o[0]), one = OBJ(o[3]);
                if (ms.sampleCount < 2 || one.sampleCount != 1 || ms.pixelFormat != one.pixelFormat) { ok = 0; break; }
                M4_END_CE4();
                M4_END_R4();
                MTL4RenderPassDescriptor *rpd = [MTL4RenderPassDescriptor new];
                __unsafe_unretained MTLRenderPassColorAttachmentDescriptor *ra = rpd.colorAttachments[0];
                ra.texture = ms;
                ra.slice = (NSUInteger)o[1];
                ra.level = (NSUInteger)o[2];
                ra.loadAction = MTLLoadActionLoad;
                ra.storeAction = MTLStoreActionStoreAndMultisampleResolve;
                ra.resolveTexture = one;
                ra.resolveSlice = (NSUInteger)o[4];
                ra.resolveLevel = (NSUInteger)o[5];
                id<MTL4RenderCommandEncoder> renc = [cb4 renderCommandEncoderWithDescriptor:rpd];
                if (!renc) { ok = 0; break; }
                [renc waitForFence:mtl4_fence beforeEncoderStages:M4_ALL_RENDER];
                if (mtl4_rfence_armed) [renc waitForFence:mtl4_rfence beforeEncoderStages:M4_ALL_RENDER];
                if (mtl4_need_queue_bar || atomic_exchange(&mtl4_post_fault_bar, 0)) {
                    [renc barrierAfterQueueStages:MTLStageAll beforeStages:M4_ALL_RENDER
                                visibilityOptions:MTL4VisibilityOptionDevice | MTL4VisibilityOptionResourceAlias];
                    mtl4_need_queue_bar = 0;
                }
                [renc updateFence:mtl4_fence afterEncoderStages:M4_ALL_RENDER];
                [renc endEncoding];
                mtl4_rfence_armed = 0;
                mtl4_last_was_render = 0;
                break;
            }
            case K_CLEAR_RECT: {
                if (len != 10 || !o[0] || o[4] > 2) { ok = 0; break; }
                __unsafe_unretained id<MTLTexture> ct = OBJ(o[0]);
                if (o[2] >= ct.mipmapLevelCount) { ok = 0; break; }
                u64 cw = MAX(ct.width >> o[2], 1), ch = MAX(ct.height >> o[2], 1);
                u64 cx = o[5] & 0xffffffff, cy = o[5] >> 32, rw = o[6] & 0xffffffff, rh = o[6] >> 32;
                if (cx >= cw || cy >= ch || !rw || !rh) break;
                if (rw > cw - cx) rw = cw - cx;
                if (rh > ch - cy) rh = ch - cy;
                id<MTLRenderPipelineState> cp = clear_rect_pipeline(ct.pixelFormat, ct.sampleCount, o[4]);
                if (!cp) break;
                uint32_t cv[4] = { (uint32_t)o[7], (uint32_t)(o[7] >> 32), (uint32_t)o[8], (uint32_t)(o[8] >> 32) };
                uint64_t cv_gpu = M4_TLAB(cv, sizeof(cv));
                M4_END_CE4();
                M4_END_R4();
                for (u64 cs = 0; cs < (o[3] ? o[3] : 1); cs++) {
                    MTL4RenderPassDescriptor *rpd = [MTL4RenderPassDescriptor new];
                    __unsafe_unretained MTLRenderPassColorAttachmentDescriptor *ra = rpd.colorAttachments[0];
                    ra.texture = ct;
                    ra.level = (NSUInteger)o[2];
                    if (ct.textureType == MTLTextureType3D) ra.depthPlane = (NSUInteger)(o[1] + cs);
                    else ra.slice = (NSUInteger)(o[1] + cs);
                    ra.loadAction = MTLLoadActionLoad;
                    ra.storeAction = MTLStoreActionStore;
                    id<MTL4RenderCommandEncoder> renc = [cb4 renderCommandEncoderWithDescriptor:rpd];
                    if (!renc) { ok = 0; break; }
                    [renc waitForFence:mtl4_fence beforeEncoderStages:M4_ALL_RENDER];
                    if (mtl4_rfence_armed) [renc waitForFence:mtl4_rfence beforeEncoderStages:M4_ALL_RENDER];
                    if (mtl4_need_queue_bar || atomic_exchange(&mtl4_post_fault_bar, 0)) {
                        [renc barrierAfterQueueStages:MTLStageAll beforeStages:M4_ALL_RENDER
                                    visibilityOptions:MTL4VisibilityOptionDevice | MTL4VisibilityOptionResourceAlias];
                        mtl4_need_queue_bar = 0;
                    }
                    [renc setRenderPipelineState:cp];
                    [renc setScissorRect:(MTLScissorRect){ (NSUInteger)cx, (NSUInteger)cy, (NSUInteger)rw, (NSUInteger)rh }];
                    [at_clear setAddress:cv_gpu atIndex:0];
                    [renc setArgumentTable:at_clear atStages:MTLRenderStageFragment];
                    [renc drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
                    [renc updateFence:mtl4_fence afterEncoderStages:M4_ALL_RENDER];
                    [renc endEncoding];
                    mtl4_rfence_armed = 0;
                    mtl4_last_was_render = 0;
                }
                break;
            }
            case K_SYNC_DEPTH: {
                if (len != 6 || !o[1] || !o[2] || !o[3] || !o[4]) { ok = 0; break; }
                u64 mode = o[0], sw = o[3], sh = o[4];
                __unsafe_unretained id<MTLTexture> sv = OBJ(o[1]), dv = OBJ(o[2]);
                if (mode == 1 || mode == 3 || mode == 5) {
                    id<MTLComputePipelineState> sp = sync_depth_pipeline(mode == 1 ? 1 : (mode == 3 ? 2 : 3));
                    if (!sp) break;
                    M4_PREP_DISPATCH();
                    if (!ok) break;
                    if (compute_dirty) {
                        [ce4 barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageDispatch
                                     visibilityOptions:MTL4VisibilityOptionDevice];
                    }
                    [ce4 setComputePipelineState:sp];
                    M4_RESET_C();
                    [at_c setTexture:sv.gpuResourceID atIndex:0];
                    [at_c setTexture:dv.gpuResourceID atIndex:1];
                    [ce4 dispatchThreadgroups:MTLSizeMake((NSUInteger)((sw + 7) / 8), (NSUInteger)((sh + 7) / 8), 1)
                        threadsPerThreadgroup:MTLSizeMake(8, 8, 1)];
                    [ce4 barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageDispatch
                                 visibilityOptions:MTL4VisibilityOptionDevice];
                    ce4_stages_dirty |= MTLStageDispatch;
                    compute_dirty = 0;
                } else if (mode == 0 || mode == 2 || mode == 4) {
                    id<MTLTexture> st = sv.parentTexture ?: sv;
                    NSUInteger sl = sv.parentRelativeLevel, ss = sv.parentRelativeSlice;
                    id<MTLTexture> dt = dv.parentTexture ?: dv;
                    NSUInteger dl = dv.parentRelativeLevel, ds = dv.parentRelativeSlice;
                    MTLPixelFormat dfmt = dt.pixelFormat;
                    MTLBlitOption bopt = MTLBlitOptionNone;
                    if (dfmt == MTLPixelFormatDepth32Float_Stencil8) {
                        bopt = (mode == 4) ? MTLBlitOptionStencilFromDepthStencil : MTLBlitOptionDepthFromDepthStencil;
                    }
                    if (mode == 0 && dfmt != MTLPixelFormatDepth16Unorm) {
                        id<MTLComputePipelineState> sp = sync_depth_pipeline(0);
                        u64 bpr = ((sw * 4ull) + 255ull) & ~255ull;
                        u64 bytes = bpr * sh;
                        id<MTLBuffer> sbuf = sync_depth_scratch_buf(bytes, &cb_retain);
                        if (!sp || !sbuf) break;
                        uint32_t stride_u32 = (uint32_t)(bpr / 4ull);
                        M4_PREP_DISPATCH();
                        if (!ok) break;
                        if (compute_dirty) {
                            [ce4 barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageDispatch
                                         visibilityOptions:MTL4VisibilityOptionDevice];
                        }
                        [ce4 setComputePipelineState:sp];
                        M4_RESET_C();
                        [at_c setTexture:sv.gpuResourceID atIndex:0];
                        [at_c setAddress:sbuf.gpuAddress atIndex:0];
                        [at_c setAddress:M4_TLAB(&stride_u32, sizeof(stride_u32)) atIndex:1];
                        [ce4 dispatchThreadgroups:MTLSizeMake((NSUInteger)((sw + 7) / 8), (NSUInteger)((sh + 7) / 8), 1)
                            threadsPerThreadgroup:MTLSizeMake(8, 8, 1)];
                        ce4_stages_dirty |= MTLStageDispatch;
                        M4_PREP_BLIT();
                        if (!ok) break;
                        [ce4 copyFromBuffer:sbuf sourceOffset:0 sourceBytesPerRow:(NSUInteger)bpr sourceBytesPerImage:(NSUInteger)bytes
                                 sourceSize:MTLSizeMake((NSUInteger)sw, (NSUInteger)sh, 1)
                                  toTexture:dt destinationSlice:ds destinationLevel:dl
                          destinationOrigin:MTLOriginMake(0, 0, 0) options:bopt];
                        ce4_stages_dirty |= MTLStageBlit;
                        blit_untracked = 1;
                    } else {
                        u64 bpp = (mode == 0) ? 2 : (mode == 2 ? 4 : 1);
                        u64 bpr = ((sw * bpp) + 255ull) & ~255ull;
                        u64 bytes = bpr * sh;
                        id<MTLBuffer> sbuf = sync_depth_scratch_buf(bytes, &cb_retain);
                        if (!sbuf) break;
                        M4_PREP_BLIT();
                        if (!ok) break;
                        if (ce4_stages_dirty & MTLStageBlit) M4_BLIT_BARRIER();
                        [ce4 copyFromTexture:st sourceSlice:ss sourceLevel:sl
                                sourceOrigin:MTLOriginMake(0, 0, 0) sourceSize:MTLSizeMake((NSUInteger)sw, (NSUInteger)sh, 1)
                                    toBuffer:sbuf destinationOffset:0
                      destinationBytesPerRow:(NSUInteger)bpr destinationBytesPerImage:(NSUInteger)bytes];
                        M4_BLIT_BARRIER();
                        [ce4 copyFromBuffer:sbuf sourceOffset:0 sourceBytesPerRow:(NSUInteger)bpr sourceBytesPerImage:(NSUInteger)bytes
                                 sourceSize:MTLSizeMake((NSUInteger)sw, (NSUInteger)sh, 1)
                                  toTexture:dt destinationSlice:ds destinationLevel:dl
                          destinationOrigin:MTLOriginMake(0, 0, 0) options:bopt];
                        ce4_stages_dirty |= MTLStageBlit;
                        blit_untracked = 1;
                    }
                }
                break;
            }
            case K_AMBIENT: {
                if (len != 10) { ok = 0; break; }
                __unsafe_unretained id<MTLComputePipelineState> ap = ambient_pipeline(o[0]);
                if (!ap || !ambient_cells || !ambient_points || !o[4] || !o[5] || !o[6]) break;
                bool store_depth = ambient_depth && o[0] == 3 && o[2] && o[4] == 20 && o[5] == 45 && o[6] == 1;
                bool use_depth = o[0] == 4 && depth_gather && o == depth_gather + 10
                    && o[2] == depth_gather[2] && o[8] && o[8] == depth_gather[8]
                    && !memcmp((const void *)(uintptr_t)o[7], (const void *)(uintptr_t)depth_gather[7], (size_t)o[8]);
                depth_gather = store_depth ? o : NULL;
                if (store_depth) ap = cached_gather;
                if (use_depth) ap = cached_raise;
                static const MTLSize tgs[8] = {
                    {8, 4, 1}, {1, 1, 1}, {8, 4, 1}, {8, 2, 1}, {8, 8, 1}, {8, 8, 2}, {8, 8, 1}, {8, 8, 1}
                };
                MTLSize groups = MTLSizeMake((NSUInteger)o[4], (NSUInteger)o[5], (NSUInteger)o[6]);
                MTLSize threads = tgs[o[0]];
                if (use_depth && cached_raise_threads.width) {
                    threads = cached_raise_threads;
                    groups.width = (groups.width * 8 + threads.width - 1) / threads.width;
                    groups.height = (groups.height * 8 + threads.height - 1) / threads.height;
                } else if (o[0] == 4 && ambient_large_groups) {
                    groups.width = (groups.width + 3) / 4;
                    groups.height = (groups.height + 3) / 4;
                    threads = MTLSizeMake(32, 32, 1);
                }
                M4_GT_OWN(GT_AMBIENT + o[0]);
                M4_PREP_DISPATCH();
                if (!ok) break;
                M4_GT_OWNED(GT_AMBIENT + o[0]);
                if (compute_dirty) {
                    [ce4 barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageDispatch
                                 visibilityOptions:MTL4VisibilityOptionDevice];
                }
                [ce4 setComputePipelineState:ap];
                M4_RESET_C();
                [at_c setAddress:ambient_cells.gpuAddress atIndex:0];
                [at_c setAddress:ambient_points.gpuAddress atIndex:1];
                [at_c setAddress:M4_TLAB((const void *)(uintptr_t)o[7], o[8]) atIndex:2];
                if (ambient_unroll_ao && o[0] == 4) {
                    const float spiral[2] = { 2.399963f, 12.0f };
                    [at_c setAddress:M4_TLAB(spiral, sizeof(spiral)) atIndex:4];
                }
                if (store_depth || use_depth) [at_c setAddress:ambient_depth.gpuAddress atIndex:3];
                if (o[1]) [at_c setTexture:((id<MTLTexture>)OBJ(o[1])).gpuResourceID atIndex:0];
                if (o[2]) [at_c setTexture:((id<MTLTexture>)OBJ(o[2])).gpuResourceID atIndex:1];
                if (o[3]) [at_c setTexture:((id<MTLTexture>)OBJ(o[3])).gpuResourceID atIndex:2];
                [ce4 dispatchThreadgroups:groups threadsPerThreadgroup:threads];
                [ce4 barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageDispatch
                             visibilityOptions:MTL4VisibilityOptionDevice];
                ce4_stages_dirty |= MTLStageDispatch;
                compute_dirty = 0;
                break;
            }
            case K_CLEAR_UAV: {
                if (profile_cpu) atomic_fetch_add(&cmd_clearuav, 1);
                if (len != 8) { ok = 0; break; }
                FP_COUNT(o[1] | 6);
                u64 mode = o[0];
                id<MTLComputePipelineState> cp = clear_uav_pipeline(mode);
                if (!cp || !o[1]) break;
                struct clear_uav_args ca = {
                    { (uint32_t)o[5], (uint32_t)(o[5] >> 32), (uint32_t)o[6], (uint32_t)(o[6] >> 32) },
                    (uint32_t)o[2], (uint32_t)(o[2] >> 32),
                    (uint32_t)o[3], (uint32_t)(o[3] >> 32),
                    (uint32_t)o[4], (uint32_t)(o[3] >> 32)
                };
                if (mode == 0) {
                    if (!ca.w) break;
                    M4_PREP_DISPATCH();
                    if (!ok) break;
                    if (compute_dirty) {
                        [ce4 barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageDispatch
                                     visibilityOptions:MTL4VisibilityOptionDevice];
                    }
                    [ce4 setComputePipelineState:cp];
                    M4_RESET_C();
                    [at_c setAddress:((id<MTLBuffer>)OBJ(o[1])).gpuAddress + o[2] atIndex:0];
                    [at_c setAddress:M4_TLAB(&ca, sizeof(ca)) atIndex:1];
                    [ce4 dispatchThreadgroups:MTLSizeMake((NSUInteger)((ca.w + 63) / 64), 1, 1)
                        threadsPerThreadgroup:MTLSizeMake(64, 1, 1)];
                    // Preserve buffer-to-typed-texture coherence for aliased buffer clears.
                    [ce4 barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageDispatch
                                 visibilityOptions:MTL4VisibilityOptionDevice | MTL4VisibilityOptionResourceAlias];
                    ce4_stages_dirty |= MTLStageDispatch;
                    compute_dirty = 1;
                } else if (mode <= 10) {
                    if (!ca.w || !ca.h) break;
                    u64 z = (mode >= 4) ? (ca.slices ? ca.slices : 1) : 1;
                    M4_PREP_DISPATCH();
                    if (!ok) break;
                    if (compute_dirty) {
                        [ce4 barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageDispatch
                                     visibilityOptions:MTL4VisibilityOptionDevice];
                    }
                    [ce4 setComputePipelineState:cp];
                    M4_RESET_C();
                    [at_c setTexture:((id<MTLTexture>)OBJ(o[1])).gpuResourceID atIndex:0];
                    [at_c setAddress:M4_TLAB(&ca, sizeof(ca)) atIndex:0];
                    [ce4 dispatchThreadgroups:MTLSizeMake((NSUInteger)((ca.w + 7) / 8), (NSUInteger)((ca.h + 7) / 8), (NSUInteger)z)
                        threadsPerThreadgroup:MTLSizeMake(8, 8, 1)];
                    ce4_stages_dirty |= MTLStageDispatch;
                    compute_dirty = 1;
                }
                break;
            }
            case K_BUILD_BOTTOM: {
                if (len < 6 || len != 6 + o[3] * RT_GEOMETRY_WORDS || !o[0] || !o[3] || !rt_scratch) { ok = 0; break; }
                if (cur_trail) cur_trail->rt_ops++;
                u64 rt_need = (o[2] + 255ull) & ~255ull;
                if (rt_scratch_used + rt_need > rt_scratch.length) {
                    M4_END_CE4();
                    rt_scratch_used = 0;
                }
                u64 rt_at = rt_scratch_used;
                rt_scratch_used += rt_need;
                M4_GT_OWN(GT_ACCEL);
                M4_PREP_ACCEL();
                if (!ok) break;
                M4_GT_OWNED(GT_ACCEL);
                int acc_haz = acc_has_tlas;
                if (!acc_haz) {
                    for (int i = 0; i < acc_n; i++) {
                        if (acc_dst[i] == o[0] || acc_src[i] == o[0] || (rt_at < acc_se[i] && acc_sb[i] < rt_at + rt_need)) { acc_haz = 1; break; }
                    }
                }
                if (acc_haz || acc_n >= 256) {
                    [ce4 barrierAfterEncoderStages:MTLStageAccelerationStructure
                               beforeEncoderStages:MTLStageAccelerationStructure
                                 visibilityOptions:MTL4VisibilityOptionDevice];
                    acc_n = 0;
                    acc_has_blas = 0;
                    acc_has_tlas = 0;
                }
                MTL4PrimitiveAccelerationStructureDescriptor *desc = rt_bottom4(o + 5, o[3], o[1], o[4]);
                MTL4BufferRange srange = MTL4BufferRangeMake(rt_scratch.gpuAddress + rt_at, rt_need);
                if (o[1] & 0x100) {
                    [ce4 refitAccelerationStructure:OBJ(o[0]) descriptor:desc destination:nil
                                      scratchBuffer:srange options:MTLAccelerationStructureRefitOptionVertexData];
                } else {
                    [ce4 buildAccelerationStructure:OBJ(o[0]) descriptor:desc scratchBuffer:srange];
                }
                acc_dst[acc_n] = o[0]; acc_src[acc_n] = 0; acc_sb[acc_n] = rt_at; acc_se[acc_n] = rt_at + rt_need; acc_n++;
                acc_has_blas = 1;
                ce4_stages_dirty |= MTLStageAccelerationStructure;
                if (++blas_cb_count >= 128) {
                    M4_FLUSH_MID_CB(0);
                    rt_scratch_used = 0;
                }
                break;
            }
            case K_BUILD_TOP: {
                if (len != 9 || !o[0] || !o[3] || !o[5] || !rt_scratch) { ok = 0; break; }
                if (cur_trail) cur_trail->rt_ops++;
                u64 rt_need = (o[2] + 255ull) & ~255ull;
                if (rt_scratch_used + rt_need > rt_scratch.length) {
                    M4_END_CE4();
                    rt_scratch_used = 0;
                }
                u64 rt_at = rt_scratch_used;
                rt_scratch_used += rt_need;
                M4_GT_OWN(GT_ACCEL);
                M4_PREP_ACCEL();
                if (!ok) break;
                M4_GT_OWNED(GT_ACCEL);
                // TLAS reads previously built BLASes; barrier after BLAS builds/copies or overlapping TLAS destination/scratch.
                int top_haz = acc_has_blas;
                if (!top_haz) {
                    for (int i = 0; i < acc_n; i++) {
                        if (acc_dst[i] == o[0] || acc_src[i] == o[0] || (rt_at < acc_se[i] && acc_sb[i] < rt_at + rt_need)) {
                            top_haz = 1; break;
                        }
                    }
                }
                if ((top_haz || acc_n >= 256) && (ce4_stages_dirty & MTLStageAccelerationStructure)) {
                    [ce4 barrierAfterEncoderStages:MTLStageAccelerationStructure
                               beforeEncoderStages:MTLStageAccelerationStructure
                                 visibilityOptions:MTL4VisibilityOptionDevice];
                    acc_n = 0;
                    acc_has_blas = 0;
                    acc_has_tlas = 0;
                }
                MTL4IndirectInstanceAccelerationStructureDescriptor *tdesc =
                    rt_top4(o[3], o[4], o[5], o[6], o[7], o[1] & 0xff);
                MTL4BufferRange tscratch = MTL4BufferRangeMake(rt_scratch.gpuAddress + rt_at, rt_need);
                // RT_REFIT, as for a bottom level: as many entries as it was built with, read again; the tree keeps its shape.
                if (o[1] & 0x100) {
                    [ce4 refitAccelerationStructure:OBJ(o[0]) descriptor:tdesc destination:nil scratchBuffer:tscratch];
                } else {
                    [ce4 buildAccelerationStructure:OBJ(o[0]) descriptor:tdesc scratchBuffer:tscratch];
                }
                if (acc_n < 256) {
                    acc_dst[acc_n] = o[0]; acc_src[acc_n] = 0; acc_sb[acc_n] = rt_at; acc_se[acc_n] = rt_at + rt_need; acc_n++;
                }
                acc_has_tlas = 1;
                ce4_stages_dirty |= MTLStageAccelerationStructure;
                break;
            }
            case K_RT_COPY: {
                if (len != 4 || !o[0] || !o[1] || o[0] == o[1]) { ok = 0; break; }
                if (cur_trail) cur_trail->rt_ops++;
                M4_GT_OWN(GT_ACCEL);
                M4_PREP_ACCEL();
                if (!ok) break;
                M4_GT_OWNED(GT_ACCEL);
                int copy_haz = acc_has_tlas;
                if (!copy_haz) {
                    for (int i = 0; i < acc_n; i++) {
                        if (acc_dst[i] == o[0] || acc_dst[i] == o[1] || acc_src[i] == o[0]) { copy_haz = 1; break; }
                    }
                }
                if (copy_haz || acc_n >= 256) {
                    [ce4 barrierAfterEncoderStages:MTLStageAccelerationStructure
                               beforeEncoderStages:MTLStageAccelerationStructure
                                 visibilityOptions:MTL4VisibilityOptionDevice];
                    acc_n = 0;
                    acc_has_blas = 0;
                    acc_has_tlas = 0;
                }
                if (o[2]) [ce4 copyAndCompactAccelerationStructure:OBJ(o[1]) toAccelerationStructure:OBJ(o[0])];
                else [ce4 copyAccelerationStructure:OBJ(o[1]) toAccelerationStructure:OBJ(o[0])];
                acc_dst[acc_n] = o[0]; acc_src[acc_n] = o[1]; acc_sb[acc_n] = 0; acc_se[acc_n] = 0; acc_n++;
                acc_has_blas = 1;
                ce4_stages_dirty |= MTLStageAccelerationStructure;
                break;
            }
            case K_RT_SIZE: {
                if (len != 4 || !o[0] || !o[1] || o[2] % 4 || o[2] + 4 > ((id<MTLBuffer>)OBJ(o[1])).length) { ok = 0; break; }
                if (!mtl4_rt_size_buf) { ok = 0; break; }
                M4_GT_OWN(GT_ACCEL);
                M4_PREP_ACCEL();
                if (!ok) break;
                if (mtl4_rt_size_off + 8 > MTL4_RT_SIZE_BUF_BYTES) {
                    M4_END_CE4();
                    mtl4_rt_size_off = 0;
                    M4_PREP_ACCEL();
                    if (!ok) break;
                }
                // Batch consecutive K_RT_SIZE commands so all compacted-size writes run in parallel
                // behind one Accel->Accel barrier, followed by one Accel->Blit barrier and parallel 4-byte copies.
                u64 avail = (MTL4_RT_SIZE_BUF_BYTES - mtl4_rt_size_off) / 8ull;
                if (avail > 256ull) avail = 256ull;
                u64 batch_n = 1;
                while (batch_n < avail && at + batch_n * 4ull < a->words) {
                    u64 nh = w[at + batch_n * 4ull];
                    if ((nh & 0xffff) != K_RT_SIZE || ((nh >> 16) & 0xffff) != 4) break;
                    const u64 *no = w + at + batch_n * 4ull + 1;
                    if (!no[0] || !no[1] || no[2] % 4 || no[2] + 4 > ((id<MTLBuffer>)OBJ(no[1])).length) break;
                    batch_n++;
                }
                if (ce4_stages_dirty & MTLStageAccelerationStructure) {
                    [ce4 barrierAfterEncoderStages:MTLStageAccelerationStructure
                               beforeEncoderStages:MTLStageAccelerationStructure
                                 visibilityOptions:MTL4VisibilityOptionDevice];
                    acc_n = 0;
                    acc_has_blas = 0;
                    acc_has_tlas = 0;
                }
                u64 base_sz_off = mtl4_rt_size_off;
                mtl4_rt_size_off += batch_n * 8ull;
                u64 sz_gpu = mtl4_rt_size_buf.gpuAddress;
                for (u64 bi = 0; bi < batch_n; bi++) {
                    const u64 *bo = w + at + bi * 4ull + 1;
                    [ce4 writeCompactedAccelerationStructureSize:OBJ(bo[0])
                                                        toBuffer:MTL4BufferRangeMake(sz_gpu + base_sz_off + bi * 8ull, 8)];
                }
                [ce4 barrierAfterEncoderStages:MTLStageAccelerationStructure
                           beforeEncoderStages:MTLStageBlit
                             visibilityOptions:MTL4VisibilityOptionDevice];
                for (u64 bi = 0; bi < batch_n; bi++) {
                    const u64 *bo = w + at + bi * 4ull + 1;
                    __unsafe_unretained id<MTLBuffer> db = OBJ(bo[1]);
                    u64 dlo = db.gpuAddress + bo[2], dhi = dlo + 4ull;
                    if (!blit_coal || blit_untracked || m4_buf_has_hazard(&m4_buf_st, dlo, dhi, 1)) {
                        if (ce4_stages_dirty & MTLStageBlit) M4_BLIT_BARRIER();
                    }
                    [ce4 copyFromBuffer:mtl4_rt_size_buf sourceOffset:(NSUInteger)(base_sz_off + bi * 8ull)
                               toBuffer:db destinationOffset:(NSUInteger)bo[2] size:4];
                    if (blit_coal) {
                        if (!m4_buf_record(&m4_buf_st, dlo, dhi, 1)) blit_untracked = 1;
                    }
                    ce4_stages_dirty |= MTLStageBlit;
                }
                at += (batch_n - 1ull) * 4ull;
                break;
            }
            case K_RT_VIEW: {
                if (len != 8 || !o[0]) { ok = 0; break; }
                id<MTLComputePipelineState> vp = rt_view_pipeline();
                uint32_t vw = (uint32_t)o[3], vh = (uint32_t)(o[3] >> 32);
                id<MTLTexture> vt = vp && vw && vh && vw <= 2048 && vh <= 2048 ? rt_view_texture(vw, vh, &cb_retain) : nil;
                if (!vt) break;
                struct rt_view_args va = {
                    as_float(o[4]), as_float(o[4] >> 32), as_float(o[5]), as_float(o[5] >> 32),
                    as_float(o[6]), as_float(o[6] >> 32), vw, vh
                };
                M4_GT_OWN(GT_VIEW);
                M4_PREP_DISPATCH();
                if (!ok) break;
                M4_GT_OWNED(GT_VIEW);
                if (compute_dirty) {
                    [ce4 barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageDispatch
                                 visibilityOptions:MTL4VisibilityOptionDevice];
                }
                [ce4 setComputePipelineState:vp];
                M4_RESET_C();
                [at_c setTexture:vt.gpuResourceID atIndex:0];
                [at_c setResource:((id<MTLAccelerationStructure>)OBJ(o[0])).gpuResourceID atBufferIndex:0];
                [at_c setAddress:M4_TLAB(&va, sizeof(va)) atIndex:1];
                __unsafe_unretained id<MTLBuffer> cbuf = o[1] ? OBJ(o[1]) : rt_view_counts;
                [at_c setAddress:cbuf.gpuAddress + (o[1] ? o[2] : 0) atIndex:2];
                [ce4 dispatchThreadgroups:MTLSizeMake((NSUInteger)((vw + 7) / 8), (NSUInteger)((vh + 7) / 8), 1)
                    threadsPerThreadgroup:MTLSizeMake(8, 8, 1)];
                [ce4 barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageDispatch
                             visibilityOptions:MTL4VisibilityOptionDevice];
                ce4_stages_dirty |= MTLStageDispatch;
                compute_dirty = 0;
                break;
            }
            case K_RT_DECODE: {
#ifdef WINMAC_HAVE_RT_DIAG
                if (len != 10 || o[0] > 4 || !o[1] || !o[3]) { ok = 0; break; }
                id<MTLComputePipelineState> dp = rt_decode_pipeline(o[0]);
                __unsafe_unretained id<MTLBuffer> dsrc = OBJ(o[1]), dout = OBJ(o[3]);
                u64 dthreads = (o[0] == 0 || o[0] == 2) ? (o[5] + 1) / 2 : o[5];
                if (!dp || !dthreads) break;
                id<MTLBuffer> rdiag = rt_diag_buffer();
                if (!rdiag) { ok = 0; break; }
                if (rt_batch && rt_batch_candidate(w + at, a->words - at)) {
                    struct rt_batch_data data;
                    unsigned groups;
                    unsigned jobs = rt_collect_batch(w + at, a->words - at, &data, &groups);
                    id<MTLComputePipelineState> batch = jobs >= RT_BATCH_MIN ? rt_decode_variant(o[0], true) : nil;
                    if (batch) {
                        memset(data.groups + groups, 0, (256 - groups) * sizeof(data.groups[0]));
                        u64 addr = M4_TLAB(&data, sizeof(data.groups) + jobs * sizeof(data.jobs[0]));
                        if (addr) {
                            M4_PREP_DISPATCH();
                            if (!ok) break;
                            if (compute_dirty)
                                [ce4 barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageDispatch
                                             visibilityOptions:MTL4VisibilityOptionDevice];
                            [ce4 setComputePipelineState:batch];
                            M4_RESET_C();
                            [at_c setAddress:addr atIndex:0];
                            [at_c setAddress:rdiag.gpuAddress atIndex:3];
                            [ce4 dispatchThreadgroups:MTLSizeMake(groups, 1, 1)
                                threadsPerThreadgroup:MTLSizeMake(64, 1, 1)];
                            rt_run.buffer = 0; // rebind even if the next scalar job has this same pass
                            ce4_stages_dirty |= MTLStageDispatch;
                            compute_dirty = 1;
                            if (profile_cpu) {
                                atomic_fetch_add(&rt_batched_jobs, jobs);
                                atomic_fetch_add(&rt_batches, 1);
                            }
                            static dispatch_once_t first;
                            dispatch_once(&first, ^{
                                fprintf(stderr, "winmac_metal: first RT decode batch: %u jobs, %u groups\n", jobs, groups);
                            });
                            len = jobs * 10;
                            break;
                        }
                    }
                }
#else
                if (len != 10 || o[0] > 1 || !o[1] || !o[3]) { ok = 0; break; }
                id<MTLComputePipelineState> dp = rt_decode_pipeline(o[0]);
                __unsafe_unretained id<MTLBuffer> dsrc = OBJ(o[1]), dout = OBJ(o[3]);
                u64 dthreads = o[0] == 0 ? (o[5] + 1) / 2 : o[5];
                if (!dp || !dthreads) break;
#endif
                u64 dat = o[2] & ~15ull;
                if (o[2] >= dsrc.length || o[4] % 4 || o[4] + 12 * dthreads > dout.length || o[5] > 0xffffffffull) { ok = 0; break; }
                u64 dlimit = (o[8] && o[1] == o[8]) ? 0 : (dsrc.length - dat) / 4;
                if (!dlimit) {
                    u64 rk = atomic_fetch_add(&rt_emptied, 1);
                    if (rk < 20 || rk % 1000 == 0)
                        fprintf(stderr, "winmac_metal: a decode pass's title memory is no longer mapped: decoded as zeros (%llu so far)\n", rk + 1);
                }
                struct rt_decode_args da = {
                    (uint32_t)o[5], (uint32_t)o[6], (uint32_t)(o[2] & 15),
                    (uint32_t)(dlimit > 0x3fffffffull ? 0x3fffffffull : dlimit), (uint32_t)o[7]
                };
                M4_GT_OWN(GT_DECODE + o[0]);
                M4_PREP_DISPATCH();
                if (!ok) break;
                M4_GT_OWNED(GT_DECODE + o[0]);
                int independent = rt_overlap && rt_independent(&rt_run, GT_DECODE + o[0], o[3],
                    o[4], o[4] + 12 * dthreads, o[1] == o[3]);
                if (!independent) {
                    if (compute_dirty) {
                        [ce4 barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageDispatch
                                     visibilityOptions:MTL4VisibilityOptionDevice];
                    }
                    [ce4 setComputePipelineState:dp];
                    M4_RESET_C();
                }
                [at_c setAddress:dsrc.gpuAddress + dat atIndex:0];
                [at_c setAddress:dout.gpuAddress + o[4] atIndex:1];
                [at_c setAddress:M4_TLAB(&da, sizeof(da)) atIndex:2];
#ifdef WINMAC_HAVE_RT_DIAG
                [at_c setAddress:rdiag.gpuAddress atIndex:3];
#endif
                [ce4 dispatchThreadgroups:MTLSizeMake((NSUInteger)((dthreads + 63) / 64), 1, 1)
                    threadsPerThreadgroup:MTLSizeMake(64, 1, 1)];
                ce4_stages_dirty |= MTLStageDispatch;
                compute_dirty = 1;
                break;
            }
            case K_RT_POSITIONS: {
                if (len != 7 + RT_GEOMETRY_WORDS || !o[0]) { ok = 0; break; }
                const u64 *g = o + 6;
                id<MTLComputePipelineState> pp = rt_positions_pipeline();
                u64 ptriangles = g[7];
                if (!pp || !ptriangles || !g[0] || !o[4]) break;
                __unsafe_unretained id<MTLBuffer> pvb = OBJ(g[0]), pib = (g[6] && g[4]) ? OBJ(g[4]) : nil, ppool = OBJ(o[0]);
                if (o[1] % 16 || o[2] % 4 || o[1] + o[2] + 36 * (o[3] + ptriangles) > ppool.length
                    || g[1] >= pvb.length || (pib && g[5] >= pib.length)) { ok = 0; break; }
                int pgone = o[5] && (g[0] == o[5] || (pib && g[4] == o[5]));
                u64 pvat = g[1] & ~15ull, piat = g[5] & ~15ull;
                u64 pvlimit = pgone ? 0 : (pvb.length - pvat) / 4;
                u64 pilimit = (pgone || !pib) ? 0 : (pib.length - piat) / 4;
                struct rt_positions_args pa = {
                    (uint32_t)ptriangles, (uint32_t)o[3], (uint32_t)o[2], (uint32_t)g[3], (uint32_t)g[2], (uint32_t)o[4],
                    (uint32_t)(g[1] & 15), (uint32_t)(pvlimit > 0x3fffffffull ? 0x3fffffffull : pvlimit),
                    g[6] == 0 ? 0u : (g[6] == 2 ? 4u : 2u),
                    (uint32_t)(g[5] & 15), (uint32_t)(pilimit > 0x3fffffffull ? 0x3fffffffull : pilimit), g[9] != 0
                };
                M4_GT_OWN(GT_POSITIONS);
                M4_PREP_DISPATCH();
                if (!ok) break;
                M4_GT_OWNED(GT_POSITIONS);
                int independent = rt_overlap && rt_independent(&rt_run, GT_POSITIONS, o[0],
                    o[1] + o[2] + 36 * o[3], o[1] + o[2] + 36 * (o[3] + ptriangles),
                    g[0] == o[0] || g[4] == o[0] || g[9] == o[0]);
                if (!independent) {
                    if (compute_dirty) {
                        [ce4 barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageDispatch
                                     visibilityOptions:MTL4VisibilityOptionDevice];
                    }
                    [ce4 setComputePipelineState:pp];
                    M4_RESET_C();
                }
#ifdef WINMAC_HAVE_RT_DIAG
                id<MTLBuffer> rdiag = rt_diag_buffer();
                if (!rdiag) { ok = 0; break; }
#endif
                [at_c setAddress:pvb.gpuAddress + pvat atIndex:0];
                [at_c setAddress:(pib ? (pib.gpuAddress + piat) : (pvb.gpuAddress + pvat)) atIndex:1];
                [at_c setAddress:(g[9] ? (((id<MTLBuffer>)OBJ(g[9])).gpuAddress + g[10]) : (pvb.gpuAddress + pvat)) atIndex:2];
                [at_c setAddress:ppool.gpuAddress + o[1] atIndex:3];
                [at_c setAddress:M4_TLAB(&pa, sizeof(pa)) atIndex:4];
#ifdef WINMAC_HAVE_RT_DIAG
                [at_c setAddress:rdiag.gpuAddress atIndex:5];
#endif
                [ce4 dispatchThreadgroups:MTLSizeMake((NSUInteger)((ptriangles + 63) / 64), 1, 1)
                    threadsPerThreadgroup:MTLSizeMake(64, 1, 1)];
                ce4_stages_dirty |= MTLStageDispatch;
                compute_dirty = 1;
                break;
            }
            case K_RAIN_RESOLVE: {
                // WINMAC_RAIN_LAYER (wire-overlay.h): the layer of the raindrops over the upscaled output.
                if (len != 9) { ok = 0; break; }
                id<MTLTexture> layer_tex = o[0] ? OBJ(o[0]) : nil;
                id<MTLTexture> dst_tex = o[1] ? OBJ(o[1]) : nil;
                id<MTLComputePipelineState> rp_pipe = dst_tex ? over_pipeline(1, dst_tex.pixelFormat == MTLPixelFormatR32Uint) : nil;
                if (!layer_tex || !rp_pipe) break;
                struct rain_resolve_params rp = rain_resolve_args(o);
                M4_PREP_DISPATCH();
                if (!ok) break;
                if (compute_dirty) {
                    [ce4 barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageDispatch
                                 visibilityOptions:MTL4VisibilityOptionDevice];
                }
                [ce4 setComputePipelineState:rp_pipe];
                M4_RESET_C();
                [at_c setTexture:layer_tex.gpuResourceID atIndex:0];
                [at_c setTexture:dst_tex.gpuResourceID atIndex:1];
                [at_c setAddress:M4_TLAB(&rp, sizeof(rp)) atIndex:0];
                [ce4 dispatchThreadgroups:MTLSizeMake((rp.size[0] + 7) / 8, (rp.size[1] + 7) / 8, 1)
                    threadsPerThreadgroup:MTLSizeMake(8, 8, 1)];
                [ce4 barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageDispatch
                             visibilityOptions:MTL4VisibilityOptionDevice];
                ce4_stages_dirty |= MTLStageDispatch;
                compute_dirty = 0;
                break;
            }
            case K_SMOOTH_CONES: {
                // WINMAC_CONES_SMOOTH (cones-smooth.h): the contact darkening's noise, right after its pass.
                if (len != 6) { ok = 0; break; }
                id<MTLTexture> cones = o[0] ? OBJ(o[0]) : nil, cones_depth = o[1] ? OBJ(o[1]) : nil;
                id<MTLTexture> between = cones && cones_depth ? cones_between(cones) : nil;
                if (!between || !cones_pipeline() || !cones_now(o[4])) break;
                M4_PREP_DISPATCH();
                if (!ok) break;
                [ce4 barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageDispatch
                             visibilityOptions:MTL4VisibilityOptionDevice];
                [ce4 setComputePipelineState:cones_pipeline()];
                M4_RESET_C();
                [at_c setTexture:cones_depth.gpuResourceID atIndex:1];
                if (!cb_retain) cb_retain = [NSMutableArray new];
                [cb_retain addObject:between];
                for (int i = 0; i < 2 * (int)(o[3] >> 32); i++) {
                    struct cones_args ca = cones_round(o, i);
                    [at_c setTexture:(i & 1 ? between : cones).gpuResourceID atIndex:0];
                    [at_c setTexture:(i & 1 ? cones : between).gpuResourceID atIndex:2];
                    [at_c setAddress:M4_TLAB(&ca, sizeof(ca)) atIndex:0];
                    [ce4 dispatchThreadgroups:MTLSizeMake((ca.size[0] + 7) / 8, (ca.size[1] + 7) / 8, 1) threadsPerThreadgroup:MTLSizeMake(8, 8, 1)];
                    [ce4 barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageDispatch
                                 visibilityOptions:MTL4VisibilityOptionDevice];
                }
                ce4_stages_dirty |= MTLStageDispatch;
                compute_dirty = 0;
                break;
            }
            case K_WIRE_RESOLVE: {
                // WINMAC_WIRE_OVERLAY (wire-overlay.h): darkens the upscaled output by the wire coverage.
                if (len != 12) { ok = 0; break; }
                id<MTLTexture> cov_tex = o[0] ? OBJ(o[0]) : nil;
                id<MTLTexture> wire_tex = o[1] ? OBJ(o[1]) : nil;
                id<MTLTexture> dst_tex = o[2] ? OBJ(o[2]) : nil;
                id<MTLComputePipelineState> wp_pipe = dst_tex ? wire_resolve_pipeline(dst_tex.pixelFormat == MTLPixelFormatR32Uint) : nil;
                if (!cov_tex || !wire_tex || !wp_pipe) break;
                struct wire_resolve_params wp = wire_resolve_args(o);
                M4_PREP_DISPATCH();
                if (!ok) break;
                if (compute_dirty) {
                    [ce4 barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageDispatch
                                 visibilityOptions:MTL4VisibilityOptionDevice];
                }
                [ce4 setComputePipelineState:wp_pipe];
                M4_RESET_C();
                [at_c setTexture:cov_tex.gpuResourceID atIndex:0];
                [at_c setTexture:dst_tex.gpuResourceID atIndex:1];
                [at_c setTexture:wire_tex.gpuResourceID atIndex:2];
                [at_c setAddress:M4_TLAB(&wp, sizeof(wp)) atIndex:0];
                [ce4 dispatchThreadgroups:MTLSizeMake((wp.size[0] + 7) / 8, (wp.size[1] + 7) / 8, 1)
                    threadsPerThreadgroup:MTLSizeMake(8, 8, 1)];
                [ce4 barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageDispatch
                             visibilityOptions:MTL4VisibilityOptionDevice];
                ce4_stages_dirty |= MTLStageDispatch;
                compute_dirty = 0;
                break;
            }
            case K_SPATIAL_UPSCALE: {
                if (len != 7) { ok = 0; break; }
                id<MTLTexture> src_tex = o[0] ? OBJ(o[0]) : nil;
                id<MTLTexture> dst_tex = o[1] ? OBJ(o[1]) : nil;
                if (!src_tex || !dst_tex) { ok = 0; break; }
                int dst_rgb9e5 = (dst_tex.pixelFormat == MTLPixelFormatR32Uint);
                id<MTLTexture> src_view = (src_tex.pixelFormat == MTLPixelFormatR32Uint)
                    ? [src_tex newTextureViewWithPixelFormat:MTLPixelFormatRGB9E5Float]
                    : src_tex;
                if (!src_view) { ok = 0; break; }
                if (src_view != src_tex) {
                    if (!cb_retain) cb_retain = [NSMutableArray new];
                    [cb_retain addObject:src_view];
                }
                id<MTLComputePipelineState> sp = spatial_upscale_pipeline(dst_rgb9e5);
                if (!sp) { ok = 0; break; }
                uint32_t sizes[4] = { (uint32_t)o[2], (uint32_t)o[3], (uint32_t)o[4], (uint32_t)o[5] };
                M4_PREP_DISPATCH();
                if (!ok) break;
                if (compute_dirty) {
                    [ce4 barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageDispatch
                                 visibilityOptions:MTL4VisibilityOptionDevice];
                }
                [ce4 setComputePipelineState:sp];
                M4_RESET_C();
                [at_c setTexture:src_view.gpuResourceID atIndex:0];
                [at_c setTexture:dst_tex.gpuResourceID atIndex:1];
                [at_c setAddress:M4_TLAB(sizes, sizeof(sizes)) atIndex:0];
                [ce4 dispatchThreadgroups:MTLSizeMake((NSUInteger)((o[4] + 7) / 8), (NSUInteger)((o[5] + 7) / 8), 1)
                    threadsPerThreadgroup:MTLSizeMake(8, 8, 1)];
                [ce4 barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageDispatch
                             visibilityOptions:MTL4VisibilityOptionDevice];
                ce4_stages_dirty |= MTLStageDispatch;
                compute_dirty = 0;
                break;
            }
            case K_TEMPORAL_UPSCALE: {
                if (len != 16) { ok = 0; break; }
                if (fg_pass_capture_enabled()) {
                    fg_temporal_seen = 1;
                    fg_snap_from_pass = 0;
                    atomic_store_explicit(&fg_pass_ready, 0, memory_order_release);
                }
                id<MTLTexture> color_tex = o[0] ? OBJ(o[0]) : nil;
                id<MTLTexture> depth_tex = o[1] ? OBJ(o[1]) : nil;
                id<MTLTexture> motion_tex = o[2] ? OBJ(o[2]) : nil;
                id<MTLTexture> exp_tex = o[3] ? OBJ(o[3]) : nil;
                id<MTLTexture> reactive_tex = o[4] ? OBJ(o[4]) : nil;
                id<MTLTexture> dst_tex = o[5] ? OBJ(o[5]) : nil;
                if (!color_tex || !dst_tex) { ok = 0; break; }
                uint32_t in_w = (uint32_t)(o[6] & 0xffffffffull);
                uint32_t in_h = (uint32_t)(o[6] >> 32);
                uint32_t out_w = (uint32_t)(o[7] & 0xffffffffull);
                uint32_t out_h = (uint32_t)(o[7] >> 32);
                float jx = as_float(o[9] & 0xffffffffull), jy = as_float(o[9] >> 32);
                float mvx = as_float(o[10] & 0xffffffffull), mvy = as_float(o[10] >> 32);
                float pre_exp = as_float(o[11] & 0xffffffffull), sharpness = as_float(o[11] >> 32);
                u64 uflags = o[12];
                float cam_near = as_float(o[13] & 0xffffffffull), cam_far = as_float(o[13] >> 32);
                float cam_fov = as_float(o[14] & 0xffffffffull), cam_dt = as_float(o[14] >> 32);
                int umode = (int)((uflags >> 18) & 3ull);
                int reset = (uflags & (1ull << 16)) != 0;
                int enable_sharpen = (uflags & (1ull << 17)) != 0;
                static int env_init = 0;
                static float env_j_sign_x = 1.0f, env_j_sign_y = 1.0f;
                static float env_mv_sign_x = 1.0f, env_mv_sign_y = 1.0f;
                static float env_sharp = -1.0f;
                static int env_auto_exp = 0, env_preserve_motion = 0;
                if (!env_init) {
                    env_init = 1;
                    const char *pm = getenv("WINMAC_METALFX_FG_PRESERVE");
                    env_preserve_motion = pm && strcmp(pm, "1") == 0;
                    const char *s = getenv("WINMAC_METALFX_SHARPNESS");
                    if (s && s[0]) env_sharp = strtof(s, NULL);
                    const char *ae = getenv("WINMAC_METALFX_AUTO_EXPOSURE");
                    if (ae && strcmp(ae, "1") == 0) env_auto_exp = 1;
                    const char *js = getenv("WINMAC_METALFX_JITTER_SIGN");
                    if (js && js[0]) {
                        if (strcmp(js, "-1") == 0 || strcmp(js, "--") == 0) { env_j_sign_x = -1.0f; env_j_sign_y = -1.0f; }
                        else if (strcmp(js, "+-") == 0) { env_j_sign_x = 1.0f; env_j_sign_y = -1.0f; }
                        else if (strcmp(js, "-+") == 0) { env_j_sign_x = -1.0f; env_j_sign_y = 1.0f; }
                    }
                    const char *ms = getenv("WINMAC_METALFX_MV_SIGN");
                    if (ms && ms[0]) {
                        if (strcmp(ms, "-1") == 0 || strcmp(ms, "--") == 0) { env_mv_sign_x = -1.0f; env_mv_sign_y = -1.0f; }
                        else if (strcmp(ms, "+-") == 0) { env_mv_sign_x = 1.0f; env_mv_sign_y = -1.0f; }
                        else if (strcmp(ms, "-+") == 0) { env_mv_sign_x = -1.0f; env_mv_sign_y = 1.0f; }
                    }
                }
                float use_sharp = (env_sharp >= 0.0f) ? env_sharp : (enable_sharpen ? sharpness : 0.0f);
                if (!isfinite(use_sharp) || use_sharp < 0.0f) use_sharp = 0.0f;
                if (use_sharp > 1.0f) use_sharp = 1.0f;
                int dst_rgb9e5 = (dst_tex.pixelFormat == MTLPixelFormatR32Uint);
                id<MTLTexture> color_view = (color_tex.pixelFormat == MTLPixelFormatR32Uint)
                    ? [color_tex newTextureViewWithPixelFormat:MTLPixelFormatRGB9E5Float]
                    : color_tex;
                if (!color_view) { ok = 0; break; }
                if (color_view != color_tex) {
                    if (!cb_retain) cb_retain = [NSMutableArray new];
                    [cb_retain addObject:color_view];
                }
                int did_mfx = 0;
                if (umode == 0 && depth_tex && motion_tex && [MTLFXTemporalScalerDescriptor supportsDevice:device]
                    && mfx_temporal_allowed()) {
                    int title_wants_auto = ((uflags & 0x20ull) != 0) || !exp_tex;
                    id<MTLTexture> unit_exp = (!env_auto_exp && title_wants_auto) ? ensure_mfx_unit_exp() : nil;
                    int auto_exp = title_wants_auto && (env_auto_exp || !unit_exp);
                    int disp_mv = (uflags & 0x2ull) != 0;
                    int jit_mv = (uflags & 0x4ull) != 0;
                    int dyn_res = ((uflags & 0x40ull) != 0) || in_w != color_view.width || in_h != color_view.height;
                    int use_reactive = reactive_tex != nil && reactive_tex.width >= in_w && reactive_tex.height >= in_h;
                    struct mfx_temporal_key want;
                    memset(&want, 0, sizeof(want));
                    want.color_fmt = color_view.pixelFormat;
                    want.depth_fmt = depth_tex.pixelFormat;
                    want.motion_fmt = motion_tex.pixelFormat;
                    want.reactive_fmt = use_reactive ? reactive_tex.pixelFormat : MTLPixelFormatInvalid;
                    want.in_w = color_view.width;
                    want.in_h = color_view.height;
                    want.out_w = out_w;
                    want.out_h = out_h;
                    want.cfg_flags = (uint64_t)((auto_exp ? 1u : 0u) | (disp_mv ? 2u : 0u) | (jit_mv ? 4u : 0u) | (dyn_res ? 8u : 0u) | (use_reactive ? 16u : 0u));
                    int just_created = 0;
                    int want_fsr4 = 0;
#ifdef WINMAC_HAVE_FSR4
                    want_fsr4 = fsr4_requested() && !atomic_load(&fsr4_failed);
#endif
#ifdef WINMAC_HAVE_FSR4
                    // FSR 4 in line on this command buffer, as the Metal 4 MetalFX scaler below: no Metal 3 command
                    // buffer, so no shared-event hand-off to the Metal 3 queue and back, which is where a frame stopped
                    // for about 4 s (#452). WINMAC_FSR4_MTL4_INLINE=0 keeps the hand-off. A reactive mask, or a frame
                    // the port refuses, takes the hand-off path below as before.
                    static int fsr4_inline = -1;
                    if (fsr4_inline < 0) { const char *e = getenv("WINMAC_FSR4_MTL4_INLINE"); fsr4_inline = !(e && strcmp(e, "0") == 0); }
                    if (want_fsr4 && fsr4_inline && !use_reactive) {
                        if (!cb_retain) cb_retain = [NSMutableArray new];
                        id<MTLTexture> out_tex = ensure_mfx_out(out_w, out_h, MTLTextureUsageShaderWrite, cb_retain);
                        if (out_tex) {
                            id<MTLTexture> exp_r16 = nil;
                            if (!auto_exp) {
                                if (!title_wants_auto && exp_tex) {
                                    if (exp_tex.pixelFormat == MTLPixelFormatR16Float) {
                                        exp_r16 = exp_tex;
                                    } else {
                                        exp_r16 = ensure_mfx_exp();
                                        id<MTLComputePipelineState> ep = mfx_finish_pipeline(2);
                                        if (exp_r16 && ep) {
                                            M4_PREP_DISPATCH();
                                            if (ok) {
                                                if (compute_dirty) {
                                                    [ce4 barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageDispatch
                                                                 visibilityOptions:MTL4VisibilityOptionDevice];
                                                }
                                                [ce4 setComputePipelineState:ep];
                                                M4_RESET_C();
                                                [at_c setTexture:exp_tex.gpuResourceID atIndex:0];
                                                [at_c setTexture:exp_r16.gpuResourceID atIndex:1];
                                                [ce4 dispatchThreadgroups:MTLSizeMake(1, 1, 1) threadsPerThreadgroup:MTLSizeMake(1, 1, 1)];
                                                ce4_stages_dirty |= MTLStageDispatch;
                                                compute_dirty = 1;
                                            }
                                        }
                                    }
                                } else {
                                    exp_r16 = unit_exp;
                                }
                            }
                            // WINMAC_METALFX_TEMPORAL_CLAMP=1 here too: FSR 4 in line reads the same colour.
                            id<MTLTexture> temporal_color = color_view;
                            if (mfx_temporal_clamp_enabled()
                                && color_view.pixelFormat == MTLPixelFormatRGBA16Float
                                && (color_view.usage & MTLTextureUsageShaderRead) != 0) {
                                id<MTLComputePipelineState> cpso = mfx_temporal_clamp_pipeline();
                                id<MTLTexture> clamp_color = cpso ? mfx_ensure_private_tex(
                                    &mfx_clamp_tex, &mfx_clamp_w, &mfx_clamp_h, &mfx_clamp_fmt, &mfx_clamp_usage,
                                    color_view.width, color_view.height, MTLPixelFormatRGBA16Float,
                                    MTLTextureUsageShaderRead | MTLTextureUsageShaderWrite,
                                    cb_retain) : nil;
                                if (clamp_color) {
                                    M4_PREP_DISPATCH();
                                    if (ok) {
                                        if (compute_dirty) {
                                            [ce4 barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageDispatch
                                                         visibilityOptions:MTL4VisibilityOptionDevice];
                                        }
                                        [ce4 setComputePipelineState:cpso];
                                        M4_RESET_C();
                                        [at_c setTexture:color_view.gpuResourceID atIndex:0];
                                        [at_c setTexture:clamp_color.gpuResourceID atIndex:1];
                                        [ce4 dispatchThreadgroups:MTLSizeMake((color_view.width + 7) / 8, (color_view.height + 7) / 8, 1)
                                            threadsPerThreadgroup:MTLSizeMake(8, 8, 1)];
                                        ce4_stages_dirty |= MTLStageDispatch;
                                        compute_dirty = 1;
                                        [cb_retain addObject:clamp_color];
                                        temporal_color = clamp_color;
                                    }
                                }
                            }
                            M4_END_CE4();
                            M4_END_R4();
                            static u64 previous_f4i;
                            static int previous_fsr4_i;
                            static char fsr4_stream;
                            u64 current_f4i = atomic_load(&fsr4_presents);
                            if (!previous_fsr4_i || current_f4i != previous_f4i + 1) winmac_fsr4_invalidate();
                            WinMacFSR4Frame ff;
                            memset(&ff, 0, sizeof(ff));
                            ff.owner = &fsr4_stream;
                            ff.color = temporal_color;
                            ff.depth = depth_tex;
                            ff.motion = motion_tex;
                            ff.output = out_tex;
                            ff.exposure = ((uflags & 0x20ull) != 0 || auto_exp) ? nil : exp_r16;
                            ff.inWidth = (uint32_t)in_w;
                            ff.inHeight = (uint32_t)in_h;
                            ff.outWidth = (uint32_t)out_w;
                            ff.outHeight = (uint32_t)out_h;
                            ff.jitterX = (isfinite(jx) ? jx : 0.0f) * env_j_sign_x;
                            ff.jitterY = (isfinite(jy) ? jy : 0.0f) * env_j_sign_y;
                            ff.mvScaleX = (isfinite(mvx) ? mvx : 1.0f) * env_mv_sign_x;
                            ff.mvScaleY = (isfinite(mvy) ? mvy : 1.0f) * env_mv_sign_y;
                            ff.preExposure = (isfinite(pre_exp) && pre_exp > 0.0f) ? pre_exp : 1.0f;
                            ff.reset = reset ? 1 : 0;
                            ff.depthReversed = (uflags & 0x8ull) != 0;
                            ff.outputResMV = (uflags & 0x2ull) != 0;
                            ff.jitteredMV = (uflags & 0x4ull) != 0;
                            ff.autoExposure = ff.exposure == nil;
                            if (gt4_heap && gt_n < GT_MAX) {
                                [cb4 writeTimestampIntoHeap:(id<MTL4CounterHeap>)gt4_heap atIndex:(NSUInteger)(2 * gt_n)];
                                gt_cur = &gt_rec[gt_n]; memset(gt_cur, 0, sizeof(*gt_cur)); M4_GT_PRE();
                                gt_cur->kind = 0; gt_cur->calls = 1;
                                gt_cur->pipe = GT_MFX_TEMPORAL; gt_cur->pipes = 1; gt_cur->last_pipe = GT_MFX_TEMPORAL;
                            }
                            int inline_fsr4 = winmac_fsr4_encode_mtl4(cb4, mtl4_queue, device, &ff);
                            if (gt4_heap && gt_cur) {
                                [cb4 writeTimestampIntoHeap:(id<MTL4CounterHeap>)gt4_heap atIndex:(NSUInteger)(2 * gt_n + 1)];
                                gt_n++; gt_cur = NULL;
                            }
                            previous_fsr4_i = inline_fsr4;
                            previous_f4i = current_f4i;
                            // The port's encoder ran on this buffer whether or not it finished a frame.
                            mtl4_need_queue_bar = 1;
                            mtl4_rfence_armed = 0;
                            mtl4_last_was_render = 0;
                            if (inline_fsr4) {
                                if (atomic_fetch_add(&fsr4_encoded, 1) == 0)
                                    fprintf(stderr, "winmac_metal: first FSR 4 frame encoded %ux%u -> %ux%u (in line on the Metal 4 queue)\n",
                                            in_w, in_h, out_w, out_h);
                                id<MTLComputePipelineState> fp = mfx_finish_pipeline(dst_rgb9e5 ? 1 : 0);
                                if (fp) {
                                    struct mfx_finish_args fa = { out_w, out_h, use_sharp, 0.0f };
                                    M4_PREP_DISPATCH();
                                    if (ok) {
                                        [ce4 setComputePipelineState:fp];
                                        M4_RESET_C();
                                        [at_c setTexture:out_tex.gpuResourceID atIndex:0];
                                        [at_c setTexture:dst_tex.gpuResourceID atIndex:1];
                                        [at_c setAddress:M4_TLAB(&fa, sizeof(fa)) atIndex:0];
                                        [ce4 dispatchThreadgroups:MTLSizeMake((out_w + 7) / 8, (out_h + 7) / 8, 1)
                                            threadsPerThreadgroup:MTLSizeMake(8, 8, 1)];
                                        [ce4 barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageDispatch
                                                     visibilityOptions:MTL4VisibilityOptionDevice];
                                        ce4_stages_dirty |= MTLStageDispatch;
                                        compute_dirty = 0;
                                        did_mfx = 1;
                                    }
                                }
                            }
                        }
                    }
#endif
                    // Prefer inline MTL4FXTemporalScaler (zero cross-queue hops) unless FSR 4 is requested.
#if WINMAC_HAVE_MTL4FX
                    if (!want_fsr4 && mtl4_fx_enabled()) {
                        id<MTL4FXTemporalScaler> ts4 = (id<MTL4FXTemporalScaler>)mtl4_get_temporal_scaler(want, &cb_retain, &just_created);
                        if (ts4) {
                            MTLTextureUsage req_reactive = 0;
                            if (use_reactive) {
                                if ([ts4 respondsToSelector:@selector(reactiveMaskTextureUsage)]) {
                                    req_reactive = ((MTLTextureUsage (*)(id, SEL))objc_msgSend)(ts4, @selector(reactiveMaskTextureUsage));
                                } else if ([ts4 respondsToSelector:@selector(reactiveTextureUsage)]) {
                                    req_reactive = ((MTLTextureUsage (*)(id, SEL))objc_msgSend)(ts4, @selector(reactiveTextureUsage));
                                }
                            }
                            int usage_ok = ((color_view.usage & ts4.colorTextureUsage) == ts4.colorTextureUsage)
                                && ((depth_tex.usage & ts4.depthTextureUsage) == ts4.depthTextureUsage)
                                && ((motion_tex.usage & ts4.motionTextureUsage) == ts4.motionTextureUsage)
                                && (!use_reactive || (reactive_tex.usage & req_reactive) == req_reactive);
                            if (!cb_retain) cb_retain = [NSMutableArray new];
                            id<MTLTexture> out_tex = usage_ok ? ensure_mfx_out(out_w, out_h, ts4.outputTextureUsage, cb_retain) : nil;
                            if (out_tex) {
                                id<MTLTexture> exp_r16 = nil;
                                if (!auto_exp) {
                                    if (!title_wants_auto && exp_tex) {
                                        if (exp_tex.pixelFormat == MTLPixelFormatR16Float) {
                                            exp_r16 = exp_tex;
                                        } else {
                                            exp_r16 = ensure_mfx_exp();
                                            id<MTLComputePipelineState> ep = mfx_finish_pipeline(2);
                                            if (exp_r16 && ep) {
                                                M4_PREP_DISPATCH();
                                                if (ok) {
                                                    if (compute_dirty) {
                                                        [ce4 barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageDispatch
                                                                     visibilityOptions:MTL4VisibilityOptionDevice];
                                                    }
                                                    [ce4 setComputePipelineState:ep];
                                                    M4_RESET_C();
                                                    [at_c setTexture:exp_tex.gpuResourceID atIndex:0];
                                                    [at_c setTexture:exp_r16.gpuResourceID atIndex:1];
                                                    [ce4 dispatchThreadgroups:MTLSizeMake(1, 1, 1) threadsPerThreadgroup:MTLSizeMake(1, 1, 1)];
                                                    ce4_stages_dirty |= MTLStageDispatch;
                                                    compute_dirty = 1;
                                                }
                                            }
                                        }
                                    } else {
                                        exp_r16 = unit_exp;
                                    }
                                }
                                id<MTLTexture> temporal_color = color_view;
                                if (mfx_temporal_clamp_enabled()
                                    && color_view.pixelFormat == MTLPixelFormatRGBA16Float
                                    && (color_view.usage & MTLTextureUsageShaderRead) != 0) {
                                    id<MTLComputePipelineState> cpso = mfx_temporal_clamp_pipeline();
                                    id<MTLTexture> clamp_color = cpso ? mfx_ensure_private_tex(
                                        &mfx_clamp_tex, &mfx_clamp_w, &mfx_clamp_h, &mfx_clamp_fmt, &mfx_clamp_usage,
                                        color_view.width, color_view.height, MTLPixelFormatRGBA16Float,
                                        MTLTextureUsageShaderRead | MTLTextureUsageShaderWrite | ts4.colorTextureUsage,
                                        cb_retain) : nil;
                                    if (clamp_color) {
                                        M4_PREP_DISPATCH();
                                        if (ok) {
                                            if (compute_dirty) {
                                                [ce4 barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageDispatch
                                                             visibilityOptions:MTL4VisibilityOptionDevice];
                                            }
                                            [ce4 setComputePipelineState:cpso];
                                            M4_RESET_C();
                                            [at_c setTexture:color_view.gpuResourceID atIndex:0];
                                            [at_c setTexture:clamp_color.gpuResourceID atIndex:1];
                                            [ce4 dispatchThreadgroups:MTLSizeMake((color_view.width + 7) / 8, (color_view.height + 7) / 8, 1)
                                                threadsPerThreadgroup:MTLSizeMake(8, 8, 1)];
                                            ce4_stages_dirty |= MTLStageDispatch;
                                            compute_dirty = 1;
                                            [cb_retain addObject:clamp_color];
                                            temporal_color = clamp_color;
                                        }
                                    }
                                }
                                M4_END_CE4();
                                M4_END_R4();
                                ts4.colorTexture = temporal_color;
                                ts4.depthTexture = depth_tex;
                                ts4.motionTexture = motion_tex;
                                ts4.outputTexture = out_tex;
                                ts4.exposureTexture = auto_exp ? nil : exp_r16;
                                ts4.reactiveMaskTexture = use_reactive ? reactive_tex : nil;
                                ts4.inputContentWidth = in_w;
                                ts4.inputContentHeight = in_h;
                                ts4.jitterOffsetX = (isfinite(jx) ? jx : 0.0f) * env_j_sign_x;
                                ts4.jitterOffsetY = (isfinite(jy) ? jy : 0.0f) * env_j_sign_y;
                                ts4.motionVectorScaleX = (isfinite(mvx) ? mvx : 1.0f) * env_mv_sign_x;
                                ts4.motionVectorScaleY = (isfinite(mvy) ? mvy : 1.0f) * env_mv_sign_y;
                                ts4.depthReversed = (uflags & 0x8ull) != 0 ? YES : NO;
                                ts4.preExposure = (isfinite(pre_exp) && pre_exp > 0.0f) ? pre_exp : 1.0f;
                                ts4.reset = (reset || just_created) ? YES : NO;
                                mtl4_sync_before_fx(cb4);
                                ts4.fence = mtl4_fence;
                                if (gt4_heap && gt_n < GT_MAX) {
                                    [cb4 writeTimestampIntoHeap:(id<MTL4CounterHeap>)gt4_heap atIndex:(NSUInteger)(2 * gt_n)];
                                    gt_cur = &gt_rec[gt_n]; memset(gt_cur, 0, sizeof(*gt_cur)); M4_GT_PRE();
                                    gt_cur->kind = 0; gt_cur->calls = 1;
                                    gt_cur->pipe = GT_MFX_TEMPORAL; gt_cur->pipes = 1; gt_cur->last_pipe = GT_MFX_TEMPORAL;
                                }
                                [ts4 encodeToCommandBuffer:cb4];
                                ts4.colorTexture = nil; ts4.depthTexture = nil;
                                ts4.motionTexture = nil; ts4.outputTexture = nil;
                                ts4.exposureTexture = nil; ts4.reactiveMaskTexture = nil;
                                if (gt4_heap && gt_cur) {
                                    [cb4 writeTimestampIntoHeap:(id<MTL4CounterHeap>)gt4_heap atIndex:(NSUInteger)(2 * gt_n + 1)];
                                    gt_n++; gt_cur = NULL;
                                }
                                mtl4_need_queue_bar = 1;
                                mtl4_rfence_armed = 0;
                                mtl4_last_was_render = 0;
                                id<MTLComputePipelineState> fp = mfx_finish_pipeline(dst_rgb9e5 ? 1 : 0);
                                if (fp) {
                                    struct mfx_finish_args fa = { out_w, out_h, use_sharp, 0.0f };
                                    M4_PREP_DISPATCH();
                                    if (ok) {
                                        [ce4 setComputePipelineState:fp];
                                        M4_RESET_C();
                                        [at_c setTexture:out_tex.gpuResourceID atIndex:0];
                                        [at_c setTexture:dst_tex.gpuResourceID atIndex:1];
                                        [at_c setAddress:M4_TLAB(&fa, sizeof(fa)) atIndex:0];
                                        [ce4 dispatchThreadgroups:MTLSizeMake((out_w + 7) / 8, (out_h + 7) / 8, 1)
                                            threadsPerThreadgroup:MTLSizeMake(8, 8, 1)];
                                        [ce4 barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageDispatch
                                                     visibilityOptions:MTL4VisibilityOptionDevice];
                                        ce4_stages_dirty |= MTLStageDispatch;
                                        compute_dirty = 0;
                                        did_mfx = 1;
                                    }
                                }
                            }
                        }
                    }
#endif
                    if (!did_mfx && (!mfx_temporal || memcmp(&mfx_temporal_k, &want, sizeof(want)) != 0)) {
                        if (mfx_temporal) {
                            if (!cb_retain) cb_retain = [NSMutableArray new];
                            [cb_retain addObject:mfx_temporal];
                            mfx_temporal = nil;
                        }
                        MTLFXTemporalScalerDescriptor *md = mfx_descriptor(want);
                        mfx_temporal = mfx_take_prewarmed(want) ?: [md newTemporalScalerWithDevice:device];
                        if (mfx_temporal) {
                            mfx_temporal_k = want;
                            just_created = 1;
                            mfx_remember(want);
                        }
                    }
                    if (!did_mfx && mfx_temporal) {
                        MTLTextureUsage req_reactive = 0;
                        if (use_reactive) {
                            if ([mfx_temporal respondsToSelector:@selector(reactiveMaskTextureUsage)]) {
                                req_reactive = ((MTLTextureUsage (*)(id, SEL))objc_msgSend)(mfx_temporal, @selector(reactiveMaskTextureUsage));
                            } else if ([mfx_temporal respondsToSelector:@selector(reactiveTextureUsage)]) {
                                req_reactive = ((MTLTextureUsage (*)(id, SEL))objc_msgSend)(mfx_temporal, @selector(reactiveTextureUsage));
                            }
                        }
                        int usage_ok = ((color_view.usage & mfx_temporal.colorTextureUsage) == mfx_temporal.colorTextureUsage)
                            && ((depth_tex.usage & mfx_temporal.depthTextureUsage) == mfx_temporal.depthTextureUsage)
                            && ((motion_tex.usage & mfx_temporal.motionTextureUsage) == mfx_temporal.motionTextureUsage)
                            && (!use_reactive || (reactive_tex.usage & req_reactive) == req_reactive);
                        if (!cb_retain) cb_retain = [NSMutableArray new];
                        MTLTextureUsage out_usage = mfx_temporal.outputTextureUsage;
#ifdef WINMAC_HAVE_FSR4
                        int try_fsr4 = fsr4_requested() && !atomic_load(&fsr4_failed);
                        if (try_fsr4) out_usage |= MTLTextureUsageShaderWrite;
#endif
                        id<MTLTexture> out_tex = usage_ok ? ensure_mfx_out(out_w, out_h, out_usage, cb_retain) : nil;
                        if (out_tex) {
                            id<MTLTexture> exp_r16 = nil;
                            if (!auto_exp) {
                                if (!title_wants_auto && exp_tex) {
                                    if (exp_tex.pixelFormat == MTLPixelFormatR16Float) {
                                        exp_r16 = exp_tex;
                                    } else {
                                        exp_r16 = ensure_mfx_exp();
                                        id<MTLComputePipelineState> ep = mfx_finish_pipeline(2);
                                        if (exp_r16 && ep) {
                                            M4_PREP_DISPATCH();
                                            if (ok) {
                                                if (compute_dirty) {
                                                    [ce4 barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageDispatch
                                                                 visibilityOptions:MTL4VisibilityOptionDevice];
                                                }
                                                [ce4 setComputePipelineState:ep];
                                                M4_RESET_C();
                                                [at_c setTexture:exp_tex.gpuResourceID atIndex:0];
                                                [at_c setTexture:exp_r16.gpuResourceID atIndex:1];
                                                [ce4 dispatchThreadgroups:MTLSizeMake(1, 1, 1) threadsPerThreadgroup:MTLSizeMake(1, 1, 1)];
                                                ce4_stages_dirty |= MTLStageDispatch;
                                                compute_dirty = 1;
                                            }
                                        }
                                    }
                                } else {
                                    exp_r16 = unit_exp;
                                }
                            }
                            id<MTLTexture> temporal_color = color_view;
                            if (mfx_temporal_clamp_enabled()
                                && color_view.pixelFormat == MTLPixelFormatRGBA16Float
                                && (color_view.usage & MTLTextureUsageShaderRead) != 0) {
                                id<MTLComputePipelineState> cpso = mfx_temporal_clamp_pipeline();
                                id<MTLTexture> clamp_color = cpso ? mfx_ensure_private_tex(
                                    &mfx_clamp_tex, &mfx_clamp_w, &mfx_clamp_h, &mfx_clamp_fmt, &mfx_clamp_usage,
                                    color_view.width, color_view.height, MTLPixelFormatRGBA16Float,
                                    MTLTextureUsageShaderRead | MTLTextureUsageShaderWrite | mfx_temporal.colorTextureUsage,
                                    cb_retain) : nil;
                                if (clamp_color) {
                                    M4_PREP_DISPATCH();
                                    if (ok) {
                                        if (compute_dirty) {
                                            [ce4 barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageDispatch
                                                         visibilityOptions:MTL4VisibilityOptionDevice];
                                        }
                                        [ce4 setComputePipelineState:cpso];
                                        M4_RESET_C();
                                        [at_c setTexture:color_view.gpuResourceID atIndex:0];
                                        [at_c setTexture:clamp_color.gpuResourceID atIndex:1];
                                        [ce4 dispatchThreadgroups:MTLSizeMake((color_view.width + 7) / 8, (color_view.height + 7) / 8, 1)
                                            threadsPerThreadgroup:MTLSizeMake(8, 8, 1)];
                                        ce4_stages_dirty |= MTLStageDispatch;
                                        compute_dirty = 1;
                                        [cb_retain addObject:clamp_color];
                                        temporal_color = clamp_color;
                                    }
                                }
                            }
                            // Flush Metal 4 work, run MetalFX Temporal / FSR 4 on retained Metal 3 CB via MTLSharedEvent, resume Metal 4.
                            M4_FLUSH_MID_CB(0);
                            if (!ok) break;
                            mfx_temporal.colorTexture = temporal_color;
                            mfx_temporal.depthTexture = depth_tex;
                            mfx_temporal.motionTexture = motion_tex;
                            mfx_temporal.outputTexture = out_tex;
                            mfx_temporal.exposureTexture = auto_exp ? nil : exp_r16;
                            mfx_temporal.reactiveMaskTexture = use_reactive ? reactive_tex : nil;
                            mfx_temporal.inputContentWidth = in_w;
                            mfx_temporal.inputContentHeight = in_h;
                            mfx_temporal.jitterOffsetX = (isfinite(jx) ? jx : 0.0f) * env_j_sign_x;
                            mfx_temporal.jitterOffsetY = (isfinite(jy) ? jy : 0.0f) * env_j_sign_y;
                            mfx_temporal.motionVectorScaleX = (isfinite(mvx) ? mvx : 1.0f) * env_mv_sign_x;
                            mfx_temporal.motionVectorScaleY = (isfinite(mvy) ? mvy : 1.0f) * env_mv_sign_y;
                            mfx_temporal.depthReversed = (uflags & 0x8ull) != 0 ? YES : NO;
                            mfx_temporal.preExposure = (isfinite(pre_exp) && pre_exp > 0.0f) ? pre_exp : 1.0f;
                            mfx_temporal.reset = (reset || just_created) ? YES : NO;
                            mfx_temporal.fence = nil; // Ordering handled by mtl4_xev shared event.
                            id<MTLCommandBuffer> mfx_cb = [queue commandBuffer];
                            mtl4_sync_to_m3(mfx_cb);
                            int encoded_fsr4 = 0;
#ifdef WINMAC_HAVE_FSR4
                            static u64 previous_f4;
                            static int previous_fsr4_m4;
                            u64 current_f4 = atomic_load(&fsr4_presents);
                            if (try_fsr4) {
                                if (!previous_fsr4_m4 || current_f4 != previous_f4 + 1) winmac_fsr4_invalidate();
                                encoded_fsr4 = winmac_fsr4_encode(mfx_cb, mfx_temporal, uflags);
                                if (encoded_fsr4 && atomic_fetch_add(&fsr4_encoded, 1) == 0)
                                    fprintf(stderr, "winmac_metal: first FSR 4 frame encoded %ux%u -> %ux%u\n", in_w, in_h, out_w, out_h);
                            }
                            if (!encoded_fsr4 && previous_fsr4_m4) mfx_temporal.reset = YES;
                            previous_fsr4_m4 = encoded_fsr4;
                            previous_f4 = current_f4;
#endif
                            if (!encoded_fsr4) [mfx_temporal encodeToCommandBuffer:mfx_cb];
                            mfx_temporal.colorTexture = nil; mfx_temporal.depthTexture = nil;
                            mfx_temporal.motionTexture = nil; mfx_temporal.outputTexture = nil;
                            mfx_temporal.exposureTexture = nil; mfx_temporal.reactiveMaskTexture = nil;
                            mtl4_sync_from_m3(mfx_cb);
                            u64 mfx_commit_ns = now_ns();
                            [mfx_cb addCompletedHandler:^(id<MTLCommandBuffer> done) {
                                atomic_fetch_sub(&cb_inflight, 1);
                                mtl4_slow_note(encoded_fsr4 ? "fsr4 on the Metal 3 queue" : "metalfx on the Metal 3 queue", mfx_commit_ns,
                                               done.kernelStartTime, done.kernelEndTime, done.GPUStartTime, done.GPUEndTime);
                                if (done.status == MTLCommandBufferStatusError) {
#ifdef WINMAC_HAVE_FSR4
                                    if (encoded_fsr4) atomic_store(&fsr4_failed, 1);
#endif
                                    if (error_word) atomic_fetch_add(error_word, 1);
                                } else if (gpu_word && done.status == MTLCommandBufferStatusCompleted
                                           && done.GPUEndTime > done.GPUStartTime && (done.GPUEndTime - done.GPUStartTime) < 60.0) {
                                    atomic_fetch_add(gpu_word, (u64)((done.GPUEndTime - done.GPUStartTime) * 1e9));
                                }
                            }];
                            atomic_fetch_add(&cb_inflight, 1);
                            commit_timed(mfx_cb);
                            id<MTLComputePipelineState> fp = mfx_finish_pipeline(dst_rgb9e5 ? 1 : 0);
                            if (fp) {
                                struct mfx_finish_args fa = { out_w, out_h, use_sharp, 0.0f };
                                M4_PREP_DISPATCH();
                                if (ok) {
                                    [ce4 setComputePipelineState:fp];
                                    M4_RESET_C();
                                    [at_c setTexture:out_tex.gpuResourceID atIndex:0];
                                    [at_c setTexture:dst_tex.gpuResourceID atIndex:1];
                                    [at_c setAddress:M4_TLAB(&fa, sizeof(fa)) atIndex:0];
                                    [ce4 dispatchThreadgroups:MTLSizeMake((out_w + 7) / 8, (out_h + 7) / 8, 1)
                                        threadsPerThreadgroup:MTLSizeMake(8, 8, 1)];
                                    [ce4 barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageDispatch
                                                 visibilityOptions:MTL4VisibilityOptionDevice];
                                    ce4_stages_dirty |= MTLStageDispatch;
                                    compute_dirty = 0;
                                    did_mfx = 1;
                                }
                            }
                        }
                    }
                }
                // Snapshot depth & motion vectors for MetalFX Frame Generation natively on Metal 4.
                mfx_fg_init();
                if (mfx_fg_enabled && mfx_fg_ok && depth_tex && motion_tex
                    && depth_tex.width == motion_tex.width && depth_tex.height == motion_tex.height
                    && (depth_tex.usage & MTLTextureUsageShaderRead) != 0
                    && (motion_tex.usage & MTLTextureUsageShaderRead) != 0) {
                    NSUInteger sw = (in_w > 0 && (NSUInteger)in_w <= depth_tex.width) ? (NSUInteger)in_w : depth_tex.width;
                    NSUInteger sh = (in_h > 0 && (NSUInteger)in_h <= depth_tex.height) ? (NSUInteger)in_h : depth_tex.height;
                    int depth_is_r32f = (depth_tex.pixelFormat == MTLPixelFormatR32Float);
                    int depth_ok = depth_is_r32f || mfx_is_depth_format(depth_tex.pixelFormat);
                    int snap_active = atomic_load_explicit(&fg_snap_valid, memory_order_acquire);
                    if (depth_ok && sw >= 64 && sh >= 64
                        && (!snap_active || (u64)sw * (u64)sh >= (u64)fg_snap_w * (u64)fg_snap_h)) {
                        id<MTLComputePipelineState> spso = mfx_fg_snap_pipeline(depth_is_r32f);
                        if (spso) {
                            if (!cb_retain) cb_retain = [NSMutableArray new];
                            id<MTLTexture> snap_d = mfx_ensure_private_tex(
                                &fg_depth_r32f, &fg_depth_w, &fg_depth_h, &fg_depth_fmt, &fg_depth_usage,
                                sw, sh, MTLPixelFormatR32Float,
                                MTLTextureUsageShaderRead | MTLTextureUsageShaderWrite, cb_retain);
                            id<MTLTexture> snap_m = mfx_ensure_private_tex(
                                &fg_motion_snap, &fg_mv_w, &fg_mv_h, &fg_mv_fmt, &fg_mv_usage,
                                sw, sh, motion_tex.pixelFormat,
                                MTLTextureUsageShaderRead | MTLTextureUsageShaderWrite, cb_retain);
                            if (snap_d && snap_m) {
                                float smv_sx = (isfinite(mvx) ? mvx : 1.0f) * env_mv_sign_x;
                                float smv_sy = (isfinite(mvy) ? mvy : 1.0f) * env_mv_sign_y;
                                struct fg_snap_args sa = {
                                    (uint32_t)sw, (uint32_t)sh,
                                    fg_mv_scale_custom ? fg_mv_sx : smv_sx,
                                    fg_mv_scale_custom ? fg_mv_sy : smv_sy,
                                    (uflags & 0x8ull) != 0 ? 1u : 0u,
                                    fg_clean() ? (env_preserve_motion ? 2u : 1u) : 0u,
                                };
                                M4_PREP_DISPATCH();
                                if (ok) {
                                    if (compute_dirty) {
                                        [ce4 barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageDispatch
                                                     visibilityOptions:MTL4VisibilityOptionDevice];
                                    }
                                    [ce4 setComputePipelineState:spso];
                                    M4_RESET_C();
                                    [at_c setTexture:depth_tex.gpuResourceID atIndex:0];
                                    [at_c setTexture:motion_tex.gpuResourceID atIndex:1];
                                    [at_c setTexture:snap_d.gpuResourceID atIndex:2];
                                    [at_c setTexture:snap_m.gpuResourceID atIndex:3];
                                    [at_c setAddress:M4_TLAB(&sa, sizeof(sa)) atIndex:0];
                                    [ce4 dispatchThreadgroups:MTLSizeMake((sw + 15) / 16, (sh + 15) / 16, 1)
                                        threadsPerThreadgroup:MTLSizeMake(16, 16, 1)];
                                    ce4_stages_dirty |= MTLStageDispatch;
                                    compute_dirty = 1;
                                    if (fg_project_enabled && !fg_project_failed && fg_risk_pso) {
                                        [ce4 barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageDispatch
                                                     visibilityOptions:MTL4VisibilityOptionDevice];
                                        id<MTLBuffer> rbuf = [device newBufferWithLength:sizeof(uint32_t)
                                                                                 options:MTLResourceStorageModeShared | MTLResourceHazardTrackingModeUntracked];
                                        if (rbuf) {
                                            make_resident(rbuf);
                                            if (!cb_retain) cb_retain = [NSMutableArray new];
                                            [cb_retain addObject:rbuf];
                                            if (!unres_list) unres_list = [NSMutableArray new];
                                            [unres_list addObject:rbuf];
                                            float rscale[2] = { sa.mv_sx, sa.mv_sy };
                                            [ce4 setComputePipelineState:fg_risk_pso];
                                            M4_RESET_C();
                                            [at_c setTexture:snap_m.gpuResourceID atIndex:0];
                                            [at_c setAddress:M4_TLAB(rscale, sizeof(rscale)) atIndex:0];
                                            [at_c setAddress:rbuf.gpuAddress atIndex:1];
                                            [ce4 dispatchThreadgroups:MTLSizeMake(1, 1, 1)
                                                threadsPerThreadgroup:MTLSizeMake(128, 1, 1)];
                                            if (!cb_post_done) cb_post_done = [NSMutableArray new];
                                            [cb_post_done addObject:[^(int ok_done) {
                                                fg_motion_result(!ok_done || *(const uint32_t *)rbuf.contents != 0);
                                            } copy]];
                                        } else {
                                            fg_motion_result(YES);
                                        }
                                    }
                                }
                                fg_snap_w = sw; fg_snap_h = sh;
                                fg_snap_mv_sx = smv_sx; fg_snap_mv_sy = smv_sy;
                                fg_snap_near = cam_near; fg_snap_far = cam_far;
                                fg_snap_fov = cam_fov; fg_snap_dt = cam_dt;
                                fg_snap_depth_rev = (uflags & 0x8ull) != 0 ? 1 : 0;
                                fg_snap_reset = reset ? 1 : 0;
                                atomic_store_explicit(&fg_snap_valid, 1, memory_order_release);
                            }
                        }
                    }
                }
                // MetalFX Spatial fallback (when mode == 1 or temporal unavailable).
                if (!did_mfx && umode != 2 && [MTLFXSpatialScalerDescriptor supportsDevice:device]) {
                    MTLFXSpatialScalerColorProcessingMode cm = (uflags & 1ull)
                        ? MTLFXSpatialScalerColorProcessingModeHDR
                        : MTLFXSpatialScalerColorProcessingModePerceptual;
                    struct mfx_spatial_key want;
                    memset(&want, 0, sizeof(want));
                    want.color_fmt = color_view.pixelFormat;
                    want.in_w = color_view.width; want.in_h = color_view.height;
                    want.out_w = out_w; want.out_h = out_h;
                    want.mode = cm;
#if WINMAC_HAVE_MTL4FX
                    if (mtl4_fx_enabled()) {
                        id<MTL4FXSpatialScaler> ss4 = (id<MTL4FXSpatialScaler>)mtl4_get_spatial_scaler(want, &cb_retain);
                        if (ss4 && (color_view.usage & ss4.colorTextureUsage) == ss4.colorTextureUsage) {
                            if (!cb_retain) cb_retain = [NSMutableArray new];
                            id<MTLTexture> out_tex = ensure_mfx_out(out_w, out_h, ss4.outputTextureUsage, cb_retain);
                            if (out_tex) {
                                M4_END_CE4();
                                M4_END_R4();
                                ss4.colorTexture = color_view;
                                ss4.outputTexture = out_tex;
                                ss4.inputContentWidth = in_w;
                                ss4.inputContentHeight = in_h;
                                mtl4_sync_before_fx(cb4);
                                ss4.fence = mtl4_fence;
                                if (gt4_heap && gt_n < GT_MAX) {
                                    [cb4 writeTimestampIntoHeap:(id<MTL4CounterHeap>)gt4_heap atIndex:(NSUInteger)(2 * gt_n)];
                                    gt_cur = &gt_rec[gt_n]; memset(gt_cur, 0, sizeof(*gt_cur)); M4_GT_PRE();
                                    gt_cur->kind = 0; gt_cur->calls = 1;
                                    gt_cur->pipe = GT_MFX_SPATIAL; gt_cur->pipes = 1; gt_cur->last_pipe = GT_MFX_SPATIAL;
                                }
                                [ss4 encodeToCommandBuffer:cb4];
                                ss4.colorTexture = nil; ss4.outputTexture = nil;
                                if (gt4_heap && gt_cur) {
                                    [cb4 writeTimestampIntoHeap:(id<MTL4CounterHeap>)gt4_heap atIndex:(NSUInteger)(2 * gt_n + 1)];
                                    gt_n++; gt_cur = NULL;
                                }
                                mtl4_need_queue_bar = 1;
                                mtl4_rfence_armed = 0;
                                mtl4_last_was_render = 0;
                                id<MTLComputePipelineState> fp = mfx_finish_pipeline(dst_rgb9e5 ? 1 : 0);
                                if (fp) {
                                    struct mfx_finish_args fa = { out_w, out_h, use_sharp, 0.0f };
                                    M4_PREP_DISPATCH();
                                    if (ok) {
                                        [ce4 setComputePipelineState:fp];
                                        M4_RESET_C();
                                        [at_c setTexture:out_tex.gpuResourceID atIndex:0];
                                        [at_c setTexture:dst_tex.gpuResourceID atIndex:1];
                                        [at_c setAddress:M4_TLAB(&fa, sizeof(fa)) atIndex:0];
                                        [ce4 dispatchThreadgroups:MTLSizeMake((out_w + 7) / 8, (out_h + 7) / 8, 1)
                                            threadsPerThreadgroup:MTLSizeMake(8, 8, 1)];
                                        [ce4 barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageDispatch
                                                     visibilityOptions:MTL4VisibilityOptionDevice];
                                        ce4_stages_dirty |= MTLStageDispatch;
                                        compute_dirty = 0;
                                        did_mfx = 1;
                                    }
                                }
                            }
                        }
                    }
#endif
                    if (!did_mfx && (!mfx_spatial || memcmp(&mfx_spatial_k, &want, sizeof(want)) != 0)) {
                        if (mfx_spatial) {
                            if (!cb_retain) cb_retain = [NSMutableArray new];
                            [cb_retain addObject:mfx_spatial];
                            mfx_spatial = nil;
                        }
                        MTLFXSpatialScalerDescriptor *sd = [MTLFXSpatialScalerDescriptor new];
                        sd.colorTextureFormat = want.color_fmt;
                        sd.outputTextureFormat = MTLPixelFormatRGBA16Float;
                        sd.inputWidth = want.in_w; sd.inputHeight = want.in_h;
                        sd.outputWidth = want.out_w; sd.outputHeight = want.out_h;
                        sd.colorProcessingMode = want.mode;
                        mfx_spatial = [sd newSpatialScalerWithDevice:device];
                        if (mfx_spatial) mfx_spatial_k = want;
                    }
                    if (!did_mfx && mfx_spatial && (color_view.usage & mfx_spatial.colorTextureUsage) == mfx_spatial.colorTextureUsage) {
                        if (!cb_retain) cb_retain = [NSMutableArray new];
                        id<MTLTexture> out_tex = ensure_mfx_out(out_w, out_h, mfx_spatial.outputTextureUsage, cb_retain);
                        if (out_tex) {
                            M4_FLUSH_MID_CB(0);
                            if (!ok) break;
                            mfx_spatial.colorTexture = color_view;
                            mfx_spatial.outputTexture = out_tex;
                            mfx_spatial.inputContentWidth = in_w;
                            mfx_spatial.inputContentHeight = in_h;
                            mfx_spatial.fence = nil;
                            id<MTLCommandBuffer> mfx_cb = [queue commandBuffer];
                            mtl4_sync_to_m3(mfx_cb);
                            [mfx_spatial encodeToCommandBuffer:mfx_cb];
                            mfx_spatial.colorTexture = nil; mfx_spatial.outputTexture = nil;
                            mtl4_sync_from_m3(mfx_cb);
                            [mfx_cb addCompletedHandler:^(id<MTLCommandBuffer> done) {
                                atomic_fetch_sub(&cb_inflight, 1);
                                if (done.status == MTLCommandBufferStatusError && error_word) atomic_fetch_add(error_word, 1);
                                else if (gpu_word && done.status == MTLCommandBufferStatusCompleted
                                         && done.GPUEndTime > done.GPUStartTime && (done.GPUEndTime - done.GPUStartTime) < 60.0) {
                                    atomic_fetch_add(gpu_word, (u64)((done.GPUEndTime - done.GPUStartTime) * 1e9));
                                }
                            }];
                            atomic_fetch_add(&cb_inflight, 1);
                            commit_timed(mfx_cb);
                            id<MTLComputePipelineState> fp = mfx_finish_pipeline(dst_rgb9e5 ? 1 : 0);
                            if (fp) {
                                struct mfx_finish_args fa = { out_w, out_h, use_sharp, 0.0f };
                                M4_PREP_DISPATCH();
                                if (ok) {
                                    [ce4 setComputePipelineState:fp];
                                    M4_RESET_C();
                                    [at_c setTexture:out_tex.gpuResourceID atIndex:0];
                                    [at_c setTexture:dst_tex.gpuResourceID atIndex:1];
                                    [at_c setAddress:M4_TLAB(&fa, sizeof(fa)) atIndex:0];
                                    [ce4 dispatchThreadgroups:MTLSizeMake((out_w + 7) / 8, (out_h + 7) / 8, 1)
                                        threadsPerThreadgroup:MTLSizeMake(8, 8, 1)];
                                    [ce4 barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageDispatch
                                                 visibilityOptions:MTL4VisibilityOptionDevice];
                                    ce4_stages_dirty |= MTLStageDispatch;
                                    compute_dirty = 0;
                                    did_mfx = 1;
                                }
                            }
                        }
                    }
                }
                if (!did_mfx) {
                    id<MTLComputePipelineState> sp = spatial_upscale_pipeline(dst_rgb9e5);
                    if (!sp) { ok = 0; break; }
                    uint32_t sizes[4] = { in_w, in_h, out_w, out_h };
                    M4_PREP_DISPATCH();
                    if (!ok) break;
                    if (compute_dirty) {
                        [ce4 barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageDispatch
                                     visibilityOptions:MTL4VisibilityOptionDevice];
                    }
                    [ce4 setComputePipelineState:sp];
                    M4_RESET_C();
                    [at_c setTexture:color_view.gpuResourceID atIndex:0];
                    [at_c setTexture:dst_tex.gpuResourceID atIndex:1];
                    [at_c setAddress:M4_TLAB(sizes, sizeof(sizes)) atIndex:0];
                    [ce4 dispatchThreadgroups:MTLSizeMake((out_w + 7) / 8, (out_h + 7) / 8, 1)
                        threadsPerThreadgroup:MTLSizeMake(8, 8, 1)];
                    [ce4 barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageDispatch
                                 visibilityOptions:MTL4VisibilityOptionDevice];
                    ce4_stages_dirty |= MTLStageDispatch;
                    compute_dirty = 0;
                }
                break;
            }
            case K_DRAIN: {
                if (len != 2) { ok = 0; break; }
                M4_FLUSH_MID_CB(o[0] != 0);
                break;
            }
            default:
                ok = 0;
            }
            if (!ok) break;
            at += len;
        }

        int stamped_mark = 0;
        if (ok && mtl4_gpu_trail_on() && mtl4_mark_buf && mtl4_mark_src) {
            u64 mark_val = last_serial + 1;
            ((u64 *)mtl4_mark_src.contents)[slot] = mark_val;
            M4_PREP_BLIT();
            if (ok) {
                if (ce4_stages_dirty & M4_CE_ALL3) {
                    [ce4 barrierAfterEncoderStages:(ce4_stages_dirty & M4_CE_ALL3)
                               beforeEncoderStages:MTLStageBlit
                                 visibilityOptions:MTL4VisibilityOptionDevice];
                }
                [ce4 copyFromBuffer:mtl4_mark_src sourceOffset:(NSUInteger)(slot * sizeof(u64))
                           toBuffer:mtl4_mark_buf destinationOffset:0 size:sizeof(u64)];
                ce4_stages_dirty |= MTLStageBlit;
                stamped_mark = 1;
            }
        }

        M4_END_CE4();
        M4_END_R4();
        free(clamped_at);
        free(rect_offs);

        if (!ok) {
            if (cb_open) [cb4 endCommandBuffer];
            if (mid_committed) {
                u64 err_serial = ++last_serial;
                atomic_store_explicit(&mtl4_last_serial_pub, err_serial, memory_order_release);
                if (scratch_used_slot >= 0) m4_scratch_serial[scratch_used_slot] = err_serial;
                if (rt_used_slot >= 0) m4_rt_serial[rt_used_slot] = err_serial;
                if (event) [q4 signalEvent:event value:err_serial];
            }
            if (gt4_heap) mtl4_gt_release(gt4_heap);
            if (unres_list) { for (id<MTLAllocation> al in unres_list) unresident(al); }
            if (cb_open) dispatch_semaphore_signal(mtl4_sem[slot]);
            a->bad = at;
            a->ok = 0;
            pthread_mutex_unlock(&submit_lock);
            return 0;
        }

        os_unfair_lock_lock(&residency_lock);
        drain_pending_residency();
        if (residency_dirty) {
            u64 t0 = commit_begin();
            pace_residency(residency);
            if (keep_ms() || detach_on()) keep_resident();
            residency_dirty = 0;
            commit_took(t0, "submit_mtl4");
        }
        os_unfair_lock_unlock(&residency_lock);

        [cb4 endCommandBuffer];
        u64 serial = ++last_serial;
        atomic_store_explicit(&mtl4_last_serial_pub, serial, memory_order_release);
        if (scratch_used_slot >= 0) m4_scratch_serial[scratch_used_slot] = serial;
        if (rt_used_slot >= 0) m4_rt_serial[rt_used_slot] = serial;

        dispatch_semaphore_t done_sem = mtl4_sem[slot];
        id done_gth = gt4_heap;
        int done_gtn = gt_n;
        struct gt_rec *done_gtr = NULL;
        if (done_gth && done_gtn > 0) {
            done_gtr = malloc((size_t)done_gtn * sizeof(struct gt_rec));
            if (done_gtr) memcpy(done_gtr, gt_rec, (size_t)done_gtn * sizeof(struct gt_rec));
        }

        NSMutableArray<id<MTLAllocation>> *sub4_defer_unres = defer_unresident_take();
        uint32_t cb_qgen = atomic_load_explicit(&mtl4_queue_gen, memory_order_relaxed);
        MTL4CommitOptions *opts = [MTL4CommitOptions new];
        u64 end_commit_ns = now_ns();
        [opts addFeedbackHandler:^(id<MTL4CommitFeedback> fb) {
            atomic_fetch_sub(&cb_inflight, 1);
            mtl4_slow_note("submit", end_commit_ns, 0, 0, fb.GPUStartTime, fb.GPUEndTime);
            atomic_store(&cb_last_done_ns, now_ns());
            int fb_ok = (fb.error == nil);
            if (fb.error) {
                if (error_word) atomic_fetch_add(error_word, 1);
                mtl4_note_fault_gen("submit", serial, cb_qgen, fb.error);
            } else if (gpu_word && fb.GPUEndTime > fb.GPUStartTime && (fb.GPUEndTime - fb.GPUStartTime) < 60.0) {
                atomic_fetch_add(gpu_word, (u64)((fb.GPUEndTime - fb.GPUStartTime) * 1e9));
            }
            if (done_gth) mtl4_gt_account_and_release(done_gth, done_gtr, done_gtr ? done_gtn : 0);
            free(done_gtr);
            if (cb_post_done) { for (void (^blk)(int) in cb_post_done) blk(fb_ok); }
            if (unres_list) { for (id<MTLAllocation> al in unres_list) unresident(al); }
            defer_unresident_drain(sub4_defer_unres);
            (void)cb_retain;
            mtl4_comp_mark(serial);
            dispatch_semaphore_signal(done_sem);
        }];

        atomic_fetch_add(&cb_inflight, 1);
        atomic_store(&cb_last_commit_ns, now_ns());
        [q4 commit:&cb4 count:1 options:opts];
        [q4 signalEvent:event value:serial];
        if (stamped_mark) mtl4_mark_expected = serial;
        mtl4_last_on_m3 = 0;

        a->serial = serial;
        a->ok = 1;
        pthread_mutex_unlock(&submit_lock);
        return 0;
    }

#undef M4_TLAB
#undef M4_GT_PRE
#undef M4_RESET_C
#undef M4_RESET_R
#undef M4_BLIT_RESET
#undef M4_END_R4
#undef M4_END_CE4
#undef M4_OPEN_CE4
#undef M4_PREP_DISPATCH
#undef M4_PREP_BLIT
#undef M4_PREP_ACCEL
#undef M4_BLIT_BARRIER
#undef M4_GT_OWN
#undef M4_GT_OWNED
#undef M4_MESH_DIRTY_WAR
#undef M4_FLUSH_MID_CB
}

static NTSTATUS submit_mtl4(struct submit_args *a)
{
    if (@available(macOS 26.0, *)) return submit_mtl4_impl(a);
    return 0;
}

#else

static NTSTATUS submit_mtl4(struct submit_args *a) { (void)a; return 0; }

#endif

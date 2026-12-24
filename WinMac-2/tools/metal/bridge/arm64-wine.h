#pragma once
// Native ARM64 Wine 12 + ARM64EC bridge helpers for tools/macos/metal-bridge.sh.
// Included inside the Objective-C translation unit after NTSTATUS, u64, and
// stream opcode constants (K_PASS, K_END_PASS, K_BARRIER) are defined.

#if defined(__aarch64__)
// Upstream Wine 12's client_surface view is created with NSViewNotSizable and can be
// hidden by macdrv_surface_flush() on GDI repaints (e.g. entering fullscreen). Auto-size
// it to the window's contentView, keep it visible, and match metal_view's frame so
// layer.bounds reflects fullscreen/window resizes immediately. Must run on the main thread.
static void sync_arm64_metal_view(void *mv_ptr)
{
    NSView *mv = (__bridge NSView *)mv_ptr;
    NSView *sv = [mv isKindOfClass:[NSView class]] ? mv.superview : nil;
    NSView *cv = sv ? sv.window.contentView : nil;
    if (sv && cv && sv != cv) {
        [cv setAutoresizesSubviews:YES];
        [sv setAutoresizingMask:NSViewWidthSizable | NSViewHeightSizable];
        if (sv.hidden) [sv setHidden:NO];
        if (!NSEqualRects(sv.frame, cv.bounds)) [sv setFrame:cv.bounds];
        if (!NSEqualRects(mv.frame, sv.bounds)) [mv setFrame:sv.bounds];
    }
}

// On native arm64 Metal, `memoryBarrierWithScope:afterStages:beforeStages:` with
// `MTLRenderStageFragment` in `afterStages` fails API validation and drops
// fragment UAV ordering. Detect passes containing an in-pass barrier followed by
// more commands so the pass can be split across a fence instead.
static int pass_has_inpass_barrier(const u64 *w, u64 words, u64 pos)
{
    while (pos < words) {
        u64 h = w[pos], l = (h >> 16) & 0xffff, k = h & 0xffff;
        if (l == 0 || pos + l > words || k == K_END_PASS || k == K_PASS) return 0;
        if (k == K_BARRIER) {
            u64 nxt = pos + l;
            while (nxt < words && (w[nxt] & 0xffff) == K_BARRIER) {
                u64 nl = (w[nxt] >> 16) & 0xffff;
                if (!nl || nxt + nl > words) break;
                nxt += nl;
            }
            if (nxt < words && (w[nxt] & 0xffff) != K_END_PASS && (w[nxt] & 0xffff) != K_PASS)
                return 1;
        }
        pos += l;
    }
    return 0;
}

#define WINMAC_ARM64_SPLIT_RENDER_PASS() do { \
    u64 nxt = at + len; \
    while (nxt < a->words && (w[nxt] & 0xffff) == K_BARRIER) { \
        u64 nl = (w[nxt] >> 16) & 0xffff; \
        if (!nl || nxt + nl > a->words) break; \
        nxt += nl; \
    } \
    if (!cur_pass_o || nxt >= a->words || (w[nxt] & 0xffff) == K_END_PASS || (w[nxt] & 0xffff) == K_PASS) { \
        END_RENDER \
    } else { \
        const u64 *so = cur_pass_o; \
        u64 s_rpipe = cur_rpipe, s_rdstate = cur_rdstate; \
        u64 s_rh[4][2]; memcpy(s_rh, cur_rh, sizeof(s_rh)); \
        u64 s_raster[7]; memcpy(s_raster, cur_raster, sizeof(s_raster)); \
        u64 s_blend[2]; memcpy(s_blend, cur_blend, sizeof(s_blend)); \
        u64 s_sref[2]; memcpy(s_sref, cur_sref, sizeof(s_sref)); \
        int s_has_raster = cur_has_raster, s_has_blend = cur_has_blend, s_has_sref = cur_has_sref; \
        MTLViewport s_vp[16]; u64 s_n_vp = cur_n_vp; \
        if (s_n_vp) memcpy(s_vp, cur_vp, (size_t)s_n_vp * sizeof(MTLViewport)); \
        MTLScissorRect s_sc[16]; u64 s_n_sc = cur_n_sc; \
        if (s_n_sc) memcpy(s_sc, cur_sc, (size_t)s_n_sc * sizeof(MTLScissorRect)); \
        uint8_t s_rarg_kind[4]; memcpy(s_rarg_kind, cur_rarg_kind, sizeof(s_rarg_kind)); \
        u64 s_rarg_off[4]; memcpy(s_rarg_off, cur_rarg_off, sizeof(s_rarg_off)); \
        u64 s_rarg_len[4]; memcpy(s_rarg_len, cur_rarg_len, sizeof(s_rarg_len)); \
        const void *s_rarg_ptr[4]; memcpy(s_rarg_ptr, cur_rarg_ptr, sizeof(s_rarg_ptr)); \
        struct saved_vb s_vb[25]; memcpy(s_vb, cur_vb, sizeof(s_vb)); \
        int s_rect_expanded = rect_expanded_next; \
        END_RENDER \
        int more_split = pass_has_inpass_barrier(w, a->words, nxt); \
        MTLRenderPassDescriptor *rpass = [MTLRenderPassDescriptor renderPassDescriptor]; \
        static const MTLStoreAction s_stores[2] = {MTLStoreActionStore, MTLStoreActionDontCare}; \
        for (int i = 0; i < 8; i++) { \
            const u64 *c = so + 5 * i; \
            if (!c[0]) continue; \
            __unsafe_unretained MTLRenderPassColorAttachmentDescriptor *d = rpass.colorAttachments[i]; \
            __unsafe_unretained id<MTLTexture> ct = OBJ(c[0]); \
            d.texture = ct; \
            d.level = c[1] & 0xffff; \
            if (ct.textureType == MTLTextureType3D) d.depthPlane = c[1] >> 16 & 0xffff; \
            else d.slice = c[1] >> 16 & 0xffff; \
            d.loadAction = MTLLoadActionLoad; \
            d.storeAction = more_split ? MTLStoreActionStore : s_stores[(c[2] >> 8 & 0xff) % 2]; \
        } \
        const u64 *sdp = so + 40, *sst = so + 44; \
        if (sdp[0]) { \
            __unsafe_unretained MTLRenderPassDepthAttachmentDescriptor *da = rpass.depthAttachment; \
            da.texture = OBJ(sdp[0]); \
            da.level = sdp[1] & 0xffff; \
            da.slice = sdp[1] >> 16 & 0xffff; \
            da.loadAction = MTLLoadActionLoad; \
            da.storeAction = more_split ? MTLStoreActionStore : s_stores[(sdp[2] >> 8 & 0xff) % 2]; \
        } \
        if (sst[0]) { \
            __unsafe_unretained MTLRenderPassStencilAttachmentDescriptor *sa = rpass.stencilAttachment; \
            sa.texture = OBJ(sst[0]); \
            sa.level = sst[1] & 0xffff; \
            sa.slice = sst[1] >> 16 & 0xffff; \
            sa.loadAction = MTLLoadActionLoad; \
            sa.storeAction = more_split ? MTLStoreActionStore : s_stores[(sst[2] >> 8 & 0xff) % 2]; \
        } \
        rpass.renderTargetWidth = so[48]; \
        rpass.renderTargetHeight = so[49]; \
        rpass.defaultRasterSampleCount = so[50] ? so[50] : 1; \
        if (so[51] > 1) rpass.renderTargetArrayLength = so[51]; \
        render = [commands renderCommandEncoderWithDescriptor:rpass]; \
        ENC_LABEL(render, 'R') \
        if (!render) { ok = 0; break; } \
        [render waitForFence:fence beforeStages:ALL_RENDER]; \
        pass_w = so[48]; \
        pass_h = so[49]; \
        cur_pass_o = so; \
        rect_expanded_next = s_rect_expanded; \
        if (s_rpipe) { [render setRenderPipelineState:OBJ(s_rpipe)]; cur_rpipe = s_rpipe; } \
        if (s_rdstate != ~0ull) { [render setDepthStencilState:s_rdstate ? OBJ(s_rdstate) : default_depth]; cur_rdstate = s_rdstate; } \
        if (s_has_raster) { \
            memcpy(cur_raster, s_raster, sizeof(cur_raster)); cur_has_raster = 1; \
            [render setCullMode:(MTLCullMode)s_raster[0]]; \
            [render setFrontFacingWinding:(MTLWinding)s_raster[1]]; \
            [render setTriangleFillMode:(MTLTriangleFillMode)s_raster[2]]; \
            [render setDepthBias:as_float(s_raster[3]) slopeScale:as_float(s_raster[4]) clamp:as_float(s_raster[5])]; \
            [render setDepthClipMode:(MTLDepthClipMode)s_raster[6]]; \
        } \
        if (s_n_vp) { memcpy(cur_vp, s_vp, (size_t)s_n_vp * sizeof(MTLViewport)); cur_n_vp = s_n_vp; [render setViewports:s_vp count:s_n_vp]; } \
        if (s_n_sc) { memcpy(cur_sc, s_sc, (size_t)s_n_sc * sizeof(MTLScissorRect)); cur_n_sc = s_n_sc; [render setScissorRects:s_sc count:s_n_sc]; } \
        if (s_has_blend) { \
            cur_blend[0] = s_blend[0]; cur_blend[1] = s_blend[1]; cur_has_blend = 1; \
            [render setBlendColorRed:as_float(s_blend[0]) green:as_float(s_blend[0] >> 32) blue:as_float(s_blend[1]) alpha:as_float(s_blend[1] >> 32)]; \
        } \
        if (s_has_sref) { \
            cur_sref[0] = s_sref[0]; cur_sref[1] = s_sref[1]; cur_has_sref = 1; \
            [render setStencilFrontReferenceValue:(uint32_t)s_sref[0] backReferenceValue:(uint32_t)s_sref[1]]; \
        } \
        for (int stg = 0; stg < 4; stg++) { \
            if (s_rh[stg][0]) { \
                cur_rh[stg][0] = s_rh[stg][0]; \
                if (stg == 0) [render setVertexBuffer:OBJ(s_rh[stg][0]) offset:0 atIndex:0]; \
                else if (stg == 1) [render setFragmentBuffer:OBJ(s_rh[stg][0]) offset:0 atIndex:0]; \
                else if (stg == 2) [render setMeshBuffer:OBJ(s_rh[stg][0]) offset:0 atIndex:0]; \
                else [render setObjectBuffer:OBJ(s_rh[stg][0]) offset:0 atIndex:0]; \
            } \
            if (s_rh[stg][1]) { \
                cur_rh[stg][1] = s_rh[stg][1]; \
                if (stg == 0) [render setVertexBuffer:OBJ(s_rh[stg][1]) offset:0 atIndex:1]; \
                else if (stg == 1) [render setFragmentBuffer:OBJ(s_rh[stg][1]) offset:0 atIndex:1]; \
                else if (stg == 2) [render setMeshBuffer:OBJ(s_rh[stg][1]) offset:0 atIndex:1]; \
                else [render setObjectBuffer:OBJ(s_rh[stg][1]) offset:0 atIndex:1]; \
            } \
            if (s_rarg_kind[stg] == 1 && tlab) { \
                cur_rtlab[stg] = 1; cur_rarg_kind[stg] = 1; cur_rarg_off[stg] = s_rarg_off[stg]; \
                if (stg == 0) [render setVertexBuffer:tlab offset:s_rarg_off[stg] atIndex:2]; \
                else if (stg == 1) [render setFragmentBuffer:tlab offset:s_rarg_off[stg] atIndex:2]; \
                else if (stg == 2) [render setMeshBuffer:tlab offset:s_rarg_off[stg] atIndex:2]; \
                else [render setObjectBuffer:tlab offset:s_rarg_off[stg] atIndex:2]; \
            } else if (s_rarg_kind[stg] == 2 && s_rarg_ptr[stg]) { \
                cur_rarg_kind[stg] = 2; cur_rarg_ptr[stg] = s_rarg_ptr[stg]; cur_rarg_len[stg] = s_rarg_len[stg]; \
                if (stg == 0) [render setVertexBytes:s_rarg_ptr[stg] length:s_rarg_len[stg] atIndex:2]; \
                else if (stg == 1) [render setFragmentBytes:s_rarg_ptr[stg] length:s_rarg_len[stg] atIndex:2]; \
                else if (stg == 2) [render setMeshBytes:s_rarg_ptr[stg] length:s_rarg_len[stg] atIndex:2]; \
                else [render setObjectBytes:s_rarg_ptr[stg] length:s_rarg_len[stg] atIndex:2]; \
            } \
        } \
        for (int vi = 0; vi < 25; vi++) { \
            if (!s_vb[vi].set) continue; \
            cur_vb[vi] = s_vb[vi]; \
            if (s_vb[vi].has_stride) \
                [render setVertexBuffer:s_vb[vi].buf offset:s_vb[vi].off attributeStride:s_vb[vi].stride atIndex:6 + vi]; \
            else \
                [render setVertexBuffer:s_vb[vi].buf offset:s_vb[vi].off atIndex:6 + vi]; \
        } \
    } \
} while (0)
#endif

// 26: alias `[src, src + size)` onto `[target, target + size)` in this task via mach_vm_remap.
struct vm_remap_args { u64 target, src, size, flags, ok, kr, out_addr; };
static NTSTATUS bridge_vm_remap(void *p)
{
    struct vm_remap_args *a = p;
    mach_vm_address_t dst = (mach_vm_address_t)a->target;
    vm_prot_t cur_prot = 0, max_prot = 0;
    kern_return_t kr = mach_vm_remap(
        mach_task_self(), &dst, (mach_vm_size_t)a->size, 0, (int)a->flags,
        mach_task_self(), (mach_vm_address_t)a->src, FALSE,
        &cur_prot, &max_prot, VM_INHERIT_COPY);
    a->kr = (u64)(uint32_t)kr;
    a->out_addr = (u64)dst;
    a->ok = (kr == KERN_SUCCESS && dst == (mach_vm_address_t)a->target) ? 1 : 0;
    return 0;
}

// 27: replace `[target, target + size)` with fresh private zeroed anonymous pages.
struct vm_detach_args { u64 target, size, ok; };
static NTSTATUS vm_detach(void *p)
{
    struct vm_detach_args *a = p;
    void *res = mmap((void *)(uintptr_t)a->target, (size_t)a->size,
                     PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_FIXED | MAP_ANON, -1, 0);
    a->ok = (res != MAP_FAILED && (uintptr_t)res == (uintptr_t)a->target) ? 1 : 0;
    return 0;
}

// 28: macOS host memory counters via sysctlbyname (hw.memsize, kern.memorystatus_level,
// vm.compressor_bytes_used, vm.swapusage).
struct host_memory_args { u64 ok, total, level, has_compressor, compressor, has_swap, swap; };
static NTSTATUS host_memory(void *p)
{
    struct host_memory_args *a = p;
    u64 total = 0, comp = 0;
    uint32_t level = 0;
    struct xsw_usage xsu;
    memset(&xsu, 0, sizeof(xsu));
    size_t sz = sizeof(total);
    int got_total = sysctlbyname("hw.memsize", &total, &sz, NULL, 0) == 0 && sz == sizeof(total) && total > 0;
    sz = sizeof(level);
    int got_level = sysctlbyname("kern.memorystatus_level", &level, &sz, NULL, 0) == 0 && sz == sizeof(level);
    if (!got_total || !got_level) {
        a->ok = 0;
        return 0;
    }
    a->total = total;
    a->level = level > 100 ? 100 : (u64)level;
    sz = sizeof(comp);
    if (sysctlbyname("vm.compressor_bytes_used", &comp, &sz, NULL, 0) == 0 && sz == sizeof(comp)) {
        a->has_compressor = 1;
        a->compressor = comp;
    } else {
        a->has_compressor = 0;
        a->compressor = 0;
    }
    sz = sizeof(xsu);
    if (sysctlbyname("vm.swapusage", &xsu, &sz, NULL, 0) == 0 && sz == sizeof(xsu)) {
        a->has_swap = 1;
        a->swap = (u64)xsu.xsu_used;
    } else {
        a->has_swap = 0;
        a->swap = 0;
    }
    a->ok = 1;
    return 0;
}

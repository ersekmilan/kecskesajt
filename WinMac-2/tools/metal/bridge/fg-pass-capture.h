// Opt-in render-pass depth & motion-vector capture for MetalFX Frame Generation
// (`WINMAC_METALFX_FG_PASS_CAPTURE=1`, off by default).
//
// Enables MetalFX Frame Generation on titles/modes that do not route through
// FidelityFX `K_TEMPORAL_UPSCALE` (such as Series X `type 6` / `WINMAC_UPSCALER=own`).
// Shared by both the Metal 3 (`metal-bridge.sh`) and Metal 4 (`mtl4-cmd-submit.h` /
// `mtl4-fx.h`) paths. Distinct from `WINMAC_METALFX_FG_FALLBACK`, which controls
// drawable-shortage fallback in `present()`.

static char fg_color_writes_key, fg_depth_compare_key;

enum {
    FG_DEPTH_WRITE = 1u << 8,
    FG_PASS_SIZES = 4,
};

struct fg_pass_targets {
    id<MTLTexture> depth;
    id<MTLTexture> motion;
    NSUInteger width, height;
    int depth_reversed;
};

static struct fg_pass_targets fg_pass_slots[FG_PASS_SIZES];
static _Atomic int fg_pass_ready = 0;
static int fg_temporal_seen = 0;
static int fg_snap_from_pass = 0;
static int fg_history_from_pass = 0;
static _Atomic u64 fg_pass_logged = 0;

// Independent of lazy `mfx_fg_init()` so `make_graphics` / `make_depth` tag
// pipelines and depth-stencil states from frame 0 (including prewarmed PSOs).
static int fg_pass_capture_enabled(void)
{
    static dispatch_once_t once;
    static int enabled = 0;
    dispatch_once(&once, ^{
        const char *e = getenv("WINMAC_METALFX_FG_PASS_CAPTURE");
        enabled = (e && !strcmp(e, "1")) ? 1 : 0;
    });
    return enabled;
}

static int fg_pass_reverse_z_override(void)
{
    static dispatch_once_t once;
    static int rev = -1;
    dispatch_once(&once, ^{
        const char *e = getenv("WINMAC_METALFX_FG_REVERSE_Z");
        if (e && !strcmp(e, "0")) rev = 0;
        else if (e && !strcmp(e, "1")) rev = 1;
    });
    return rev;
}

static inline int fg_pass_reverse_for_compare(NSUInteger compare)
{
    switch ((MTLCompareFunction)compare) {
    case MTLCompareFunctionGreater:
    case MTLCompareFunctionGreaterEqual:
        return 1;
    case MTLCompareFunctionLess:
    case MTLCompareFunctionLessEqual:
        return 0;
    default:
        return -1;
    }
}

static inline id<MTLTexture> fg_pass_valid_tex(
    id<MTLTexture> tex, NSUInteger level, NSUInteger slice, NSUInteger w, NSUInteger h)
{
    if (!tex || tex.textureType != MTLTextureType2D || level != 0 || slice != 0
        || tex.width != w || tex.height != h
        || !(tex.usage & MTLTextureUsageShaderRead)) {
        return nil;
    }
    return tex;
}

static struct fg_pass_targets *fg_pass_find_targets(id<MTLTexture> color)
{
    struct fg_pass_targets *best = NULL;
    for (int i = 0; i < FG_PASS_SIZES; i++) {
        struct fg_pass_targets *t = &fg_pass_slots[i];
        if (!t->depth || !t->motion) continue;
        if (color && t->width == color.width && t->height == color.height) return t;
        if (!best || t->width * t->height > best->width * best->height) best = t;
    }
    return best;
}

static void fg_pass_note_targets_raw(
    id<MTLTexture> const colors[8], const NSUInteger color_lvls[8], const NSUInteger color_slcs[8],
    const MTLLoadAction color_loads[8], const MTLStoreAction color_stores[8],
    id<MTLTexture> depth_in, NSUInteger d_lvl, NSUInteger d_slc,
    MTLLoadAction d_load, MTLStoreAction d_store, double d_clear,
    NSUInteger w, NSUInteger h, NSUInteger array_len, unsigned writes, int reverse_z)
{
    if (w < 640 || h < 360 || array_len > 1) return;

    id<MTLTexture> depth = fg_pass_valid_tex(depth_in, d_lvl, d_slc, w, h);
    if (depth && depth.pixelFormat != MTLPixelFormatDepth32Float
        && depth.pixelFormat != MTLPixelFormatDepth32Float_Stencil8) {
        depth = nil;
    }

    struct fg_pass_targets *slot = NULL, *smallest = &fg_pass_slots[0];
    for (int i = 0; i < FG_PASS_SIZES; i++) {
        struct fg_pass_targets *t = &fg_pass_slots[i];
        if (t->width == w && t->height == h) { slot = t; break; }
        if (t->width * t->height < smallest->width * smallest->height) smallest = t;
    }

    id<MTLTexture> motion = nil;
    for (int i = 0; i < 8; i++) {
        id<MTLTexture> tex = fg_pass_valid_tex(colors[i], color_lvls[i], color_slcs[i], w, h);
        if (!tex || tex.pixelFormat != MTLPixelFormatRG16Float) continue;
        if (!motion && (writes & (1u << i)) && color_stores[i] == MTLStoreActionStore) {
            motion = tex;
        } else if (slot && slot->motion == tex
                   && (color_loads[i] != MTLLoadActionLoad || color_stores[i] != MTLStoreActionStore)) {
            slot->motion = nil;
        }
    }

    int depth_written = depth && (writes & FG_DEPTH_WRITE) && d_store == MTLStoreActionStore;
    if (!depth_written && slot && depth && slot->depth == depth
        && (d_load != MTLLoadActionLoad || d_store != MTLStoreActionStore)) {
        slot->depth = nil;
    }

    if (depth_written || motion) {
        if (!slot) {
            if (w * h >= smallest->width * smallest->height) {
                slot = smallest;
                *slot = (struct fg_pass_targets){ .depth = nil, .motion = nil, .width = w, .height = h, .depth_reversed = -1 };
            }
        }
        if (slot) {
            if (depth_written) {
                if (reverse_z < 0 && d_load == MTLLoadActionClear) {
                    reverse_z = (d_clear == 0.0) ? 1 : (d_clear == 1.0 ? 0 : -1);
                }
                if (reverse_z >= 0 || slot->depth != depth) slot->depth_reversed = reverse_z;
                slot->depth = depth;
            }
            if (motion) slot->motion = motion;
        }
    }

    atomic_store_explicit(&fg_pass_ready, !fg_temporal_seen && fg_pass_find_targets(nil) != NULL, memory_order_release);
}

static void fg_pass_note_m3_pass(MTLRenderPassDescriptor *pass, unsigned writes, int reverse_z)
{
    if (!pass) return;
    id<MTLTexture> colors[8] = {nil};
    NSUInteger lvls[8] = {0}, slcs[8] = {0};
    MTLLoadAction loads[8] = {MTLLoadActionDontCare};
    MTLStoreAction stores[8] = {MTLStoreActionDontCare};
    NSUInteger w = pass.renderTargetWidth, h = pass.renderTargetHeight;
    for (int i = 0; i < 8; i++) {
        MTLRenderPassColorAttachmentDescriptor *ca = pass.colorAttachments[i];
        colors[i] = ca.texture;
        lvls[i] = ca.level;
        slcs[i] = ca.slice;
        loads[i] = ca.loadAction;
        stores[i] = ca.storeAction;
        if (colors[i] && (!w || !h)) { w = colors[i].width; h = colors[i].height; }
    }
    MTLRenderPassDepthAttachmentDescriptor *da = pass.depthAttachment;
    id<MTLTexture> dtex = da.texture;
    if (dtex && (!w || !h)) { w = dtex.width; h = dtex.height; }
    fg_pass_note_targets_raw(
        colors, lvls, slcs, loads, stores,
        dtex, da.level, da.slice, da.loadAction, da.storeAction, da.clearDepth,
        w, h, pass.renderTargetArrayLength, writes, reverse_z);
}

#if WINMAC_HAVE_MTL4
static void fg_pass_note_m4_pass(
    MTL4RenderPassDescriptor *pass, NSUInteger w, NSUInteger h, NSUInteger arr,
    unsigned writes, int reverse_z) API_AVAILABLE(macos(26.0))
{
    if (!pass) return;
    id<MTLTexture> colors[8] = {nil};
    NSUInteger lvls[8] = {0}, slcs[8] = {0};
    MTLLoadAction loads[8] = {MTLLoadActionDontCare};
    MTLStoreAction stores[8] = {MTLStoreActionDontCare};
    for (int i = 0; i < 8; i++) {
        MTLRenderPassColorAttachmentDescriptor *ca = pass.colorAttachments[i];
        colors[i] = ca.texture;
        lvls[i] = ca.level;
        slcs[i] = ca.slice;
        loads[i] = ca.loadAction;
        stores[i] = ca.storeAction;
        if (colors[i] && (!w || !h)) { w = colors[i].width; h = colors[i].height; }
    }
    MTLRenderPassDepthAttachmentDescriptor *da = pass.depthAttachment;
    id<MTLTexture> dtex = da.texture;
    if (dtex && (!w || !h)) { w = dtex.width; h = dtex.height; }
    fg_pass_note_targets_raw(
        colors, lvls, slcs, loads, stores,
        dtex, da.level, da.slice, da.loadAction, da.storeAction, da.clearDepth,
        w, h, arr, writes, reverse_z);
}
#endif

// Detects when an incoming K_PASS is about to clear or discard a previously
// recorded (depth, motion) pair so the caller can snapshot it before the pass.
static int fg_pass_will_overwrite(const u64 *o, struct fg_pass_targets **out_slot)
{
    if (!fg_pass_capture_enabled() || fg_temporal_seen
        || atomic_load_explicit(&fg_snap_valid, memory_order_acquire)) {
        return 0;
    }
    struct fg_pass_targets *best = fg_pass_find_targets(nil);
    if (!best || !best->depth || !best->motion) return 0;

    static const MTLLoadAction loads[3] = { MTLLoadActionLoad, MTLLoadActionClear, MTLLoadActionDontCare };
    static const MTLStoreAction stores[2] = { MTLStoreActionStore, MTLStoreActionDontCare };
    for (int i = 0; i < 8; i++) {
        const u64 *c = o + 5 * i;
        if (!c[0]) continue;
        __unsafe_unretained id<MTLTexture> ct = OBJ(c[0]);
        if (ct == best->motion) {
            MTLLoadAction la = loads[(c[2] & 0xff) % 3];
            MTLStoreAction sa = stores[((c[2] >> 8) & 0xff) % 2];
            if (la != MTLLoadActionLoad || sa != MTLStoreActionStore) {
                *out_slot = best;
                return 1;
            }
        }
    }
    const u64 *dp = o + 40;
    if (dp[0]) {
        __unsafe_unretained id<MTLTexture> dt = OBJ(dp[0]);
        if (dt == best->depth) {
            MTLLoadAction la = loads[(dp[2] & 0xff) % 3];
            MTLStoreAction sa = stores[((dp[2] >> 8) & 0xff) % 2];
            if (la != MTLLoadActionLoad || sa != MTLStoreActionStore) {
                *out_slot = best;
                return 1;
            }
        }
    }
    return 0;
}

static void fg_pass_reset_frame(void)
{
    for (int i = 0; i < FG_PASS_SIZES; i++) {
        fg_pass_slots[i] = (struct fg_pass_targets){ .depth = nil, .motion = nil, .width = 0, .height = 0, .depth_reversed = -1 };
    }
    fg_temporal_seen = 0;
    atomic_store_explicit(&fg_pass_ready, 0, memory_order_release);
}

static void fg_pass_log_once(const char *where, id<MTLTexture> d, id<MTLTexture> m, int rev, float mv_sx, float mv_sy)
{
    if (atomic_fetch_add(&fg_pass_logged, 1) == 0) {
        fprintf(stderr,
                "winmac_metal: FG pass-capture active (%s, depth=%lux%lu fmt=%lu rev=%d, mv=%lux%lu fmt=%lu, mv_scale=%.2f,%.2f)\n",
                where ?: "pass",
                (unsigned long)d.width, (unsigned long)d.height, (unsigned long)d.pixelFormat, rev,
                (unsigned long)m.width, (unsigned long)m.height, (unsigned long)m.pixelFormat,
                mv_sx, mv_sy);
    }
}

static void fg_pass_populate_snap_meta(const struct fg_pass_targets *t, int rev)
{
    fg_snap_w = t->width;
    fg_snap_h = t->height;
    fg_snap_mv_sx = 1.0f;
    fg_snap_mv_sy = 1.0f;
    fg_snap_near = 0.1f;
    fg_snap_far = 1000.0f;
    fg_snap_fov = 60.0f;
    fg_snap_dt = 0.0f;
    fg_snap_depth_rev = rev;
    fg_snap_reset = 0;
    fg_snap_from_pass = 1;
}

static int fg_pass_capture_m3(id<MTLTexture> color)
{
    struct fg_pass_targets *t = fg_temporal_seen ? NULL : fg_pass_find_targets(color);
    if (!t || !t->depth || !t->motion) return 0;
    id<MTLComputePipelineState> spso = mfx_fg_snap_pipeline(0);
    if (!spso) return 0;

    NSUInteger w = t->width, h = t->height;
    id<MTLTexture> snap_d = mfx_ensure_private_tex(
        &fg_depth_r32f, &fg_depth_w, &fg_depth_h, &fg_depth_fmt, &fg_depth_usage,
        w, h, MTLPixelFormatR32Float, MTLTextureUsageShaderRead | MTLTextureUsageShaderWrite, nil);
    id<MTLTexture> snap_m = mfx_ensure_private_tex(
        &fg_motion_snap, &fg_mv_w, &fg_mv_h, &fg_mv_fmt, &fg_mv_usage,
        w, h, t->motion.pixelFormat, MTLTextureUsageShaderRead | MTLTextureUsageShaderWrite, nil);
    if (!snap_d || !snap_m) return 0;

    int ov = fg_pass_reverse_z_override();
    int rev = (ov >= 0) ? ov : (t->depth_reversed == 1 ? 1 : 0);
    float smv_sx = fg_mv_scale_custom ? fg_mv_sx : 1.0f;
    float smv_sy = fg_mv_scale_custom ? fg_mv_sy : 1.0f;
    struct fg_snap_args sa = {
        (uint32_t)w, (uint32_t)h, smv_sx, smv_sy, (uint32_t)(rev ? 1u : 0u),
        fg_clean() ? 1u : 0u,
    };

    id<MTLCommandBuffer> cb = [queue commandBuffer];
    if (!cb) return 0;
    id<MTLComputeCommandEncoder> ce = [cb computeCommandEncoder];
    if (!ce) return 0;
    [ce waitForFence:fence];
    [ce setComputePipelineState:spso];
    [ce setTexture:t->depth atIndex:0];
    [ce setTexture:t->motion atIndex:1];
    [ce setTexture:snap_d atIndex:2];
    [ce setTexture:snap_m atIndex:3];
    [ce setBytes:&sa length:sizeof(sa) atIndex:0];
    [ce dispatchThreadgroups:MTLSizeMake((w + 15) / 16, (h + 15) / 16, 1)
       threadsPerThreadgroup:MTLSizeMake(16, 16, 1)];
    if (fg_project_enabled && !fg_project_failed && fg_risk_pso) {
        [ce memoryBarrierWithScope:MTLBarrierScopeTextures];
        id<MTLBuffer> result = fg_motion_risk(ce, snap_m, sa.mv_sx, sa.mv_sy);
        if (result) {
            [cb addCompletedHandler:^(id<MTLCommandBuffer> done) {
                fg_motion_result(done.status != MTLCommandBufferStatusCompleted ||
                                 *(const uint32_t *)result.contents != 0);
            }];
        } else {
            fg_motion_result(YES);
        }
    }
    [ce updateFence:fence];
    [ce endEncoding];
    [cb commit];

    fg_pass_populate_snap_meta(t, rev);
    fg_pass_log_once("m3-present", t->depth, t->motion, rev, smv_sx, smv_sy);
    return 1;
}

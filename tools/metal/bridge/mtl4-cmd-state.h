// Metal 4 live command path runtime state, ring allocators, argument tables,
// fault circuit breaker, disjoint blit hazard tracking, RT descriptors,
// cross-queue interop helpers, and MTL4CounterHeap GPU timestamp pool.
//
// Included by tools/macos/metal-bridge.sh before submit(). All macOS 26+ APIs
// are guarded by WINMAC_HAVE_MTL4 and @available(macOS 26.0, *) so both
// -arch x86_64 and -arch arm64 compile cleanly at -mmacosx-version-min=15.0.

#if WINMAC_HAVE_MTL4

enum {
    MTL4_CMD_RING = 32,
    MTL4_COMP_RING = 64,
    MTL4_FAULT_RING = 16,
    GT4_POOL_MAX = 20,
    GT4_HEAVY_RESERVE = 8,
};

static int mtl4_cmd_is_active = 0;
static _Atomic int mtl4_gpu_halted = 0;
static _Atomic int mtl4_post_fault_bar = 0;

static __strong id mtl4_queue;
static id<MTLSharedEvent> mtl4_xev;
static _Atomic u64 mtl4_xval = 0;
// Counts the presents that are done. An event of its own: the main queue signals `mtl4_xev` too, and a present handed over
// late (present_when_done, mtl4-fx.h) would signal a lower value there after a higher one.
static id<MTLSharedEvent> mtl4_disp_ev;
static _Atomic u64 mtl4_disp_val = 0;
static _Atomic u64 mtl4_last_serial_pub = 0;
static int mtl4_last_on_m3 = 0;
static int mtl4_need_queue_bar = 0;

static id<MTLFence> mtl4_fence;
static id<MTLFence> mtl4_rfence;
static int mtl4_rfence_armed = 0;
static int mtl4_last_was_render = 0;

static __strong id mtl4_alloc[MTL4_CMD_RING];
static __strong id mtl4_cb[MTL4_CMD_RING];
static dispatch_semaphore_t mtl4_sem[MTL4_CMD_RING];
static id<MTLBuffer> mtl4_tlab_buf[MTL4_CMD_RING];
static uint8_t *mtl4_tlab_ptr[MTL4_CMD_RING];
static uint64_t mtl4_tlab_gpu[MTL4_CMD_RING];
static size_t mtl4_tlab_cap[MTL4_CMD_RING];
static u64 mtl4_ring_idx = 0;

static __strong id mtl4_at_c;
static __strong id mtl4_at_r[4]; // 0=vertex, 1=fragment, 2=mesh, 3=object
static __strong id mtl4_at_clear;

static id<MTLBuffer> mtl4_mesh_war_buf;
static uint64_t mtl4_mesh_war_gpu = 0;
static uint32_t mtl4_mesh_war_tog = 0;

static id<MTLBuffer> mtl4_rt_size_buf;
static uint64_t mtl4_rt_size_off = 0;
enum { MTL4_RT_SIZE_BUF_BYTES = 65536 };

// --- Switches (all default-safe; WINMAC_METAL4_CMD defaults OFF) ---

static int mtl4_cmd_enabled(void)
{
    static int on = -1;
    if (on < 0) {
        const char *e = getenv("WINMAC_METAL4_CMD");
        on = (e && !strcmp(e, "1")) ? 1 : 0;
    }
    return on;
}

static int mtl4_cmd_active(void)
{
    return mtl4_cmd_is_active;
}

static int mtl4_tbdr_pipe_on(void)
{
    static int on = -1;
    if (on < 0) {
        const char *e = getenv("WINMAC_MTL4_TBDR_PIPE");
        on = (e && !strcmp(e, "0")) ? 0 : 1;
    }
    return on;
}

// WINMAC_MTL4_EARLY_COMMIT=<ms> (off unless set): a submission that has been encoded for <ms> is committed in parts
// (mtl4-cmd-submit.h). For Macs where the GPU waits for the submit thread; one the GPU holds back gains nothing.
static _Atomic u64 mtl4_early_parts;
static u64 mtl4_early_commit_ns(void)
{
    static long long ns = -1;
    if (ns < 0) {
        const char *e = getenv("WINMAC_MTL4_EARLY_COMMIT");
        double ms = e ? atof(e) : 0;
        ns = ms > 0 && ms < 1000 ? (long long)(ms * 1e6) : 0;
        if (ns) fprintf(stderr, "winmac_metal: submissions are committed in parts every %.2f ms of encoding (WINMAC_MTL4_EARLY_COMMIT)\n", ms);
    }
    return (u64)ns;
}
static int mtl4_blit_coalesce_mode(void)
{
    static int mode = -1;
    if (mode < 0) {
        const char *e = getenv("WINMAC_MTL4_BLIT_COALESCE");
        if (!e || !e[0]) mode = 1;
        else {
            int v = atoi(e);
            mode = (v <= 0) ? 0 : (v >= 2 ? 2 : 1);
        }
    }
    return mode;
}

static int mtl4_halt_on_fault(void)
{
    static int on = -1;
    if (on < 0) {
        const char *e = getenv("WINMAC_MTL4_HALT_ON_FAULT");
        on = (e && !strcmp(e, "0")) ? 0 : 1;
    }
    return on;
}

static int mtl4_wait_secs(void)
{
    static int secs = -1;
    if (secs < 0) {
        const char *e = getenv("WINMAC_MTL4_WAIT_SECS");
        int v = (e && e[0]) ? atoi(e) : 20;
        if (v < 6) v = 6;
        if (v > 60) v = 60;
        secs = v;
    }
    return secs;
}

static int mtl4_mesh_war_mode(void)
{
    static int on = -1;
    if (on < 0) {
        const char *e = getenv("WINMAC_MTL4_MESH_WAR");
        on = (e && !strcmp(e, "0")) ? 0 : 1;
    }
    return on;
}

static int mtl4_rt_split_n(void)
{
    static int n = -1;
    if (n < 0) {
        const char *e = getenv("WINMAC_MTL4_RT_SPLIT");
        if (!e || !e[0]) n = 0;
        else {
            int v = atoi(e);
            n = v > 0 ? v : 0;
        }
    }
    return n;
}

// --- Out-of-order completion watermark ---

static os_unfair_lock mtl4_comp_lock = OS_UNFAIR_LOCK_INIT;
static _Atomic u64 mtl4_comp_head = 0;
static uint8_t mtl4_comp_done[MTL4_COMP_RING];

static void mtl4_comp_mark(u64 serial)
{
    os_unfair_lock_lock(&mtl4_comp_lock);
    u64 head = atomic_load_explicit(&mtl4_comp_head, memory_order_relaxed);
    if (serial > head) {
        if (serial - head < MTL4_COMP_RING) {
            mtl4_comp_done[serial & (MTL4_COMP_RING - 1)] = 1;
            while (mtl4_comp_done[(head + 1) & (MTL4_COMP_RING - 1)]) {
                head++;
                mtl4_comp_done[head & (MTL4_COMP_RING - 1)] = 0;
            }
        } else {
            // Gap wider than ring: advance directly to avoid stalling forever.
            memset(mtl4_comp_done, 0, sizeof(mtl4_comp_done));
            head = serial;
        }
        atomic_store_explicit(&mtl4_comp_head, head, memory_order_release);
    }
    os_unfair_lock_unlock(&mtl4_comp_lock);

    if (completion_word && head > 0) {
        u64 seen = atomic_load_explicit(completion_word, memory_order_relaxed);
        while (seen < head && !atomic_compare_exchange_weak(completion_word, &seen, head)) {}
    }
}

static u64 mtl4_safe_done_serial(void)
{
    u64 ev_val = event ? event.signaledValue : 0ull;
    u64 hd_val = atomic_load_explicit(&mtl4_comp_head, memory_order_acquire);
    return ev_val < hd_val ? ev_val : hd_val;
}

// --- GPU fault circuit breaker & bounded semaphore wait ---

static os_unfair_lock mtl4_fault_lock = OS_UNFAIR_LOCK_INIT;
static u64 mtl4_fault_ts[MTL4_FAULT_RING];
static unsigned mtl4_fault_count = 0;
static u64 mtl4_fault_last_ns = 0;
static _Atomic u64 mtl4_fault_logged = 0;

static long mtl4_iogpu_err_code(NSError *err, int depth)
{
    if (!err || depth > 4) return 0;
    if ([err.domain isEqualToString:@"IOGPUCommandQueueErrorDomain"]) return (long)err.code;
    NSError *under = err.userInfo[NSUnderlyingErrorKey];
    if ([under isKindOfClass:[NSError class]]) {
        long c = mtl4_iogpu_err_code(under, depth + 1);
        if (c) return c;
    }
    NSArray *multi = err.userInfo[NSMultipleUnderlyingErrorsKey];
    if ([multi isKindOfClass:[NSArray class]]) {
        for (id item in multi) {
            if ([item isKindOfClass:[NSError class]]) {
                long c = mtl4_iogpu_err_code((NSError *)item, depth + 1);
                if (c) return c;
            }
        }
    }
    return 0;
}

static void mtl4_wake_all_waiters(void)
{
    u64 serial = atomic_load_explicit(&mtl4_last_serial_pub, memory_order_acquire);
    u64 xval = atomic_load_explicit(&mtl4_xval, memory_order_acquire);
    if (event && serial > event.signaledValue) event.signaledValue = serial;
    if (mtl4_xev && xval > mtl4_xev.signaledValue) mtl4_xev.signaledValue = xval;
    u64 shown = atomic_load_explicit(&mtl4_disp_val, memory_order_acquire);
    if (mtl4_disp_ev && shown > mtl4_disp_ev.signaledValue) mtl4_disp_ev.signaledValue = shown;
    if (completion_word && serial > 0) {
        u64 seen = atomic_load(completion_word);
        while (seen < serial && !atomic_compare_exchange_weak(completion_word, &seen, serial)) {}
    }
}

static void mtl4_bootstrap_fence(id<MTL4CommandQueue> q, id<MTLFence> f) API_AVAILABLE(macos(26.0))
{
    if (!device || !q || !f) return;
    id<MTL4CommandAllocator> alloc = [device newCommandAllocator];
    id<MTL4CommandBuffer> cb = [device newCommandBuffer];
    if (!alloc || !cb) return;
    [cb beginCommandBufferWithAllocator:alloc];
    id<MTL4ComputeCommandEncoder> ce = [cb computeCommandEncoder];
    if (ce) {
        [ce updateFence:f afterEncoderStages:(MTLStageDispatch | MTLStageBlit | MTLStageAccelerationStructure)];
        [ce endEncoding];
    }
    [cb endCommandBuffer];
    MTL4CommitOptions *opts = [MTL4CommitOptions new];
    [opts addFeedbackHandler:^(id<MTL4CommitFeedback> fb) {
        (void)fb; (void)alloc; (void)cb;
    }];
    [q commit:&cb count:1 options:opts];
}

static void mtl4_sync_before_fx(id<MTL4CommandBuffer> cb) API_AVAILABLE(macos(26.0))
{
    if (!cb || !mtl4_fence) return;
    if (!mtl4_rfence_armed && !mtl4_need_queue_bar && !atomic_load(&mtl4_post_fault_bar)) return;
    id<MTL4ComputeCommandEncoder> ce = [cb computeCommandEncoder];
    if (!ce) return;
    const MTLStages ce_all = MTLStageDispatch | MTLStageBlit | MTLStageAccelerationStructure;
    [ce waitForFence:mtl4_fence beforeEncoderStages:ce_all];
    if (mtl4_rfence_armed && mtl4_rfence) [ce waitForFence:mtl4_rfence beforeEncoderStages:ce_all];
    if (mtl4_need_queue_bar || atomic_exchange(&mtl4_post_fault_bar, 0)) {
        [ce barrierAfterQueueStages:MTLStageAll beforeStages:ce_all
                  visibilityOptions:MTL4VisibilityOptionDevice | MTL4VisibilityOptionResourceAlias];
        mtl4_need_queue_bar = 0;
    }
    [ce updateFence:mtl4_fence afterEncoderStages:ce_all];
    [ce endEncoding];
    mtl4_rfence_armed = 0;
}

#include "mtl4-queue-recovery.h"

// Keep the first diagnostic for each replacement even if the old queue exhausted
// the shared limit. A late callback must never roll the generation back.
static int mtl4_first_replacement_fault(int is_disp, uint32_t gen)
{
    static _Atomic uint32_t newest[2] = {1, 1};
    _Atomic uint32_t *seen = &newest[is_disp];
    uint32_t prev = atomic_load_explicit(seen, memory_order_relaxed);
    while (gen > prev) {
        if (atomic_compare_exchange_weak_explicit(seen, &prev, gen, memory_order_relaxed, memory_order_relaxed))
            return 1;
    }
    return 0;
}

static int mtl4_note_fault_gen(const char *where, u64 serial, uint32_t qgen, NSError *err) API_AVAILABLE(macos(26.0))
{
    if (!err) return 0;
    int is_disp = where && (!strcmp(where, "present_fg_disp") || !strcmp(where, "present_real"));
    uint32_t cur_gen = is_disp
        ? atomic_load_explicit(&mtl4_disp_gen, memory_order_acquire)
        : atomic_load_explicit(&mtl4_queue_gen, memory_order_acquire);
    if (qgen != 0 && qgen < cur_gen) return 0;
    uint32_t arm_gen = qgen ? qgen : cur_gen;
    long code = (long)err.code;
    long iogpu = mtl4_iogpu_err_code(err, 0);
    // Innocent victim of an earlier fault does not count toward halt budget.
    if (iogpu == 5) return 0;

    u64 logged = atomic_fetch_add(&mtl4_fault_logged, 1);
    int first = cur_gen > 1 && mtl4_gpu_trail_on() && mtl4_first_replacement_fault(is_disp, cur_gen);
    if (logged < 16 || first) {
        say_memory("a Metal 4 GPU error");
        fprintf(stderr, "winmac_metal: mtl4 %s serial %llu failed: domain=%s code=%ld iogpu=%ld (%s)\n",
                where ?: "?", serial, err.domain.UTF8String ?: "?", code, iogpu,
                err.localizedDescription.UTF8String ?: "?");
        if (mtl4_gpu_trail_on()) mtl4_log_trail(where, serial);
    }

    if (!mtl4_halt_on_fault()) {
        atomic_store(&mtl4_post_fault_bar, 1);
        return 0;
    }

    int fatal = (code == (long)MTL4CommandQueueErrorAccessRevoked || iogpu == 4 || iogpu == 11);
    int is_timeout = (code == (long)MTL4CommandQueueErrorTimeout || iogpu == 2 || iogpu == 3);
    int halt_now = fatal;

    if (!halt_now && is_timeout) {
        u64 now = now_ns();
        os_unfair_lock_lock(&mtl4_fault_lock);
        if (now - mtl4_fault_last_ns >= 350000000ull) {
            mtl4_fault_last_ns = now;
            mtl4_fault_ts[mtl4_fault_count++ & (MTL4_FAULT_RING - 1)] = now;
            unsigned recent = 0;
            unsigned n = mtl4_fault_count < MTL4_FAULT_RING ? mtl4_fault_count : MTL4_FAULT_RING;
            for (unsigned i = 0; i < n; i++) {
                if (now - mtl4_fault_ts[i] <= 15000000000ull) recent++;
            }
            if (recent >= 3) halt_now = 1;
        }
        os_unfair_lock_unlock(&mtl4_fault_lock);
    }

    if (halt_now) {
        if (mtl4_queue_recovery_on()) {
            if (is_disp && atomic_load_explicit(&mtl4_disp_replaces, memory_order_acquire) < MTL4_MAX_QUEUE_REPLACES) {
                mtl4_arm_recover(&mtl4_disp_recover_pending, arm_gen, fatal ? 2u : 1u);
                atomic_store(&mtl4_post_fault_bar, 1);
                return 0;
            }
            if (!is_disp && atomic_load_explicit(&mtl4_queue_replaces, memory_order_acquire) < MTL4_MAX_QUEUE_REPLACES) {
                mtl4_arm_recover(&mtl4_recover_pending, arm_gen, fatal ? 2u : 1u);
                atomic_store(&mtl4_post_fault_bar, 1);
                return 0;
            }
        }
        if (!atomic_exchange(&mtl4_gpu_halted, 1)) {
            fprintf(stderr, "winmac_metal: mtl4 halting further submissions after %s (code=%ld iogpu=%ld)\n",
                    fatal ? "fatal GPU fault" : "repeated GPU timeouts", code, iogpu);
        }
        mtl4_wake_all_waiters();
        return 1;
    }

    atomic_store(&mtl4_post_fault_bar, 1);
    return 0;
}

static int mtl4_wait_sem(dispatch_semaphore_t sem, const char *where)
{
    int limit_s = mtl4_wait_secs();
    int waited = 0;
    while (waited < limit_s) {
        if (atomic_load(&mtl4_gpu_halted)) return 0;
        int slice = (limit_s - waited < 5) ? (limit_s - waited) : 5;
        dispatch_time_t dl = dispatch_time(DISPATCH_TIME_NOW, (int64_t)slice * NSEC_PER_SEC);
        if (dispatch_semaphore_wait(sem, dl) == 0) return 1;
        waited += slice;
    }
    if (!atomic_exchange(&mtl4_gpu_halted, 1)) {
        fprintf(stderr, "winmac_metal: mtl4 semaphore timeout (%ds) in %s; halting submissions\n",
                limit_s, where ?: "?");
    }
    mtl4_wake_all_waiters();
    return 0;
}

// --- TLAB bump allocator (replaces Metal 3 setBytes) ---

static uint64_t mtl4_tlab_push(
    uint8_t *tlab_ptr, uint64_t tlab_gpu, size_t tlab_cap, size_t *tlab_used,
    const void *bytes, size_t len,
    NSMutableArray **cb_retain, NSMutableArray **unres_list)
{
    if (!bytes || !len) return tlab_gpu;
    size_t aligned = (len + 15u) & ~(size_t)15u;
    if (tlab_ptr && *tlab_used + aligned <= tlab_cap) {
        size_t off = *tlab_used;
        memcpy(tlab_ptr + off, bytes, len);
        *tlab_used = off + aligned;
        return tlab_gpu + (uint64_t)off;
    }
    size_t alloc_len = aligned < 256u ? 256u : aligned;
    id<MTLBuffer> tmp = [device newBufferWithLength:alloc_len
                                            options:MTLResourceStorageModeShared | MTLResourceHazardTrackingModeUntracked];
    if (!tmp) {
        static _Atomic int tlab_oom_logged = 0;
        if (!atomic_exchange(&tlab_oom_logged, 1))
            fprintf(stderr, "winmac_metal: mtl4_tlab_push fallback allocation failed (%zu bytes)\n", alloc_len);
        return 0;
    }
    memcpy(tmp.contents, bytes, len);
    make_resident(tmp);
    if (!*cb_retain) *cb_retain = [NSMutableArray new];
    [*cb_retain addObject:tmp];
    if (!*unres_list) *unres_list = [NSMutableArray new];
    [*unres_list addObject:tmp];
    return tmp.gpuAddress;
}

// --- Late command buffers (#452) ---
// A command buffer that completes more than WINMAC_MTL4_SLOW_MS (default 500, 0 = off) after its commit is named
// once on stderr with where its time went: before the GPU started it (queued or waiting for an event) or on the GPU.
static void mtl4_slow_note(const char *where, u64 commit_ns, double ks, double ke, double gs, double ge)
{
    static int lim = -1;
    if (lim < 0) { const char *e = getenv("WINMAC_MTL4_SLOW_MS"); lim = (e && e[0]) ? atoi(e) : 500; }
    if (lim <= 0) return;
    u64 t = now_ns();
    if (t < commit_ns || (t - commit_ns) / 1000000ull < (u64)lim) return;
    double c = (double)commit_ns / 1e9;
    fprintf(stderr, "winmac_metal: late command buffer (%s): committed at %.3f s, done %.0f ms after commit; kernel start +%.0f end +%.0f, gpu start +%.0f end +%.0f ms; xev %llu/%llu inflight %d\n",
            where, c, (double)(t - commit_ns) / 1e6,
            ks > 0 ? (ks - c) * 1e3 : -1.0, ke > 0 ? (ke - c) * 1e3 : -1.0,
            gs > 0 ? (gs - c) * 1e3 : -1.0, ge > 0 ? (ge - c) * 1e3 : -1.0,
            mtl4_xev ? (unsigned long long)mtl4_xev.signaledValue : 0ull, (unsigned long long)mtl4_xval,
            (int)atomic_load(&cb_inflight));
}

// --- Cross-queue sync helpers (MTL4 queue <-> Metal 3 queue) ---

static void mtl4_sync_to_m3(id<MTLCommandBuffer> m3_cb)
{
    if (!mtl4_cmd_is_active || !m3_cb || !mtl4_xev) return;
    if (@available(macOS 26.0, *)) {
        if (!mtl4_last_on_m3) {
            id<MTL4CommandQueue> q4 = (id<MTL4CommandQueue>)mtl4_queue;
            u64 v = ++mtl4_xval;
            [q4 signalEvent:mtl4_xev value:v];
            [m3_cb encodeWaitForEvent:mtl4_xev value:v];
            mtl4_last_on_m3 = 1;
        }
    }
}

static void mtl4_sync_from_m3(id<MTLCommandBuffer> m3_cb)
{
    if (!mtl4_cmd_is_active || !m3_cb || !mtl4_xev) return;
    if (@available(macOS 26.0, *)) {
        id<MTL4CommandQueue> q4 = (id<MTL4CommandQueue>)mtl4_queue;
        u64 v = ++mtl4_xval;
        [m3_cb encodeSignalEvent:mtl4_xev value:v];
        [q4 waitForEvent:mtl4_xev value:v];
        mtl4_last_on_m3 = 0;
        mtl4_need_queue_bar = 1;
    }
}

// --- Wait handler ---

static NTSTATUS wait_mtl4(struct wait_args *a)
{
    @autoreleasepool {
        if (atomic_load(&mtl4_gpu_halted)) {
            a->done = last_serial;
            return 0;
        }
        u64 t0 = now_ns();
        [event waitUntilSignaledValue:a->serial timeoutMS:a->timeout_ms];
        static int early = -1;
        if (early < 0) {
            const char *e = getenv("WINMAC_METAL_COMPLETION_EARLY");
            early = !(e && strcmp(e, "0") == 0);
        }
        if (completion_word && early && event.signaledValue >= a->serial) {
            u64 sig = event.signaledValue, seen = atomic_load(completion_word);
            while (seen < sig && !atomic_compare_exchange_weak(completion_word, &seen, sig)) {}
        } else if (completion_word && getenv("WINMAC_METAL_COMPLETION_SPIN") == NULL) {
            u64 limit = t0 + a->timeout_ms * 1000000ull;
            while (atomic_load(completion_word) < a->serial && now_ns() < limit) usleep(30);
        }
        a->done = event.signaledValue;
    }
    return 0;
}

// --- Disjoint upload & blit hazard tracker (guarded by submit_lock) ---

enum {
    M4_BUF_HT_SIZE = 4096,
    M4_BUF_REC_CAP = 16384,
    M4_BUF_NODE_CAP = 32768,
    M4_BUF_LARGE_CAP = 128,
    M4_TEX_HT_SIZE = 2048,
    M4_TEX_REC_CAP = 8192,
};

struct m4_buf_rec {
    u64 lo, hi;
    uint8_t is_write;
};

struct m4_buf_node {
    uint32_t rec;
    uint32_t next;
};

struct m4_buf_state {
    uint32_t rec_n, node_n, large_n;
    uint32_t small_w_n, large_w_n;
    u64 small_any_lo, small_any_hi;
    u64 small_w_lo, small_w_hi;
    uint16_t gen;
    uint16_t ht_gen[M4_BUF_HT_SIZE];
    uint32_t ht_head[M4_BUF_HT_SIZE];
    struct m4_buf_rec recs[M4_BUF_REC_CAP];
    struct m4_buf_node nodes[M4_BUF_NODE_CAP];
    struct m4_buf_rec large[M4_BUF_LARGE_CAP];
};

static struct m4_buf_state m4_buf_st;

static inline void m4_buf_state_reset(struct m4_buf_state *st)
{
    st->rec_n = 0;
    st->node_n = 0;
    st->large_n = 0;
    st->small_w_n = 0;
    st->large_w_n = 0;
    st->small_any_lo = ~0ull;
    st->small_any_hi = 0;
    st->small_w_lo = ~0ull;
    st->small_w_hi = 0;
    st->gen++;
    if (st->gen == 0) {
        memset(st->ht_gen, 0, sizeof(st->ht_gen));
        st->gen = 1;
    }
}

static inline uint32_t m4_buf_page_bucket(u64 page)
{
    return (uint32_t)(((page * 0x9e3779b97f4a7c15ull) >> 52) & (M4_BUF_HT_SIZE - 1));
}

static int m4_buf_has_hazard(const struct m4_buf_state *st, u64 lo, u64 hi, int is_write)
{
    if (hi <= lo) return 0;
    lo &= ~3ull;
    hi = (hi + 3ull) & ~3ull;

    if (st->large_n && (is_write || st->large_w_n)) {
        for (uint32_t i = 0; i < st->large_n; i++) {
            const struct m4_buf_rec *r = &st->large[i];
            if ((is_write || r->is_write) && lo < r->hi && r->lo < hi) return 1;
        }
    }
    if (!st->rec_n) return 0;
    if (is_write) {
        if (hi <= st->small_any_lo || lo >= st->small_any_hi) return 0;
    } else {
        if (!st->small_w_n || hi <= st->small_w_lo || lo >= st->small_w_hi) return 0;
    }

    u64 p0 = lo >> 12, p1 = (hi - 1) >> 12;
    if (p1 - p0 >= 16) {
        if (st->rec_n > 512) return 1;
        for (uint32_t i = 0; i < st->rec_n; i++) {
            const struct m4_buf_rec *r = &st->recs[i];
            if ((is_write || r->is_write) && lo < r->hi && r->lo < hi) return 1;
        }
        return 0;
    }

    for (u64 p = p0; p <= p1; p++) {
        uint32_t b = m4_buf_page_bucket(p);
        if (st->ht_gen[b] != st->gen) continue;
        for (uint32_t ni = st->ht_head[b]; ni != 0xffffffffu; ni = st->nodes[ni].next) {
            const struct m4_buf_rec *r = &st->recs[st->nodes[ni].rec];
            if ((is_write || r->is_write) && lo < r->hi && r->lo < hi) return 1;
        }
    }
    return 0;
}

static int m4_buf_record(struct m4_buf_state *st, u64 lo, u64 hi, int is_write)
{
    if (hi <= lo) return 1;
    lo &= ~3ull;
    hi = (hi + 3ull) & ~3ull;

    u64 p0 = lo >> 12, p1 = (hi - 1) >> 12;
    u64 np = p1 - p0 + 1;
    if (np > 16) {
        if (st->large_n >= M4_BUF_LARGE_CAP) return 0;
        st->large[st->large_n++] = (struct m4_buf_rec){ lo, hi, (uint8_t)(is_write != 0) };
        if (is_write) st->large_w_n++;
        return 1;
    }
    if (st->rec_n >= M4_BUF_REC_CAP || st->node_n + np > M4_BUF_NODE_CAP) return 0;
    uint32_t ri = st->rec_n++;
    st->recs[ri] = (struct m4_buf_rec){ lo, hi, (uint8_t)(is_write != 0) };
    if (lo < st->small_any_lo) st->small_any_lo = lo;
    if (hi > st->small_any_hi) st->small_any_hi = hi;
    if (is_write) {
        st->small_w_n++;
        if (lo < st->small_w_lo) st->small_w_lo = lo;
        if (hi > st->small_w_hi) st->small_w_hi = hi;
    }
    for (u64 p = p0; p <= p1; p++) {
        uint32_t b = m4_buf_page_bucket(p);
        uint32_t head = (st->ht_gen[b] == st->gen) ? st->ht_head[b] : 0xffffffffu;
        uint32_t ni = st->node_n++;
        st->nodes[ni] = (struct m4_buf_node){ ri, head };
        st->ht_gen[b] = st->gen;
        st->ht_head[b] = ni;
    }
    return 1;
}

struct m4_tex_rec {
    uintptr_t base;
    uint16_t lvl, slc;
    uint8_t is_write;
    uint32_t x0, y0, z0, x1, y1, z1;
    uint32_t next;
};

struct m4_tex_state {
    uint32_t rec_n;
    uint16_t gen;
    uint16_t ht_gen[M4_TEX_HT_SIZE];
    uint32_t ht_head[M4_TEX_HT_SIZE];
    struct m4_tex_rec recs[M4_TEX_REC_CAP];
};

static struct m4_tex_state m4_tex_st;

static inline void m4_tex_state_reset(struct m4_tex_state *st)
{
    st->rec_n = 0;
    st->gen++;
    if (st->gen == 0) {
        memset(st->ht_gen, 0, sizeof(st->ht_gen));
        st->gen = 1;
    }
}

static inline uint32_t m4_tex_bucket(uintptr_t base, uint16_t lvl, uint16_t slc)
{
    u64 k = ((u64)base) ^ (((u64)lvl << 17) | ((u64)slc << 31));
    return (uint32_t)(((k * 0x9e3779b97f4a7c15ull) >> 53) & (M4_TEX_HT_SIZE - 1));
}

static inline int m4_tex_canon(id<MTLTexture> tex, u64 lvl, u64 slc,
                               uintptr_t *out_base, uint16_t *out_lvl, uint16_t *out_slc)
{
    if (!tex) return 0;
    id<MTLTexture> parent = tex.parentTexture;
    if (tex.buffer != nil || (parent && parent.buffer != nil)) return 0; // aliases buffer memory
    *out_base = (uintptr_t)(__bridge void *)(parent ?: tex);
    *out_lvl = (uint16_t)(lvl + tex.parentRelativeLevel);
    *out_slc = (uint16_t)(slc + tex.parentRelativeSlice);
    return 1;
}

static int m4_tex_has_hazard(const struct m4_tex_state *st, int mode,
                             uintptr_t base, uint16_t lvl, uint16_t slc,
                             u64 ox, u64 oy, u64 oz, u64 sx, u64 sy, u64 sz, int is_write)
{
    uint32_t b = m4_tex_bucket(base, lvl, slc);
    if (st->ht_gen[b] != st->gen) return 0;
    uint32_t x0 = (uint32_t)ox, y0 = (uint32_t)oy, z0 = (uint32_t)oz;
    uint32_t x1 = (uint32_t)(ox + sx), y1 = (uint32_t)(oy + sy), z1 = (uint32_t)(oz + sz);
    if (mode == 1) {
        x0 &= ~63u;
        y0 &= ~63u;
        x1 = (x1 + 63u) & ~63u;
        y1 = (y1 + 63u) & ~63u;
    }
    for (uint32_t i = st->ht_head[b]; i != 0xffffffffu; i = st->recs[i].next) {
        const struct m4_tex_rec *r = &st->recs[i];
        if (r->base != base || r->lvl != lvl || r->slc != slc) continue;
        if (!is_write && !r->is_write) continue;
        if (x0 < r->x1 && r->x0 < x1 && y0 < r->y1 && r->y0 < y1 && z0 < r->z1 && r->z0 < z1) return 1;
    }
    return 0;
}

static int m4_tex_record(struct m4_tex_state *st, int mode,
                         uintptr_t base, uint16_t lvl, uint16_t slc,
                         u64 ox, u64 oy, u64 oz, u64 sx, u64 sy, u64 sz, int is_write)
{
    if (st->rec_n >= M4_TEX_REC_CAP) return 0;
    uint32_t x0 = (uint32_t)ox, y0 = (uint32_t)oy, z0 = (uint32_t)oz;
    uint32_t x1 = (uint32_t)(ox + sx), y1 = (uint32_t)(oy + sy), z1 = (uint32_t)(oz + sz);
    if (mode == 1) {
        x0 &= ~63u;
        y0 &= ~63u;
        x1 = (x1 + 63u) & ~63u;
        y1 = (y1 + 63u) & ~63u;
    }
    uint32_t b = m4_tex_bucket(base, lvl, slc);
    uint32_t head = (st->ht_gen[b] == st->gen) ? st->ht_head[b] : 0xffffffffu;
    uint32_t ri = st->rec_n++;
    st->recs[ri] = (struct m4_tex_rec){
        base, lvl, slc, (uint8_t)(is_write != 0),
        x0, y0, z0, x1, y1, z1, head
    };
    st->ht_gen[b] = st->gen;
    st->ht_head[b] = ri;
    return 1;
}

// --- Metal 4 RT descriptor builders (mirrors rt_bottom / rt_top) ---

static MTL4PrimitiveAccelerationStructureDescriptor *rt_bottom4(
    const u64 *g, u64 n, u64 usage, u64 unmapped) API_AVAILABLE(macos(26.0))
{
    NSMutableArray<MTL4AccelerationStructureGeometryDescriptor *> *list = [NSMutableArray arrayWithCapacity:(NSUInteger)n];
    for (u64 i = 0; i < n; i++, g += RT_GEOMETRY_WORDS) {
        MTL4AccelerationStructureTriangleGeometryDescriptor *d = [MTL4AccelerationStructureTriangleGeometryDescriptor new];
        u64 triangles = g[7];
        __unsafe_unretained id<MTLBuffer> vb = g[0] ? OBJ(g[0]) : nil;
        __unsafe_unretained id<MTLBuffer> ib = (g[6] && g[4]) ? OBJ(g[4]) : nil;
        if (triangles) {
            int gone = unmapped && (g[0] == unmapped || (g[6] && g[4] == unmapped));
            int vshort = !vb || g[1] + g[11] > vb.length;
            int ishort = g[6] && (!ib || g[5] + g[12] > ib.length);
            if (!(usage & 0x200) && (gone || vshort || ishort)) {
                u64 k = atomic_fetch_add(&rt_emptied, 1);
                if (k < 20 || k % 1000 == 0)
                    fprintf(stderr, "winmac_metal: a structure build's geometry is built with no triangle (%llu so far): %s (%llu triangles)\n",
                            k + 1, gone ? "its title memory is no longer mapped"
                            : vshort ? "its vertex buffer is shorter than the build reads"
                            : "its index buffer is shorter than the build reads", triangles);
                triangles = 0;
            }
        }
        if (vb && g[1] < vb.length) {
            u64 vlen = g[11] ? g[11] : (vb.length - g[1]);
            if (g[1] + vlen > vb.length) vlen = vb.length - g[1];
            d.vertexBuffer = MTL4BufferRangeMake(vb.gpuAddress + g[1], vlen);
        }
        d.vertexStride = (NSUInteger)g[2];
        d.vertexFormat = (MTLAttributeFormat)g[3];
        if (g[6] && ib && g[5] < ib.length) {
            u64 ilen = g[12] ? g[12] : (ib.length - g[5]);
            if (g[5] + ilen > ib.length) ilen = ib.length - g[5];
            d.indexBuffer = MTL4BufferRangeMake(ib.gpuAddress + g[5], ilen);
            d.indexType = g[6] == 2 ? MTLIndexTypeUInt32 : MTLIndexTypeUInt16;
        }
        d.triangleCount = (NSUInteger)triangles;
        d.opaque = g[8] != 0;
        if (g[9]) {
            __unsafe_unretained id<MTLBuffer> xb = OBJ(g[9]);
            if (xb && g[10] + 48 <= xb.length) {
                d.transformationMatrixBuffer = MTL4BufferRangeMake(xb.gpuAddress + g[10], 48);
                d.transformationMatrixLayout = MTLMatrixLayoutRowMajor;
            }
        }
        [list addObject:d];
    }
    MTL4PrimitiveAccelerationStructureDescriptor *p = [MTL4PrimitiveAccelerationStructureDescriptor new];
    p.geometryDescriptors = list;
    p.usage = (MTLAccelerationStructureUsage)(usage & 0xff);
    return p;
}

static MTL4IndirectInstanceAccelerationStructureDescriptor *rt_top4(
    u64 instances, u64 instances_at, u64 count, u64 count_at, u64 most, u64 usage) API_AVAILABLE(macos(26.0))
{
    MTL4IndirectInstanceAccelerationStructureDescriptor *d = [MTL4IndirectInstanceAccelerationStructureDescriptor new];
    __unsafe_unretained id<MTLBuffer> ibuf = instances ? OBJ(instances) : nil;
    __unsafe_unretained id<MTLBuffer> cbuf = count ? OBJ(count) : nil;
    u64 stride = sizeof(MTLIndirectAccelerationStructureInstanceDescriptor);
    if (ibuf && instances_at < ibuf.length) {
        u64 ilen = most * stride;
        if (instances_at + ilen > ibuf.length) ilen = ibuf.length - instances_at;
        d.instanceDescriptorBuffer = MTL4BufferRangeMake(ibuf.gpuAddress + instances_at, ilen);
    }
    d.instanceDescriptorStride = (NSUInteger)stride;
    d.maxInstanceCount = (NSUInteger)most;
    if (cbuf && count_at + 4 <= cbuf.length) {
        d.instanceCountBuffer = MTL4BufferRangeMake(cbuf.gpuAddress + count_at, 4);
    }
    d.instanceDescriptorType = MTLAccelerationStructureInstanceDescriptorTypeIndirect;
    d.instanceTransformationMatrixLayout = MTLMatrixLayoutRowMajor;
    d.usage = (MTLAccelerationStructureUsage)usage;
    return d;
}

// --- MTL4CounterHeap pool (feeds WINMAC_METAL_GPU_TIMES=1..4) ---

static os_unfair_lock gt4_pool_lock = OS_UNFAIR_LOCK_INIT;
static __strong id gt4_pool[GT4_POOL_MAX];
static int gt4_pool_n = 0;
static int gt4_live_n = 0;
static _Atomic int gt4_cap_hit = 0;

static id mtl4_gt_acquire(u64 words) API_AVAILABLE(macos(26.0))
{
    if (gt_env_level() <= 0) return nil;
    int heavy = (words >= 1500ull);
    id h = nil;
    os_unfair_lock_lock(&gt4_pool_lock);
    if (gt4_pool_n > 0) {
        if (heavy || gt4_pool_n > GT4_HEAVY_RESERVE || gt4_live_n < GT4_POOL_MAX - GT4_HEAVY_RESERVE) {
            h = gt4_pool[--gt4_pool_n];
            gt4_pool[gt4_pool_n] = nil;
        }
    } else if (!atomic_load(&gt4_cap_hit) && gt4_live_n < (heavy ? GT4_POOL_MAX : (GT4_POOL_MAX - GT4_HEAVY_RESERVE))) {
        gt4_live_n++;
        os_unfair_lock_unlock(&gt4_pool_lock);
        MTL4CounterHeapDescriptor *cd = [MTL4CounterHeapDescriptor new];
        cd.type = MTL4CounterHeapTypeTimestamp;
        cd.count = 2 * GT_MAX;
        NSError *err = nil;
        id<MTL4CounterHeap> created = [device newCounterHeapWithDescriptor:cd error:&err];
        if (!created) {
            atomic_store(&gt4_cap_hit, 1);
            os_unfair_lock_lock(&gt4_pool_lock);
            gt4_live_n--;
            os_unfair_lock_unlock(&gt4_pool_lock);
            return nil;
        }
        [created invalidateCounterRange:NSMakeRange(0, 2 * GT_MAX)];
        return created;
    }
    os_unfair_lock_unlock(&gt4_pool_lock);
    if (h) {
        [(id<MTL4CounterHeap>)h invalidateCounterRange:NSMakeRange(0, 2 * GT_MAX)];
    }
    return h;
}

static void mtl4_gt_release(id h) API_AVAILABLE(macos(26.0))
{
    if (!h) return;
    os_unfair_lock_lock(&gt4_pool_lock);
    if (gt4_pool_n < GT4_POOL_MAX) {
        gt4_pool[gt4_pool_n++] = h;
    } else {
        gt4_live_n--;
    }
    os_unfair_lock_unlock(&gt4_pool_lock);
}

static void mtl4_gt_account_and_release(id h, const struct gt_rec *rec, int n) API_AVAILABLE(macos(26.0))
{
    if (!h) return;
    if (n > 0) {
        id<MTL4CounterHeap> ch = (id<MTL4CounterHeap>)h;
        NSData *data = [ch resolveCounterRange:NSMakeRange(0, (NSUInteger)(2 * n))];
        if (data && data.length >= (NSUInteger)(16 * n)) {
            gt_account_timestamps((const uint64_t *)data.bytes, rec, n, 1);
        }
    }
    mtl4_gt_release(h);
}

// --- Argument table factory & init ---

static id mtl4_make_arg_table(NSUInteger bufs, NSUInteger texs, NSUInteger samps, BOOL strides) API_AVAILABLE(macos(26.0))
{
    MTL4ArgumentTableDescriptor *d = [MTL4ArgumentTableDescriptor new];
    d.maxBufferBindCount = bufs;
    d.maxTextureBindCount = texs;
    d.maxSamplerStateBindCount = samps;
    d.initializeBindings = YES;
    d.supportAttributeStrides = strides;
    NSError *err = nil;
    id<MTL4ArgumentTable> at = [device newArgumentTableWithDescriptor:d error:&err];
    if (!at) {
        fprintf(stderr, "winmac_metal: mtl4 argument table creation failed: %s\n",
                err.localizedDescription.UTF8String ?: "?");
    }
    return at;
}

static void mtl4_fx_init(void);

static void mtl4_cmd_init(void)
{
    if (!mtl4_cmd_enabled() || !device) return;
    if (@available(macOS 26.0, *)) {
        if (![device respondsToSelector:@selector(newMTL4CommandQueue)]
            || ![device supportsFamily:(MTLGPUFamily)5002]) {
            fprintf(stderr, "winmac_metal: WINMAC_METAL4_CMD=1 requested but Metal 4 is unavailable on this GPU/OS; using Metal 3\n");
            return;
        }
        id<MTL4CommandQueue> q4 = [device newMTL4CommandQueue];
        if (!q4) {
            fprintf(stderr, "winmac_metal: newMTL4CommandQueue failed; using Metal 3\n");
            return;
        }
        if (residency && !detach_on()) [q4 addResidencySet:residency];

        id<MTLSharedEvent> xev = [device newSharedEvent];
        id<MTLFence> f4 = [device newFence];
        id<MTLFence> rf4 = [device newFence];
        if (!xev || !f4 || !rf4) {
            fprintf(stderr, "winmac_metal: mtl4 sync object creation failed; using Metal 3\n");
            return;
        }

        // Bootstrap Metal 3's global fence once on `queue` so present() can safely waitForFence:fence on frame 0.
        if (queue && fence) {
            id<MTLCommandBuffer> boot = [queue commandBuffer];
            id<MTLBlitCommandEncoder> be = [boot blitCommandEncoder];
            [be updateFence:fence];
            [be endEncoding];
            [boot commit];
        }

        for (int i = 0; i < MTL4_CMD_RING; i++) {
            mtl4_alloc[i] = [device newCommandAllocator];
            mtl4_cb[i] = [device newCommandBuffer];
            mtl4_sem[i] = dispatch_semaphore_create(1);
            if (!mtl4_alloc[i] || !mtl4_cb[i] || !mtl4_sem[i]) {
                fprintf(stderr, "winmac_metal: mtl4 ring init failed at slot %d; using Metal 3\n", i);
                return;
            }
        }

        mtl4_at_c = mtl4_make_arg_table(8, 8, 4, NO);
        mtl4_at_r[0] = mtl4_make_arg_table(31, 0, 0, YES);
        mtl4_at_r[1] = mtl4_make_arg_table(8, 0, 0, NO);
        mtl4_at_r[2] = mtl4_make_arg_table(31, 0, 0, NO);
        mtl4_at_r[3] = mtl4_make_arg_table(31, 0, 0, NO);
        mtl4_at_clear = mtl4_make_arg_table(2, 0, 0, NO);
        if (!mtl4_at_c || !mtl4_at_r[0] || !mtl4_at_r[1] || !mtl4_at_r[2] || !mtl4_at_r[3] || !mtl4_at_clear) {
            return;
        }

        mtl4_mesh_war_buf = [device newBufferWithLength:64
                                                options:MTLResourceStorageModePrivate | MTLResourceHazardTrackingModeUntracked];
        if (mtl4_mesh_war_buf) {
            make_resident(mtl4_mesh_war_buf);
            mtl4_mesh_war_gpu = mtl4_mesh_war_buf.gpuAddress;
        }
        mtl4_rt_size_buf = [device newBufferWithLength:MTL4_RT_SIZE_BUF_BYTES
                                               options:MTLResourceStorageModePrivate | MTLResourceHazardTrackingModeUntracked];
        if (mtl4_rt_size_buf) {
            make_resident(mtl4_rt_size_buf);
        }

        mtl4_queue = q4;
        mtl4_xev = xev;
        mtl4_fence = f4;
        mtl4_rfence = rf4;
        mtl4_bootstrap_fence(q4, f4);
        mtl4_recovery_init();
        mtl4_fx_init();
        mtl4_cmd_is_active = 1;
        fprintf(stderr, "winmac_metal: Metal 4 command path active (WINMAC_METAL4_CMD=1, ring=%d, tbdr=%d, coalesce=%d, gpu_times=%d, fx4=%d, recovery=%d, trail=%d)\n",
                MTL4_CMD_RING, mtl4_tbdr_pipe_on(), mtl4_blit_coalesce_mode(), gt_env_level(), mtl4_fx_enabled(),
                mtl4_queue_recovery_on(), mtl4_gpu_trail_on());
    } else {
        fprintf(stderr, "winmac_metal: WINMAC_METAL4_CMD=1 requires macOS 26+; using Metal 3\n");
    }
}

#else

static int mtl4_cmd_active(void) { return 0; }
static void mtl4_cmd_init(void) {}
static void mtl4_sync_to_m3(id<MTLCommandBuffer> m3_cb) { (void)m3_cb; }
static void mtl4_sync_from_m3(id<MTLCommandBuffer> m3_cb) { (void)m3_cb; }
static NTSTATUS wait_mtl4(struct wait_args *a) { (void)a; return 0; }

#endif

// Metal 4 live command queue recovery and per-submission GPU breadcrumb trail.
// Adapted from earlier GPL-3.0-or-later projects (see NOTICE).
//
// Included by tools/metal/bridge/mtl4-cmd-state.h inside `#if WINMAC_HAVE_MTL4`.
// All macOS 26+ APIs are guarded by API_AVAILABLE(macos(26.0)) so macOS 15.0
// dual-arch builds compile cleanly with -Werror=unguarded-availability-new.

#include <pthread.h>

enum {
    MTL4_TRAIL_RING = 64,
    MTL4_TRAIL_PIPES = 8,
    MTL4_MAX_QUEUE_REPLACES = 32,
};

enum mtl4_probe_result {
    MTL4_PROBE_RAN = 0,
    MTL4_PROBE_LATE = 1,
    MTL4_PROBE_IGNORED = 2,
};

struct mtl4_trail_entry {
    u64 serial;
    u64 pipes[MTL4_TRAIL_PIPES];
    uint32_t pipe_n;
    uint32_t total_pipes;
    uint32_t draws;
    uint32_t dispatches;
    uint32_t rt_ops;
};

static struct mtl4_trail_entry mtl4_trail[MTL4_TRAIL_RING];
static os_unfair_lock mtl4_trail_lock = OS_UNFAIR_LOCK_INIT;
static u64 mtl4_trail_last_log_ns = 0;

static id<MTLBuffer> mtl4_mark_buf;
static id<MTLBuffer> mtl4_mark_src;
static id<MTLBuffer> mtl4_probe_src;
static NSMutableArray *mtl4_retired_queues;

static _Atomic uint64_t mtl4_recover_pending = 0;
static _Atomic uint64_t mtl4_disp_recover_pending = 0;
static _Atomic uint32_t mtl4_queue_gen = 1;
static _Atomic uint32_t mtl4_disp_gen = 1;

static void mtl4_arm_recover(_Atomic uint64_t *slot, uint32_t gen, uint32_t sev)
{
    uint64_t want = ((uint64_t)gen << 2) | (uint64_t)(sev & 3u);
    uint64_t cur = atomic_load_explicit(slot, memory_order_acquire);
    for (;;) {
        uint32_t cur_gen = (uint32_t)(cur >> 2);
        uint32_t cur_sev = (uint32_t)(cur & 3u);
        if (cur_sev != 0 && cur_gen > gen) return;
        if (cur_sev != 0 && cur_gen == gen && cur_sev >= sev) return;
        if (atomic_compare_exchange_weak_explicit(
                slot, &cur, want, memory_order_acq_rel, memory_order_acquire)) {
            return;
        }
    }
}

static int mtl4_take_recover(_Atomic uint64_t *slot, uint32_t cur_gen)
{
    uint64_t v = atomic_exchange_explicit(slot, 0, memory_order_acq_rel);
    uint32_t pgen = (uint32_t)(v >> 2);
    uint32_t psev = (uint32_t)(v & 3u);
    if (!psev) return 0;
    if (pgen != 0 && pgen < cur_gen) return 0;
    return (int)psev;
}
// Held while a present's commands go to the display queue from another thread, and while that queue is replaced.
static pthread_mutex_t mtl4_disp_commit_lock = PTHREAD_MUTEX_INITIALIZER;
static _Atomic unsigned mtl4_queue_replaces = 0;
static _Atomic unsigned mtl4_disp_replaces = 0;
static u64 mtl4_mark_expected = 0;
static u64 mtl4_mark_floor = 0;
static u64 mtl4_probe_quiet_until_ns = 0;
static u64 mtl4_probe_seq = 1;
static int mtl4_test_replace_done = 0;

static int mtl4_queue_recovery_on(void)
{
    static int on = -1;
    if (on < 0) {
        const char *e = getenv("WINMAC_MTL4_QUEUE_RECOVERY");
        on = (e && !strcmp(e, "0")) ? 0 : 1;
    }
    return on;
}

static int mtl4_gpu_trail_on(void)
{
    static int on = -1;
    if (on < 0) {
        const char *e = getenv("WINMAC_MTL4_GPU_TRAIL");
        on = (e && !strcmp(e, "0")) ? 0 : 1;
    }
    return on;
}

static int mtl4_test_queue_replace_at(void)
{
    static int n = -1;
    if (n < 0) {
        const char *e = getenv("WINMAC_MTL4_TEST_QUEUE_REPLACE");
        int v = (e && e[0]) ? atoi(e) : 0;
        n = v > 0 ? v : 0;
    }
    return n;
}

static void mtl4_recovery_init(void) API_AVAILABLE(macos(26.0))
{
    mtl4_retired_queues = [NSMutableArray new];
    mtl4_mark_buf = [device newBufferWithLength:256
                                        options:MTLResourceStorageModeShared | MTLResourceHazardTrackingModeUntracked];
    mtl4_mark_src = [device newBufferWithLength:(NSUInteger)(MTL4_CMD_RING * sizeof(u64))
                                        options:MTLResourceStorageModeShared | MTLResourceHazardTrackingModeUntracked];
    mtl4_probe_src = [device newBufferWithLength:32
                                         options:MTLResourceStorageModeShared | MTLResourceHazardTrackingModeUntracked];
    if (mtl4_mark_buf) {
        memset(mtl4_mark_buf.contents, 0, 256);
        make_resident(mtl4_mark_buf);
    }
    if (mtl4_mark_src) {
        memset(mtl4_mark_src.contents, 0, (size_t)(MTL4_CMD_RING * sizeof(u64)));
        make_resident(mtl4_mark_src);
    }
    if (mtl4_probe_src) {
        memset(mtl4_probe_src.contents, 0, 32);
        make_resident(mtl4_probe_src);
    }
}

static struct mtl4_trail_entry *mtl4_trail_begin(u64 serial)
{
    struct mtl4_trail_entry *e = &mtl4_trail[serial & (MTL4_TRAIL_RING - 1)];
    memset(e, 0, sizeof(*e));
    e->serial = serial;
    return e;
}

static inline void mtl4_trail_add_pipe(struct mtl4_trail_entry *e, u64 pipe)
{
    if (!e || !pipe) return;
    for (uint32_t i = 0; i < e->pipe_n; i++) {
        if (e->pipes[i] == pipe) return;
    }
    e->total_pipes++;
    if (e->pipe_n < MTL4_TRAIL_PIPES) {
        e->pipes[e->pipe_n++] = pipe;
    }
}

static void mtl4_trail_print_entry(const char *tag, const struct mtl4_trail_entry *e, u64 gpu_mark, u64 ev_val)
{
    char pbuf[256];
    size_t pos = 0;
    pbuf[0] = '\0';
    for (uint32_t i = 0; i < e->pipe_n && pos + 20 < sizeof(pbuf); i++) {
        int n = snprintf(pbuf + pos, sizeof(pbuf) - pos, "%s0x%llx", i ? "," : "", e->pipes[i]);
        if (n > 0) pos += (size_t)n;
    }
    if (e->total_pipes > e->pipe_n && pos + 16 < sizeof(pbuf)) {
        snprintf(pbuf + pos, sizeof(pbuf) - pos, ",+%u", e->total_pipes - e->pipe_n);
    }
    fprintf(stderr,
            "winmac_metal: mtl4 trail (%s): serial=%llu gpu_mark=%llu ev=%llu draws=%u dispatches=%u rt=%u pipes=[%s]\n",
            tag ?: "?", e->serial, gpu_mark, ev_val, e->draws, e->dispatches, e->rt_ops, pbuf);
}

static void mtl4_log_trail(const char *reason, u64 fault_serial)
{
    if (!mtl4_gpu_trail_on()) return;
    u64 now = now_ns();
    os_unfair_lock_lock(&mtl4_trail_lock);
    if (mtl4_trail_last_log_ns && now - mtl4_trail_last_log_ns < 500000000ull) {
        os_unfair_lock_unlock(&mtl4_trail_lock);
        return;
    }
    mtl4_trail_last_log_ns = now;
    u64 gpu_mark = mtl4_mark_buf ? ((const volatile u64 *)mtl4_mark_buf.contents)[0] : 0ull;
    u64 ev_val = event ? event.signaledValue : 0ull;
    struct mtl4_trail_entry first_unrun = {0};
    struct mtl4_trail_entry fault_entry = {0};
    int have_unrun = 0, have_fault = 0;
    for (int i = 0; i < MTL4_TRAIL_RING; i++) {
        const struct mtl4_trail_entry *e = &mtl4_trail[i];
        if (!e->serial) continue;
        if (e->serial > gpu_mark && (!have_unrun || e->serial < first_unrun.serial)) {
            first_unrun = *e;
            have_unrun = 1;
        }
        if (fault_serial && e->serial == fault_serial) {
            fault_entry = *e;
            have_fault = 1;
        }
    }
    os_unfair_lock_unlock(&mtl4_trail_lock);

    if (have_unrun) {
        mtl4_trail_print_entry(reason, &first_unrun, gpu_mark, ev_val);
    }
    if (have_fault && (!have_unrun || fault_entry.serial != first_unrun.serial)) {
        mtl4_trail_print_entry("fault-serial", &fault_entry, gpu_mark, ev_val);
    }
}

static const char *mtl4_probe_name(enum mtl4_probe_result r)
{
    switch (r) {
    case MTL4_PROBE_RAN: return "ran";
    case MTL4_PROBE_LATE: return "late";
    default: return "ignored";
    }
}

struct mtl4_probe_diag {
    u64 ev_target, ev_before, ev_after;
    u64 xev_target, xev_before, xev_after;
    u64 probe_ms;
};

static enum mtl4_probe_result mtl4_probe_queue_locked(
    id<MTL4CommandQueue> q, NSUInteger dst_off, struct mtl4_probe_diag *diag) API_AVAILABLE(macos(26.0))
{
    if (diag) {
        memset(diag, 0, sizeof(*diag));
        diag->ev_target = last_serial;
        diag->ev_before = event ? event.signaledValue : 0ull;
        diag->ev_after = diag->ev_before;
        diag->xev_target = atomic_load_explicit(&mtl4_xval, memory_order_relaxed);
        diag->xev_before = mtl4_xev ? mtl4_xev.signaledValue : 0ull;
        diag->xev_after = diag->xev_before;
    }
    if (!q || !mtl4_xev || !mtl4_mark_buf || !mtl4_probe_src) {
        return MTL4_PROBE_LATE;
    }
    // Flush pending residency updates so probe buffers are guaranteed resident on `q`.
    os_unfair_lock_lock(&residency_lock);
    drain_pending_residency();
    if (residency_dirty) { pace_residency(residency); if (keep_ms() || detach_on()) keep_resident(); residency_dirty = 0; }
    os_unfair_lock_unlock(&residency_lock);

    u64 t0 = now_ns();
    u64 tok = ++mtl4_probe_seq;
    volatile u64 *dst = (volatile u64 *)mtl4_mark_buf.contents;
    ((u64 *)mtl4_probe_src.contents)[0] = tok;
    dst[dst_off / sizeof(u64)] = 0;

    // Allocate a fresh allocator + CB per probe so a timed-out probe still in flight
    // on a hung queue never has its allocator reset out from under it.
    id<MTL4CommandAllocator> pa = [device newCommandAllocator];
    id<MTL4CommandBuffer> pcb = [device newCommandBuffer];
    if (!pa || !pcb) {
        if (diag) diag->probe_ms = (now_ns() - t0) / 1000000ull;
        return MTL4_PROBE_LATE;
    }
    [pcb beginCommandBufferWithAllocator:pa];
    id<MTL4ComputeCommandEncoder> pce = [pcb computeCommandEncoder];
    if (!pce) {
        [pcb endCommandBuffer];
        if (diag) diag->probe_ms = (now_ns() - t0) / 1000000ull;
        return MTL4_PROBE_LATE;
    }
    [pce copyFromBuffer:mtl4_probe_src sourceOffset:0 toBuffer:mtl4_mark_buf destinationOffset:dst_off size:sizeof(u64)];
    [pce endEncoding];
    [pcb endCommandBuffer];

    u64 v = ++mtl4_xval;
    if (diag) diag->xev_target = v;
    MTL4CommitOptions *popts = [MTL4CommitOptions new];
    [popts addFeedbackHandler:^(id<MTL4CommitFeedback> fb) {
        (void)fb; (void)pa; (void)pcb;
    }];
    [q commit:&pcb count:1 options:popts];
    [q signalEvent:mtl4_xev value:v];
    [mtl4_xev waitUntilSignaledValue:v timeoutMS:2000];
    if (diag) {
        diag->ev_after = event ? event.signaledValue : 0ull;
        diag->xev_after = mtl4_xev ? mtl4_xev.signaledValue : 0ull;
        diag->probe_ms = (now_ns() - t0) / 1000000ull;
    }
    if (mtl4_xev.signaledValue < v) {
        return MTL4_PROBE_LATE;
    }
    if (dst[dst_off / sizeof(u64)] == tok) {
        return MTL4_PROBE_RAN;
    }
    return MTL4_PROBE_IGNORED;
}

static int mtl4_replace_queue_locked(const char *reason, u64 at_serial, int fatal, int forced) API_AVAILABLE(macos(26.0))
{
    if (!forced && mtl4_queue_replaces >= MTL4_MAX_QUEUE_REPLACES) {
        if (!atomic_exchange(&mtl4_gpu_halted, 1)) {
            fprintf(stderr,
                    "winmac_metal: mtl4 queue recovery limit (%u) reached (%s); halting submissions\n",
                    (unsigned)MTL4_MAX_QUEUE_REPLACES, reason ?: "?");
        }
        mtl4_wake_all_waiters();
        return 0;
    }
    id<MTL4CommandQueue> new_q = [device newMTL4CommandQueue];
    id<MTLFence> nf = [device newFence];
    id<MTLFence> nrf = [device newFence];
    if (!new_q || !nf || !nrf) {
        mtl4_probe_quiet_until_ns = now_ns() + 10000000000ull;
        fprintf(stderr, "winmac_metal: mtl4 failed to create replacement command queue (%s)\n", reason ?: "?");
        return 0;
    }
    if (residency && !detach_on()) [new_q addResidencySet:residency];

    if (fatal) {
        if (event && last_serial > event.signaledValue) event.signaledValue = last_serial;
        if (mtl4_xev && mtl4_xval > mtl4_xev.signaledValue) mtl4_xev.signaledValue = mtl4_xval;
    } else {
        if (event && last_serial > 0) [new_q waitForEvent:event value:last_serial];
        if (mtl4_xev && mtl4_xval > 0) [new_q waitForEvent:mtl4_xev value:mtl4_xval];
    }

    if (mtl4_queue) {
        if (residency && !detach_on()) [(id<MTL4CommandQueue>)mtl4_queue removeResidencySet:residency];
        if (mtl4_retired_queues) [mtl4_retired_queues addObject:mtl4_queue];
    }
    mtl4_queue = new_q;
    uint32_t new_gen = atomic_fetch_add_explicit(&mtl4_queue_gen, 1, memory_order_acq_rel) + 1;
    mtl4_fence = nf;
    mtl4_rfence = nrf;
    mtl4_rfence_armed = 0;
    mtl4_last_was_render = 0;
    mtl4_need_queue_bar = 1;
    mtl4_bootstrap_fence(new_q, nf);
    mtl4_last_on_m3 = 0;
    mtl4_mark_floor = last_serial;
    mtl4_mark_expected = 0;
    os_unfair_lock_lock(&mtl4_fault_lock);
    mtl4_fault_count = 0;
    os_unfair_lock_unlock(&mtl4_fault_lock);
    atomic_store_explicit(&mtl4_recover_pending, 0, memory_order_release);
    atomic_store(&mtl4_gpu_halted, 0);

    unsigned rep_num = forced ? (mtl4_queue_replaces + 1) : ++mtl4_queue_replaces;
    struct mtl4_probe_diag pd = {0};
    enum mtl4_probe_result pr = mtl4_probe_queue_locked(new_q, 8, &pd);
    fprintf(stderr,
            "winmac_metal: mtl4 replaced command queue #%u (reason=%s, at_serial=%llu, probe=%s) gen=%u probe_ms=%llu ev=%llu->%llu/%llu xev=%llu->%llu/%llu\n",
            rep_num, reason ?: "?", at_serial, mtl4_probe_name(pr),
            new_gen, pd.probe_ms, pd.ev_before, pd.ev_after, pd.ev_target,
            pd.xev_before, pd.xev_after, pd.xev_target);
    return 1;
}

static void mtl4_check_queue_health_locked(void) API_AVAILABLE(macos(26.0))
{
    int test_at = mtl4_test_queue_replace_at();
    if (test_at > 0 && !mtl4_test_replace_done && last_serial >= (u64)test_at) {
        mtl4_test_replace_done = 1;
        mtl4_replace_queue_locked("test-replace", last_serial, 0, 1);
        return;
    }
    if (!mtl4_queue_recovery_on()) return;

    int pend = mtl4_take_recover(&mtl4_recover_pending,
                                 atomic_load_explicit(&mtl4_queue_gen, memory_order_acquire));
    if (pend > 0) {
        if (pend >= 2) {
            mtl4_replace_queue_locked("access-revoked", last_serial, 1, 0);
        } else {
            enum mtl4_probe_result pr = mtl4_probe_queue_locked((id<MTL4CommandQueue>)mtl4_queue, 8, NULL);
            if (pr == MTL4_PROBE_RAN) {
                fprintf(stderr, "winmac_metal: mtl4 timeout recovery probe ran cleanly; keeping active queue\n");
                os_unfair_lock_lock(&mtl4_fault_lock);
                mtl4_fault_count = 0;
                os_unfair_lock_unlock(&mtl4_fault_lock);
                mtl4_need_queue_bar = 1;
            } else if (pr == MTL4_PROBE_IGNORED) {
                mtl4_replace_queue_locked("timeout-ignored", last_serial, 0, 0);
            } else {
                // Old queue is hung (failed to signal mtl4_xev); use fatal=1 so new_q does not wait on it.
                mtl4_replace_queue_locked("timeout-hung", last_serial, 1, 0);
            }
        }
        return;
    }

    if (!mtl4_gpu_trail_on() || !mtl4_mark_buf) return;
    u64 now = now_ns();
    if (now < mtl4_probe_quiet_until_ns) return;

    u64 done = mtl4_safe_done_serial();
    u64 gpu_mark = ((const volatile u64 *)mtl4_mark_buf.contents)[0];
    if (mtl4_mark_expected > mtl4_mark_floor && done >= mtl4_mark_expected && gpu_mark < mtl4_mark_expected) {
        mtl4_log_trail("missed-mark", mtl4_mark_expected);
        struct mtl4_probe_diag pd = {0};
        enum mtl4_probe_result pr = mtl4_probe_queue_locked((id<MTL4CommandQueue>)mtl4_queue, 8, &pd);
        if (pr == MTL4_PROBE_RAN) {
            fprintf(stderr,
                    "winmac_metal: mtl4 transient skipped submission detected (expected=%llu gpu_mark=%llu done=%llu); queue still alive\n",
                    mtl4_mark_expected, gpu_mark, done);
            mtl4_mark_floor = last_serial;
        } else if (pr == MTL4_PROBE_LATE) {
            fprintf(stderr,
                    "winmac_metal: mtl4 queue probe timed out (expected=%llu gpu_mark=%llu done=%llu) probe_ms=%llu ev=%llu->%llu/%llu xev=%llu->%llu/%llu; backing off 10s\n",
                    mtl4_mark_expected, gpu_mark, done, pd.probe_ms,
                    pd.ev_before, pd.ev_after, pd.ev_target,
                    pd.xev_before, pd.xev_after, pd.xev_target);
            mtl4_probe_quiet_until_ns = now + 10000000000ull;
        } else {
            mtl4_replace_queue_locked("silent-ignore", done, 0, 0);
        }
    }
}

static void mtl4_check_disp_queue_health_locked(
    __strong id *disp_q_slot, id<MTLFence> __strong *disp_fence_slot,
    int *disp_fence_armed_ptr, u64 *disp_done_val_ptr) API_AVAILABLE(macos(26.0))
{
    int dp = mtl4_take_recover(&mtl4_disp_recover_pending,
                               atomic_load_explicit(&mtl4_disp_gen, memory_order_acquire));
    if (dp <= 0 || !mtl4_queue_recovery_on()) return;
    if (mtl4_disp_replaces >= MTL4_MAX_QUEUE_REPLACES) {
        if (!atomic_exchange(&mtl4_gpu_halted, 1)) {
            fprintf(stderr,
                    "winmac_metal: mtl4 display queue recovery limit (%u) reached; halting submissions\n",
                    (unsigned)MTL4_MAX_QUEUE_REPLACES);
        }
        mtl4_wake_all_waiters();
        return;
    }
    id<MTL4CommandQueue> new_dq = [device newMTL4CommandQueue];
    id<MTLFence> new_df = [device newFence];
    if (!new_dq || !new_df) {
        fprintf(stderr, "winmac_metal: mtl4 failed to create replacement display queue\n");
        return;
    }
    if (residency && !detach_on()) [new_dq addResidencySet:residency];
    if (dp >= 2 && mtl4_xev && mtl4_xval > mtl4_xev.signaledValue) {
        mtl4_xev.signaledValue = mtl4_xval;
    }
    // The main queue may wait for a present that the old display queue never ends: after a timeout too, where only the
    // probe's signal of `mtl4_xev` freed it while the two shared that event.
    if (mtl4_disp_ev && mtl4_disp_val > mtl4_disp_ev.signaledValue) mtl4_disp_ev.signaledValue = mtl4_disp_val;
    pthread_mutex_lock(&mtl4_disp_commit_lock);
    if (*disp_q_slot) {
        if (residency && !detach_on()) [(id<MTL4CommandQueue>)*disp_q_slot removeResidencySet:residency];
        if (mtl4_retired_queues) [mtl4_retired_queues addObject:*disp_q_slot];
    }
    *disp_q_slot = new_dq;
    uint32_t new_dgen = atomic_fetch_add_explicit(&mtl4_disp_gen, 1, memory_order_acq_rel) + 1;
    pthread_mutex_unlock(&mtl4_disp_commit_lock);
    atomic_store_explicit(&mtl4_disp_recover_pending, 0, memory_order_release);
    *disp_fence_slot = new_df;
    *disp_fence_armed_ptr = 0;
    *disp_done_val_ptr = 0;
    unsigned rep_num = ++mtl4_disp_replaces;
    struct mtl4_probe_diag pd = {0};
    enum mtl4_probe_result pr = mtl4_probe_queue_locked(new_dq, 16, &pd);
    fprintf(stderr,
            "winmac_metal: mtl4 replaced display queue #%u (reason=%s, probe=%s) gen=%u probe_ms=%llu ev=%llu->%llu/%llu xev=%llu->%llu/%llu\n",
            rep_num, dp >= 2 ? "access-revoked" : "timeout-recovery", mtl4_probe_name(pr),
            new_dgen, pd.probe_ms, pd.ev_before, pd.ev_after, pd.ev_target,
            pd.xev_before, pd.xev_after, pd.xev_target);
}

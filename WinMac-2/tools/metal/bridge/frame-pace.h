typedef struct {
    _Atomic u64 count, total, longest;
} PaceCosts;

static PaceCosts pace_cb, pace_rc, pace_release;
static _Atomic u64 pace_pending, pace_peak;

static int pace_on(void)
{
    static dispatch_once_t once;
    static int enabled;
    dispatch_once(&once, ^{
        const char *value = getenv("WINMAC_PACE_32");
        enabled = value && !strcmp(value,"1");
    });
    return enabled;
}

static void pace_max(_Atomic u64 *target, u64 value)
{
    u64 previous = atomic_load_explicit(target, memory_order_relaxed);
    while (previous < value && !atomic_compare_exchange_weak_explicit(target, &previous, value,
            memory_order_relaxed, memory_order_relaxed)) {}
}

static void pace_note(PaceCosts *costs, u64 elapsed)
{
    atomic_fetch_add_explicit(&costs->count, 1, memory_order_relaxed);
    atomic_fetch_add_explicit(&costs->total, elapsed, memory_order_relaxed);
    pace_max(&costs->longest, elapsed);
}

static void pace_residency(id<MTLResidencySet> set)
{
    u64 start = pace_on() ? now_ns() : 0;
    [set commit];
    if (start) pace_note(&pace_rc, now_ns()-start);
}

static void commit_timed(id<MTLCommandBuffer> cb)
{
    int pace = pace_on(), trace = ct_on();
    if (pace || trace) {
        double commit = tl_now();
        if (pace) pace_max(&pace_peak, atomic_fetch_add(&pace_pending, 1)+1);
        [cb addCompletedHandler:^(id<MTLCommandBuffer> done) {
            if (pace) atomic_fetch_sub(&pace_pending, 1);
            if (!trace || done.status != MTLCommandBufferStatusCompleted) return;
            double start = done.GPUStartTime, end = done.GPUEndTime;
            if (!(start > 0 && end > start)) return;
            os_unfair_lock_lock(&gap_lock);
            double prev = gap_last_end;
            if (end > prev) gap_last_end = end;
            os_unfair_lock_unlock(&gap_lock);
            double gap = start - prev;
            if (end > prev) atomic_fetch_add(&gap_busy_ns, (u64)((end - fmax(start, prev)) * 1e9));
            atomic_fetch_add(&gap_cbs, 1);
            if (prev > 0 && gap > 0 && gap < 1.0) {
                atomic_fetch_add(&gap_idle_ns, (u64)(gap * 1e9));
                if (commit > prev) atomic_fetch_add(&gap_late_ns, (u64)((fmin(commit, start) - prev) * 1e9));
                if (gap > 0.001) {
                    atomic_fetch_add(&gap_big_ns, (u64)(gap * 1e9));
                    atomic_fetch_add(&gap_big_n, 1);
                }
            }
        }];
    }
    u64 start = pace ? now_ns() : 0;
    [cb commit];
    if (pace) pace_note(&pace_cb, now_ns()-start);
}

static void pace_display(id<MTLDrawable> drawable, u64 frame, int generated)
{
    [drawable addPresentedHandler:^(id<MTLDrawable> shown) {
        double time = shown.presentedTime;
        fprintf(stderr, "pace32 display frame=%llu fg=%d shown_ns=%llu\n",
                frame, generated, time > 0 ? (u64)(time*1e9) : 0);
    }];
}

static void pace_frame(u64 frame, u64 pipes, u64 fg_ns, u64 real_ns, int ok)
{
    u64 pending = atomic_load(&pace_pending);
    u64 peak = atomic_exchange(&pace_peak, pending);
    fprintf(stderr, "pace32 tick frame=%llu ns=%llu ok=%d pipes=%llu pending=%llu peak=%llu"
            " fg_us=%llu real_us=%llu cb_n=%llu cb_us=%llu cb_max_us=%llu"
            " rc_n=%llu rc_us=%llu rc_max_us=%llu free_n=%llu free_us=%llu free_max_us=%llu\n",
            frame, now_ns(), ok, pipes, pending, peak > pending ? peak : pending,
            fg_ns/1000, real_ns/1000,
            atomic_exchange(&pace_cb.count,0), atomic_exchange(&pace_cb.total,0)/1000, atomic_exchange(&pace_cb.longest,0)/1000,
            atomic_exchange(&pace_rc.count,0), atomic_exchange(&pace_rc.total,0)/1000, atomic_exchange(&pace_rc.longest,0)/1000,
            atomic_exchange(&pace_release.count,0), atomic_exchange(&pace_release.total,0)/1000, atomic_exchange(&pace_release.longest,0)/1000);
}

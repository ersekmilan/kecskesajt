// The bridge's heap pools' memory policy: empty heaps given back, the budget and the governor's target, and
// how many empty heaps each pool keeps. Included by tools/macos/metal-bridge.sh where these stood.
// Bytes of empty heaps given back since the start (the governor's line, entry 20).
static _Atomic u64 pruned_bytes;
static void prune_heap_pool_locked(NSMutableArray<id<MTLHeap>> *pool, NSUInteger keep)
{
    if (!pool || pool.count <= keep) return;
    int removed = 0;
    for (NSInteger k = (NSInteger)pool.count - 1; k >= 0 && pool.count > keep; k--) {
        id<MTLHeap> eh = pool[(NSUInteger)k];
        if (eh.usedSize == 0) {
            atomic_fetch_add(&pruned_bytes, (u64)eh.size);
            unresident(eh);
            [pool removeObjectAtIndex:(NSUInteger)k];
            removed = 1;
        }
    }
    if (removed && (pool == tex_heaps || pool == rt_heaps)) {
        atomic_fetch_add_explicit(&tex_heap_free_gen, 1, memory_order_release);
    }
}

// Memory policy (24 GB Macs): WINMAC_METAL_BUDGET_GB caps the device's
// allocated size. Above it, empty heaps are given back at once (keep 0) instead
// of staying resident. WINMAC_METAL_KEEP_HEAPS=<tex>,<rt>,<buf> sets how many
// empty heaps each pool keeps below the budget (default 2,1,2).
static double budget_gb(void)
{
    static double v = -1;
    if (v < 0) { const char *e = getenv("WINMAC_METAL_BUDGET_GB"); v = e ? atof(e) : 0; }
    return v;
}
// WINMAC_METAL_GOVERNOR=1: the target the layer aims to keep the device's allocated size under, in bytes, as the
// caller last gave it (entry 20); 0: none. Above it empty heaps are given back at once, as above the budget.
static _Atomic u64 governor_target;
static int over_budget(void)
{
    double b = budget_gb();
    u64 t = atomic_load(&governor_target);
    if (b <= 0 && !t) return 0;
    u64 now = device.currentAllocatedSize;
    return (b > 0 && now / 1073741824.0 > b) || (t && now > t);
}
static void keep_heaps(NSUInteger out[3])
{
    static NSUInteger k[3] = {2, 1, 2};
    static int init;
    if (!init) {
        init = 1;
        const char *e = getenv("WINMAC_METAL_KEEP_HEAPS");
        if (e) sscanf(e, "%lu,%lu,%lu", (unsigned long *)&k[0], (unsigned long *)&k[1], (unsigned long *)&k[2]);
    }
    int over = over_budget();
    for (int i = 0; i < 3; i++) out[i] = over ? 0 : k[i];
}

static void prune_empty_tex_heaps(void)
{
    static _Atomic u64 last_say;
    if (getenv("WINMAC_METAL_MEMLOG")) {
        u64 n = now_ns(), l = atomic_load(&last_say);
        if (n - l > 5000000000ull) { atomic_store(&last_say, n); say_memory("periodic"); tex_census_say(); }
    }
    NSUInteger keep[3];
    keep_heaps(keep);
    os_unfair_lock_lock(&tex_heap_lock);
    prune_heap_pool_locked(tex_heaps, keep[0]);
    prune_heap_pool_locked(rt_heaps, keep[1]);
    os_unfair_lock_unlock(&tex_heap_lock);
    os_unfair_lock_lock(&buf_heap_lock);
    prune_heap_pool_locked(buf_heaps, keep[2]);
    os_unfair_lock_unlock(&buf_heap_lock);
}

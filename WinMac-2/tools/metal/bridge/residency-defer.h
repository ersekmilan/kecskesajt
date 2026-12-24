// Chunked Metal residency set updates and GPU-completion-deferred unresiding
// for allocations replaced while in-flight command buffers may still reference them.

static void unresident(id<MTLAllocation> allocation);

static void residency_batch_remove(id<MTLResidencySet> set, id<NSFastEnumeration> items)
{
    if (!items) return;
    id<MTLAllocation> __unsafe_unretained batch[256];
    NSUInteger n = 0;
    for (id<MTLAllocation> a in items) {
        batch[n++] = a;
        if (n == 256) { [set removeAllocations:batch count:n]; n = 0; }
    }
    if (n) [set removeAllocations:batch count:n];
}

static void residency_batch_add(id<MTLResidencySet> set, id<NSFastEnumeration> items)
{
    if (!items) return;
    id<MTLAllocation> __unsafe_unretained batch[256];
    NSUInteger n = 0;
    for (id<MTLAllocation> a in items) {
        batch[n++] = a;
        if (n == 256) { [set addAllocations:batch count:n]; n = 0; }
    }
    if (n) [set addAllocations:batch count:n];
}

// Retains replaced allocations until the next submitted command buffer completes on the GPU,
// then removes them from the residency set so in-flight GPU work never faults on evicted memory.
static os_unfair_lock defer_unres_lock = OS_UNFAIR_LOCK_INIT;
static NSMutableArray<id<MTLAllocation>> *defer_unres_pending;

static void defer_unresident(id<MTLAllocation> allocation)
{
    if (!allocation) return;
    os_unfair_lock_lock(&defer_unres_lock);
    if (!defer_unres_pending) defer_unres_pending = [NSMutableArray new];
    [defer_unres_pending addObject:allocation];
    os_unfair_lock_unlock(&defer_unres_lock);
}

static NSMutableArray<id<MTLAllocation>> *defer_unresident_take(void)
{
    os_unfair_lock_lock(&defer_unres_lock);
    NSMutableArray<id<MTLAllocation>> *list = defer_unres_pending;
    defer_unres_pending = nil;
    os_unfair_lock_unlock(&defer_unres_lock);
    return list;
}

static void defer_unresident_drain(NSMutableArray<id<MTLAllocation>> *list)
{
    if (!list) return;
    for (id<MTLAllocation> al in list) unresident(al);
}

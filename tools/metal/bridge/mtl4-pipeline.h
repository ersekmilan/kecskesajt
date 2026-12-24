// Metal 4 MTL4Compiler / 4-slot MTL4Archive serialization, sharded Metal 3
// MTLBinaryArchive fallback (with 8-slot offline prebuild builders and legacy
// v0.1.7 archive compatibility), warm Metal 3 cache preservation, macOS 26/27
// pipeline hints, and adaptive compiler XPC concurrency scaling.
#include <sys/sysctl.h>

struct converted_fn {
    __strong id<MTLFunction> fn;
    __strong id<MTLLibrary> lib;
    __strong NSString *entry;
    __strong MTLFunctionConstantValues *constants;
};

static NSString *ir_cache_dir;
static NSArray<NSString *> *ir_fallback_dirs;
static NSString *archive_root;
static NSMutableDictionary<NSString *, NSArray *> *ir_cache;
static os_unfair_lock ir_cache_lock = OS_UNFAIR_LOCK_INIT;

enum {
    ARCHIVE_KIND_RENDER = 0,
    ARCHIVE_KIND_COMPUTE = 1,
    ARCHIVE_KIND_MESH = 2,
    ARCHIVE_KIND_GEOM = 3,
    ARCHIVE_KINDS = 4
};
static NSArray<id<MTLBinaryArchive>> *read_archives_by_kind[ARCHIVE_KINDS];
static _Atomic int write_shard_idx[ARCHIVE_KINDS];
static _Atomic int tail_shard_idx[ARCHIVE_KINDS];
static dispatch_queue_t archive_save_queue;
static dispatch_group_t archive_save_group;
static int archive_fail_next_save;
static _Atomic u64 archive_dirty_count[ARCHIVE_KINDS], archive_save_scheduled, archive_pending;
static _Atomic u64 archive_hits, archive_misses, archive_added, archive_saved;
static _Atomic u64 archive_shards_loaded, archive_shards_written;
static _Atomic u64 archive_add_failures, archive_save_failures, archive_rename_failures;
static _Atomic u64 archive_dropped;

static int mtl4_compiler_active = 0;
enum { MTL4_SLOTS = 4 };
static int mtl4_slot_count = 1;
static NSArray *read_mtl4_archives_by_kind[ARCHIVE_KINDS];
static _Atomic NSUInteger mtl4_last_hit_shard[ARCHIVE_KINDS];
static __strong id mtl4_compilers[ARCHIVE_KINDS][MTL4_SLOTS];
static __strong id mtl4_serializers[ARCHIVE_KINDS][MTL4_SLOTS];
static pthread_rwlock_t mtl4_slot_rwlock[ARCHIVE_KINDS][MTL4_SLOTS];
static _Atomic int mtl4_active_slot[ARCHIVE_KINDS];
static _Atomic uint32_t mtl4_rr[ARCHIVE_KINDS];
static _Atomic int mtl4_next_shard_idx[ARCHIVE_KINDS];
static _Atomic u64 mtl4_slot_dirty[ARCHIVE_KINDS][MTL4_SLOTS];
static _Atomic int mtl4_slot_flush_queued[ARCHIVE_KINDS][MTL4_SLOTS];
static int mtl4_double_buffered = 0;

typedef void (^archive_add_block)(id<MTLBinaryArchive>, NSString *);
static NSMutableArray<archive_add_block> *archive_unsaved[ARCHIVE_KINDS];
static _Atomic int archive_kind_off[ARCHIVE_KINDS];
static const NSUInteger ARCHIVE_GIVE_UP_AT = 16;

#define PREBUILD_SLOTS 8
#define PREBUILD_SHARD_PIPELINES 200
struct prebuild_slot {
    pthread_mutex_t lock;
    id<MTLBinaryArchive> archive;
    NSMutableArray<archive_add_block> *unsaved;
    int count;
};
static struct prebuild_slot prebuild_slots[ARCHIVE_KINDS][PREBUILD_SLOTS];
static _Atomic uint32_t prebuild_rr[ARCHIVE_KINDS];
static int prebuild_slots_inited;
static int prebuild_active_slots = PREBUILD_SLOTS;
static int prebuild_init_flag;
static int gpu_family;

static const u64 ARCHIVE_SAVE_BATCH = 128;
static const long long ARCHIVE_SAVE_DELAY_S = 30;
static const long long MTL4_ARCHIVE_SAVE_DELAY_S = 120;
static const int ARCHIVE_MAX_SHARDS = 999;

static u64 host_physical_mem_bytes(void)
{
    static u64 cached = 0;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        uint64_t mem = 0;
        size_t len = sizeof(mem);
        if (sysctlbyname("hw.memsize", &mem, &len, NULL, 0) == 0) cached = (u64)mem;
    });
    return cached;
}

static int host_is_low_mem(u64 mem_bytes, u64 ws_bytes)
{
    return (mem_bytes > 0) ? (mem_bytes <= (16ull << 30)) : (ws_bytes > 0 && ws_bytes <= (12ull << 30));
}

static u64 archive_tail_max_bytes(void)
{
    static u64 cap = 0;
    if (!cap) {
        const char *e = getenv("WINMAC_METAL_ARCHIVE_SHARD_MB");
        long mb = (e && e[0]) ? strtol(e, NULL, 10) : 16;
        if (mb < 1) mb = 1;
        if (mb > 256) mb = 256;
        cap = (u64)mb << 20;
    }
    return cap;
}

static int prebuild_mode(void)
{
    if (prebuild_init_flag) return 1;
    static int env_on = -1;
    if (env_on < 0) {
        const char *e = getenv("WINMAC_PREBUILD");
        env_on = (e && strcmp(e, "1") == 0);
    }
    return env_on;
}

static int req_tpg_enabled(void)
{
    static int on = -1;
    if (on < 0) {
        const char *e = getenv("WINMAC_METAL_REQ_TPG");
        on = !(e && (strcmp(e, "0") == 0 || strcasecmp(e, "off") == 0));
    }
    return on;
}

static int compute_fwd_progress_mode(void)
{
    static int mode = -1;
    if (mode < 0) {
        const char *e = getenv("WINMAC_METAL_FWD_PROGRESS");
        if (!e || !e[0] || strcmp(e, "0") == 0 || strcasecmp(e, "auto") == 0) mode = 0;
        else if (strcmp(e, "1") == 0 || strcasecmp(e, "weak") == 0) mode = 1;
        else if (strcmp(e, "2") == 0 || strcasecmp(e, "simd") == 0) mode = 2;
        else mode = 0;
    }
    return mode;
}

static int compute_contention_relief_mode(void)
{
    static int mode = -1;
    if (mode < 0) {
        const char *e = getenv("WINMAC_METAL_CONTENTION_RELIEF");
        if (!e || !e[0] || strcmp(e, "0") == 0 || strcasecmp(e, "auto") == 0) mode = 0;
        else if (strcmp(e, "1") == 0 || strcasecmp(e, "none") == 0) mode = 1;
        else mode = 0;
    }
    return mode;
}

static unsigned compute_hint_tag(void)
{
    return (unsigned)((req_tpg_enabled() ? 1u : 0u)
        | ((unsigned)compute_fwd_progress_mode() << 1)
        | ((unsigned)compute_contention_relief_mode() << 3));
}

static void apply_compute_hints(id desc, u64 tx, u64 ty, u64 tz)
{
    if (!desc) return;
    if (req_tpg_enabled() && tx > 0 && ty > 0 && tz > 0 && tx * ty * tz <= 1024) {
        if (@available(macOS 26.0, *)) {
            if ([desc respondsToSelector:@selector(setRequiredThreadsPerThreadgroup:)]) {
                MTLSize sz = MTLSizeMake((NSUInteger)tx, (NSUInteger)ty, (NSUInteger)tz);
                ((void (*)(id, SEL, MTLSize))objc_msgSend)(desc, @selector(setRequiredThreadsPerThreadgroup:), sz);
            }
        }
    }
    if (@available(macOS 27.0, *)) {
        int fwd = compute_fwd_progress_mode();
        if (fwd != 0 && [desc respondsToSelector:@selector(setForwardProgressUsage:)]) {
            ((void (*)(id, SEL, NSInteger))objc_msgSend)(desc, @selector(setForwardProgressUsage:), (NSInteger)fwd);
        }
        int cr = compute_contention_relief_mode();
        if (cr != 0 && [desc respondsToSelector:@selector(setContentionRelief:)]) {
            ((void (*)(id, SEL, NSInteger))objc_msgSend)(desc, @selector(setContentionRelief:), (NSInteger)cr);
        }
    }
}

static void apply_mesh_req_tpg(id desc, u64 tx, u64 ty, u64 tz)
{
    if (!desc || !req_tpg_enabled() || tx == 0 || ty == 0 || tz == 0 || tx * ty * tz > 1024) return;
    if (@available(macOS 26.0, *)) {
        if ([desc respondsToSelector:@selector(setRequiredThreadsPerMeshThreadgroup:)]) {
            MTLSize sz = MTLSizeMake((NSUInteger)tx, (NSUInteger)ty, (NSUInteger)tz);
            ((void (*)(id, SEL, MTLSize))objc_msgSend)(desc, @selector(setRequiredThreadsPerMeshThreadgroup:), sz);
        }
    }
}

static int mtl4_compiler_explicit(void)
{
    static int set = -1;
    if (set < 0) {
        const char *e = getenv("WINMAC_METAL_MTL4_COMPILER");
        set = (e && e[0]) ? 1 : 0;
    }
    return set;
}

static int mtl4_compiler_enabled(void)
{
    static int on = -1;
    if (on < 0) {
        const char *e = getenv("WINMAC_METAL_MTL4_COMPILER");
        if (e && (strcmp(e, "0") == 0 || strcasecmp(e, "off") == 0 || strcasecmp(e, "false") == 0)) {
            on = 0;
        } else {
            on = 0;
#if WINMAC_HAVE_MTL4
            if (@available(macOS 26.0, *)) {
                // MTLGPUFamilyMetal4 = 5002
                if (device && [device supportsFamily:(MTLGPUFamily)5002]) on = 1;
            }
#endif
        }
    }
    return on;
}

static int binary_archives_enabled(void)
{
    static int on;
    static dispatch_once_t once;
    dispatch_once(&once, ^{ on = !getenv("MTL_SHADER_VALIDATION"); });
    return on;
}

static int archive_write_enabled(void)
{
    return binary_archives_enabled() && archive_save_queue != nil;
}

static int use_binary_archive_kind(int kind)
{
    return binary_archives_enabled() && kind >= 0 && kind < ARCHIVE_KINDS
        && read_archives_by_kind[kind].count > 0;
}

static int use_mtl4_archive_kind(int kind)
{
    return binary_archives_enabled() && kind >= 0 && kind < ARCHIVE_KINDS
        && read_mtl4_archives_by_kind[kind].count > 0;
}

static u64 mtl4_flush_batch(void)
{
    static u64 batch = 0;
    if (!batch) {
        const char *e = getenv("WINMAC_METAL_MTL4_FLUSH_BATCH");
        long def = prebuild_mode() ? 512 : 256;
        long v = (e && e[0]) ? strtol(e, NULL, 10) : def;
        if (v < 1) v = 1;
        if (v > 4096) v = 4096;
        batch = (u64)v;
    }
    return batch;
}

static u64 mtl4_timer_min_pipelines(void)
{
    u64 b = mtl4_flush_batch();
    u64 m = b / 4;
    if (m < 1) m = 1;
    if (m > 64) m = 64;
    return m;
}

static int mtl4_pick_slot(int kind)
{
    if (!mtl4_double_buffered) return 0;
    return atomic_load_explicit(&mtl4_active_slot[kind], memory_order_acquire);
}

static int mtl4_acquire_slot_rdlock(int kind)
{
    int n = mtl4_slot_count > 0 ? mtl4_slot_count : 1;
    int first = mtl4_pick_slot(kind) % n;
    if (n > 1) {
        for (int i = 0; i < n; i++) {
            int s = (first + i) % n;
            if (atomic_load_explicit(&mtl4_slot_flush_queued[kind][s], memory_order_acquire)) continue;
            if (pthread_rwlock_tryrdlock(&mtl4_slot_rwlock[kind][s]) == 0) return s;
        }
        for (int i = 0; i < n; i++) {
            int s = (first + i) % n;
            if (pthread_rwlock_tryrdlock(&mtl4_slot_rwlock[kind][s]) == 0) return s;
        }
    }
    pthread_rwlock_rdlock(&mtl4_slot_rwlock[kind][first]);
    return first;
}

static int init_mtl4_compilers(int with_serializers)
{
#if WINMAC_HAVE_MTL4
    if (@available(macOS 26.0, *)) {
        static const char *const k_labels[ARCHIVE_KINDS] = {
            "winmac-mtl4-render", "winmac-mtl4-compute", "winmac-mtl4-mesh", "winmac-mtl4-geom"
        };
        int low_mem = host_is_low_mem(host_physical_mem_bytes(), device ? (u64)device.recommendedMaxWorkingSetSize : 0);
        int slots = !with_serializers ? 1 : (prebuild_mode() ? (low_mem ? 2 : MTL4_SLOTS) : 2);
        for (int kind = 0; kind < ARCHIVE_KINDS; kind++) {
            atomic_store(&mtl4_active_slot[kind], 0);
            for (int s = 0; s < MTL4_SLOTS; s++) {
                pthread_rwlock_init(&mtl4_slot_rwlock[kind][s], NULL);
                atomic_store(&mtl4_slot_dirty[kind][s], 0);
                atomic_store(&mtl4_slot_flush_queued[kind][s], 0);
                mtl4_compilers[kind][s] = nil;
                mtl4_serializers[kind][s] = nil;
            }
        }
        for (int kind = 0; kind < ARCHIVE_KINDS; kind++) {
            for (int s = 0; s < slots; s++) {
                NSError *err = nil;
                id<MTL4PipelineDataSetSerializer> ser = nil;
                if (with_serializers) {
                    MTL4PipelineDataSetSerializerDescriptor *sd = [MTL4PipelineDataSetSerializerDescriptor new];
                    sd.configuration = MTL4PipelineDataSetSerializerConfigurationCaptureBinaries;
                    ser = [device newPipelineDataSetSerializerWithDescriptor:sd];
                }
                MTL4CompilerDescriptor *cd = [MTL4CompilerDescriptor new];
                cd.label = [NSString stringWithFormat:@"%s-%d", k_labels[kind], s];
                cd.pipelineDataSetSerializer = ser;
                id<MTL4Compiler> comp = [device newCompilerWithDescriptor:cd error:&err];
                if (!comp) {
                    fprintf(stderr, "winmac_metal: MTL4Compiler(%s-%d) creation failed (%s); falling back to Metal 3\n",
                            k_labels[kind], s, err.localizedDescription.UTF8String ?: "?");
                    for (int j = 0; j <= kind; j++) {
                        for (int k = 0; k < MTL4_SLOTS; k++) {
                            mtl4_compilers[j][k] = nil;
                            mtl4_serializers[j][k] = nil;
                        }
                    }
                    mtl4_double_buffered = 0;
                    mtl4_slot_count = 1;
                    return 0;
                }
                mtl4_compilers[kind][s] = comp;
                mtl4_serializers[kind][s] = ser;
            }
        }
        mtl4_slot_count = slots;
        mtl4_double_buffered = (slots > 1) ? 1 : 0;
        return 1;
    }
#else
    (void)with_serializers;
#endif
    mtl4_double_buffered = 0;
    mtl4_slot_count = 1;
    return 0;
}

// `raw` as an absolute POSIX folder into `buf` (a Wine `Z:\...` path is turned into one): 1, else 0.
static int posix_folder(const char *raw, char *buf, size_t size)
{
    if (!raw || !raw[0]) return 0;
    size_t i = 0, o = 0;
    if ((raw[0] == 'Z' || raw[0] == 'z') && raw[1] == ':') i = 2;
    for (; raw[i] && o + 1 < size; i++) buf[o++] = raw[i] == '\\' ? '/' : raw[i];
    buf[o] = 0;
    return buf[0] == '/';
}

// What names the converter: its file's size and time, so a converter of another D3DMetal never reads IR the old
// one wrote.
static u64 converter_id(void)
{
    struct stat st;
    const char *path = getenv("WINMAC_MSC_LIB");
    if (!path || stat(path, &st) != 0) return 0;
    u64 h = 0xcbf29ce484222325ull;
    u64 parts[3] = {(u64)st.st_size, (u64)st.st_mtimespec.tv_sec, (u64)st.st_mtimespec.tv_nsec};
    for (int i = 0; i < 3; i++) { h ^= parts[i]; h *= 0x100000001b3ull; }
    return h;
}

static NSString *archive_shard_path(int kind, int idx)
{
    if (!archive_root) return nil;
    if (kind == ARCHIVE_KIND_COMPUTE) {
        return [archive_root stringByAppendingPathComponent:[NSString stringWithFormat:@"pipelines-c-%02d.metallib", idx]];
    }
    if (kind == ARCHIVE_KIND_MESH) {
        return [archive_root stringByAppendingPathComponent:[NSString stringWithFormat:@"pipelines-m-%02d.metallib", idx]];
    }
    if (kind == ARCHIVE_KIND_GEOM) {
        return [archive_root stringByAppendingPathComponent:[NSString stringWithFormat:@"pipelines-g-%02d.metallib", idx]];
    }
    if (idx <= 0) return [archive_root stringByAppendingPathComponent:@"pipelines.metallib"];
    return [archive_root stringByAppendingPathComponent:[NSString stringWithFormat:@"pipelines-%02d.metallib", idx]];
}

static void archive_warn(_Atomic u64 *count, const char *what, NSString *path, const char *why)
{
    if (atomic_fetch_add(count, 1) < 8)
        fprintf(stderr, "winmac_metal: binary archive %s failed for %s (%s)\n",
                what, path.lastPathComponent.UTF8String ?: "?", why ?: "?");
}

static u64 file_size_bytes(NSString *path)
{
    if (!path) return 0;
    struct stat st;
    return (stat(path.UTF8String, &st) == 0 && st.st_size > 0) ? (u64)st.st_size : 0;
}

static int dir_has_archive_shards(NSString *dir)
{
    if (!dir) return 0;
    NSArray<NSString *> *entries = [[NSFileManager defaultManager] contentsOfDirectoryAtPath:dir error:nil];
    for (NSString *name in entries) {
        if ([name hasPrefix:@"."]) continue;
        if (![name hasPrefix:@"pipelines"] || ![name hasSuffix:@".metallib"]) continue;
        if (file_size_bytes([dir stringByAppendingPathComponent:name]) > 0) return 1;
    }
    return 0;
}

// Guard against cache writes or hardlinks landing inside a WinMac source tree
// (allowing WinMac's own gitignored `<repo>/target/wineprefix*/drive_c/...` prefix).
static BOOL external_cache_path(NSString *path)
{
    if (!path.isAbsolutePath || [path.pathComponents containsObject:@".."]) return NO;
    NSString *existing = path;
    NSMutableArray<NSString *> *tail = [NSMutableArray new];
    struct stat st;
    while (lstat(existing.fileSystemRepresentation, &st) != 0) {
        if (errno != ENOENT) return NO;
        [tail insertObject:existing.lastPathComponent atIndex:0];
        existing = existing.stringByDeletingLastPathComponent;
        if (!existing.length) return NO;
    }
    char *resolved = realpath(existing.fileSystemRepresentation, NULL);
    if (!resolved) return NO;
    NSString *canon = [[NSFileManager defaultManager]
        stringWithFileSystemRepresentation:resolved length:strlen(resolved)];
    free(resolved);
    NSString *full = canon;
    for (NSString *part in tail) full = [full stringByAppendingPathComponent:part];
    NSString *ancestor = canon;
    while (ancestor.length) {
        NSString *marker = [ancestor stringByAppendingPathComponent:@".winmac-root"];
        if (lstat(marker.fileSystemRepresentation, &st) == 0) {
            NSString *prefix = [ancestor hasSuffix:@"/"] ? ancestor : [ancestor stringByAppendingString:@"/"];
            BOOL allowed = NO;
            if ([full hasPrefix:prefix]) {
                NSArray<NSString *> *rel = [[full substringFromIndex:prefix.length] pathComponents];
                if (rel.count >= 3 && [rel[0] isEqualToString:@"target"]
                    && [rel[1] hasPrefix:@"wineprefix"] && [rel[2] isEqualToString:@"drive_c"]) {
                    allowed = YES;
                }
            }
            return allowed;
        } else if (errno != ENOENT && errno != ENOTDIR) {
            return NO;
        }
        if ([ancestor isEqualToString:@"/"]) break;
        ancestor = ancestor.stringByDeletingLastPathComponent;
    }
    return YES;
}

// Transient MTLCompilerService XPC errors (interrupted/restarted service).
// Enabled by default during prebuild or when WINMAC_METAL_COMPILE_RETRY != 0.
static int is_transient_compiler_error(NSError *error)
{
    static int on = -1;
    if (on < 0) {
        const char *e = getenv("WINMAC_METAL_COMPILE_RETRY");
        on = e ? (strcmp(e, "0") != 0) : 1;
    }
    if (!on || !error) return 0;
    NSString *desc = error.localizedDescription;
    if (!desc) return 0;
    return ([desc rangeOfString:@"interrupt" options:NSCaseInsensitiveSearch].location != NSNotFound
            || [desc rangeOfString:@"compiler service" options:NSCaseInsensitiveSearch].location != NSNotFound
            || [desc rangeOfString:@"XPC" options:NSCaseInsensitiveSearch].location != NSNotFound);
}

// Cap concurrent live Metal compiler XPC requests (archive hits stay unthrottled)
// and adaptively step down on transient XPC interrupts without deadlocking.
static _Atomic int compiler_xpc_cap;
static _Atomic int compiler_xpc_debt;
static int compiler_xpc_user_set;
static long compiler_xpc_default_jobs(long ncpu, u64 mem_bytes, u64 ws_bytes, int prebuild)
{
    if (ncpu < 1) ncpu = 1;
    int low_mem = host_is_low_mem(mem_bytes, ws_bytes);
    if (low_mem) {
        long def = prebuild ? 4 : 3;
        if (def > ncpu) def = ncpu;
        if (def < 1) def = 1;
        return def;
    }
    long def;
    if (prebuild) {
        int high_mem = (mem_bytes > 0) ? (mem_bytes > (24ull << 30)) : (ws_bytes > (24ull << 30));
        if (high_mem) {
            def = (ncpu < 12) ? ncpu : 12;
            if (def < 4) def = 4;
        } else {
            def = (ncpu * 3) / 4;
            if (def < 6) def = 6;
            if (def > 10) def = 10;
        }
    } else {
        def = (ncpu > 4) ? (ncpu / 2) : 4;
        if (def < 4) def = 4;
        if (def > 8) def = 8;
    }
    return def;
}

static dispatch_semaphore_t compiler_xpc_sem(void)
{
    static dispatch_semaphore_t sem;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        const char *v = getenv("WINMAC_METAL_COMPILER_JOBS");
        long ncpu = sysconf(_SC_NPROCESSORS_ONLN);
        u64 mem = host_physical_mem_bytes();
        u64 ws = device ? (u64)device.recommendedMaxWorkingSetSize : 0;
        long def = compiler_xpc_default_jobs(ncpu, mem, ws, prebuild_mode());
        long n;
        if (v && v[0]) {
            compiler_xpc_user_set = 1;
            n = strtol(v, NULL, 10);
            if (n < 1) n = 1;
            if (n > 24) n = 24;
        } else {
            n = def;
        }
        atomic_store_explicit(&compiler_xpc_cap, (int)n, memory_order_relaxed);
        if (prebuild_mode()) {
            fprintf(stderr, "winmac_metal: prebuild compiler XPC jobs=%ld\n", n);
        }
        sem = dispatch_semaphore_create(n);
    });
    return sem;
}
static pthread_mutex_t compiler_retry_lock = PTHREAD_MUTEX_INITIALIZER;

static void compiler_xpc_release(dispatch_semaphore_t sem)
{
    int d = atomic_load_explicit(&compiler_xpc_debt, memory_order_relaxed);
    while (d > 0) {
        if (atomic_compare_exchange_weak_explicit(&compiler_xpc_debt, &d, d - 1,
                memory_order_acq_rel, memory_order_relaxed)) {
            return;
        }
    }
    dispatch_semaphore_signal(sem);
}

static void compiler_xpc_note_interrupt(void)
{
    if (compiler_xpc_user_set) return;
    int low_mem = host_is_low_mem(host_physical_mem_bytes(), device ? (u64)device.recommendedMaxWorkingSetSize : 0);
    int floor_jobs = low_mem ? 1 : (prebuild_mode() ? 4 : 2);
    static int effective_cap;
    if (effective_cap == 0) {
        effective_cap = atomic_load_explicit(&compiler_xpc_cap, memory_order_relaxed);
    }
    if (effective_cap <= floor_jobs) return;
    int drop = (effective_cap - floor_jobs >= 2) ? 2 : (effective_cap - floor_jobs);
    int prev = effective_cap;
    effective_cap -= drop;
    atomic_fetch_add_explicit(&compiler_xpc_debt, drop, memory_order_acq_rel);
    fprintf(stderr, "winmac_metal: compiler XPC interrupt — stepping compiler jobs down %d -> %d\n", prev, effective_cap);
}

static id compile_with_retry(const char *kind_name, NSError **out_error, id (^build)(NSError **))
{
    dispatch_semaphore_t sem = compiler_xpc_sem();
    dispatch_semaphore_wait(sem, DISPATCH_TIME_FOREVER);
    NSError *err = nil;
    id obj = build(&err);
    compiler_xpc_release(sem);
    if (!obj && is_transient_compiler_error(err)) {
        pthread_mutex_lock(&compiler_retry_lock);
        compiler_xpc_note_interrupt();
        static _Atomic u64 retry_logs;
        if (atomic_fetch_add(&retry_logs, 1) < 12)
            fprintf(stderr, "winmac_metal: compiler service interrupted; retrying %s pipeline\n", kind_name);
        for (int attempt = 0; attempt < 2 && !obj; attempt++) {
            usleep(attempt == 0 ? 150000 : 500000);
            err = nil;
            dispatch_semaphore_wait(sem, DISPATCH_TIME_FOREVER);
            obj = build(&err);
            compiler_xpc_release(sem);
            if (!obj && !is_transient_compiler_error(err)) break;
        }
        pthread_mutex_unlock(&compiler_retry_lock);
    }
    if (out_error) *out_error = err;
    return obj;
}

static BOOL compile_with_retry_bool(const char *kind_name, NSError **out_error, BOOL (^build)(NSError **))
{
    dispatch_semaphore_t sem = compiler_xpc_sem();
    dispatch_semaphore_wait(sem, DISPATCH_TIME_FOREVER);
    NSError *err = nil;
    BOOL ok = build(&err);
    compiler_xpc_release(sem);
    if (!ok && is_transient_compiler_error(err)) {
        pthread_mutex_lock(&compiler_retry_lock);
        compiler_xpc_note_interrupt();
        for (int attempt = 0; attempt < 2 && !ok; attempt++) {
            usleep(attempt == 0 ? 150000 : 500000);
            err = nil;
            dispatch_semaphore_wait(sem, DISPATCH_TIME_FOREVER);
            ok = build(&err);
            compiler_xpc_release(sem);
            if (!ok && !is_transient_compiler_error(err)) break;
        }
        pthread_mutex_unlock(&compiler_retry_lock);
    }
    if (out_error) *out_error = err;
    return ok;
}

static void save_archive_at_exit(void);
static void flush_all_archives(void);

static BOOL parse_shard_filename(NSString *name, int *out_kind, int *out_idx)
{
    if ([name isEqualToString:@"pipelines.metallib"]) {
        if (out_kind) *out_kind = ARCHIVE_KIND_RENDER;
        if (out_idx) *out_idx = 0;
        return YES;
    }
    const char *s = name.UTF8String;
    if (!s || strncmp(s, "pipelines-", 10) != 0) return NO;
    const char *p = s + 10;
    int kind = ARCHIVE_KIND_RENDER;
    if (p[0] == 'c' && p[1] == '-') { kind = ARCHIVE_KIND_COMPUTE; p += 2; }
    else if (p[0] == 'm' && p[1] == '-') { kind = ARCHIVE_KIND_MESH; p += 2; }
    else if (p[0] == 'g' && p[1] == '-') { kind = ARCHIVE_KIND_GEOM; p += 2; }
    int digits = 0;
    long idx = 0;
    while (*p >= '0' && *p <= '9') {
        if (idx <= ARCHIVE_MAX_SHARDS) idx = idx * 10 + (*p - '0');
        p++;
        digits++;
    }
    if (digits < 2 || strcmp(p, ".metallib") != 0 || idx < 0 || idx > ARCHIVE_MAX_SHARDS) return NO;
    if (out_kind) *out_kind = kind;
    if (out_idx) *out_idx = (int)idx;
    return YES;
}

static BOOL is_per_kind_shard_name(NSString *name)
{
    return parse_shard_filename(name, NULL, NULL);
}

static BOOL is_stale_archive_tmp(NSString *name)
{
    return [name hasPrefix:@".mtl4-tmp-"]
        || ([name hasPrefix:@"shard-"] && [name containsString:@".tmp."])
        || ([name hasPrefix:@"prebuild-"] && [name containsString:@".tmp."]);
}

struct archive_shard_entry {
    int idx;
    u64 size;
};

static int cmp_shard_size_desc(const void *a, const void *b)
{
    const struct archive_shard_entry *x = (const struct archive_shard_entry *)a;
    const struct archive_shard_entry *y = (const struct archive_shard_entry *)b;
    if (x->size != y->size) return (x->size < y->size) ? 1 : -1;
    return (x->idx < y->idx) ? -1 : (x->idx > y->idx ? 1 : 0);
}

static int cmp_shard_idx_asc(const void *a, const void *b)
{
    const struct archive_shard_entry *x = (const struct archive_shard_entry *)a;
    const struct archive_shard_entry *y = (const struct archive_shard_entry *)b;
    return (x->idx < y->idx) ? -1 : (x->idx > y->idx ? 1 : 0);
}

static int mtl4_gpu_family(id<MTLDevice> gpu)
{
    if (!gpu) return 0;
    for (int family = 1010; family >= 1001; --family) {
        if ([gpu supportsFamily:(MTLGPUFamily)family]) return family;
    }
    return 0;
}

static int is_shader_only_prewarm(void)
{
    const char *m = getenv("WINMAC_PREWARM");
    return m && (!strcmp(m, "auto") || !strcmp(m, "1") || !strcmp(m, "only"));
}

static void init_cache(const char *given, BOOL archive_write)
{
    gpu_family = mtl4_gpu_family(device);
    if (!gpu_family) gpu_family = 1001;
    ir_cache = [NSMutableDictionary new];
    mtl4_compiler_active = mtl4_compiler_enabled();
    unsigned htag = compute_hint_tag();
    if (getenv("WINMAC_METAL_NO_CACHE")) {
        if (mtl4_compiler_active) mtl4_compiler_active = init_mtl4_compilers(0);
        return;
    }
    const char *named = getenv("WINMAC_METAL_CACHE");
    if (named && !strcmp(named, "0")) {
        if (mtl4_compiler_active) mtl4_compiler_active = init_mtl4_compilers(0);
        return;
    }
    char buf[1024];
    if (!posix_folder(named, buf, sizeof buf) && !posix_folder(getenv("WINMAC_CACHE_DIR"), buf, sizeof buf)
        && !posix_folder(given, buf, sizeof buf)) {
        if (mtl4_compiler_active) mtl4_compiler_active = init_mtl4_compilers(0);
        return;
    }
    NSString *base = [NSString stringWithUTF8String:buf];
    u64 cid = converter_id();
    NSString *m3_default_tag = [NSString stringWithFormat:@"metal-cache-v2-f%d-c%016llx", gpu_family, cid];
    NSString *m3_tag = (htag == 1)
        ? m3_default_tag
        : [NSString stringWithFormat:@"metal-cache-v2-f%d-c%016llx-h%x", gpu_family, cid, htag];
    NSString *m4_tag = [NSString stringWithFormat:@"metal-cache-m4-v2-f%d-c%016llx-h%x", gpu_family, cid, htag];
    NSString *m4_default_tag = [NSString stringWithFormat:@"metal-cache-m4-v2-f%d-c%016llx-h1", gpu_family, cid];

    // Preserve existing warm Metal 3 caches on gameplay launches and shader-only
    // `auto`/`1`/`only` prewarms (which only warm .ir + compute PSOs).
    // Apple families 9 and 10 (M3, M4, M5) move to Metal 4 instead: measured on an M5 Pro (family 10) with the same
    // frame rate and GPU time as Metal 3 and about 10 s faster loads; a tester's M3 Max (family 9) built 28,128 of
    // 28,164 pipelines with Metal 4 and no failures, with fewer freezes in play. Families 7 and 8 keep a warm Metal 3
    // archive until it is measured there. WINMAC_METAL_MTL4_COMPILER=0 keeps Metal 3 on any family.
    if (mtl4_compiler_active && !mtl4_compiler_explicit() && gpu_family >= 1009) {
        NSString *m4_dir = [base stringByAppendingPathComponent:m4_tag];
        NSString *m3_dir = [base stringByAppendingPathComponent:m3_tag];
        if (!dir_has_archive_shards(m4_dir) && dir_has_archive_shards(m3_dir))
            fprintf(stderr, "winmac_metal: Apple family %d: moving from the Metal 3 pipeline archive to Metal 4 (one-time pipeline builds; WINMAC_METAL_MTL4_COMPILER=0 keeps Metal 3)\n", gpu_family - 1000);
    }
    if (mtl4_compiler_active && !mtl4_compiler_explicit() && gpu_family < 1009
        && (!prebuild_mode() || is_shader_only_prewarm())) {
        NSString *m4_dir = [base stringByAppendingPathComponent:m4_tag];
        NSString *m3_dir = [base stringByAppendingPathComponent:m3_tag];
        if (!dir_has_archive_shards(m4_dir) && dir_has_archive_shards(m3_dir)) {
            mtl4_compiler_active = 0;
            fprintf(stderr, "winmac_metal: preserving warm Metal 3 pipeline archive in %s (set WINMAC_METAL_MTL4_COMPILER=1 or run Prepare all pipelines to migrate to Metal 4)\n",
                    m3_dir.UTF8String ?: "?");
        }
    }

    NSString *tag = mtl4_compiler_active ? m4_tag : m3_tag;
    NSString *root = [base stringByAppendingPathComponent:tag];
    NSString *ir_dir = [root stringByAppendingPathComponent:@"ir"];
    NSFileManager *fm = [NSFileManager defaultManager];
    NSError *err = nil;
    if (!external_cache_path(ir_dir) || ![fm createDirectoryAtPath:ir_dir withIntermediateDirectories:YES attributes:nil error:&err]) {
        fprintf(stderr, "winmac_metal: no shader cache at %s: %s\n",
                root.UTF8String ?: "?", err ? err.localizedDescription.UTF8String ?: "?" : "inside the source tree");
        if (mtl4_compiler_active) mtl4_compiler_active = init_mtl4_compilers(0);
        return;
    }
    ir_cache_dir = ir_dir;
    archive_root = root;

    NSMutableArray<NSString *> *fb_dirs = [NSMutableArray new];
    for (NSString *cand_tag in @[m3_tag, m3_default_tag, m4_default_tag, m4_tag]) {
        if ([cand_tag isEqualToString:tag]) continue;
        NSString *cand_ir = [[base stringByAppendingPathComponent:cand_tag] stringByAppendingPathComponent:@"ir"];
        BOOL is_dir = NO;
        if ([fm fileExistsAtPath:cand_ir isDirectory:&is_dir] && is_dir && ![fb_dirs containsObject:cand_ir]) {
            [fb_dirs addObject:cand_ir];
        }
    }
    ir_fallback_dirs = fb_dirs.count ? [fb_dirs copy] : nil;

    dispatch_qos_class_t qos = prebuild_mode() ? QOS_CLASS_USER_INITIATED : QOS_CLASS_UTILITY;
    dispatch_queue_attr_t qa = dispatch_queue_attr_make_with_qos_class(DISPATCH_QUEUE_SERIAL, qos, 0);
    archive_save_group = dispatch_group_create();
    if (archive_write) archive_save_queue = dispatch_queue_create("winmac.metal.archive_save", qa);
    atexit(save_archive_at_exit);

    // Single directory scan for shard discovery and stale-temp cleanup.
    NSArray<NSString *> *dir_names = [fm contentsOfDirectoryAtPath:root error:nil];
    struct archive_shard_entry *found_shards[ARCHIVE_KINDS] = {0};
    int found_n[ARCHIVE_KINDS] = {0}, found_cap[ARCHIVE_KINDS] = {0};
    int max_idx[ARCHIVE_KINDS];
    for (int k = 0; k < ARCHIVE_KINDS; k++) {
        max_idx[k] = -1;
        atomic_store(&tail_shard_idx[k], -1);
    }
    NSMutableArray<NSString *> *legacy_paths = [NSMutableArray new];
    for (NSString *name in dir_names) {
        NSString *p = [root stringByAppendingPathComponent:name];
        if (is_stale_archive_tmp(name)) {
            if (external_cache_path(p)) unlink(p.UTF8String);
            continue;
        }
        if (![name hasPrefix:@"pipelines"] || ![name hasSuffix:@".metallib"]) continue;
        u64 sz = file_size_bytes(p);
        if (!sz) {
            if (external_cache_path(p)) unlink(p.UTF8String);
            continue;
        }
        int sk = 0, sidx = 0;
        if (parse_shard_filename(name, &sk, &sidx)) {
            if (sidx > max_idx[sk]) max_idx[sk] = sidx;
            if (found_n[sk] == found_cap[sk]) {
                int ncap = found_cap[sk] ? found_cap[sk] * 2 : 16;
                struct archive_shard_entry *nv = realloc(found_shards[sk], (size_t)ncap * sizeof(*nv));
                if (!nv) continue;
                found_shards[sk] = nv;
                found_cap[sk] = ncap;
            }
            found_shards[sk][found_n[sk]++] = (struct archive_shard_entry){ .idx = sidx, .size = sz };
        } else {
            [legacy_paths addObject:p];
        }
    }

#if WINMAC_HAVE_MTL4
    if (mtl4_compiler_active) {
        if (@available(macOS 26.0, *)) {
            if (init_mtl4_compilers(archive_write_enabled())) {
                if (archive_write && prebuild_mode()) {
                    dispatch_queue_attr_t cqa = dispatch_queue_attr_make_with_qos_class(DISPATCH_QUEUE_CONCURRENT, qos, 0);
                    archive_save_queue = dispatch_queue_create("winmac.metal.archive_save", cqa);
                }
                u64 total_loaded4 = 0, refused4 = 0;
                for (int kind = 0; kind < ARCHIVE_KINDS; kind++) {
                    if (found_n[kind] > 1) {
                        qsort(found_shards[kind], (size_t)found_n[kind], sizeof(struct archive_shard_entry), cmp_shard_size_desc);
                    }
                    NSMutableArray *loaded4 = [NSMutableArray new];
                    for (int i = 0; i < found_n[kind]; i++) {
                        NSString *p = archive_shard_path(kind, found_shards[kind][i].idx);
                        err = nil;
                        id<MTL4Archive> a = [device newArchiveWithURL:[NSURL fileURLWithPath:p] error:&err];
                        if (a) {
                            [loaded4 addObject:a];
                            atomic_fetch_add(&archive_shards_loaded, 1);
                            total_loaded4++;
                        } else {
                            if (external_cache_path(p)) unlink(p.UTF8String);
                            refused4++;
                            fprintf(stderr, "winmac_metal: binary archive %s reload failed (%s), removed\n",
                                    p.lastPathComponent.UTF8String ?: "?", err.localizedDescription.UTF8String ?: "?");
                        }
                    }
                    free(found_shards[kind]);
                    found_shards[kind] = NULL;
                    read_mtl4_archives_by_kind[kind] = [loaded4 copy];
                    atomic_store(&mtl4_last_hit_shard[kind], 0);
                    atomic_store(&mtl4_rr[kind], 0);
                    atomic_store(&mtl4_next_shard_idx[kind], max_idx[kind] + 1);
                    atomic_store(&write_shard_idx[kind], max_idx[kind] + 1);
                }
                fprintf(stderr, "winmac_metal: shader cache %s (compiler=metal4, %llu shards read%s, req_tpg=%d)\n",
                        root.UTF8String ?: "?", (unsigned long long)total_loaded4,
                        refused4 ? ", stale removed" : "", req_tpg_enabled());
                return;
            }
            mtl4_compiler_active = 0;
        } else {
            mtl4_compiler_active = 0;
        }
    }
#endif

    // Metal 3 sharded archives + read-only compatibility for legacy v0.1.7 batch files.
    NSMutableArray<id<MTLBinaryArchive>> *legacy = [NSMutableArray new];
    u64 refused = 0;
    for (NSString *p in legacy_paths) {
        MTLBinaryArchiveDescriptor *bd = [MTLBinaryArchiveDescriptor new];
        bd.url = [NSURL fileURLWithPath:p];
        err = nil;
        id<MTLBinaryArchive> a = [device newBinaryArchiveWithDescriptor:bd error:&err];
        if (a) {
            [legacy addObject:a];
            atomic_fetch_add(&archive_shards_loaded, 1);
        } else {
            if (external_cache_path(p)) unlink(p.UTF8String);
            refused++;
        }
    }

    int low_mem_m3 = host_is_low_mem(host_physical_mem_bytes(), device ? (u64)device.recommendedMaxWorkingSetSize : 0);
    prebuild_active_slots = low_mem_m3 ? 4 : PREBUILD_SLOTS;
    u64 tail_cap = archive_tail_max_bytes();
    u64 total_loaded = legacy.count;
    for (int kind = 0; kind < ARCHIVE_KINDS; kind++) {
        if (found_n[kind] > 1) {
            qsort(found_shards[kind], (size_t)found_n[kind], sizeof(struct archive_shard_entry), cmp_shard_idx_asc);
        }
        NSMutableArray<id<MTLBinaryArchive>> *loaded = [NSMutableArray new];
        int last_valid_idx = -1;
        u64 last_valid_size = 0;
        for (int i = 0; i < found_n[kind]; i++) {
            int sidx = found_shards[kind][i].idx;
            NSString *p = archive_shard_path(kind, sidx);
            MTLBinaryArchiveDescriptor *bd = [MTLBinaryArchiveDescriptor new];
            bd.url = [NSURL fileURLWithPath:p];
            err = nil;
            id<MTLBinaryArchive> a = [device newBinaryArchiveWithDescriptor:bd error:&err];
            if (a) {
                [loaded addObject:a];
                atomic_fetch_add(&archive_shards_loaded, 1);
                total_loaded++;
                last_valid_idx = sidx;
                last_valid_size = found_shards[kind][i].size;
            } else {
                if (external_cache_path(p)) unlink(p.UTF8String);
                refused++;
            }
        }
        free(found_shards[kind]);
        found_shards[kind] = NULL;
        if (legacy.count) [loaded addObjectsFromArray:legacy];
        read_archives_by_kind[kind] = [loaded copy];
        atomic_store(&write_shard_idx[kind], max_idx[kind] + 1);
        atomic_store(&tail_shard_idx[kind], (last_valid_idx >= 0 && last_valid_size < tail_cap) ? last_valid_idx : -1);
        for (int s = 0; s < PREBUILD_SLOTS; s++) {
            pthread_mutex_init(&prebuild_slots[kind][s].lock, NULL);
        }
    }
    prebuild_slots_inited = 1;
    fprintf(stderr, "winmac_metal: shader cache %s (compiler=metal3, %llu pipeline archives read%s)\n",
            root.UTF8String ?: "?", (unsigned long long)total_loaded,
            refused ? ", some made by another macOS removed" : "");
}

static NSUInteger archive_write_batch(int kind, NSArray<archive_add_block> *adds, int retry_alone,
                                      NSMutableArray<archive_add_block> *requeue, int *transient)
{
    if (!adds.count) return 0;
    if (*transient) {
        [requeue addObjectsFromArray:adds];
        return 0;
    }
    int append_idx = atomic_load(&tail_shard_idx[kind]);
    if (append_idx < 0 && atomic_load(&write_shard_idx[kind]) > ARCHIVE_MAX_SHARDS) {
        if (!atomic_exchange(&archive_kind_off[kind], 1))
            fprintf(stderr, "winmac_metal: binary archive: all %d shards of %s are used; no more of this kind are saved\n",
                    ARCHIVE_MAX_SHARDS + 1, archive_shard_path(kind, 0).lastPathComponent.UTF8String ?: "?");
        atomic_fetch_add(&archive_dropped, adds.count);
        return 0;
    }
    NSString *tmp = [archive_root stringByAppendingPathComponent:
        [NSString stringWithFormat:@"shard-%d.tmp.%d.%llu", kind, (int)getpid(), (u64)(uintptr_t)pthread_self()]];
    NSString *hint_path = archive_shard_path(kind, append_idx >= 0 ? append_idx : atomic_load(&write_shard_idx[kind]));
    if (!external_cache_path(tmp) || !external_cache_path(hint_path)) {
        archive_warn(&archive_save_failures, "save", hint_path, "path inside the source tree");
        atomic_fetch_add(&archive_dropped, adds.count);
        return 0;
    }
    NSError *err = nil;
    BOOL saved = NO;
    @autoreleasepool {
        id<MTLBinaryArchive> archive = nil;
        if (append_idx >= 0) {
            NSString *tail_path = archive_shard_path(kind, append_idx);
            if (file_size_bytes(tail_path) > 0) {
                MTLBinaryArchiveDescriptor *bd = [MTLBinaryArchiveDescriptor new];
                bd.url = [NSURL fileURLWithPath:tail_path];
                archive = [device newBinaryArchiveWithDescriptor:bd error:&err];
            }
            if (!archive) {
                atomic_store(&tail_shard_idx[kind], -1);
                append_idx = -1;
                err = nil;
            }
        }
        if (!archive) {
            archive = [device newBinaryArchiveWithDescriptor:[MTLBinaryArchiveDescriptor new] error:&err];
        }
        if (!archive) {
            archive_warn(&archive_save_failures, "creation", hint_path, err.localizedDescription.UTF8String);
            [requeue addObjectsFromArray:adds];
            *transient = 1;
            return 0;
        }
        for (archive_add_block add in adds) add(archive, hint_path);
        err = nil;
        if (archive_fail_next_save) {
            archive_fail_next_save = 0;
            err = [NSError errorWithDomain:@"winmac" code:1 userInfo:@{NSLocalizedDescriptionKey: @"injected save failure"}];
        } else {
            saved = [archive serializeToURL:[NSURL fileURLWithPath:tmp] error:&err];
        }
    }
    if (saved) {
        int idx = append_idx;
        if (idx < 0) {
            idx = atomic_fetch_add(&write_shard_idx[kind], 1);
            if (idx > ARCHIVE_MAX_SHARDS) {
                unlink(tmp.UTF8String);
                atomic_fetch_add(&archive_dropped, adds.count);
                return 0;
            }
        }
        NSString *path = archive_shard_path(kind, idx);
        if (!external_cache_path(path)) {
            archive_warn(&archive_save_failures, "save", path, "path inside the source tree");
            unlink(tmp.UTF8String);
            atomic_fetch_add(&archive_dropped, adds.count);
            return 0;
        }
        if (rename(tmp.UTF8String, path.UTF8String) != 0) {
            archive_warn(&archive_rename_failures, "rename", path, strerror(errno));
            unlink(tmp.UTF8String);
            atomic_fetch_add(&archive_dropped, adds.count);
            return 0;
        }
        u64 final_sz = file_size_bytes(path);
        atomic_store(&tail_shard_idx[kind], (final_sz > 0 && final_sz < archive_tail_max_bytes()) ? idx : -1);
        atomic_fetch_add(&archive_shards_written, 1);
        atomic_fetch_add(&archive_saved, adds.count);
        return adds.count;
    }
    archive_warn(&archive_save_failures, "serialization", tmp, err.localizedDescription.UTF8String);
    unlink(tmp.UTF8String);
    if (is_transient_compiler_error(err)) {
        *transient = 1;
        [requeue addObjectsFromArray:adds];
        return 0;
    }
    if (adds.count == 1) {
        if (retry_alone) return archive_write_batch(kind, adds, 0, requeue, transient);
        atomic_fetch_add(&archive_dropped, 1);
        return 0;
    }
    NSUInteger half = adds.count / 2;
    NSUInteger kept = archive_write_batch(kind, [adds subarrayWithRange:NSMakeRange(0, half)], 0, requeue, transient);
    kept += archive_write_batch(kind, [adds subarrayWithRange:NSMakeRange(half, adds.count - half)], 0, requeue, transient);
    return kept;
}

#if WINMAC_HAVE_MTL4
static void save_mtl4_slot_on_queue(int kind, int slot)
{
    if (@available(macOS 26.0, *)) {
        if (!archive_root || !mtl4_serializers[kind][slot]
            || atomic_load_explicit(&mtl4_next_shard_idx[kind], memory_order_acquire) > ARCHIVE_MAX_SHARDS) {
            atomic_store_explicit(&mtl4_slot_flush_queued[kind][slot], 0, memory_order_release);
            return;
        }
        if (atomic_load_explicit(&mtl4_slot_dirty[kind][slot], memory_order_acquire) == 0) {
            atomic_store_explicit(&mtl4_slot_flush_queued[kind][slot], 0, memory_order_release);
            return;
        }
        if (mtl4_double_buffered && mtl4_slot_count > 1) {
            int expected = slot;
            atomic_compare_exchange_strong_explicit(&mtl4_active_slot[kind], &expected,
                (slot + 1) % mtl4_slot_count, memory_order_acq_rel, memory_order_acquire);
        }
        pthread_rwlock_wrlock(&mtl4_slot_rwlock[kind][slot]);
        u64 dirty = atomic_exchange_explicit(&mtl4_slot_dirty[kind][slot], 0, memory_order_acq_rel);
        if (!dirty) {
            atomic_store_explicit(&mtl4_slot_flush_queued[kind][slot], 0, memory_order_release);
            pthread_rwlock_unlock(&mtl4_slot_rwlock[kind][slot]);
            return;
        }
        NSString *tmp = [archive_root stringByAppendingPathComponent:
            [NSString stringWithFormat:@".mtl4-tmp-%d-%d-%d-%llu.metallib",
                kind, slot, (int)getpid(), (u64)(uintptr_t)pthread_self()]];
        if (!external_cache_path(tmp)) {
            atomic_store_explicit(&mtl4_slot_flush_queued[kind][slot], 0, memory_order_release);
            pthread_rwlock_unlock(&mtl4_slot_rwlock[kind][slot]);
            archive_warn(&archive_save_failures, "save", tmp, "path inside the source tree");
            return;
        }
        NSURL *tmp_url = [NSURL fileURLWithPath:tmp];
        NSError *err = nil;
        id<MTL4PipelineDataSetSerializer> ser = mtl4_serializers[kind][slot];
        BOOL ok = [ser serializeAsArchiveAndFlushToURL:tmp_url error:&err];
        atomic_store_explicit(&mtl4_slot_flush_queued[kind][slot], 0, memory_order_release);
        pthread_rwlock_unlock(&mtl4_slot_rwlock[kind][slot]);
        if (!ok) {
            unlink(tmp.UTF8String);
            NSString *desc = err.localizedDescription ?: @"";
            if ([desc rangeOfString:@"Nothing to serialize" options:NSCaseInsensitiveSearch].location != NSNotFound) {
                return;
            }
            archive_warn(&archive_save_failures, "serialization", tmp, err.localizedDescription.UTF8String);
            if (is_transient_compiler_error(err)) {
                atomic_fetch_add_explicit(&mtl4_slot_dirty[kind][slot], dirty, memory_order_acq_rel);
            }
            return;
        }
        int idx = atomic_fetch_add_explicit(&mtl4_next_shard_idx[kind], 1, memory_order_acq_rel);
        if (idx > ARCHIVE_MAX_SHARDS) {
            unlink(tmp.UTF8String);
            return;
        }
        NSString *dst = archive_shard_path(kind, idx);
        if (!external_cache_path(dst)) {
            unlink(tmp.UTF8String);
            archive_warn(&archive_save_failures, "save", dst, "path inside the source tree");
            return;
        }
        if (rename(tmp.UTF8String, dst.UTF8String) != 0) {
            archive_warn(&archive_rename_failures, "rename", dst, strerror(errno));
            unlink(tmp.UTF8String);
            return;
        }
        atomic_fetch_add(&archive_shards_written, 1);
        atomic_fetch_add(&archive_saved, dirty);
    }
}
#endif

static void save_archive_kind_on_queue_ex(int kind, int force)
{
#if WINMAC_HAVE_MTL4
    if (mtl4_compiler_active) {
        int n = mtl4_slot_count > 0 ? mtl4_slot_count : 1;
        int cur = mtl4_double_buffered ? (atomic_load_explicit(&mtl4_active_slot[kind], memory_order_acquire) % n) : 0;
        u64 min_dirty = force ? 1 : mtl4_timer_min_pipelines();
        for (int s = 0; s < n; s++) {
            if (s != cur && atomic_load_explicit(&mtl4_slot_dirty[kind][s], memory_order_acquire) >= min_dirty) {
                save_mtl4_slot_on_queue(kind, s);
            }
        }
        if (atomic_load_explicit(&mtl4_slot_dirty[kind][cur], memory_order_acquire) >= min_dirty) {
            save_mtl4_slot_on_queue(kind, cur);
        }
        return;
    }
#endif
    (void)force;
    u64 dirty = atomic_exchange(&archive_dirty_count[kind], 0);
    if (!dirty || !archive_unsaved[kind].count) return;
    NSArray<archive_add_block> *adds = [archive_unsaved[kind] copy];
    [archive_unsaved[kind] removeAllObjects];
    NSMutableArray<archive_add_block> *requeue = [NSMutableArray new];
    int transient = 0;
    NSUInteger kept = archive_write_batch(kind, adds, 1, requeue, &transient);
    if (requeue.count) {
        [archive_unsaved[kind] addObjectsFromArray:requeue];
        atomic_fetch_add(&archive_dirty_count[kind], requeue.count);
    }
    if (!kept && adds.count >= ARCHIVE_GIVE_UP_AT && !requeue.count) {
        atomic_store(&archive_kind_off[kind], 1);
    }
}

static void save_archive_on_queue_ex(int force)
{
    for (int kind = 0; kind < ARCHIVE_KINDS; kind++) {
        save_archive_kind_on_queue_ex(kind, force);
    }
}

static void mark_archive_dirty_on_queue(int kind)
{
    u64 n = atomic_fetch_add(&archive_dirty_count[kind], 1) + 1;
    if (!archive_save_queue) return;
    if (n >= ARCHIVE_SAVE_BATCH) {
        save_archive_kind_on_queue_ex(kind, 1);
        return;
    }
    if (atomic_exchange(&archive_save_scheduled, 1) == 0) {
        dispatch_after(dispatch_time(DISPATCH_TIME_NOW, ARCHIVE_SAVE_DELAY_S * NSEC_PER_SEC), archive_save_queue, ^{
            @autoreleasepool {
                save_archive_on_queue_ex(0);
            }
            atomic_store(&archive_save_scheduled, 0);
        });
    }
}

static void enqueue_archive_add(int kind, void (^add_fn)(id<MTLBinaryArchive>, NSString *))
{
    if (!archive_write_enabled() || !archive_root || atomic_load(&archive_kind_off[kind])) return;
    if (atomic_fetch_add(&archive_pending, 1) >= 4096) {
        atomic_fetch_sub(&archive_pending, 1);
        return;
    }
    archive_add_block add = [add_fn copy];
    dispatch_async(archive_save_queue, ^{
        @autoreleasepool {
            if (!archive_unsaved[kind]) archive_unsaved[kind] = [NSMutableArray new];
            [archive_unsaved[kind] addObject:add];
            mark_archive_dirty_on_queue(kind);
        }
        atomic_fetch_sub(&archive_pending, 1);
    });
}

#if WINMAC_HAVE_MTL4
static void schedule_mtl4_archive_flush(int kind, int slot, u64 dirty_after)
{
    if (!archive_write_enabled() || !mtl4_serializers[kind][slot]) return;
    if (dirty_after >= mtl4_flush_batch()) {
        if (atomic_exchange_explicit(&mtl4_slot_flush_queued[kind][slot], 1, memory_order_acq_rel) == 0) {
            if (mtl4_double_buffered && mtl4_slot_count > 1) {
                int expected = slot;
                atomic_compare_exchange_strong_explicit(&mtl4_active_slot[kind], &expected,
                    (slot + 1) % mtl4_slot_count, memory_order_acq_rel, memory_order_acquire);
            }
            dispatch_group_async(archive_save_group, archive_save_queue, ^{
                @autoreleasepool {
                    save_mtl4_slot_on_queue(kind, slot);
                }
            });
        }
        return;
    }
    if (!prebuild_mode() && dirty_after >= mtl4_timer_min_pipelines()
        && atomic_exchange(&archive_save_scheduled, 1) == 0) {
        dispatch_after(dispatch_time(DISPATCH_TIME_NOW, MTL4_ARCHIVE_SAVE_DELAY_S * NSEC_PER_SEC), archive_save_queue, ^{
            @autoreleasepool {
                save_archive_on_queue_ex(0);
            }
            atomic_store(&archive_save_scheduled, 0);
        });
    }
}

API_AVAILABLE(macos(26.0))
static MTL4FunctionDescriptor *mtl4_fn_desc(const struct converted_fn *cf)
{
    if (!cf || !cf->lib || !cf->entry) return nil;
    MTL4LibraryFunctionDescriptor *lf = [MTL4LibraryFunctionDescriptor new];
    lf.library = cf->lib;
    lf.name = cf->entry;
    if (cf->constants) {
        MTL4SpecializedFunctionDescriptor *sf = [MTL4SpecializedFunctionDescriptor new];
        sf.functionDescriptor = lf;
        sf.constantValues = cf->constants;
        return sf;
    }
    return lf;
}

API_AVAILABLE(macos(26.0))
static id<MTLComputePipelineState> mtl4_lookup_compute_archive(MTL4ComputePipelineDescriptor *d4)
{
    NSArray *arcs = read_mtl4_archives_by_kind[ARCHIVE_KIND_COMPUTE];
    NSUInteger n = arcs.count;
    if (!n) return nil;
    NSUInteger start = atomic_load_explicit(&mtl4_last_hit_shard[ARCHIVE_KIND_COMPUTE], memory_order_relaxed);
    if (start >= n) start = 0;
    for (NSUInteger off = 0; off < n; off++) {
        NSUInteger idx = (start + off) % n;
        id<MTL4Archive> arc = arcs[idx];
        id<MTLComputePipelineState> pso = [arc newComputePipelineStateWithDescriptor:d4 error:nil];
        if (pso) {
            if (idx != start) atomic_store_explicit(&mtl4_last_hit_shard[ARCHIVE_KIND_COMPUTE], idx, memory_order_relaxed);
            return pso;
        }
    }
    return nil;
}

API_AVAILABLE(macos(26.0))
static id<MTLRenderPipelineState> mtl4_lookup_render_archive(int kind, MTL4PipelineDescriptor *d4)
{
    if (kind < 0 || kind >= ARCHIVE_KINDS) return nil;
    NSArray *arcs = read_mtl4_archives_by_kind[kind];
    NSUInteger n = arcs.count;
    if (!n) return nil;
    NSUInteger start = atomic_load_explicit(&mtl4_last_hit_shard[kind], memory_order_relaxed);
    if (start >= n) start = 0;
    for (NSUInteger off = 0; off < n; off++) {
        NSUInteger idx = (start + off) % n;
        id<MTL4Archive> arc = arcs[idx];
        id<MTLRenderPipelineState> pso = [arc newRenderPipelineStateWithDescriptor:d4 error:nil];
        if (pso) {
            if (idx != start) atomic_store_explicit(&mtl4_last_hit_shard[kind], idx, memory_order_relaxed);
            return pso;
        }
    }
    return nil;
}

// Whether a pipeline that is in none of the archives is compiled with the archives handed to the compiler too
// (WINMAC_METAL_LOOKUP_ARCHIVES=1; before, always). They were all searched for it just before, and for a pipeline
// whose programs are there with other blending or another format the compiler is no faster with them. But its
// first use of them opens every one: 0.2 to 0.3 s with 87 files, 0.9 to 1.7 s with 266 (3.8 GB) on an M5 Pro
// (family 10, macOS 27), measured alone; in play the first new screen pass held the picture for 1.2 to 1.4 s.
static int compiler_reads_archives(void)
{
    static int on = -1;
    if (on < 0) {
        const char *e = getenv("WINMAC_METAL_LOOKUP_ARCHIVES");
        on = e && strcmp(e, "1") == 0;
    }
    return on;
}

API_AVAILABLE(macos(26.0))
static MTL4CompilerTaskOptions *mtl4_lookup_options(int kind)
{
    if (!compiler_reads_archives() || !use_mtl4_archive_kind(kind)) return nil;
    MTL4CompilerTaskOptions *o = [MTL4CompilerTaskOptions new];
    o.lookupArchives = read_mtl4_archives_by_kind[kind];
    return o;
}

// A line for a pipeline that took 50 ms or more to compile in play (the first 300): the object it draws is left out
// that long. `pipeline` is the handle the "render pipeline made" lines name.
static void note_slow_compile(const char *label, const void *pipeline, u64 ms)
{
    static _Atomic u64 lines;
    if (ms < 50 || prebuild_mode() || atomic_fetch_add(&lines, 1) >= 300) return;
    fprintf(stderr, "winmac_metal: %s pipeline %p was in no archive: compiled in %llu ms\n", label, pipeline, (unsigned long long)ms);
}

API_AVAILABLE(macos(26.0))
static id<MTLRenderPipelineState> mtl4_build_render_pipeline(int archive_kind, const char *label, MTL4PipelineDescriptor *d4, NSError **out_err)
{
    id<MTLRenderPipelineState> pipeline = nil;
    int has_arc = use_mtl4_archive_kind(archive_kind);
    if (has_arc) pipeline = mtl4_lookup_render_archive(archive_kind, d4);
    if (pipeline) {
        atomic_fetch_add(&archive_hits, 1);
        return pipeline;
    }
    if (has_arc) atomic_fetch_add(&archive_misses, 1);
    MTL4CompilerTaskOptions *opts4 = mtl4_lookup_options(archive_kind);
    NSError *err = nil;
    __block int compiled_slot = 0;
    __block u64 dirty_after = 0;
    u64 t = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
    pipeline = compile_with_retry(label, &err, ^id(NSError **e) {
        int s = mtl4_acquire_slot_rdlock(archive_kind);
        id<MTL4Compiler> comp4 = mtl4_compilers[archive_kind][s];
        id<MTLRenderPipelineState> pso = [comp4 newRenderPipelineStateWithDescriptor:d4 compilerTaskOptions:opts4 error:e];
        if (pso && mtl4_serializers[archive_kind][s]) {
            compiled_slot = s;
            dirty_after = atomic_fetch_add_explicit(&mtl4_slot_dirty[archive_kind][s], 1, memory_order_acq_rel) + 1;
        }
        pthread_rwlock_unlock(&mtl4_slot_rwlock[archive_kind][s]);
        return pso;
    });
    if (pipeline) {
        atomic_fetch_add(&archive_added, 1);
        note_slow_compile(label, (__bridge const void *)pipeline, (clock_gettime_nsec_np(CLOCK_UPTIME_RAW) - t) / 1000000);
        if (dirty_after) schedule_mtl4_archive_flush(archive_kind, compiled_slot, dirty_after);
    } else if (is_transient_compiler_error(err)) {
        if (out_err) *out_err = err;
    } else {
        static _Atomic u64 mtl4_g_fb;
        if (atomic_fetch_add(&mtl4_g_fb, 1) < 8)
            fprintf(stderr, "winmac_metal: MTL4Compiler %s failed (%s); falling back to Metal 3\n",
                    label, err.localizedDescription.UTF8String ?: "?");
        if (out_err) *out_err = err;
    }
    return pipeline;
}
#endif

static void prebuild_serialize_detached(int kind, id<MTLBinaryArchive> archive,
                                        NSMutableArray<archive_add_block> *unsaved, int count)
{
    if (!archive || !archive_root || count <= 0) return;
    @autoreleasepool {
        NSString *tmp = [archive_root stringByAppendingPathComponent:
            [NSString stringWithFormat:@"prebuild-%d.tmp.%d.%llu", kind, (int)getpid(), (u64)(uintptr_t)pthread_self()]];
        if (!external_cache_path(tmp)) {
            archive_warn(&archive_save_failures, "prebuild save", tmp, "path inside the source tree");
            atomic_fetch_add(&archive_dropped, (u64)count);
            return;
        }
        NSError *err = nil;
        BOOL saved = [archive serializeToURL:[NSURL fileURLWithPath:tmp] error:&err];
        if (saved) {
            int idx = atomic_fetch_add(&write_shard_idx[kind], 1);
            if (idx > ARCHIVE_MAX_SHARDS) {
                unlink(tmp.UTF8String);
                atomic_fetch_add(&archive_dropped, (u64)count);
                return;
            }
            NSString *path = archive_shard_path(kind, idx);
            if (!external_cache_path(path)) {
                archive_warn(&archive_save_failures, "prebuild save", path, "path inside the source tree");
                unlink(tmp.UTF8String);
                atomic_fetch_add(&archive_dropped, (u64)count);
                return;
            }
            if (rename(tmp.UTF8String, path.UTF8String) != 0) {
                archive_warn(&archive_rename_failures, "prebuild rename", path, strerror(errno));
                unlink(tmp.UTF8String);
                atomic_fetch_add(&archive_dropped, (u64)count);
                return;
            }
            atomic_fetch_add(&archive_shards_written, 1);
            atomic_fetch_add(&archive_saved, (u64)count);
            return;
        }
        unlink(tmp.UTF8String);
        archive_warn(&archive_save_failures, "prebuild serialization", tmp, err.localizedDescription.UTF8String);
        if (!unsaved.count || unsaved.count == 1) {
            atomic_fetch_add(&archive_dropped, (u64)count);
            return;
        }
        NSMutableArray<archive_add_block> *requeue = [NSMutableArray new];
        int transient = 0;
        NSUInteger half = unsaved.count / 2;
        archive_write_batch(kind, [unsaved subarrayWithRange:NSMakeRange(0, half)], 0, requeue, &transient);
        archive_write_batch(kind, [unsaved subarrayWithRange:NSMakeRange(half, unsaved.count - half)], 0, requeue, &transient);
        if (requeue.count) atomic_fetch_add(&archive_dropped, requeue.count);
    }
}

static BOOL prebuild_archive_add(int kind, const char *kind_name,
                                 BOOL (^add_fn)(id<MTLBinaryArchive>, NSError **), NSError **out_error)
{
    if (!prebuild_slots_inited) return NO;
    int nslots = prebuild_active_slots > 0 ? prebuild_active_slots : PREBUILD_SLOTS;
    uint32_t start = atomic_fetch_add(&prebuild_rr[kind], 1) % (uint32_t)nslots;
    struct prebuild_slot *s = NULL;
    for (int i = 0; i < nslots; i++) {
        struct prebuild_slot *cand = &prebuild_slots[kind][(start + (uint32_t)i) % (uint32_t)nslots];
        if (pthread_mutex_trylock(&cand->lock) == 0) {
            s = cand;
            break;
        }
    }
    if (!s) {
        s = &prebuild_slots[kind][start];
        pthread_mutex_lock(&s->lock);
    }
    NSError *err = nil;
    if (!s->archive) {
        s->archive = [device newBinaryArchiveWithDescriptor:[MTLBinaryArchiveDescriptor new] error:&err];
        if (!s->archive) {
            pthread_mutex_unlock(&s->lock);
            if (out_error) *out_error = err;
            return NO;
        }
    }
    BOOL ok = compile_with_retry_bool(kind_name, &err, ^BOOL(NSError **e) {
        return add_fn(s->archive, e);
    });
    if (!ok) {
        pthread_mutex_unlock(&s->lock);
        if (out_error) *out_error = err;
        return NO;
    }
    atomic_fetch_add(&archive_added, 1);
    if (!s->unsaved) s->unsaved = [NSMutableArray new];
    BOOL (^copied_add)(id<MTLBinaryArchive>, NSError **) = [add_fn copy];
    [s->unsaved addObject:[^(id<MTLBinaryArchive> wa, NSString *wp) {
        (void)wp;
        NSError *e = nil;
        copied_add(wa, &e);
    } copy]];
    s->count++;
    id<MTLBinaryArchive> done_archive = nil;
    NSMutableArray<archive_add_block> *done_unsaved = nil;
    int done_count = 0;
    if (s->count >= PREBUILD_SHARD_PIPELINES) {
        done_archive = s->archive;
        done_unsaved = s->unsaved;
        done_count = s->count;
        s->archive = nil;
        s->unsaved = nil;
        s->count = 0;
    }
    pthread_mutex_unlock(&s->lock);
    if (done_archive) {
        prebuild_serialize_detached(kind, done_archive, done_unsaved, done_count);
    }
    return YES;
}

static void prebuild_flush_all_slots(void)
{
    if (!prebuild_slots_inited) return;
    for (int kind = 0; kind < ARCHIVE_KINDS; kind++) {
        NSMutableArray<archive_add_block> *partial = [NSMutableArray new];
        for (int i = 0; i < PREBUILD_SLOTS; i++) {
            struct prebuild_slot *s = &prebuild_slots[kind][i];
            pthread_mutex_lock(&s->lock);
            id<MTLBinaryArchive> done_archive = s->archive;
            NSMutableArray<archive_add_block> *done_unsaved = s->unsaved;
            int done_count = s->count;
            s->archive = nil;
            s->unsaved = nil;
            s->count = 0;
            pthread_mutex_unlock(&s->lock);
            if (!done_archive || done_count <= 0) continue;
            if (done_count < PREBUILD_SHARD_PIPELINES && done_unsaved.count) {
                [partial addObjectsFromArray:done_unsaved];
            } else {
                prebuild_serialize_detached(kind, done_archive, done_unsaved, done_count);
            }
        }
        if (partial.count) {
            NSMutableArray<archive_add_block> *requeue = [NSMutableArray new];
            int transient = 0;
            archive_write_batch(kind, partial, 1, requeue, &transient);
            if (requeue.count) atomic_fetch_add(&archive_dropped, requeue.count);
        }
    }
}

static void flush_all_archives(void)
{
    if (archive_save_queue) {
        if (archive_save_group) {
            dispatch_group_wait(archive_save_group, DISPATCH_TIME_FOREVER);
        }
        dispatch_barrier_sync(archive_save_queue, ^{
            @autoreleasepool {
                save_archive_on_queue_ex(1);
            }
        });
    }
    if (prebuild_mode() && !mtl4_compiler_active) {
        prebuild_flush_all_slots();
    }
}

static void save_archive_at_exit(void)
{
    flush_all_archives();
}

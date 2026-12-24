// Parent-side multi-process MSC worker pool, single-flight IR deduplication,
// and reusable 16 MiB stack helper for winmac_metal.so.
#include <sys/sysctl.h>
extern char **environ;

#define MSC_READY_MAGIC 0x574D5343u /* "WMSC" */
#define MSC_REQ_MAGIC   0x574D5351u /* "WMSQ" */
#define MSC_RESP_MAGIC  0x574D5352u /* "WMSR" */
#define MSC_POOL_MAX    16

struct msc_req_hdr {
    uint32_t magic;
    uint32_t mode;
    uint32_t dual;
    uint32_t gpu_family;
    uint32_t yield_on;
    uint32_t reserved;
    uint64_t compat_flags;
    uint64_t dxil_len;
};

struct msc_resp_hdr {
    uint32_t magic;
    uint32_t ok;
    uint32_t entry_len;
    uint32_t json_len;
    uint32_t lib_len;
    uint32_t err_len;
};

// Reusable 16 MiB stack thread for in-process MSC conversions (avoids
// per-conversion pthread_create/join overhead while keeping the unix-call
// stack safe from libmetalirconverter's deep recursion).
static pthread_mutex_t big_stack_mu = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t big_stack_cv = PTHREAD_COND_INITIALIZER;
static pthread_cond_t big_stack_done_cv = PTHREAD_COND_INITIALIZER;
static pthread_t big_stack_th;
static int big_stack_started;
static int big_stack_stop;
static void (*big_stack_fn)(void *);
static void *big_stack_arg;
static int big_stack_busy;

static void *big_stack_worker(void *unused)
{
    (void)unused;
    pthread_setname_np("winmac-msc-stack");
    pthread_mutex_lock(&big_stack_mu);
    for (;;) {
        while (!big_stack_fn && !big_stack_stop) {
            pthread_cond_wait(&big_stack_cv, &big_stack_mu);
        }
        if (big_stack_stop && !big_stack_fn) break;
        void (*fn)(void *) = big_stack_fn;
        void *arg = big_stack_arg;
        big_stack_fn = NULL;
        big_stack_arg = NULL;
        pthread_mutex_unlock(&big_stack_mu);
        @autoreleasepool {
            fn(arg);
        }
        pthread_mutex_lock(&big_stack_mu);
        big_stack_busy = 0;
        pthread_cond_broadcast(&big_stack_done_cv);
    }
    pthread_mutex_unlock(&big_stack_mu);
    return NULL;
}

static void big_stack_run_block(void *p)
{
    void (^body)(void) = (__bridge void (^)(void))p;
    body();
}

static void on_big_stack(void (^body)(void))
{
    pthread_mutex_lock(&big_stack_mu);
    if (!big_stack_started) {
        pthread_attr_t attr;
        pthread_attr_init(&attr);
        pthread_attr_setstacksize(&attr, 16u << 20);
        if (pthread_create(&big_stack_th, &attr, big_stack_worker, NULL) == 0) {
            big_stack_started = 1;
        }
        pthread_attr_destroy(&attr);
    }
    if (!big_stack_started || big_stack_stop) {
        pthread_mutex_unlock(&big_stack_mu);
        pthread_attr_t attr;
        pthread_t th;
        pthread_attr_init(&attr);
        pthread_attr_setstacksize(&attr, 16u << 20);
        if (pthread_create(&th, &attr, (void *(*)(void *))big_stack_run_block, (__bridge void *)body) == 0) {
            pthread_join(th, NULL);
        }
        pthread_attr_destroy(&attr);
        return;
    }
    while (big_stack_busy) {
        pthread_cond_wait(&big_stack_done_cv, &big_stack_mu);
    }
    big_stack_busy = 1;
    big_stack_fn = big_stack_run_block;
    big_stack_arg = (__bridge void *)body;
    pthread_cond_signal(&big_stack_cv);
    while (big_stack_busy) {
        pthread_cond_wait(&big_stack_done_cv, &big_stack_mu);
    }
    pthread_mutex_unlock(&big_stack_mu);
}

// Single-flight guard for concurrent conversions of the exact same IR key.
static pthread_mutex_t ir_inflight_lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t ir_inflight_cv = PTHREAD_COND_INITIALIZER;
static NSMutableSet<NSString *> *ir_inflight;

static void ir_inflight_release(NSString *key, int owns)
{
    if (!owns) return;
    pthread_mutex_lock(&ir_inflight_lock);
    [ir_inflight removeObject:key];
    pthread_cond_broadcast(&ir_inflight_cv);
    pthread_mutex_unlock(&ir_inflight_lock);
}

static int msc_io_read_all(int fd, void *buf, size_t n)
{
    uint8_t *p = (uint8_t *)buf;
    size_t got = 0;
    while (got < n) {
        ssize_t r = read(fd, p + got, n - got);
        if (r < 0) {
            if (errno == EINTR) continue;
            return -1;
        }
        if (r == 0) return 0;
        got += (size_t)r;
    }
    return 1;
}

static int msc_io_write_all(int fd, const void *buf, size_t n)
{
    const uint8_t *p = (const uint8_t *)buf;
    size_t sent = 0;
    while (sent < n) {
        ssize_t w = write(fd, p + sent, n - sent);
        if (w < 0) {
            if (errno == EINTR) continue;
            return -1;
        }
        if (w == 0) return -1;
        sent += (size_t)w;
    }
    return 1;
}

struct msc_worker_slot {
    int fd;
    pid_t pid;
};

static struct msc_worker_slot msc_slots[MSC_POOL_MAX];
static int msc_free_stack[MSC_POOL_MAX];
static int msc_free_top;
static int msc_pool_count;
static int msc_pool_ready;
static _Atomic int msc_pool_stopping;
static char msc_worker_bin[1024];
static char msc_lib_path_buf[1024];
static pthread_mutex_t msc_pool_lock = PTHREAD_MUTEX_INITIALIZER;
static dispatch_semaphore_t msc_pool_sem;

static void msc_pool_shutdown(void);

static int msc_pool_compute_workers(long ncpu, u64 mem_bytes, u64 ws_bytes, int prebuild, int is_arm64)
{
    if (!is_arm64 && !prebuild) return 0;
    if (ncpu < 1) ncpu = 1;
    int low_mem = (mem_bytes > 0) ? (mem_bytes <= (16ull << 30)) : (ws_bytes > 0 && ws_bytes <= (12ull << 30));
    int mid_mem = (mem_bytes > 0) ? (mem_bytes <= (24ull << 30)) : (ws_bytes > 0 && ws_bytes <= (18ull << 30));
    long def;
    if (low_mem) {
        if (prebuild) {
            def = (ncpu < 6) ? ncpu : 6;
            if (def < 4) def = (ncpu < 4) ? ncpu : 4;
        } else {
            def = 2;
        }
        if (def > ncpu) def = ncpu;
        if (def < 1) def = 1;
        return (int)def;
    }
    if (mid_mem) {
        def = (ncpu < 6) ? ncpu : 6;
        if (def < 4) def = (ncpu < 4) ? ncpu : 4;
        return (int)def;
    }
    def = ncpu;
    if (def < 4) def = 4;
    if (def > 12) def = 12;
    return (int)def;
}

static int msc_pool_target_workers(void)
{
    const char *v = getenv("WINMAC_MSC_WORKERS");
    if (v && v[0]) {
        if (strcmp(v, "0") == 0 || strcasecmp(v, "off") == 0) return 0;
        long n = strtol(v, NULL, 10);
        if (n < 1) return 0;
        if (n > MSC_POOL_MAX) n = MSC_POOL_MAX;
        return (int)n;
    }
    long ncpu = sysconf(_SC_NPROCESSORS_ONLN);
    uint64_t mem_bytes = 0;
    size_t mem_len = sizeof(mem_bytes);
    if (sysctlbyname("hw.memsize", &mem_bytes, &mem_len, NULL, 0) != 0) mem_bytes = 0;
    u64 ws = device ? (u64)device.recommendedMaxWorkingSetSize : 0;
#if defined(__aarch64__)
    int is_arm64 = 1;
#else
    int is_arm64 = 0;
#endif
    return msc_pool_compute_workers(ncpu, (u64)mem_bytes, ws, prebuild_mode(), is_arm64);
}

static int msc_pool_ensure_init(void)
{
    if (atomic_load_explicit(&msc_pool_stopping, memory_order_acquire)) return 0;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        int target = msc_pool_target_workers();
        if (target <= 0) return;
        const char *lib = getenv("WINMAC_MSC_LIB");
        if (!lib || !lib[0] || access(lib, R_OK) != 0) return;
        Dl_info info;
        if (!dladdr((const void *)load_converter, &info) || !info.dli_fname) return;
        const char *slash = strrchr(info.dli_fname, '/');
        if (!slash) return;
        size_t dir_len = (size_t)(slash - info.dli_fname);
        if (dir_len + sizeof("/winmac-msc-worker") >= sizeof(msc_worker_bin)) return;
        memcpy(msc_worker_bin, info.dli_fname, dir_len);
        memcpy(msc_worker_bin + dir_len, "/winmac-msc-worker", sizeof("/winmac-msc-worker"));
        if (access(msc_worker_bin, X_OK) != 0) {
            // When loaded from arm64-unix/winmac_metal.dylib, look beside it in ../x86_64-unix/.
            const char *parent_slash = NULL;
            for (size_t i = dir_len; i > 0; --i) {
                if (info.dli_fname[i - 1] == '/') {
                    parent_slash = info.dli_fname + (i - 1);
                    break;
                }
            }
            if (!parent_slash) return;
            size_t parent_len = (size_t)(parent_slash - info.dli_fname);
            const char *rel = "/x86_64-unix/winmac-msc-worker";
            if (parent_len + strlen(rel) + 1 >= sizeof(msc_worker_bin)) return;
            memcpy(msc_worker_bin, info.dli_fname, parent_len);
            strcpy(msc_worker_bin + parent_len, rel);
            if (access(msc_worker_bin, X_OK) != 0) return;
        }
        if (strlen(lib) >= sizeof(msc_lib_path_buf)) return;
        strcpy(msc_lib_path_buf, lib);

        msc_pool_count = target;
        msc_free_top = target;
        for (int i = 0; i < target; i++) {
            msc_slots[i].fd = -1;
            msc_slots[i].pid = -1;
            msc_free_stack[i] = target - 1 - i;
        }
        msc_pool_sem = dispatch_semaphore_create(target);
        msc_pool_ready = 1;
        atexit(msc_pool_shutdown);
        fprintf(stderr, "winmac_metal: MSC worker pool enabled (workers=%d, bin=%s)\n",
                msc_pool_count, msc_worker_bin);
    });
    return msc_pool_ready && !atomic_load_explicit(&msc_pool_stopping, memory_order_acquire);
}

static void msc_slot_close_reap(struct msc_worker_slot *s, int send_term)
{
    if (s->fd >= 0) {
        close(s->fd);
        s->fd = -1;
    }
    if (s->pid > 0) {
        pid_t pid = s->pid;
        s->pid = -1;
        int st = 0;
        for (int tries = 0; tries < 40; tries++) {
            pid_t r = waitpid(pid, &st, WNOHANG);
            if (r == pid || (r < 0 && errno == ECHILD)) return;
            usleep(5000);
        }
        if (send_term) {
            kill(pid, SIGTERM);
            for (int tries = 0; tries < 20; tries++) {
                pid_t r = waitpid(pid, &st, WNOHANG);
                if (r == pid || (r < 0 && errno == ECHILD)) return;
                usleep(5000);
            }
            kill(pid, SIGKILL);
            waitpid(pid, &st, 0);
        } else {
            waitpid(pid, &st, WNOHANG);
        }
    }
}

static int msc_slot_spawn(struct msc_worker_slot *s)
{
    int sv[2] = { -1, -1 };
    if (socketpair(AF_UNIX, SOCK_STREAM, 0, sv) != 0) return 0;
    int one = 1;
    setsockopt(sv[0], SOL_SOCKET, SO_NOSIGPIPE, &one, sizeof(one));
    setsockopt(sv[1], SOL_SOCKET, SO_NOSIGPIPE, &one, sizeof(one));
    int bufsz = 256 << 10;
    setsockopt(sv[0], SOL_SOCKET, SO_SNDBUF, &bufsz, sizeof(bufsz));
    setsockopt(sv[0], SOL_SOCKET, SO_RCVBUF, &bufsz, sizeof(bufsz));

    posix_spawn_file_actions_t fa;
    posix_spawn_file_actions_init(&fa);
    posix_spawn_file_actions_addopen(&fa, 0, "/dev/null", O_RDONLY, 0);
    posix_spawn_file_actions_addopen(&fa, 1, "/dev/null", O_WRONLY, 0);
    posix_spawn_file_actions_addinherit_np(&fa, 2);
    posix_spawn_file_actions_adddup2(&fa, sv[1], 3);

    posix_spawnattr_t attr;
    posix_spawnattr_init(&attr);
    posix_spawnattr_setflags(&attr, POSIX_SPAWN_CLOEXEC_DEFAULT);

    char *argv[3] = { msc_worker_bin, msc_lib_path_buf, NULL };
    pid_t child = -1;
    int rc = posix_spawn(&child, msc_worker_bin, &fa, &attr, argv, environ);
    posix_spawn_file_actions_destroy(&fa);
    posix_spawnattr_destroy(&attr);
    close(sv[1]);
    if (rc != 0 || child <= 0) {
        close(sv[0]);
        return 0;
    }

    uint32_t ready = 0;
    if (msc_io_read_all(sv[0], &ready, sizeof(ready)) != 1 || ready != MSC_READY_MAGIC) {
        close(sv[0]);
        struct msc_worker_slot tmp = { -1, child };
        msc_slot_close_reap(&tmp, 1);
        return 0;
    }
    s->fd = sv[0];
    s->pid = child;
    return 1;
}

// Returns: 1 = converted ok (out_bytes/out_entry/out_json populated),
//          0 = MSC cleanly refused shader (err populated),
//         -1 = pool unavailable / transport error (caller falls back in-process).
static int msc_pool_convert(u64 dxil, u64 len, int mode, int dual, int family,
                            int yield_on, uint64_t compat_flags,
                            NSMutableData **out_bytes, NSString **out_entry,
                            NSString **out_json, char *err, size_t errlen)
{
    if (!msc_pool_ensure_init()) return -1;
    dispatch_semaphore_wait(msc_pool_sem, DISPATCH_TIME_FOREVER);
    if (atomic_load_explicit(&msc_pool_stopping, memory_order_acquire)) {
        dispatch_semaphore_signal(msc_pool_sem);
        return -1;
    }
    pthread_mutex_lock(&msc_pool_lock);
    int idx = msc_free_stack[--msc_free_top];
    struct msc_worker_slot slot = msc_slots[idx];
    msc_slots[idx].fd = -1;
    msc_slots[idx].pid = -1;
    pthread_mutex_unlock(&msc_pool_lock);

    int res = -1;
    NSMutableData *lib_data = nil;
    if (slot.fd < 0 && !msc_slot_spawn(&slot)) {
        goto release_slot;
    }

    struct msc_req_hdr req = {
        MSC_REQ_MAGIC,
        (uint32_t)mode,
        (uint32_t)(dual ? 1 : 0),
        (uint32_t)family,
        (uint32_t)(yield_on ? 1 : 0),
        0u,
        compat_flags,
        len,
    };
    if (msc_io_write_all(slot.fd, &req, sizeof(req)) != 1
        || msc_io_write_all(slot.fd, (const void *)(uintptr_t)dxil, (size_t)len) != 1) {
        msc_slot_close_reap(&slot, 1);
        goto release_slot;
    }

    struct msc_resp_hdr resp;
    if (msc_io_read_all(slot.fd, &resp, sizeof(resp)) != 1 || resp.magic != MSC_RESP_MAGIC) {
        msc_slot_close_reap(&slot, 1);
        goto release_slot;
    }

    if (!resp.ok) {
        char ebuf[256];
        size_t el = resp.err_len < sizeof(ebuf) - 1 ? resp.err_len : sizeof(ebuf) - 1;
        if (resp.err_len > 0) {
            if (msc_io_read_all(slot.fd, ebuf, el) != 1) {
                msc_slot_close_reap(&slot, 1);
                goto release_slot;
            }
            if (resp.err_len > el) {
                char drain[256];
                size_t rem = resp.err_len - el;
                while (rem > 0) {
                    size_t chunk = rem < sizeof(drain) ? rem : sizeof(drain);
                    if (msc_io_read_all(slot.fd, drain, chunk) != 1) {
                        msc_slot_close_reap(&slot, 1);
                        goto release_slot;
                    }
                    rem -= chunk;
                }
            }
        }
        ebuf[el] = 0;
        snprintf(err, errlen, "%s", el ? ebuf : "the converter refused it");
        res = 0;
        goto release_slot;
    }

    if (resp.entry_len > (1u << 20) || resp.json_len > (16u << 20) || resp.lib_len == 0 || resp.lib_len > (64u << 20)) {
        msc_slot_close_reap(&slot, 1);
        goto release_slot;
    }

    char *eb = resp.entry_len ? (char *)malloc(resp.entry_len) : NULL;
    char *jb = resp.json_len ? (char *)malloc(resp.json_len) : NULL;
    lib_data = [NSMutableData dataWithLength:resp.lib_len];
    if ((resp.entry_len && !eb) || (resp.json_len && !jb) || !lib_data
        || (resp.entry_len && msc_io_read_all(slot.fd, eb, resp.entry_len) != 1)
        || (resp.json_len && msc_io_read_all(slot.fd, jb, resp.json_len) != 1)
        || msc_io_read_all(slot.fd, lib_data.mutableBytes, resp.lib_len) != 1) {
        free(eb);
        free(jb);
        msc_slot_close_reap(&slot, 1);
        goto release_slot;
    }

    *out_entry = resp.entry_len
        ? [[NSString alloc] initWithBytes:eb length:resp.entry_len encoding:NSUTF8StringEncoding]
        : @"main";
    *out_json = resp.json_len
        ? [[NSString alloc] initWithBytes:jb length:resp.json_len encoding:NSUTF8StringEncoding]
        : nil;
    *out_bytes = lib_data;
    free(eb);
    free(jb);
    res = 1;

release_slot:
    pthread_mutex_lock(&msc_pool_lock);
    if (atomic_load_explicit(&msc_pool_stopping, memory_order_acquire)) {
        pthread_mutex_unlock(&msc_pool_lock);
        msc_slot_close_reap(&slot, 1);
        pthread_mutex_lock(&msc_pool_lock);
        msc_free_stack[msc_free_top++] = idx;
        pthread_mutex_unlock(&msc_pool_lock);
    } else {
        msc_slots[idx] = slot;
        msc_free_stack[msc_free_top++] = idx;
        pthread_mutex_unlock(&msc_pool_lock);
    }
    dispatch_semaphore_signal(msc_pool_sem);
    return res;
}

static void msc_pool_shutdown(void)
{
    if (atomic_exchange_explicit(&msc_pool_stopping, 1, memory_order_acq_rel) == 0 && msc_pool_ready) {
        struct msc_worker_slot to_close[MSC_POOL_MAX];
        int n = 0;
        pthread_mutex_lock(&msc_pool_lock);
        for (int i = 0; i < msc_pool_count; i++) {
            if (msc_slots[i].fd >= 0 || msc_slots[i].pid > 0) {
                to_close[n++] = msc_slots[i];
                msc_slots[i].fd = -1;
                msc_slots[i].pid = -1;
            }
        }
        pthread_mutex_unlock(&msc_pool_lock);
        for (int i = 0; i < n; i++) {
            msc_slot_close_reap(&to_close[i], 1);
        }
    }
    pthread_mutex_lock(&big_stack_mu);
    if (big_stack_started && !big_stack_stop) {
        big_stack_stop = 1;
        pthread_cond_signal(&big_stack_cv);
        pthread_mutex_unlock(&big_stack_mu);
        pthread_join(big_stack_th, NULL);
    } else {
        pthread_mutex_unlock(&big_stack_mu);
    }
}

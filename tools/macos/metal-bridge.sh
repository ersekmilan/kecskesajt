#!/bin/sh
# Builds the bridge to Metal for WINMAC_GPU=metal (crates/winmac-gpu/src/metal):
#   tools/macos/metal-bridge.sh OUTPUT_DIR WINDOWS_CC
# It writes OUTPUT_DIR/x86_64-unix/winmac_metal.so, an x86_64 macOS library
# that calls Metal, and OUTPUT_DIR/x86_64-windows/winmac_metal.dll, a PE stub
# marked as a Wine builtin DLL. Wine loads the stub with the library as its
# unix side when OUTPUT_DIR is on WINEDLLPATH. WinMac loads the stub by its
# full path (WINMAC_METAL_DLL) or from beside winmac.exe; Wine then loads
# the WINEDLLPATH copy and binds the library to it.
#
# WINDOWS_CC is the llvm-mingw clang for x86_64-w64-mingw32. The sources are
# kept here because the repository's asset policy allows shell scripts but
# not C or Objective-C files. The library is x86_64 because winmac.exe runs
# under Rosetta: one process, one architecture. macOS 15 is the floor: the
# backend keeps all its memory resident through one MTLResidencySet.
set -e
out="$1"
cc="$2"
[ -n "$out" ] && [ -n "$cc" ] || { echo "usage: $0 OUTPUT_DIR WINDOWS_CC" >&2; exit 2; }
bridge="$(dirname "$0")/../metal/bridge"
controller="$bridge/dualsense.m"
usb_flags="-DWM_USB_AUDIO_TRIAL -framework IOKit"
if [ "${3:-}" = --speaker-trial ]; then
    [ "$out" = target/metal-speaker-trial ] || exit 2
    usb_flags="-DWM_USB_AUDIO_TRIAL -DWM_USB_SPEAKER -framework IOKit"
fi
if [ "${3:-}" = --usb-audio-trial ]; then
    [ "$out" = target/metal-usb-mode-trial ] || exit 2
    usb_flags="-DWM_USB_AUDIO_TRIAL -framework IOKit"
fi
# Never build the scripted pad into a playable bridge.
if [ "${3:-}" = --test-dualsense ]; then
    [ "$out" = target/metal-dualsense-test ] || exit 2
    controller="$bridge/test-dualsense-wine.m"
fi
bridge_arch="${WINMAC_BRIDGE_ARCH:-x86_64}"
case "$bridge_arch" in
    arm64|aarch64)
        clang_arch="arm64"
        unix_dir="aarch64-unix"
        win_dir="aarch64-windows"
        ;;
    x86_64)
        clang_arch="x86_64"
        unix_dir="x86_64-unix"
        win_dir="x86_64-windows"
        ;;
    *)
        echo "unsupported WINMAC_BRIDGE_ARCH: $bridge_arch (expected x86_64 or arm64)" >&2
        exit 2
        ;;
esac
mkdir -p "$out/$unix_dir" "$out/$win_dir" "$out/arm64-unix"
# The opt-in volume guard is a separate program. Never leave an old guard
# beside a new bridge if this SDK cannot build it.
guard="$out/$unix_dir/dualsense-volume"
if ! /usr/bin/clang -arch arm64 -mmacosx-version-min=15.0 -O2 -fobjc-arc -Wall -Wno-unused-function \
    "$bridge/dualsense-volume.m" -framework Foundation -framework CoreAudio -framework QuartzCore \
    -framework IOKit -o "$guard"; then
    rm -f "$guard"
    echo "Temporary DualSense volume is unavailable for $out. Continuing without it." >&2
fi
so="$out/$unix_dir/winmac_metal.so"
dylib="$out/arm64-unix/winmac_metal.dylib"
dll="$out/$win_dir/winmac_metal.dll"
# Keep final basenames inside a temp directory so PE export tables (emitted
# on ARM64EC) record `winmac_metal.dll` rather than a temp suffix, which
# Wine 12's find_builtin_dll matches when binding the Unix library.
tmp_dir=$(mktemp -d "$out/bridge.tmp.XXXXXX")
bridge_src="$tmp_dir/winmac_metal_bridge.m"
so_tmp="$tmp_dir/winmac_metal.so"
dll_tmp="$tmp_dir/winmac_metal.dll"
trap 'rm -rf "$tmp_dir"' EXIT

# The optional native FSR 4 adapter (WINMAC_BUILD_FSR4=1, tools/macos/fsr4) targets macOS 26. The standard build
# does not require that SDK, a model or the C++ runtime.
set -- -mmacosx-version-min=15.0
if [ "${WINMAC_BUILD_FSR4:-0}" = 1 ]; then
    # The optional FSR bridge replaces the whole Metal library. Include
    # the same opt-in speaker path so changing upscalers keeps wired audio.
    usb_flags="$usb_flags -DWM_USB_SPEAKER"
    fsr_src="$(cd "$(dirname "$0")" && pwd)/fsr4"
    fsr_dir="$out/fsr4"
    mkdir -p "$fsr_dir"
    WINMAC_BRIDGE_ARCH="$clang_arch" sh "$fsr_src/build.sh" "${WINMAC_FSR4_ROOT:-$HOME/Library/Application Support/fsr4-native-macos}" "$fsr_dir/winmac_fsr4.o"
    set -- -mmacosx-version-min=26.0 -DWINMAC_HAVE_FSR4=1 -I"$fsr_dir" -x none "$fsr_dir/winmac_fsr4.o" -lc++
fi

# The launcher needs the same family before the title chooses its output size.
cat > "$out/winmac-family.h" <<'HEADER'
#import <Metal/Metal.h>
static int winmac_family(id<MTLDevice> gpu)
{
    if (!gpu) return 0;
    for (int family = 1010; family >= 1001; --family)
        if ([gpu supportsFamily:(MTLGPUFamily)family]) return family;
    return 0;
}
HEADER
/usr/bin/clang -O2 -fobjc-arc -include "$out/winmac-family.h" -x objective-c - \
    -framework Metal -framework Foundation -o "$out/gpu-family" <<'PROBE'
#include <stdio.h>
int main(void) {
    @autoreleasepool { printf("%d\n", winmac_family(MTLCreateSystemDefaultDevice())); }
    return 0;
}
PROBE

if [ "$clang_arch" = x86_64 ]; then
    /usr/bin/clang -arch x86_64 -mmacosx-version-min=15.0 -O3 -g \
        -Wall -Wno-unused-function -o "$out/x86_64-unix/winmac-msc-worker" \
        "$bridge/msc-worker.c" -lpthread
    codesign -s - -f "$out/x86_64-unix/winmac-msc-worker" 2>/dev/null
fi

cat > "$bridge_src" <<'OBJC'
// The unix side of WinMac's Metal backend. Wine calls these entries from
// winmac.exe through ntdll's __wine_unix_call with one argument pointer, on
// the calling thread's unix stack (1 MiB). Every argument struct holds only
// 64-bit words and byte arrays, so Win64 and SysV lay it out alike; the Rust
// side (crates/winmac-gpu/src/metal/bridge.rs) declares the same structs.
//
// Objects are handed to the PE side as handles: a retained pointer as a
// 64-bit word, released by the release entry. Both halves share one address
// space, so the PE side's memory (command streams, argument bytes, uploads)
// is read here in place.
#import <AppKit/AppKit.h>
#include "dualsense.h"
#import <Metal/Metal.h>
#import <MetalFX/MetalFX.h>
#ifdef WINMAC_HAVE_FSR4
#include "winmac_fsr4.h"
#endif
#if __has_include(<MetalFX/MTLFXFrameInterpolator.h>)
#define WINMAC_HAVE_MFX_FG 1
#else
#define WINMAC_HAVE_MFX_FG 0
#endif
#ifndef WINMAC_HAVE_MTL4
#if __has_include(<Metal/MTL4Compiler.h>)
#define WINMAC_HAVE_MTL4 1
#else
#define WINMAC_HAVE_MTL4 0
#endif
#endif
#import <objc/message.h>
#import <objc/runtime.h>
#include "tools/metal/fg-projection/projected.h"
#import <QuartzCore/QuartzCore.h>
#import <QuartzCore/CAMetalLayer.h>
#include <CommonCrypto/CommonDigest.h>
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <mach/mach.h>
#include <math.h>
#include <mach/mach_time.h>
#include <mach/mach_vm.h>
#include <os/lock.h>
#include <pthread.h>
#include <signal.h>
#include <spawn.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/socket.h>
#include <sys/sysctl.h>
#include <sys/un.h>
#include <errno.h>
#include <limits.h>
#include <time.h>
#include <sys/wait.h>
#include <unistd.h>
#include <dirent.h>

typedef uint32_t NTSTATUS;
typedef uint64_t u64;

// Raised whenever an entry, an argument struct or a stream command changes.
#define ABI 42

static id<MTLDevice> device;
static id<MTLCommandQueue> queue;
static id<MTLSharedEvent> event;
// Every resource is untracked, so Metal orders nothing by itself: every
// encoder waits for this fence when it starts and updates it when it ends,
// which keeps all work on the queue in order (to be relaxed later).
static id<MTLFence> fence;
// WINMAC_METALFX_FG: MetalFX frame interpolation is on and this Mac has it.
static int mfx_fg_enabled;
// Immutable after device setup. Pipeline creation can run on worker threads.
static BOOL fg_project_enabled;
static BOOL fg_ui_split_enabled;
static char fg_composite_tag;
static BOOL fg_ui_split_env(BOOL proj, const char *uopt)
{
    // Opt-in: on main the split ran only with M5 projection. Unset stays off on every chip until it is
    // measured per Apple family (an FG-on run on M5, family 10, was 0.8 fps slower with it on by default).
    if (proj) return YES;
    if (!uopt || !uopt[0]) return NO;
    return strcmp(uopt, "1") == 0 || strcasecmp(uopt, "on") == 0 || strcasecmp(uopt, "true") == 0;
}
#ifdef WINMAC_HAVE_FSR4
// mac: WINMAC_FSR4=1 or 412 (in a bridge built with WINMAC_BUILD_FSR4=1): FSR 4.1.2 INT8 Lite upscales in MetalFX
// temporal's place, from the same color, depth, motion and jitter (tools/macos/fsr4/README.md). Runtime opt-in is
// separate from build support. A frame the adapter refuses goes to MetalFX temporal as before.
static _Atomic int fsr4_failed;
static _Atomic u64 fsr4_presents, fsr4_encoded;
static int fsr4_requested(void)
{
    static dispatch_once_t once;
    static int wanted;
    dispatch_once(&once, ^{
        const char *e = getenv("WINMAC_FSR4");
        wanted = e && (!strcmp(e, "1") || !strcmp(e, "412"));
    });
    return wanted;
}
#endif
static id<MTLResidencySet> residency;
static os_unfair_lock residency_lock = OS_UNFAIR_LOCK_INIT;
static int residency_dirty;
#include "mtl4-pipeline.h"
static id<MTLBuffer> ambient_cells, ambient_points;
static BOOL ambient_unroll_ao;
static id<MTLBuffer> ambient_depth;
static id<MTLComputePipelineState> cached_gather, cached_raise;
static MTLSize cached_raise_threads;
static BOOL ambient_large_groups; // initialized by ambient_pipeline's dispatch_once
// Serials are taken and committed under this lock, so they rise in the
// queue's order.
static pthread_mutex_t submit_lock = PTHREAD_MUTEX_INITIALIZER;
static u64 last_serial;
// PE memory: the last serial the GPU finished, and how many command buffers
// ended in an error.
static _Atomic u64 *completion_word;
// WINMAC_METAL_CPU_TIMES=1: GPU busy time and the idle gaps between one command buffer's end and the next one's start.
static os_unfair_lock gap_lock = OS_UNFAIR_LOCK_INIT;
static double gap_last_end;
static _Atomic u64 gap_busy_ns, gap_idle_ns, gap_big_ns, gap_big_n, gap_cbs, gap_late_ns;
static _Atomic u64 scratch_skips, scratch_saved;
// Barriers the title asked for inside compute encoders: sent / left out (WINMAC_METAL_SERIAL_NO_BARRIER), and dispatches.
static _Atomic u64 bar_sent, bar_skipped, disp_n;
// Barriers the bridge sent of itself at a change of pipeline (WINMAC_METAL_SERIAL_COMPUTE=pipeline or direct).
static _Atomic u64 bar_auto;
// Indirect compute dispatches run from the title's own arguments (WINMAC_METAL_DIRECT_INDIRECT_COMPUTE), those run from
// clamped copies, the clamp dispatches made for them, and the encoders ended for a direct one (`=2`).
static _Atomic u64 ind_direct, ind_clamped, ind_clamp_batches, ind_direct_splits, ind_switch_splits;
// Render passes that follow one another with nothing between: all / same targets / same targets and no clear (one pass would do).
static _Atomic u64 bp_pairs, bp_same, bp_merge, bp_bar, bp_passes;
// Of the pairs with only barriers between: same targets / same targets and no clear.
static _Atomic u64 bp_bar_same, bp_bar_merge;
// Encoders made, and the blit-type commands behind the blit ones.
static _Atomic u64 enc_compute, enc_blit, cmd_copy, cmd_fill, cmd_upload, cmd_copytex, cmd_download, cmd_clearuav;
// WINMAC_METAL_TIMELINE=1: every 20 s the last 40 command buffers (commit, GPU start and end, completed handler) and the
// presents between them, in ms from the first commit: where a frame waits.
struct tl_ev { u64 serial; double commit, gs, ge, hdl; unsigned ne_c, nd, ne_r, ndraw; };
static struct tl_ev tl_ring[64];
static unsigned tl_head;
static double tl_pres[32];
static unsigned tl_phead;
static os_unfair_lock tl_lock = OS_UNFAIR_LOCK_INIT;
static double tl_last_dump;
static int tl_slow;      // a present came more than 45 ms after the one before: dump at the next completed buffer
static double tl_slow_at;
static double tl_now(void)
{
    static mach_timebase_info_data_t base;
    if (!base.denom) mach_timebase_info(&base);
    return (double)mach_absolute_time() * base.numer / base.denom / 1e9;
}
static int tl_on(void)
{
    static int on = -1;
    if (on < 0) on = getenv("WINMAC_METAL_TIMELINE") != NULL;
    return on;
}
static void tl_dump(void)
{
    unsigned n = tl_head < 40 ? tl_head : 40, first = tl_head - n;
    double t0 = tl_ring[first % 64].commit;
    for (unsigned i = 0; i < n; i++) {
        struct tl_ev *e = &tl_ring[(first + i) % 64];
        double prev = i ? tl_ring[(first + i - 1) % 64].commit : t0 - 1;
        for (unsigned k = 0; k < 32 && k < tl_phead; k++) {
            double pt = tl_pres[k];
            if (pt > prev && pt <= e->commit) fprintf(stderr, "winmac_metal: timeline PRESENT +%.2f\n", (pt - t0) * 1e3);
        }
        fprintf(stderr, "winmac_metal: timeline s%llu commit +%.2f gpu +%.2f..+%.2f (%.2f ms) handler +%.2f | %u compute enc %u dispatches, %u passes %u draws\n", e->serial,
                (e->commit - t0) * 1e3, (e->gs - t0) * 1e3, (e->ge - t0) * 1e3, (e->ge - e->gs) * 1e3, (e->hdl - t0) * 1e3, e->ne_c, e->nd, e->ne_r, e->ndraw);
    }
}
static _Atomic u64 *error_word;
// Nanoseconds the GPU spent running command buffers, summed.
static _Atomic u64 *gpu_word;

static u64 now_ns(void)
{
    static mach_timebase_info_data_t base;
    if (!base.denom) mach_timebase_info(&base);
    return mach_absolute_time() * base.numer / base.denom;
}

#define SAY(field, ...) snprintf(field, sizeof(field), __VA_ARGS__)
#define OBJ(handle) ((__bridge id)(void *)(uintptr_t)(handle))

static u64 hand_out(id object) { return (u64)(uintptr_t)(__bridge_retained void *)object; }

// Bytes held outside the heap pools, by kind: wrapped title memory, standalone
// buffers and standalone textures. Printed by say_memory.
static _Atomic long long mem_wrap, mem_buf, mem_tex;
static NSMutableArray<id<MTLHeap>> *tex_heaps, *rt_heaps, *buf_heaps;
// tex_heap_lock guards tex_heaps and rt_heaps, buf_heap_lock buf_heaps. say_memory reads the pools under them
// too: unlocked, its enumeration raced a prune on another thread and the process ended with an uncaught
// NSGenericException ("Collection was mutated while being enumerated").
static os_unfair_lock tex_heap_lock = OS_UNFAIR_LOCK_INIT;
static os_unfair_lock buf_heap_lock = OS_UNFAIR_LOCK_INIT;
// The pool's size in GiB; its count in *n and its used bytes in GiB in *used. Call with the pool's lock held.
static double pool_gib(NSMutableArray<id<MTLHeap>> *pool, int *n, double *used)
{
    double t = 0, u = 0;
    *n = (int)pool.count;
    for (id<MTLHeap> h in pool) { t += h.size; u += h.usedSize; }
    *used = u / 1073741824.0;
    return t / 1073741824.0;
}

// GPU memory and residency summary, reported on GPU errors and refused wraps.
// The alias pool's placement heaps alive now and their bytes (entry 21; WINMAC_METAL_ALIAS_SHARE).
static _Atomic long long placed_heaps, placed_heap_bytes;
static id<MTLBuffer> rt_diag_buf;
static void say_memory(const char *when)
{
    int nt = 0, nr = 0, nb = 0;
    double gt, ut = 0, gr, ur = 0, gb, ub = 0;
    os_unfair_lock_lock(&tex_heap_lock);
    gt = pool_gib(tex_heaps, &nt, &ut); gr = pool_gib(rt_heaps, &nr, &ur);
    os_unfair_lock_unlock(&tex_heap_lock);
    os_unfair_lock_lock(&buf_heap_lock);
    gb = pool_gib(buf_heaps, &nb, &ub);
    os_unfair_lock_unlock(&buf_heap_lock);
    fprintf(stderr, "winmac_metal: by kind: wraps %.2f GiB, buffers %.2f GiB, textures %.2f GiB, tex heaps %d (%.2f GiB, %.2f used), rt heaps %d (%.2f GiB, %.2f used), buf heaps %d (%.2f GiB, %.2f used)\n",
            mem_wrap / 1073741824.0, mem_buf / 1073741824.0, mem_tex / 1073741824.0, nt, gt, ut, nr, gr, ur, nb, gb, ub);
    if (atomic_load(&placed_heaps))
        fprintf(stderr, "winmac_metal: alias pool heaps %lld (%.2f GiB)\n", atomic_load(&placed_heaps), atomic_load(&placed_heap_bytes) / 1073741824.0);
    os_unfair_lock_lock(&residency_lock);
    u64 resident = residency.allocatedSize, count = residency.allocationCount;
    os_unfair_lock_unlock(&residency_lock);
    fprintf(stderr, "winmac_metal: memory at %s: device %.1f GiB allocated of %.1f GiB working set; residency set %.1f GiB in %llu allocations\n",
            when, device.currentAllocatedSize / 1073741824.0, device.recommendedMaxWorkingSetSize / 1073741824.0,
            resident / 1073741824.0, count);
    if (rt_diag_buf) {
        const uint32_t *rd = (const uint32_t *)rt_diag_buf.contents;
        if (rd[0] || rd[1] || rd[2] || rd[3] || rd[4] || rd[5]) {
            fprintf(stderr, "winmac_metal: rt sanitize (total): plain16_oob=%u plain32_oob=%u bad_quant=%u packed_oob=%u bad_float3=%u bad_tri_inf_huge=%u\n",
                    rd[0], rd[1], rd[2], rd[3], rd[4], rd[5]);
        }
    }
}

// WINMAC_METAL_CPU_TIMES=1: time spent waiting for the residency lock and adding in make_resident, and committing the set in submit.
static _Atomic u64 rs_ns[4], rs_n[4];
static int ct_on(void)
{
    static dispatch_once_t once;
    static int on;
    dispatch_once(&once, ^{ on = getenv("WINMAC_METAL_CPU_TIMES") != NULL; });
    return on;
}

#include "frame-pace.h"
#include "fg-spacing.h"

static FGSpacing spacing;
static int spacing_slow; // presenting thread, under submit_lock
static SpacingGate spacing_state; // with it
// The GPU's time a frame, smoothed, from the counter the layer empties every few seconds.
static double spacing_gpu(void)
{
    static u64 last;
    static double smooth;
    u64 now = gpu_word ? atomic_load_explicit(gpu_word, memory_order_relaxed) : 0;
    if (now > last && now - last < 250000000ull) {
        double s = (double)(now - last) * 1e-9;
        smooth = smooth > 0 ? 0.9 * smooth + 0.1 * s : s;
    }
    last = now;
    return smooth;
}
static os_unfair_lock spacing_lock = OS_UNFAIR_LOCK_INIT;
static BOOL spacing_enabled(void)
{
    static dispatch_once_t once;
    static BOOL on;
    dispatch_once(&once, ^{
        const char *v = getenv("WINMAC_METALFX_FG_SPACING");
        on = v && !strcmp(v, "1");
    });
    return on;
}

// Handlers may arrive out of order. Each pair owns its timestamps and
// neither handler retains a drawable. Only the second callback updates state.
static double spacing_pair(id<MTLDrawable> generated, id<MTLDrawable> real, u64 frame, double dt, BOOL reset)
{
    double target = fmin(0.030, fmax(0.004, dt * 0.5));
    os_unfair_lock_lock(&spacing_lock);
    double delay = spacing_delay(&spacing, target, reset);
    u64 epoch = spacing.epoch;
    os_unfair_lock_unlock(&spacing_lock);
    __block double first = 0, second = 0;
    void (^sample)(double, BOOL) = ^(double time, BOOL is_real) {
        os_unfair_lock_lock(&spacing_lock);
        if (is_real) second = time; else first = time;
        if (first && second) spacing_sample(&spacing, epoch, frame, target, first, second);
        os_unfair_lock_unlock(&spacing_lock);
    };
    [generated addPresentedHandler:^(id<MTLDrawable> d) { sample(d.presentedTime, NO); }];
    [real addPresentedHandler:^(id<MTLDrawable> d) { sample(d.presentedTime, YES); }];
    return delay;
}
// WINMAC_METAL_ASYNC_RESIDENCY=1: new allocations are committed to the residency set by a background thread about 2 ms after
// they were added (several adds share one commit), so submit usually finds the set committed. A commit costs per added
// allocation (about 0.35 ms for wrapped memory in the 160-185 s scene change of the boat run) and ran on the submit
// thread with the residency lock held. Off by default.
// WINMAC_METAL_RESIDENCY_QUEUE=1: threads that add or remove an allocation put it on a pending list under a lock of
// its own instead of taking the residency lock, which a commit holds for as long as it runs. In the city streaming
// bursts of a 24 GB M5 Pro, commits held it 775 ms in 5 s and the threads mapping new title memory waited 692 ms on
// it (46 ms in smooth windows). Whoever commits (submit, or the worker with WINMAC_METAL_ASYNC_RESIDENCY=1) moves
// the pending changes into the set first, with the residency lock held, so a submission still finds every allocation
// added before it. An allocation removed before its add was moved is simply dropped from the list. Off by default.
static os_unfair_lock pend_lock = OS_UNFAIR_LOCK_INIT;
static NSMutableSet *pend_add;
static NSMutableArray *pend_remove;
static int res_queue_on(void)
{
    static int on = -1;
    if (on < 0) { const char *e = getenv("WINMAC_METAL_RESIDENCY_QUEUE"); on = e && strcmp(e, "1") == 0; }
    return on;
}
// WINMAC_METAL_HITCH_MS set: what the commit that follows a drain takes in (allocations added, their bytes,
// allocations removed), for the line a commit of 20 ms or more writes (commit_took).
static unsigned long drained_adds, drained_removes; static unsigned long long drained_bytes;
// With WINMAC_METAL_COMMIT_LOG=1 too: the submissions the GPU has not finished, and when the last was handed over and
// the last finished, as a commit begins (whether the long commits are the ones that meet GPU work).
static _Atomic int cb_inflight; static _Atomic u64 cb_last_commit_ns, cb_last_done_ns;
static int began_inflight; static u64 began_since_commit, began_since_done;
static int commit_lines_on(void)
{
    static int on = -1;
    if (on < 0) { const char *e = getenv("WINMAC_METAL_HITCH_MS"); on = e && atoi(e) > 0; }
    return on;
}
// WINMAC_METAL_RESIDENCY_KEEP=1: the set is asked to be resident again after each commit, and with a number of
// milliseconds above 1 also by a thread of its own that often. The one request at init was made of an empty set.
// macOS's GPU driver has a collector of wired memory (sysctl iogpu.disable_wired_collector, iogpu.wired_lwm_mb): above
// its low water mark each submission's prepare tries to free wired memory (the kernel log's "FAILED To Free" lines,
// one a submission here), and when nothing in flight holds the set it does: 8 to 12 GiB unwired, which the next
// submission wires again for 100 to 240 ms with the GPU idle, and a commit of the set waits for that. Off by default.
static int keep_ms(void)
{
    static int ms = -1;
    if (ms < 0) { const char *e = getenv("WINMAC_METAL_RESIDENCY_KEEP"); ms = e ? atoi(e) : 0; if (ms < 0) ms = 0; }
    return ms;
}
// WINMAC_METAL_RESIDENCY_DETACH=1: the set is not attached to the queue; it is asked to be resident after each of
// its commits instead. The driver's prepare of a submission tries to free wired memory when what is wired plus what
// the submission requires passes its limit (17.8 GiB on a 24 GB Mac), and with the set attached every submission
// requires all of it, wired or not: from 8.9 GiB in the set on, that is every submission. Off by default.
static int detach_on(void)
{
    static int on = -1;
    if (on < 0) { const char *e = getenv("WINMAC_METAL_RESIDENCY_DETACH"); on = e && strcmp(e, "0") != 0; }
    return on;
}
static _Atomic u64 keep_ns, keep_n, keep_worst;
// Called with residency_lock held.
static void keep_resident(void)
{
    u64 t = now_ns();
    [residency requestResidency];
    u64 d = now_ns() - t;
    atomic_fetch_add(&keep_ns, d); atomic_fetch_add(&keep_n, 1);
    u64 w = atomic_load(&keep_worst);
    while (d > w && !atomic_compare_exchange_weak(&keep_worst, &w, d)) {}
    if (commit_lines_on() && d >= 20000000ull) fprintf(stderr, "winmac_metal: residency request %.0f ms\n", d / 1e6);
}
static void *keep_worker(void *arg)
{
    (void)arg;
    pthread_setname_np("winmac-resident");
    u64 said = now_ns();
    for (;;) {
        usleep((useconds_t)keep_ms() * 1000);
        @autoreleasepool {
            os_unfair_lock_lock(&residency_lock);
            keep_resident();
            os_unfair_lock_unlock(&residency_lock);
        }
        if (commit_lines_on() && now_ns() - said > 5000000000ull) {
            said = now_ns();
            u64 n = atomic_exchange(&keep_n, 0), ns = atomic_exchange(&keep_ns, 0), w = atomic_exchange(&keep_worst, 0);
            fprintf(stderr, "winmac_metal: residency requests (5 s): %llu, %.1f ms in all, longest %.1f ms\n", n, ns / 1e6, w / 1e6);
        }
    }
    return NULL;
}
// Called with residency_lock held, before a commit: when it began (0 with the lines off).
static u64 commit_begin(void)
{
    if (!commit_lines_on()) return 0;
    u64 now = now_ns();
    began_inflight = atomic_load(&cb_inflight);
    began_since_commit = now - atomic_load(&cb_last_commit_ns);
    began_since_done = now - atomic_load(&cb_last_done_ns);
    return now;
}
// Called with residency_lock held, after a commit that began at `began`: a line for a long one.
static void commit_took(u64 began, const char *where)
{
    if (!commit_lines_on()) return;
    u64 ns = now_ns() - began;
    // WINMAC_METAL_COMMIT_LOG=1: every commit, in a short form (ms, added, their KiB, removed, in the set, s or b).
    static int all = -1;
    if (all < 0) all = getenv("WINMAC_METAL_COMMIT_LOG") != NULL;
    if (all)
        fprintf(stderr, "winmac_metal: rc %.2f %lu %llu %lu %lu %c %d %.1f %.1f %d %.2f\n", ns / 1e6, drained_adds, drained_bytes >> 10, drained_removes,
                (unsigned long)residency.allocationCount, where[0], began_inflight, began_since_commit / 1e6, began_since_done / 1e6,
                atomic_load(&cb_inflight), tl_now() * 1e3);
    if (ns >= 20000000ull)
        fprintf(stderr, "winmac_metal: residency commit %.0f ms (%s): %lu added (%.1f MiB), %lu removed, %lu in the set\n", ns / 1e6, where,
                drained_adds, drained_bytes / 1048576.0, drained_removes, (unsigned long)residency.allocationCount);
    drained_adds = drained_removes = 0; drained_bytes = 0;
}
#include "residency-defer.h"
// Called with residency_lock held: applies the pending changes to the set.
static void drain_pending_residency(void)
{
    if (!res_queue_on()) return;
    NSMutableSet *adds; NSMutableArray *removes;
    os_unfair_lock_lock(&pend_lock);
    adds = pend_add; removes = pend_remove;
    pend_add = nil; pend_remove = nil;
    os_unfair_lock_unlock(&pend_lock);
    residency_batch_remove(residency, removes);
    residency_batch_add(residency, adds);
    if (adds.count || removes.count) residency_dirty = 1;
    if (commit_lines_on()) {
        drained_adds += adds.count; drained_removes += removes.count;
        for (id<MTLAllocation> a in adds) drained_bytes += a.allocatedSize;
    }
}
// Takes `allocation` out of the residency set (or out of the pending adds).
static void unresident(id<MTLAllocation> allocation)
{
    if (res_queue_on()) {
        os_unfair_lock_lock(&pend_lock);
        if ([pend_add containsObject:allocation]) {
            [pend_add removeObject:allocation];
        } else {
            if (!pend_remove) pend_remove = [NSMutableArray new];
            [pend_remove addObject:allocation];
        }
        os_unfair_lock_unlock(&pend_lock);
        return;
    }
    os_unfair_lock_lock(&residency_lock);
    [residency removeAllocation:allocation];
    residency_dirty = 1;
    os_unfair_lock_unlock(&residency_lock);
}
static dispatch_semaphore_t res_sem;
static _Atomic int res_pending, res_ready;
static void *res_worker(void *arg)
{
    (void)arg;
    pthread_setname_np("winmac-residency");
    for (;;) {
        dispatch_semaphore_wait(res_sem, DISPATCH_TIME_FOREVER);
        usleep(2000);
        atomic_store(&res_pending, 0);
        @autoreleasepool {
            os_unfair_lock_lock(&residency_lock);
            drain_pending_residency();
            if (residency_dirty) {
                u64 rc0 = ct_on() ? now_ns() : 0;
                u64 began = commit_begin();
                pace_residency(residency);
                if (keep_ms() || detach_on()) keep_resident();
                residency_dirty = 0;
                if (rc0) { atomic_fetch_add(&rs_ns[3], now_ns() - rc0); atomic_fetch_add(&rs_n[3], 1); }
                commit_took(began, "background");
            }
            os_unfair_lock_unlock(&residency_lock);
        }
    }
    return NULL;
}
static void res_kick(void)
{
    static int async = -1;
    if (async < 0) { const char *e = getenv("WINMAC_METAL_ASYNC_RESIDENCY"); async = e && strcmp(e, "0") != 0; }
    if (!async) return;
    if (atomic_exchange(&res_pending, 1)) return;
    static _Atomic int started;
    if (!atomic_exchange(&started, 1)) {
        res_sem = dispatch_semaphore_create(0);
        atomic_store(&res_ready, 1);
        pthread_t th;
        pthread_create(&th, NULL, res_worker, NULL);
        pthread_detach(th);
    }
    while (!atomic_load(&res_ready)) sched_yield();
    dispatch_semaphore_signal(res_sem);
}
static void make_resident(id<MTLAllocation> allocation)
{
    u64 t0 = ct_on() ? now_ns() : 0;
    if (res_queue_on()) {
        os_unfair_lock_lock(&pend_lock);
        u64 t1 = t0 ? now_ns() : 0;
        if (!pend_add) pend_add = [NSMutableSet new];
        [pend_add addObject:allocation];
        os_unfair_lock_unlock(&pend_lock);
        if (t0) {
            atomic_fetch_add(&rs_ns[0], t1 - t0); atomic_fetch_add(&rs_n[0], 1);
            atomic_fetch_add(&rs_ns[1], now_ns() - t1); atomic_fetch_add(&rs_n[1], 1);
        }
        res_kick();
        return;
    }
    os_unfair_lock_lock(&residency_lock);
    u64 t1 = t0 ? now_ns() : 0;
    [residency addAllocation:allocation];
    residency_dirty = 1;
    os_unfair_lock_unlock(&residency_lock);
    if (t0) {
        atomic_fetch_add(&rs_ns[0], t1 - t0); atomic_fetch_add(&rs_n[0], 1);
        atomic_fetch_add(&rs_ns[1], now_ns() - t1); atomic_fetch_add(&rs_n[1], 1);
    }
    res_kick();
}

static int native_lod_bias_on(void)
{
#if WINMAC_HAVE_MTL4
    static int v = -1;
    if (v < 0) {
        if (@available(macOS 26.0, *)) {
            const char *e = getenv("WINMAC_METAL_NATIVE_LOD_BIAS");
            v = (e && e[0]) ? (strcmp(e, "0") != 0) : (gpu_family >= 1010 ? 1 : 0);
        } else {
            v = 0;
        }
    }
    return v;
#else
    return 0;
#endif
}

static int mtl4_cmd_active(void);
static void mtl4_cmd_init(void);
static int mtl4_fx_enabled(void);
static void mtl4_fg_project_release(void);
static void mtl4_sync_to_m3(id<MTLCommandBuffer> m3_cb);
static void mtl4_sync_from_m3(id<MTLCommandBuffer> m3_cb);
struct present_args;
static BOOL present_mtl4_body(
    struct present_args *a, id<CAMetalDrawable> drawable, id<CAMetalDrawable> drawable_interp,
    id<MTLTexture> target, BOOL fit, MTLViewport viewport, id<MTLRenderPipelineState> pipeline,
    u64 start, u64 before_fg, u64 before_real, u64 real_ns);

// 0: the device, its queue, the completion event and the residency set,
// made once. `completion` and `errors` are PE words this library writes.
// `cache`: the folder for the shader cache (a POSIX path; empty: none unless the environment names one).
struct init_args { u64 abi, ok, completion, errors, gpu_ns, max_buffer, working_set, unified, max_samplers, flags, host_flags; char name[64]; char err[128]; char cache[512]; };
static NTSTATUS init(void *p)
{
    struct init_args *a = p;
    @autoreleasepool {
        if (a->abi != ABI) {
            SAY(a->err, "the library has ABI %d and the caller %llu: rebuild both", ABI, a->abi);
            a->abi = ABI;
            return 0;
        }
        // WINMAC_METAL_NO_APP_NAP=1: a process activity for the game's process (App Nap off for it alone, not a system
        // setting): macOS logs "Set AppNap state ... cpu:Y" for wine in the runs that fall into the slow state
        // (docs/SLOW-RUNS.md). The activity lives as long as the process. play-main-mac.sh sets it for the native backend.
        static id nap_activity;
        if (!nap_activity && getenv("WINMAC_METAL_NO_APP_NAP") && strcmp(getenv("WINMAC_METAL_NO_APP_NAP"), "0")) {
            nap_activity = [[NSProcessInfo processInfo] beginActivityWithOptions:NSActivityUserInitiatedAllowingIdleSystemSleep | NSActivityLatencyCritical reason:@"WinMac frame loop"];
            fprintf(stderr, "winmac_metal: App Nap off for this process (WINMAC_METAL_NO_APP_NAP)\n");
        }
        if (!device) {
            device = MTLCreateSystemDefaultDevice();
            queue = [device newCommandQueueWithMaxCommandBufferCount:256];
            event = [device newSharedEvent];
            fence = [device newFence];
            MTLResidencySetDescriptor *rd = [MTLResidencySetDescriptor new];
            rd.label = @"winmac";
            rd.initialCapacity = 4096;
            NSError *e = nil;
            residency = [device newResidencySetWithDescriptor:rd error:&e];
            if (residency) {
                [residency requestResidency];
                if (!detach_on()) [queue addResidencySet:residency];
                if (keep_ms() > 1) { pthread_t th; if (!pthread_create(&th, NULL, keep_worker, NULL)) pthread_detach(th); }
            }
            a->cache[sizeof a->cache - 1] = 0;
            prebuild_init_flag = (a->flags & 2) != 0;
            init_cache(a->cache, !(a->flags & 1));
            mtl4_cmd_init();
#if WINMAC_HAVE_MFX_FG
            if (@available(macOS 26.0, *)) {
                const char *opt = getenv("WINMAC_METALFX_FG_PROJECT");
                fg_project_enabled = opt && !strcmp(opt, "1") && gpu_family == 1010;
                fg_ui_split_enabled = fg_ui_split_env(fg_project_enabled, getenv("WINMAC_METALFX_FG_UI_SPLIT"));
            }
#endif
        }
        if (!device || !queue || !event || !fence || !residency) {
            SAY(a->err, "no Metal device, queue, event or residency set");
            return 0;
        }
        completion_word = (_Atomic u64 *)(uintptr_t)a->completion;
        error_word = (_Atomic u64 *)(uintptr_t)a->errors;
        gpu_word = (_Atomic u64 *)(uintptr_t)a->gpu_ns;
        a->max_buffer = device.maxBufferLength;
        a->working_set = device.recommendedMaxWorkingSetSize;
        a->unified = device.hasUnifiedMemory;
        a->max_samplers = device.maxArgumentBufferSamplerCount;
        u64 hflags = 0;
#if defined(__aarch64__)
        hflags |= 1ull;
#endif
        int translated = 0;
        size_t tlen = sizeof(translated);
        if (sysctlbyname("sysctl.proc_translated", &translated, &tlen, NULL, 0) == 0 && translated == 1)
            hflags |= 2ull;
        if (native_lod_bias_on())
            hflags |= 4ull;
        a->host_flags = hflags;
        strncpy(a->name, device.name.UTF8String, sizeof(a->name) - 1);
        a->ok = 1;
    }
    return 0;
}

// 1: nothing; the cost of a call.
static NTSTATUS nop(void *p)
{
    (void)p;
    return 0;
}

// winemac's table for D3DMetal (winemac.drv/d3dmetal.c): its first ten
// entries. client_cocoa_view is at offset 24 of the window data.
struct macdrv_functions {
    void (*init_display_devices)(int);
    void *(*get_win_data)(void *hwnd);
    void (*release_win_data)(void *data);
    void *(*get_cocoa_window)(void *hwnd, int require_on_screen);
    void *(*create_metal_device)(void);
    void (*release_metal_device)(void *device);
    void *(*view_create_metal_view)(void *view, void *device);
    void *(*view_get_metal_layer)(void *metal_view);
    void (*view_release_metal_view)(void *metal_view);
    void (*on_main_thread)(dispatch_block_t block);
};
static struct macdrv_functions *macdrv;
static CAMetalLayer *layer;
static void *metal_view;

// WINMAC_METAL_RETINA=1 (off unless set). The backing scale of the screen the layer's window
// is on (2 on Retina displays). winemac leaves the Metal layer at its default scale of 1, so on a 2x display the drawable
// had half the window's pixels in each direction and the system scaled the presented picture up a second time, which
// made it soft. On the main thread.
static CGFloat window_scale(void)
{
    static int retina = -1;
    if (retina < 0) {
        const char *v = getenv("WINMAC_METAL_RETINA");
        retina = v && *v && strcmp(v, "0");
    }
    if (!retina) return layer.contentsScale;
    NSView *view = (__bridge NSView *)metal_view;
    NSWindow *window = [view isKindOfClass:[NSView class]] ? view.window : nil;
    CGFloat scale = window ? window.backingScaleFactor : NSScreen.mainScreen.backingScaleFactor;
    return scale >= 1 ? scale : layer.contentsScale;
}

static CGSize hud_window_points;
static _Atomic u64 picture_size; // the game's picture as last presented, width << 32 | height
#if defined(__aarch64__)
static void sync_arm64_metal_view(void *mv_ptr);
#endif

// The layer's size in pixels from its bounds and its window's scale, on the main thread; set as its drawable size when
// it differs (the window was resized, or moved to a screen of another scale).
static CGSize fit_layer_main(void)
{
    // Frame interpolation holds two drawables at a time.
    if (mfx_fg_enabled && layer.maximumDrawableCount < 3)
        layer.maximumDrawableCount = 3;
#if defined(__aarch64__)
    sync_arm64_metal_view(metal_view);
#endif
    CGSize points = layer.bounds.size;
    hud_window_points = points;
    CGFloat scale = window_scale();
    if (layer.contentsScale != scale) layer.contentsScale = scale;
    CGSize pixels = CGSizeMake(points.width * scale, points.height * scale);
    // WINMAC_METAL_DRAWABLE=<W>x<H>: a probe that forces the drawable size (the window system scales it to the window), to
    // measure the cost of the present filters at the size of a bigger display.
    static int forced_w = -1, forced_h;
    if (forced_w < 0) { forced_w = 0; const char *e = getenv("WINMAC_METAL_DRAWABLE"); int w, h; if (e && sscanf(e, "%dx%d", &w, &h) == 2 && w > 0 && h > 0) { forced_w = w; forced_h = h; } }
    if (forced_w > 0) pixels = CGSizeMake(forced_w, forced_h);
    // WINMAC_METAL_DRAWABLE=game: no more pixels than the game's own picture, in the window's shape. A full-screen window
    // on a 4K display otherwise has 3840x2160 drawables for a 1920x1080 picture (#453).
    static int game = -1;
    if (game < 0) { const char *e = getenv("WINMAC_METAL_DRAWABLE"); game = e && !strcmp(e, "game"); }
    u64 shown = game ? atomic_load_explicit(&picture_size, memory_order_relaxed) : 0;
    if (shown && pixels.width >= 1 && pixels.height >= 1) {
        double k = fmax((double)(shown >> 32) / pixels.width, (double)(uint32_t)shown / pixels.height);
        if (k < 1) pixels = CGSizeMake(round(pixels.width * k), round(pixels.height * k));
    }
    if (pixels.width >= 1 && pixels.height >= 1 && !CGSizeEqualToSize(pixels, layer.drawableSize))
        layer.drawableSize = pixels;
    return layer.drawableSize;
}

static CGSize fit_layer(void)
{
    __block CGSize size;
    macdrv->on_main_thread(^{
        size = fit_layer_main();
    });
    return size;
}

// Mouse look through AppKit (`WINMAC_MOUSE_PAD`, on unless 0): clicking inside the game window hides the cursor and
// frees it from the pointer
// (CGAssociateMouseAndMouseCursorPosition), so event.deltaX/deltaY give relative motion with no screen edge; F6,
// Option+Esc or the window losing the focus give it back. Plain Esc goes to the title (its pause menu). Buttons while
// captured: bit 0 left, bit 1 right, bit 2 middle (entry 23 hands them out).
//
// `WINMAC_TRACKPAD_PRESSURE=1` (original Mac work): the Force Touch trackpad's click pressure as well. AppKit sends
// NSEventTypePressure events between a click's mouse down and up on a Force Touch trackpad, with `pressure` 0..1 and
// `stage` (1 the click, 2 the force click); a plain mouse sends none. The monitor keeps the last pressure and stage of
// the click held and whether this click had any. `WINMAC_TRACKPAD_BEHAVIOR` picks the views' pressure configuration:
// `generic` (the default: one stage, no force-click step, pressure across the whole range), `default` (the system's:
// stage 2 at the force click, with its haptic step), `accelerator`.
static os_unfair_lock mouse_lock = OS_UNFAIR_LOCK_INIT;
static double mouse_dx, mouse_dy, mouse_scroll_y;
static uint32_t mouse_held, mouse_pressed;
static int mouse_captured, mouse_cursor_hidden, mouse_monitor_installed;
static __weak NSWindow *mouse_window;
// The click held now: its last pressure (0..1), stage, and whether a pressure event came since its mouse down.
// `press_capable`: the click's mouse down came from a pressure device (its associatedEventsMask has
// NSEventMaskPressure; a plain mouse's has not).
static double press_pressure;
static int press_stage, press_seen, press_capable;
static u64 press_downs;
static u64 press_events;

static int env_off(const char *name)
{
    const char *v = getenv(name);
    return v && (!strcmp(v, "0") || !strcmp(v, "off") || !strcmp(v, "false"));
}

static int mouse_pad_enabled(void)
{
    static int on = -1;
    if (on < 0) on = !env_off("WINMAC_MOUSE_PAD");
    return on;
}

static int trackpad_pressure_enabled(void)
{
    static int on = -1;
    if (on < 0) {
        const char *v = getenv("WINMAC_TRACKPAD_PRESSURE");
        on = v && *v && !env_off("WINMAC_TRACKPAD_PRESSURE");
    }
    return on;
}

static NSPressureConfiguration *pressure_config(void)
{
    static NSPressureConfiguration *config;
    if (!config) {
        const char *b = getenv("WINMAC_TRACKPAD_BEHAVIOR");
        NSPressureBehavior behavior = NSPressureBehaviorPrimaryGeneric;
        if (b && !strcmp(b, "default")) behavior = NSPressureBehaviorPrimaryDefault;
        else if (b && !strcmp(b, "accelerator")) behavior = NSPressureBehaviorPrimaryAccelerator;
        else if (b && !strcmp(b, "click")) behavior = NSPressureBehaviorPrimaryClick;
        config = [[NSPressureConfiguration alloc] initWithPressureBehavior:behavior];
        fprintf(stderr, "winmac_metal: trackpad pressure on (WINMAC_TRACKPAD_PRESSURE=1), behavior %s\n", b && *b ? b : "generic");
    }
    return config;
}

// On the main thread: the pressure configuration on every view of the window, so whichever takes the click has it.
static void set_pressure_config_main(NSView *view)
{
    if (!view) return;
    view.pressureConfiguration = pressure_config();
    for (NSView *sub in view.subviews) set_pressure_config_main(sub);
}

static void set_mouse_captured_main(int on)
{
    if (on && !mouse_captured) {
        mouse_captured = 1;
        CGAssociateMouseAndMouseCursorPosition(false);
        if (!mouse_cursor_hidden) {
            [NSCursor hide];
            mouse_cursor_hidden = 1;
        }
    } else if (!on && mouse_captured) {
        mouse_captured = 0;
        CGAssociateMouseAndMouseCursorPosition(true);
        if (mouse_cursor_hidden) {
            [NSCursor unhide];
            mouse_cursor_hidden = 0;
        }
        os_unfair_lock_lock(&mouse_lock);
        mouse_dx = 0.0;
        mouse_dy = 0.0;
        mouse_scroll_y = 0.0;
        mouse_held = 0;
        mouse_pressed = 0;
        press_pressure = 0.0;
        press_stage = 0;
        press_seen = 0;
        press_capable = 0;
        os_unfair_lock_unlock(&mouse_lock);
    }
}

// A captured click's mouse down: a new press unless the other trigger's button is held already.
static void press_down(NSEvent *event, uint32_t bit, int pressure)
{
    int capable = pressure && (event.associatedEventsMask & NSEventMaskPressure) != 0;
    os_unfair_lock_lock(&mouse_lock);
    if (bit != 4u && !(mouse_held & 3u)) {
        press_pressure = 0.0;
        press_stage = 0;
        press_seen = 0;
        press_capable = capable;
    }
    mouse_held |= bit;
    mouse_pressed |= bit;
    u64 n = bit != 4u ? ++press_downs : 0;
    os_unfair_lock_unlock(&mouse_lock);
    if (pressure && n && n <= 5)
        fprintf(stderr, "winmac_metal: click %llu (button %u): associatedEventsMask 0x%llx, pressure device %d\n",
            (unsigned long long)n, bit, (unsigned long long)event.associatedEventsMask, capable);
}

static void install_mouse_monitor_main(void)
{
    if (mouse_monitor_installed || !mouse_pad_enabled()) return;
    mouse_monitor_installed = 1;
    NSView *view = (__bridge NSView *)metal_view;
    NSWindow *win = [view isKindOfClass:[NSView class]] ? view.window : nil;
    mouse_window = win;
    int pressure = trackpad_pressure_enabled();
    if (pressure && win) set_pressure_config_main(win.contentView);
    NSNotificationCenter *nc = [NSNotificationCenter defaultCenter];
    [nc addObserverForName:NSApplicationDidResignActiveNotification
                    object:nil
                     queue:[NSOperationQueue mainQueue]
                usingBlock:^(__unused NSNotification *note) {
                    set_mouse_captured_main(0);
                }];
    if (win) {
        [nc addObserverForName:NSWindowDidResignKeyNotification
                        object:win
                         queue:[NSOperationQueue mainQueue]
                    usingBlock:^(__unused NSNotification *note) {
                        set_mouse_captured_main(0);
                    }];
    }
    NSEventMask mask = NSEventMaskMouseMoved
        | NSEventMaskLeftMouseDragged
        | NSEventMaskRightMouseDragged
        | NSEventMaskOtherMouseDragged
        | NSEventMaskLeftMouseDown
        | NSEventMaskLeftMouseUp
        | NSEventMaskRightMouseDown
        | NSEventMaskRightMouseUp
        | NSEventMaskOtherMouseDown
        | NSEventMaskOtherMouseUp
        | NSEventMaskScrollWheel
        | NSEventMaskKeyDown;
    if (pressure) mask |= NSEventMaskPressure;
    fprintf(stderr, "winmac_metal: mouse look monitor on (window %s, pressure %d)\n", win ? "found" : "not yet", pressure);
    [NSEvent addLocalMonitorForEventsMatchingMask:mask handler:^NSEvent *(NSEvent *event) {
        NSWindow *gw = mouse_window;
        if (!gw && metal_view) {
            NSView *v = (__bridge NSView *)metal_view;
            if ([v isKindOfClass:[NSView class]]) {
                gw = v.window;
                mouse_window = gw;
                if (gw && pressure) set_pressure_config_main(gw.contentView);
            }
        }
        NSEventType type = event.type;
        if (type == NSEventTypePressure) {
            double pr = event.pressure;
            int stage = (int)event.stage;
            os_unfair_lock_lock(&mouse_lock);
            int first = !press_seen;
            if (mouse_captured && (mouse_held & 3u)) {
                if (isfinite(pr)) press_pressure = pr < 0 ? 0 : pr > 1 ? 1 : pr;
                press_stage = stage;
                press_seen = 1;
            }
            u64 n = ++press_events;
            os_unfair_lock_unlock(&mouse_lock);
            if (n <= 3 || (first && mouse_captured)) fprintf(stderr, "winmac_metal: pressure event %llu: pressure %.3f stage %d captured %d held %u\n",
                (unsigned long long)n, pr, stage, mouse_captured, mouse_held);
            return event;
        }
        if (type == NSEventTypeKeyDown) {
            unsigned short kc = event.keyCode;
            const char *layout = getenv("WINMAC_KEYMAP");
            unsigned short capture_key = layout && !strcasecmp(layout, "xbox") ? 100 : 97; // F8 or F6
            if (kc == 53 && (event.modifierFlags & NSEventModifierFlagOption)) { // Option+Esc releases capture (plain Esc opens pause menu)
                if (mouse_captured) set_mouse_captured_main(0);
            } else if (kc == capture_key) {
                if (mouse_captured) {
                    set_mouse_captured_main(0);
                } else if (gw && gw.isKeyWindow && NSApp.isActive) {
                    set_mouse_captured_main(1);
                }
            }
            return event;
        }
        if (type == NSEventTypeLeftMouseUp || type == NSEventTypeRightMouseUp || type == NSEventTypeOtherMouseUp) {
            // Button 3 / 4 (back, forward) are bits 8 / 16.
            uint32_t bit = type == NSEventTypeLeftMouseUp ? 1u : type == NSEventTypeRightMouseUp ? 2u
                : event.buttonNumber == 3 ? 8u : event.buttonNumber == 4 ? 16u : 4u;
            os_unfair_lock_lock(&mouse_lock);
            mouse_held &= ~bit;
            if (!(mouse_held & 3u)) {
                press_pressure = 0.0;
                press_stage = 0;
                press_seen = 0;
                press_capable = 0;
            }
            os_unfair_lock_unlock(&mouse_lock);
            return event;
        }
        if (type == NSEventTypeLeftMouseDown) {
            if (mouse_captured) {
                if (pressure) [pressure_config() set];
                press_down(event, 1u, pressure);
            } else if (gw && event.window == gw && gw.isKeyWindow && NSApp.isActive) {
                NSView *cv = gw.contentView;
                NSPoint pt = cv ? [cv convertPoint:event.locationInWindow fromView:nil] : NSZeroPoint;
                if (cv && NSPointInRect(pt, cv.bounds)) {
                    set_mouse_captured_main(1);
                }
            }
            return event;
        }
        if (type == NSEventTypeRightMouseDown || type == NSEventTypeOtherMouseDown) {
            if (mouse_captured) {
                uint32_t bit = type == NSEventTypeRightMouseDown ? 2u
                    : event.buttonNumber == 3 ? 8u : event.buttonNumber == 4 ? 16u : 4u;
                if (pressure && bit == 2u) [pressure_config() set];
                press_down(event, bit, pressure);
            }
            return event;
        }
        if (!mouse_captured) return event;
        if (gw && (!gw.isKeyWindow || !NSApp.isActive)) {
            set_mouse_captured_main(0);
            return event;
        }
        if (type == NSEventTypeScrollWheel) {
            if (event.momentumPhase == NSEventPhaseNone) {
                double sy = event.scrollingDeltaY;
                if (isfinite(sy) && sy != 0.0) {
                    os_unfair_lock_lock(&mouse_lock);
                    mouse_scroll_y += sy;
                    os_unfair_lock_unlock(&mouse_lock);
                }
            }
            return event;
        }
        double dx = event.deltaX;
        double dy = event.deltaY;
        if (isfinite(dx) && isfinite(dy) && (dx != 0.0 || dy != 0.0)) {
            os_unfair_lock_lock(&mouse_lock);
            mouse_dx += dx;
            mouse_dy += dy;
            os_unfair_lock_unlock(&mouse_lock);
        }
        return event;
    }];
}

// Leave title-bar dragging and double clicks to the window.
@interface WinMacTitleView : NSView
@end

@implementation WinMacTitleView
- (NSView *)hitTest:(NSPoint)point { return nil; }

- (void)resizeForWindow:(NSNotification *)note
{
    NSWindow *window = self.window;
    if (!window) return;
    CGFloat left = NSMinX([self convertRect:self.bounds toView:nil]);
    CGFloat width = MAX(0, window.frame.size.width - left - 16);
    [self setFrameSize:NSMakeSize(width, self.frame.size.height)];
}
@end

// Keep Wine's window title for the Window menu and accessibility. Display it
// beside the traffic lights, including any subsequent frame statistics.
static void install_left_title(NSWindow *window)
{
    if (!(window.styleMask & NSWindowStyleMaskTitled)) return;

    NSTextField *label = [NSTextField labelWithString:window.title];
    label.font = [NSFont titleBarFontOfSize:0];
    label.alignment = NSTextAlignmentLeft;
    label.lineBreakMode = NSLineBreakByTruncatingTail;
    [label bind:NSValueBinding toObject:window withKeyPath:@"title" options:nil];
    [label sizeToFit];

    NSTitlebarAccessoryViewController *accessory = [NSTitlebarAccessoryViewController new];
    accessory.layoutAttribute = NSLayoutAttributeLeft;
    WinMacTitleView *container = [[WinMacTitleView alloc] initWithFrame:NSMakeRect(
        0, 0, label.frame.size.width + 12, label.frame.size.height)];
    [label setFrameOrigin:NSMakePoint(6, 0)];
    label.autoresizingMask = NSViewWidthSizable | NSViewMinYMargin | NSViewMaxYMargin;
    [container addSubview:label];
    accessory.view = container;
    [window addTitlebarAccessoryViewController:accessory];
    window.titleVisibility = NSWindowTitleHidden;
    [NSNotificationCenter.defaultCenter addObserver:container selector:@selector(resizeForWindow:)
        name:NSWindowDidResizeNotification object:window];
    [container resizeForWindow:nil];
}

#include "hdr.h"
#include "layer-hud.h"


// 3: presents frame `frame`: texture `texture` scaled to the drawable, or a
// clear to a colour that moves with the frame number when it is 0. The
// present is committed behind everything submitted before it. `cpu_ns` is
// the time in this call, `waited_ns` the part of it spent waiting for a
// drawable. Every `refit` frames the drawable size follows the window.
// WINMAC_METAL_PRESENT_FILTER=nearest (default here; the launcher asks for metalfx or linear) | linear | metalfx: how the
// title's output plane is scaled to the drawable.
// metalfx is Apple's spatial scaler (MTLFXSpatialScaler), used only when the drawable is bigger than the plane (it cannot
// shrink, and at the same size nearest is exact); otherwise the present stays nearest. The plane is copied into the scaler's
// own tracked texture first, behind the title's fence, because the scaler's encoder cannot wait on a fence.
// What the environment asks for; the settings menu changes `present_filter_mode` while the title runs (entry 18).
static int present_filter_env(void)
{
    const char *e = getenv("WINMAC_METAL_PRESENT_FILTER");
    return !e ? 0 : !strcmp(e, "linear") ? 1 : !strcmp(e, "metalfx") ? 2 : 0;
}
static int present_filter_mode = -1;
static int present_filter(void)
{
    if (present_filter_mode < 0) {
        present_filter_mode = present_filter_env();
        if (present_filter_mode) fprintf(stderr, "winmac_metal: present filter %s\n", present_filter_mode == 1 ? "linear" : "metalfx");
    }
    return present_filter_mode;
}
static id<MTLFXSpatialScaler> fx_scaler;
static id<MTLTexture> fx_in, fx_out;
static NSUInteger fx_iw, fx_ih, fx_ow, fx_oh;
static MTLPixelFormat fx_ifmt, fx_ofmt;
static int fx_failed;
static id<MTLTexture> fx_prepare(id<MTLTexture> plane, MTLPixelFormat format, NSUInteger width, NSUInteger height)
{
    if (fx_failed || plane.width > width || plane.height > height) return nil;
    if (plane.width == width && plane.height == height) return nil; // Nothing to scale: nearest is exact.
    if (fx_scaler && fx_iw == plane.width && fx_ih == plane.height && fx_ow == width && fx_oh == height &&
        fx_ifmt == plane.pixelFormat && fx_ofmt == format)
        return fx_out;
    fx_scaler = nil; fx_in = nil; fx_out = nil;
    if (![MTLFXSpatialScalerDescriptor supportsDevice:device]) { fx_failed = 1; fprintf(stderr, "winmac_metal: MetalFX spatial scaler not supported here\n"); return nil; }
    MTLFXSpatialScalerDescriptor *d = [MTLFXSpatialScalerDescriptor new];
    d.inputWidth = plane.width; d.inputHeight = plane.height;
    d.outputWidth = width; d.outputHeight = height;
    d.colorTextureFormat = plane.pixelFormat; d.outputTextureFormat = format;
    d.colorProcessingMode = MTLFXSpatialScalerColorProcessingModePerceptual;
    id<MTLFXSpatialScaler> s = [d newSpatialScalerWithDevice:device];
    if (!s) { fx_failed = 1; fprintf(stderr, "winmac_metal: MetalFX spatial scaler refused %lux%lu format %lu -> %lux%lu format %lu\n", (unsigned long)plane.width, (unsigned long)plane.height, (unsigned long)plane.pixelFormat, (unsigned long)width, (unsigned long)height, (unsigned long)format); return nil; }
    MTLTextureDescriptor *ti = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:plane.pixelFormat width:plane.width height:plane.height mipmapped:NO];
    ti.storageMode = MTLStorageModePrivate; ti.usage = s.colorTextureUsage | MTLTextureUsageShaderRead;
    MTLTextureDescriptor *to = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:format width:width height:height mipmapped:NO];
    to.storageMode = MTLStorageModePrivate; to.usage = s.outputTextureUsage | MTLTextureUsageShaderRead;
    fx_in = [device newTextureWithDescriptor:ti]; fx_out = [device newTextureWithDescriptor:to];
    if (!fx_in || !fx_out) { fx_failed = 1; fx_in = nil; fx_out = nil; return nil; }
    fx_scaler = s; fx_iw = plane.width; fx_ih = plane.height; fx_ow = width; fx_oh = height; fx_ifmt = plane.pixelFormat; fx_ofmt = format;
    fprintf(stderr, "winmac_metal: MetalFX spatial scaler %lux%lu -> %lux%lu\n", (unsigned long)fx_iw, (unsigned long)fx_ih, (unsigned long)fx_ow, (unsigned long)fx_oh);
    return fx_out;
}

// `WINMAC_METALFX_FG=1`: a frame between every two the title presents, made by
// MTLFXFrameInterpolator from the depth and motion vectors of the temporal upscale.
// MetalFX Frame Interpolation (`MTLFXFrameInterpolator`, macOS 26+).
// Live presentation FG (`WINMAC_METALFX_FG=1`) consumes the exact depth and
// motion-vector snapshots captured by `K_TEMPORAL_UPSCALE`, generates an
// intermediate frame with `MTLFXFrameInterpolator`, composites the crisp UI
// overlay onto both frames independently, and paces the real frame via
// non-blocking `presentDrawable:afterMinimumDuration:`.
static int mfx_fg_ok;
// The environment asks for it, whether or not this Mac has it (the settings menu's "default", entry 18).
static int mfx_fg_env;
static int mfx_fg_mtl4_ok;
static int fg_mv_scale_custom;
static float fg_mv_sx = 1.0f, fg_mv_sy = 1.0f;

#if WINMAC_HAVE_MFX_FG
struct mfx_fg_entry {
    int used;
    int failed;
    u64 color_fmt, depth_fmt, motion_fmt, ui_fmt, output_fmt;
    u64 in_w, in_h, out_w, out_h;
    u64 last_use;
    __strong id interp; // id<MTLFXFrameInterpolator> on macOS 26+
};
#define MFX_FG_CACHE_CAP 4
static struct mfx_fg_entry mfx_fg_cache[MFX_FG_CACHE_CAP];
static u64 mfx_fg_use_clock;
#endif

// Guarded by `submit_lock`; `fg_snap_valid` and `fg_prev_ready` are atomic for
// lock-free pre-checks before `[layer nextDrawable]`.
static _Atomic int fg_snap_valid;
static _Atomic int fg_prev_ready;
static id<MTLTexture> fg_depth_r32f;
static u64 fg_depth_w, fg_depth_h, fg_depth_fmt, fg_depth_usage;
static id<MTLTexture> fg_motion_snap;
static u64 fg_mv_w, fg_mv_h, fg_mv_fmt, fg_mv_usage;
static id<MTLTexture> fg_prev_color;
static u64 fg_prev_w, fg_prev_h, fg_prev_fmt, fg_prev_usage;
static id<MTLTexture> fg_curr_color;
static u64 fg_curr_w, fg_curr_h, fg_curr_fmt, fg_curr_usage;
static id<MTLTexture> fg_interp_out;
static u64 fg_out_w, fg_out_h, fg_out_fmt, fg_out_usage;
static NSUInteger fg_snap_w, fg_snap_h;
static float fg_snap_mv_sx = 1.0f, fg_snap_mv_sy = 1.0f;
static float fg_snap_near = 0.1f, fg_snap_far = 1000.0f, fg_snap_fov = 60.0f, fg_snap_dt = 0.0f;
static int fg_snap_depth_rev = 1;
static int fg_snap_reset = 0;
// With UI split on, fg_curr_color is filled just before a final UI draw.
// Keep the target alive until present verifies that it really was displayed.
static id<MTLTexture> fg_composite_target;
static MTLTextureUsage fg_ui_color_extra_usage;
static BOOL fg_prev_split, fg_was_projected;
// Start on MetalFX and require six quiet snapshots before returning to
// projection. Both paths keep the scene colour pair up to date.
static _Atomic unsigned fg_motion_hold = 6;
static void fg_motion_result(BOOL fast)
{
    if (fast) {
        atomic_store(&fg_motion_hold, 6);
    } else {
        unsigned left = atomic_load(&fg_motion_hold);
        if (left) atomic_compare_exchange_strong(&fg_motion_hold, &left, left - 1);
    }
}
static void fg_drop_projection(void)
{
    fg_composite_target = nil;
    fg_project_ready = fg_prev_split = fg_was_projected = NO;
}
static u64 fg_prev_time_ns;
static double fg_ema_dt = 1.0 / 30.0;
static int fg_need_reset = 1;
static u64 fg_interp_count;
static id<MTLComputePipelineState> fg_snap_pso[2]; // 0 = depth2d, 1 = r32f
static int fg_snap_pso_failed;

static int mfx_is_depth_format(MTLPixelFormat f)
{
    return f == MTLPixelFormatDepth32Float
        || f == MTLPixelFormatDepth32Float_Stencil8
        || f == MTLPixelFormatDepth16Unorm
        || f == MTLPixelFormatDepth24Unorm_Stencil8;
}

static void mfx_fg_init_once(void)
{
#if WINMAC_HAVE_MFX_FG
    if (@available(macOS 26.0, *)) {
        if ([MTLFXFrameInterpolatorDescriptor class]) {
            mfx_fg_ok = [MTLFXFrameInterpolatorDescriptor supportsDevice:device] ? 1 : 0;
            mfx_fg_mtl4_ok = [MTLFXFrameInterpolatorDescriptor supportsMetal4FX:device] ? 1 : 0;
        }
    }
#endif
    // F10 can enable interpolation after an FG-off launch. The motion guard
    // needs its kernel before it can release the initial six-frame hold.
    if (mfx_fg_ok && fg_project_enabled) fg_project_compile(device);
    const char *fg = getenv("WINMAC_METALFX_FG");
    if (fg && fg[0] && strcmp(fg, "0") != 0 && strcasecmp(fg, "false") != 0 && strcasecmp(fg, "off") != 0) {
        mfx_fg_env = 1;
        if (mfx_fg_ok) {
            mfx_fg_enabled = 1;
            const char *mvs = getenv("WINMAC_METALFX_FG_MV_SCALE");
            if (mvs && mvs[0]) {
                float sx = 0.0f, sy = 0.0f;
                if (sscanf(mvs, "%f,%f", &sx, &sy) == 2) {
                    fg_mv_scale_custom = 1;
                    fg_mv_sx = sx;
                    fg_mv_sy = sy;
                }
            }
            fprintf(stderr, "winmac_metal: MetalFX Frame Interpolation enabled (fg=1, metal4fx=%d, mv_scale=%s)\n",
                    mfx_fg_mtl4_ok, fg_mv_scale_custom ? mvs : "temporal-input-px");
        } else {
            fprintf(stderr, "winmac_metal: WINMAC_METALFX_FG=1 requested but MTLFXFrameInterpolator is unavailable on this OS/GPU; falling back\n");
        }
    } else {
        fprintf(stderr, "winmac_metal: frame generation not asked for (WINMAC_METALFX_FG is %s; tools/macos/repro-native.sh and play-logged.sh set it to 1)\n",
                fg && fg[0] ? fg : "unset");
    }
}

// Read once, at the first present or temporal upscale.
static void mfx_fg_init(void)
{
    static dispatch_once_t once;
    dispatch_once(&once, ^{ mfx_fg_init_once(); });
}

// Why frame generation makes no frame, said once for each reason (a log used to show nothing at all for most).
static void fg_idle(unsigned reason, const char *why)
{
    static _Atomic unsigned said;
    if (atomic_fetch_or(&said, 1u << reason) & (1u << reason)) return;
    fprintf(stderr, "winmac_metal: frame generation makes no frame: %s\n", why);
}

struct fg_snap_args { uint32_t w, h; float mv_sx, mv_sy; uint32_t depth_rev, clean; };

// WINMAC_METALFX_FG_CLEAN (a switch so that the two can be compared; the settings menu changes it while the title
// runs, entry 18): frame interpolation gets the motion
// vectors mended by the pass below and the title's own camera planes, field of view and frame time. Off, it gets the
// motion vectors as the title wrote them and the fixed camera it had before (near 0.1, far 1000, 60 degrees).
static int fg_clean_env(void)
{
    const char *e = getenv("WINMAC_METALFX_FG_CLEAN");
    return e && e[0] && strcmp(e, "0") != 0;
}
static int fg_clean_on = -1;
static int fg_clean(void)
{
    if (fg_clean_on < 0) fg_clean_on = fg_clean_env();
    return fg_clean_on;
}
// WINMAC_METALFX_FG_HITCH_SKIP (default off; "1" enables): bail out of
// `afterMinimumDuration:` hold on moderate frame hitches (>1.35x EMA and >50 ms)
// and skip encoding an interpolated frame on severe hitches (>2.0x EMA and >80 ms).
static int fg_hitch_skip_on(void)
{
    static int v = -1;
    if (v < 0) {
        const char *e = getenv("WINMAC_METALFX_FG_HITCH_SKIP");
        v = (e && strcmp(e, "1") == 0) ? 1 : 0;
    }
    return v;
}

// Gated by `clean`, the switch above. There is no explicit interpolate command; only the interpolation at the
// present.
// Combined single-pass compute pipeline for MetalFX Frame Interpolation:
// converts/copies active-rect depth into R32Float, inpaints non-finite and
// out-of-screen sentinel motion vectors (e.g. -10000.0) from the closest-depth
// valid neighbor (7x7). Mode 2 preserves all valid motion. Mode 1 also
// dilates foreground motion over a 3x3 neighborhood.
static id<MTLComputePipelineState> mfx_fg_snap_pipeline(int depth_is_r32f)
{
    int idx = depth_is_r32f ? 1 : 0;
    if (fg_snap_pso[idx] || fg_snap_pso_failed || !device) return fg_snap_pso[idx];
    static NSString *const src =
        @"#include <metal_stdlib>\n"
        @"using namespace metal;\n"
        @"struct FgSnapArgs { uint w; uint h; float mv_sx; float mv_sy; uint depth_rev; uint clean; };\n"
        @"static inline bool mv_is_bad(float4 mv, FgSnapArgs a) {\n"
        @"    float2 px = mv.xy * float2(a.mv_sx, a.mv_sy);\n"
        @"    return !isfinite(mv.x) || !isfinite(mv.y)\n"
        @"        || fabs(mv.x) > 4096.0f || fabs(mv.y) > 4096.0f\n"
        @"        || fabs(px.x) > float(a.w) || fabs(px.y) > float(a.h);\n"
        @"}\n"
        @"static inline bool depth_is_closer(float cand, float cur, uint depth_rev) {\n"
        @"    return depth_rev != 0u ? (cand > cur) : (cand < cur);\n"
        @"}\n"
        @"static inline float read_depth(depth2d<float, access::read> d, uint2 p) { return d.read(p); }\n"
        @"static inline float read_depth(texture2d<float, access::read> d, uint2 p) { return d.read(p).r; }\n"
        @"#if FG_TILED\n"
        @"// One 16x16 dispatch group plus a three-pixel halo. Repeated edge\n"
        @"// candidates cannot change the first winner of a strict depth test.\n"
        @"constant uint tileCount = 22 * 22;\n"
        @"static inline uint2 tile_pixel(uint2 origin, int i, constant FgSnapArgs &a) {\n"
        @"    int2 p = int2(origin) + int2(i % 22, i / 22) - 3;\n"
        @"    return uint2(clamp(p, int2(0), int2(a.w, a.h) - 1));\n"
        @"}\n"
        @"template<int radius>\n"
        @"static inline int nearest(threadgroup const float *tile, int center, float best, uint rev) {\n"
        @"    int winner = -1;\n"
        @"    #pragma unroll\n"
        @"    for (int y = -radius; y <= radius; y++) {\n"
        @"        #pragma unroll\n"
        @"        for (int x = -radius; x <= radius; x++) {\n"
        @"            int i = center + y * 22 + x;\n"
        @"            float z = tile[i];\n"
        @"            bool closer = depth_is_closer(z, best, rev);\n"
        @"            best = select(best, z, closer);\n"
        @"            winner = select(winner, i, closer);\n"
        @"        }\n"
        @"    }\n"
        @"    return winner;\n"
        @"}\n"
        @"#else\n"
        @"constant uint tileCount = 1;\n"
        @"template<bool motion_first, typename Depth>\n"
        @"static inline float4 repair(Depth src_d, texture2d<float, access::read> src_m,\n"
        @"                           constant FgSnapArgs &a, uint2 gid, bool bad, float best_d, float4 best_m) {\n"
        @"    int rad = bad ? 3 : 1;\n"
        @"    int x0 = max(0, int(gid.x) - rad);\n"
        @"    int x1 = min(int(a.w) - 1, int(gid.x) + rad);\n"
        @"    int y0 = max(0, int(gid.y) - rad);\n"
        @"    int y1 = min(int(a.h) - 1, int(gid.y) + rad);\n"
        @"    for (int ny = y0; ny <= y1; ny++) {\n"
        @"        for (int nx = x0; nx <= x1; nx++) {\n"
        @"            uint2 np = uint2(uint(nx), uint(ny));\n"
        @"            float4 nm;\n"
        @"            if (motion_first) {\n"
        @"                nm = src_m.read(np);\n"
        @"                if (mv_is_bad(nm, a)) continue;\n"
        @"            }\n"
        @"            float nd = read_depth(src_d, np);\n"
        @"            if (!isfinite(nd) || !depth_is_closer(nd, best_d, a.depth_rev)) continue;\n"
        @"            if (!motion_first) {\n"
        @"                nm = src_m.read(np);\n"
        @"                if (mv_is_bad(nm, a)) continue;\n"
        @"            }\n"
        @"            best_d = nd;\n"
        @"            best_m = nm;\n"
        @"        }\n"
        @"    }\n"
        @"    return best_m;\n"
        @"}\n"
        @"#endif\n"
        @"template<typename Depth>\n"
        @"static inline void snapshot(Depth src_d, texture2d<float, access::read> src_m,\n"
        @"                            texture2d<float, access::write> dst_d, texture2d<float, access::write> dst_m,\n"
        @"                            constant FgSnapArgs &a, uint2 gid, threadgroup float *tile) {\n"
        @"#if FG_TILED\n"
        @"    uint2 local = gid % 16u, origin = gid - local;\n"
        @"    if (a.clean != 0u) {\n"
        @"        // All lanes, including padding on the last group, must reach the barrier.\n"
        @"        for (uint i = local.y * 16 + local.x; i < tileCount; i += 256) {\n"
        @"            uint2 p = tile_pixel(origin, i, a);\n"
        @"            float z = read_depth(src_d, p);\n"
        @"            bool skip = !isfinite(z) || mv_is_bad(src_m.read(p), a);\n"
        @"            tile[i] = skip ? (a.depth_rev != 0u ? -FLT_MAX : FLT_MAX) : z;\n"
        @"        }\n"
        @"        threadgroup_barrier(mem_flags::mem_threadgroup);\n"
        @"    }\n"
        @"#endif\n"
        @"    if (gid.x >= a.w || gid.y >= a.h) return;\n"
        @"    float d0 = read_depth(src_d, gid);\n"
        @"    float d_clean = isfinite(d0) ? d0 : (a.depth_rev != 0u ? 0.0f : 1.0f);\n"
        @"    dst_d.write(float4(d_clean, 0.0f, 0.0f, 1.0f), gid);\n"
        @"    float4 m0 = src_m.read(gid);\n"
        @"    if (a.clean == 0u) { dst_m.write(m0, gid); return; }\n"
        @"    bool bad = mv_is_bad(m0, a);\n"
        // Vote before valid lanes return. In a solid patch of invalid motion,
        // reject sentinels before fetching depth. Else skip motion reads for
        // neighbors that cannot win. Both paths keep the same tie order.
        @"#if !FG_TILED\n"
        @"    bool motion_first = simd_all(bad);\n"
        @"#endif\n"
        @"    if (a.clean == 2u && !bad) { dst_m.write(m0, gid); return; }\n"
        @"    float4 best_m = bad ? float4(0.0f) : m0;\n"
        @"    float best_d = bad ? (a.depth_rev != 0u ? -1.0f : 2.0f) : d_clean;\n"
        @"#if FG_TILED\n"
        @"    int center = (local.y + 3) * 22 + local.x + 3;\n"
        @"    int winner = bad ? nearest<3>(tile, center, best_d, a.depth_rev)\n"
        @"                     : nearest<1>(tile, center, best_d, a.depth_rev);\n"
        @"    if (winner >= 0) best_m = src_m.read(tile_pixel(origin, winner, a));\n"
        @"#else\n"
        @"    if (motion_first) best_m = repair<true>(src_d, src_m, a, gid, bad, best_d, best_m);\n"
        @"    else best_m = repair<false>(src_d, src_m, a, gid, bad, best_d, best_m);\n"
        @"#endif\n"
        @"    dst_m.write(best_m, gid);\n"
        @"}\n"
        @"kernel void fg_snap_depth_mv(\n"
        @"    depth2d<float, access::read> src_d [[texture(0)]],\n"
        @"    texture2d<float, access::read> src_m [[texture(1)]],\n"
        @"    texture2d<float, access::write> dst_d [[texture(2)]],\n"
        @"    texture2d<float, access::write> dst_m [[texture(3)]],\n"
        @"    constant FgSnapArgs &a [[buffer(0)]],\n"
        @"    uint2 gid [[thread_position_in_grid]])\n"
        @"{\n"
        @"    threadgroup float tile[tileCount];\n"
        @"    snapshot(src_d, src_m, dst_d, dst_m, a, gid, tile);\n"
        @"}\n"
        @"kernel void fg_snap_r32f_mv(\n"
        @"    texture2d<float, access::read> src_d [[texture(0)]],\n"
        @"    texture2d<float, access::read> src_m [[texture(1)]],\n"
        @"    texture2d<float, access::write> dst_d [[texture(2)]],\n"
        @"    texture2d<float, access::write> dst_m [[texture(3)]],\n"
        @"    constant FgSnapArgs &a [[buffer(0)]],\n"
        @"    uint2 gid [[thread_position_in_grid]])\n"
        @"{\n"
        @"    threadgroup float tile[tileCount];\n"
        @"    snapshot(src_d, src_m, dst_d, dst_m, a, gid, tile);\n"
        @"}\n";
    NSError *err = nil;
    // The snapshot shader relies on isfinite() for both depth and motion.
    MTLCompileOptions *options = nil;
    const char *safe = getenv("WINMAC_METALFX_FG_SAFE_MATH");
    if (safe && !strcmp(safe, "1")) {
        options = [MTLCompileOptions new];
        options.mathMode = MTLMathModeSafe;
    }
    const char *tiled = getenv("WINMAC_METALFX_FG_TILED");
    if (tiled && !strcmp(tiled, "1")) {
        if (!options) options = [MTLCompileOptions new];
        options.preprocessorMacros = @{@"FG_TILED": @1};
    }
    id<MTLLibrary> lib = [device newLibraryWithSource:src options:options error:&err];
    NSString *names[2] = { @"fg_snap_depth_mv", @"fg_snap_r32f_mv" };
    for (int i = 0; i < 2; i++) {
        id<MTLFunction> fn = lib ? [lib newFunctionWithName:names[i]] : nil;
        fg_snap_pso[i] = fn ? [device newComputePipelineStateWithFunction:fn error:&err] : nil;
    }
    if (!fg_snap_pso[0] || !fg_snap_pso[1]) {
        fg_snap_pso_failed = 1;
        fprintf(stderr, "winmac_metal: fg_snap pipeline failed: %s\n",
                err.localizedDescription.UTF8String ?: "?");
    }
    return fg_snap_pso[idx];
}

static id<MTLTexture> mfx_ensure_private_tex(
    __strong id<MTLTexture> *slot, u64 *sw, u64 *sh, u64 *sfmt, u64 *susage,
    NSUInteger w, NSUInteger h, MTLPixelFormat fmt, MTLTextureUsage usage,
    NSMutableArray *cb_retain)
{
    if (*slot && *sw == (u64)w && *sh == (u64)h && *sfmt == (u64)fmt
        && ((*susage & (u64)usage) == (u64)usage)) {
        return *slot;
    }
    if (*slot) {
        if (cb_retain) [cb_retain addObject:*slot];
        defer_unresident(*slot);
        *slot = nil;
    }
    MTLTextureDescriptor *td = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:fmt
                                                                                  width:w
                                                                                 height:h
                                                                              mipmapped:NO];
    td.storageMode = MTLStorageModePrivate;
    td.hazardTrackingMode = MTLHazardTrackingModeUntracked;
    td.usage = usage;
    id<MTLTexture> t = [device newTextureWithDescriptor:td];
    if (!t) return nil;
    make_resident(t);
    *slot = t;
    *sw = (u64)w;
    *sh = (u64)h;
    *sfmt = (u64)fmt;
    *susage = (u64)usage;
    return t;
}

#include "fg-pass-capture.h"

#if WINMAC_HAVE_MFX_FG
API_AVAILABLE(macos(26.0))
static id<MTLFXFrameInterpolator> mfx_get_frame_interpolator(
    MTLPixelFormat color_fmt, MTLPixelFormat depth_fmt, MTLPixelFormat motion_fmt,
    MTLPixelFormat ui_fmt, MTLPixelFormat output_fmt,
    NSUInteger in_w, NSUInteger in_h, NSUInteger out_w, NSUInteger out_h)
{
    if (!mfx_fg_ok || !in_w || !in_h || !out_w || !out_h) return nil;
    int victim = 0;
    u64 oldest = ~0ull;
    for (int i = 0; i < MFX_FG_CACHE_CAP; i++) {
        struct mfx_fg_entry *e = &mfx_fg_cache[i];
        if (e->used && e->color_fmt == (u64)color_fmt && e->depth_fmt == (u64)depth_fmt
            && e->motion_fmt == (u64)motion_fmt && e->ui_fmt == (u64)ui_fmt
            && e->output_fmt == (u64)output_fmt
            && e->in_w == (u64)in_w && e->in_h == (u64)in_h
            && e->out_w == (u64)out_w && e->out_h == (u64)out_h) {
            e->last_use = ++mfx_fg_use_clock;
            return e->failed ? nil : (id<MTLFXFrameInterpolator>)e->interp;
        }
        if (!e->used) { victim = i; oldest = 0; }
        else if (e->last_use < oldest) { oldest = e->last_use; victim = i; }
    }
    MTLFXFrameInterpolatorDescriptor *d = [MTLFXFrameInterpolatorDescriptor new];
    d.colorTextureFormat = color_fmt;
    d.outputTextureFormat = output_fmt;
    d.depthTextureFormat = depth_fmt;
    d.motionTextureFormat = motion_fmt;
    if (ui_fmt != MTLPixelFormatInvalid) d.uiTextureFormat = ui_fmt;
    d.inputWidth = in_w;
    d.inputHeight = in_h;
    d.outputWidth = out_w;
    d.outputHeight = out_h;
    id<MTLFXFrameInterpolator> fg = [d newFrameInterpolatorWithDevice:device];
    struct mfx_fg_entry *slot = &mfx_fg_cache[victim];
    slot->used = 1;
    slot->failed = (fg == nil) ? 1 : 0;
    slot->color_fmt = (u64)color_fmt;
    slot->depth_fmt = (u64)depth_fmt;
    slot->motion_fmt = (u64)motion_fmt;
    slot->ui_fmt = (u64)ui_fmt;
    slot->output_fmt = (u64)output_fmt;
    slot->in_w = (u64)in_w;
    slot->in_h = (u64)in_h;
    slot->out_w = (u64)out_w;
    slot->out_h = (u64)out_h;
    slot->last_use = ++mfx_fg_use_clock;
    slot->interp = fg;
    if (!fg) {
        static _Atomic u64 fg_fail;
        if (atomic_fetch_add(&fg_fail, 1) < 4)
            fprintf(stderr, "winmac_metal: MTLFXFrameInterpolator creation failed (%lux%lu c=%lu d=%lu mv=%lu ui=%lu -> %lux%lu o=%lu)\n",
                    (unsigned long)in_w, (unsigned long)in_h, (unsigned long)color_fmt,
                    (unsigned long)depth_fmt, (unsigned long)motion_fmt, (unsigned long)ui_fmt,
                    (unsigned long)out_w, (unsigned long)out_h, (unsigned long)output_fmt);
        return nil;
    }
    return fg;
}
#endif

// 18: the layer's own panels and what its settings menu changes while the title runs (crates/winmac-gpu/src/overlay.rs
// and live.rs; on the D3D12 path panels are copied into the back buffer instead). A panel is a picture the PE side drew on
// the processor, BGRA8, as large in the drawable's pixels as it is; each place has one, drawn last over every picture
// presented, the made frames too. Called on the presenting thread, ahead of the present.
//   op 0: the picture of place `slot` (`width` x `height`, rows `pitch` bytes apart at `pixels`), put at `place` (0 the
//         middle, 1 the top left corner, 2 the middle of the top), `inset` pixels in from the edges there.
//   op 1: place `slot` shows nothing.
//   op 2: option `slot` becomes `value`; `value` returns what it is now and `ok` whether this Mac has it.
//         0: MetalFX frame interpolation (0 off, 1 on, 2 as WINMAC_METALFX_FG says);
//         1: the frame-rate counter (0 off, 1 on, 2 as WINMAC_METAL_FPS_OVERLAY says);
//         2: the present filter (0 nearest, 1 linear, 2 MetalFX spatial, 3 as WINMAC_METAL_PRESENT_FILTER says);
//         3: frame interpolation's mended motion vectors and real camera (0 off, 1 on, 2 as WINMAC_METALFX_FG_CLEAN says).
#define PANELS 3
static os_unfair_lock panel_lock = OS_UNFAIR_LOCK_INIT;
static id<MTLTexture> panel_tex[PANELS];
static u64 panel_place[PANELS], panel_inset[PANELS];
static int panels_shown;
// WINMAC_METAL_RT_VIEW: the map the structure view traces (K_RT_VIEW), drawn in the top left corner; nil until a view ran.
static id<MTLTexture> rt_view_tex;
struct panel_args { u64 op, slot, width, height, pitch, pixels, place, inset, value, ok; };
static NTSTATUS panel(void *p)
{
    struct panel_args *a = p;
    a->ok = 0;
    @autoreleasepool {
        if (a->op == 0 && a->slot < PANELS && device && a->width && a->height && a->pixels && a->pitch >= a->width * 4) {
            MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatBGRA8Unorm
                                                                                         width:a->width height:a->height mipmapped:NO];
            d.usage = MTLTextureUsageShaderRead;
            d.storageMode = MTLStorageModeShared;
            // A new texture for a changed picture: a present still on its way keeps the one before.
            id<MTLTexture> t = [device newTextureWithDescriptor:d];
            if (!t) return 0;
            [t replaceRegion:MTLRegionMake2D(0, 0, a->width, a->height) mipmapLevel:0
                   withBytes:(const void *)(uintptr_t)a->pixels bytesPerRow:a->pitch];
            make_resident(t);
            id<MTLTexture> old_panel = nil;
            os_unfair_lock_lock(&panel_lock);
            old_panel = panel_tex[a->slot];
            if (!old_panel) panels_shown++;
            panel_tex[a->slot] = t;
            panel_place[a->slot] = a->place;
            panel_inset[a->slot] = a->inset;
            os_unfair_lock_unlock(&panel_lock);
            if (old_panel) defer_unresident(old_panel);
            a->ok = 1;
        } else if (a->op == 1 && a->slot < PANELS) {
            id<MTLTexture> old_panel = nil;
            os_unfair_lock_lock(&panel_lock);
            old_panel = panel_tex[a->slot];
            if (old_panel) panels_shown--;
            panel_tex[a->slot] = nil;
            os_unfair_lock_unlock(&panel_lock);
            if (old_panel) defer_unresident(old_panel);
            a->ok = 1;
        } else if (a->op == 2 && a->slot == 0) {
            mfx_fg_init();
            int want = a->value == 2 ? mfx_fg_env : a->value != 0;
            pthread_mutex_lock(&submit_lock);
            int was = mfx_fg_enabled;
            mfx_fg_enabled = want && mfx_fg_ok;
            if (was != mfx_fg_enabled) {
                // A history starts over; turned off, the snapshots of the frame in hand are not used.
                atomic_store_explicit(&fg_snap_valid, 0, memory_order_release);
                atomic_store_explicit(&fg_prev_ready, 0, memory_order_release);
                fg_need_reset = 1;
                fg_drop_projection();
                if (!mfx_fg_enabled) {
                    mtl4_fg_project_release();
                    fg_project_release();
                }
                fprintf(stderr, "winmac_metal: MetalFX frame interpolation %s (the settings)\n", mfx_fg_enabled ? "on" : "off");
            }
            pthread_mutex_unlock(&submit_lock);
            a->value = mfx_fg_enabled;
            a->ok = mfx_fg_ok;
        } else if (a->op == 2 && a->slot == 1) {
            fps_overlay_on = a->value == 2 ? fps_overlay_env() : a->value != 0;
            a->value = fps_overlay_on;
            a->ok = 1;
        } else if (a->op == 2 && a->slot == 2) {
            present_filter_mode = a->value >= 3 ? present_filter_env() : (int)a->value;
            a->value = present_filter_mode;
            a->ok = 1;
        } else if (a->op == 2 && a->slot == 3) {
            fg_clean_on = a->value >= 2 ? fg_clean_env() : a->value != 0;
            a->value = fg_clean_on;
            a->ok = 1;
        }
    }
    return 0;
}

// Draw panels over the picture using the counter's vertex program to position them.
static void draw_panels(id<MTLRenderCommandEncoder> encoder, MTLViewport viewport)
{
    if (!panel_pipeline) return;
    id<MTLTexture> snap[PANELS];
    u64 pplace[PANELS], pinset[PANELS];
    int shown = 0;
    os_unfair_lock_lock(&panel_lock);
    shown = panels_shown;
    if (shown) {
        for (int i = 0; i < PANELS; i++) {
            snap[i] = panel_tex[i];
            pplace[i] = panel_place[i];
            pinset[i] = panel_inset[i];
        }
    }
    os_unfair_lock_unlock(&panel_lock);
    if (!shown && !rt_view_tex) return;
    for (int i = 0; i <= PANELS; i++) {
        // After the panels, the structure view's map: top left, 16 pixels in.
        id<MTLTexture> t = i < PANELS ? (shown ? snap[i] : nil) : rt_view_tex;
        if (!t) continue;
        float tw = (float)viewport.width, th = (float)viewport.height, w = (float)t.width, h = (float)t.height;
        float inset = i < PANELS ? (float)pinset[i] : 16.0f;
        struct fps_hud_uniform u;
        memset(&u, 0, sizeof u);
        u64 place = i < PANELS ? pplace[i] : 1;
        u.rect[0] = place == 1 ? inset : floorf((tw - w) * 0.5f);
        u.rect[1] = place == 0 ? floorf((th - h) * 0.5f) : inset;
        u.rect[2] = w;
        u.rect[3] = h;
        u.inv_target[0] = tw > 0.0f ? 1.0f / tw : 0.0f;
        u.inv_target[1] = th > 0.0f ? 1.0f / th : 0.0f;
        [encoder setRenderPipelineState:panel_pipeline];
        [encoder setVertexBytes:&u length:sizeof u atIndex:0];
        [encoder setFragmentTexture:t atIndex:0];
        [encoder drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:6];
    }
}

// The frame-rate overlay of the last real frame, for the interpolated one.
static struct fps_hud_uniform fg_hud_last;
static int fg_hud_saved;

// mac: WINMAC_METAL_FRAME_LEVELS=1, a measure: each presented frame's picture (the title's plane, without the
// counter or panels) is drawn at 320x180 and read back; its mean grey level (0 to 255, x10) and its count of pixels
// at 250 or over (a lamp's bloom) go to the log, 60 frames a line:
//   winmac_metal: frame levels t=<unix s of the line> n=60 m=<mean,...> w=<white,...>
// so flashing can be counted from the game's own frames whatever is in front of the window. With
// WINMAC_METAL_FRAME_SHOTS=<folder> every 250th of those small pictures is also written there (levels-<n>.ppm).
enum { LV_W = 320, LV_H = 180, LV_RING = 4, LV_LINE = 60 };
static id<MTLTexture> lv_tex[LV_RING];
static id<MTLBuffer> lv_buf[LV_RING];
static u64 lv_next;
static os_unfair_lock lv_lock = OS_UNFAIR_LOCK_INIT;
static unsigned lv_mean[LV_LINE], lv_white[LV_LINE];
static u64 lv_done;

// mac: WINMAC_METAL_FRAME_SHOTS_AT=<unix s>:<seconds>[,...] (with WINMAC_METAL_FRAME_SHOTS): every small picture
// presented inside one of those windows is written too, so local flicker (shadows, light edges) can be counted from
// The title's own frames whatever window is in front. Up to 8 windows.
static int lv_shot_window(long now)
{
    static long from[8], len[8];
    static int count = -1;
    if (count < 0) {
        count = 0;
        const char *e = getenv("WINMAC_METAL_FRAME_SHOTS_AT");
        while (e && *e && count < 8) {
            char *end;
            long t = strtol(e, &end, 10);
            if (end == e || *end != ':') break;
            long s = strtol(end + 1, &end, 10);
            from[count] = t; len[count] = s; count++;
            if (*end != ',') break;
            e = end + 1;
        }
    }
    for (int i = 0; i < count; i++)
        if (now >= from[i] && now < from[i] + len[i]) return 1;
    return 0;
}

static int frame_levels_on(void)
{
    static int on = -1;
    if (on < 0) { const char *e = getenv("WINMAC_METAL_FRAME_LEVELS"); on = e && e[0] ? atoi(e) : 0; if (on < 0) on = 0; }
    return on;
}

// WINMAC_METAL_FRAME_LEVELS=2: also, per frame, the draws of each render pipeline and the dispatches of each compute
// pipeline (by the handle the layer logs as "metal: render/compute pipeline made"), counted as encoded under the submit
// lock; every 60 frames, one line for each pipeline whose count on even frames and on odd frames differs (by 2 or more
// and a fifth of the larger):
//   winmac_metal: frame pipes from=<frame> <handle>=<count,...>
// on the frame numbering of the level lines (from=), so a pass that runs on one frame of two shows against the bloom.
// Blits are counted too, by their destination with a tag in the low bits: 1 buffer copy, 2 fill, 3 upload (to the
// texture), 4 texture copy (to the texture), 5 download (from the texture), 6 UAV clear.
enum { FP_SLOTS = 8192 };
static struct { u64 h; uint16_t c[LV_LINE]; } fp[FP_SLOTS];
static unsigned fp_col;
static u64 fp_rp;
static void fp_count(u64 h)
{
    if (!h) return;
    unsigned at = (unsigned)((h >> 4) * 0x9E3779B1u) & (FP_SLOTS - 1);
    for (int j = 0; j < FP_SLOTS; j++, at = (at + 1) & (FP_SLOTS - 1)) {
        if (fp[at].h == h) { if (fp[at].c[fp_col] < 65535) fp[at].c[fp_col]++; return; }
        if (!fp[at].h) { fp[at].h = h; fp[at].c[fp_col] = 1; return; }
    }
}
// Each render pipeline's instances (or a mesh draw's threadgroups) are summed too, under the handle with 7 in its low bits
// (capped at 65535 a frame); indirect draws add nothing there (their counts are on the GPU).
static void fp_add(u64 h, u64 n)
{
    if (!h || !n) return;
    h |= 7;
    unsigned at = (unsigned)((h >> 4) * 0x9E3779B1u) & (FP_SLOTS - 1);
    for (int j = 0; j < FP_SLOTS; j++, at = (at + 1) & (FP_SLOTS - 1)) {
        if (fp[at].h == h || !fp[at].h) {
            fp[at].h = h;
            u64 v = fp[at].c[fp_col] + n;
            fp[at].c[fp_col] = v > 65535 ? 65535 : (uint16_t)v;
            return;
        }
    }
}
#define FP_COUNT(h) do { if (frame_levels_on() == 2) fp_count(h); } while (0)
#define FP_ADD(h, n) do { if (frame_levels_on() == 2) fp_add(h, n); } while (0)
// At a present, under the submit lock: the work counted since the last is frame `seq`'s.
static void fp_frame(u64 seq)
{
    if (++fp_col < LV_LINE) return;
    char line[LV_LINE * 6 + 96];
    for (int i = 0; i < FP_SLOTS; i++) {
        if (!fp[i].h) continue;
        // Only a pipeline whose even frames and odd frames differ: by 2 or more and a fifth of the larger.
        u64 even = 0, odd = 0;
        for (int j = 0; j < LV_LINE; j++) { if (j & 1) odd += fp[i].c[j]; else even += fp[i].c[j]; }
        u64 big = even > odd ? even : odd, diff = even > odd ? even - odd : odd - even;
        if (diff >= 2 && diff * 5 >= big) {
            int k = snprintf(line, sizeof line, "winmac_metal: frame pipes from=%llu %#llx=", (unsigned long long)(seq + 1 - LV_LINE), (unsigned long long)fp[i].h);
            for (int j = 0; j < LV_LINE; j++) k += snprintf(line + k, sizeof line - k, j ? ",%u" : "%u", fp[i].c[j]);
            fprintf(stderr, "%s\n", line);
        }
    }
    memset(fp, 0, sizeof fp);
    fp_col = 0;
}

// mac: WINMAC_METAL_CAPTURE=<folder> (with WINMAC_METAL_FRAME_LEVELS, and MTL_CAPTURE_ENABLED=1 in the environment):
// once, when the frame levels see the lamps' bloom alternating (eight frames in a row, every other one with under half
// the near-white pixels of the frames beside it), the next two frames are captured as a GPU trace
// (<folder>/burst-<frame>.gputrace) for Xcode: one lit frame and one dark one, every pass of both.
static _Atomic int cap_state; // 0 waiting, 1 wanted, 2 capturing, 3 done
static u64 cap_from;
static unsigned cap_w[8];
static void cap_note(u64 seq, unsigned white)
{
    static const char *dir = (const char *)1;
    if (dir == (const char *)1) dir = getenv("WINMAC_METAL_CAPTURE");
    if (!dir || dir[0] != '/' || atomic_load(&cap_state) != 0) return;
    cap_w[seq % 8] = white;
    if (seq < 8) return;
    unsigned lo[2] = {~0u, ~0u}, hi[2] = {0, 0};
    for (int i = 0; i < 8; i++) {
        unsigned w = cap_w[(seq - i) % 8];
        if (w < lo[i & 1]) lo[i & 1] = w;
        if (w > hi[i & 1]) hi[i & 1] = w;
    }
    int alt = (lo[0] >= 20 && 2 * hi[1] < lo[0]) || (lo[1] >= 20 && 2 * hi[0] < lo[1]);
    if (alt) { int z = 0; atomic_compare_exchange_strong(&cap_state, &z, 1); }
}
// At the end of a present (frame `seq` presented): starts the capture when wanted, stops it two frames later.
static void cap_present(u64 seq)
{
    int st = atomic_load(&cap_state);
    if (st == 1) {
        const char *dir = getenv("WINMAC_METAL_CAPTURE");
        MTLCaptureManager *m = [MTLCaptureManager sharedCaptureManager];
        if (![m supportsDestination:MTLCaptureDestinationGPUTraceDocument]) {
            fprintf(stderr, "winmac_metal: WINMAC_METAL_CAPTURE: no GPU trace capture here (MTL_CAPTURE_ENABLED=1 unset?)\n");
            atomic_store(&cap_state, 3);
            return;
        }
        MTLCaptureDescriptor *d = [MTLCaptureDescriptor new];
        d.captureObject = device;
        d.destination = MTLCaptureDestinationGPUTraceDocument;
        d.outputURL = [NSURL fileURLWithPath:[NSString stringWithFormat:@"%s/burst-%llu.gputrace", dir, (unsigned long long)seq + 1]];
        NSError *e = nil;
        if ([m startCaptureWithDescriptor:d error:&e]) {
            cap_from = seq;
            atomic_store(&cap_state, 2);
            fprintf(stderr, "winmac_metal: WINMAC_METAL_CAPTURE: the lamps alternate; frames %llu and %llu are captured to %s\n",
                    (unsigned long long)seq + 1, (unsigned long long)seq + 2, d.outputURL.path.UTF8String);
        } else {
            fprintf(stderr, "winmac_metal: WINMAC_METAL_CAPTURE: the capture did not start: %s\n", e.localizedDescription.UTF8String ?: "?");
            atomic_store(&cap_state, 3);
        }
    } else if (st == 2 && seq >= cap_from + 2) {
        [[MTLCaptureManager sharedCaptureManager] stopCapture];
        atomic_store(&cap_state, 3);
        fprintf(stderr, "winmac_metal: WINMAC_METAL_CAPTURE: the capture ended after frame %llu\n", (unsigned long long)seq);
    }
}

static void frame_levels(id<MTLCommandBuffer> commands, id<MTLTexture> plane)
{
    id<MTLRenderPipelineState> pipe = present_linear_pipeline ?: present_pipeline;
    if (!pipe || !plane) return;
    u64 seq = lv_next++;
    unsigned slot = (unsigned)(seq % LV_RING);
    if (frame_levels_on() == 2) fp_frame(seq);
    if (!lv_tex[slot]) {
        MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatBGRA8Unorm
                                                                                     width:LV_W height:LV_H mipmapped:NO];
        d.usage = MTLTextureUsageRenderTarget;
        d.storageMode = MTLStorageModePrivate;
        d.hazardTrackingMode = MTLHazardTrackingModeTracked;
        lv_tex[slot] = [device newTextureWithDescriptor:d];
        lv_buf[slot] = [device newBufferWithLength:LV_W * LV_H * 4 options:MTLResourceStorageModeShared | MTLResourceHazardTrackingModeTracked];
        if (!lv_tex[slot] || !lv_buf[slot]) return;
    }
    id<MTLTexture> small = lv_tex[slot];
    id<MTLBuffer> out = lv_buf[slot];
    MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
    pass.colorAttachments[0].texture = small;
    pass.colorAttachments[0].loadAction = MTLLoadActionDontCare;
    pass.colorAttachments[0].storeAction = MTLStoreActionStore;
    id<MTLRenderCommandEncoder> enc = [commands renderCommandEncoderWithDescriptor:pass];
    [enc waitForFence:fence beforeStages:MTLRenderStageFragment];
    [enc setRenderPipelineState:pipe];
    [enc setFragmentTexture:plane atIndex:0];
    [enc drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
    [enc updateFence:fence afterStages:MTLRenderStageFragment];
    [enc endEncoding];
    id<MTLBlitCommandEncoder> blit = [commands blitCommandEncoder];
    [blit copyFromTexture:small sourceSlice:0 sourceLevel:0 sourceOrigin:MTLOriginMake(0, 0, 0)
               sourceSize:MTLSizeMake(LV_W, LV_H, 1) toBuffer:out destinationOffset:0
      destinationBytesPerRow:LV_W * 4 destinationBytesPerImage:LV_W * LV_H * 4];
    [blit endEncoding];
    [commands addCompletedHandler:^(id<MTLCommandBuffer> done) {
        if (done.status != MTLCommandBufferStatusCompleted) return;
        const uint8_t *px = out.contents;
        u64 sum = 0;
        unsigned white = 0;
        for (int i = 0; i < LV_W * LV_H; i++) {
            const uint8_t *p = px + i * 4; // B, G, R, A
            unsigned y = (77u * p[2] + 150u * p[1] + 29u * p[0]) >> 8;
            sum += y;
            white += y >= 250;
        }
        os_unfair_lock_lock(&lv_lock);
        cap_note(seq, white);
        u64 n = seq;
        lv_done++;
        const char *dir = getenv("WINMAC_METAL_FRAME_SHOTS");
        if (dir && dir[0] == '/' && (n % 250 == 0 || lv_shot_window(time(NULL)))) {
            char path[1024];
            snprintf(path, sizeof path, "%s/levels-%llu.ppm", dir, (unsigned long long)n);
            FILE *f = fopen(path, "wb");
            if (f) {
                fprintf(f, "P6 %d %d 255\n", LV_W, LV_H);
                for (int i = 0; i < LV_W * LV_H; i++) { uint8_t rgb[3] = {px[i * 4 + 2], px[i * 4 + 1], px[i * 4]}; fwrite(rgb, 1, 3, f); }
                fclose(f);
            }
        }
        lv_mean[seq % LV_LINE] = (unsigned)(sum * 10 / (LV_W * LV_H));
        lv_white[seq % LV_LINE] = white;
        if (seq % LV_LINE == LV_LINE - 1) {
            char line[LV_LINE * 24 + 128];
            int k = snprintf(line, sizeof line, "winmac_metal: frame levels t=%ld n=%d from=%llu m=", (long)time(NULL), LV_LINE,
                             (unsigned long long)(seq + 1 - LV_LINE));
            for (int i = 0; i < LV_LINE; i++) k += snprintf(line + k, sizeof line - k, i ? ",%u" : "%u", lv_mean[i]);
            k += snprintf(line + k, sizeof line - k, " w=");
            for (int i = 0; i < LV_LINE; i++) k += snprintf(line + k, sizeof line - k, i ? ",%u" : "%u", lv_white[i]);
            fprintf(stderr, "%s\n", line);
        }
        os_unfair_lock_unlock(&lv_lock);
    }];
}

// Set 0 to restore the original stretch-to-fill presentation.
static BOOL picture_fit_enabled(void)
{
    const char *value = getenv("WINMAC_METAL_ASPECT_16_9");
    return !value || strcmp(value, "0") != 0;
}

// Fit the picture to the drawable keeping its own shape, so this also works in Wine's borderless fullscreen. The
// shape is the presented texture's (`pw` x `ph`): a 16:10 or ultrawide output (WINMAC_OUTPUT=1920x1200) fills a
// screen of its shape instead of being squeezed into 16:9. 0 for either: 16:9.
static MTLViewport picture_viewport(NSUInteger width, NSUInteger height, BOOL fit, NSUInteger pw, NSUInteger ph)
{
    if (!pw || !ph) { pw = 16; ph = 9; }
    double w = width, h = height;
    if (fit && (double)width * ph > (double)height * pw) w = fmax(1, floor(h * pw / ph));
    if (fit && (double)width * ph < (double)height * pw) h = fmax(1, floor(w * ph / pw));
    return (MTLViewport){ floor((width - w) / 2), floor((height - h) / 2), w, h, 0, 1 };
}

static void set_picture_viewport(id<MTLRenderCommandEncoder> encoder, MTLViewport viewport)
{
    [encoder setViewport:viewport];
    // The fullscreen triangle extends outside its viewport before clipping.
    [encoder setScissorRect:(MTLScissorRect){ viewport.originX, viewport.originY, viewport.width, viewport.height }];
}

#include "frame-capture.h"
#include "compute-capture.h"

static u64 capture_frame_number(const char *name)
{
    const char *value = getenv(name);
    if (!value || !*value || value[strspn(value, "0123456789")]) return 0;
    u64 parsed = strtoull(value, NULL, 10);
    return parsed <= UINT32_MAX ? parsed : 0;
}

static BOOL replay_request(unsigned long long frame)
{
    static unsigned long long wanted;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        wanted = capture_frame_number("WINMAC_FRAME_AT");
    });
    return wanted && frame == wanted;
}

static _Atomic u64 motion_window;

static u64 motion_request(id<MTLTexture> depthTexture, id<MTLTexture> motionTexture)
{
    static dispatch_once_t once;
    static u64 wanted;
    static BOOL taken;
    dispatch_once(&once, ^{ wanted = capture_frame_number("WINMAC_COMPUTE_AT"); });
    if (!wanted || taken || atomic_load(&motion_window) != wanted) return 0;
    MTLPixelFormat depth = depthTexture.pixelFormat, motion = motionTexture.pixelFormat;
    if (depth != MTLPixelFormatR32Float && depth != MTLPixelFormatDepth32Float &&
        depth != MTLPixelFormatDepth32Float_Stencil8) return 0;
    if (motion != MTLPixelFormatRG16Float && motion != MTLPixelFormatRG32Float &&
        motion != MTLPixelFormatRGBA16Float) return 0;
    taken = YES;
    return wanted;
}

// Discord Rich Presence over Discord's local IPC Unix socket (ported from BareMetalVI).
// Off by default; set WINMAC_DISCORD_RPC=1 to enable.
// Override application ID with WINMAC_DISCORD_CLIENT_ID if desired.
static const char *DISCORD_DEFAULT_CLIENT_ID = "1582337420421111902";
static _Atomic int discord_rpc_running = 0;
static _Atomic int discord_rpc_stop_flag = 0;
static pthread_t discord_rpc_tid;

static int discord_write_all(int fd, const void *buf, size_t len)
{
    const uint8_t *p = (const uint8_t *)buf;
    while (len > 0) {
        ssize_t n = send(fd, p, len, 0);
        if (n <= 0) {
            if (n < 0 && errno == EINTR) continue;
            return -1;
        }
        p += (size_t)n;
        len -= (size_t)n;
    }
    return 0;
}

static int discord_read_exact(int fd, void *buf, size_t len)
{
    uint8_t *p = (uint8_t *)buf;
    while (len > 0) {
        ssize_t n = recv(fd, p, len, 0);
        if (n <= 0) {
            if (n < 0 && errno == EINTR) continue;
            return -1;
        }
        p += (size_t)n;
        len -= (size_t)n;
    }
    return 0;
}

static int discord_write_frame(int fd, uint32_t opcode, const char *payload, size_t len)
{
    uint8_t hdr[8];
    hdr[0] = (uint8_t)(opcode & 0xffu);
    hdr[1] = (uint8_t)((opcode >> 8) & 0xffu);
    hdr[2] = (uint8_t)((opcode >> 16) & 0xffu);
    hdr[3] = (uint8_t)((opcode >> 24) & 0xffu);
    uint32_t l32 = (uint32_t)len;
    hdr[4] = (uint8_t)(l32 & 0xffu);
    hdr[5] = (uint8_t)((l32 >> 8) & 0xffu);
    hdr[6] = (uint8_t)((l32 >> 16) & 0xffu);
    hdr[7] = (uint8_t)((l32 >> 24) & 0xffu);
    if (discord_write_all(fd, hdr, sizeof(hdr)) < 0) return -1;
    if (len > 0 && discord_write_all(fd, payload, len) < 0) return -1;
    return 0;
}

static int discord_read_frame(int fd, uint32_t *op_out, char *buf, size_t cap, size_t *len_out)
{
    uint8_t hdr[8];
    if (discord_read_exact(fd, hdr, sizeof(hdr)) < 0) return -1;
    uint32_t op = (uint32_t)hdr[0] | ((uint32_t)hdr[1] << 8) | ((uint32_t)hdr[2] << 16) | ((uint32_t)hdr[3] << 24);
    uint32_t len = (uint32_t)hdr[4] | ((uint32_t)hdr[5] << 8) | ((uint32_t)hdr[6] << 16) | ((uint32_t)hdr[7] << 24);
    if (len > 1024u * 1024u) return -1;
    size_t keep = len < cap ? len : cap;
    if (keep > 0 && discord_read_exact(fd, buf, keep) < 0) return -1;
    size_t rem = len - keep;
    uint8_t drain[256];
    while (rem > 0) {
        size_t chunk = rem < sizeof(drain) ? rem : sizeof(drain);
        if (discord_read_exact(fd, drain, chunk) < 0) return -1;
        rem -= chunk;
    }
    if (op_out) *op_out = op;
    if (len_out) *len_out = keep;
    return 0;
}

static void discord_escape_json(const char *src, char *dst, size_t cap)
{
    size_t o = 0;
    for (const char *p = src; p && *p && o + 2 < cap; p++) {
        unsigned char c = (unsigned char)*p;
        if (c == '"' || c == '\\') { dst[o++] = '\\'; dst[o++] = (char)c; }
        else if (c == '\n') { dst[o++] = '\\'; dst[o++] = 'n'; }
        else if (c == '\r') { dst[o++] = '\\'; dst[o++] = 'r'; }
        else if (c == '\t') { dst[o++] = '\\'; dst[o++] = 't'; }
        else if (c < 0x20) { dst[o++] = ' '; }
        else { dst[o++] = (char)c; }
    }
    if (cap > 0) dst[o] = '\0';
}

static int discord_connect_socket(const char *path)
{
    int fd = socket(AF_UNIX, SOCK_STREAM, 0);
    if (fd < 0) return -1;
    struct timeval tv;
    tv.tv_sec = 2;
    tv.tv_usec = 0;
    setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof(tv));
    setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &tv, sizeof(tv));
    int nosig = 1;
    setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &nosig, sizeof(nosig));
    struct sockaddr_un addr;
    memset(&addr, 0, sizeof(addr));
    addr.sun_family = AF_UNIX;
    if (strlen(path) >= sizeof(addr.sun_path)) { close(fd); return -1; }
    strncpy(addr.sun_path, path, sizeof(addr.sun_path) - 1);
    if (connect(fd, (struct sockaddr *)&addr, sizeof(addr)) < 0) {
        close(fd);
        return -1;
    }
    return fd;
}

static int discord_connect_and_handshake(const char *client_id)
{
    char darwin_tmp[PATH_MAX] = {0};
    confstr(_CS_DARWIN_USER_TEMP_DIR, darwin_tmp, sizeof(darwin_tmp));
    const char *dirs[5] = {
        getenv("XDG_RUNTIME_DIR"),
        getenv("TMPDIR"),
        darwin_tmp[0] ? darwin_tmp : NULL,
        "/tmp",
        NULL
    };
    char cid_esc[128], hello[256], resp[1024];
    discord_escape_json(client_id, cid_esc, sizeof(cid_esc));
    int hlen = snprintf(hello, sizeof(hello), "{\"v\":1,\"client_id\":\"%s\"}", cid_esc);
    if (hlen <= 0) return -1;

    for (int d = 0; d < 4; d++) {
        if (!dirs[d] || !dirs[d][0]) continue;
        size_t dlen = strlen(dirs[d]);
        const char *sep = (dlen > 0 && dirs[d][dlen - 1] == '/') ? "" : "/";
        for (int i = 0; i < 10 && !atomic_load(&discord_rpc_stop_flag); i++) {
            char path[PATH_MAX];
            snprintf(path, sizeof(path), "%s%sdiscord-ipc-%d", dirs[d], sep, i);
            int fd = discord_connect_socket(path);
            if (fd < 0) continue;
            uint32_t op = 0;
            size_t rlen = 0;
            if (discord_write_frame(fd, 0, hello, (size_t)hlen) == 0 &&
                discord_read_frame(fd, &op, resp, sizeof(resp), &rlen) == 0 && op == 1) {
                return fd;
            }
            close(fd);
        }
    }
    return -1;
}

// Menus and loading screens usually stop submitting temporal scene frames.
static _Atomic uint64_t discord_scene_ns;
static int discord_playing(void)
{
    uint64_t last = atomic_load(&discord_scene_ns);
    return last && now_ns() - last < 3000000000ULL;
}

static void *discord_rpc_loop(void *arg)
{
    (void)arg;
    const char *env_cid = getenv("WINMAC_DISCORD_CLIENT_ID");
    const char *client_id = (env_cid && env_cid[0]) ? env_cid : DISCORD_DEFAULT_CLIENT_ID;
    long long start_epoch = (long long)time(NULL);
    unsigned int pid = (unsigned int)getpid();
    uint64_t nonce = 1;
    int fd = -1;

    while (!atomic_load(&discord_rpc_stop_flag)) {
        if (fd < 0) {
            fd = discord_connect_and_handshake(client_id);
            if (fd >= 0) {
                fprintf(stderr, "winmac_metal: Discord RPC connected (client_id=%s)\n", client_id);
            }
        }
        int playing = discord_playing();
        if (fd >= 0) {
            char payload[768], resp[1024];
            int plen = snprintf(payload, sizeof(payload),
                "{\"cmd\":\"SET_ACTIVITY\",\"args\":{\"pid\":%u,\"activity\":{\"details\":\"WinMac - %s\",\"timestamps\":{\"start\":%lld}}},\"nonce\":\"%llu\"}",
                pid, playing ? "Playing" : "Menus", start_epoch, (unsigned long long)nonce++);
            uint32_t op = 0;
            size_t rlen = 0;
            int ok = (plen > 0 && discord_write_frame(fd, 1, payload, (size_t)plen) == 0 &&
                      discord_read_frame(fd, &op, resp, sizeof(resp), &rlen) == 0);
            if (ok && op == 3) {
                ok = (discord_write_frame(fd, 4, resp, rlen) == 0);
            } else if (ok && op == 2) {
                ok = 0;
            }
            if (!ok) {
                close(fd);
                fd = -1;
            }
        }
        for (int i = 0; i < 60 && !atomic_load(&discord_rpc_stop_flag); i++) {
            usleep(250000);
            if (fd >= 0 && playing != discord_playing()) break;
        }
    }

    if (fd >= 0) {
        char clear[256];
        int clen = snprintf(clear, sizeof(clear),
            "{\"cmd\":\"SET_ACTIVITY\",\"args\":{\"pid\":%u,\"activity\":null},\"nonce\":\"%llu\"}",
            pid, (unsigned long long)nonce++);
        if (clen > 0) discord_write_frame(fd, 1, clear, (size_t)clen);
        discord_write_frame(fd, 2, "{}", 2);
        close(fd);
    }
    return NULL;
}

static void discord_rpc_stop(void)
{
    if (!atomic_exchange(&discord_rpc_running, 0)) return;
    atomic_store(&discord_rpc_stop_flag, 1);
    pthread_join(discord_rpc_tid, NULL);
}

static void discord_rpc_start(void)
{
    const char *v = getenv("WINMAC_DISCORD_RPC");
    if (!v || strcmp(v, "1") != 0) return;
    if (atomic_exchange(&discord_rpc_running, 1)) return;
    atomic_store(&discord_rpc_stop_flag, 0);
    if (pthread_create(&discord_rpc_tid, NULL, discord_rpc_loop, NULL) != 0) {
        atomic_store(&discord_rpc_running, 0);
        return;
    }
    atexit(discord_rpc_stop);
}


// `pipes_left` and `pipes_done`: the PE side's pipeline queue, for the counter's pipeline rows.
struct present_args { u64 frame, refit, texture, overlay, ok, width, height, cpu_ns, waited_ns, pipes_left, pipes_done, pq; };
static BOOL fg_drawable_fallback(void)
{
    static dispatch_once_t once;
    static BOOL enabled;
    dispatch_once(&once, ^{
        const char *value = getenv("WINMAC_METALFX_FG_FALLBACK");
        enabled = value && !strcmp(value, "1");
    });
    return enabled;
}

static void mfx_prewarm(void);
static NTSTATUS present(void *p)
{
    if (tl_on()) { os_unfair_lock_lock(&tl_lock); double nowt = tl_now();
        if (tl_phead && nowt - tl_pres[(tl_phead - 1) % 32] > 0.045 && nowt - tl_slow_at > 6.0 && nowt - tl_last_dump > 2.0) { tl_slow = 1; tl_slow_at = nowt; }
        tl_pres[tl_phead++ % 32] = nowt; os_unfair_lock_unlock(&tl_lock); }
    struct present_args *a = p;
    atomic_store(&motion_window, a->frame + 1);
    atomic_store_explicit(&hud_pipes_left, a->pipes_left, memory_order_relaxed);
    atomic_store_explicit(&hud_pipes_done, a->pipes_done, memory_order_relaxed);
    @autoreleasepool {
        if (!layer) return 0;
        static dispatch_once_t prewarm_once;
        dispatch_once(&prewarm_once, ^{ discord_rpc_start(); mfx_prewarm(); });
        u64 start = now_ns();
        if (a->refit) fit_layer();
        u64 asked = now_ns();
        mfx_fg_init();
        int want_fg = (mfx_fg_enabled && mfx_fg_ok && a->texture
                       && (atomic_load_explicit(&fg_snap_valid, memory_order_acquire)
                           || atomic_load_explicit(&fg_pass_ready, memory_order_acquire))
                       && atomic_load_explicit(&fg_prev_ready, memory_order_acquire));
        u64 before_fg = pace_on() ? now_ns() : 0;
        id<CAMetalDrawable> drawable_interp = want_fg ? [layer nextDrawable] : nil;
        u64 before_real = before_fg && want_fg ? now_ns() : before_fg;
        id<CAMetalDrawable> drawable = [layer nextDrawable];
        a->waited_ns = now_ns() - asked;
        u64 real_ns = asked + a->waited_ns - before_real;
        if (!drawable && drawable_interp && fg_drawable_fallback()) {
            drawable = drawable_interp;
            drawable_interp = nil;
        }
        if (!drawable) {
            if (before_fg) pace_frame(a->frame, a->pipes_left, before_real-before_fg, real_ns, 0);
            if (fg_project_enabled || fg_ui_split_enabled || fg_pass_capture_enabled()) {
                pthread_mutex_lock(&submit_lock);
                if (fg_project_enabled) {
                    fg_drop_projection();
                    atomic_store_explicit(&fg_snap_valid, 0, memory_order_release);
                    atomic_store_explicit(&fg_prev_ready, 0, memory_order_release);
                    fg_need_reset = 1;
                } else if (fg_ui_split_enabled) {
                    fg_composite_target = nil;
                }
                if (fg_pass_capture_enabled()) fg_pass_reset_frame();
                pthread_mutex_unlock(&submit_lock);
            }
            drawable_interp = nil;
            a->cpu_ns = now_ns() - start;
            return 0;
        }
        id<MTLTexture> target = drawable.texture;
        BOOL fit = picture_fit_enabled();
        id<MTLTexture> picture = a->texture ? OBJ(a->texture) : nil;
        if (picture) atomic_store_explicit(&picture_size, (u64)picture.width << 32 | picture.height, memory_order_relaxed);
        NSUInteger picture_w = picture.width, picture_h = picture.height;
        MTLViewport viewport = picture_viewport(target.width, target.height, fit, picture_w, picture_h);
        MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
        pass.colorAttachments[0].texture = target;
        pass.colorAttachments[0].storeAction = MTLStoreActionStore;
        id<MTLRenderPipelineState> pipeline = a->texture ? make_present_pipeline(a->pq) : nil;
        if (!pipeline && (fps_overlay_enabled() || panels_shown)) make_present_pipeline(0);
        if (fit) {
            pass.colorAttachments[0].loadAction = MTLLoadActionClear;
            pass.colorAttachments[0].clearColor = MTLClearColorMake(0, 0, 0, 1);
        } else if (pipeline) {
            pass.colorAttachments[0].loadAction = MTLLoadActionDontCare;
        } else {
            double f = (double)(a->frame % 240) / 240.0;
            pass.colorAttachments[0].loadAction = MTLLoadActionClear;
            pass.colorAttachments[0].clearColor = MTLClearColorMake(0.1 + 0.5 * f, 0.25, 0.6 - 0.5 * f, 1.0);
        }
        // Encoded and committed under the submit lock: Metal orders a fence's
        // waits and updates as they are encoded, so a command buffer must
        // be committed in the order its fence waits were encoded, or one
        // waits for an update committed after it and the queue stalls.
        pthread_mutex_lock(&submit_lock);
        if (mtl4_cmd_active() && mtl4_fx_enabled()
            && !replay_request(a->frame) && !frame_levels_on()) {
            if (present_mtl4_body(a, drawable, drawable_interp, target, fit, viewport,
                                  pipeline, start, before_fg, before_real, real_ns)) {
                return 0;
            }
        }
        id<MTLTexture> src = a->texture ? OBJ(a->texture) : nil;
        int filter = pipeline ? present_filter() : 0;
        id<MTLTexture> present_src = src;
        // The optional overlay is composited independently on both drawables
        // after interpolation. Only the game's final composite belongs in src.
        BOOL split = fg_composite_target && src && fg_curr_color
            && (fg_composite_target == src
                || ((fg_composite_target.parentTexture ?: fg_composite_target) == (src.parentTexture ?: src)
                    && fg_composite_target.width == src.width && fg_composite_target.height == src.height
                    && fg_composite_target.pixelFormat == src.pixelFormat));
        if (before_fg && want_fg && !(a->frame % 120))
            fprintf(stderr, "pace32 projection frame=%llu enabled=%d failed=%d captured=%d split=%d overlay=%d\n",
                    a->frame, (int)fg_project_enabled, (int)fg_project_failed, fg_composite_target != nil, (int)split, !!a->overlay);
        fg_composite_target = nil;
        int fg_seeded_this_frame = 0;
        BOOL replayGuard = NO;
        int fg_paced_real = 0;
        double fg_pace_dt = 0.0;
        id<MTLTexture> fg_seed_dst = nil;
        if (__builtin_expect(mfx_fg_enabled && mfx_fg_ok, 0)) {
            int has_snap = atomic_exchange_explicit(&fg_snap_valid, 0, memory_order_acq_rel);
            if (fg_pass_capture_enabled()) {
                if (!has_snap && src && pipeline) has_snap = fg_pass_capture_m3(src);
                fg_pass_reset_frame();
            }
            if (fg_history_from_pass != fg_snap_from_pass) {
                fg_need_reset = 1;
                fg_history_from_pass = fg_snap_from_pass;
            }
            NSUInteger snap_w = fg_snap_w, snap_h = fg_snap_h;
            fg_snap_w = 0;
            fg_snap_h = 0;
            if (has_snap && src && pipeline && fg_depth_r32f && fg_motion_snap) {
#if WINMAC_HAVE_MFX_FG
                if (@available(macOS 26.0, *)) {
                    NSUInteger in_w = snap_w, in_h = snap_h;
                    NSUInteger out_w = src.width, out_h = src.height;
                    id<MTLFXFrameInterpolator> fg = mfx_get_frame_interpolator(
                        src.pixelFormat, MTLPixelFormatR32Float, fg_motion_snap.pixelFormat,
                        split ? src.pixelFormat : MTLPixelFormatInvalid, src.pixelFormat,
                        in_w, in_h, out_w, out_h);
                    if (fg) fg_ui_color_extra_usage |= fg.colorTextureUsage;
                    // The native interpolator remains available if projection cannot encode.
                    if (split && (!fg || (src.usage & fg.uiTextureUsage) != fg.uiTextureUsage
                                  || (fg_curr_color.usage & fg.colorTextureUsage) != fg.colorTextureUsage
                                  || (fg_depth_r32f.usage & fg.depthTextureUsage) != fg.depthTextureUsage
                                  || (fg_motion_snap.usage & fg.motionTextureUsage) != fg.motionTextureUsage)) {
                        static dispatch_once_t m3_split_fb_once;
                        dispatch_once(&m3_split_fb_once, ^{
                            fprintf(stderr, "winmac_metal: FG UI split fallback (m3): fg=%d src_u=0x%lx/0x%lx cur_u=0x%lx/0x%lx\n",
                                    fg != nil, (unsigned long)src.usage, (unsigned long)(fg ? fg.uiTextureUsage : 0),
                                    (unsigned long)fg_curr_color.usage, (unsigned long)(fg ? fg.colorTextureUsage : 0));
                        });
                        split = NO;
                        fg = mfx_get_frame_interpolator(src.pixelFormat, MTLPixelFormatR32Float,
                            fg_motion_snap.pixelFormat, MTLPixelFormatInvalid, src.pixelFormat, in_w, in_h, out_w, out_h);
                        if (fg) fg_ui_color_extra_usage |= fg.colorTextureUsage;
                    }
                    if (fg
                        && (fg_depth_r32f.usage & fg.depthTextureUsage) == fg.depthTextureUsage
                        && (fg_motion_snap.usage & fg.motionTextureUsage) == fg.motionTextureUsage) {
                        MTLTextureUsage col_u = MTLTextureUsageShaderRead | fg.colorTextureUsage;
                        MTLTextureUsage out_u = MTLTextureUsageShaderRead | MTLTextureUsageRenderTarget | fg.outputTextureUsage;
                        // A separate overlay plane already gives us the uncomposited scene.
                        // The normal history blit copies src into cur_c. Passing src as
                        // the comparison texture leaves all scene pixels eligible for
                        // projection. The overlay is drawn once on each drawable below.
                        BOOL separate = fg_project_enabled && !fg_project_failed && a->overlay && overlay_pipeline
                            && fg_project_size(in_w, in_h, out_w, out_h)
                            && fg_project_match(src, MTLPixelFormatRGBA8Unorm, out_w, out_h, MTLTextureUsageShaderRead);
                        BOOL project = fg_project_enabled && !fg_project_failed
                            && ((split && fg_project_size(in_w, in_h, out_w, out_h)
                                 && fg_project_match(src, MTLPixelFormatRGBA8Unorm, out_w, out_h, MTLTextureUsageShaderRead))
                                || separate);
                        if (project) out_u |= MTLTextureUsageShaderWrite;
                        BOOL cut = project && (fg_snap_reset || fg_snap_dt > 0.180f
                            || (fg_prev_time_ns && now_ns() - fg_prev_time_ns > 180000000ull));
                        int prev_matches = atomic_load_explicit(&fg_prev_ready, memory_order_acquire)
                            && fg_prev_split == split && !cut
                            && fg_prev_color != nil
                            && fg_prev_w == (u64)out_w && fg_prev_h == (u64)out_h
                            && fg_prev_fmt == (u64)src.pixelFormat
                            && (fg_prev_usage & (u64)col_u) == (u64)col_u;
                        fg_prev_split = split;
                        if (!prev_matches || !drawable_interp) {
                            fg_project_ready = fg_was_projected = NO;
                            id<MTLTexture> seed = mfx_ensure_private_tex(
                                &fg_prev_color, &fg_prev_w, &fg_prev_h, &fg_prev_fmt, &fg_prev_usage,
                                out_w, out_h, src.pixelFormat, col_u, nil);
                            if (seed) {
                                fg_seed_dst = seed;
                                fg_seeded_this_frame = 1;
                                atomic_store_explicit(&fg_prev_ready, 1, memory_order_release);
                                fg_need_reset = 1;
                                fg_prev_time_ns = now_ns();
                            } else {
                                atomic_store_explicit(&fg_prev_ready, 0, memory_order_release);
                                fg_need_reset = 1;
                            }
                            drawable_interp = nil;
                        } else {
                            u64 now_fg = now_ns();
                            double elapsed_s = (fg_prev_time_ns > 0 && now_fg > fg_prev_time_ns)
                                ? (double)(now_fg - fg_prev_time_ns) * 1e-9 : (1.0 / 30.0);
                            double prev_ema = fg_ema_dt > 0.0 ? fg_ema_dt : (1.0 / 30.0);
                            fg_prev_time_ns = now_fg;
                            if (elapsed_s > 0.25) {
                                fg_need_reset = 1;
                                fg_ema_dt = 1.0 / 30.0;
                            } else {
                                double clamped_e = elapsed_s < 0.008 ? 0.008 : (elapsed_s > 0.125 ? 0.125 : elapsed_s);
                                fg_ema_dt = 0.85 * fg_ema_dt + 0.15 * clamped_e;
                            }
                            int hitch_skip = fg_hitch_skip_on();
                            int skip_interp = hitch_skip && elapsed_s > prev_ema * 2.0 && elapsed_s > 0.080;
                            int bail_hold = hitch_skip && elapsed_s > prev_ema * 1.35 && elapsed_s > 0.050;
                            if (skip_interp) {
                                // Severe frame hitch: skip interpolation across a discontinuous
                                // gap, re-seed history from this frame, and present immediately.
                                fg_seed_dst = fg_prev_color;
                                fg_seeded_this_frame = 1;
                                fg_need_reset = 1;
                                drawable_interp = nil;
                            } else {
                            NSMutableArray *fg_retain = [NSMutableArray new];
                            id<MTLTexture> cur_c = mfx_ensure_private_tex(
                                &fg_curr_color, &fg_curr_w, &fg_curr_h, &fg_curr_fmt, &fg_curr_usage,
                                out_w, out_h, src.pixelFormat, col_u, fg_retain);
                            id<MTLTexture> out_c = mfx_ensure_private_tex(
                                &fg_interp_out, &fg_out_w, &fg_out_h, &fg_out_fmt, &fg_out_usage,
                                out_w, out_h, src.pixelFormat, out_u, fg_retain);
                            if (cur_c && out_c) {
                                os_unfair_lock_lock(&residency_lock);
                                drain_pending_residency();
                                if (residency_dirty) { pace_residency(residency); if (keep_ms() || detach_on()) keep_resident(); residency_dirty = 0; }
                                os_unfair_lock_unlock(&residency_lock);

                                int clean = fg_clean();
                                float dt = (clean && fg_snap_dt > 0.0f && isfinite(fg_snap_dt)) ? fg_snap_dt : (float)elapsed_s;
                                if (dt < 0.004f) dt = 0.004f;
                                if (dt > 0.25f) dt = 0.25f;
                                double half_dt = fg_ema_dt * 0.35;
                                if (half_dt < 0.004) half_dt = 0.004;
                                if (half_dt > 0.014) half_dt = 0.014;

                                // MTLFXFrameInterpolator expects motionVectorScale in inputWidth x inputHeight
                                // pixel units and internally scales to outputWidth x outputHeight.
                                float mv_sx = fg_mv_scale_custom ? fg_mv_sx : fg_snap_mv_sx;
                                float mv_sy = fg_mv_scale_custom ? fg_mv_sy : fg_snap_mv_sy;
                                float near_p = (clean && isfinite(fg_snap_near) && fg_snap_near > 0.0f) ? fg_snap_near : 0.1f;
                                float far_p = (clean && isfinite(fg_snap_far) && fg_snap_far > near_p) ? fg_snap_far : 1000.0f;
                                float fov_d = (clean && isfinite(fg_snap_fov) && fg_snap_fov > 0.0f && fg_snap_fov < 180.0f) ? fg_snap_fov : 60.0f;

                                id<MTLCommandBuffer> cb_interp = [queue commandBuffer];
                                mtl4_sync_to_m3(cb_interp);
                                if (!split) {
                                    id<MTLBlitCommandEncoder> fg_blit = [cb_interp blitCommandEncoder];
                                    [fg_blit waitForFence:fence];
                                    [fg_blit copyFromTexture:src sourceSlice:0 sourceLevel:0
                                                sourceOrigin:MTLOriginMake(0, 0, 0) sourceSize:MTLSizeMake(out_w, out_h, 1)
                                                   toTexture:cur_c destinationSlice:0 destinationLevel:0
                                           destinationOrigin:MTLOriginMake(0, 0, 0)];
                                    [fg_blit updateFence:fence];
                                    [fg_blit endEncoding];
                                }
                                BOOL reset_fg = fg_need_reset || fg_snap_reset;
                                BOOL risky = project && (reset_fg || atomic_load(&fg_motion_hold));
                                if (project) {
                                    static int last_risk = -1;
                                    static unsigned notices;
                                    if (risky != last_risk && notices < 24) {
                                        fprintf(stderr, "winmac_metal: motion guard frame=%llu %s\n", a->frame,
                                                risky ? "MetalFX (motion or reset)" : "projection eligible");
                                        ++notices;
                                    }
                                    last_risk = risky;
                                }
                                BOOL projected = project && !risky && fg_project_encode(cb_interp, fence, cur_c, fg_prev_color,
                                    src, out_c, fg_depth_r32f, fg_motion_snap, mv_sx, mv_sy, fov_d,
                                    fg_snap_depth_rev != 0, reset_fg);
                                if (!projected) {
                                    fg_project_ready = NO;
                                    fg.colorTexture = cur_c;
                                    fg.prevColorTexture = fg_prev_color;
                                    fg.depthTexture = fg_depth_r32f;
                                    fg.motionTexture = fg_motion_snap;
                                    // The cache keys on UI format. Unsplit entries never bind UI.
                                    if (split) {
                                        fg.uiTexture = src;
                                        fg.uiTextureComposited = YES;
                                    }
                                    fg.outputTexture = out_c;
                                    fg.motionVectorScaleX = mv_sx;
                                    fg.motionVectorScaleY = mv_sy;
                                    // `src` at present() has already been de-jittered by K_TEMPORAL_UPSCALE
                                    // (MTLFXTemporalScaler), so pass 0 jitter to MTLFXFrameInterpolator.
                                    fg.jitterOffsetX = 0.0f;
                                    fg.jitterOffsetY = 0.0f;
                                    fg.deltaTime = dt;
                                    fg.nearPlane = near_p;
                                    fg.farPlane = far_p;
                                    fg.fieldOfView = fov_d;
                                    fg.aspectRatio = (float)out_w / (float)out_h;
                                    fg.shouldResetHistory = reset_fg || fg_was_projected;
                                    fg.depthReversed = fg_snap_depth_rev ? YES : NO;
                                    fg.fence = fence;
                                    [fg encodeToCommandBuffer:cb_interp];
                                    fg.colorTexture = nil;
                                    fg.prevColorTexture = nil;
                                    fg.depthTexture = nil;
                                    fg.motionTexture = nil;
                                    if (split) fg.uiTexture = nil;
                                    fg.outputTexture = nil;
                                } else if (!fg_was_projected) {
                                    static dispatch_once_t notice;
                                    dispatch_once(&notice, ^{
                                        fprintf(stderr, "winmac_metal: projected interpolation active (%lux%lu to %lux%lu)\n",
                                            (unsigned long)in_w, (unsigned long)in_h,
                                            (unsigned long)out_w, (unsigned long)out_h);
                                    });
                                }
                                fg_was_projected = projected;
                                fg_need_reset = 0;

                                u64 fg_seq = ++fg_interp_count;
                                if (fg_seq == 1) {
                                    fprintf(stderr,
                                            "winmac_metal: %s Frame Generation active (world=%lux%lu fmt=%lu, mv/depth=%lux%lu, mv_scale=%.2f,%.2f, near=%.3f far=%.1f fov=%.1f dt=%.4f, ui_split=%d, drawable=%lux%lu)\n",
                                            projected ? "Projected" : "MetalFX",
                                            (unsigned long)out_w, (unsigned long)out_h, (unsigned long)src.pixelFormat,
                                            (unsigned long)in_w, (unsigned long)in_h, mv_sx, mv_sy,
                                            near_p, far_p, fov_d, dt, (int)split,
                                            (unsigned long)drawable_interp.texture.width, (unsigned long)drawable_interp.texture.height);
                                }
                                if (split && !projected) {
                                    static dispatch_once_t m3_ui_split_once;
                                    dispatch_once(&m3_ui_split_once, ^{
                                        fprintf(stderr, "winmac_metal: FG single-plane UI split active (m3, %lux%lu fmt=%lu)\n",
                                                (unsigned long)out_w, (unsigned long)out_h, (unsigned long)src.pixelFormat);
                                    });
                                }

                                id<MTLTexture> itarget = drawable_interp.texture;
                                MTLRenderPassDescriptor *ipass = [MTLRenderPassDescriptor renderPassDescriptor];
                                ipass.colorAttachments[0].texture = itarget;
                                ipass.colorAttachments[0].storeAction = MTLStoreActionStore;
                                ipass.colorAttachments[0].loadAction = fit ? MTLLoadActionClear : MTLLoadActionDontCare;
                                if (fit) ipass.colorAttachments[0].clearColor = MTLClearColorMake(0, 0, 0, 1);
                                MTLViewport iviewport = picture_viewport(itarget.width, itarget.height, fit, picture_w, picture_h);
                                // The made frame goes through the spatial scaler as the real one does below
                                // (WINMAC_METAL_PRESENT_FILTER=metalfx). Drawn nearest, every other frame was
                                // scaled another way than the real ones.
                                id<MTLTexture> iscaled = filter == 2
                                    ? fx_prepare(out_c, itarget.pixelFormat, iviewport.width, iviewport.height) : nil;
                                if (iscaled) {
                                    id<MTLBlitCommandEncoder> iblit = [cb_interp blitCommandEncoder];
                                    [iblit waitForFence:fence];
                                    [iblit copyFromTexture:out_c toTexture:fx_in];
                                    [iblit endEncoding];
                                    fx_scaler.colorTexture = fx_in;
                                    fx_scaler.outputTexture = fx_out;
                                    fx_scaler.inputContentWidth = fx_iw; fx_scaler.inputContentHeight = fx_ih;
                                    [fx_scaler encodeToCommandBuffer:cb_interp];
                                    fx_scaler.colorTexture = nil;
                                    fx_scaler.outputTexture = nil;
                                }
                                id<MTLRenderCommandEncoder> ienc = [cb_interp renderCommandEncoderWithDescriptor:ipass];
                                if (fit) set_picture_viewport(ienc, iviewport);
                                [ienc waitForFence:fence beforeStages:MTLRenderStageFragment];
                                // The guard compares pre-HUD scene colours; under UI split, the split
                                // variants compare src against cur_c and leave HUD texels untouched.
                                id<MTLRenderPipelineState> guard_pso = split ? fg_guard_split_pipeline : fg_guard_pipeline;
                                id<MTLRenderPipelineState> edge_pso = split ? fg_edge_split_pipeline : fg_edge_pipeline;
                                if (guard_pso && !reset_fg && (!split || src)) {
                                    BOOL edge = edge_pso && risky && !projected;
                                    id<MTLRenderPipelineState> moved = split ? fg_moved_split_pipeline : fg_moved_pipeline;
                                    replayGuard = !split && !iscaled && !edge && !moved;
                                    uint32_t linear = filter != 0; // (mtl4-fx.h)
                                    [ienc setRenderPipelineState:moved ?: edge ? edge_pso : guard_pso];
                                    if (edge || moved) {
                                        float params[4] = {mv_sx, mv_sy, fg_snap_depth_rev, edge};
                                        [ienc setFragmentTexture:fg_motion_snap atIndex:3];
                                        [ienc setFragmentTexture:fg_depth_r32f atIndex:4];
                                        if (split) [ienc setFragmentTexture:src atIndex:5];
                                        [ienc setFragmentBytes:params length:sizeof(params) atIndex:1];
                                        static dispatch_once_t notice;
                                        if (edge) dispatch_once(&notice, ^{
                                            fprintf(stderr, "winmac_metal: FG motion edge guard active\n");
                                        });
                                    } else if (split) {
                                        [ienc setFragmentTexture:src atIndex:3];
                                    }
                                    [ienc setFragmentTexture:fg_prev_color atIndex:1];
                                    [ienc setFragmentTexture:cur_c atIndex:2];
                                    [ienc setFragmentBytes:&linear length:sizeof(linear) atIndex:0];
                                } else {
                                    [ienc setRenderPipelineState:(filter == 1 && present_linear_pipeline) ? present_linear_pipeline : pipeline];
                                }
                                [ienc setFragmentTexture:iscaled ?: out_c atIndex:0];
                                [ienc drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
                                if (a->overlay && overlay_pipeline) {
                                    [ienc setRenderPipelineState:overlay_pipeline];
                                    [ienc setFragmentTexture:OBJ(a->overlay) atIndex:0];
                                    [ienc drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
                                }
                                // The frame-rate overlay as the last real frame had it (its samples are the real frames').
                                if (fps_overlay_enabled() && fps_hud_pipeline && fg_hud_saved) {
                                    fit_fps_hud(&fg_hud_last, itarget.width, itarget.height, iviewport.width, iviewport.height);
                                    [ienc setRenderPipelineState:fps_hud_pipeline];
                                    [ienc setVertexBytes:&fg_hud_last length:sizeof(fg_hud_last) atIndex:0];
                                    [ienc setFragmentBytes:&fg_hud_last length:sizeof(fg_hud_last) atIndex:0];
                                    [ienc drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:6];
                                }
                                draw_panels(ienc, iviewport);
                                [ienc updateFence:fence afterStages:MTLRenderStageFragment];
                                [ienc endEncoding];

                                [fg_retain addObject:fg];
                                u64 pace_id = before_fg ? a->frame : 0;
                                [cb_interp addCompletedHandler:^(id<MTLCommandBuffer> done) {
                                    (void)fg_retain;
                                    if (done.status == MTLCommandBufferStatusError) {
                                        if (error_word) atomic_fetch_add(error_word, 1);
                                        static _Atomic u64 fgsaid;
                                        if (atomic_fetch_add(&fgsaid, 1) < 4)
                                            fprintf(stderr, "winmac_metal: fg interp command buffer failed: code %ld, %s\n",
                                                    (long)done.error.code, done.error.localizedDescription.UTF8String ?: "?");
                                    } else if (gpu_word && done.status == MTLCommandBufferStatusCompleted
                                               && done.GPUEndTime > done.GPUStartTime && (done.GPUEndTime - done.GPUStartTime) < 60.0) {
                                        u64 cb_ns = (u64)((done.GPUEndTime - done.GPUStartTime) * 1e9);
                                        if (pace_id) fprintf(stderr, "pace32 interp frame=%llu projected=%d gpu_ns=%llu\n",
                                                             pace_id, (int)projected, cb_ns);
                                        atomic_fetch_add(gpu_word, cb_ns);
                                    }
                                }];
                                if (!bail_hold && spacing_enabled()) {
                                    int was_slow = spacing_slow;
                                    if (reset_fg) spacing_state = (SpacingGate){0};
                                    spacing_slow = spacing_gate(&spacing_state, fg_ema_dt, spacing_gpu());
                                    if (spacing_slow)
                                        half_dt = spacing_pair(drawable_interp, drawable, a->frame, fg_ema_dt,
                                                               reset_fg || !was_slow);
                                }
                                if (before_fg) pace_display(drawable_interp, a->frame, 1);
                                [cb_interp presentDrawable:drawable_interp];
                                commit_timed(cb_interp);
                                fg_note_shown();

                                // Swap fg_prev_color <-> fg_curr_color for O(1) history handoff
                                // and keep the original composite for the paced real frame.
                                present_src = split ? src : cur_c;
                                id<MTLTexture> tmp_t = fg_prev_color; fg_prev_color = fg_curr_color; fg_curr_color = tmp_t;
                                u64 tmp_u;
                                tmp_u = fg_prev_w; fg_prev_w = fg_curr_w; fg_curr_w = tmp_u;
                                tmp_u = fg_prev_h; fg_prev_h = fg_curr_h; fg_curr_h = tmp_u;
                                tmp_u = fg_prev_fmt; fg_prev_fmt = fg_curr_fmt; fg_curr_fmt = tmp_u;
                                tmp_u = fg_prev_usage; fg_prev_usage = fg_curr_usage; fg_curr_usage = tmp_u;

                                if (bail_hold) {
                                    fg_paced_real = 0;
                                    fg_pace_dt = 0.0;
                                } else {
                                    fg_paced_real = 1;
                                    fg_pace_dt = half_dt;
                                }
                                drawable_interp = nil;
                            } else {
                                fg_idle(6, "no texture for the frames it works on");
                                drawable_interp = nil;
                            }
                            }
                        }
                    } else {
                        fg_idle(7, fg ? "the snapshot textures lack a usage the interpolator needs"
                                      : "the interpolator was not made for these sizes (see the creation failed line)");
                        drawable_interp = nil;
                    }
                } else {
                    drawable_interp = nil;
                }
#else
                (void)snap_w; (void)snap_h;
                drawable_interp = nil;
#endif
            } else {
                // Frames without a temporal depth/MV snapshot (e.g. menus): reset history.
                atomic_store_explicit(&fg_prev_ready, 0, memory_order_release);
                fg_need_reset = 1;
                drawable_interp = nil;
                // A minute of pictures and never a snapshot: the world is not upscaled by MetalFX temporal.
                static u64 fg_bare;
                if (src && !fg_interp_count && ++fg_bare == 1800)
                    fg_idle(8, "1800 pictures shown and no MetalFX temporal upscale among them (frame generation "
                               "needs the temporal upscaler: upscaler = temporal in settings.ini, WINMAC_FIDELITYFX_METALFX=temporal)");
            }
        }
        if (fg_project_enabled && !fg_seeded_this_frame && !fg_paced_real) {
            fg_drop_projection();
            atomic_store_explicit(&fg_prev_ready, 0, memory_order_release);
            fg_need_reset = 1;
        }
        id<MTLCommandBuffer> commands = [queue commandBuffer];
        mtl4_sync_to_m3(commands);
        // The first frame of a history: the presented picture is kept as the frame before the next.
        if (__builtin_expect(fg_seeded_this_frame && fg_seed_dst != nil && present_src != nil, 0)) {
            os_unfair_lock_lock(&residency_lock);
            drain_pending_residency();
            if (residency_dirty) { pace_residency(residency); if (keep_ms() || detach_on()) keep_resident(); residency_dirty = 0; }
            os_unfair_lock_unlock(&residency_lock);
            id<MTLBlitCommandEncoder> sblit = [commands blitCommandEncoder];
            [sblit waitForFence:fence];
            [sblit copyFromTexture:(split ? fg_curr_color : present_src) sourceSlice:0 sourceLevel:0
                      sourceOrigin:MTLOriginMake(0, 0, 0)
                        sourceSize:MTLSizeMake(present_src.width, present_src.height, 1)
                         toTexture:fg_seed_dst destinationSlice:0 destinationLevel:0
                 destinationOrigin:MTLOriginMake(0, 0, 0)];
            [sblit updateFence:fence];
            [sblit endEncoding];
        }
        id<MTLTexture> plane = pipeline ? present_src : nil;
        id<MTLTexture> scaled = (filter == 2 && plane) ? fx_prepare(plane, target.pixelFormat, viewport.width, viewport.height) : nil;
#ifdef WINMAC_HAVE_FSR4
        // Counts presents: an upscale that does not follow the last one by one present starts FSR 4's history again.
        if (fsr4_requested() && atomic_fetch_add(&fsr4_presents, 1) == 1799 && !atomic_load(&fsr4_encoded))
            fprintf(stderr, "winmac_metal: FSR 4 requested but no neural frame encoded in 1800 presents; check the temporal input path\n");
#endif
        if (scaled) {
            id<MTLBlitCommandEncoder> blit = [commands blitCommandEncoder];
            [blit waitForFence:fence];
            [blit copyFromTexture:plane toTexture:fx_in];
            [blit endEncoding];
            fx_scaler.colorTexture = fx_in;
            fx_scaler.outputTexture = fx_out;
            fx_scaler.inputContentWidth = fx_iw; fx_scaler.inputContentHeight = fx_ih;
            [fx_scaler encodeToCommandBuffer:commands];
            fx_scaler.colorTexture = nil;
            fx_scaler.outputTexture = nil;
        }
        id<MTLRenderCommandEncoder> encoder = [commands renderCommandEncoderWithDescriptor:pass];
        if (fit) set_picture_viewport(encoder, viewport);
        // After every encoder submitted before it, and before the next frame
        // overwrites the presented texture (all untracked).
        [encoder waitForFence:fence beforeStages:MTLRenderStageFragment];
        if (pipeline) {
            [encoder setRenderPipelineState:(filter == 1 && present_linear_pipeline && !scaled) ? present_linear_pipeline : pipeline];
            [encoder setFragmentTexture:scaled ?: plane atIndex:0];
            [encoder drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
            if (a->overlay && overlay_pipeline) {
                [encoder setRenderPipelineState:overlay_pipeline];
                [encoder setFragmentTexture:OBJ(a->overlay) atIndex:0];
                [encoder drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
            }
        }
        if (fps_overlay_enabled() && fps_hud_pipeline) {
            struct fps_hud_uniform hud;
            fill_fps_hud(&hud, mfx_fg_enabled && mfx_fg_ok);
            fit_fps_hud(&hud, target.width, target.height, viewport.width, viewport.height);
            fg_hud_last = hud; fg_hud_saved = 1;
            [encoder setRenderPipelineState:fps_hud_pipeline];
            [encoder setVertexBytes:&hud length:sizeof(hud) atIndex:0];
            [encoder setFragmentBytes:&hud length:sizeof(hud) atIndex:0];
            [encoder drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:6];
        }
        draw_panels(encoder, viewport);
        [encoder updateFence:fence afterStages:MTLRenderStageFragment];
        [encoder endEncoding];
        if (replay_request(a->frame)) {
            const char *folder = getenv("WINMAC_FRAME_DIR");
            NSString *path = folder && *folder ? [NSString stringWithFormat:@"%s/frame-%llu.wmf1", folder, a->frame] : nil;
            BOOL linear = filter == 1 && present_linear_pipeline && !scaled;
            id<MTLTexture> current = scaled ?: plane;
            NSMutableDictionary *inputs = [NSMutableDictionary dictionary];
            if (current) inputs[@"current"] = current;
            if (replayGuard && !scaled) {
                inputs[@"middle"] = fg_interp_out;
                inputs[@"previous"] = fg_curr_color;
                inputs[@"depth"] = fg_depth_r32f;
                inputs[@"motion"] = fg_motion_snap;
            }
            if (!current || !replay_capture(path, a->frame, commands, inputs, target.width, target.height,
                    linear, fit, linear ? present_linear_pipeline : pipeline,
                    replayGuard && !scaled ? fg_guard_pipeline : nil, fence, NO))
                fprintf(stderr, "frame capture unavailable: check output directory, existing frame, plane and texture formats\n");
        }
        int lv_frame = frame_levels_on() && pipeline && plane && !hdr_on();
        if (lv_frame) frame_levels(commands, plane);
        NSMutableArray<id<MTLAllocation>> *pres_defer_unres = defer_unresident_take();
        [commands addCompletedHandler:^(id<MTLCommandBuffer> done) {
            defer_unresident_drain(pres_defer_unres);
            if (done.status == MTLCommandBufferStatusError) {
                static _Atomic u64 psaid;
                if (atomic_fetch_add(&psaid, 1) < 4)
                    fprintf(stderr, "winmac_metal: present command buffer failed: code %ld, %s\n",
                            (long)done.error.code, done.error.localizedDescription.UTF8String ?: "?");
            }
        }];
        // With a frame made in between, the real one follows it by half a frame's time.
        if (!fg_paced_real && spacing_slow) {
            spacing_slow = 0;
            spacing_state = (SpacingGate){0};
            os_unfair_lock_lock(&spacing_lock);
            spacing_delay(&spacing, 0, 1);
            os_unfair_lock_unlock(&spacing_lock);
        }
        if (before_fg) pace_display(drawable, a->frame, 0);
        if (fg_paced_real) [commands presentDrawable:drawable afterMinimumDuration:fg_pace_dt];
        else [commands presentDrawable:drawable];
        mtl4_sync_from_m3(commands);
        commit_timed(commands);
        if (lv_frame) cap_present(lv_next - 1);
        pthread_mutex_unlock(&submit_lock);
        a->width = target.width;
        a->height = target.height;
        a->cpu_ns = now_ns() - start;
        a->ok = 1;
        if (before_fg) pace_frame(a->frame, a->pipes_left, before_real-before_fg, real_ns, 1);
    }
    return 0;
}

// Wine implements MEM_WRITE_WATCH by keeping untouched pages at Mach
// VM_PROT_READ while VirtualQuery reports PAGE_READWRITE (and
// VirtualProtect(PAGE_READWRITE) leaves VPROT_WRITEWATCH pages
// VM_PROT_READ). On Apple Silicon, newBufferWithBytesNoCopy maps
// VM_PROT_READ pages read-only in the GPU MMU, so a GPU write there
// faults. Lift any writable-max read-only Mach subregions before
// wrapping so every page receives a read-write GPU mapping.
// Returns how many subregions it lifted.
static int lift_readonly(u64 va, u64 len)
{
    int lifted = 0;
    mach_vm_address_t cur = (mach_vm_address_t)va;
    mach_vm_address_t end = cur + (mach_vm_address_t)len;
    natural_t depth = 0;
    while (cur < end) {
        mach_vm_address_t reg_addr = cur;
        mach_vm_size_t reg_size = 0;
        vm_region_submap_info_data_64_t info;
        mach_msg_type_number_t count = VM_REGION_SUBMAP_INFO_COUNT_64;
        kern_return_t kr = mach_vm_region_recurse(mach_task_self(), &reg_addr, &reg_size, &depth,
                                                  (vm_region_recurse_info_t)&info, &count);
        if (kr != KERN_SUCCESS || reg_size == 0) break;
        if (info.is_submap) {
            depth++;
            continue;
        }
        if (reg_addr >= end) break;
        mach_vm_address_t seg_start = reg_addr > cur ? reg_addr : cur;
        mach_vm_address_t seg_end = reg_addr + reg_size;
        if (seg_end > end) seg_end = end;
        if (seg_end <= cur) break;
        if ((info.protection & VM_PROT_READ) && !(info.protection & VM_PROT_WRITE)
            && (info.max_protection & VM_PROT_WRITE)) {
            if (mach_vm_protect(mach_task_self(), seg_start, seg_end - seg_start, FALSE,
                                info.protection | VM_PROT_WRITE) == KERN_SUCCESS)
                lifted++;
        }
        cur = seg_end;
        depth = 0;
    }
    return lifted;
}

// 4: wraps PE memory [va, va + len) as a shared, untracked Metal buffer with
// no copy, and makes it resident. Both ends must be page-aligned. Called with
// `ok` 2 the buffer is made and not made resident: call 17 does that, before
// the first submission whose work reaches it (WINMAC_METAL_LAZY_RESIDENCY).
struct wrap_args { u64 va, len, ok, handle, gpu; };
enum { WRAP_RETRIES = 2 };
// WINMAC_METAL_CPU_TIMES=1: where a wrap's time goes (lifting the Mach protections, creating the buffer, making it resident).
static _Atomic u64 wrap_split_ns[3];
static NTSTATUS wrap(void *p)
{
    struct wrap_args *a = p;
    int deferred = a->ok == 2;
    a->ok = 0;
    const int split_on = ct_on();
    u64 wt0 = split_on ? now_ns() : 0, wt1 = 0, wt2 = 0;
    @autoreleasepool {
        lift_readonly(a->va, a->len);
        if (split_on) wt1 = now_ns();
        id<MTLBuffer> b = [device newBufferWithBytesNoCopy:(void *)(uintptr_t)a->va length:a->len
                                                    options:MTLResourceStorageModeShared | MTLResourceHazardTrackingModeUntracked
                                                deallocator:nil];
        // WINMAC_METAL_WRAP_RETRY=1: Wine's write watch can set pages read-only
        // again on another thread between the lift and the wrap, and newBufferWithBytesNoCopy then refuses the range,
        // whose views read nothing from then on. Lift again and retry, up to WRAP_RETRIES times, while a lift changes
        // something.
        static int retry_on = -1;
        if (retry_on < 0) { const char *e = getenv("WINMAC_METAL_WRAP_RETRY"); retry_on = e && atoi(e); }
        for (int k = 1; retry_on && !b && k <= WRAP_RETRIES; k++) {
            int lifted = lift_readonly(a->va, a->len);
            b = [device newBufferWithBytesNoCopy:(void *)(uintptr_t)a->va length:a->len
                                         options:MTLResourceStorageModeShared | MTLResourceHazardTrackingModeUntracked
                                     deallocator:nil];
            static _Atomic u64 retry_said;
            if (atomic_fetch_add(&retry_said, 1) < 16) {
                fprintf(stderr, "winmac_metal: wrap retry %d of %d (%d read-only subregions lifted again): %s\n",
                        k, WRAP_RETRIES, lifted, b ? "made" : "still refused");
            }
            if (!b && lifted == 0) break;
        }
        if (split_on) wt2 = now_ns();
        if (!b) {
            static _Atomic u64 refused;
            if (atomic_fetch_add(&refused, 1) < 4) say_memory("a refused wrap");
            return 0;
        }
        b.label = @"w";
        atomic_fetch_add(&mem_wrap, (long long)a->len);
        if (!deferred) make_resident(b);
        a->handle = hand_out(b);
        a->gpu = b.gpuAddress;
        a->ok = 1;
        if (split_on) {
            u64 wt3 = now_ns();
            atomic_fetch_add(&wrap_split_ns[0], wt1 - wt0);
            atomic_fetch_add(&wrap_split_ns[1], wt2 - wt1);
            atomic_fetch_add(&wrap_split_ns[2], wt3 - wt2);
        }
    }
    return 0;
}

// 17: makes a buffer wrapped without it (call 4 with `ok` 2) resident, and is back only when it is: the set is
// committed and asked to be resident here, not at the next submission. Work the GPU already has can reach the
// buffer the moment the caller names it (a page table entry is written in place), and one such submission failed
// with "Invalid Resource" when the buffer was only on the pending list. Making one resident that is already
// does nothing but that commit.
struct resident_args { u64 handle; };
static NTSTATUS resident(void *p)
{
    struct resident_args *a = p;
    @autoreleasepool {
        if (!a->handle) return 0;
        make_resident((id<MTLAllocation>)OBJ(a->handle));
        os_unfair_lock_lock(&residency_lock);
        drain_pending_residency();
        if (residency_dirty) {
            u64 began = commit_begin();
            pace_residency(residency);
            residency_dirty = 0;
            commit_took(began, "resident");
        }
        // Attached to the queue or not: what is in flight was prepared before this buffer was in the set.
        keep_resident();
        os_unfair_lock_unlock(&residency_lock);
    }
    return 0;
}

// 5: releases a handle (any object this library handed out); a buffer or
// texture also leaves the residency set.
static void prune_empty_tex_heaps(void);
static void keep_heaps(NSUInteger out[3]);
struct release_args { u64 handle; };
#include "shadow-blur.h"
// Bumped whenever a heap-backed texture is released or a texture heap is
// pruned, invalidating cached "heap too full" hints in `alloc_private_texture`.
static _Atomic u64 tex_heap_free_gen = 1;

static void conc_drop(u64 handle);
static NTSTATUS release_handle(void *p)
{
    struct release_args *a = p;
    conc_drop(a->handle);
    shadowRelease(a->handle);
    @autoreleasepool {
        id object = (__bridge_transfer id)(void *)(uintptr_t)a->handle;
        // Heap-backed resources stay resident via their owning MTLHeap and are
        // never added to or removed from the residency set individually.
        int from_heap = [object conformsToProtocol:@protocol(MTLResource)] && [(id<MTLResource>)object heap] != nil;
        int is_tex = [object conformsToProtocol:@protocol(MTLTexture)];
        // Texture views and typed buffer views inherit residency from their parent
        // resource and are never added to the residency set individually.
        int is_view = is_tex && (((id<MTLTexture>)object).parentTexture != nil || ((id<MTLTexture>)object).buffer != nil);
        if (!from_heap && !is_view && [object conformsToProtocol:@protocol(MTLAllocation)]) {
            unresident(object);
        }
        if ([object conformsToProtocol:@protocol(MTLHeap)] && ((id<MTLHeap>)object).type == MTLHeapTypePlacement) {
            atomic_fetch_sub(&placed_heaps, 1);
            atomic_fetch_sub(&placed_heap_bytes, (long long)((id<MTLHeap>)object).size);
        }
        if (!from_heap) {
            if ([object conformsToProtocol:@protocol(MTLBuffer)]) {
                u64 n = ((id<MTLBuffer>)object).length;
                atomic_fetch_sub([((id<MTLBuffer>)object).label isEqualToString:@"w"] ? &mem_wrap : &mem_buf, (long long)n);
            } else if (is_tex && !is_view) {
                atomic_fetch_sub(&mem_tex, (long long)((id<MTLTexture>)object).allocatedSize);
            }
        }
        object = nil;
        if (from_heap && is_tex) {
            atomic_fetch_add_explicit(&tex_heap_free_gen, 1, memory_order_release);
        }
        if (from_heap) {
            static _Atomic u64 heap_releases = 0;
            static _Atomic u64 last_prune_ns = 0;
            u64 now = now_ns(), last = atomic_load(&last_prune_ns);
            if ((atomic_fetch_add(&heap_releases, 1) & 255) == 255 || now - last > 1000000000ull) {
                atomic_store(&last_prune_ns, now);
                prune_empty_tex_heaps();
            }
        }
    }
    return 0;
}

// The converter's C API (Apple's Metal shader converter), loaded at run time
// from WINMAC_MSC_LIB. The shader's DXIL container carries its root
// signature, which the converter honours.
typedef struct IRCompiler IRCompiler;
typedef struct IRObject IRObject;
typedef struct IRError IRError;
typedef struct IRMetalLibBinary IRMetalLibBinary;
typedef struct IRShaderReflection IRShaderReflection;
static struct {
    IRCompiler *(*CompilerCreate)(void);
    void (*CompilerDestroy)(IRCompiler *);
    IRObject *(*ObjectCreateFromDXIL)(const uint8_t *, size_t, int);
    IRObject *(*CompileAndLink)(IRCompiler *, const char *, const IRObject *, IRError **);
    int (*ObjectStage)(const IRObject *);
    IRMetalLibBinary *(*LibCreate)(void);
    bool (*ObjectLib)(const IRObject *, int, IRMetalLibBinary *);
    size_t (*LibSize)(const IRMetalLibBinary *);
    size_t (*LibBytes)(const IRMetalLibBinary *, uint8_t *);
    void (*LibDestroy)(IRMetalLibBinary *);
    uint32_t (*ErrorCode)(const IRError *);
    void (*ErrorDestroy)(IRError *);
    IRShaderReflection *(*ReflCreate)(void);
    bool (*ObjectRefl)(const IRObject *, int, IRShaderReflection *);
    const char *(*ReflEntry)(const IRShaderReflection *);
    const char *(*ReflJSON)(const IRShaderReflection *);
    void (*ReflReleaseString)(const char *);
    void (*ReflDestroy)(IRShaderReflection *);
    void (*ObjectDestroy)(IRObject *);
    // Geometry emulation; may be missing (then kind 3 pipelines are refused).
    void (*EnableEmulation)(IRCompiler *, bool);
    void (*HasGeometryShader)(IRCompiler *, bool);
    void (*InputTopology)(IRCompiler *, int);
    // Dual-source blending (IRDualSourceBlendingConfiguration); may be missing.
    void (*DualSource)(IRCompiler *, int);
    // The settings D3DMetal makes (`configure`); each may be missing.
    void (*CompatibilityFlags)(IRCompiler *, uint64_t);
    void (*MinimumFamily)(IRCompiler *, int);
    void (*Yield)(IRCompiler *, bool, int, uint16_t, uint16_t);
    void (*GloballyCoherent)(IRCompiler *, bool);
    void (*FP64Emulation)(IRCompiler *, bool);
    void (*FloatToUnorm)(IRCompiler *, bool);
    void (*PayloadReadWA)(IRCompiler *, bool);
    void (*ShaderDetection)(IRCompiler *, bool);
} ir;
static pthread_mutex_t converter_lock = PTHREAD_MUTEX_INITIALIZER;
// mac: one conversion at a time. D3DMetal's converter (GPTK 4.0 beta 4) gave
// damaged libraries when several workers converted at once: on an M5 Pro under
// macOS 27.2, a start that handed ~3000 early pipelines to the workers had
// ~1150 refused ("Failed to materializeAll", "unlowered function call to
// air.sample_.v4f32") and drew a black screen; one at a time, none was refused.
// WINMAC_MSC_SERIAL=0 lets conversions overlap again.
static pthread_mutex_t convert_lock = PTHREAD_MUTEX_INITIALIZER;
static int convert_serial(void)
{
    static int on = -1;
    if (on < 0) { const char *e = getenv("WINMAC_MSC_SERIAL"); on = !(e && strcmp(e, "0") == 0); }
    return on;
}
static void convert_enter(void) { if (convert_serial()) pthread_mutex_lock(&convert_lock); }
static void convert_leave(void) { if (convert_serial()) pthread_mutex_unlock(&convert_lock); }
// An early start (bit 32 of a pipeline's `kind`) takes its programs from the
// IR cache only: a program not there is not converted, and the pipeline comes
// back with `ok` 2, to be made when a draw asks for it. Otherwise a start with
// a cold IR cache and a long early list queues thousands of conversions, one
// at a time, ahead of the programs its first frames draw with.
#define ONLY_CACHED (1ull << 32)
#define WARM_IR_ONLY (1ull << 33)
static _Thread_local int only_cached, not_cached;

static int load_converter(char *err, size_t errlen)
{
    pthread_mutex_lock(&converter_lock);
    int ok = ir.CompilerCreate != NULL;
    if (!ok) {
        const char *path = getenv("WINMAC_MSC_LIB");
        void *h = path ? dlopen(path, RTLD_NOW | RTLD_LOCAL) : NULL;
        ok = h != NULL;
        if (!h) snprintf(err, errlen, "dlopen %s: %s", path ? path : "(WINMAC_MSC_LIB unset)", dlerror());
#define SYM(field, name) if (ok && !(*(void **)&ir.field = dlsym(h, name))) { snprintf(err, errlen, "missing %s", name); ok = 0; }
        SYM(CompilerDestroy, "IRCompilerDestroy")
        SYM(ObjectCreateFromDXIL, "IRObjectCreateFromDXIL") SYM(CompileAndLink, "IRCompilerAllocCompileAndLink")
        SYM(ObjectStage, "IRObjectGetMetalIRShaderStage") SYM(LibCreate, "IRMetalLibBinaryCreate")
        SYM(ObjectLib, "IRObjectGetMetalLibBinary") SYM(LibSize, "IRMetalLibGetBytecodeSize")
        SYM(LibBytes, "IRMetalLibGetBytecode") SYM(LibDestroy, "IRMetalLibBinaryDestroy")
        SYM(ErrorCode, "IRErrorGetCode") SYM(ErrorDestroy, "IRErrorDestroy")
        SYM(ReflCreate, "IRShaderReflectionCreate") SYM(ObjectRefl, "IRObjectGetReflection")
        SYM(ReflEntry, "IRShaderReflectionGetEntryPointFunctionName") SYM(ReflDestroy, "IRShaderReflectionDestroy")
        SYM(ReflJSON, "IRShaderReflectionCopyJSONString") SYM(ReflReleaseString, "IRShaderReflectionReleaseString")
        SYM(ObjectDestroy, "IRObjectDestroy")
        if (ok) {
            *(void **)&ir.EnableEmulation = dlsym(h, "IRCompilerEnableGeometryAndTessellationEmulation");
            *(void **)&ir.HasGeometryShader = dlsym(h, "IRCompilerSetHasGeometryShader");
            *(void **)&ir.InputTopology = dlsym(h, "IRCompilerSetInputTopology");
            *(void **)&ir.DualSource = dlsym(h, "IRCompilerSetDualSourceBlendingConfiguration");
            *(void **)&ir.CompatibilityFlags = dlsym(h, "IRCompilerSetCompatibilityFlags");
            *(void **)&ir.MinimumFamily = dlsym(h, "IRCompilerSetMinimumGPUFamily");
            // C++ entries of the converter D3DMetal ships, by their mangled names.
            *(void **)&ir.Yield = dlsym(h, "_Z21IRCompilerEnableYieldP10IRCompilerb17DXIL2AIRYieldModett");
            *(void **)&ir.GloballyCoherent = dlsym(h, "_Z33IRCompilerSupportGloballyCoherentP10IRCompilerb");
            *(void **)&ir.FP64Emulation = dlsym(h, "_Z29IRCompilerEnableFP64EmulationP10IRCompilerb");
            *(void **)&ir.FloatToUnorm = dlsym(h, "_Z27IRCompilerPatchFloatToUnormP10IRCompilerb");
            *(void **)&ir.PayloadReadWA = dlsym(h, "_Z32IRCompilerEnableGOSPayloadReadWAP10IRCompilerb");
            *(void **)&ir.ShaderDetection = dlsym(h, "_Z31IRCompilerEnableShaderDetectionP10IRCompilerb");
        }
        // Last: the other calls test this one to know the table is whole.
        SYM(CompilerCreate, "IRCompilerCreate")
#undef SYM
    }
    pthread_mutex_unlock(&converter_lock);
    return ok;
}

// The converter's compatibility flags. Bounds check 1 (below Apple 10 unless WINMAC_METAL_BOUNDS), positions inf to NaN 2,
// minimum LOD clamp 4, LOD bias 8 (below Apple 10), position invariance 16,
// sample NaN to zero 32 (below Apple 10), D3DMetal's 0x80 and 0x100 (below
// Apple 10), and 0x600.
// mac: WINMAC_METAL_NATIVE_SAMPLES=1 keeps sample NaN
// to zero (32) on Apple 10 too (the layer then also leaves biased compute
// samples to the converter); off until measured. WINMAC_METAL_IR_FLAGS (a
// number, 0x... allowed) replaces the whole set, for diagnostics. The IR cache
// keys on the flags (ir_cache_key).
static uint64_t ir_compat_flags(void)
{
    static int native_samples = -1;
    if (native_samples < 0) {
        const char *e = getenv("WINMAC_METAL_NATIVE_SAMPLES");
        native_samples = e && strcmp(e, "1") == 0;
    }
    const char *forced = getenv("WINMAC_METAL_IR_FLAGS");
    if (forced && forced[0]) return (uint64_t)strtoull(forced, NULL, 0);
    int family = gpu_family;
    uint64_t flags = 1 | 2 | 4 | 16 | 0x80 | 0x600;
    // 0x100 stays off on Apple 7/8/9: there it gave flat-colour panels and a
    // black world (zeroed deferred lighting) on an M3 Max.
    if (family < 1010) flags |= 32;
    if (!native_lod_bias_on()) flags |= 8;
    if (native_samples) flags |= 32;
    // mac: no bounds checks on Apple 10; WINMAC_METAL_BOUNDS=1 keeps them. On a
    // 16 GB M5 with hardware rays, street walk at 960x544: GPU 64.7 to 62 ms a frame, 15.2 to 15.4-15.5 fps, the
    // tenth percentile 13.0-13.6 to 14.1-14.7; no GPU errors in six runs. Apple 7 to 9 keep them.
    static int bounds = -1;
    if (bounds < 0) { const char *e = getenv("WINMAC_METAL_BOUNDS"); bounds = e ? strcmp(e, "0") != 0 : family < 1010; }
    if (!bounds) flags &= ~(uint64_t)1;
    // mac: WINMAC_NAN_BITS=1 leaves 0x200 (DisableNanInfOptimization) out, so the converter optimises as if no
    // value were a NaN or an infinity. The translation then makes its NaN tests on the bits
    // (winmac_shader::emit::Options::nan_bits), which that optimisation cannot fold. M5 Pro, hardware rays, full
    // crowds: GPU the same by day, 0.5-0.7 ms less a frame by night.
    static int nan_bits = -1;
    if (nan_bits < 0) { const char *e = getenv("WINMAC_NAN_BITS"); nan_bits = e && strcmp(e, "1") == 0; }
    if (nan_bits) flags &= ~(uint64_t)0x200;
    return flags;
}

static int ir_yield_enabled(void)
{
    static int on = -1;
    if (on < 0) {
        const char *e = getenv("WINMAC_METAL_IR_YIELD");
        if (e && e[0]) on = strcmp(e, "0") != 0;
        else on = (gpu_family == 1009 || gpu_family == 1010);
    }
    return on;
}

// Configure the shader converter with bounds checks, loop yield on Apple 9/10,
// globally coherent views, FP64 emulation, and family workarounds for the
// highest GPU family supported by the device (up to Apple 10).
static void configure(IRCompiler *compiler)
{
    int family = gpu_family;
    int yield = ir_yield_enabled();
    uint64_t flags = ir_compat_flags();
    if (ir.CompatibilityFlags) ir.CompatibilityFlags(compiler, flags);
    if (ir.MinimumFamily) ir.MinimumFamily(compiler, family);
    if (ir.Yield) ir.Yield(compiler, yield, yield ? 3 : 0, yield ? 128 : 0, yield ? 2048 : 0);
    if (ir.GloballyCoherent) ir.GloballyCoherent(compiler, 1);
    if (ir.FP64Emulation) ir.FP64Emulation(compiler, 1);
    if (ir.FloatToUnorm) ir.FloatToUnorm(compiler, 1);
    if (ir.PayloadReadWA) ir.PayloadReadWA(compiler, 1);
    if (ir.ShaderDetection) ir.ShaderDetection(compiler, family >= 1008);
}

// How convert() takes a program: by itself, or as one of the converter's
// geometry emulation: a vertex program feeding a geometry program (its
// object function) or the geometry program (a mesh function).
enum { PLAIN = 0, EMULATED_VERTEX = 1, EMULATED_GEOMETRY = 2 };

// The attribute index the converter gave vertex input `name` (its
// "vertex_inputs" entry's "index"), or -1 if the program reads no such input.
static long vertex_input_index(NSString *json, const char *name)
{
    const char *text = json.UTF8String;
    const char *start = text ? strstr(text, "\"vertex_inputs\":[") : NULL;
    if (!start) return -1;
    const char *end = strchr(start, ']');
    char key[64];
    snprintf(key, sizeof(key), "\"name\":\"%s\"", name);
    const char *at = strstr(start, key);
    if (!at || (end && at > end)) return -1;
    const char *object = at;
    while (object > start && *object != '{') object--;
    const char *index = strstr(object, "\"index\":");
    return index && index < at ? strtol(index + 8, NULL, 10) : -1;
}

// "name":number in a reflection's text, else `otherwise`.
static long number(NSString *json, const char *name, long otherwise)
{
    const char *text = json.UTF8String;
    char key[96];
    snprintf(key, sizeof(key), "\"%s\":", name);
    const char *at = text ? strstr(text, key) : NULL;
    long value;
    return at && sscanf(at + strlen(key), "%ld", &value) == 1 ? value : otherwise;
}

static NSString *ir_cache_key(u64 dxil, u64 len, int mode, int dual)
{
    CC_SHA256_CTX ctx;
    CC_SHA256_Init(&ctx);
    // The converter's flags too: a library converted with other flags is another library.
    uint64_t flags = ir_compat_flags();
    int def_yield = (gpu_family == 1009 || gpu_family == 1010);
    if (ir_yield_enabled() != def_yield) flags ^= (1ull << 63);
    uint32_t hdr[5] = {(uint32_t)mode, (uint32_t)dual, (uint32_t)gpu_family, (uint32_t)flags, (uint32_t)(flags >> 32)};
    CC_SHA256_Update(&ctx, hdr, sizeof(hdr));
    CC_SHA256_Update(&ctx, (const void *)(uintptr_t)dxil, (CC_LONG)len);
    unsigned char digest[CC_SHA256_DIGEST_LENGTH];
    CC_SHA256_Final(digest, &ctx);
    char hex[CC_SHA256_DIGEST_LENGTH * 2 + 1];
    static const char d[] = "0123456789abcdef";
    for (int i = 0; i < CC_SHA256_DIGEST_LENGTH; i++) {
        hex[i * 2] = d[digest[i] >> 4];
        hex[i * 2 + 1] = d[digest[i] & 15];
    }
    hex[CC_SHA256_DIGEST_LENGTH * 2] = 0;
    return [NSString stringWithUTF8String:hex];
}

#include "msc-pool.h"

static id<MTLLibrary> ir_load_file(NSString *path, uint32_t magic, NSString **out_entry, NSString **out_reflected)
{
    NSData *blob = [NSData dataWithContentsOfFile:path];
    if (blob.length < 16) return nil;
    const uint8_t *p = (const uint8_t *)blob.bytes;
    uint32_t h[4];
    memcpy(h, p, 16);
    if (h[0] != magic || (size_t)16 + h[1] + h[2] + h[3] != blob.length || h[1] == 0 || h[3] == 0) return nil;
    NSString *e_str = [[NSString alloc] initWithBytes:p + 16 length:h[1] encoding:NSUTF8StringEncoding];
    NSString *j_str = h[2] ? [[NSString alloc] initWithBytes:p + 16 + h[1] length:h[2] encoding:NSUTF8StringEncoding] : nil;
    dispatch_data_t data = dispatch_data_create(p + 16 + h[1] + h[2], h[3], NULL, DISPATCH_DATA_DESTRUCTOR_DEFAULT);
    NSError *lib_err = nil;
    id<MTLLibrary> lib = [device newLibraryWithData:data error:&lib_err];
    if (!lib || !e_str) return nil;
    *out_entry = e_str;
    *out_reflected = j_str;
    return lib;
}

// Converts one DXIL container (carrying its root signature) to a Metal
// function; with `json`, the converter's reflection as text. The emulated
// programs are specialized with the vertex program's output size,
// `*vertex_output` (the vertex program sets it). A pixel program for
// dual-source blending (`dual`) writes its second target as the first
// target's second source. Uses an in-memory and on-disk IR cache with
// single-flight deduplication; only cache misses invoke `libmetalirconverter`
// (via multi-process pool in prebuild mode, or in-process on a reusable 16 MiB stack).
static id<MTLFunction> convert_as_ex(u64 dxil, u64 len, int mode, long *vertex_output, int dual,
                                     char *err, size_t errlen, NSString **json, struct converted_fn *out_fn)
{
    static const uint32_t IR_MAGIC = 0x564D4952u; // "VMIR"
    NSString *key = ir_cache_key(dxil, len, mode, dual);
    id<MTLLibrary> library = nil;
    NSString *entry = nil, *reflected = nil;

    // 1. In-memory IR cache lookup.
    os_unfair_lock_lock(&ir_cache_lock);
    NSArray *cached = ir_cache[key];
    os_unfair_lock_unlock(&ir_cache_lock);
    if (cached) {
        library = cached[0];
        entry = cached[1];
        NSString *r = cached[2];
        reflected = r.length ? r : nil;
    }

    // Single-flight guard for concurrent misses of the same key.
    int owns_inflight = 0;
    if (!library) {
        pthread_mutex_lock(&ir_inflight_lock);
        if (!ir_inflight) ir_inflight = [NSMutableSet new];
        while ([ir_inflight containsObject:key]) {
            pthread_cond_wait(&ir_inflight_cv, &ir_inflight_lock);
        }
        os_unfair_lock_lock(&ir_cache_lock);
        NSArray *cached2 = ir_cache[key];
        os_unfair_lock_unlock(&ir_cache_lock);
        if (cached2) {
            library = cached2[0];
            entry = cached2[1];
            NSString *r = cached2[2];
            reflected = r.length ? r : nil;
        } else {
            [ir_inflight addObject:key];
            owns_inflight = 1;
        }
        pthread_mutex_unlock(&ir_inflight_lock);
    }

    // 2. On-disk IR cache lookup (primary dir, then sibling fallback dirs).
    NSString *ir_name = [key stringByAppendingString:@".ir"];
    NSString *file_path = (!library && ir_cache_dir) ? [ir_cache_dir stringByAppendingPathComponent:ir_name] : nil;
    if (!library && file_path) {
        id<MTLLibrary> lib = ir_load_file(file_path, IR_MAGIC, &entry, &reflected);
        if (lib) {
            library = lib;
            os_unfair_lock_lock(&ir_cache_lock);
            ir_cache[key] = @[library, entry, reflected ?: @""];
            os_unfair_lock_unlock(&ir_cache_lock);
        }
    }
    if (!library && ir_fallback_dirs) {
        for (NSString *fb_dir in ir_fallback_dirs) {
            NSString *fb_path = [fb_dir stringByAppendingPathComponent:ir_name];
            id<MTLLibrary> lib = ir_load_file(fb_path, IR_MAGIC, &entry, &reflected);
            if (lib) {
                library = lib;
                os_unfair_lock_lock(&ir_cache_lock);
                ir_cache[key] = @[library, entry, reflected ?: @""];
                os_unfair_lock_unlock(&ir_cache_lock);
                if (file_path && external_cache_path(file_path)) {
                    (void)link(fb_path.UTF8String, file_path.UTF8String);
                }
                break;
            }
        }
    }

    // 3. Cache miss: run Apple's DXIL-to-Metal-IR converter.
    if (!library && only_cached) {
        ir_inflight_release(key, owns_inflight);
        not_cached = 1;
        snprintf(err, errlen, "not in the IR cache");
        return nil;
    }
    if (!library) {
        NSMutableData *bytes = nil;
        int yield_on = ir_yield_enabled();
        int pool_rc = msc_pool_convert(dxil, len, mode, dual, gpu_family, yield_on, ir_compat_flags(),
                                       &bytes, &entry, &reflected, err, errlen);
        if (pool_rc == 0) {
            ir_inflight_release(key, owns_inflight);
            return nil;
        }
        if (pool_rc < 0) {
            if (!load_converter(err, errlen)) {
                ir_inflight_release(key, owns_inflight);
                return nil;
            }
            convert_enter();
            IRCompiler *compiler = ir.CompilerCreate();
            configure(compiler);
            if (dual) {
                if (!ir.DualSource) {
                    snprintf(err, errlen, "this converter has no dual-source blending");
                    ir.CompilerDestroy(compiler);
                    convert_leave();
                    ir_inflight_release(key, owns_inflight);
                    return nil;
                }
                ir.DualSource(compiler, 1);
            }
            if (mode != PLAIN) {
                if (!ir.EnableEmulation || !ir.HasGeometryShader || !ir.InputTopology) {
                    snprintf(err, errlen, "this converter has no geometry emulation");
                    ir.CompilerDestroy(compiler);
                    convert_leave();
                    ir_inflight_release(key, owns_inflight);
                    return nil;
                }
                ir.EnableEmulation(compiler, true);
                if (mode == EMULATED_VERTEX) {
                    ir.HasGeometryShader(compiler, true);
                    ir.InputTopology(compiler, 3);
                }
            }
            IRObject *in = ir.ObjectCreateFromDXIL((const uint8_t *)(uintptr_t)dxil, len, 0);
            __block IRError *e = NULL;
            __block IRObject *out = NULL;
            if (in) {
                on_big_stack(^{
                    out = ir.CompileAndLink(compiler, NULL, in, &e);
                });
            }
            if (!out) {
                snprintf(err, errlen, "the converter refused it (error %u)", e ? ir.ErrorCode(e) : 0);
                if (e) ir.ErrorDestroy(e);
                if (in) ir.ObjectDestroy(in);
                ir.CompilerDestroy(compiler);
                convert_leave();
                ir_inflight_release(key, owns_inflight);
                return nil;
            }
            int stage = ir.ObjectStage(out);
            IRMetalLibBinary *lib = ir.LibCreate();
            if (ir.ObjectLib(out, stage, lib)) {
                bytes = [NSMutableData dataWithLength:ir.LibSize(lib)];
                ir.LibBytes(lib, bytes.mutableBytes);
            }
            entry = @"main";
            IRShaderReflection *r = ir.ReflCreate();
            if (ir.ObjectRefl(out, stage, r)) {
                if (ir.ReflEntry(r)) entry = [NSString stringWithUTF8String:ir.ReflEntry(r)];
                const char *text = ir.ReflJSON(r);
                if (text) {
                    reflected = [NSString stringWithUTF8String:text];
                    ir.ReflReleaseString(text);
                }
            }
            ir.ReflDestroy(r);
            ir.LibDestroy(lib);
            ir.ObjectDestroy(out);
            ir.ObjectDestroy(in);
            ir.CompilerDestroy(compiler);
            convert_leave();
            if (!bytes) {
                snprintf(err, errlen, "no metallib for stage %d", stage);
                ir_inflight_release(key, owns_inflight);
                return nil;
            }
        }
        NSError *lib_err = nil;
        dispatch_data_t data = dispatch_data_create(bytes.bytes, bytes.length, NULL, DISPATCH_DATA_DESTRUCTOR_DEFAULT);
        library = [device newLibraryWithData:data error:&lib_err];
        if (!library) {
            snprintf(err, errlen, "newLibraryWithData: %s", lib_err.localizedDescription.UTF8String ?: "?");
            ir_inflight_release(key, owns_inflight);
            return nil;
        }
        os_unfair_lock_lock(&ir_cache_lock);
        ir_cache[key] = @[library, entry, reflected ?: @""];
        os_unfair_lock_unlock(&ir_cache_lock);
        if (file_path && external_cache_path(file_path)) {
            NSData *e_data = [entry dataUsingEncoding:NSUTF8StringEncoding];
            NSData *j_data = reflected ? [reflected dataUsingEncoding:NSUTF8StringEncoding] : [NSData data];
            uint32_t h[4] = {IR_MAGIC, (uint32_t)e_data.length, (uint32_t)j_data.length, (uint32_t)bytes.length};
            NSMutableData *out_blob = [NSMutableData dataWithCapacity:16 + e_data.length + j_data.length + bytes.length];
            [out_blob appendBytes:h length:16];
            [out_blob appendData:e_data];
            [out_blob appendData:j_data];
            [out_blob appendData:bytes];
            NSString *tmp = [NSString stringWithFormat:@"%@.tmp.%d.%llu", file_path, (int)getpid(), (u64)(uintptr_t)pthread_self()];
            if ([out_blob writeToFile:tmp atomically:NO]) {
                rename(tmp.UTF8String, file_path.UTF8String);
            } else {
                unlink(tmp.UTF8String);
            }
        }
    }
    ir_inflight_release(key, owns_inflight);

    if (json) *json = reflected;
    NSError *error = nil;
    if (mode == PLAIN) {
        id<MTLFunction> function = [library newFunctionWithName:entry];
        if (!function) snprintf(err, errlen, "no function: %s", error.localizedDescription.UTF8String ?: "");
        if (out_fn && function) {
            out_fn->fn = function;
            out_fn->lib = library;
            out_fn->entry = entry;
            out_fn->constants = nil;
        }
        return function;
    }
    if (mode == EMULATED_VERTEX) {
        *vertex_output = number(reflected, "vertex_output_size_in_bytes", 0);
        entry = [entry stringByAppendingString:@".dxil_irconverter_object_shader"];
    }
    MTLFunctionConstantValues *constants = [MTLFunctionConstantValues new];
    bool tessellation = false;
    int size = (int)*vertex_output;
    [constants setConstantValue:&tessellation type:MTLDataTypeBool withName:@"tessellationEnabled"];
    [constants setConstantValue:&size type:MTLDataTypeInt withName:@"vertex_shader_output_size_fc"];
    id<MTLFunction> function = [library newFunctionWithName:entry constantValues:constants error:&error];
    if (!function) snprintf(err, errlen, "no %s: %s", entry.UTF8String, error.localizedDescription.UTF8String ?: "");
    if (out_fn && function) {
        out_fn->fn = function;
        out_fn->lib = library;
        out_fn->entry = entry;
        out_fn->constants = constants;
    }
    return function;
}

static id<MTLFunction> convert_as(u64 dxil, u64 len, int mode, long *vertex_output, int dual, char *err, size_t errlen, NSString **json)
{
    return convert_as_ex(dxil, len, mode, vertex_output, dual, err, errlen, json, NULL);
}

static id<MTLFunction> convert(u64 dxil, u64 len, char *err, size_t errlen, NSString **json)
{
    return convert_as_ex(dxil, len, PLAIN, NULL, 0, err, errlen, json, NULL);
}

// "name":[x,y,z] in a reflection's text, into `out`.
static void three(NSString *json, const char *name, u64 *out)
{
    const char *text = json.UTF8String;
    char key[64];
    snprintf(key, sizeof(key), "\"%s\":[", name);
    const char *at = text ? strstr(text, key) : NULL;
    unsigned x = 0, y = 0, z = 0;
    if (at && sscanf(at + strlen(key), "%u,%u,%u", &x, &y, &z) == 3) {
        out[0] = x;
        out[1] = y;
        out[2] = z;
    }
}

// 6: a compute pipeline from a DXIL container that carries its root
// signature; `threads` is its thread-group size.
struct pipeline_args { u64 kind, dxil, len, ok, handle, threads_x, threads_y, threads_z, convert_us, build_us; char err[256]; };
// The blit option that moves a combined depth-stencil texture's depth plane
// to or from a buffer (Metal refuses such a blit without one); none for any
// other texture (WINMAC_METAL_DEPTH_PLANE_COPY).
static MTLBlitOption depth_plane_option(id<MTLTexture> t)
{
    switch (t.pixelFormat) {
    case MTLPixelFormatDepth32Float_Stencil8:
    case MTLPixelFormatDepth24Unorm_Stencil8:
        return MTLBlitOptionDepthFromDepthStencil;
    default:
        return MTLBlitOptionNone;
    }
}

// WINMAC_METAL_CONCURRENT_PIPES=<fnv,fnv,...> (the FNV-1a hashes `WINMAC_METAL_GPU_TIMES=1` logs for each
// compute pipeline): runs of dispatches of these pipelines go to a concurrent encoder instead of the serial one
// (their dispatches may overlap; the title's own barriers still apply, and the encoders stay ordered by fences).
// Only for pipelines whose dispatches write independent cells; off by default.
// A released handle's address is reused by later objects, so release drops it from the list.
static u64 conc_handles[64];
static int conc_n;
static os_unfair_lock conc_lock = OS_UNFAIR_LOCK_INIT;
static int conc_pipe(u64 handle)
{
    int found = 0;
    os_unfair_lock_lock(&conc_lock);
    for (int i = 0; i < conc_n; i++) if (conc_handles[i] == handle) found = 1;
    os_unfair_lock_unlock(&conc_lock);
    return found;
}
static void conc_drop(u64 handle)
{
    if (!conc_n) return;
    os_unfair_lock_lock(&conc_lock);
    for (int i = 0; i < conc_n; i++) if (conc_handles[i] == handle) { conc_handles[i] = conc_handles[--conc_n]; break; }
    os_unfair_lock_unlock(&conc_lock);
}

#include "hair-exchange.h"

static NTSTATUS make_pipeline(void *p)
{
    struct pipeline_args *a = p;
    only_cached = (a->kind & ONLY_CACHED) != 0;
    int warm_ir = (a->kind & WARM_IR_ONLY) != 0;
    not_cached = 0;
    a->kind &= ~(ONLY_CACHED | WARM_IR_ONLY);
    if (a->kind != 0) {
        SAY(a->err, "pipeline kind %llu: use the graphics entry", a->kind);
        return 0;
    }
    @autoreleasepool {
        u64 t = now_ns();
        NSString *json = nil;
        struct converted_fn cfn = {0};
        id<MTLFunction> function = convert_as_ex(a->dxil, a->len, PLAIN, NULL, 0, a->err, sizeof(a->err), &json, &cfn);
        a->convert_us = (now_ns() - t) / 1000;
        if (!function) {
            a->ok = not_cached ? 2 : 0;
            return 0;
        }
        if (warm_ir) {
            a->handle = 0;
            a->ok = 1;
            return 0;
        }
        three(json, "tg_size", &a->threads_x);
        t = now_ns();
        NSError *error = nil;
        id<MTLComputePipelineState> pipeline = nil;
        if (@available(macOS 26.0, *)) {
            if (!prebuild_mode() && a->len == 281460 && a->threads_x == 8 && a->threads_y == 8 && a->threads_z == 1) {
                pipeline = exchangePipeline((const void *)(uintptr_t)a->dxil);
                // A cache-only probe must leave the variant pending for first use.
                if (not_cached) {
                    a->ok = 2;
                    return 0;
                }
            }
        }
        u64 tx = a->threads_x, ty = a->threads_y ? a->threads_y : 1, tz = a->threads_z ? a->threads_z : 1;
        u64 cthreads = tx * ty * tz;
        int mtl4_transient_fail = 0;
#if WINMAC_HAVE_MTL4
        if (!pipeline && mtl4_compiler_active && mtl4_compilers[ARCHIVE_KIND_COMPUTE][0]) {
            if (@available(macOS 26.0, *)) {
                MTL4ComputePipelineDescriptor *d4 = [MTL4ComputePipelineDescriptor new];
                d4.computeFunctionDescriptor = mtl4_fn_desc(&cfn);
                if (cthreads > 0 && cthreads <= 1024) {
                    d4.maxTotalThreadsPerThreadgroup = (NSUInteger)cthreads;
                    if ((cthreads & 31) == 0) d4.threadGroupSizeIsMultipleOfThreadExecutionWidth = YES;
                }
                apply_compute_hints(d4, tx, ty, tz);
                int has_arc = use_mtl4_archive_kind(ARCHIVE_KIND_COMPUTE);
                if (has_arc) pipeline = mtl4_lookup_compute_archive(d4);
                if (pipeline) {
                    atomic_fetch_add(&archive_hits, 1);
                } else {
                    if (has_arc) atomic_fetch_add(&archive_misses, 1);
                    MTL4CompilerTaskOptions *opts4 = mtl4_lookup_options(ARCHIVE_KIND_COMPUTE);
                    __block int compiled_slot = 0;
                    __block u64 dirty_after = 0;
                    pipeline = compile_with_retry("compute-mtl4", &error, ^id(NSError **e) {
                        int s = mtl4_acquire_slot_rdlock(ARCHIVE_KIND_COMPUTE);
                        id<MTL4Compiler> comp4 = mtl4_compilers[ARCHIVE_KIND_COMPUTE][s];
                        id<MTLComputePipelineState> pso = [comp4 newComputePipelineStateWithDescriptor:d4 compilerTaskOptions:opts4 error:e];
                        if (pso && mtl4_serializers[ARCHIVE_KIND_COMPUTE][s]) {
                            compiled_slot = s;
                            dirty_after = atomic_fetch_add_explicit(&mtl4_slot_dirty[ARCHIVE_KIND_COMPUTE][s], 1, memory_order_acq_rel) + 1;
                        }
                        pthread_rwlock_unlock(&mtl4_slot_rwlock[ARCHIVE_KIND_COMPUTE][s]);
                        return pso;
                    });
                    if (pipeline) {
                        atomic_fetch_add(&archive_added, 1);
                        if (dirty_after) schedule_mtl4_archive_flush(ARCHIVE_KIND_COMPUTE, compiled_slot, dirty_after);
                    } else if (is_transient_compiler_error(error)) {
                        mtl4_transient_fail = 1;
                    } else {
                        static _Atomic u64 mtl4_c_fb;
                        if (atomic_fetch_add(&mtl4_c_fb, 1) < 8)
                            fprintf(stderr, "winmac_metal: MTL4Compiler compute failed (%s); falling back to Metal 3\n",
                                    error.localizedDescription.UTF8String ?: "?");
                        error = nil;
                    }
                }
            }
        }
#endif
        if (!pipeline && !mtl4_transient_fail) {
            MTLComputePipelineDescriptor *cd = [MTLComputePipelineDescriptor new];
            cd.computeFunction = function;
            if (cthreads > 0 && cthreads <= 1024) {
                cd.maxTotalThreadsPerThreadgroup = (NSUInteger)cthreads;
                if ((cthreads & 31) == 0) cd.threadGroupSizeIsMultipleOfThreadExecutionWidth = YES;
            }
            apply_compute_hints(cd, tx, ty, tz);
            if (!mtl4_compiler_active && use_binary_archive_kind(ARCHIVE_KIND_COMPUTE)) {
                cd.binaryArchives = read_archives_by_kind[ARCHIVE_KIND_COMPUTE];
                pipeline = [device newComputePipelineStateWithDescriptor:cd options:MTLPipelineOptionFailOnBinaryArchiveMiss reflection:nil error:nil];
            }
            if (pipeline) {
                atomic_fetch_add(&archive_hits, 1);
            } else {
                if (!mtl4_compiler_active && use_binary_archive_kind(ARCHIVE_KIND_COMPUTE)) atomic_fetch_add(&archive_misses, 1);
                cd.binaryArchives = nil;
                if (!mtl4_compiler_active && prebuild_mode() && archive_write_enabled()) {
                    if (!prebuild_archive_add(ARCHIVE_KIND_COMPUTE, "compute",
                        ^BOOL(id<MTLBinaryArchive> wa, NSError **e) {
                            return [wa addComputePipelineFunctionsWithDescriptor:cd error:e];
                        }, &error)) {
                        SAY(a->err, "pipeline: %s", error.localizedDescription.UTF8String ?: "?");
                        return 0;
                    }
                    a->build_us = (now_ns() - t) / 1000;
                    a->handle = 0;
                    a->ok = 1;
                    return 0;
                }
                pipeline = compile_with_retry("compute", &error, ^id(NSError **e) {
                    return [device newComputePipelineStateWithDescriptor:cd options:MTLPipelineOptionNone reflection:nil error:e];
                });
                if (pipeline && !mtl4_compiler_active) {
                    atomic_fetch_add(&archive_added, 1);
                    enqueue_archive_add(ARCHIVE_KIND_COMPUTE, ^(id<MTLBinaryArchive> wa, NSString *wp) {
                        NSError *e = nil;
                        if (![wa addComputePipelineFunctionsWithDescriptor:cd error:&e])
                            archive_warn(&archive_add_failures, "compute pipeline registration", wp, e.localizedDescription.UTF8String);
                    });
                }
            }
        }
        a->build_us = (now_ns() - t) / 1000;
        if (!pipeline) {
            SAY(a->err, "pipeline: %s", error.localizedDescription.UTF8String ?: "?");
            return 0;
        }
        if (mtl4_compiler_active && prebuild_mode()) {
            a->handle = 0;
            a->ok = 1;
            return 0;
        }
        a->handle = hand_out(pipeline);
        const char *conc_list = getenv("WINMAC_METAL_CONCURRENT_PIPES");
        const char *shadow = a->len == 3860 && a->threads_x == 8 && a->threads_y == 8 &&
                             a->threads_z == 1 ? getenv("WINMAC_SHADOW_26") : NULL;
        BOOL blur = shadow && !strcmp(shadow, "1");
        if (blur || conc_list || getenv("WINMAC_METAL_GPU_TIMES")) {
            u64 h = 1469598103934665603ull;
            for (u64 i = 0; i < a->len; i++) h = (h ^ ((const unsigned char *)(uintptr_t)a->dxil)[i]) * 1099511628211ull;
            if (blur) shadowPrepare(device, a->handle, h);
            if (getenv("WINMAC_METAL_GPU_TIMES"))
                fprintf(stderr, "winmac_metal: compute pipeline %#llx dxil %llu bytes fnv %016llx\n", a->handle, a->len, h);
            char hex[17];
            snprintf(hex, sizeof hex, "%016llx", h);
            if (conc_list && strcasestr(conc_list, hex) && conc_n < 64) {
                os_unfair_lock_lock(&conc_lock);
                conc_handles[conc_n++] = a->handle;
                os_unfair_lock_unlock(&conc_lock);
                fprintf(stderr, "winmac_metal: pipeline %#llx (fnv %s) dispatches concurrently (WINMAC_METAL_CONCURRENT_PIPES)\n", a->handle, hex);
            }
        }
        a->ok = 1;
    }
    return 0;
}

// 12: a render pipeline: kind 1, a vertex and a fragment program; kind 2, a
// mesh and a fragment program (no object stage); kind 3, a vertex, a
// geometry and a fragment program, through the converter's geometry
// emulation (the vertex program as an object function, the geometry
// program as a mesh function). `fragment` may be 0 (depth only). Formats are MTLPixelFormat values; each `blend` word packs
// one target's state: enabled (bit 0), source and destination factors and
// operation for colour (bits 1-5, 6-10, 11-13) and alpha (14-18, 19-23,
// 24-26), and the MTLColorWriteMask (27-30). `topology` is the input
// MTLPrimitiveTopologyClass of a vertex pipeline. `threads` returns a mesh
// program's thread-group size; for kind 3, the vertices an object thread
// group runs (whole triangles whose outputs fit the payload), the input
// triangles a mesh thread group takes and the geometry program's instances.
// A vertex input of an input layout: the converter's name for it (the
// semantic in lower case and its index), MTLVertexFormat, byte offset, the
// title's vertex buffer slot, per instance, instance step rate.
struct vertex_input { char name[40]; u64 format, offset, slot, instanced, step_rate; };
struct graphics_args {
    u64 kind, first, first_len, geometry, geometry_len, fragment, fragment_len;
    u64 colors[8], depth, stencil, samples, alpha_to_coverage, topology, blend[8];
    u64 inputs;
    struct vertex_input input[16];
    u64 ok, handle, threads[3], convert_us, build_us;
    char err[256];
};
// Premultiplied RGBA over a loaded target: one, one minus source alpha,
// add, for both colour and alpha. This says nothing about the shader's identity.
static BOOL fg_composite_blend(const struct graphics_args *a)
{
    if (a->kind != 1 || !a->fragment || a->depth || a->stencil || a->samples != 1 || a->alpha_to_coverage)
        return NO;
    for (int i = 1; i < 8; ++i) if (a->colors[i]) return NO;
    const u64 over = 1 | (MTLBlendFactorOne << 1) | (MTLBlendFactorOneMinusSourceAlpha << 6)
        | (MTLBlendFactorOne << 14) | (MTLBlendFactorOneMinusSourceAlpha << 19)
        | ((u64)MTLColorWriteMaskAll << 27);
    return a->colors[0] == MTLPixelFormatRGBA8Unorm && a->blend[0] == over;
}

#if WINMAC_HAVE_MTL4
API_AVAILABLE(macos(26.0))
static void mtl4_fill_color_attachments(MTL4RenderPipelineColorAttachmentDescriptorArray *colors, const struct graphics_args *a)
{
    for (int i = 0; i < 8; i++) {
        if (!a->colors[i]) continue;
        MTL4RenderPipelineColorAttachmentDescriptor *c = colors[i];
        u64 b = a->blend[i];
        c.pixelFormat = (MTLPixelFormat)a->colors[i];
        c.blendingState = (b & 1) ? MTL4BlendStateEnabled : MTL4BlendStateDisabled;
        c.sourceRGBBlendFactor = (MTLBlendFactor)(b >> 1 & 31);
        c.destinationRGBBlendFactor = (MTLBlendFactor)(b >> 6 & 31);
        c.rgbBlendOperation = (MTLBlendOperation)(b >> 11 & 7);
        c.sourceAlphaBlendFactor = (MTLBlendFactor)(b >> 14 & 31);
        c.destinationAlphaBlendFactor = (MTLBlendFactor)(b >> 19 & 31);
        c.alphaBlendOperation = (MTLBlendOperation)(b >> 24 & 7);
        c.writeMask = (MTLColorWriteMask)(b >> 27 & 15);
    }
}
#endif
#include "wire-overlay.h"
#include "cones-smooth.h"
static NTSTATUS make_graphics(void *p)
{
    struct graphics_args *a = p;
    only_cached = (a->kind & ONLY_CACHED) != 0;
    not_cached = 0;
    int wire = (a->kind & WIRE_OVERLAY) != 0;
    a->kind &= ~(ONLY_CACHED | WIRE_OVERLAY);
    @autoreleasepool {
        u64 t = now_ns();
        NSString *json = nil;
        long vertex_output = 0;
        struct converted_fn first_fn = {0}, geom_fn = {0}, frag_fn = {0};
        id<MTLFunction> first = a->kind == 3
            ? convert_as_ex(a->first, a->first_len, EMULATED_VERTEX, &vertex_output, 0, a->err, sizeof(a->err), NULL, &first_fn)
            : convert_as_ex(a->first, a->first_len, PLAIN, NULL, 0, a->err, sizeof(a->err), &json, &first_fn);
        // WINMAC_WIRE_OVERLAY: the title's vertex or mesh program with the coverage fragment program.
        if (wire) {
            if (!first || (a->kind != 1 && a->kind != 2)) {
                if (first) SAY(a->err, "wire overlay: graphics kind %llu", a->kind);
                a->ok = not_cached ? 2 : 0;
                return 0;
            }
            if (a->kind == 2) three(json, "num_threads", a->threads);
            id<MTLRenderPipelineState> pipeline = wire_overlay_pipeline(first, a->kind == 2, a->topology, a->threads,
                                                                        a->colors, a->blend, a->err, sizeof(a->err));
            a->convert_us = (now_ns() - t) / 1000;
            if (!pipeline) return 0;
            a->handle = hand_out(pipeline);
            a->ok = 1;
            return 0;
        }
        id<MTLFunction> geometry = first && a->kind == 3
            ? convert_as_ex(a->geometry, a->geometry_len, EMULATED_GEOMETRY, &vertex_output, 0, a->err, sizeof(a->err), &json, &geom_fn)
            : nil;
        // Dual-source blending: the first target's blending reads the
        // second source (MTLBlendFactorSource1Color to
        // OneMinusSource1Alpha, 15 to 18).
        static const int factors_at[] = {1, 6, 14, 19};
        int dual = 0;
        for (int i = 0; i < 4 && (a->blend[0] & 1); i++) {
            u64 factor = a->blend[0] >> factors_at[i] & 31;
            dual |= factor >= 15 && factor <= 18;
        }
        id<MTLFunction> fragment = first && (a->kind != 3 || geometry) && a->fragment
            ? convert_as_ex(a->fragment, a->fragment_len, PLAIN, NULL, dual, a->err, sizeof(a->err), NULL, &frag_fn) : nil;
        a->convert_us = (now_ns() - t) / 1000;
        if (!first || (a->kind == 3 && !geometry) || (a->fragment && !fragment)) {
            a->ok = not_cached ? 2 : 0;
            return 0;
        }
            t = now_ns();
            NSError *error = nil;
            id<MTLRenderPipelineState> pipeline = nil;
            void (^targets)(MTLRenderPipelineColorAttachmentDescriptorArray *) = ^(MTLRenderPipelineColorAttachmentDescriptorArray *colors) {
                for (int i = 0; i < 8; i++) {
                    if (!a->colors[i]) continue;
                    MTLRenderPipelineColorAttachmentDescriptor *c = colors[i];
                    u64 b = a->blend[i];
                    c.pixelFormat = (MTLPixelFormat)a->colors[i];
                    c.blendingEnabled = b & 1;
                    c.sourceRGBBlendFactor = (MTLBlendFactor)(b >> 1 & 31);
                    c.destinationRGBBlendFactor = (MTLBlendFactor)(b >> 6 & 31);
                    c.rgbBlendOperation = (MTLBlendOperation)(b >> 11 & 7);
                    c.sourceAlphaBlendFactor = (MTLBlendFactor)(b >> 14 & 31);
                    c.destinationAlphaBlendFactor = (MTLBlendFactor)(b >> 19 & 31);
                    c.alphaBlendOperation = (MTLBlendOperation)(b >> 24 & 7);
                    c.writeMask = (MTLColorWriteMask)(b >> 27 & 15);
                }
            };
            if (a->kind == 1) {
                MTLVertexDescriptor *vdesc = nil;
                if (a->inputs) {
                    vdesc = [MTLVertexDescriptor vertexDescriptor];
                    for (u64 i = 0; i < a->inputs && i < 16; i++) {
                        const struct vertex_input *e = &a->input[i];
                        char name[41];
                        memcpy(name, e->name, 40);
                        name[40] = 0;
                        long index = vertex_input_index(json, name);
                        if (index < 0) continue;
                        MTLVertexAttributeDescriptor *at = vdesc.attributes[11 + index];
                        at.format = (MTLVertexFormat)e->format;
                        at.offset = e->offset;
                        at.bufferIndex = 6 + e->slot;
                        MTLVertexBufferLayoutDescriptor *l = vdesc.layouts[6 + e->slot];
                        l.stride = MTLBufferLayoutStrideDynamic;
                        if (!e->instanced) {
                            l.stepFunction = MTLVertexStepFunctionPerVertex;
                        } else if (e->step_rate) {
                            l.stepFunction = MTLVertexStepFunctionPerInstance;
                            l.stepRate = e->step_rate;
                        } else {
                            l.stepFunction = MTLVertexStepFunctionConstant;
                            l.stepRate = 0;
                        }
                    }
                }
#if WINMAC_HAVE_MTL4
                if (mtl4_compiler_active && mtl4_compilers[ARCHIVE_KIND_RENDER][0]) {
                    if (@available(macOS 26.0, *)) {
                        MTL4RenderPipelineDescriptor *d4 = [MTL4RenderPipelineDescriptor new];
                        d4.vertexFunctionDescriptor = mtl4_fn_desc(&first_fn);
                        d4.fragmentFunctionDescriptor = fragment ? mtl4_fn_desc(&frag_fn) : nil;
                        mtl4_fill_color_attachments(d4.colorAttachments, a);
                        d4.rasterSampleCount = a->samples ? a->samples : 1;
                        d4.alphaToCoverageState = a->alpha_to_coverage ? MTL4AlphaToCoverageStateEnabled : MTL4AlphaToCoverageStateDisabled;
                        d4.rasterizationEnabled = YES;
                        d4.inputPrimitiveTopology = (MTLPrimitiveTopologyClass)a->topology;
                        if (vdesc) d4.vertexDescriptor = vdesc;
                        pipeline = mtl4_build_render_pipeline(ARCHIVE_KIND_RENDER, "render-mtl4", d4, &error);
                        if (pipeline && prebuild_mode()) {
                            a->build_us = (now_ns() - t) / 1000;
                            a->handle = 0;
                            a->ok = 1;
                            return 0;
                        }
                        if (!pipeline && is_transient_compiler_error(error)) {
                            a->build_us = (now_ns() - t) / 1000;
                            SAY(a->err, "pipeline: %s", error.localizedDescription.UTF8String ?: "?");
                            return 0;
                        }
                        if (!pipeline) error = nil;
                    }
                }
#endif
                if (!pipeline) {
                    MTLRenderPipelineDescriptor *d = [MTLRenderPipelineDescriptor new];
                    d.vertexFunction = first;
                    d.fragmentFunction = fragment;
                    targets(d.colorAttachments);
                    d.depthAttachmentPixelFormat = (MTLPixelFormat)a->depth;
                    d.stencilAttachmentPixelFormat = (MTLPixelFormat)a->stencil;
                    d.rasterSampleCount = a->samples ? a->samples : 1;
                    d.alphaToCoverageEnabled = a->alpha_to_coverage != 0;
                    d.inputPrimitiveTopology = (MTLPrimitiveTopologyClass)a->topology;
                    if (vdesc) d.vertexDescriptor = vdesc;
                    if (!mtl4_compiler_active && use_binary_archive_kind(ARCHIVE_KIND_RENDER)) {
                        d.binaryArchives = read_archives_by_kind[ARCHIVE_KIND_RENDER];
                        pipeline = [device newRenderPipelineStateWithDescriptor:d options:MTLPipelineOptionFailOnBinaryArchiveMiss reflection:nil error:nil];
                    }
                    if (pipeline) {
                        atomic_fetch_add(&archive_hits, 1);
                    } else {
                        if (!mtl4_compiler_active && use_binary_archive_kind(ARCHIVE_KIND_RENDER)) atomic_fetch_add(&archive_misses, 1);
                        d.binaryArchives = nil;
                        int has_color = 0;
                        for (int ci = 0; ci < 8; ci++) if (a->colors[ci] && ((a->blend[ci] >> 27) & 15)) has_color = 1;
                        if (!mtl4_compiler_active && prebuild_mode() && archive_write_enabled() && fragment && has_color) {
                            if (!prebuild_archive_add(ARCHIVE_KIND_RENDER, "render",
                                ^BOOL(id<MTLBinaryArchive> wa, NSError **e) {
                                    return [wa addRenderPipelineFunctionsWithDescriptor:d error:e];
                                }, &error)) {
                                SAY(a->err, "pipeline: %s", error.localizedDescription.UTF8String ?: "?");
                                return 0;
                            }
                            a->build_us = (now_ns() - t) / 1000;
                            a->handle = 0;
                            a->ok = 1;
                            return 0;
                        }
                        pipeline = compile_with_retry("render", &error, ^id(NSError **e) {
                            return [device newRenderPipelineStateWithDescriptor:d error:e];
                        });
                        if (pipeline && fragment && has_color && !mtl4_compiler_active) {
                            atomic_fetch_add(&archive_added, 1);
                            enqueue_archive_add(ARCHIVE_KIND_RENDER, ^(id<MTLBinaryArchive> wa, NSString *wp) {
                                NSError *e = nil;
                                if (![wa addRenderPipelineFunctionsWithDescriptor:d error:&e])
                                    archive_warn(&archive_add_failures, "render pipeline registration", wp, e.localizedDescription.UTF8String);
                            });
                        }
                    }
                }
            } else if (a->kind == 2) {
                three(json, "num_threads", a->threads);
                u64 mx = a->threads[0], my = a->threads[1] ? a->threads[1] : 1, mz = a->threads[2] ? a->threads[2] : 1;
                u64 threads = mx * my * mz;
#if WINMAC_HAVE_MTL4
                if (mtl4_compiler_active && mtl4_compilers[ARCHIVE_KIND_MESH][0]) {
                    if (@available(macOS 26.0, *)) {
                        MTL4MeshRenderPipelineDescriptor *d4 = [MTL4MeshRenderPipelineDescriptor new];
                        d4.meshFunctionDescriptor = mtl4_fn_desc(&first_fn);
                        d4.fragmentFunctionDescriptor = fragment ? mtl4_fn_desc(&frag_fn) : nil;
                        mtl4_fill_color_attachments(d4.colorAttachments, a);
                        d4.rasterSampleCount = a->samples ? a->samples : 1;
                        d4.alphaToCoverageState = a->alpha_to_coverage ? MTL4AlphaToCoverageStateEnabled : MTL4AlphaToCoverageStateDisabled;
                        d4.rasterizationEnabled = YES;
                        if (threads) {
                            d4.maxTotalThreadsPerMeshThreadgroup = threads;
                            if ((threads & 31) == 0) d4.meshThreadgroupSizeIsMultipleOfThreadExecutionWidth = YES;
                            apply_mesh_req_tpg(d4, mx, my, mz);
                        }
                        pipeline = mtl4_build_render_pipeline(ARCHIVE_KIND_MESH, "mesh-mtl4", d4, &error);
                        if (pipeline && prebuild_mode()) {
                            a->build_us = (now_ns() - t) / 1000;
                            a->handle = 0;
                            a->ok = 1;
                            return 0;
                        }
                        if (!pipeline && is_transient_compiler_error(error)) {
                            a->build_us = (now_ns() - t) / 1000;
                            SAY(a->err, "pipeline: %s", error.localizedDescription.UTF8String ?: "?");
                            return 0;
                        }
                        if (!pipeline) error = nil;
                    }
                }
#endif
                if (!pipeline) {
                    MTLMeshRenderPipelineDescriptor *d = [MTLMeshRenderPipelineDescriptor new];
                    d.meshFunction = first;
                    d.fragmentFunction = fragment;
                    targets(d.colorAttachments);
                    d.depthAttachmentPixelFormat = (MTLPixelFormat)a->depth;
                    d.stencilAttachmentPixelFormat = (MTLPixelFormat)a->stencil;
                    d.rasterSampleCount = a->samples ? a->samples : 1;
                    d.alphaToCoverageEnabled = a->alpha_to_coverage != 0;
                    if (threads) {
                        d.maxTotalThreadsPerMeshThreadgroup = threads;
                        if ((threads & 31) == 0) d.meshThreadgroupSizeIsMultipleOfThreadExecutionWidth = YES;
                        apply_mesh_req_tpg(d, mx, my, mz);
                    }
                    if (!mtl4_compiler_active && use_binary_archive_kind(ARCHIVE_KIND_MESH)) {
                        d.binaryArchives = read_archives_by_kind[ARCHIVE_KIND_MESH];
                        pipeline = [device newRenderPipelineStateWithMeshDescriptor:d options:MTLPipelineOptionFailOnBinaryArchiveMiss reflection:nil error:nil];
                    }
                    if (pipeline) {
                        atomic_fetch_add(&archive_hits, 1);
                    } else {
                        if (!mtl4_compiler_active && use_binary_archive_kind(ARCHIVE_KIND_MESH)) atomic_fetch_add(&archive_misses, 1);
                        d.binaryArchives = nil;
                        int has_color = 0;
                        for (int ci = 0; ci < 8; ci++) if (a->colors[ci] && ((a->blend[ci] >> 27) & 15)) has_color = 1;
                        if (!mtl4_compiler_active && prebuild_mode() && archive_write_enabled() && fragment && has_color) {
                            if (!prebuild_archive_add(ARCHIVE_KIND_MESH, "mesh",
                                ^BOOL(id<MTLBinaryArchive> wa, NSError **e) {
                                    return [wa addMeshRenderPipelineFunctionsWithDescriptor:d error:e];
                                }, &error)) {
                                SAY(a->err, "pipeline: %s", error.localizedDescription.UTF8String ?: "?");
                                return 0;
                            }
                            a->build_us = (now_ns() - t) / 1000;
                            a->handle = 0;
                            a->ok = 1;
                            return 0;
                        }
                        pipeline = compile_with_retry("mesh", &error, ^id(NSError **e) {
                            return [device newRenderPipelineStateWithMeshDescriptor:d options:MTLPipelineOptionNone reflection:nil error:e];
                        });
                        if (pipeline && fragment && has_color && !mtl4_compiler_active) {
                            atomic_fetch_add(&archive_added, 1);
                            enqueue_archive_add(ARCHIVE_KIND_MESH, ^(id<MTLBinaryArchive> wa, NSString *wp) {
                                NSError *e = nil;
                                if (![wa addMeshRenderPipelineFunctionsWithDescriptor:d error:&e])
                                    archive_warn(&archive_add_failures, "mesh pipeline registration", wp, e.localizedDescription.UTF8String);
                            });
                        }
                    }
                }
            } else if (a->kind == 3) {
                long payload = number(json, "max_payload_size_in_bytes", 0);
                long prims = number(json, "max_input_primitives_per_mesh_threadgroup", 0);
                if (vertex_output <= 0 || payload <= 0 || prims <= 0) {
                    SAY(a->err, "geometry emulation sizes: vertex output %ld, payload %ld, primitives %ld", vertex_output, payload, prims);
                    return 0;
                }
#if WINMAC_HAVE_MTL4
                if (mtl4_compiler_active && mtl4_compilers[ARCHIVE_KIND_GEOM][0]) {
                    if (@available(macOS 26.0, *)) {
                        MTL4MeshRenderPipelineDescriptor *d4 = [MTL4MeshRenderPipelineDescriptor new];
                        d4.objectFunctionDescriptor = mtl4_fn_desc(&first_fn);
                        d4.meshFunctionDescriptor = mtl4_fn_desc(&geom_fn);
                        d4.fragmentFunctionDescriptor = fragment ? mtl4_fn_desc(&frag_fn) : nil;
                        mtl4_fill_color_attachments(d4.colorAttachments, a);
                        d4.rasterSampleCount = a->samples ? a->samples : 1;
                        d4.alphaToCoverageState = a->alpha_to_coverage ? MTL4AlphaToCoverageStateEnabled : MTL4AlphaToCoverageStateDisabled;
                        d4.rasterizationEnabled = YES;
                        pipeline = mtl4_build_render_pipeline(ARCHIVE_KIND_GEOM, "geom-mtl4", d4, &error);
                        if (pipeline && prebuild_mode()) {
                            a->build_us = (now_ns() - t) / 1000;
                            a->handle = 0;
                            a->ok = 1;
                            return 0;
                        }
                        if (!pipeline && is_transient_compiler_error(error)) {
                            a->build_us = (now_ns() - t) / 1000;
                            SAY(a->err, "pipeline: %s", error.localizedDescription.UTF8String ?: "?");
                            return 0;
                        }
                        if (!pipeline) error = nil;
                    }
                }
#endif
                if (!pipeline) {
                    MTLMeshRenderPipelineDescriptor *d = [MTLMeshRenderPipelineDescriptor new];
                    d.objectFunction = first;
                    d.meshFunction = geometry;
                    d.fragmentFunction = fragment;
                    targets(d.colorAttachments);
                    d.depthAttachmentPixelFormat = (MTLPixelFormat)a->depth;
                    d.stencilAttachmentPixelFormat = (MTLPixelFormat)a->stencil;
                    d.rasterSampleCount = a->samples ? a->samples : 1;
                    d.alphaToCoverageEnabled = a->alpha_to_coverage != 0;
                    if (!mtl4_compiler_active && use_binary_archive_kind(ARCHIVE_KIND_GEOM)) {
                        d.binaryArchives = read_archives_by_kind[ARCHIVE_KIND_GEOM];
                        pipeline = [device newRenderPipelineStateWithMeshDescriptor:d options:MTLPipelineOptionFailOnBinaryArchiveMiss reflection:nil error:nil];
                    }
                    if (pipeline) {
                        atomic_fetch_add(&archive_hits, 1);
                    } else {
                        if (!mtl4_compiler_active && use_binary_archive_kind(ARCHIVE_KIND_GEOM)) atomic_fetch_add(&archive_misses, 1);
                        d.binaryArchives = nil;
                        int has_color = 0;
                        for (int ci = 0; ci < 8; ci++) if (a->colors[ci] && ((a->blend[ci] >> 27) & 15)) has_color = 1;
                        if (!mtl4_compiler_active && prebuild_mode() && archive_write_enabled() && fragment && has_color) {
                            if (!prebuild_archive_add(ARCHIVE_KIND_GEOM, "geom",
                                ^BOOL(id<MTLBinaryArchive> wa, NSError **e) {
                                    return [wa addMeshRenderPipelineFunctionsWithDescriptor:d error:e];
                                }, &error)) {
                                SAY(a->err, "pipeline: %s", error.localizedDescription.UTF8String ?: "?");
                                return 0;
                            }
                            a->build_us = (now_ns() - t) / 1000;
                            a->handle = 0;
                            a->ok = 1;
                            return 0;
                        }
                        pipeline = compile_with_retry("geom", &error, ^id(NSError **e) {
                            return [device newRenderPipelineStateWithMeshDescriptor:d options:MTLPipelineOptionNone reflection:nil error:e];
                        });
                        if (pipeline && fragment && has_color && !mtl4_compiler_active) {
                            atomic_fetch_add(&archive_added, 1);
                            enqueue_archive_add(ARCHIVE_KIND_GEOM, ^(id<MTLBinaryArchive> wa, NSString *wp) {
                                NSError *e = nil;
                                if (![wa addMeshRenderPipelineFunctionsWithDescriptor:d error:&e])
                                    archive_warn(&archive_add_failures, "geom pipeline registration", wp, e.localizedDescription.UTF8String);
                            });
                        }
                    }
                }
                // Whole triangles: as many as the payload holds and an
                // object thread group runs.
                long most = pipeline ? (long)pipeline.maxTotalThreadsPerObjectThreadgroup : 0;
                long vertices = payload / vertex_output / 3 * 3;
                if (vertices > most / 3 * 3) vertices = most / 3 * 3;
                if (pipeline && vertices < 3) {
                    SAY(a->err, "geometry emulation: a %ld-byte vertex leaves no triangle in %ld payload bytes", vertex_output, payload);
                    return 0;
                }
                a->threads[0] = (u64)vertices;
                a->threads[1] = (u64)prims;
                a->threads[2] = (u64)number(json, "instance_count", 1);
            } else {
                SAY(a->err, "graphics kind %llu unknown", a->kind);
                return 0;
            }
            a->build_us = (now_ns() - t) / 1000;
            if (!pipeline) {
                SAY(a->err, "pipeline: %s", error.localizedDescription.UTF8String ?: "?");
                return 0;
            }
            if (prebuild_mode()) {
                a->handle = 0;
                a->ok = 1;
                return 0;
            }
            // Attach the hint to the PSO itself. Reused handle addresses and
            // parallel pipeline creation cannot leave a stale HUD match.
            if (fg_ui_split_enabled && fg_composite_blend(a))
                objc_setAssociatedObject(pipeline, &fg_composite_tag, @YES, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
            if (fg_pass_capture_enabled() && a->fragment) {
                unsigned cwrites = 0;
                for (int ci = 0; ci < 8; ci++) {
                    if (a->colors[ci] && ((a->blend[ci] >> 27) & 15)) cwrites |= (1u << ci);
                }
                if (cwrites) {
                    objc_setAssociatedObject(pipeline, &fg_color_writes_key, @(cwrites), OBJC_ASSOCIATION_RETAIN_NONATOMIC);
                }
            }
            a->handle = hand_out(pipeline);
            a->ok = 1;
        }
    return 0;
}

// 13: a depth-stencil state. Compares are MTLCompareFunction values, the
// stencil operations MTLStencilOperation values (front, then back face:
// fail, depth fail, pass, compare).
struct depth_args { u64 compare, write, stencil, front[4], back[4], read_mask, write_mask, ok, handle; };
static NTSTATUS make_depth(void *p)
{
    struct depth_args *a = p;
    @autoreleasepool {
        MTLDepthStencilDescriptor *d = [MTLDepthStencilDescriptor new];
        d.depthCompareFunction = (MTLCompareFunction)a->compare;
        d.depthWriteEnabled = a->write != 0;
        if (a->stencil) {
            MTLStencilDescriptor *faces[2] = {[MTLStencilDescriptor new], [MTLStencilDescriptor new]};
            const u64 *ops[2] = {a->front, a->back};
            for (int f = 0; f < 2; f++) {
                faces[f].stencilFailureOperation = (MTLStencilOperation)ops[f][0];
                faces[f].depthFailureOperation = (MTLStencilOperation)ops[f][1];
                faces[f].depthStencilPassOperation = (MTLStencilOperation)ops[f][2];
                faces[f].stencilCompareFunction = (MTLCompareFunction)ops[f][3];
                faces[f].readMask = (uint32_t)a->read_mask;
                faces[f].writeMask = (uint32_t)a->write_mask;
            }
            d.frontFaceStencil = faces[0];
            d.backFaceStencil = faces[1];
        }
        id<MTLDepthStencilState> state = [device newDepthStencilStateWithDescriptor:d];
        if (!state) return 0;
        if (fg_pass_capture_enabled() && a->write && (MTLCompareFunction)a->compare != MTLCompareFunctionNever) {
            objc_setAssociatedObject(state, &fg_depth_compare_key, @((unsigned)a->compare), OBJC_ASSOCIATION_RETAIN_NONATOMIC);
        }
        a->handle = hand_out(state);
        a->ok = 1;
    }
    return 0;
}

// The command stream: 64-bit words, each command a header word (kind in
// bits 0-15, its length in words, header included, in bits 16-31) and its
// operands. Kinds (crates/winmac-gpu/src/metal/stream.rs keeps the same):
enum {
    K_DISPATCH = 1,  // pipeline, resource heap, sampler heap, tlab address, tlab bytes, groups x y z, threads x y z
    K_BARRIER = 2,   // (nothing): earlier writes are visible to later commands
    K_COPY = 3,      // source buffer, source offset, destination buffer, destination offset, bytes
    K_FILL = 4,      // buffer, offset, bytes, byte value
    K_PASS = 5,      // a render pass: 8 colours (texture, level | slice << 16, load | store << 8,
                     // clear red | green << 32, clear blue | alpha << 32, as float bits), depth
                     // (texture, level | slice << 16, load | store << 8, clear depth bits), stencil
                     // (texture, level | slice << 16, load | store << 8, clear value), width,
                     // height, samples, layers. Load: 0 load, 1 clear, 2 don't care. Store: 0
                     // store, 1 don't care.
    K_END_PASS = 6,  // (nothing), or 1: programs in the pass may have written title memory
    K_RENDER_PIPELINE = 7, // pipeline, depth-stencil state (0: none)
    K_RASTER = 8,    // cull, winding, fill, depth bias, slope, clamp (float bits), depth clip mode
    K_VIEWPORTS = 9, // count, then x | y << 32, width | height << 32, near | far << 32 (float bits) each
    K_SCISSORS = 10, // count, then x | y << 32, width | height << 32 each
    K_BLEND_COLOR = 11, // red | green << 32, blue | alpha << 32 (float bits)
    K_STENCIL_REF = 12, // front, back
    K_ARGS = 13,     // stage (0 vertex, 1 fragment, 2 mesh, 3 object), tlab address, tlab bytes, resource heap, sampler heap
    K_DRAW = 14,     // primitive, vertex start, vertex count, instances, base instance
    K_DRAW_INDEXED = 15, // primitive, index count, index type (0 16-bit, 1 32-bit), index buffer,
                     // index offset, instances, base vertex, base instance
    K_DRAW_MESH = 16, // groups x y z, threads per mesh group x y z
    K_UPLOAD = 17,   // buffer, offset, row bytes, image bytes, texture, level, slice, x, y, z, width, height, depth
    K_DOWNLOAD = 18, // texture, level, slice, x, y, z, width, height, depth, buffer, offset, row bytes, image bytes
    K_DRAW_GEOMETRY = 19, // through a kind 3 pipeline: index type (0 none, 1 16-bit, 2 32-bit), index
                     // buffer GPU address, count, instances, first vertex or index, base vertex,
                     // base instance, vertices per object group, triangles per mesh group, instances
                     // of the geometry program
    K_COPY_TEXTURE = 20, // source texture, slice, level, x, y, z, width, height, depth, destination
                     // texture, slice, level, x, y, z
    K_VERTEX_BUFFERS = 22, // count, then per buffer: the title's slot, buffer, offset, stride
    K_INDIRECT = 21, // ExecuteIndirect of one argument: kind (0 draw, 1 indexed draw, 2 dispatch, 3 mesh
                     // dispatch), records buffer, offset, stride, most records, count buffer (0: none),
                     // offset, the most groups in x; then a draw's primitive, an indexed draw's primitive,
                     // index type (0 16-bit, 1 32-bit), index buffer and offset, a dispatch's pipeline,
                     // resource heap, sampler heap, tlab address, tlab bytes, threads x y z, a mesh
                     // dispatch's threads x y z (16 operands in all)
    K_SYNC_DEPTH = 23, // mode (0 u16->d, 1 d->u16, 2 u32->d, 3 d->u32, 4 u8->s, 5 s->u8), src tex, dst tex, w, h
    K_AMBIENT = 24, // pass (0 keep..6 hold), uav tex, srv tex, sky tex, gx, gy, gz, const_ptr, const_len
    K_CLEAR_UAV = 25, // mode (0 buf, 1..9 tex), handle, p2, p3, p4, v0|v1, v2|v3
    K_EXPAND_RECTS_INDIRECT = 26,
    K_SPATIAL_UPSCALE = 27, // src tex, dst tex, in w, in h, out w, out h
    K_TEMPORAL_UPSCALE = 28, // color, depth, motion, exposure, reactive, dst, in w|h, out w|h, max render w|h, jitter x|y, mv scale x|y, pre-exposure|sharpness, flags, 0
    // WINMAC_METAL_RT (crates/winmac-gpu/src/metal/rt.rs): Metal acceleration structures, built in list order.
    K_BUILD_BOTTOM = 29, // (usage bit 8: a refit in place, its scratch the refit's) structure, usage, scratch bytes, geometry count, the buffer unmapped title memory resolves to (0: none),
                         // then per geometry 13 words (rt_bottom)
    K_BUILD_TOP = 30, // structure, usage, scratch bytes, instance buffer, offset, count buffer, offset, most instances
    K_RT_VIEW = 31, // top-level structure, counts buffer (0: none), offset, width | height << 32, centre x | y, half span | top z,
                    // low z | high z (float bits): the map of WINMAC_METAL_RT_VIEW into the view texture
    K_RT_DECODE = 32, // pass (0: packed indices, 1: quantised positions, 2: plain 16-bit indices, 3: plain 32-bit indices, 4: float3 positions), source buffer, offset, output buffer, offset,
                      // count (triangles, vertices), argument (corner swap, stride), most (the vertices an index may name; 0: any),
                      // the buffer unmapped title memory resolves to (0: none; from such a source every read is 0):
                      // a console input format decoded for the build that follows (rt_decode)
    K_RT_COPY = 34, // structure to, structure from, compact (0: a clone of the same size; 1: copied and compacted): Stage 3's copies
    K_RT_SIZE = 35, // structure, buffer, offset: the structure's compacted size as a dword into the buffer, once it is built
    K_RT_POSITIONS = 33, // the pool's buffer, a copy's offset in it, the bytes of its header, the geometry's first triangle
                         // in the copy, its vertices, the buffer unmapped title memory resolves to (0: none), then the
                         // geometry's 13 words as the build has them (rt_bottom): its triangles' positions into the copy
    K_DRAIN = 42,    // WINMAC_DRAIN_BEFORE: commit the command buffer here; 1: and wait until the GPU has run it
    K_RESOLVE = 43,  // ResolveSubresource: multisample texture, slice, level, single-sample texture, slice, level
    K_CLEAR_RECT = 44, // target, first slice, level, slices, type (0 float, 1 unsigned, 2 signed), x|y, w|h, v0|v1, v2|v3
    K_WIRE_RESOLVE = 45, // WINMAC_WIRE_OVERLAY (wire-overlay.h)
    K_RAIN_RESOLVE = 48, // WINMAC_RAIN_LAYER (wire-overlay.h)
    K_SMOOTH_CONES = 49, // cones-smooth.h
 // slot, src_buf, src_off, stride, max_rects, elems_len, elems...
};

#include "fg-ui-split.h"

// Indirect records are clamped on the GPU before they run, as the D3D12
// path clamps them (src/indirect-clamp.hlsl, the same rules): vertex and
// index counts to 2^24, instances to 2^26 vertex instances, groups to
// 65,535 a dimension (x up to `widest`) and 2^20 a dispatch, mesh
// dispatches one-dimensional, and a budget of 2^27 vertex instances or
// threads per command buffer past which records run empty. Records past
// the count run empty too. The clamped records go to the command buffer's
// scratch, 20 bytes each (a budget word first); indirect draws are clamped
// before their render pass, so that nothing comes between its draws.
static const char *CLAMP_SOURCE =
    "#include <metal_stdlib>\n"
    "using namespace metal;\n"
    "static uint clamped(device const uint *a, device uint *d, uint kind, uint widest, uint vertices) {\n"
    "    if (kind <= 1 || kind >= 4) {\n"
    "        uint indexed = (kind == 1 || kind == 5) ? 1u : 0u;\n"
    "        uint count = min(a[0], 1u << 24);\n"
    "        uint instances = min(a[1], (1u << 26) / max(count, 1u));\n"
    "        d[0] = count; d[1] = instances; d[2] = a[2]; d[3] = a[3]; d[4] = indexed ? a[4] : 0;\n"
    "        if (kind >= 4) {\n"
    "            uint gx = (count && instances && vertices) ? (count + vertices - 1u) / vertices : 0u;\n"
    "            d[5] = gx; d[6] = gx ? instances : 0u; d[7] = gx ? 1u : 0u;\n"
    "        }\n"
    "        return count * instances;\n"
    "    }\n"
    "    uint3 g = uint3(a[0], a[1], a[2]);\n"
    "    if (kind == 2) {\n"
    "        g = uint3(g.x <= widest ? g.x : 65535u, min(g.y, 65535u), min(g.z, 65535u));\n"
    "        if ((g.y != 0 && g.x > (1u << 20) / g.y) || (g.z != 0 && g.x * g.y > (1u << 20) / g.z)) g = uint3(0);\n"
    "    } else {\n"
    "#ifdef MESH_N00\n"
    "        g = uint3(min(g.x, 65535u), g.x ? 1u : min(g.y, 1u), g.x ? 1u : min(g.z, 1u));\n"
    "#else\n"
    "        g = uint3(min(g.x, 65535u), min(g.y, 1u), min(g.z, 1u));\n"
    "#endif\n"
    "    }\n"
    "    d[0] = g.x; d[1] = g.y; d[2] = g.z; d[3] = 0; d[4] = 0;\n"
    "    return g.x * g.y * g.z * (kind == 2 ? 64u : 128u);\n"
    "}\n"
    "struct ClampJob {\n"
    "    ulong in_gpu;\n"
    "    ulong count_gpu;\n"
    "    uint out_off, kind, stride, records, counted, widest, vertices, _pad;\n"
    "};\n"
    "kernel void clamp_batch(device const ClampJob *jobs [[buffer(0)]], device atomic_uint *budget [[buffer(1)]],\n"
    "                        device uchar *dest_base [[buffer(2)]], uint tg [[threadgroup_position_in_grid]],\n"
    "                        uint lane [[thread_index_in_threadgroup]]) {\n"
    "    ClampJob r = jobs[tg];\n"
    "    device const uchar *args = (device const uchar *)r.in_gpu;\n"
    "    device const uint *count = (device const uint *)r.count_gpu;\n"
    "    device uint *dest = (device uint *)(dest_base + r.out_off);\n"
    "    threadgroup uint costs[64];\n"
    "    uint walked = r.counted ? min(r.records, count[0]) : r.records;\n"
    "    uint words = r.kind >= 4 ? 8u : 5u;\n"
    "#ifdef FAST_SINGLE_RECORD\n"
    "    // A single record needs no threadgroup scratch exchange or prefix walk.\n"
    "    if (r.records == 1u) {\n"
    "        if (lane != 0u) return;\n"
    "        if (!walked) {\n"
    "            for (uint j = 0; j < words; j++) dest[j] = 0;\n"
    "            return;\n"
    "        }\n"
    "        uint cost = clamped((device const uint *)args, dest, r.kind, r.widest, r.vertices);\n"
    "        if (cost) {\n"
    "            uint used = atomic_load_explicit(budget, memory_order_relaxed);\n"
    "            if (cost <= (1u << 27) - min(used, 1u << 27)) {\n"
    "                atomic_fetch_add_explicit(budget, cost, memory_order_relaxed);\n"
    "            } else {\n"
    "                dest[0] = 0;\n"
    "                if (r.kind >= 4) { dest[5] = 0; dest[6] = 0; dest[7] = 0; }\n"
    "            }\n"
    "        }\n"
    "        return;\n"
    "    }\n"
    "#endif\n"
    "    for (uint tile = 0; tile < (r.records + 63) / 64; tile++) {\n"
    "        uint record = tile * 64 + lane;\n"
    "        device uint *d = dest + record * words;\n"
    "        uint cost = 0;\n"
    "        if (record < walked) cost = clamped((device const uint *)(args + record * r.stride), d, r.kind, r.widest, r.vertices);\n"
    "        else if (record < r.records) {\n"
    "            for (uint j = 0; j < words; j++) d[j] = 0;\n"
    "        }\n"
    "        costs[lane] = cost;\n"
    "        threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "        if (lane == 0 && tile * 64 < walked) {\n"
    "            uint used = atomic_load_explicit(budget, memory_order_relaxed);\n"
    "            uint left = (1u << 27) - min(used, 1u << 27);\n"
    "            uint spent = 0;\n"
    "            for (uint i = 0; i < 64; i++) {\n"
    "                if (costs[i] > left) { costs[i] = 0xffffffffu; left = 0; } else { left -= costs[i]; spent += costs[i]; }\n"
    "            }\n"
    "            if (spent) atomic_fetch_add_explicit(budget, spent, memory_order_relaxed);\n"
    "        }\n"
    "        threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "        if (costs[lane] == 0xffffffffu) {\n"
    "            d[0] = 0;\n"
    "            if (r.kind >= 4) { d[5] = 0; d[6] = 0; d[7] = 0; }\n"
    "        }\n"
    "    }\n"
    "}\n";

// Compute kernels that sync a depth/stencil texture with its compute-writable twin
// (matching crates/winmac-gpu/src/twin.rs, including the 16-bit 0x37800080 scale).
// Apple Silicon forbids compute `access::write` on depth/stencil pixel formats, so
// twin -> depth/stencil copies go through a scratch buffer + MTLBlitCommandEncoder
// (with `u16_to_f32_buf` converting R16_UINT -> float32 for upgraded D16 -> Depth32Float).
static const char *SYNC_DEPTH_SOURCE =
    "#include <metal_stdlib>\n"
    "using namespace metal;\n"
    "kernel void u16_to_f32_buf(texture2d<uint, access::read> s [[texture(0)]], device float *d [[buffer(0)]], constant uint &stride [[buffer(1)]], uint2 p [[thread_position_in_grid]]) {\n"
    "    if (p.x < s.get_width() && p.y < s.get_height()) d[p.y * stride + p.x] = float(s.read(p).x) * as_type<float>(0x37800080u);\n"
    "}\n"
    "kernel void depth_to_u16(texture2d<float, access::read> s [[texture(0)]], texture2d<uint, access::write> d [[texture(1)]], uint2 p [[thread_position_in_grid]]) {\n"
    "    if (p.x < d.get_width() && p.y < d.get_height()) d.write(uint4(uint(saturate(s.read(p).x) * 65535.0f + 0.5f), 0, 0, 0), p);\n"
    "}\n"
    "kernel void depth_to_u32(texture2d<float, access::read> s [[texture(0)]], texture2d<uint, access::write> d [[texture(1)]], uint2 p [[thread_position_in_grid]]) {\n"
    "    if (p.x < d.get_width() && p.y < d.get_height()) d.write(uint4(as_type<uint>(s.read(p).x), 0, 0, 0), p);\n"
    "}\n"
    "kernel void u8_copy(texture2d<uint, access::read> s [[texture(0)]], texture2d<uint, access::write> d [[texture(1)]], uint2 p [[thread_position_in_grid]]) {\n"
    "    if (p.x < d.get_width() && p.y < d.get_height()) d.write(uint4(s.read(p).x, 0, 0, 0), p);\n"
    "}\n";

static id<MTLComputePipelineState> sync_depth_pipeline(u64 mode)
{
    static id<MTLComputePipelineState> made[4];
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        NSError *e = nil;
        id<MTLLibrary> l = [device newLibraryWithSource:[NSString stringWithUTF8String:SYNC_DEPTH_SOURCE] options:nil error:&e];
        static NSString *names[4] = {@"u16_to_f32_buf", @"depth_to_u16", @"depth_to_u32", @"u8_copy"};
        for (int i = 0; i < 4; i++) {
            id<MTLFunction> f = [l newFunctionWithName:names[i]];
            made[i] = f ? [device newComputePipelineStateWithFunction:f error:&e] : nil;
            if (!made[i]) fprintf(stderr, "winmac_metal: sync_depth[%d] failed: %s\n", i, e.localizedDescription.UTF8String ?: "?");
        }
    });
    return mode < 4 ? made[mode] : nil;
}

// The buffer is replaced by a larger one when a copy needs more. Command buffers do not retain what they name, and
// work encoded earlier (in this submission or one still in flight) may name the old buffer: it is kept in `keep`,
// which the submission's completion handler holds, so it is released only after all of that has run. (Until
// 8 Dec 2026 the old buffer was released at once: a GPU address fault in the blit that read it.)
static id<MTLBuffer> sync_depth_scratch_buf(u64 bytes, NSMutableArray * __strong *keep)
{
    static id<MTLBuffer> buf;
    static u64 cap;
    if (bytes <= cap && buf) return buf;
    u64 want = (bytes + 65535ull) & ~65535ull;
    if (want < (1ull << 20)) want = 1ull << 20;
    id<MTLBuffer> next = [device newBufferWithLength:want options:MTLResourceStorageModePrivate | MTLResourceHazardTrackingModeUntracked];
    if (!next) return nil;
    make_resident(next);
    if (buf) {
        if (!*keep) *keep = [NSMutableArray new];
        [*keep addObject:buf];
        defer_unresident(buf);
        fprintf(stderr, "winmac_metal: the sync depth scratch buffer grows from %llu to %llu bytes; the old one is kept until this submission has run\n", cap, want);
    }
    buf = next;
    cap = want;
    return buf;
}

// As sync_depth_scratch_buf: the old buffer is kept until the submission has run.
static id<MTLBuffer> rect_expand_scratch_buf(u64 bytes, NSMutableArray * __strong *keep)
{
    static id<MTLBuffer> buf;
    static u64 cap;
    if (bytes <= cap && buf) return buf;
    u64 want = (bytes + 65535ull) & ~65535ull;
    if (want < (1ull << 20)) want = 1ull << 20;
    id<MTLBuffer> next = [device newBufferWithLength:want options:MTLResourceStorageModePrivate | MTLResourceHazardTrackingModeUntracked];
    if (!next) return nil;
    make_resident(next);
    if (buf) {
        if (!*keep) *keep = [NSMutableArray new];
        [*keep addObject:buf];
        defer_unresident(buf);
        fprintf(stderr, "winmac_metal: the rect expand scratch buffer grows from %llu to %llu bytes; the old one is kept until this submission has run\n", cap, want);
    }
    buf = next;
    cap = want;
    return buf;
}

// Compute kernels for ClearUnorderedAccessViewUint / Float (buffers & 2D/2DArray/3D textures).
static const char *CLEAR_UAV_SOURCE =
    "#include <metal_stdlib>\n"
    "using namespace metal;\n"
    "struct ClearUavArgs { uint4 v; uint x0; uint y0; uint w; uint h; uint slices; uint channels; };\n"
    "kernel void clear_buf_u32(device uint *dst [[buffer(0)]], constant ClearUavArgs &a [[buffer(1)]], uint id [[thread_position_in_grid]]) {\n"
    "    if (id < a.w) { uint ch = max(a.channels, 1u); dst[id] = a.v[id % ch]; }\n"
    "}\n"
    "kernel void clear_tex2d_f(texture2d<float, access::write> d [[texture(0)]], constant ClearUavArgs &a [[buffer(0)]], uint2 p [[thread_position_in_grid]]) {\n"
    "    if (p.x < a.w && p.y < a.h) d.write(as_type<float4>(a.v), uint2(a.x0 + p.x, a.y0 + p.y));\n"
    "}\n"
    "kernel void clear_tex2d_u(texture2d<uint, access::write> d [[texture(0)]], constant ClearUavArgs &a [[buffer(0)]], uint2 p [[thread_position_in_grid]]) {\n"
    "    if (p.x < a.w && p.y < a.h) d.write(a.v, uint2(a.x0 + p.x, a.y0 + p.y));\n"
    "}\n"
    "kernel void clear_tex2d_i(texture2d<int, access::write> d [[texture(0)]], constant ClearUavArgs &a [[buffer(0)]], uint2 p [[thread_position_in_grid]]) {\n"
    "    if (p.x < a.w && p.y < a.h) d.write(as_type<int4>(a.v), uint2(a.x0 + p.x, a.y0 + p.y));\n"
    "}\n"
    "kernel void clear_tex2da_f(texture2d_array<float, access::write> d [[texture(0)]], constant ClearUavArgs &a [[buffer(0)]], uint3 p [[thread_position_in_grid]]) {\n"
    "    if (p.x < a.w && p.y < a.h && p.z < a.slices) d.write(as_type<float4>(a.v), uint2(a.x0 + p.x, a.y0 + p.y), p.z);\n"
    "}\n"
    "kernel void clear_tex2da_u(texture2d_array<uint, access::write> d [[texture(0)]], constant ClearUavArgs &a [[buffer(0)]], uint3 p [[thread_position_in_grid]]) {\n"
    "    if (p.x < a.w && p.y < a.h && p.z < a.slices) d.write(a.v, uint2(a.x0 + p.x, a.y0 + p.y), p.z);\n"
    "}\n"
    "kernel void clear_tex2da_i(texture2d_array<int, access::write> d [[texture(0)]], constant ClearUavArgs &a [[buffer(0)]], uint3 p [[thread_position_in_grid]]) {\n"
    "    if (p.x < a.w && p.y < a.h && p.z < a.slices) d.write(as_type<int4>(a.v), uint2(a.x0 + p.x, a.y0 + p.y), p.z);\n"
    "}\n"
    "kernel void clear_tex3d_f(texture3d<float, access::write> d [[texture(0)]], constant ClearUavArgs &a [[buffer(0)]], uint3 p [[thread_position_in_grid]]) {\n"
    "    if (p.x < a.w && p.y < a.h && p.z < a.slices) d.write(as_type<float4>(a.v), uint3(a.x0 + p.x, a.y0 + p.y, p.z));\n"
    "}\n"
    "kernel void clear_tex3d_u(texture3d<uint, access::write> d [[texture(0)]], constant ClearUavArgs &a [[buffer(0)]], uint3 p [[thread_position_in_grid]]) {\n"
    "    if (p.x < a.w && p.y < a.h && p.z < a.slices) d.write(a.v, uint3(a.x0 + p.x, a.y0 + p.y, p.z));\n"
    "}\n"
    "kernel void clear_tex3d_i(texture3d<int, access::write> d [[texture(0)]], constant ClearUavArgs &a [[buffer(0)]], uint3 p [[thread_position_in_grid]]) {\n"
    "    if (p.x < a.w && p.y < a.h && p.z < a.slices) d.write(as_type<int4>(a.v), uint3(a.x0 + p.x, a.y0 + p.y, p.z));\n"
    "}\n"
    "kernel void scale_tex3d_f(texture3d<float, access::read_write> d [[texture(0)]], constant ClearUavArgs &a [[buffer(0)]], uint3 p [[thread_position_in_grid]]) {\n"
    "    if (p.x < a.w && p.y < a.h && p.z < a.slices) { uint3 c = uint3(a.x0 + p.x, a.y0 + p.y, p.z); d.write(d.read(c) * as_type<float>(a.v.x), c); }\n"
    "}\n";

// The upscales the FidelityFX stand-in records
// (`WINMAC_FIDELITYFX_METALFX`): a bilinear compute upscale, and Apple's MetalFX temporal and spatial scalers with a
// pass that copies, sharpens and packs their output into the title's target.
static id<MTLComputePipelineState> spatial_upscale_pipeline(int dst_rgb9e5)
{
    static id<MTLComputePipelineState> pipelines[2];
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        NSString *source = @"#include <metal_stdlib>\nusing namespace metal;\n"
            "static inline uint pack_rgb9e5(float3 v) {"
            "float3 c = clamp(select(float3(0.0f), v, isfinite(v)), float3(0.0f), float3(65408.0f));"
            "float max_c = max(c.r, max(c.g, c.b));"
            "int exp_shared = max(-16, (max_c > 0.0f) ? int(floor(log2(max_c))) : -16) + 16;"
            "float denom = exp2(float(exp_shared - 24));"
            "int max_m = int(floor(max_c / denom + 0.5f));"
            "if (max_m == 512) { denom *= 2.0f; exp_shared += 1; }"
            "uint r = min(511u, uint(floor(c.r / denom + 0.5f)));"
            "uint g = min(511u, uint(floor(c.g / denom + 0.5f)));"
            "uint b = min(511u, uint(floor(c.b / denom + 0.5f)));"
            "return r | (g << 9u) | (b << 18u) | (uint(clamp(exp_shared, 0, 31)) << 27u); }\n"
            "kernel void upscale(texture2d<float,access::sample> src [[texture(0)]],"
            "texture2d<float,access::write> dst [[texture(1)]],constant uint4 &size [[buffer(0)]],"
            "uint2 p [[thread_position_in_grid]]) {"
            "if (any(p >= size.zw)) return;"
            "constexpr sampler s(coord::pixel, address::clamp_to_edge, filter::linear);"
            "float2 uv = clamp((float2(p)+0.5f)*float2(size.xy)/float2(size.zw), float2(0.5f), float2(size.xy)-0.5f);"
            "dst.write(src.sample(s, uv), p); }\n"
            "kernel void upscale_rgb9e5(texture2d<float,access::sample> src [[texture(0)]],"
            "texture2d<uint,access::write> dst [[texture(1)]],constant uint4 &size [[buffer(0)]],"
            "uint2 p [[thread_position_in_grid]]) {"
            "if (any(p >= size.zw)) return;"
            "constexpr sampler s(coord::pixel, address::clamp_to_edge, filter::linear);"
            "float2 uv = clamp((float2(p)+0.5f)*float2(size.xy)/float2(size.zw), float2(0.5f), float2(size.xy)-0.5f);"
            "dst.write(uint4(pack_rgb9e5(src.sample(s, uv).rgb), 0u, 0u, 0u), p); }";
        NSError *error = nil;
        id<MTLLibrary> lib = [device newLibraryWithSource:source options:nil error:&error];
        NSString *names[2] = { @"upscale", @"upscale_rgb9e5" };
        for (int i = 0; i < 2; i++) {
            id<MTLFunction> f = [lib newFunctionWithName:names[i]];
            if (f) pipelines[i] = [device newComputePipelineStateWithFunction:f error:&error];
            if (!pipelines[i]) fprintf(stderr, "winmac_metal: spatial upscaler (%s): %s\n",
                names[i].UTF8String, error.localizedDescription.UTF8String ?: "?");
        }
    });
    return pipelines[dst_rgb9e5 ? 1 : 0];
}

// WINMAC_METALFX_TEMPORAL_CLAMP=1: clamp negative and non-finite color values to zero before the
// temporal scaler. On Apple Silicon with native f16 (WINMAC_METAL_F16_RNE=1), very dark pixels can
// acquire tiny negative values from rounding; the temporal scaler's history blend amplifies these
// into green/magenta fringes at object edges in night scenes.
static int mfx_temporal_clamp_enabled(void)
{
    static dispatch_once_t once;
    static int enabled;
    dispatch_once(&once, ^{
        const char *e = getenv("WINMAC_METALFX_TEMPORAL_CLAMP");
        enabled = e && (!strcmp(e, "1") || !strcasecmp(e, "on") || !strcasecmp(e, "true"));
    });
    return enabled;
}

static id<MTLComputePipelineState> mfx_temporal_clamp_pipeline(void)
{
    static id<MTLComputePipelineState> pso;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        NSString *source =
            @"#include <metal_stdlib>\n"
            @"using namespace metal;\n"
            @"kernel void clamp(texture2d<float,access::read> color [[texture(0)]],\n"
            @"                  texture2d<float,access::write> dst [[texture(1)]],\n"
            @"                  uint2 p [[thread_position_in_grid]]) {\n"
            @"    if (p.x >= dst.get_width() || p.y >= dst.get_height()) return;\n"
            @"    float4 c = color.read(p);\n"
            @"    c.rgb = select(float3(0.0f), max(c.rgb, 0.0f), isfinite(c.rgb));\n"
            @"    dst.write(c, p);\n"
            @"}";
        NSError *error = nil;
        id<MTLLibrary> lib = [device newLibraryWithSource:source options:nil error:&error];
        if (lib) {
            id<MTLFunction> f = [lib newFunctionWithName:@"clamp"];
            if (f) pso = [device newComputePipelineStateWithFunction:f error:&error];
            if (!pso) fprintf(stderr, "winmac_metal: temporal clamp pipeline: %s\n",
                error.localizedDescription.UTF8String ?: "?");
        } else {
            fprintf(stderr, "winmac_metal: temporal clamp library: %s\n",
                error.localizedDescription.UTF8String ?: "?");
        }
    });
    return pso;
}

struct mfx_finish_args { uint32_t w, h; float sharpness, pad; };

static id<MTLComputePipelineState> mfx_finish_pipeline(int idx)
{
    static id<MTLComputePipelineState> pipelines[3];
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        NSString *source = @"#include <metal_stdlib>\nusing namespace metal;\n"
            "struct Args { uint w; uint h; float sharpness; float pad; };\n"
            "static inline uint pack_rgb9e5(float3 v) {\n"
            "    float3 c = clamp(select(float3(0.0f), v, isfinite(v)), float3(0.0f), float3(65408.0f));\n"
            "    float max_c = max(c.r, max(c.g, c.b));\n"
            "    int exp_shared = max(-16, (max_c > 0.0f) ? int(floor(log2(max_c))) : -16) + 16;\n"
            "    float denom = exp2(float(exp_shared - 24));\n"
            "    int max_m = int(floor(max_c / denom + 0.5f));\n"
            "    if (max_m == 512) { denom *= 2.0f; exp_shared += 1; }\n"
            "    uint r = min(511u, uint(floor(c.r / denom + 0.5f)));\n"
            "    uint g = min(511u, uint(floor(c.g / denom + 0.5f)));\n"
            "    uint b = min(511u, uint(floor(c.b / denom + 0.5f)));\n"
            "    return r | (g << 9u) | (b << 18u) | (uint(clamp(exp_shared, 0, 31)) << 27u);\n"
            "}\n"
            "static inline float luma(float3 v) { return dot(max(v, 0.0f), float3(0.2126f, 0.7152f, 0.0722f)); }\n"
            "static inline float3 to_perceptual(float3 v) { float3 c = max(select(float3(0.0f), v, isfinite(v)), 0.0f); return c / (1.0f + luma(c)); }\n"
            "static inline float3 from_perceptual(float3 v) { return v / max(1.0f - luma(v), 1e-4f); }\n"
            "static inline float3 cas_sample(texture2d<float, access::read> src, uint2 p, Args a) {\n"
            "    float3 c = src.read(p).rgb;\n"
            "    if (a.sharpness <= 0.001f) return c;\n"
            "    uint2 hi = uint2(a.w - 1u, a.h - 1u);\n"
            "    float3 tc = to_perceptual(c);\n"
            "    float3 tn = to_perceptual(src.read(uint2(p.x, p.y > 0u ? p.y - 1u : 0u)).rgb);\n"
            "    float3 ts = to_perceptual(src.read(uint2(p.x, min(p.y + 1u, hi.y))).rgb);\n"
            "    float3 tw = to_perceptual(src.read(uint2(p.x > 0u ? p.x - 1u : 0u, p.y)).rgb);\n"
            "    float3 te = to_perceptual(src.read(uint2(min(p.x + 1u, hi.x), p.y)).rgb);\n"
            "    float3 mn = min(tc, min(min(tn, ts), min(tw, te)));\n"
            "    float3 mx = max(tc, max(max(tn, ts), max(tw, te)));\n"
            "    float3 amp = sqrt(clamp(min(mn, 1.0f - mx) / max(mx, 1e-5f), 0.0f, 1.0f));\n"
            "    float3 wt = amp * (-0.125f * clamp(a.sharpness, 0.0f, 1.0f));\n"
            "    float3 out_t = clamp((tc + (tn + ts + tw + te) * wt) / (1.0f + 4.0f * wt), mn, mx);\n"
            "    return max(from_perceptual(out_t), 0.0f);\n"
            "}\n"
            "kernel void mfx_finish(texture2d<float, access::read> src [[texture(0)]],\n"
            "                       texture2d<float, access::write> dst [[texture(1)]],\n"
            "                       constant Args &a [[buffer(0)]], uint2 p [[thread_position_in_grid]]) {\n"
            "    if (p.x >= a.w || p.y >= a.h) return;\n"
            "    float4 c = src.read(p);\n"
            "    dst.write(float4(cas_sample(src, p, a), c.a), p);\n"
            "}\n"
            "kernel void mfx_finish_rgb9e5(texture2d<float, access::read> src [[texture(0)]],\n"
            "                              texture2d<uint, access::write> dst [[texture(1)]],\n"
            "                              constant Args &a [[buffer(0)]], uint2 p [[thread_position_in_grid]]) {\n"
            "    if (p.x >= a.w || p.y >= a.h) return;\n"
            "    dst.write(uint4(pack_rgb9e5(cas_sample(src, p, a)), 0u, 0u, 0u), p);\n"
            "}\n"
            "kernel void mfx_copy_exposure(texture2d<float, access::read> src [[texture(0)]],\n"
            "                              texture2d<half, access::write> dst [[texture(1)]],\n"
            "                              uint2 p [[thread_position_in_grid]]) {\n"
            "    if (p.x != 0u || p.y != 0u) return;\n"
            "    float e = src.read(uint2(0u, 0u)).r;\n"
            "    if (!isfinite(e) || e <= 0.0f) e = 1.0f;\n"
            "    dst.write(half4(half(clamp(e, 1e-4f, 65504.0f)), 0.0h, 0.0h, 1.0h), uint2(0u, 0u));\n"
            "}\n";
        NSError *error = nil;
        id<MTLLibrary> lib = [device newLibraryWithSource:source options:nil error:&error];
        NSString *names[3] = { @"mfx_finish", @"mfx_finish_rgb9e5", @"mfx_copy_exposure" };
        for (int i = 0; i < 3; i++) {
            id<MTLFunction> f = [lib newFunctionWithName:names[i]];
            if (f) pipelines[i] = [device newComputePipelineStateWithFunction:f error:&error];
            if (!pipelines[i]) fprintf(stderr, "winmac_metal: mfx finish (%s): %s\n",
                names[i].UTF8String, error.localizedDescription.UTF8String ?: "?");
        }
    });
    return (idx >= 0 && idx < 3) ? pipelines[idx] : nil;
}

// Cached MetalFX scaler + private intermediate textures (guarded by submit_lock).
struct mfx_temporal_key {
    MTLPixelFormat color_fmt, depth_fmt, motion_fmt, reactive_fmt;
    NSUInteger in_w, in_h, out_w, out_h;
    uint64_t cfg_flags;
};
struct mfx_spatial_key {
    MTLPixelFormat color_fmt;
    NSUInteger in_w, in_h, out_w, out_h;
    MTLFXSpatialScalerColorProcessingMode mode;
};
static id<MTLFXTemporalScaler> mfx_temporal;
static struct mfx_temporal_key mfx_temporal_k;
static id<MTLFXSpatialScaler> mfx_spatial;
static struct mfx_spatial_key mfx_spatial_k;
static id<MTLTexture> mfx_out;
static NSUInteger mfx_out_w, mfx_out_h;
static MTLTextureUsage mfx_out_usage;
static id<MTLTexture> mfx_exp;
static id<MTLTexture> mfx_unit_exp;
static id<MTLTexture> mfx_clamp_tex;
static u64 mfx_clamp_w, mfx_clamp_h, mfx_clamp_fmt, mfx_clamp_usage;

// MetalFX temporal upscaling needs a process with a valid code signature.
// Without one the Neural Engine refuses to compile the scaler's model. After
// that, under load, the scaler's command buffers have been seen to take about
// 4 s each and time out, and after a few such timeouts macOS ignores all of
// this process's work. Wine runs every program as its loader
// (lib/wine/x86_64-unix/wine), which tools/macos/winmac.sh signs. csops has no public
// header: CS_OPS_STATUS is 0 and CS_VALID is 0x1.
extern int csops(pid_t pid, unsigned int ops, void *useraddr, size_t usersize);
static int mfx_temporal_allowed(void)
{
    static _Atomic int known = -1;
    int v = atomic_load(&known);
    if (v < 0) {
        uint32_t flags = 0;
        int ok = csops(getpid(), 0, &flags, sizeof(flags)) == 0 && (flags & 0x1u) != 0;
        int expect = -1;
        if (atomic_compare_exchange_strong(&known, &expect, ok) && !ok)
            fprintf(stderr, "winmac_metal: MetalFX temporal upscaling is off and spatial is used: this process has no valid code signature, "
                            "so the Neural Engine refuses the temporal scaler and the GPU would time out. The title still jitters its frames for temporal, "
                            "so the image shimmers. Sign Wine's loader (codesign -f -s - target/wine-cx/lib/wine/x86_64-unix/wine), or set WINMAC_FIDELITYFX_METALFX=spatial for a steady image.\n");
        v = ok;
    }
    return v;
}

static MTLFXTemporalScalerDescriptor *mfx_descriptor(struct mfx_temporal_key key)
{
    MTLFXTemporalScalerDescriptor *desc = [MTLFXTemporalScalerDescriptor new];
    desc.colorTextureFormat = key.color_fmt;
    desc.depthTextureFormat = key.depth_fmt;
    desc.motionTextureFormat = key.motion_fmt;
    desc.outputTextureFormat = MTLPixelFormatRGBA16Float;
    desc.inputWidth = key.in_w;
    desc.inputHeight = key.in_h;
    desc.outputWidth = key.out_w;
    desc.outputHeight = key.out_h;
    desc.autoExposureEnabled = (key.cfg_flags & 1) != 0;
    desc.requiresSynchronousInitialization = YES;
    if (key.cfg_flags & 8) {
        desc.inputContentPropertiesEnabled = YES;
        float min_s = [MTLFXTemporalScalerDescriptor supportedInputContentMinScaleForDevice:device];
        float max_s = [MTLFXTemporalScalerDescriptor supportedInputContentMaxScaleForDevice:device];
        desc.inputContentMinScale = min_s > 1.0f ? min_s : 1.0f;
        desc.inputContentMaxScale = max_s < 3.0f ? max_s : 3.0f;
    }
    if (key.cfg_flags & 16) {
        desc.reactiveMaskTextureEnabled = YES;
        desc.reactiveMaskTextureFormat = key.reactive_fmt;
    }
    if ((key.cfg_flags & 2) && [desc respondsToSelector:@selector(setOutputResolutionMotionVectorsEnabled:)])
        ((void (*)(id, SEL, BOOL))objc_msgSend)(desc, @selector(setOutputResolutionMotionVectorsEnabled:), YES);
    if ((key.cfg_flags & 4) && [desc respondsToSelector:@selector(setJitteredMotionVectorsEnabled:)])
        ((void (*)(id, SEL, BOOL))objc_msgSend)(desc, @selector(setJitteredMotionVectorsEnabled:), YES);
    return desc;
}

static int mfx_hint(const char *hint, struct mfx_temporal_key *key)
{
    unsigned width, height, out_width, out_height;
    char extra;
    if (!hint || hint[strspn(hint, "0123456789x,")] ||
        sscanf(hint, "%4ux%4u,%4ux%4u%c", &width, &height, &out_width, &out_height, &extra) != 4 ||
        !width || !height || width > out_width || height > out_height ||
        out_width > 4096 || out_height > 4096) return 0;
    *key = (struct mfx_temporal_key){
        .color_fmt = MTLPixelFormatRGBA16Float, .depth_fmt = MTLPixelFormatDepth32Float_Stencil8,
        .motion_fmt = MTLPixelFormatRG16Float, .in_w = width, .in_h = height,
        .out_w = out_width, .out_h = out_height
    };
    return 1;
}

static pthread_mutex_t prewarm_lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t prewarm_done = PTHREAD_COND_INITIALIZER;
static id<MTLFXTemporalScaler> prewarmed;
static struct mfx_temporal_key prewarm_key;
static id<MTLDevice> prewarm_device;
static int prewarm_consumed, prewarm_making;

// The temporal scaler the title's upscale last had made, kept beside the shader cache: the next start makes the same
// one in the background at its first present (the menus), so the first upscale in the world does not wait the
// 0.5 to 1 s its making takes with the submit lock held. A key that no longer fits (another output or render size)
// is simply not used, and the upscale makes its own as before.
static NSString *mfx_key_path(void)
{
    return archive_root ? [archive_root stringByAppendingPathComponent:@"temporal-scaler.key"] : nil;
}

static void mfx_remember(struct mfx_temporal_key key)
{
    NSString *path = mfx_key_path();
    if (!path) return;
    NSData *now = [NSData dataWithBytes:&key length:sizeof(key)];
    dispatch_async(dispatch_get_global_queue(QOS_CLASS_UTILITY, 0), ^{
        if (![[NSData dataWithContentsOfFile:path] isEqualToData:now]) [now writeToFile:path atomically:YES];
    });
}

static int mfx_remembered(struct mfx_temporal_key *key)
{
    NSString *path = mfx_key_path();
    NSData *kept = path ? [NSData dataWithContentsOfFile:path] : nil;
    if (kept.length != sizeof(*key)) return 0;
    memcpy(key, kept.bytes, sizeof(*key));
    return key->in_w && key->in_h && key->in_w <= key->out_w && key->in_h <= key->out_h
        && key->out_w <= 8192 && key->out_h <= 8192 && key->cfg_flags < 32;
}

// WINMAC_METALFX_PREWARM: a size pair makes that scaler; 0 makes none; unset (or anything else) makes the one
// remembered from the last start.
static void mfx_prepare(struct mfx_temporal_key key, int remembered)
{
    id<MTLDevice> selected = device;
    pthread_mutex_lock(&prewarm_lock);
    if (prewarm_making) {
        pthread_mutex_unlock(&prewarm_lock);
        return;
    }
    prewarm_consumed = 0;
    prewarm_making = 1;
    prewarm_key = key;
    pthread_mutex_unlock(&prewarm_lock);
    dispatch_async(dispatch_get_global_queue(QOS_CLASS_UTILITY, 0), ^{
        @autoreleasepool {
            u64 began = now_ns();
            id<MTLFXTemporalScaler> ready = [mfx_descriptor(key) newTemporalScalerWithDevice:selected];
            pthread_mutex_lock(&prewarm_lock);
            if (ready && !prewarm_consumed) {
                prewarmed = ready;
                prewarm_device = selected;
            }
            prewarm_making = 0;
            pthread_cond_broadcast(&prewarm_done);
            pthread_mutex_unlock(&prewarm_lock);
            fprintf(stderr, "winmac_metal: MetalFX temporal scaler %lux%lu -> %lux%lu %s in the background in %.0f ms%s\n",
                    (unsigned long)key.in_w, (unsigned long)key.in_h, (unsigned long)key.out_w, (unsigned long)key.out_h,
                    ready ? "made" : "not made", (double)(now_ns() - began) / 1e6,
                    remembered ? " (the last start's)" : "");
        }
    });
}

static void mfx_prewarm(void)
{
    struct mfx_temporal_key key;
    const char *mode = getenv("WINMAC_FIDELITYFX_METALFX");
    const char *hint = getenv("WINMAC_METALFX_PREWARM");
    if (hint && !strcmp(hint, "0")) return;
    if (!mode || strcmp(mode, "temporal") || !mfx_temporal_allowed() ||
        ![MTLFXTemporalScalerDescriptor supportsDevice:device]) return;
    int remembered = 0;
    if (!mfx_hint(hint, &key)) {
        if (!mfx_remembered(&key)) return;
        remembered = 1;
    }
    mfx_prepare(key, remembered);
}

// Measured on M5 Pro only. Prepare the other balanced-path tier while
// gameplay continues.
static void mfx_next_size(struct mfx_temporal_key key)
{
    const char *budget = getenv("WINMAC_FRAME_BUDGET");
    const char *hint = getenv("WINMAC_METALFX_PREWARM");
    int adaptive = budget && !strcmp(budget, "adaptive") && key.out_w == 1920 && key.out_h == 1080;
    // Launch at balanced even if the previous session ended at half size.
    if (!adaptive || key.in_w != 960 || key.in_h != 544) mfx_remember(key);
    if (!adaptive || (hint && !strcmp(hint, "0"))) return;
    if (key.in_w == 1120 && key.in_h == 624) {
        key.in_w = 960;
        key.in_h = 544;
    } else if (key.in_w == 960 && key.in_h == 544) {
        key.in_w = 1120;
        key.in_h = 624;
    } else return;
    mfx_prepare(key, 0);
}

static id<MTLFXTemporalScaler> mfx_take_prewarmed(struct mfx_temporal_key want)
{
    pthread_mutex_lock(&prewarm_lock);
    // The one being made is the one wanted: the rest of its making is shorter than making a second beside it.
    while (prewarm_making && !prewarm_consumed && !memcmp(&prewarm_key, &want, sizeof(want)))
        pthread_cond_wait(&prewarm_done, &prewarm_lock);
    prewarm_consumed = 1;
    id<MTLFXTemporalScaler> ready = prewarmed;
    int match = ready && prewarm_device == device && !memcmp(&prewarm_key, &want, sizeof(want));
    prewarmed = nil;
    prewarm_device = nil;
    pthread_mutex_unlock(&prewarm_lock);
    if (match) fprintf(stderr, "winmac_metal: reusing prewarmed MetalFX temporal scaler\n");
    return match ? ready : nil;
}

static id<MTLTexture> ensure_mfx_out(NSUInteger w, NSUInteger h, MTLTextureUsage req_usage, NSMutableArray *cb_retain)
{
    MTLTextureUsage need = req_usage | MTLTextureUsageShaderRead;
    if (mfx_out && mfx_out_w == w && mfx_out_h == h && (mfx_out_usage & need) == need) return mfx_out;
    if (mfx_out) {
        [cb_retain addObject:mfx_out];
        defer_unresident(mfx_out);
        mfx_out = nil;
    }
    MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA16Float
                                                                                 width:w height:h mipmapped:NO];
    d.storageMode = MTLStorageModePrivate;
    d.hazardTrackingMode = MTLHazardTrackingModeUntracked;
    d.usage = need;
    mfx_out = [device newTextureWithDescriptor:d];
    if (mfx_out) {
        make_resident(mfx_out);
        mfx_out_w = w;
        mfx_out_h = h;
        mfx_out_usage = need;
    }
    return mfx_out;
}

static id<MTLTexture> ensure_mfx_exp(void)
{
    if (mfx_exp) return mfx_exp;
    MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatR16Float
                                                                                 width:1 height:1 mipmapped:NO];
    d.storageMode = MTLStorageModePrivate;
    d.hazardTrackingMode = MTLHazardTrackingModeUntracked;
    d.usage = MTLTextureUsageShaderRead | MTLTextureUsageShaderWrite;
    mfx_exp = [device newTextureWithDescriptor:d];
    if (mfx_exp) make_resident(mfx_exp);
    return mfx_exp;
}

// A 1x1 R16Float exposure texture holding 1.0h. MetalFX's autoExposureEnabled
// writes an all-zero black frame whenever the HDR color input contains any
// +Inf texel; passing a constant 1.0 exposure texture avoids that blackout.
// WINMAC_METALFX_EXPOSURE=<0.01..100> holds another value in its place: the scaler weighs bright against dark by it.
// At 1 a bright sign behind moving leaves loses most of its light and what is left swings from frame to frame, which
// the title's bloom turns into a pulsing halo; at 0.03 it keeps its light. Very bright edges get harder.
static float mfx_held_exposure(void)
{
    const char *e = getenv("WINMAC_METALFX_EXPOSURE");
    float v = e && e[0] ? strtof(e, NULL) : 1.0f;
    return v >= 0.01f && v <= 100.0f ? v : 1.0f;
}

static id<MTLTexture> ensure_mfx_unit_exp(void)
{
    if (mfx_unit_exp) return mfx_unit_exp;
    MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatR16Float
                                                                                 width:1 height:1 mipmapped:NO];
    d.storageMode = MTLStorageModeShared;
    d.hazardTrackingMode = MTLHazardTrackingModeUntracked;
    d.usage = MTLTextureUsageShaderRead;
    mfx_unit_exp = [device newTextureWithDescriptor:d];
    if (mfx_unit_exp) {
        float v = mfx_held_exposure();
        _Float16 h = (_Float16)v;
        [mfx_unit_exp replaceRegion:MTLRegionMake2D(0, 0, 1, 1) mipmapLevel:0 withBytes:&h bytesPerRow:2];
        make_resident(mfx_unit_exp);
        if (v != 1.0f) fprintf(stderr, "winmac_metal: MetalFX exposure held at %.3g (WINMAC_METALFX_EXPOSURE)\n", v);
    }
    return mfx_unit_exp;
}

struct clear_uav_args { uint32_t v[4]; uint32_t x0, y0, w, h, slices, channels; };

static id<MTLComputePipelineState> clear_uav_pipeline(u64 mode)
{
    static id<MTLComputePipelineState> made[11];
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        NSError *e = nil;
        id<MTLLibrary> l = [device newLibraryWithSource:[NSString stringWithUTF8String:CLEAR_UAV_SOURCE] options:nil error:&e];
        static NSString *names[11] = {
            @"clear_buf_u32",
            @"clear_tex2d_f", @"clear_tex2d_u", @"clear_tex2d_i",
            @"clear_tex2da_f", @"clear_tex2da_u", @"clear_tex2da_i",
            @"clear_tex3d_f", @"clear_tex3d_u", @"clear_tex3d_i",
            @"scale_tex3d_f"
        };
        for (int i = 0; i < 11; i++) {
            id<MTLFunction> f = [l newFunctionWithName:names[i]];
            made[i] = f ? [device newComputePipelineStateWithFunction:f error:&e] : nil;
            if (!made[i]) fprintf(stderr, "winmac_metal: clear_uav[%d] failed: %s\n", i, e.localizedDescription.UTF8String ?: "?");
        }
    });
    return mode < 11 ? made[mode] : nil;
}

// K_CLEAR_RECT: ClearRenderTargetView of a rectangle of a target no compute clear can write (made without
// shader write, or of a format shaders cannot write, sRGB among them). One triangle over the scissor
// rectangle writes the colour: as floats, or as the integers the caller converted them to.
static const char *CLEAR_RECT_SOURCE =
    "#include <metal_stdlib>\n"
    "using namespace metal;\n"
    "struct ClearRectOut { float4 position [[position]]; };\n"
    "vertex ClearRectOut clear_rect_v(uint i [[vertex_id]]) {\n"
    "    ClearRectOut o;\n"
    "    o.position = float4(float((i << 1) & 2u) * 2.0 - 1.0, float(i & 2u) * 2.0 - 1.0, 0.0, 1.0);\n"
    "    return o;\n"
    "}\n"
    "fragment float4 clear_rect_f(constant float4 &c [[buffer(0)]]) { return c; }\n"
    "fragment uint4 clear_rect_u(constant uint4 &c [[buffer(0)]]) { return c; }\n"
    "fragment int4 clear_rect_i(constant int4 &c [[buffer(0)]]) { return c; }\n";

// The pipeline that clears a rectangle of a target of `format` with `samples` samples; nil (said once for
// each) where Metal makes none. Kept for the run: a title clears rectangles of few kinds of target.
static id<MTLRenderPipelineState> clear_rect_pipeline(MTLPixelFormat format, NSUInteger samples, u64 type)
{
    enum { CAP = 32 };
    static struct { MTLPixelFormat format; NSUInteger samples; u64 type; __strong id<MTLRenderPipelineState> state; } made[CAP];
    static int used;
    static id<MTLLibrary> library;
    static os_unfair_lock lock = OS_UNFAIR_LOCK_INIT;
    if (type > 2) return nil;
    id<MTLRenderPipelineState> state = nil;
    os_unfair_lock_lock(&lock);
    int i = 0;
    while (i < used && !(made[i].format == format && made[i].samples == samples && made[i].type == type)) i++;
    if (i < used) {
        state = made[i].state;
    } else if (used < CAP) {
        NSError *e = nil;
        if (!library) library = [device newLibraryWithSource:[NSString stringWithUTF8String:CLEAR_RECT_SOURCE] options:nil error:&e];
        if (library) {
            static NSString *names[3] = { @"clear_rect_f", @"clear_rect_u", @"clear_rect_i" };
            MTLRenderPipelineDescriptor *d = [MTLRenderPipelineDescriptor new];
            d.vertexFunction = [library newFunctionWithName:@"clear_rect_v"];
            d.fragmentFunction = [library newFunctionWithName:names[type]];
            d.colorAttachments[0].pixelFormat = format;
            d.rasterSampleCount = samples ? samples : 1;
            state = [device newRenderPipelineStateWithDescriptor:d error:&e];
        }
        if (!state)
            fprintf(stderr, "winmac_metal: no pipeline to clear a rectangle of format %lu, %lu samples, type %llu: %s\n",
                    (unsigned long)format, (unsigned long)samples, type, e.localizedDescription.UTF8String ?: "?");
        made[used].format = format; made[used].samples = samples; made[used].type = type; made[used].state = state;
        used++;
    }
    os_unfair_lock_unlock(&lock);
    return state;
}

// Compute kernels for GPU-side indirect RECTANGLE_LIST vertex expansion (3 corners -> 6 triangle vertices).
static const char *EXPAND_RECTS_SOURCE =
    "#include <metal_stdlib>\n"
    "using namespace metal;\n"
    "struct RectExpandParams {\n"
    "    uint stride; uint max_rects; uint elems_len; uint indexed; uint src_verts;\n"
    "    uint elem_off[16]; uint elem_kind[16]; uint elem_n[16];\n"
    "};\n"
    "struct RectRewriteParams { uint max_rects; uint is_indexed; };\n"
    "static inline uint elem_bytes(uint k) { return k == 0 ? 4u : ((k == 1 || k == 2 || k == 4) ? 2u : 1u); }\n"
    "static inline float read_comp(const device uchar *p, uint k) {\n"
    "    if (k == 0) { uint u = uint(p[0]) | (uint(p[1]) << 8) | (uint(p[2]) << 16) | (uint(p[3]) << 24); return as_type<float>(u); }\n"
    "    if (k == 1) { ushort u = ushort(p[0]) | (ushort(p[1]) << 8); return float(as_type<half>(u)); }\n"
    "    if (k == 2) { ushort u = ushort(p[0]) | (ushort(p[1]) << 8); return float(u) / 65535.0f; }\n"
    "    if (k == 3) { return float(p[0]) / 255.0f; }\n"
    "    if (k == 4) { short s = as_type<short>(ushort(uint(p[0]) | (uint(p[1]) << 8))); return max(float(s) / 32767.0f, -1.0f); }\n"
    "    char s = as_type<char>(p[0]); return max(float(s) / 127.0f, -1.0f);\n"
    "}\n"
    "static inline void write_comp(device uchar *p, uint k, float v) {\n"
    "    if (k == 0) { uint u = as_type<uint>(v); p[0]=u&255; p[1]=(u>>8)&255; p[2]=(u>>16)&255; p[3]=(u>>24)&255; }\n"
    "    else if (k == 1) { ushort u = as_type<ushort>(half(v)); p[0]=u&255; p[1]=(u>>8)&255; }\n"
    "    else if (k == 2) { ushort u = ushort(rint(clamp(v, 0.0f, 1.0f) * 65535.0f)); p[0]=u&255; p[1]=(u>>8)&255; }\n"
    "    else if (k == 3) { p[0] = uchar(rint(clamp(v, 0.0f, 1.0f) * 255.0f)); }\n"
    "    else if (k == 4) { ushort u = as_type<ushort>(short(rint(clamp(v, -1.0f, 1.0f) * 32767.0f))); p[0]=u&255; p[1]=(u>>8)&255; }\n"
    "    else { p[0] = as_type<uchar>(char(rint(clamp(v, -1.0f, 1.0f) * 127.0f))); }\n"
    "}\n"
    "static inline uint fetch_index(const device uchar *ib, uint idx, uint indexed, int base_v, uint max_v) {\n"
    "    uint raw = (indexed == 2u)\n"
    "        ? (uint(ib[idx*4u]) | (uint(ib[idx*4u+1u]) << 8) | (uint(ib[idx*4u+2u]) << 16) | (uint(ib[idx*4u+3u]) << 24))\n"
    "        : (uint(ib[idx*2u]) | (uint(ib[idx*2u+1u]) << 8));\n"
    "    int v = int(raw) + base_v;\n"
    "    return uint(clamp(v, 0, max(int(max_v) - 1, 0)));\n"
    "}\n"
    "kernel void expand_rects_indirect(\n"
    "    const device uint *args [[buffer(0)]],\n"
    "    const device uchar *src [[buffer(1)]],\n"
    "    device uchar *dst [[buffer(2)]],\n"
    "    constant RectExpandParams &p [[buffer(3)]],\n"
    "    const device uchar *ib [[buffer(4)]],\n"
    "    uint rid [[thread_position_in_grid]]\n"
    ") {\n"
    "    uint rects = min(args[0] / 3u, p.max_rects);\n"
    "    if (rid >= rects || p.stride == 0 || p.src_verts == 0) return;\n"
    "    uint start_i = args[2];\n"
    "    uint v0, v1, v2;\n"
    "    if (p.indexed == 0u) {\n"
    "        uint last = p.src_verts - 1u;\n"
    "        v0 = min(start_i + rid * 3u, last);\n"
    "        v1 = min(v0 + 1u, last);\n"
    "        v2 = min(v0 + 2u, last);\n"
    "    } else {\n"
    "        int bv = as_type<int>(args[3]);\n"
    "        v0 = fetch_index(ib, start_i + rid * 3u, p.indexed, bv, p.src_verts);\n"
    "        v1 = fetch_index(ib, start_i + rid * 3u + 1u, p.indexed, bv, p.src_verts);\n"
    "        v2 = fetch_index(ib, start_i + rid * 3u + 2u, p.indexed, bv, p.src_verts);\n"
    "    }\n"
    "    uint s0 = v0 * p.stride;\n"
    "    uint s1 = v1 * p.stride;\n"
    "    uint s2 = v2 * p.stride;\n"
    "    uint right = 1u;\n"
    "    for (uint e = 0; e < p.elems_len; e++) {\n"
    "        uint k = p.elem_kind[e], off = p.elem_off[e], n = p.elem_n[e];\n"
    "        uint eb = elem_bytes(k);\n"
    "        if (k <= 1u && n >= 2u && off + 2u * eb <= p.stride) {\n"
    "            float2 q0 = float2(read_comp(src + s0 + off, k), read_comp(src + s0 + off + eb, k));\n"
    "            float2 q1 = float2(read_comp(src + s1 + off, k), read_comp(src + s1 + off + eb, k));\n"
    "            float2 q2 = float2(read_comp(src + s2 + off, k), read_comp(src + s2 + off + eb, k));\n"
    "            float d0 = abs(dot(q1 - q0, q2 - q0));\n"
    "            float d1 = abs(dot(q0 - q1, q2 - q1));\n"
    "            float d2 = abs(dot(q0 - q2, q1 - q2));\n"
    "            right = (d0 <= d1 && d0 <= d2) ? 0u : ((d1 <= d2) ? 1u : 2u);\n"
    "            break;\n"
    "        }\n"
    "    }\n"
    "    uint a = (right + 2u) % 3u, b = (right + 1u) % 3u;\n"
    "    uint sv[3] = { s0, s1, s2 };\n"
    "    uint map[6] = { 0u, 1u, 2u, a, b, a };\n"
    "    uint db = rid * 6u * p.stride;\n"
    "    for (uint slot = 0; slot < 6u; slot++) {\n"
    "        uint sp = sv[map[slot]], dp = db + slot * p.stride;\n"
    "        for (uint i = 0; i < p.stride; i++) dst[dp + i] = src[sp + i];\n"
    "    }\n"
    "    uint d5 = db + 5u * p.stride;\n"
    "    for (uint e = 0; e < p.elems_len; e++) {\n"
    "        uint k = p.elem_kind[e], off = p.elem_off[e], n = p.elem_n[e];\n"
    "        uint eb = elem_bytes(k);\n"
    "        uint inside = (off < p.stride) ? ((p.stride - off) / eb) : 0u;\n"
    "        uint cnt = min(n, inside);\n"
    "        for (uint c = 0; c < cnt; c++) {\n"
    "            uint co = off + c * eb;\n"
    "            float va = read_comp(src + sv[a] + co, k);\n"
    "            float vb = read_comp(src + sv[b] + co, k);\n"
    "            float vr = read_comp(src + sv[right] + co, k);\n"
    "            write_comp(dst + d5 + co, k, va + vb - vr);\n"
    "        }\n"
    "    }\n"
    "}\n"
    "kernel void rewrite_rect_indirect(device uint *args [[buffer(0)]], constant RectRewriteParams &rw [[buffer(1)]]) {\n"
    "    uint rects = min(args[0] / 3u, rw.max_rects);\n"
    "    args[0] = rects * 6u;\n"
    "    args[2] = 0u;\n"
    "    if (rw.is_indexed != 0u) args[3] = args[4];\n"
    "}\n";

struct rect_expand_params {
    uint32_t stride, max_rects, elems_len, indexed, src_verts;
    uint32_t elem_off[16], elem_kind[16], elem_n[16];
};
struct rect_rewrite_params { uint32_t max_rects, is_indexed; };

static id<MTLComputePipelineState> expand_rects_pipeline(int rewrite)
{
    static id<MTLComputePipelineState> made[2];
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        NSError *e = nil;
        id<MTLLibrary> l = [device newLibraryWithSource:[NSString stringWithUTF8String:EXPAND_RECTS_SOURCE] options:nil error:&e];
        static NSString *names[2] = {@"expand_rects_indirect", @"rewrite_rect_indirect"};
        for (int i = 0; i < 2; i++) {
            id<MTLFunction> f = [l newFunctionWithName:names[i]];
            made[i] = f ? [device newComputePipelineStateWithFunction:f error:&e] : nil;
            if (!made[i]) fprintf(stderr, "winmac_metal: expand_rects[%d] failed: %s\n", i, e.localizedDescription.UTF8String ?: "?");
        }
    });
    return made[rewrite ? 1 : 0];
}

// Compute kernels for WINMAC_AMBIENT=estimate (MSL port of ambient_estimate_set.rs::SOURCE).
#include "ambient-source.h"

static id<MTLComputePipelineState> ambient_pipeline(u64 pass)
{
    static id<MTLComputePipelineState> made[8];
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        ambient_cells = [device newBufferWithLength:(2 * 2304 + 2 + 2 * 144) * 16 options:MTLResourceStorageModeShared | MTLResourceHazardTrackingModeUntracked];
        ambient_points = [device newBufferWithLength:160 * 90 * 48 options:MTLResourceStorageModeShared | MTLResourceHazardTrackingModeUntracked];
        if (ambient_cells) { memset(ambient_cells.contents, 0, ambient_cells.length); make_resident(ambient_cells); }
        if (ambient_points) { memset(ambient_points.contents, 0, ambient_points.length); make_resident(ambient_points); }
        NSError *e = nil;
        // Safe math: the kernels' NaN checks (sane, clamp) must survive, or one NaN
        // from the title's images stays in the running mean and lights nothing.
        MTLCompileOptions *co = [MTLCompileOptions new];
        co.mathMode = MTLMathModeSafe;
        const char *recip = getenv("WINMAC_METAL_AMBIENT_RECIP");
        const char *shade = getenv("WINMAC_METAL_AMBIENT_SHADE");
        BOOL useRecip = recip && !strcmp(recip, "1");
        BOOL useShade = shade && !strcmp(shade, "1");
        const char *unroll = getenv("WINMAC_METAL_AMBIENT_UNROLL");
        BOOL useUnroll = unroll && !strcmp(unroll, "1");
        const char *ao = getenv("WINMAC_METAL_AMBIENT_UNROLL_AO");
        ambient_unroll_ao = ao && !strcmp(ao, "1");
        co.preprocessorMacros = @{@"AMBIENT_RECIP": @(useRecip ? 1 : 0), @"AMBIENT_SHADE": @(useShade ? 1 : 0),
                                  @"AMBIENT_UNROLL_AO": @(ambient_unroll_ao),
                                  @"AMBIENT_UNROLL": @(useUnroll ? 1 : 0)};
        if (useUnroll)
            fprintf(stderr, "winmac_metal: ambient gather unroll count 6 (WINMAC_METAL_AMBIENT_UNROLL=1)\n");
        if (useShade)
            fprintf(stderr, "winmac_metal: ambient shading uses reciprocals (WINMAC_METAL_AMBIENT_SHADE=1)\n");
        if (useRecip) {
            fprintf(stderr, "winmac_metal: ambient gather uses reciprocals (WINMAC_METAL_AMBIENT_RECIP=1)\n");
        }
        id<MTLLibrary> l = [device newLibraryWithSource:[NSString stringWithUTF8String:AMBIENT_SOURCE] options:co error:&e];
        if (!l) fprintf(stderr, "winmac_metal: ambient library failed: %s\n", e.localizedDescription.UTF8String ?: "?");
        static NSString *names[8] = {@"ambient_keep", @"ambient_mean", @"ambient_place", @"ambient_gather", @"ambient_raise", @"ambient_air", @"ambient_hold", @"ambient_hold_f"};
        for (int i = 0; i < 8; i++) {
            id<MTLFunction> f = [l newFunctionWithName:names[i]];
            made[i] = f ? [device newComputePipelineStateWithFunction:f error:&e] : nil;
            if (!made[i]) fprintf(stderr, "winmac_metal: ambient[%d] failed: %s\n", i, e.localizedDescription.UTF8String ?: "?");
        }
        const char *large = getenv("WINMAC_METAL_AMBIENT_LARGE_GROUPS");
        if (large && !strcmp(large, "1") && made[4]) {
            ambient_large_groups = made[4].maxTotalThreadsPerThreadgroup >= 1024;
            fprintf(stderr, "winmac_metal: ambient shading groups %s (pipeline limit %lu)\n",
                    ambient_large_groups ? "32x32" : "8x8", (unsigned long)made[4].maxTotalThreadsPerThreadgroup);
        }
        const char *reuse = getenv("WINMAC_METAL_AMBIENT_DEPTH_CACHE");
        if (reuse && !strcmp(reuse, "1") && made[3] && made[4]) {
            NSMutableDictionary *macros = [co.preprocessorMacros mutableCopy];
            macros[@"AMBIENT_DEPTH_CACHE"] = @1;
            const char *occlusion = getenv("WINMAC_METAL_AMBIENT_OCCLUSION_UNROLL");
            BOOL unrollOcclusion = occlusion ? !strcmp(occlusion, "1") : [device.name isEqualToString:@"Apple M2 Pro"];
            macros[@"AMBIENT_OCCLUSION_UNROLL"] = @(useShade && unrollOcclusion && !ambient_unroll_ao);
            co.preprocessorMacros = macros;
            id<MTLLibrary> cached = [device newLibraryWithSource:[NSString stringWithUTF8String:AMBIENT_SOURCE] options:co error:&e];
            id<MTLFunction> gather = [cached newFunctionWithName:names[3]];
            id<MTLFunction> raise = [cached newFunctionWithName:names[4]];
            if (gather && raise) {
                cached_gather = [device newComputePipelineStateWithFunction:gather error:&e];
                cached_raise = [device newComputePipelineStateWithFunction:raise error:&e];
                const char *wide = getenv("WINMAC_METAL_AMBIENT_CACHED_GROUPS");
                if (cached_raise && wide && !strcmp(wide, "1")) {
                    MTLSize limit = device.maxThreadsPerThreadgroup;
                    BOOL supported = limit.width >= 16 && limit.height >= 48 && cached_raise.maxTotalThreadsPerThreadgroup >= 768;
                    cached_raise_threads = supported ? MTLSizeMake(16, 48, 1) : MTLSizeMake(8, 8, 1);
                }
                if (cached_gather && cached_raise &&
                    (cached_raise_threads.width || !ambient_large_groups || cached_raise.maxTotalThreadsPerThreadgroup >= 1024)) {
                    ambient_depth = [device newBufferWithLength:160 * 90 * sizeof(float) options:MTLResourceStorageModePrivate];
                    if (ambient_depth) make_resident(ambient_depth);
                }
            }
            if (!ambient_depth)
                fprintf(stderr, "winmac_metal: ambient depth cache unavailable, using original pipelines\n");
        }
    });
    return pass < 8 ? made[pass] : nil;
}

static id<MTLComputePipelineState> clamp_batch_pipeline(void)
{
    static id<MTLComputePipelineState> made;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        NSError *e = nil;
        // WINMAC_METAL_MESH_N00=1: a mesh record whose first
        // count is not zero runs as (n, 1, 1). The title writes such records as (n, 0, 0), which the clamp of the other two
        // counts to at most 1 left at no groups at all: the sand next to the camera drew black. (0, y, z) stays empty.
        MTLCompileOptions *co = nil;
        const char *n00 = getenv("WINMAC_METAL_MESH_N00");
        const char *fast = getenv("WINMAC_METAL_SINGLE_CLAMP");
        NSMutableDictionary *macros = [NSMutableDictionary dictionary];
        if (fast && !strcmp(fast, "1")) macros[@"FAST_SINGLE_RECORD"] = @1;
        if (n00 && atoi(n00)) {
            macros[@"MESH_N00"] = @1;
            fprintf(stderr, "winmac_metal: mesh records (n, 0, 0) run as (n, 1, 1) (WINMAC_METAL_MESH_N00)\n");
        }
        if (macros.count) {
            co = [MTLCompileOptions new];
            co.preprocessorMacros = macros;
        }
        id<MTLLibrary> l = [device newLibraryWithSource:[NSString stringWithUTF8String:CLAMP_SOURCE] options:co error:&e];
        id<MTLFunction> f = [l newFunctionWithName:@"clamp_batch"];
        made = f ? [device newComputePipelineStateWithFunction:f error:&e] : nil;
        if (!made) fprintf(stderr, "winmac_metal: indirect clamp did not build: %s\n", e.localizedDescription.UTF8String ?: "?");
    });
    return made;
}

struct clamp_job {
    u64 in_gpu;
    u64 count_gpu;
    uint32_t out_off, kind, stride, records, counted, widest, vertices, _pad;
};
_Static_assert(sizeof(struct clamp_job) == 48, "clamp_job must match MSL ClampJob (48 bytes)");

// Keep the sizing pass and the encoder on the same direct path. The input
// starts at the first operand after the K_INDIRECT header.
static inline int direct_dispatch(const u64 *o, int mode)
{
    return mode > 0 && o[0] == 2 && o[1] && o[4] == 1 && !o[5];
}

enum indirect_fence { IND_NONE, IND_BARRIER, IND_SWITCH };
static inline enum indirect_fence indirect_fence_for(int mode, int barrier, int changed, u64 previous, u64 buffer)
{
    if (mode != 2 && mode != 3 && mode != 4) return IND_NONE;
    if (barrier) return IND_BARRIER;
    if (changed && (mode == 2 || (mode == 4 && previous != buffer))) return IND_SWITCH;
    return IND_NONE;
}

static inline u64 clamp_bytes(const u64 *o, int mode)
{
    if (direct_dispatch(o, mode)) return 0;
    u64 stride = o[0] >= 4 ? 32 : 20;
    return ((o[4] * stride + 15) & ~15ull) + sizeof(struct clamp_job);
}

// Dispatches `n_jobs` clamp_job entries written at `scratch + jobs_off`.
static void dispatch_clamp_batch(id<MTLComputeCommandEncoder> compute, id<MTLBuffer> scratch, u64 jobs_off, u64 n_jobs)
{
    id<MTLComputePipelineState> p = clamp_batch_pipeline();
    if (!p || !scratch || !n_jobs) return;
    [compute setComputePipelineState:p];
    [compute setBuffer:scratch offset:jobs_off atIndex:0];
    [compute setBuffer:scratch offset:0 atIndex:1];
    [compute setBuffer:scratch offset:0 atIndex:2];
    [compute dispatchThreadgroups:MTLSizeMake(n_jobs, 1, 1) threadsPerThreadgroup:MTLSizeMake(64, 1, 1)];
}

// What the converter's emulated stages read at buffer 5 (object and mesh).
struct __attribute__((packed)) draw_info {
    uint16_t index_type;
    uint8_t topology, threads_per_patch;
    uint16_t primitives_per_mesh_group, object_group_vertices, mesh_group_primitives;
    uint16_t geometry_instances, patches_per_object_group, control_points;
    uint64_t index_buffer;
};
_Static_assert(sizeof(struct draw_info) == 24, "the converter's draw info is 24 bytes");

static float as_float(u64 bits)
{
    uint32_t b = (uint32_t)bits;
    float f;
    memcpy(&f, &b, 4);
    return f;
}

// The stages a fence or barrier waits for or covers in a render pass.
static const MTLRenderStages ALL_RENDER = MTLRenderStageVertex | MTLRenderStageFragment | MTLRenderStageObject | MTLRenderStageMesh;

// Report the first few command buffers that caused GPU errors (not the victims
// of an earlier fault, code 1).
// WINMAC_METAL_ERROR_ENCODERS=1 (a diagnostic, off unless set): command buffers keep each encoder's state for a
// failed one's error, encoders are labelled with a letter (C compute, D the structure inputs' decode passes, B blit,
// R render, A structure builds), the stream word that began them and that command's kind, and a failed command
// buffer's line is followed by its encoders that faulted or were affected, with what the bridge noted for them
// (`notes`: a structure encoder's builds, a decode encoder's passes).
static int error_encoders(void)
{
    static int on = -1;
    if (on < 0) { const char *v = getenv("WINMAC_METAL_ERROR_ENCODERS"); on = v && v[0] && strcmp(v, "0") != 0; }
    return on;
}
static void report_error(id<MTLCommandBuffer> done, u64 serial, NSDictionary<NSString *, NSString *> *notes)
{
    static _Atomic u64 said, said_code1;
    NSError *e = done.error;
    if (e.code == 1) {
        if (atomic_fetch_add(&said_code1, 1) >= 4) return;
    } else if (atomic_fetch_add(&said, 1) >= 10) {
        return;
    }
    say_memory("a GPU error");
    fprintf(stderr, "winmac_metal: command buffer %llu failed: code %ld, %s\n", serial, (long)e.code,
            e.localizedDescription.UTF8String ?: "?");
    if (!error_encoders() || e.code == 1) return;
    NSArray<id<MTLCommandBufferEncoderInfo>> *infos = e.userInfo[MTLCommandBufferEncoderInfoErrorKey];
    u64 states[5] = {0};
    for (id<MTLCommandBufferEncoderInfo> info in infos) {
        MTLCommandEncoderErrorState st = info.errorState;
        if ((u64)st < 5) states[st]++;
        if (st != MTLCommandEncoderErrorStateFaulted && st != MTLCommandEncoderErrorStateAffected) continue;
        NSString *note = notes[info.label];
        fprintf(stderr, "winmac_metal: command buffer %llu: encoder %s %s%s%s\n", serial, info.label.UTF8String ?: "(no label)",
                st == MTLCommandEncoderErrorStateFaulted ? "FAULTED" : "affected", note ? ": " : "", note ? note.UTF8String : "");
    }
    fprintf(stderr, "winmac_metal: command buffer %llu: %lu encoders: %llu unknown, %llu completed, %llu affected, %llu pending, %llu faulted\n",
            serial, (unsigned long)infos.count, states[0], states[1], states[2], states[3], states[4]);
}

// WINMAC_METAL_RT: Metal acceleration structures beside the console's (crates/winmac-gpu/src/metal/rt.rs). Unlike
// D3D12 structures, which live at card addresses, a Metal structure is an object, built here from stream commands in
// the order the title's list has them.
//
// A bottom level's geometry, 13 words: vertex buffer, offset, stride, MTLAttributeFormat, index buffer, offset, index
// type (0 none, 1 16-bit, 2 32-bit), triangles, opaque, transform buffer (0: none), offset (48 bytes, row-major), the
// bytes the build reads of the vertex buffer from its offset, and of the index buffer.
//
// A geometry's buffers are title memory, resolved when its list is submitted. Title memory that is no longer mapped by
// then resolves to the layer's 1 MiB scratch buffer (`unmapped`, its handle; 0 where none is told): a build would read
// a whole vertex range out of it, or whatever indices lie in it. Such a geometry, and one whose buffer is shorter than
// what the build reads, is built with no triangle (it keeps its place, and so its index) and counted.
#define RT_GEOMETRY_WORDS 13
static _Atomic u64 rt_emptied;
static MTLPrimitiveAccelerationStructureDescriptor *rt_bottom(const u64 *g, u64 n, u64 usage, u64 unmapped)
{
    NSMutableArray *list = [NSMutableArray arrayWithCapacity:n];
    for (u64 i = 0; i < n; i++, g += RT_GEOMETRY_WORDS) {
        MTLAccelerationStructureTriangleGeometryDescriptor *d = [MTLAccelerationStructureTriangleGeometryDescriptor descriptor];
        u64 triangles = g[7];
        if (triangles) {
            int gone = unmapped && (g[0] == unmapped || (g[6] && g[4] == unmapped));
            __unsafe_unretained id<MTLBuffer> vb = g[0] ? OBJ(g[0]) : nil, ib = (g[6] && g[4]) ? OBJ(g[4]) : nil;
            int vshort = !vb || g[1] + g[11] > vb.length, ishort = g[6] && (!ib || g[5] + g[12] > ib.length);
            // (Usage bit 9: the descriptor is for the device's sizes alone and may name no buffer.)
            if (!(usage & 0x200) && (gone || vshort || ishort)) {
                u64 k = atomic_fetch_add(&rt_emptied, 1);
                if (k < 20 || k % 1000 == 0)
                    fprintf(stderr, "winmac_metal: a structure build's geometry is built with no triangle (%llu so far): %s (%llu triangles; "
                            "vertices: %llu bytes from %llu of %lu; indices: %llu bytes from %llu of %lu)\n", k + 1,
                            gone ? "its title memory is no longer mapped" : vshort ? "its vertex buffer is shorter than the build reads"
                            : "its index buffer is shorter than the build reads", triangles, g[11], g[1], (unsigned long)vb.length,
                            g[12], g[5], (unsigned long)ib.length);
                triangles = 0;
            }
        }
        d.vertexBuffer = g[0] ? OBJ(g[0]) : nil;
        d.vertexBufferOffset = g[1];
        d.vertexStride = g[2];
        d.vertexFormat = (MTLAttributeFormat)g[3];
        if (g[6]) {
            d.indexBuffer = g[4] ? OBJ(g[4]) : nil;
            d.indexBufferOffset = g[5];
            d.indexType = g[6] == 2 ? MTLIndexTypeUInt32 : MTLIndexTypeUInt16;
        }
        d.triangleCount = triangles;
        d.opaque = g[8] != 0;
        if (g[9]) {
            d.transformationMatrixBuffer = OBJ(g[9]);
            d.transformationMatrixBufferOffset = g[10];
            d.transformationMatrixLayout = MTLMatrixLayoutRowMajor;
        }
        [list addObject:d];
    }
    MTLPrimitiveAccelerationStructureDescriptor *p = [MTLPrimitiveAccelerationStructureDescriptor descriptor];
    p.geometryDescriptors = list;
    p.usage = (MTLAccelerationStructureUsage)(usage & 0xff);
    return p;
}
// A top level of indirect instances: 72-byte records that name their bottom level by resource ID, 3x4 transforms
// row-major as D3D12 has them, the count read from a buffer when the build runs.
static MTLIndirectInstanceAccelerationStructureDescriptor *rt_top(u64 instances, u64 instances_at, u64 count, u64 count_at, u64 most, u64 usage)
{
    MTLIndirectInstanceAccelerationStructureDescriptor *d = [MTLIndirectInstanceAccelerationStructureDescriptor descriptor];
    d.instanceDescriptorBuffer = instances ? OBJ(instances) : nil;
    d.instanceDescriptorBufferOffset = instances_at;
    d.instanceDescriptorStride = sizeof(MTLIndirectAccelerationStructureInstanceDescriptor);
    d.maxInstanceCount = most;
    d.instanceCountBuffer = count ? OBJ(count) : nil;
    d.instanceCountBufferOffset = count_at;
    d.instanceDescriptorType = MTLAccelerationStructureInstanceDescriptorTypeIndirect;
    d.instanceTransformationMatrixLayout = MTLMatrixLayoutRowMajor;
    d.usage = (MTLAccelerationStructureUsage)usage;
    return d;
}
// The builds of one submission take their scratch from one private buffer, each a range of its own (rounded to 256
// bytes); a submission that needs more than RT_SCRATCH_MOST ends its encoder (a fence) and starts at 0 again.
#define RT_SCRATCH_MOST (64ull << 20)

// WINMAC_METAL_RT_VIEW: a map of a top level. One ray a texel straight down (-z) from `top`, over a square
// of `span` to each side of the centre; a hit's colour is its instance's (a hash of the user ID) made brighter with
// its height between `low` and `high`, a miss is dark. `counts` gets the rays that hit and the sum of the hit
// instances' user IDs, for the test that compares them with a ray-triangle loop on the CPU.
struct rt_view_args { float cx, cy, span, top, low, high; uint32_t width, height; };
static const char *const RT_VIEW_SOURCE =
    "#include <metal_stdlib>\n"
    "using namespace metal;\n"
    "using namespace raytracing;\n"
    "struct Args { float cx, cy, span, top, low, high; uint width, height; };\n"
    "kernel void rt_view(texture2d<float, access::write> out [[texture(0)]],\n"
    "                    instance_acceleration_structure scene [[buffer(0)]],\n"
    "                    constant Args &a [[buffer(1)]],\n"
    "                    device atomic_uint *counts [[buffer(2)]],\n"
    "                    uint2 at [[thread_position_in_grid]]) {\n"
    "    if (at.x >= a.width || at.y >= a.height) return;\n"
    "    float2 uv = (float2(at) + 0.5f) / float2(a.width, a.height) * 2.0f - 1.0f;\n"
    "    ray r;\n"
    "    r.origin = float3(a.cx + uv.x * a.span, a.cy - uv.y * a.span, a.top);\n"
    "    r.direction = float3(0.0f, 0.0f, -1.0f);\n"
    "    r.min_distance = 0.0f;\n"
    "    r.max_distance = INFINITY;\n"
    "    intersection_params params;\n"
    "    params.assume_geometry_type(geometry_type::triangle);\n"
    "    params.force_opacity(forced_opacity::opaque);\n"
    "    params.accept_any_intersection(false);\n"
    "    intersection_query<instancing, triangle_data> q;\n"
    "    q.reset(r, scene, 0xFFu, params);\n"
    "    q.next();\n"
    "    float4 colour = float4(0.02f, 0.02f, 0.04f, 1.0f);\n"
    "    if (q.get_committed_intersection_type() == intersection_type::triangle) {\n"
    "        uint id = q.get_committed_user_instance_id() & 0xFFFFFFu;\n"
    "        float z = a.top - q.get_committed_distance();\n"
    "        float h = saturate((z - a.low) / max(a.high - a.low, 1e-3f));\n"
    "        uint x = id * 2654435761u + 0x9e3779b9u;\n"
    "        x ^= x >> 15; x *= 2246822519u; x ^= x >> 13;\n"
    "        float3 tint = float3(float(x & 255u), float((x >> 8) & 255u), float((x >> 16) & 255u)) / 255.0f;\n"
    "        colour = float4((0.35f + 0.65f * tint) * (0.25f + 0.75f * h), 1.0f);\n"
    "        atomic_fetch_add_explicit(&counts[0], 1u, memory_order_relaxed);\n"
    "        atomic_fetch_add_explicit(&counts[1], id, memory_order_relaxed);\n"
    "    }\n"
    "    out.write(colour, at);\n"
    "}\n";
// Where a run of the view with no counts buffer counts (its texture, `rt_view_tex`, is drawn by `draw_panels`).
static id<MTLBuffer> rt_view_counts;
static id<MTLComputePipelineState> rt_view_pipeline(void)
{
    static id<MTLComputePipelineState> made;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        NSError *e = nil;
        id<MTLLibrary> l = [device newLibraryWithSource:[NSString stringWithUTF8String:RT_VIEW_SOURCE] options:nil error:&e];
        if (!l) fprintf(stderr, "winmac_metal: the structure view's library failed: %s\n", e.localizedDescription.UTF8String ?: "?");
        id<MTLFunction> f = [l newFunctionWithName:@"rt_view"];
        made = f ? [device newComputePipelineStateWithFunction:f error:&e] : nil;
        if (!made) fprintf(stderr, "winmac_metal: the structure view's pipeline failed: %s\n", e.localizedDescription.UTF8String ?: "?");
        rt_view_counts = [device newBufferWithLength:16 options:MTLResourceStorageModeShared | MTLResourceHazardTrackingModeUntracked];
        if (rt_view_counts) make_resident(rt_view_counts);
    });
    return made;
}
// A view of another size replaces the texture; the old one is kept in `keep` (the submission's, held until it has
// run): work encoded earlier may still name it, and command buffers retain nothing. (The game asks one size; the
// tests ask two, and one's texture was released under another's trace: an Invalid Resource error.)
static id<MTLTexture> rt_view_texture(NSUInteger w, NSUInteger h, NSMutableArray * __strong *keep)
{
    if (rt_view_tex && rt_view_tex.width == w && rt_view_tex.height == h) return rt_view_tex;
    if (rt_view_tex) {
        if (!*keep) *keep = [NSMutableArray new];
        [*keep addObject:rt_view_tex];
        defer_unresident(rt_view_tex);
    }
    MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatBGRA8Unorm width:w height:h mipmapped:NO];
    d.usage = MTLTextureUsageShaderRead | MTLTextureUsageShaderWrite;
    d.storageMode = MTLStorageModePrivate;
    d.hazardTrackingMode = MTLHazardTrackingModeUntracked;
    rt_view_tex = [device newTextureWithDescriptor:d];
    if (rt_view_tex) make_resident(rt_view_tex);
    return rt_view_tex;
}

// rt.rs allocates a private decode buffer per build call and a separate
// position pool. Only consecutive writes to the same private output can
// overlap in time. Keep a bounding interval for ALL writes since the last
// barrier, so a backwards allocation cannot overlap an earlier dispatch.
struct rt_write_run { u64 pass, buffer, lo, hi; };
static inline int rt_independent(struct rt_write_run *run, u64 pass, u64 buffer,
                                 u64 start, u64 end, int aliases)
{
    if (aliases || end <= start) {
        run->buffer = 0;
        return 0;
    }
    if (run->buffer == buffer && run->pass == pass && (start >= run->hi || end <= run->lo)) {
        if (start < run->lo) run->lo = start;
        if (end > run->hi) run->hi = end;
        return 1;
    }
    *run = (struct rt_write_run){pass, buffer, start, end};
    return 0;
}

static int rt_overlap_on(void)
{
    static int enabled;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        const char *v = getenv("WINMAC_METAL_RT_OVERLAP");
        enabled = !v || strcmp(v, "0") != 0;
    });
    return enabled;
}

// WINMAC_METAL_RT_DECODE: the console's two input formats no Metal build takes, decoded by a compute pass ahead of the
// build (K_RT_DECODE). The kernels are the HLSL passes DECODE and POSITIONS of a D3D12 builder in Metal shading
// language, thread for thread and store for store. Added here: a read past the source's `limit` words gives
// 0 (the source is title memory, and a block number or a count out of a damaged buffer must not read past its wrap),
// and an index of `most` or more makes its triangle 0 0 0 (the build must not read past the vertices; 0: none is).
//  - rt_indices: index format 53 as 16-bit indices, a pair of triangles a thread, 12 bytes a pair. At `bias` bytes:
//    a 12-byte header (dword 0 bits 16:0 the block records, dword 1 the triangle dwords), the 16-byte block records,
//    a dword a triangle (corners in bits 6:0, 13:7, 20:14, block in 31:21), then the 16-bit indices; a block's base
//    in indices is its record's dword 0 bit 14 << 16 | dword 1 bits 15:0. `arg`: corners 0 and 2 change places.
//  - rt_positions: vertex format 16 as packed float3, a vertex a thread. At `bias` bytes the 32-byte header (offset,
//    a mode dword, scale), then the vertices `arg` bytes apart: two dwords d0, d1; a = d0 >> 8, b = (d1 & 0xFFFF) << 8
//    | (d0 & 0xFF), c = d1 >> 16; p = (a, b, c) * scale + offset; the mode orders them: 0 (p2, p1, p0), 1 (p1, p2,
//    p0), any other (p0, p1, p2). The multiply and the add stay two operations, as the CPU reference has them.
struct rt_decode_args { uint32_t count, arg, bias, limit, most; };
static const char *const RT_DECODE_SOURCE =
    "#include <metal_stdlib>\n"
    "using namespace metal;\n"
    "#pragma METAL fp contract(off)\n"
    "struct Args { uint count, arg, bias, limit, most; };\n"
    "static inline uint word(const device uint *src, constant Args &a, uint byte) {\n"
    "    uint i = (a.bias + byte) >> 2;\n"
    "    return i < a.limit ? src[i] : 0u;\n"
    "}\n"
    "static inline uint u16at(const device uint *src, constant Args &a, uint o) {\n"
    "    uint abs_b = a.bias + o;\n"
    "    uint i = abs_b >> 2;\n"
    "    uint w = i < a.limit ? src[i] : 0u;\n"
    "    return (w >> ((abs_b & 2u) * 8u)) & 0xFFFFu;\n"
    "}\n"
    "static uint3 corners(const device uint *src, constant Args &a, uint t, uint first, uint words, device atomic_uint *diag) {\n"
    "    if (t >= a.count || t >= words) return uint3(0u);\n"
    "    uint tri = word(src, a, first + 4u * t);\n"
    "    uint rec = 12u + 16u * (tri >> 21);\n"
    "    uint base = (((word(src, a, rec) >> 14) & 1u) << 16) | (word(src, a, rec + 4u) & 0xFFFFu);\n"
    "    uint at = first + 4u * words;\n"
    "    uint c0 = tri & 0x7Fu, c1 = (tri >> 7) & 0x7Fu, c2 = (tri >> 14) & 0x7Fu;\n"
    "    if (a.arg != 0u) { uint c = c0; c0 = c2; c2 = c; }\n"
    "    uint3 i = uint3(u16at(src, a, at + 2u * (base + c0)), u16at(src, a, at + 2u * (base + c1)), u16at(src, a, at + 2u * (base + c2)));\n"
    "    if (a.most != 0u && any(i >= uint3(a.most))) {\n"
    "        atomic_fetch_add_explicit(&diag[3], 1u, memory_order_relaxed);\n"
    "        return uint3(0u);\n"
    "    }\n"
    "    return i;\n"
    "}\n"
    "#ifdef WM_BATCH\n"
    "struct Job { ulong src, dst; Args args; uint pad; };\n"
    "struct Batch { ushort groups[256]; Job jobs[32]; };\n"
    "#define DECODE(name, tid) kernel void name(constant Batch &batch [[buffer(0)]], device atomic_uint *diag [[buffer(3)]], uint group [[threadgroup_position_in_grid]], uint lane [[thread_index_in_threadgroup]]) { \\\n"
    "    uint tag = batch.groups[group]; constant Job &job = batch.jobs[tag >> 8]; \\\n"
    "    const device uint *src = (const device uint *)job.src; device uint *out = (device uint *)job.dst; \\\n"
    "    constant Args &a = job.args; uint tid = (tag & 255u) * 64u + lane;\n"
    "#else\n"
    "#define DECODE(name, tid) kernel void name(const device uint *src [[buffer(0)]], device uint *out [[buffer(1)]], \\\n"
    "    constant Args &a [[buffer(2)]], device atomic_uint *diag [[buffer(3)]], uint tid [[thread_position_in_grid]]) {\n"
    "#endif\n"
    "DECODE(rt_indices, p)\n"
    "    if (2u * p >= a.count) return;\n"
    "    uint blocks = word(src, a, 0u) & 0x1FFFFu;\n"
    "    uint words = word(src, a, 4u);\n"
    "    uint first = 12u + 16u * blocks;\n"
    "    uint3 x = corners(src, a, 2u * p, first, words, diag);\n"
    "    uint3 y = corners(src, a, 2u * p + 1u, first, words, diag);\n"
    "    out[3u * p] = x.x | (x.y << 16);\n"
    "    out[3u * p + 1u] = x.z | (y.x << 16);\n"
    "    out[3u * p + 2u] = y.y | (y.z << 16);\n"
    "}\n"
    "DECODE(rt_positions, v)\n"
    "    if (v >= a.count) return;\n"
    "    float3 offset = float3(as_type<float>(word(src, a, 0u)), as_type<float>(word(src, a, 4u)), as_type<float>(word(src, a, 8u)));\n"
    "    uint mode = word(src, a, 12u);\n"
    "    float3 scale = float3(as_type<float>(word(src, a, 16u)), as_type<float>(word(src, a, 20u)), as_type<float>(word(src, a, 24u)));\n"
    "    uint d0 = word(src, a, 32u + a.arg * v), d1 = word(src, a, 36u + a.arg * v);\n"
    "    float3 q = float3(float(d0 >> 8), float(((d1 & 0xFFFFu) << 8) | (d0 & 0xFFu)), float(d1 >> 16));\n"
    "    float3 m = q * scale;\n"
    "    float3 p = m + offset;\n"
    "    float3 o = mode == 0u ? p.zyx : (mode == 1u ? p.yzx : p);\n"
    "    if (!all(isfinite(o)) || any(abs(o) > 100000.0f)) {\n"
    "        atomic_fetch_add_explicit(&diag[2], 1u, memory_order_relaxed);\n"
    "        out[3u * v] = 0x7FC00000u;\n"
    "        out[3u * v + 1u] = 0x7FC00000u;\n"
    "        out[3u * v + 2u] = 0x7FC00000u;\n"
    "    } else {\n"
    "        out[3u * v] = as_type<uint>(o.x);\n"
    "        out[3u * v + 1u] = as_type<uint>(o.y);\n"
    "        out[3u * v + 2u] = as_type<uint>(o.z);\n"
    "    }\n"
    "}\n"
    "static uint3 plain16_tri(const device uint *src, constant Args &a, uint t, device atomic_uint *diag) {\n"
    "    if (t >= a.count) return uint3(0u);\n"
    "    uint o = 6u * t;\n"
    "    uint3 i = uint3(u16at(src, a, o), u16at(src, a, o + 2u), u16at(src, a, o + 4u));\n"
    "    if (a.most != 0u && any(i >= uint3(a.most))) {\n"
    "        atomic_fetch_add_explicit(&diag[0], 1u, memory_order_relaxed);\n"
    "        return uint3(0u);\n"
    "    }\n"
    "    return i;\n"
    "}\n"
    "DECODE(rt_plain_indices16, p)\n"
    "    if (2u * p >= a.count) return;\n"
    "    uint3 x = plain16_tri(src, a, 2u * p, diag);\n"
    "    uint3 y = plain16_tri(src, a, 2u * p + 1u, diag);\n"
    "    out[3u * p] = x.x | (x.y << 16);\n"
    "    out[3u * p + 1u] = x.z | (y.x << 16);\n"
    "    out[3u * p + 2u] = y.y | (y.z << 16);\n"
    "}\n"
    "DECODE(rt_plain_indices32, t)\n"
    "    if (t >= a.count) return;\n"
    "    uint o = 12u * t;\n"
    "    uint3 i = uint3(word(src, a, o), word(src, a, o + 4u), word(src, a, o + 8u));\n"
    "    if (a.most != 0u && any(i >= uint3(a.most))) {\n"
    "        atomic_fetch_add_explicit(&diag[1], 1u, memory_order_relaxed);\n"
    "        i = uint3(0u);\n"
    "    }\n"
    "    out[3u * t] = i.x;\n"
    "    out[3u * t + 1u] = i.y;\n"
    "    out[3u * t + 2u] = i.z;\n"
    "}\n"
    "DECODE(rt_float3_positions, v)\n"
    "    if (v >= a.count) return;\n"
    "    uint base = a.arg * v;\n"
    "    uint ux = word(src, a, base);\n"
    "    uint uy = word(src, a, base + 4u);\n"
    "    uint uz = word(src, a, base + 8u);\n"
    "    float3 p = float3(as_type<float>(ux), as_type<float>(uy), as_type<float>(uz));\n"
    "    if (!all(isfinite(p)) || any(abs(p) > 100000.0f)) {\n"
    "        atomic_fetch_add_explicit(&diag[4], 1u, memory_order_relaxed);\n"
    "        out[3u * v] = 0x7FC00000u;\n"
    "        out[3u * v + 1u] = 0x7FC00000u;\n"
    "        out[3u * v + 2u] = 0x7FC00000u;\n"
    "    } else {\n"
    "        out[3u * v] = ux;\n"
    "        out[3u * v + 1u] = uy;\n"
    "        out[3u * v + 2u] = uz;\n"
    "    }\n"
    "}\n";
#define WINMAC_HAVE_RT_DIAG 1
static id<MTLBuffer> rt_diag_buffer(void)
{
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        rt_diag_buf = [device newBufferWithLength:64 options:MTLResourceStorageModeShared | MTLResourceHazardTrackingModeUntracked];
        if (rt_diag_buf) {
            memset(rt_diag_buf.contents, 0, 64);
            make_resident(rt_diag_buf);
        }
    });
    return rt_diag_buf;
}
static id<MTLComputePipelineState> rt_decode_variant(u64 pass, bool batch)
{
    static id<MTLComputePipelineState> made[2][5];
    static dispatch_once_t once[2];
    dispatch_once(&once[batch], ^{
        NSError *e = nil;
        MTLCompileOptions *opts = [MTLCompileOptions new];
        opts.mathMode = MTLMathModeSafe;
        if (batch) opts.preprocessorMacros = @{@"WM_BATCH": @1};
        id<MTLLibrary> l = [device newLibraryWithSource:[NSString stringWithUTF8String:RT_DECODE_SOURCE] options:opts error:&e];
        if (!l) fprintf(stderr, "winmac_metal: the structure inputs' decode library failed: %s\n", e.localizedDescription.UTF8String ?: "?");
        static const char *const names[5] = { "rt_indices", "rt_positions", "rt_plain_indices16", "rt_plain_indices32", "rt_float3_positions" };
        for (int i = 0; i < 5; i++) {
            id<MTLFunction> f = [l newFunctionWithName:[NSString stringWithUTF8String:names[i]]];
            made[batch][i] = f ? [device newComputePipelineStateWithFunction:f error:&e] : nil;
            if (!made[batch][i]) fprintf(stderr, "winmac_metal: the decode pipeline %s failed: %s\n", names[i], e.localizedDescription.UTF8String ?: "?");
        }
    });
    return pass < 5 ? made[batch][pass] : nil;
}

static id<MTLComputePipelineState> rt_decode_pipeline(u64 pass)
{
    return rt_decode_variant(pass, false);
}

// WINMAC_METAL_RT_POSITIONS_MB: a bottom level's copy of its triangles' positions for the replacements that read the
// hit triangle's vertices (K_RT_POSITIONS; crates/winmac-gpu/src/metal/rt.rs, the positions' pool). The kernel is
// the HLSL pass TRIANGLES of a D3D12 builder in Metal shading language: a thread a triangle (the HLSL pass's
// threads step over them), 36 bytes each at `area` + 36 (`first` + t) of the copy: its three vertices' float3 in the
// order of its indices, after the geometry's 3x4 transform. A vertex is decoded as the build reads its format (here
// by MTLAttributeFormat, the number the build is given): UNORM n / (2^b - 1), SNORM max(n / (2^(b-1) - 1), -1), a
// two-component format's z 0. An index past the vertices reads the last vertex. Added here: the copy's header is
// written on the CPU by the caller, and a read past a source's `limit` words gives 0 (as rt_decode).
struct rt_positions_args { uint32_t triangles, first, area, format, stride, vertices, vbias, vlimit, index_size, ibias, ilimit, transform; };
static const char *const RT_POSITIONS_SOURCE =
    "#include <metal_stdlib>\n"
    "using namespace metal;\n"
    "#pragma METAL fp contract(off)\n"
    "struct Args { uint triangles, first, area, format, stride, vertices, vbias, vlimit, index_size, ibias, ilimit, transform; };\n"
    "static inline uint vword(const device uint *vb, constant Args &a, uint byte) {\n"
    "    uint i = (a.vbias + byte) >> 2;\n"
    "    return i < a.vlimit ? vb[i] : 0u;\n"
    "}\n"
    "static inline uint half_at(const device uint *vb, constant Args &a, uint b) { return (vword(vb, a, b & ~3u) >> ((b & 2u) * 8u)) & 0xFFFFu; }\n"
    "static inline uint byte_at(const device uint *vb, constant Args &a, uint b) { return (vword(vb, a, b & ~3u) >> ((b & 3u) * 8u)) & 0xFFu; }\n"
    "static inline float hf(uint h) { return float(as_type<half>(ushort(h))); }\n"
    "static inline float unorm16(uint h) { return float(h) / 65535.0f; }\n"
    "static inline float snorm16(uint h) { return max(float(int(h << 16) >> 16) / 32767.0f, -1.0f); }\n"
    "static inline float unorm8(uint b) { return float(b) / 255.0f; }\n"
    "static inline float snorm8(uint b) { return max(float(int(b << 24) >> 24) / 127.0f, -1.0f); }\n"
    "static float3 vertex_at(const device uint *vb, constant Args &a, uint v) {\n"
    "    uint b = a.stride * min(v, a.vertices - 1u);\n"
    "    switch (a.format) {\n"
    "    case 30u: return float3(as_type<float>(vword(vb, a, b)), as_type<float>(vword(vb, a, b + 4u)), as_type<float>(vword(vb, a, b + 8u)));\n"
    "    case 27u: return float3(hf(half_at(vb, a, b)), hf(half_at(vb, a, b + 2u)), hf(half_at(vb, a, b + 4u)));\n"
    "    case 25u: return float3(hf(half_at(vb, a, b)), hf(half_at(vb, a, b + 2u)), 0.0f);\n"
    "    case 24u: return float3(snorm16(half_at(vb, a, b)), snorm16(half_at(vb, a, b + 2u)), snorm16(half_at(vb, a, b + 4u)));\n"
    "    case 22u: return float3(snorm16(half_at(vb, a, b)), snorm16(half_at(vb, a, b + 2u)), 0.0f);\n"
    "    case 21u: return float3(unorm16(half_at(vb, a, b)), unorm16(half_at(vb, a, b + 2u)), unorm16(half_at(vb, a, b + 4u)));\n"
    "    case 19u: return float3(unorm16(half_at(vb, a, b)), unorm16(half_at(vb, a, b + 2u)), 0.0f);\n"
    "    case 41u: { uint w = vword(vb, a, b); return float3(float(w & 0x3FFu), float((w >> 10) & 0x3FFu), float((w >> 20) & 0x3FFu)) / 1023.0f; }\n"
    "    case 9u: return float3(unorm8(byte_at(vb, a, b)), unorm8(byte_at(vb, a, b + 1u)), unorm8(byte_at(vb, a, b + 2u)));\n"
    "    case 12u: return float3(snorm8(byte_at(vb, a, b)), snorm8(byte_at(vb, a, b + 1u)), snorm8(byte_at(vb, a, b + 2u)));\n"
    "    case 7u: return float3(unorm8(byte_at(vb, a, b)), unorm8(byte_at(vb, a, b + 1u)), 0.0f);\n"
    "    case 10u: return float3(snorm8(byte_at(vb, a, b)), snorm8(byte_at(vb, a, b + 1u)), 0.0f);\n"
    "    }\n"
    "    return float3(0.0f);\n"
    "}\n"
    "static uint index_of(const device uint *ib, constant Args &a, uint k) {\n"
    "    if (a.index_size == 0u) return k;\n"
    "    uint b = a.ibias + a.index_size * k, i = b >> 2;\n"
    "    uint w = i < a.ilimit ? ib[i] : 0u;\n"
    "    return a.index_size == 2u ? (w >> ((b & 2u) * 8u)) & 0xFFFFu : w;\n"
    "}\n"
    "kernel void rt_positions(const device uint *vb [[buffer(0)]], const device uint *ib [[buffer(1)]], const device float *tf [[buffer(2)]],\n"
    "                         device uint *out [[buffer(3)]], constant Args &a [[buffer(4)]], device atomic_uint *diag [[buffer(5)]],\n"
    "                         uint t [[thread_position_in_grid]]) {\n"
    "    if (t >= a.triangles) return;\n"
    "    uint at = (a.area + 36u * (a.first + t)) >> 2;\n"
    "    for (uint c = 0u; c < 3u; c++) {\n"
    "        float3 p = vertex_at(vb, a, index_of(ib, a, 3u * t + c));\n"
    "        if (a.transform != 0u) {\n"
    "            float3 q;\n"
    "            q.x = dot(float3(tf[0], tf[1], tf[2]), p) + tf[3];\n"
    "            q.y = dot(float3(tf[4], tf[5], tf[6]), p) + tf[7];\n"
    "            q.z = dot(float3(tf[8], tf[9], tf[10]), p) + tf[11];\n"
    "            p = q;\n"
    "        }\n"
    "        if (any(isinf(p)) || any(abs(p) > 100000.0f)) {\n"
    "            atomic_fetch_add_explicit(&diag[5], 1u, memory_order_relaxed);\n"
    "        }\n"
    "        out[at + 3u * c] = as_type<uint>(p.x);\n"
    "        out[at + 3u * c + 1u] = as_type<uint>(p.y);\n"
    "        out[at + 3u * c + 2u] = as_type<uint>(p.z);\n"
    "    }\n"
    "}\n";
static id<MTLComputePipelineState> rt_positions_pipeline(void)
{
    static id<MTLComputePipelineState> made;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        NSError *e = nil;
        MTLCompileOptions *opts = [MTLCompileOptions new];
        opts.mathMode = MTLMathModeSafe;
        id<MTLLibrary> l = [device newLibraryWithSource:[NSString stringWithUTF8String:RT_POSITIONS_SOURCE] options:opts error:&e];
        id<MTLFunction> f = [l newFunctionWithName:@"rt_positions"];
        made = f ? [device newComputePipelineStateWithFunction:f error:&e] : nil;
        if (!made) fprintf(stderr, "winmac_metal: the triangles' positions pipeline failed: %s\n", e.localizedDescription.UTF8String ?: "?");
    });
    return made;
}

// 7: encodes one stream into one command buffer and commits it. `serial`
// gets the number the completion word reaches when the GPU has finished it.
// `bad` names the word where decoding stopped, when it did.
struct submit_args { u64 stream, words, ok, serial, bad; };
struct wait_args { u64 serial, timeout_ms, done; };
static id<MTLCounterSet> gt_set;
// WINMAC_METAL_GPU_TIMES=1: GPU timestamps at the start and end of every
// compute and render encoder, summed per kind and printed every 5 s with the
// five longest encoders (their dispatch or draw count, the first dispatch's
// groups and threads, a pass's size). For finding what the GPU time is spent
// on; off by default (a counter sample buffer is made for every submission).
#define GT_MAX 1024
struct gt_rec { uint32_t kind, calls, w, h, gx, gy, gz, tx, ty, tz; u64 pipe; uint32_t pipes; u64 last_pipe;
                // What was encoded untimed since the encoder ahead: buffer copies, fills, texture copies (uploads, downloads), and the buffers' bytes.
                uint32_t pre_copies, pre_fills, pre_tex; u64 pre_bytes; };
static int gt_env_level(void)
{
    static int lvl = -1;
    if (lvl < 0) {
        const char *e = getenv("WINMAC_METAL_GPU_TIMES");
        lvl = (e && e[0]) ? atoi(e) : 0;
        if (lvl < 0) lvl = 0;
    }
    return lvl;
}
static int gt_enabled(void)
{
    static int on = -1;
    if (on < 0) {
        on = 0;
        if (gt_env_level() > 0 && [device supportsCounterSampling:MTLCounterSamplingPointAtStageBoundary]) {
            for (id<MTLCounterSet> cs in device.counterSets)
                if ([cs.name isEqualToString:MTLCommonCounterSetTimestamp]) { gt_set = cs; on = 1; }
        }
        fprintf(stderr, "winmac_metal: GPU timestamps per encoder %s\n", on ? "on" : "off (WINMAC_METAL_GPU_TIMES unset or not supported)");
    }
    return on;
}
static os_unfair_lock gt_lock = OS_UNFAIR_LOCK_INIT;
static struct {
    int clock_set; u64 cpu0, gpu0; double ns_per_tick;
    double ms[2]; u64 enc[2], calls[2], submits, last_ns;
    double top_ms[5]; struct gt_rec top[5];
    // Render passes summed per size (the top five hide how many small ones add up).
    struct { uint32_t w, h; u64 passes, draws; double ms; } sz[12];
    // Compute encoders summed by their first pipeline: encoders, dispatches, those with more than one pipeline, ms.
    struct { u64 pipe, enc, calls, mixed; double ms; uint32_t gx, gy, gz, tx, ty, tz; } pp[2048];
} gt;
static void gt_account_timestamps(const uint64_t *t, const struct gt_rec *rec, int n, int raw_ticks)
{
    if (!t || n <= 0) return;
    MTLTimestamp cpu = 0, gpu = 0;
    if (!raw_ticks) [device sampleTimestamps:&cpu gpuTimestamp:&gpu];
    os_unfair_lock_lock(&gt_lock);
    double ns_per_tick = 0;
    if (raw_ticks) {
        static double gt_mtl4_ns_per_tick = 0;
        if (gt_mtl4_ns_per_tick <= 0) {
            if (@available(macOS 26.0, *)) {
                if ([device respondsToSelector:@selector(queryTimestampFrequency)]) {
                    uint64_t freq = [device queryTimestampFrequency];
                    if (freq > 0) gt_mtl4_ns_per_tick = 1e9 / (double)freq;
                }
            }
        }
        ns_per_tick = gt_mtl4_ns_per_tick > 0 ? gt_mtl4_ns_per_tick : gt.ns_per_tick;
    } else {
        if (!gt.clock_set) { gt.clock_set = 1; gt.cpu0 = cpu; gt.gpu0 = gpu; }
        else if (cpu > gt.cpu0 + 200000000ull && gpu > gt.gpu0) {
            gt.ns_per_tick = (double)(cpu - gt.cpu0) / (double)(gpu - gt.gpu0);
        }
        ns_per_tick = gt.ns_per_tick;
    }
    if (ns_per_tick > 0) {
        // WINMAC_METAL_GPU_TIMES=4: every encoder of a submission with its start and length on the GPU's clock, in
        // the order encoded, and what was encoded untimed ahead of it, for four submissions of 60 encoders or more
        // (the 300th, 600th, 900th and 1,200th). For seeing whose time an interval is: the encoders run one after
        // another, each starting where the one ahead ended.
        { static int line_on = -1; static unsigned seen;
          if (line_on < 0) { const char *e = getenv("WINMAC_METAL_GPU_TIMES"); line_on = e && atoi(e) == 4; }
          if (line_on && n >= 60) {
              unsigned k = ++seen;
              if (k == 300 || k == 600 || k == 900 || k == 1200) {
                  uint64_t base = ~0ull;
                  double sum = 0, hi = 0;
                  for (int j = 0; j < n; j++) { uint64_t a = t[2 * j], b = t[2 * j + 1]; if (!a || a == ~0ull || b == ~0ull || b < a) continue;
                      sum += (double)(b - a); if (a < base) base = a; if ((double)b > hi) hi = (double)b; }
                  fprintf(stderr, "winmac_metal: timeline %u: %d encoders in the submission, their times add up to %.2f ms, first start to last end %.2f ms\n",
                          k, n, sum * ns_per_tick / 1e6, (hi - (double)base) * ns_per_tick / 1e6);
                  for (int j = 0; j < n; j++) {
                      uint64_t a = t[2 * j], b = t[2 * j + 1];
                      if (rec[j].pre_copies || rec[j].pre_fills || rec[j].pre_tex)
                          fprintf(stderr, "winmac_metal:     untimed ahead of %d: %u buffer copies, %u fills (%.2f MiB together), %u texture copies\n",
                                  j, rec[j].pre_copies, rec[j].pre_fills, (double)rec[j].pre_bytes / 1048576.0, rec[j].pre_tex);
                      if (!a || a == ~0ull || b == ~0ull) { fprintf(stderr, "winmac_metal:   %d: no sample\n", j); continue; }
                      double at = ((double)a - (double)base) * ns_per_tick / 1e3, len = ((double)b - (double)a) * ns_per_tick / 1e3;
                      if (rec[j].kind == 0) fprintf(stderr, "winmac_metal:   %d: compute start %.0f us, %.0f us long, %u dispatches, first %ux%ux%u of %ux%ux%u, pipeline %#llx\n",
                                                    j, at, len, rec[j].calls, rec[j].gx, rec[j].gy, rec[j].gz, rec[j].tx, rec[j].ty, rec[j].tz, rec[j].pipe);
                      else fprintf(stderr, "winmac_metal:   %d: render %ux%u start %.0f us, %.0f us long, %u draws\n", j, rec[j].w, rec[j].h, at, len, rec[j].calls);
                  }
              }
          } }
        for (int i = 0; i < n; i++) {
            uint64_t a = t[2 * i], b = t[2 * i + 1];
            if (a == ~0ull || b == ~0ull || b < a) continue;
            double ms = (double)(b - a) * ns_per_tick / 1e6;
            int k = rec[i].kind;
            gt.ms[k] += ms; gt.enc[k]++; gt.calls[k] += rec[i].calls;
            if (k == 1) {
                int b = -1;
                for (int j = 0; j < 12; j++) if (gt.sz[j].passes && gt.sz[j].w == rec[i].w && gt.sz[j].h == rec[i].h) { b = j; break; }
                if (b < 0) for (int j = 0; j < 12; j++) if (!gt.sz[j].passes) { b = j; gt.sz[j].w = rec[i].w; gt.sz[j].h = rec[i].h; break; }
                if (b >= 0) { gt.sz[b].passes++; gt.sz[b].draws += rec[i].calls; gt.sz[b].ms += ms; }
            }
            if (k == 0 && rec[i].pipe) {
                int b = -1;
                for (unsigned j = 0, at = (unsigned)((rec[i].pipe >> 4) * 0x9E3779B1u) & 2047; j < 2048; j++, at = (at + 1) & 2047) {
                    // A mixed encoder's first pipeline does not own its whole time.
                    // Keep separate rows so an unsplit run still has usable samples.
                    if (!gt.pp[at].pipe || (gt.pp[at].pipe == rec[i].pipe &&
                        (gt.pp[at].mixed != 0) == (rec[i].pipes > 1))) { b = (int)at; break; }
                }
                if (b >= 0) {
                    if (!gt.pp[b].pipe) { gt.pp[b].pipe = rec[i].pipe; gt.pp[b].gx = rec[i].gx; gt.pp[b].gy = rec[i].gy; gt.pp[b].gz = rec[i].gz;
                                          gt.pp[b].tx = rec[i].tx; gt.pp[b].ty = rec[i].ty; gt.pp[b].tz = rec[i].tz; }
                    gt.pp[b].enc++; gt.pp[b].calls += rec[i].calls; gt.pp[b].ms += ms; if (rec[i].pipes > 1) gt.pp[b].mixed++;
                }
            }
            int worst = 0;
            for (int j = 1; j < 5; j++) if (gt.top_ms[j] < gt.top_ms[worst]) worst = j;
            if (ms > gt.top_ms[worst]) { gt.top_ms[worst] = ms; gt.top[worst] = rec[i]; }
        }
    }
    gt.submits++;
    u64 now = now_ns();
    if (now - gt.last_ns > 5000000000ull) {
        if (gt.last_ns) {
            fprintf(stderr, "winmac_metal: gpu times (5 s, %llu submits): compute %.0f ms in %llu encoders (%llu dispatches), render %.0f ms in %llu passes (%llu draws)\n",
                    gt.submits, gt.ms[0], gt.enc[0], gt.calls[0], gt.ms[1], gt.enc[1], gt.calls[1]);
            for (int j = 0; j < 5; j++) {
                const struct gt_rec *r = &gt.top[j];
                if (gt.top_ms[j] <= 0) continue;
                if (r->kind == 0) fprintf(stderr, "winmac_metal:   %6.2f ms compute, %u dispatches, first %ux%ux%u groups of %ux%ux%u, first pipeline %#llx\n", gt.top_ms[j], r->calls, r->gx, r->gy, r->gz, r->tx, r->ty, r->tz, r->pipe);
                else fprintf(stderr, "winmac_metal:   %6.2f ms render %ux%u, %u draws\n", gt.top_ms[j], r->w, r->h, r->calls);
            }
        }
        if (gt.last_ns) {
            char line[400]; int n = snprintf(line, sizeof line, "winmac_metal: render passes by size (5 s):");
            for (int j = 0; j < 12; j++) if (gt.sz[j].passes && n < (int)sizeof line - 70)
                n += snprintf(line + n, sizeof line - n, " %ux%u %llu passes %llu draws %.0f ms;", gt.sz[j].w, gt.sz[j].h, gt.sz[j].passes, gt.sz[j].draws, gt.sz[j].ms);
            fprintf(stderr, "%s\n", line);
        }
        if (gt.last_ns) {
            // The forty first pipelines whose encoders took most, for telling which programs the compute time is
            // (WINMAC_METAL_GPU_TIMES_ROWS=<n>: that many, and tenths of a millisecond, for a program far down).
            static int gt_rows = 0;
            if (!gt_rows) { const char *v = getenv("WINMAC_METAL_GPU_TIMES_ROWS"); gt_rows = v && atoi(v) > 0 ? atoi(v) : 40; }
            for (int shown = 0; shown < gt_rows; shown++) {
                int best = -1;
                for (int j = 0; j < 2048; j++) if (gt.pp[j].pipe && (best < 0 || gt.pp[j].ms > gt.pp[best].ms)) best = j;
                if (best < 0 || gt.pp[best].ms <= 0) break;
                fprintf(stderr, "winmac_metal:   by pipeline %#llx: %.*f ms in %llu encoders (%llu with other pipelines too), %llu dispatches, first %ux%ux%u groups of %ux%ux%u\n",
                        gt.pp[best].pipe, gt_rows == 40 ? 0 : 1, gt.pp[best].ms, gt.pp[best].enc, gt.pp[best].mixed, gt.pp[best].calls,
                        gt.pp[best].gx, gt.pp[best].gy, gt.pp[best].gz, gt.pp[best].tx, gt.pp[best].ty, gt.pp[best].tz);
                gt.pp[best].ms = 0;
            }
        }
        memset(gt.pp, 0, sizeof gt.pp);
        memset(gt.sz, 0, sizeof gt.sz);
        memset(gt.ms, 0, sizeof gt.ms); memset(gt.enc, 0, sizeof gt.enc); memset(gt.calls, 0, sizeof gt.calls);
        memset(gt.top_ms, 0, sizeof gt.top_ms); gt.submits = 0; gt.last_ns = now;
    }
    os_unfair_lock_unlock(&gt_lock);
}
static void gt_account(id<MTLCounterSampleBuffer> sb, const struct gt_rec *rec, int n)
{
    NSData *data = [sb resolveCounterRange:NSMakeRange(0, 2 * (NSUInteger)n)];
    if (!data || data.length < 16 * (NSUInteger)n) return;
    gt_account_timestamps((const uint64_t *)data.bytes, rec, n, 0);
}

static int bindings_enabled(void)
{
    static dispatch_once_t once;
    static int enabled;
    dispatch_once(&once, ^{
        const char *setting = getenv("WINMAC_BIND_REUSE");
        enabled = setting && !strcmp(setting, "1");
    });
    return enabled;
}

struct bound_args {
    const uint8_t *bytes;
    u64 length;
};

static inline bool same_args(struct bound_args bound, const void *bytes, u64 length, u64 limit)
{
    return length && length <= limit && bound.length == length && !memcmp(bound.bytes, bytes, length);
}

static inline void bind_compute_args(id<MTLComputeCommandEncoder> encoder, const void *bytes, u64 length,
                                     id<MTLBuffer> tlab, uint8_t *base, u64 capacity, u64 *used,
                                     int *bound, struct bound_args *cache)
{
    if (cache && *bound && same_args(*cache, bytes, length, 1024)) return;
    if (base && length && *used + length <= capacity) {
        u64 offset = *used;
        memcpy(base + offset, bytes, length);
        if (cache) *cache = (struct bound_args){base + offset, length};
        *used += (length + 15) & ~15ull;
        if (*bound) [encoder setBufferOffset:offset atIndex:2];
        else [encoder setBuffer:tlab offset:offset atIndex:2];
        *bound = 1;
    } else {
        [encoder setBytes:bytes length:length atIndex:2];
        *bound = 0;
    }
}

#include "mtl4-cmd-state.h"
#include "mtl4-fx.h"
#include "mtl4-cmd-submit.h"
#include "arm64-wine.h"

static NTSTATUS submit(void *p)
{
    struct submit_args *a = p;
    if (mtl4_cmd_active()) return submit_mtl4(a);
    @autoreleasepool {
        const u64 *w = (const u64 *)(uintptr_t)a->stream;
        // Encoded and committed under the submit lock, in one piece: fence
        // waits are ordered as encoded (see `present`).
        pthread_mutex_lock(&submit_lock);
        if (fg_composite_target && fg_tail_target_write_op(fg_composite_target, w, 0, a->words)) fg_composite_target = nil;
        id<MTLCommandBuffer> commands = nil;
        // WINMAC_METAL_ERROR_ENCODERS: the encoders' states kept for an error, and what is noted for a labelled one.
        NSMutableDictionary<NSString *, NSMutableString *> *enc_notes = nil;
        NSMutableString *enc_note = nil;
        struct rt_write_run rt_run = {0};
        const int rt_overlap = rt_overlap_on();
        int enc_is_decode = 0;
        MTLCommandBufferDescriptor *cd = nil;
        if (error_encoders()) {
            cd = [MTLCommandBufferDescriptor new];
            cd.retainedReferences = NO;
            cd.errorOptions = MTLCommandBufferErrorOptionEncoderExecutionStatus;
            commands = [queue commandBufferWithDescriptor:cd];
            enc_notes = [NSMutableDictionary new];
        } else {
            commands = [queue commandBufferWithUnretainedReferences];
        }
#define ENC_LABEL(e, letter) if (enc_notes) { (e).label = [NSString stringWithFormat:@"%c%llu k%llu", letter, at, kind]; }
#define ENC_NOTED(e, letter) if (enc_notes) { ENC_LABEL(e, letter) enc_note = [NSMutableString new]; enc_notes[(e).label] = enc_note; }
        id<MTLCounterSampleBuffer> gt_sb = nil;
        struct gt_rec gt_rec[GT_MAX];
        int gt_n = 0;
        struct gt_rec *gt_cur = NULL;
        uint32_t gt_pre[3] = {0, 0, 0}; u64 gt_pre_bytes = 0;
#define GT_PRE() do { gt_cur->pre_copies = gt_pre[0]; gt_cur->pre_fills = gt_pre[1]; gt_cur->pre_tex = gt_pre[2]; gt_cur->pre_bytes = gt_pre_bytes; \
                      gt_pre[0] = gt_pre[1] = gt_pre[2] = 0; gt_pre_bytes = 0; } while (0)
        if (gt_enabled()) {
            MTLCounterSampleBufferDescriptor *sd = [MTLCounterSampleBufferDescriptor new];
            sd.counterSet = gt_set;
            sd.storageMode = MTLStorageModeShared;
            sd.sampleCount = 2 * GT_MAX;
            gt_sb = [device newCounterSampleBufferWithDescriptor:sd error:nil];
        }
        id<MTLComputeCommandEncoder> compute = nil;
        id<MTLBlitCommandEncoder> blit = nil;
        id<MTLRenderCommandEncoder> render = nil;
        // WINMAC_METAL_RT: the encoder of a run of structure builds, ended with the run (END_ACCEL), and their scratch.
        id<MTLAccelerationStructureCommandEncoder> accel = nil;
        id<MTLBuffer> rt_scratch = nil;
        u64 rt_scratch_used = 0;
        int rt_scratch_slot = -1;
        u64 cur_cpipe = 0, cur_ch0 = 0, cur_ch1 = 0;
        int cur_ctlab = 0, cur_rtlab[4] = {0, 0, 0, 0};
        const bool reuse_args = bindings_enabled();
        struct bound_args compute_args = {0}, render_args[4] = {0};
        const u64 *vertex_slots[25] = {0};
        struct draw_info last_info = {0};
        bool has_info = false, object_scratch = false;
        u64 cur_rpipe = 0, cur_rdstate = ~0ull, cur_rh[4][2] = {{0}};
        u64 cur_raster[7] = {0}, cur_blend[2] = {0}, cur_sref[2] = {0};
        int cur_has_raster = 0, cur_has_blend = 0, cur_has_sref = 0;
#if defined(__aarch64__)
        const u64 *cur_pass_o = NULL;
        MTLViewport cur_vp[16];
        u64 cur_n_vp = 0;
        MTLScissorRect cur_sc[16];
        u64 cur_n_sc = 0;
        uint8_t cur_rarg_kind[4] = {0, 0, 0, 0};
        u64 cur_rarg_off[4] = {0, 0, 0, 0}, cur_rarg_len[4] = {0, 0, 0, 0};
        const void *cur_rarg_ptr[4] = {NULL, NULL, NULL, NULL};
        struct saved_vb { __unsafe_unretained id<MTLBuffer> buf; u64 off; u64 stride; uint8_t set; uint8_t has_stride; } cur_vb[25];
        memset(cur_vb, 0, sizeof(cur_vb));
#endif
        const int profile_cpu = ct_on();
        int compute_dirty = 0, compute_need_barrier = 0, render_dirty = 0, render_need_barrier = 0, rect_expanded_next = 0;
        int compute_conc = 0, want_conc = 0;
        // Serial compute encoders match D3DMetal (`[commands computeCommandEncoder]`)
        // and prevent races when a title dispatches back-to-back compute passes
        // on the same UAV without an intervening UAV barrier.
        // `WINMAC_METAL_SERIAL_COMPUTE` (unset is 1 here):
        // - `1`: `MTLDispatchTypeSerial`, each dispatch after the one before it.
        // - `pipeline` (2): concurrent encoders, and a memory barrier of the bridge's own wherever the
        //   compute pipeline changes, so dispatches of one pipeline overlap and passes stay ordered.
        // - `direct` (3): as `pipeline`, but only a direct dispatch (`K_DISPATCH`) of another pipeline
        //   gets that barrier; indirect dispatches overlap until the title's own barrier.
        // - `0`: concurrent encoders ordered by the title's barriers alone.
        static int serial_compute = -1;
        if (serial_compute < 0) {
            const char *v = getenv("WINMAC_METAL_SERIAL_COMPUTE");
            if (!v || !v[0]) serial_compute = 1;
            else if (strcmp(v, "pipeline") == 0) serial_compute = 2;
            else if (strcmp(v, "direct") == 0) serial_compute = 3;
            else if (strcmp(v, "0") == 0) serial_compute = 0;
            else serial_compute = 1;
            if (serial_compute != 1)
                fprintf(stderr, "winmac_metal: compute encoders are concurrent (WINMAC_METAL_SERIAL_COMPUTE=%s): %s\n", v,
                        serial_compute == 2 ? "a barrier at every change of pipeline"
                        : serial_compute == 3 ? "a barrier where a direct dispatch changes the pipeline"
                        : "The title's barriers alone");
        }
        // WINMAC_METAL_DIRECT_INDIRECT_COMPUTE (unset is 0 here): an indirect compute
        // dispatch of one record and no count buffer runs from the title's own arguments, with no clamp dispatch
        // ahead of it and no encoder ended for one. `1`: always. `2`: the encoder is ended first (a fence) where
        // work of this encoder may have written the arguments: after a barrier, or where the pipeline changes.
        // 3 fences after explicit barriers and emits an in-encoder compute memory barrier on pipeline changes.
        // 4 relaxes mode 2 only between consecutive indirect consumers of the same indirect argument address
        // (buffer + offset), emitting an in-encoder compute memory barrier on pipeline changes.
        // This assumes the title marks writes between those consumers with a barrier.
        // The clamp it leaves out caps a record's groups; a title's record of garbage is the GPU's to run.
        static int direct_ind_c = -1;
        if (direct_ind_c < 0) {
            const char *v = getenv("WINMAC_METAL_DIRECT_INDIRECT_COMPUTE");
            direct_ind_c = (v && v[0]) ? atoi(v) : 0;
            if (direct_ind_c > 0)
                fprintf(stderr, "winmac_metal: single uncounted indirect dispatches run from the title's arguments (WINMAC_METAL_DIRECT_INDIRECT_COMPUTE=%d)\n", direct_ind_c);
        }
        u64 previous_indirect_buffer = 0;
        int compute_wrote_since_enc = 0, ind_c_saw_barrier = 0;
        static id<MTLDepthStencilState> default_depth = nil;
        if (!default_depth) {
            MTLDepthStencilDescriptor *dd = [MTLDepthStencilDescriptor new];
            dd.depthCompareFunction = MTLCompareFunctionAlways;
            dd.depthWriteEnabled = NO;
            default_depth = [device newDepthStencilStateWithDescriptor:dd];
        }
        u64 pass_w = 0, pass_h = 0;
        MTLRenderPassDescriptor *fg_pass_desc = nil;
        unsigned fg_pipe_writes = 0, fg_draw_writes = 0;
        int fg_pipe_rev_z = -1, fg_draw_rev_z = -1;
#if defined(__aarch64__)
#define RESET_RENDER_SPLIT_STATE() do { cur_n_vp = 0; cur_n_sc = 0; memset(cur_rarg_kind, 0, sizeof(cur_rarg_kind)); memset(cur_vb, 0, sizeof(cur_vb)); } while (0)
#define CLEAR_PASS_O() do { cur_pass_o = NULL; } while (0)
#else
#define RESET_RENDER_SPLIT_STATE() do {} while (0)
#define CLEAR_PASS_O() do {} while (0)
#endif
#define RESET_COMPUTE_CACHE() do { previous_indirect_buffer = 0; cur_cpipe = 0; cur_ch0 = 0; cur_ch1 = 0; cur_ctlab = 0; } while (0)
#define RESET_RENDER_CACHE() do { if (reuse_args) { has_info = object_scratch = false; memset(vertex_slots, 0, sizeof vertex_slots); } \
    cur_rpipe = 0; cur_rdstate = ~0ull; memset(cur_rh, 0, sizeof(cur_rh)); memset(cur_rtlab, 0, sizeof(cur_rtlab)); cur_has_raster = 0; cur_has_blend = 0; cur_has_sref = 0; fg_pipe_writes = 0; fg_pipe_rev_z = -1; RESET_RENDER_SPLIT_STATE(); } while (0)
#define END_COMPUTE if (compute) { if (compute_need_barrier && profile_cpu) atomic_fetch_add(&bar_skipped, 1); [compute updateFence:fence]; [compute endEncoding]; compute = nil; rt_run.buffer = 0; enc_is_decode = 0; compute_dirty = 0; compute_need_barrier = 0; compute_conc = 0; compute_wrote_since_enc = 0; ind_c_saw_barrier = 0; RESET_COMPUTE_CACHE(); }
#define END_BLIT if (blit) { [blit updateFence:fence]; [blit endEncoding]; blit = nil; }
#define END_RENDER if (render) { [render updateFence:fence afterStages:ALL_RENDER]; [render endEncoding]; \
    if (fg_pass_desc) { fg_pass_note_m3_pass(fg_pass_desc, fg_draw_writes, fg_draw_rev_z); fg_pass_desc = nil; fg_draw_writes = 0; fg_draw_rev_z = -1; } \
    render = nil; render_dirty = 0; render_need_barrier = 0; rect_expanded_next = 0; pass_w = 0; pass_h = 0; CLEAR_PASS_O(); RESET_RENDER_CACHE(); }
#define FLUSH_COMPUTE_BARRIER() do { if (compute_need_barrier) { [compute memoryBarrierWithScope:MTLBarrierScopeBuffers | MTLBarrierScopeTextures]; if (profile_cpu) atomic_fetch_add(&bar_sent, 1); compute_need_barrier = 0; compute_dirty = 0; } } while (0)
#define FLUSH_RENDER_BARRIER() do { if (render_need_barrier) { [render memoryBarrierWithScope:MTLBarrierScopeBuffers | MTLBarrierScopeTextures afterStages:ALL_RENDER beforeStages:ALL_RENDER]; render_need_barrier = 0; render_dirty = 0; } } while (0)
#define COMPUTE if (compute && compute_conc != want_conc) { END_COMPUTE } \
        if (!compute) { END_BLIT END_RENDER compute_conc = want_conc; if (profile_cpu) atomic_fetch_add(&enc_compute, 1); \
            if (gt_sb && gt_n < GT_MAX) { \
                MTLComputePassDescriptor *cpd = [MTLComputePassDescriptor computePassDescriptor]; \
                cpd.dispatchType = (serial_compute == 1 && !want_conc) ? MTLDispatchTypeSerial : MTLDispatchTypeConcurrent; \
                cpd.sampleBufferAttachments[0].sampleBuffer = gt_sb; \
                cpd.sampleBufferAttachments[0].startOfEncoderSampleIndex = 2 * gt_n; \
                cpd.sampleBufferAttachments[0].endOfEncoderSampleIndex = 2 * gt_n + 1; \
                compute = [commands computeCommandEncoderWithDescriptor:cpd]; \
                gt_cur = &gt_rec[gt_n++]; memset(gt_cur, 0, sizeof *gt_cur); GT_PRE(); \
            } else { \
                gt_cur = NULL; \
                compute = [commands computeCommandEncoderWithDispatchType:(serial_compute == 1 && !want_conc) ? MTLDispatchTypeSerial : MTLDispatchTypeConcurrent]; \
            } \
            ENC_NOTED(compute, 'C') \
            [compute waitForFence:fence]; }
#define BLIT if (!blit) { END_COMPUTE END_RENDER \
            blit = [commands blitCommandEncoder]; if (profile_cpu) atomic_fetch_add(&enc_blit, 1); \
            ENC_LABEL(blit, 'B') \
            [blit waitForFence:fence]; }
#define END_ACCEL if (accel) { [accel updateFence:fence]; [accel endEncoding]; accel = nil; gt_cur = NULL; }
// (WINMAC_METAL_GPU_TIMES: a structure encoder is timed as a compute encoder is, under the pipeline number GT_ACCEL;
// the bridge's own kernels under GT_DECODE + pass, GT_POSITIONS and GT_VIEW: GT_OWN marks an encoder for one.)
#define GT_ACCEL 0xACCE10ull
#define GT_DECODE 0xDEC0D0ull
#define GT_POSITIONS 0xC0B1E0ull
#define GT_VIEW 0x51E3E0ull
// Name each ambient pass separately so its time is not charged to the preceding title program.
#define GT_AMBIENT 0xA8B100ull
#define GT_OWN(tag) { static int gt_split = -1; \
            if (gt_split < 0) { const char *e = getenv("WINMAC_METAL_GPU_TIMES"); gt_split = e && atoi(e) >= 2; } \
            if (gt_split && compute && gt_cur && gt_cur->last_pipe != (tag)) { END_COMPUTE } }
#define GT_OWNED(tag) if (gt_cur && compute) { if (gt_cur->calls++ == 0) { gt_cur->pipe = (tag); gt_cur->pipes = 1; } \
            else if (gt_cur->last_pipe != (tag)) gt_cur->pipes++; \
            gt_cur->last_pipe = (tag); }
#define ACCEL if (!accel) { END_COMPUTE END_BLIT END_RENDER \
            if (gt_sb && gt_n < GT_MAX) { \
                MTLAccelerationStructurePassDescriptor *apd = [MTLAccelerationStructurePassDescriptor accelerationStructurePassDescriptor]; \
                apd.sampleBufferAttachments[0].sampleBuffer = gt_sb; \
                apd.sampleBufferAttachments[0].startOfEncoderSampleIndex = 2 * gt_n; \
                apd.sampleBufferAttachments[0].endOfEncoderSampleIndex = 2 * gt_n + 1; \
                accel = [commands accelerationStructureCommandEncoderWithDescriptor:apd]; \
                gt_cur = &gt_rec[gt_n++]; memset(gt_cur, 0, sizeof *gt_cur); GT_PRE(); \
                gt_cur->pipe = GT_ACCEL; gt_cur->pipes = 1; gt_cur->last_pipe = GT_ACCEL; \
            } else { \
                gt_cur = NULL; \
                accel = [commands accelerationStructureCommandEncoder]; \
            } \
            ENC_NOTED(accel, 'A') \
            [accel waitForFence:fence]; }
        // WINMAC_METAL_GPU_TIMES at 2 or more: bottom builds, bottom refits and top builds are timed apart
        // (pipeline numbers GT_ACCEL, +1 and +2), each kind in an encoder of its own.
#define GT_ACCEL_KIND(tag) if (accel && gt_cur && gt_env_level() >= 2 && gt_cur->pipe != (tag)) { END_ACCEL } \
            ACCEL \
            if (gt_cur && gt_env_level() >= 2) { gt_cur->pipe = (tag); gt_cur->last_pipe = (tag); }
        // A build's scratch: `need` bytes of `rt_scratch` at `rt_at`; the encoder ends first where the buffer is used up.
#define RT_SCRATCH(need) u64 rt_need = ((need) + 255) & ~255ull, rt_at = 0; \
            if (rt_scratch && rt_scratch_used + rt_need > rt_scratch.length) { END_ACCEL rt_scratch_used = 0; } \
            rt_at = rt_scratch_used; rt_scratch_used += rt_need;
        // The builds that follow a build go into its encoder.
#define END_ACCEL_RUN { u64 nk = at + len < a->words ? (w[at + len] & 0xffff) : 0; \
            if (nk != K_BUILD_BOTTOM && nk != K_BUILD_TOP && nk != K_RT_COPY && nk != K_RT_SIZE) { END_ACCEL } }
        // A MetalFX scaler is encoded into a retained command buffer of its own. What was
        // encoded so far is committed ahead of it (its residency committed as at the submit's end), and the rest of
        // the submission goes on in a new command buffer; the queue runs the three in order.
        NSMutableArray *cb_retain = nil;
#define FLUSH_PRE_MFX() do { \
            END_COMPUTE END_BLIT END_RENDER \
            os_unfair_lock_lock(&residency_lock); \
            drain_pending_residency(); \
            if (residency_dirty) { pace_residency(residency); if (keep_ms() || detach_on()) keep_resident(); residency_dirty = 0; } \
            os_unfair_lock_unlock(&residency_lock); \
            id<MTLCommandBuffer> _pre_cb = commands; \
            /* The completion block captures the old dictionary. Never mutate it after commit. */ \
            NSDictionary *pre_notes = enc_notes; \
            if (enc_notes) { enc_notes = [NSMutableDictionary new]; enc_note = nil; } \
            [_pre_cb addCompletedHandler:^(id<MTLCommandBuffer> done) { \
                atomic_fetch_sub(&cb_inflight, 1); atomic_store(&cb_last_done_ns, now_ns()); \
                if (done.status == MTLCommandBufferStatusError && error_word) { atomic_fetch_add(error_word, 1); report_error(done, 0, pre_notes); } \
                if (gpu_word && done.status == MTLCommandBufferStatusCompleted \
                    && done.GPUEndTime > done.GPUStartTime && (done.GPUEndTime - done.GPUStartTime) < 60.0) \
                    atomic_fetch_add(gpu_word, (u64)((done.GPUEndTime - done.GPUStartTime) * 1e9)); \
            }]; \
            atomic_fetch_add(&cb_inflight, 1); atomic_store(&cb_last_commit_ns, now_ns()); \
            commit_timed(_pre_cb); \
            commands = cd ? [queue commandBufferWithDescriptor:cd] : [queue commandBufferWithUnretainedReferences]; \
        } while (0)
        // Indirect commands + TLAB arguments: pre-size pooled scratch and TLAB
        // shared buffers in one pass so dispatches/draws use `setBufferOffset:`
        // instead of per-call `setBytes:`.
        u64 indirect = 0, scratch_bytes = 16, tlab_bytes = 0, direct_count = 0;
        int has_indirect_draws = 0;
        u64 rect_expands = 0, rect_scratch_bytes = 0;
        u64 rt_scratch_bytes = 0, rt_scratch_one = 0, *rt_scratch_serial_slot = NULL;
        for (u64 i = 0; i < a->words;) {
            u64 h = w[i], k = h & 0xffff, l = (h >> 16) & 0xffff;
            if (!l || l > a->words - i) break;
            if (k == K_DISPATCH && l == 12) {
                tlab_bytes += (w[i + 5] + 15) & ~15ull;
            } else if (k == K_ARGS && l == 6) {
                tlab_bytes += (w[i + 3] + 15) & ~15ull;
            } else if (k == K_INDIRECT && l == 17) {
                indirect++;
                // Preserve ordinal slots for mixed streams, including direct dispatches.
                u64 bytes = clamp_bytes(w + i + 1, direct_ind_c);
                scratch_bytes += bytes;
                direct_count += bytes == 0;
                has_indirect_draws |= w[i + 1] != 2;
                if (w[i + 1] == 2) tlab_bytes += (w[i + 13] + 15) & ~15ull;
            } else if (k == K_EXPAND_RECTS_INDIRECT && l >= 9) {
                rect_expands++;
                u64 out_b = w[i + 5] * 6ull * (w[i + 4] & 0xffffffffu);
                rect_scratch_bytes += (out_b + 15) & ~15ull;
            } else if ((k == K_BUILD_BOTTOM && l >= 6) || (k == K_BUILD_TOP && l == 9)) {
                u64 need = (w[i + 3] + 255) & ~255ull;
                rt_scratch_bytes += need;
                if (need > rt_scratch_one) rt_scratch_one = need;
            }
            i += l;
        }
        if (rt_scratch_bytes) {
            // One private buffer for the submission's builds, reused once the GPU has finished the submission before.
            static u64 rt_serial[8];
            static __strong id<MTLBuffer> rt_buf[8];
            u64 want = rt_scratch_bytes < RT_SCRATCH_MOST ? rt_scratch_bytes : (rt_scratch_one > RT_SCRATCH_MOST ? rt_scratch_one : RT_SCRATCH_MOST);
            u64 rt_done = event.signaledValue;
            for (int i = 0; i < 8 && !rt_scratch; i++)
                if (rt_buf[i] && rt_serial[i] <= rt_done && rt_buf[i].length >= want) { rt_scratch = rt_buf[i]; rt_scratch_slot = i; }
            if (!rt_scratch) {
                rt_scratch = [device newBufferWithLength:(want + 65535) & ~65535ull options:MTLResourceStorageModePrivate | MTLResourceHazardTrackingModeUntracked];
                for (int i = 0; i < 8 && rt_scratch && rt_scratch_slot < 0; i++)
                    if (!rt_buf[i] || rt_serial[i] <= rt_done) { rt_buf[i] = rt_scratch; rt_scratch_slot = i; }
            }
            // In use until this submission's serial is known and finished (set below).
            if (rt_scratch_slot >= 0) rt_serial[rt_scratch_slot] = ~0ull;
            rt_scratch_serial_slot = rt_scratch_slot >= 0 ? &rt_serial[rt_scratch_slot] : NULL;
        }
        id<MTLBuffer> rect_scratch = rect_scratch_bytes > 0 ? rect_expand_scratch_buf(rect_scratch_bytes, &cb_retain) : nil;
        u64 *rect_offs = rect_expands ? calloc(rect_expands, sizeof(u64)) : NULL;
        u64 rect_scratch_used = 0, rect_seen = 0, rect_prepped = 0;
        static u64 scratch_serial[32];
        static __strong id<MTLBuffer> scratch_buf[32];
        id<MTLBuffer> scratch = nil;
        int scratch_slot = -1;
        u64 *clamped_at = NULL, scratch_used = 16, indirect_seen = 0;
        int need_scratch = indirect != direct_count;
        if (profile_cpu && direct_count) {
            atomic_fetch_add(&scratch_saved, direct_count * (32 + sizeof(struct clamp_job)));
            if (!need_scratch) atomic_fetch_add(&scratch_skips, 1);
        }
        u64 done_serial = (need_scratch || tlab_bytes) ? event.signaledValue : 0;
        if (need_scratch) {
            for (int i = 0; i < 32; i++) {
                if (scratch_buf[i] && scratch_serial[i] <= done_serial && scratch_buf[i].length >= scratch_bytes) {
                    scratch = scratch_buf[i];
                    scratch_slot = i;
                    break;
                }
            }
            if (!scratch) {
                u64 want = (scratch_bytes + 65535) & ~65535ull;
                scratch = [device newBufferWithLength:want options:MTLResourceStorageModeShared | MTLResourceHazardTrackingModeUntracked];
                if (scratch) {
                    for (int i = 0; i < 32; i++) {
                        if (!scratch_buf[i] || scratch_serial[i] <= done_serial) {
                            scratch_buf[i] = scratch;
                            scratch_slot = i;
                            break;
                        }
                    }
                }
            }
            if (scratch) memset(scratch.contents, 0, 16);
            clamped_at = calloc(indirect, sizeof(u64));
        }
        static u64 tlab_serial[32];
        static __strong id<MTLBuffer> tlab_buf[32];
        id<MTLBuffer> tlab = nil;
        uint8_t *tlab_ptr = NULL;
        u64 tlab_cap = 0, tlab_used = 0;
        int tlab_slot = -1;
        if (tlab_bytes) {
            for (int i = 0; i < 32; i++) {
                if (tlab_buf[i] && tlab_serial[i] <= done_serial && tlab_buf[i].length >= tlab_bytes) {
                    tlab = tlab_buf[i];
                    tlab_slot = i;
                    break;
                }
            }
            if (!tlab) {
                u64 want = (tlab_bytes + 262143) & ~262143ull;
                if (want < 1048576) want = 1048576;
                tlab = [device newBufferWithLength:want options:MTLResourceStorageModeShared | MTLResourceHazardTrackingModeUntracked];
                if (tlab) {
                    for (int i = 0; i < 32; i++) {
                        if (!tlab_buf[i] || tlab_serial[i] <= done_serial) {
                            tlab_buf[i] = tlab;
                            tlab_slot = i;
                            break;
                        }
                    }
                }
            }
            if (tlab) {
                tlab_ptr = (uint8_t *)tlab.contents;
                tlab_cap = tlab.length;
            }
        }
        u64 at = 0;
        int ok = 1;
        // The stream remains immutable until submit returns. Diagnostics can
        // refer to pass headers directly without copying 52 words twice.
        const u64 *cur_begin = NULL, *prev_begin = NULL;
        const u64 *depth_gather = NULL;
        int adj = 0, adj_bar = 0;
        while (at < a->words) {
            u64 header = w[at];
            u64 kind = header & 0xffff, len = (header >> 16) & 0xffff;
            if (len == 0 || at + len > a->words) { ok = 0; break; }
            const u64 *o = w + at + 1;
            if (profile_cpu && kind != K_PASS && kind != K_END_PASS) {
                if (adj && kind == K_BARRIER) { if (!adj_bar) atomic_fetch_add(&bp_bar, 1); adj_bar = 1; }
                else { adj = 0; adj_bar = 0; }
            }
            if (gt_cur && gt_cur->kind == 1 && render
                && (kind == K_DRAW || kind == K_DRAW_INDEXED || kind == K_DRAW_MESH || kind == K_DRAW_GEOMETRY))
                gt_cur->calls++;
            if (kind != K_RT_DECODE && kind != K_RT_POSITIONS) rt_run.buffer = 0;
            switch (kind) {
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
                    COMPUTE
                    int direct = direct_dispatch(o, direct_ind_c);
                    u64 ind_addr = 0;
                    if (direct) {
                        __unsafe_unretained id<MTLBuffer> ind_buf = OBJ(o[1]);
                        ind_addr = ind_buf ? (ind_buf.gpuAddress + o[2]) : o[1];
                        enum indirect_fence reason = indirect_fence_for(direct_ind_c, ind_c_saw_barrier,
                            cur_cpipe && cur_cpipe != o[8], previous_indirect_buffer, ind_addr);
                        if (compute_wrote_since_enc && reason != IND_NONE) {
                            END_COMPUTE
                            COMPUTE
                            if (profile_cpu) {
                                atomic_fetch_add(&ind_direct_splits, 1);
                                if (reason == IND_SWITCH) atomic_fetch_add(&ind_switch_splits, 1);
                            }
                        }
                        off = 0;
                    } else if (clamped_at && clamped_at[k]) {
                        off = clamped_at[k];
                    } else if (scratch && clamped_at) {
                        // Batch all consecutive kind-2 K_INDIRECTs up to the next barrier/non-compute command.
                        u64 n_jobs = 0;
                        for (u64 si = at, sk = k; si < a->words;) {
                            u64 sh = w[si], sl = (sh >> 16) & 0xffff, skind = sh & 0xffff;
                            if (sl == 0) break;
                            if (skind == K_INDIRECT && sl == 17 && w[si + 1] == 2) {
                                // One the direct path takes needs no clamped copy.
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
                                [compute memoryBarrierWithScope:MTLBarrierScopeBuffers | MTLBarrierScopeTextures];
                                compute_need_barrier = 0;
                                compute_dirty = 0;
                            }
                            dispatch_clamp_batch(compute, scratch, jobs_off, ji);
                            if (profile_cpu) atomic_fetch_add(&ind_clamp_batches, 1);
                            // End and restart the compute encoder so the indirect command
                            // processor waits on the MTLFence before reading clamped args
                            // from `scratch` (`MTLBarrierScopeBuffers` only orders shader
                            // buffer reads, not indirect dispatch fetches).
                            END_COMPUTE
                            COMPUTE
                        }
                        off = clamped_at[k] ? clamped_at[k] : ~0ull;
                    }
                    if (off == ~0ull) break;
                    if (profile_cpu) atomic_fetch_add(direct ? &ind_direct : &ind_clamped, 1);
                    // An indirect dispatch is counted for the GPU times as a dispatch is (its groups are the GPU's to know:
                    // shown as 0x0x0), and with WINMAC_METAL_GPU_TIMES at 2 or more its program has an encoder of its own.
                    // Uncounted, its time went to whichever dispatch came next in its encoder: an indirect dispatch of 3
                    // to 4.6 ms a frame was read as CS_SortRayTiles', which takes 12 us.
                    { static int gt_split = -1;
                      if (gt_split < 0) { const char *e = getenv("WINMAC_METAL_GPU_TIMES"); gt_split = e && atoi(e) >= 2; }
                      if (gt_split && compute && gt_cur && gt_cur->calls > 0 && gt_cur->last_pipe != o[8]) { END_COMPUTE COMPUTE } }
                    if (gt_cur) {
                        if (gt_cur->calls == 0) {
                            gt_cur->pipe = o[8]; gt_cur->pipes = 1; gt_cur->last_pipe = o[8];
                            gt_cur->tx = (uint32_t)o[13]; gt_cur->ty = (uint32_t)o[14]; gt_cur->tz = (uint32_t)o[15];
                        } else if (gt_cur->last_pipe != o[8]) { gt_cur->pipes++; gt_cur->last_pipe = o[8]; }
                        gt_cur->calls += (uint32_t)records;
                    }
                    FLUSH_COMPUTE_BARRIER();
                    if (compute_dirty && (serial_compute == 2 || (direct && direct_ind_c >= 3)) && cur_cpipe && cur_cpipe != o[8]) {
                        [compute memoryBarrierWithScope:MTLBarrierScopeBuffers | MTLBarrierScopeTextures];
                        if (profile_cpu) atomic_fetch_add(&bar_auto, 1);
                        compute_dirty = 0;
                    }
                    if (cur_cpipe != o[8]) {
                        if (enc_notes && enc_note.length < 512) [enc_note appendFormat:@" indirect=%#llx@%llu", o[8], at];
                        [compute setComputePipelineState:OBJ(o[8])];
                        cur_cpipe = o[8];
                    }
                    if (o[9] && cur_ch0 != o[9]) { [compute setBuffer:OBJ(o[9]) offset:0 atIndex:0]; cur_ch0 = o[9]; }
                    if (o[10] && cur_ch1 != o[10]) { [compute setBuffer:OBJ(o[10]) offset:0 atIndex:1]; cur_ch1 = o[10]; }
                    bind_compute_args(compute, (const void *)(uintptr_t)o[11], o[12], tlab, tlab_ptr,
                                      tlab_cap, &tlab_used, &cur_ctlab, reuse_args ? &compute_args : NULL);
                    if (direct)
                        [compute dispatchThreadgroupsWithIndirectBuffer:OBJ(o[1]) indirectBufferOffset:o[2]
                                                 threadsPerThreadgroup:MTLSizeMake(o[13], o[14], o[15])];
                    else for (u64 r = 0; r < records; r++)
                        [compute dispatchThreadgroupsWithIndirectBuffer:scratch indirectBufferOffset:off + 20 * r
                                                 threadsPerThreadgroup:MTLSizeMake(o[13], o[14], o[15])];
                    compute_dirty = 1;
                    previous_indirect_buffer = direct ? ind_addr : 0;
                    compute_wrote_since_enc = 1;
                    break;
                }
                if (!render) { ok = 0; break; }
                off = clamped_at ? clamped_at[k] : 0;
                if (!off || off == ~0ull) break;
                FLUSH_RENDER_BARRIER();
                render_dirty = 1;
                if (o[0] == 4 || o[0] == 5) {
                    uint32_t vertices = (uint32_t)o[8], prims = (uint32_t)o[9];
                    if (!vertices || !prims) break;
                    struct draw_info info = {
                        .index_type = (uint16_t)(o[0] == 5 ? o[11] : 0), .topology = 3,
                        .primitives_per_mesh_group = (uint16_t)prims, .object_group_vertices = (uint16_t)vertices,
                        .mesh_group_primitives = (uint16_t)prims, .geometry_instances = (uint16_t)(o[10] ? o[10] : 1),
                        .index_buffer = o[0] == 5 ? o[12] : 0,
                    };
                    if (!reuse_args || !has_info || memcmp(&last_info, &info, sizeof(info))) {
                        [render setObjectBytes:&info length:sizeof(info) atIndex:5];
                        [render setMeshBytes:&info length:sizeof(info) atIndex:5];
                        last_info = info;
                        has_info = true;
                    }
                    for (u64 r = 0; r < records; r++) {
                        u64 rec = off + 32 * r;
                        if (reuse_args && object_scratch) {
                            [render setObjectBufferOffset:rec atIndex:4];
                        } else {
                            [render setObjectBuffer:scratch offset:rec atIndex:4];
                            object_scratch = true;
                        }
                        [render drawMeshThreadgroupsWithIndirectBuffer:scratch indirectBufferOffset:rec + 20
                                           threadsPerObjectThreadgroup:MTLSizeMake(vertices, 1, 1)
                                             threadsPerMeshThreadgroup:MTLSizeMake(prims, 1, 1)];
                    }
                    break;
                }
                for (u64 r = 0; r < records; r++) {
                    u64 rec = off + 20 * r;
                    if (o[0] == 0 || (o[0] == 1 && rect_expanded_next))
                        [render drawPrimitives:(MTLPrimitiveType)o[8] indirectBuffer:scratch indirectBufferOffset:rec];
                    else if (o[0] == 1)
                        [render drawIndexedPrimitives:(MTLPrimitiveType)o[8] indexType:o[9] ? MTLIndexTypeUInt32 : MTLIndexTypeUInt16
                                          indexBuffer:OBJ(o[10]) indexBufferOffset:o[11] indirectBuffer:scratch indirectBufferOffset:rec];
                    else
                        [render drawMeshThreadgroupsWithIndirectBuffer:scratch indirectBufferOffset:rec
                                           threadsPerObjectThreadgroup:MTLSizeMake(1, 1, 1)
                                             threadsPerMeshThreadgroup:MTLSizeMake(o[8], o[9], o[10])];
                }
                rect_expanded_next = 0;
                break;
            }
            case K_DISPATCH:
                if (len != 12) { ok = 0; break; }
                if (profile_cpu) atomic_fetch_add(&disp_n, 1);
                FP_COUNT(o[0]);
                want_conc = serial_compute == 1 && conc_n && conc_pipe(o[0]);
                // WINMAC_METAL_CONCURRENT_RUN=<n>: a run of n or more dispatches (with barriers between, which are kept) that
                // would start a compute encoder goes to a concurrent one; shorter runs stay serial.
                static int run_min = -1;
                if (run_min < 0) { const char *e = getenv("WINMAC_METAL_CONCURRENT_RUN"); run_min = e ? atoi(e) : 0; }
                if (run_min > 0 && serial_compute == 1 && !want_conc) {
                    if (compute) want_conc = compute_conc;
                    else {
                        int nd = 0;
                        for (u64 j = at; j < a->words && nd < run_min; ) {
                            u64 hk = w[j] & 0xffff, hl = (w[j] >> 16) & 0xffff;
                            if (!hl) break;
                            if (hk == K_DISPATCH) nd++; else if (hk != K_BARRIER) break;
                            j += hl;
                        }
                        want_conc = nd >= run_min;
                    }
                }
                // WINMAC_METAL_GPU_TIMES=2: an encoder ends where the pipeline changes, so that each timed encoder is
                // one program's (the Apple GPU has no timestamps at dispatch boundaries). More encoders, each with
                // its fence: the frame is slower with it and the sums are an upper bound, but they name the program.
                { static int gt_split = -1;
                  if (gt_split < 0) { const char *e = getenv("WINMAC_METAL_GPU_TIMES"); gt_split = e && atoi(e) >= 2; }
                  if (gt_split && compute && gt_cur && gt_cur->calls > 0 && gt_cur->last_pipe != o[0]) { END_COMPUTE } }
                COMPUTE
                want_conc = 0;
                FLUSH_COMPUTE_BARRIER();
                if (compute_dirty && serial_compute >= 2 && cur_cpipe && cur_cpipe != o[0]) {
                    [compute memoryBarrierWithScope:MTLBarrierScopeBuffers | MTLBarrierScopeTextures];
                    if (profile_cpu) atomic_fetch_add(&bar_auto, 1);
                    compute_dirty = 0;
                }
                if (gt_cur && gt_cur->kind == 0 && compute) {
                    if (gt_cur->calls++ == 0) {
                        gt_cur->gx = (uint32_t)o[5]; gt_cur->gy = (uint32_t)o[6]; gt_cur->gz = (uint32_t)o[7]; gt_cur->pipe = o[0];
                        gt_cur->tx = (uint32_t)o[8]; gt_cur->ty = (uint32_t)o[9]; gt_cur->tz = (uint32_t)o[10];
                        gt_cur->pipes = 1; gt_cur->last_pipe = o[0];
                    } else if (gt_cur->last_pipe != o[0]) { gt_cur->pipes++; gt_cur->last_pipe = o[0]; }
                }
                if (cur_cpipe != o[0]) {
                    if (enc_notes && enc_note.length < 512) [enc_note appendFormat:@" direct=%#llx@%llu", o[0], at];
                    [compute setComputePipelineState:OBJ(o[0])];
                    cur_cpipe = o[0];
                }
                if (o[1] && cur_ch0 != o[1]) { [compute setBuffer:OBJ(o[1]) offset:0 atIndex:0]; cur_ch0 = o[1]; }
                if (o[2] && cur_ch1 != o[2]) { [compute setBuffer:OBJ(o[2]) offset:0 atIndex:1]; cur_ch1 = o[2]; }
                bind_compute_args(compute, (const void *)(uintptr_t)o[3], o[4], tlab, tlab_ptr,
                                  tlab_cap, &tlab_used, &cur_ctlab, reuse_args ? &compute_args : NULL);
                compute_dirty = 1;
                previous_indirect_buffer = 0;
                compute_wrote_since_enc = 1;
                if (o[0] && o[1] && o[8] == 8 && o[9] == 8 && o[5] == 32 && o[6] == 32) {
                    BOOL vertical = o[0] == atomic_load(&shadowHandles[1]);
                    if ((vertical || o[0] == atomic_load(&shadowHandles[0])) &&
                        shadowEligible(o, OBJ(o[1])) &&
                        shadowProbe(vertical) &&
                        shadowEncode(commands, compute, OBJ(o[0]), OBJ(o[1]), vertical)) break;
                }
                [compute dispatchThreadgroups:MTLSizeMake(o[5], o[6], o[7])
                        threadsPerThreadgroup:MTLSizeMake(o[8], o[9], o[10])];
                break;
            case K_BARRIER:
                // Inside a compute encoder or a render pass, a memory barrier;
                // skip redundant barriers with no intervening work (new encoders
                // already synchronized via `waitForFence:`).
                if (compute && compute_dirty) {
                    // A serial encoder already runs each dispatch after the one before it, memory effects included,
                    // so WINMAC_METAL_SERIAL_NO_BARRIER=1 leaves the extra memory barrier out there (a concurrent
                    // encoder, for WINMAC_METAL_CONCURRENT_PIPES, keeps it).
                    static int no_bar = -1;
                    if (no_bar < 0) { const char *e = getenv("WINMAC_METAL_SERIAL_NO_BARRIER"); no_bar = e && strcmp(e, "0") != 0; }
                    if (no_bar && serial_compute == 1 && !compute_conc) {
                        if (profile_cpu) atomic_fetch_add(&bar_skipped, 1);
                        compute_dirty = 0;
                    } else {
                        // Defer the barrier until another dispatch stays in this compute encoder;
                        // if END_COMPUTE runs next, updateFence/endEncoding supersedes it.
                        compute_need_barrier = 1;
                    }
                }
                if (compute) ind_c_saw_barrier = 1;
                if (render && render_dirty) {
#if !defined(__aarch64__)
                    // Defer until another draw stays in this render pass; END_RENDER supersedes it.
                    render_need_barrier = 1;
#else
                    WINMAC_ARM64_SPLIT_RENDER_PASS();
                    if (!ok) break;
#endif
                }
                END_BLIT
                break;
            case K_WIRE_RESOLVE: case K_RAIN_RESOLVE: case K_SMOOTH_CONES: {
                if (len != (kind == K_WIRE_RESOLVE ? 12 : kind == K_RAIN_RESOLVE ? 9 : 6)) { ok = 0; break; }
                COMPUTE
                if (compute_dirty) [compute memoryBarrierWithScope:MTLBarrierScopeBuffers | MTLBarrierScopeTextures];
                RESET_COMPUTE_CACHE();
                if (kind == K_SMOOTH_CONES ? cones_smooth(compute, o) : kind == K_WIRE_RESOLVE ? wire_resolve(compute, OBJ(o[0]), OBJ(o[1]), OBJ(o[2]), o)
                    : rain_resolve(compute, OBJ(o[0]), OBJ(o[1]), o)) compute_dirty = 0;
                break;
            }
            case K_SPATIAL_UPSCALE: {
                if (len != 11) { ok = 0; break; }
                id<MTLTexture> src_tex = OBJ(o[0]);
                id<MTLTexture> dst_tex = OBJ(o[1]);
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
                id<MTLComputePipelineState> pipeline = spatial_upscale_pipeline(dst_rgb9e5);
                if (!pipeline) { ok = 0; break; }
                uint32_t sizes[] = { (uint32_t)o[2], (uint32_t)o[3], (uint32_t)o[4], (uint32_t)o[5] };
                COMPUTE
                if (compute_dirty) [compute memoryBarrierWithScope:MTLBarrierScopeBuffers | MTLBarrierScopeTextures];
                [compute setComputePipelineState:pipeline];
                RESET_COMPUTE_CACHE();
                [compute setTexture:src_view atIndex:0];
                [compute setTexture:dst_tex atIndex:1];
                [compute setBytes:sizes length:sizeof(sizes) atIndex:0];
                [compute dispatchThreadgroups:MTLSizeMake((sizes[2]+7)/8, (sizes[3]+7)/8, 1)
                        threadsPerThreadgroup:MTLSizeMake(8, 8, 1)];
                [compute memoryBarrierWithScope:MTLBarrierScopeTextures];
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
                atomic_store(&discord_scene_ns, now_ns());
                uint32_t in_w = (uint32_t)(o[6] & 0xffffffffull);
                uint32_t in_h = (uint32_t)(o[6] >> 32);
                uint32_t out_w = (uint32_t)(o[7] & 0xffffffffull);
                uint32_t out_h = (uint32_t)(o[7] >> 32);
                float jx = as_float(o[9] & 0xffffffffull);
                float jy = as_float(o[9] >> 32);
                float mvx = as_float(o[10] & 0xffffffffull);
                float mvy = as_float(o[10] >> 32);
                float pre_exp = as_float(o[11] & 0xffffffffull);
                float sharpness = as_float(o[11] >> 32);
                u64 uflags = o[12];
                float cam_near = as_float(o[13] & 0xffffffffull);
                float cam_far = as_float(o[13] >> 32);
                float cam_fov = as_float(o[14] & 0xffffffffull);
                float cam_dt = as_float(o[14] >> 32);
                int umode = (int)((uflags >> 18) & 3ull); // 0=temporal, 1=spatial, 2=bilinear
                int reset = (uflags & (1ull << 16)) != 0;
                int enable_sharpen = (uflags & (1ull << 17)) != 0;
                static int env_init = 0;
                static float env_j_sign_x = 1.0f, env_j_sign_y = 1.0f;
                static float env_mv_sign_x = 1.0f, env_mv_sign_y = 1.0f;
                static float env_sharp = -1.0f;
                static int env_auto_exp = 0, env_preserve_motion = 0;
                if (!env_init) {
                    env_init = 1;
                    // Mode 2 repairs invalid vectors but keeps valid road and vehicle
                    // motion separate at depth edges. Camera handling stays unchanged.
                    const char *pm = getenv("WINMAC_METALFX_FG_PRESERVE");
                    env_preserve_motion = pm && strcmp(pm, "1") == 0;
                    if (env_preserve_motion)
                        fprintf(stderr, "winmac_metal: FG clean-up will preserve valid motion vectors\n");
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
                // Prefer MetalFX Temporal when depth & motion vectors are supplied.
                if (umode == 0 && depth_tex && motion_tex && [MTLFXTemporalScalerDescriptor supportsDevice:device]
                    && mfx_temporal_allowed()) {
                    // Use explicit title exposure when supplied without AUTO_EXPOSURE;
                    // otherwise default to a 1x1 unit R16Float exposure (autoExposureEnabled=NO)
                    // because MetalFX auto-exposure blacks out frames containing any +Inf texel.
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
                    if (!mfx_temporal || memcmp(&mfx_temporal_k, &want, sizeof(want)) != 0) {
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
                            mfx_next_size(want);
                            fprintf(stderr, "winmac_metal: MetalFX temporal scaler created %lux%lu -> %lux%lu (cfmt=%lu dfmt=%lu mfmt=%lu rfmt=%lu auto_exp=%d dyn=%d)\n",
                                    (unsigned long)want.in_w, (unsigned long)want.in_h, (unsigned long)want.out_w, (unsigned long)want.out_h,
                                    (unsigned long)want.color_fmt, (unsigned long)want.depth_fmt, (unsigned long)want.motion_fmt,
                                    (unsigned long)want.reactive_fmt, auto_exp, dyn_res);
                        } else {
                            fprintf(stderr, "winmac_metal: MetalFX temporal scaler unsupported for cfmt=%lu dfmt=%lu mfmt=%lu %lux%lu->%lux%lu; falling back\n",
                                    (unsigned long)want.color_fmt, (unsigned long)want.depth_fmt, (unsigned long)want.motion_fmt,
                                    (unsigned long)want.in_w, (unsigned long)want.in_h, (unsigned long)want.out_w, (unsigned long)want.out_h);
                        }
                    }
                    if (mfx_temporal) {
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
                                            COMPUTE
                                            if (compute_dirty) [compute memoryBarrierWithScope:MTLBarrierScopeBuffers | MTLBarrierScopeTextures];
                                            [compute setComputePipelineState:ep];
                                            RESET_COMPUTE_CACHE();
                                            [compute setTexture:exp_tex atIndex:0];
                                            [compute setTexture:exp_r16 atIndex:1];
                                            [compute dispatchThreadgroups:MTLSizeMake(1, 1, 1) threadsPerThreadgroup:MTLSizeMake(1, 1, 1)];
                                            compute_dirty = 1;
                                        }
                                    }
                                } else {
                                    exp_r16 = unit_exp;
                                }
                            }
                            // Clamp negative and non-finite color values before the temporal scaler
                            // (WINMAC_METALFX_TEMPORAL_CLAMP=1) using a cached resident private texture.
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
                                    COMPUTE
                                    if (compute_dirty) [compute memoryBarrierWithScope:MTLBarrierScopeBuffers | MTLBarrierScopeTextures];
                                    [compute setComputePipelineState:cpso];
                                    RESET_COMPUTE_CACHE();
                                    [compute setTexture:color_view atIndex:0];
                                    [compute setTexture:clamp_color atIndex:1];
                                    [compute dispatchThreadgroups:
                                        MTLSizeMake((color_view.width + 7) / 8,
                                                    (color_view.height + 7) / 8, 1)
                                        threadsPerThreadgroup:MTLSizeMake(8, 8, 1)];
                                    compute_dirty = 1;
                                    [cb_retain addObject:clamp_color];
                                    temporal_color = clamp_color;
                                }
                            }
                            FLUSH_PRE_MFX();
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
                            mfx_temporal.fence = fence;
                            // Encode MetalFX into its own retained command buffer so MetalFX's
                            // internal resources, ANE handoff, and completion handler are isolated
                            // from the title's unretained multi-pass command buffers.
                            id<MTLCommandBuffer> mfx_cb = [queue commandBuffer];
                            int encoded_fsr4 = 0;
#ifdef WINMAC_HAVE_FSR4
                            static u64 previous;
                            static int previous_fsr4;
                            u64 current = atomic_load(&fsr4_presents);
                            if (try_fsr4) {
                                if (!previous_fsr4 || current != previous + 1) winmac_fsr4_invalidate();
                                encoded_fsr4 = winmac_fsr4_encode(mfx_cb, mfx_temporal, uflags);
                                if (encoded_fsr4 && atomic_fetch_add(&fsr4_encoded, 1) == 0)
                                    fprintf(stderr, "winmac_metal: first FSR 4 frame encoded %ux%u -> %ux%u\n", in_w, in_h, out_w, out_h);
                            }
                            // Back on MetalFX after FSR 4 frames: its history is from before them.
                            if (!encoded_fsr4 && previous_fsr4) mfx_temporal.reset = YES;
                            previous_fsr4 = encoded_fsr4;
                            previous = current;
#endif
                            if (!encoded_fsr4) [mfx_temporal encodeToCommandBuffer:mfx_cb];
                            mfx_temporal.colorTexture = nil; mfx_temporal.depthTexture = nil;
                            mfx_temporal.motionTexture = nil; mfx_temporal.outputTexture = nil;
                            mfx_temporal.exposureTexture = nil; mfx_temporal.reactiveMaskTexture = nil;
                            [mfx_cb addCompletedHandler:^(id<MTLCommandBuffer> done) {
                                atomic_fetch_sub(&cb_inflight, 1);
                                if (done.status == MTLCommandBufferStatusError) {
#ifdef WINMAC_HAVE_FSR4
                                    if (encoded_fsr4) atomic_store(&fsr4_failed, 1);
#endif
                                    if (error_word) atomic_fetch_add(error_word, 1);
                                    static _Atomic u64 mfx_err_said;
                                    if (atomic_fetch_add(&mfx_err_said, 1) < 8) {
                                        say_memory(encoded_fsr4 ? "an FSR 4 GPU error" : "a MetalFX temporal GPU error");
                                        fprintf(stderr, "winmac_metal: %s command buffer failed: code %ld, %s\n", encoded_fsr4 ? "FSR 4" : "MetalFX temporal",
                                                (long)done.error.code, done.error.localizedDescription.UTF8String ?: "?");
                                    }
                                } else if (gpu_word && done.status == MTLCommandBufferStatusCompleted
                                           && done.GPUEndTime > done.GPUStartTime && (done.GPUEndTime - done.GPUStartTime) < 60.0) {
                                    u64 cb_ns = (u64)((done.GPUEndTime - done.GPUStartTime) * 1e9);
                                    atomic_fetch_add(gpu_word, cb_ns);
                                }
                            }];
                            atomic_fetch_add(&cb_inflight, 1);
                            commit_timed(mfx_cb);
                            // Copy / sharpen / RGB9E5-pack MetalFX output into the title's destination texture.
                            id<MTLComputePipelineState> fp = mfx_finish_pipeline(dst_rgb9e5 ? 1 : 0);
                            if (fp) {
                                struct mfx_finish_args fa = { out_w, out_h, use_sharp, 0.0f };
                                COMPUTE
                                [compute setComputePipelineState:fp];
                                RESET_COMPUTE_CACHE();
                                [compute setTexture:out_tex atIndex:0];
                                [compute setTexture:dst_tex atIndex:1];
                                [compute setBytes:&fa length:sizeof(fa) atIndex:0];
                                [compute dispatchThreadgroups:MTLSizeMake((out_w + 7) / 8, (out_h + 7) / 8, 1)
                                        threadsPerThreadgroup:MTLSizeMake(8, 8, 1)];
                                [compute memoryBarrierWithScope:MTLBarrierScopeTextures];
                                compute_dirty = 0;
                                did_mfx = 1;
                            }
                        }
                    }
                }
                mfx_fg_init();
                // Snapshot active-rect depth (as R32Float) and sanitized motion vectors
                // in a single compute pass for live MetalFX Frame Interpolation
                // (`WINMAC_METALFX_FG=1`) before later passes can reuse or clear those
                // transient textures. Crop to active `in_w x in_h` so dynamic resolution
                // stays aligned with `colorTexture`, zeroing non-finite / out-of-bounds
                // sentinel MVs (e.g. -10000.0). Keep the largest viewport snapshot per frame.
                if (mfx_fg_enabled && mfx_fg_ok && depth_tex && motion_tex
                    && depth_tex.width == motion_tex.width && depth_tex.height == motion_tex.height
                    && (depth_tex.usage & MTLTextureUsageShaderRead) != 0
                    && (motion_tex.usage & MTLTextureUsageShaderRead) != 0) {
                    NSUInteger sw = (in_w > 0 && (NSUInteger)in_w <= depth_tex.width) ? (NSUInteger)in_w : depth_tex.width;
                    NSUInteger sh = (in_h > 0 && (NSUInteger)in_h <= depth_tex.height) ? (NSUInteger)in_h : depth_tex.height;
                    int depth_is_r32f = (depth_tex.pixelFormat == MTLPixelFormatR32Float);
                    int depth_ok = depth_is_r32f || mfx_is_depth_format(depth_tex.pixelFormat);
                    int snap_active = atomic_load_explicit(&fg_snap_valid, memory_order_acquire);
                    if (!depth_ok) fg_idle(1, "the upscale's depth texture has a format the snapshot cannot read");
                    else if (sw < 64 || sh < 64) fg_idle(2, "the render size is under 64 pixels on a side");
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
                                    (uint32_t)sw,
                                    (uint32_t)sh,
                                    fg_mv_scale_custom ? fg_mv_sx : smv_sx,
                                    fg_mv_scale_custom ? fg_mv_sy : smv_sy,
                                    (uflags & 0x8ull) != 0 ? 1u : 0u,
                                    fg_clean() ? (env_preserve_motion ? 2u : 1u) : 0u,
                                };
                                NSDictionary *motionCapture = nil;
                                u64 frame = motion_request(depth_tex, motion_tex);
                                if (frame) {
                                    const char *folder = getenv("WINMAC_FRAME_DIR");
                                    NSString *path = folder && *folder ? [NSString stringWithFormat:@"%s/frame-%llu-motion.wmf2", folder, frame] : nil;
                                    END_COMPUTE END_BLIT END_RENDER
                                    motionCapture = v2Begin(path, frame, depth_is_r32f ? v2Motion : v2MotionDepth,
                                        [NSData dataWithBytes:&sa length:sizeof(sa)],
                                        @{@"depth":depth_tex, @"motion":motion_tex}, commands, fence, NO);
                                    if (!motionCapture) fprintf(stderr, "V2 motion capture unavailable: check destination and input textures\n");
                                }
                                COMPUTE
                                if (compute_dirty) [compute memoryBarrierWithScope:MTLBarrierScopeBuffers | MTLBarrierScopeTextures];
                                [compute setComputePipelineState:spso];
                                RESET_COMPUTE_CACHE();
                                [compute setTexture:depth_tex atIndex:0];
                                [compute setTexture:motion_tex atIndex:1];
                                [compute setTexture:snap_d atIndex:2];
                                [compute setTexture:snap_m atIndex:3];
                                [compute setBytes:&sa length:sizeof(sa) atIndex:0];
                                [compute dispatchThreadgroups:MTLSizeMake((sw + 15) / 16, (sh + 15) / 16, 1)
                                        threadsPerThreadgroup:MTLSizeMake(16, 16, 1)];
                                compute_dirty = 1;
                                if (fg_project_enabled && !fg_project_failed && fg_risk_pso) {
                                    [compute memoryBarrierWithScope:MTLBarrierScopeTextures];
                                    id<MTLBuffer> result = fg_motion_risk(compute, snap_m, sa.mv_sx, sa.mv_sy);
                                    RESET_COMPUTE_CACHE();
                                    if (result) {
                                        [commands addCompletedHandler:^(id<MTLCommandBuffer> done) {
                                            fg_motion_result(done.status != MTLCommandBufferStatusCompleted ||
                                                             *(const uint32_t *)result.contents != 0);
                                        }];
                                    } else fg_motion_result(YES);
                                }
                                if (motionCapture) {
                                    END_COMPUTE
                                    if (!v2End(motionCapture, @{@"outDepth":snap_d, @"outMotion":snap_m}, commands, fence, NO)) {
                                        [cb_retain addObject:motionCapture];
                                        fprintf(stderr, "V2 motion output readback unavailable\n");
                                    }
                                }
                                fg_snap_w = sw;
                                fg_snap_h = sh;
                                fg_snap_mv_sx = smv_sx;
                                fg_snap_mv_sy = smv_sy;
                                fg_snap_near = cam_near;
                                fg_snap_far = cam_far;
                                fg_snap_fov = cam_fov;
                                fg_snap_dt = cam_dt;
                                fg_snap_depth_rev = (uflags & 0x8ull) != 0 ? 1 : 0;
                                fg_snap_reset = reset ? 1 : 0;
                                atomic_store_explicit(&fg_snap_valid, 1, memory_order_release);
                            } else fg_idle(3, "no texture for the depth and motion snapshot");
                        } else fg_idle(4, "the snapshot pipeline was not made");
                    }
                } else if (mfx_fg_enabled && mfx_fg_ok) {
                    fg_idle(5, !depth_tex || !motion_tex ? "the upscale came without a depth or a motion texture"
                        : depth_tex.width != motion_tex.width || depth_tex.height != motion_tex.height
                            ? "the upscale's depth and motion textures differ in size"
                            : "the upscale's depth or motion texture cannot be read by a shader");
                }
                // MetalFX Spatial fallback (when mode == 1 or temporal unavailable/unsupported).
                if (!did_mfx && umode != 2 && [MTLFXSpatialScalerDescriptor supportsDevice:device]) {
                    MTLFXSpatialScalerColorProcessingMode cm = (uflags & 1ull)
                        ? MTLFXSpatialScalerColorProcessingModeHDR
                        : MTLFXSpatialScalerColorProcessingModePerceptual;
                    struct mfx_spatial_key want;
                    memset(&want, 0, sizeof(want));
                    want.color_fmt = color_view.pixelFormat;
                    want.in_w = color_view.width;
                    want.in_h = color_view.height;
                    want.out_w = out_w;
                    want.out_h = out_h;
                    want.mode = cm;
                    if (!mfx_spatial || memcmp(&mfx_spatial_k, &want, sizeof(want)) != 0) {
                        if (mfx_spatial) {
                            if (!cb_retain) cb_retain = [NSMutableArray new];
                            [cb_retain addObject:mfx_spatial];
                            mfx_spatial = nil;
                        }
                        MTLFXSpatialScalerDescriptor *sd = [MTLFXSpatialScalerDescriptor new];
                        sd.colorTextureFormat = want.color_fmt;
                        sd.outputTextureFormat = MTLPixelFormatRGBA16Float;
                        sd.inputWidth = want.in_w;
                        sd.inputHeight = want.in_h;
                        sd.outputWidth = want.out_w;
                        sd.outputHeight = want.out_h;
                        sd.colorProcessingMode = want.mode;
                        mfx_spatial = [sd newSpatialScalerWithDevice:device];
                        if (mfx_spatial) mfx_spatial_k = want;
                    }
                    if (mfx_spatial && (color_view.usage & mfx_spatial.colorTextureUsage) == mfx_spatial.colorTextureUsage) {
                        if (!cb_retain) cb_retain = [NSMutableArray new];
                        id<MTLTexture> out_tex = ensure_mfx_out(out_w, out_h, mfx_spatial.outputTextureUsage, cb_retain);
                        if (out_tex) {
                            FLUSH_PRE_MFX();
                            mfx_spatial.colorTexture = color_view;
                            mfx_spatial.outputTexture = out_tex;
                            mfx_spatial.inputContentWidth = in_w;
                            mfx_spatial.inputContentHeight = in_h;
                            mfx_spatial.fence = fence;
                            id<MTLCommandBuffer> mfx_cb = [queue commandBuffer];
                            [mfx_spatial encodeToCommandBuffer:mfx_cb];
                            mfx_spatial.colorTexture = nil; mfx_spatial.outputTexture = nil;
                            [mfx_cb addCompletedHandler:^(id<MTLCommandBuffer> done) {
                                atomic_fetch_sub(&cb_inflight, 1);
                                if (done.status == MTLCommandBufferStatusError) {
                                    if (error_word) atomic_fetch_add(error_word, 1);
                                    static _Atomic u64 mfx_sp_err_said;
                                    if (atomic_fetch_add(&mfx_sp_err_said, 1) < 8) {
                                        say_memory("a MetalFX spatial GPU error");
                                        fprintf(stderr, "winmac_metal: MetalFX spatial command buffer failed: code %ld, %s\n",
                                                (long)done.error.code, done.error.localizedDescription.UTF8String ?: "?");
                                    }
                                } else if (gpu_word && done.status == MTLCommandBufferStatusCompleted
                                           && done.GPUEndTime > done.GPUStartTime && (done.GPUEndTime - done.GPUStartTime) < 60.0) {
                                    u64 cb_ns = (u64)((done.GPUEndTime - done.GPUStartTime) * 1e9);
                                    atomic_fetch_add(gpu_word, cb_ns);
                                }
                            }];
                            atomic_fetch_add(&cb_inflight, 1);
                            commit_timed(mfx_cb);
                            id<MTLComputePipelineState> fp = mfx_finish_pipeline(dst_rgb9e5 ? 1 : 0);
                            if (fp) {
                                struct mfx_finish_args fa = { out_w, out_h, use_sharp, 0.0f };
                                COMPUTE
                                [compute setComputePipelineState:fp];
                                RESET_COMPUTE_CACHE();
                                [compute setTexture:out_tex atIndex:0];
                                [compute setTexture:dst_tex atIndex:1];
                                [compute setBytes:&fa length:sizeof(fa) atIndex:0];
                                [compute dispatchThreadgroups:MTLSizeMake((out_w + 7) / 8, (out_h + 7) / 8, 1)
                                        threadsPerThreadgroup:MTLSizeMake(8, 8, 1)];
                                [compute memoryBarrierWithScope:MTLBarrierScopeTextures];
                                compute_dirty = 0;
                                did_mfx = 1;
                            }
                        }
                    }
                }
                // Bilinear fallback if MetalFX could not run.
                if (!did_mfx) {
                    id<MTLComputePipelineState> pipeline = spatial_upscale_pipeline(dst_rgb9e5);
                    if (!pipeline) { ok = 0; break; }
                    uint32_t sizes[] = { in_w, in_h, out_w, out_h };
                    COMPUTE
                    if (compute_dirty) [compute memoryBarrierWithScope:MTLBarrierScopeBuffers | MTLBarrierScopeTextures];
                    [compute setComputePipelineState:pipeline];
                    RESET_COMPUTE_CACHE();
                    [compute setTexture:color_view atIndex:0];
                    [compute setTexture:dst_tex atIndex:1];
                    [compute setBytes:sizes length:sizeof(sizes) atIndex:0];
                    [compute dispatchThreadgroups:MTLSizeMake((out_w + 7) / 8, (out_h + 7) / 8, 1)
                            threadsPerThreadgroup:MTLSizeMake(8, 8, 1)];
                    [compute memoryBarrierWithScope:MTLBarrierScopeTextures];
                    compute_dirty = 0;
                }
                break;
            }
            case K_COPY:
                if (profile_cpu) atomic_fetch_add(&cmd_copy, 1);
                if (len != 6) { ok = 0; break; }
                FP_COUNT(o[2] | 1);
                BLIT
                gt_pre[0]++; gt_pre_bytes += o[4];
                [blit copyFromBuffer:OBJ(o[0]) sourceOffset:o[1] toBuffer:OBJ(o[2]) destinationOffset:o[3] size:o[4]];
                break;
            case K_FILL:
                if (profile_cpu) atomic_fetch_add(&cmd_fill, 1);
                if (len != 5) { ok = 0; break; }
                FP_COUNT(o[0] | 2);
                BLIT
                gt_pre[1]++; gt_pre_bytes += o[2];
                [blit fillBuffer:OBJ(o[0]) range:NSMakeRange(o[1], o[2]) value:(uint8_t)o[3]];
                break;
            case K_PASS: {
                if (profile_cpu && len >= 53) {
                    atomic_fetch_add(&bp_passes, 1);
                    if (adj) {
                        if (!adj_bar) atomic_fetch_add(&bp_pairs, 1);
                        int same = 1, clear = 0;
                        for (int q = 0; q < 8; q++) {
                            if (o[5 * q] != prev_begin[5 * q] || o[5 * q + 1] != prev_begin[5 * q + 1]) same = 0;
                            if (o[5 * q] && (o[5 * q + 2] & 0xff) % 3 == 1) clear = 1;
                        }
                        if (o[40] != prev_begin[40] || o[41] != prev_begin[41] || o[44] != prev_begin[44] || o[45] != prev_begin[45]) same = 0;
                        if (o[48] != prev_begin[48] || o[49] != prev_begin[49] || o[50] != prev_begin[50] || o[51] != prev_begin[51]) same = 0;
                        if (o[40] && (o[42] & 0xff) % 3 == 1) clear = 1;
                        if (o[44] && (o[46] & 0xff) % 3 == 1) clear = 1;
                        if (same && !adj_bar) { atomic_fetch_add(&bp_same, 1); if (!clear) atomic_fetch_add(&bp_merge, 1); }
                        if (same && adj_bar) { atomic_fetch_add(&bp_bar_same, 1); if (!clear) atomic_fetch_add(&bp_bar_merge, 1); }
                    }
                    cur_begin = o; adj = 0; adj_bar = 0;
                }
                if (len != 53) { ok = 0; break; }
                if (fg_ui_split_enabled && mfx_fg_enabled
                    && (atomic_load_explicit(&fg_snap_valid, memory_order_acquire)
                        || atomic_load_explicit(&fg_pass_ready, memory_order_acquire))) {
                    u64 pipe = fg_composite_pipeline(o, w, at + len, a->words);
                    if (pipe && objc_getAssociatedObject(OBJ(pipe), &fg_composite_tag)) {
                        id<MTLTexture> t = OBJ(o[0]);
                        if (t && t.width && t.height) {
                            if (!cb_retain) cb_retain = [NSMutableArray new];
                            id<MTLTexture> scene = mfx_ensure_private_tex(
                                &fg_curr_color, &fg_curr_w, &fg_curr_h, &fg_curr_fmt, &fg_curr_usage,
                                t.width, t.height, t.pixelFormat,
                                MTLTextureUsageShaderRead | fg_ui_color_extra_usage, cb_retain);
                            if (scene) {
                                END_ACCEL
                                BLIT
                                if (blit) {
                                    [blit copyFromTexture:t toTexture:scene];
                                    [cb_retain addObject:scene];
                                    fg_composite_target = t;
                                }
                            }
                        }
                    }
                }
                // WINMAC_METAL_GPU_TIMES=3: what the first passes on targets 3000 texels wide or more are made of.
                { static int big = -1; static _Atomic int said;
                  if (big < 0) { const char *e = getenv("WINMAC_METAL_GPU_TIMES"); big = e && atoi(e) >= 3; }
                  if (big) {
                      __unsafe_unretained id<MTLTexture> t0 = o[0] ? OBJ(o[0]) : (o[40] ? OBJ(o[40]) : nil);
                      if (t0 && t0.width >= 3000 && atomic_fetch_add(&said, 1) < 24) {
                          char line[600]; int n = snprintf(line, sizeof line, "winmac_metal: big pass %lux%lu:", (unsigned long)t0.width, (unsigned long)t0.height);
                          for (int q = 0; q < 8; q++) if (o[5 * q]) { __unsafe_unretained id<MTLTexture> t = OBJ(o[5 * q]);
                              n += snprintf(line + n, sizeof line - n, " c%d fmt %lu %lux%lu mips %lu samples %lu act %llx;", q, (unsigned long)t.pixelFormat, (unsigned long)t.width, (unsigned long)t.height, (unsigned long)t.mipmapLevelCount, (unsigned long)t.sampleCount, o[5 * q + 2]); }
                          if (o[40]) { __unsafe_unretained id<MTLTexture> t = OBJ(o[40]); n += snprintf(line + n, sizeof line - n, " depth fmt %lu %lux%lu act %llx;", (unsigned long)t.pixelFormat, (unsigned long)t.width, (unsigned long)t.height, o[42]); }
                          n += snprintf(line + n, sizeof line - n, " words 48..52: %llu %llu %llu %llu %llu; draws after:", o[48], o[49], o[50], o[51], o[52]);
                          unsigned draws = 0, kinds = 0;
                          for (u64 i = at + len; i < a->words;) { u64 h = w[i], l = (h >> 16) & 0xffff, k = h & 0xffff;
                              if (l == 0 || k == K_END_PASS || k == K_PASS) break;
                              if (k == K_DRAW || k == K_DRAW_INDEXED || k == K_DRAW_MESH || k == K_DRAW_GEOMETRY) { draws++; if (draws <= 4) n += snprintf(line + n, sizeof line - n, " [kind %llu: %llu %llu %llu %llu]", k, w[i + 1], w[i + 2], w[i + 3], w[i + 4]); }
                              kinds++; i += l; }
                          fprintf(stderr, "%s; %u draws, %u commands\n", line, draws, kinds);
                      }
                  } }
                END_BLIT
                END_RENDER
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
                                COMPUTE
                                if (compute_dirty) [compute memoryBarrierWithScope:MTLBarrierScopeTextures];
                                [compute setComputePipelineState:spso];
                                [compute setTexture:ow_slot->depth atIndex:0];
                                [compute setTexture:ow_slot->motion atIndex:1];
                                [compute setTexture:snap_d atIndex:2];
                                [compute setTexture:snap_m atIndex:3];
                                [compute setBytes:&sa length:sizeof(sa) atIndex:0];
                                [compute dispatchThreadgroups:MTLSizeMake((sw + 15) / 16, (sh + 15) / 16, 1)
                                        threadsPerThreadgroup:MTLSizeMake(16, 16, 1)];
                                compute_dirty = 1;
                                if (fg_project_enabled && !fg_project_failed && fg_risk_pso) {
                                    [compute memoryBarrierWithScope:MTLBarrierScopeTextures];
                                    id<MTLBuffer> result = fg_motion_risk(compute, snap_m, sa.mv_sx, sa.mv_sy);
                                    if (result) {
                                        [commands addCompletedHandler:^(id<MTLCommandBuffer> done) {
                                            fg_motion_result(done.status != MTLCommandBufferStatusCompleted ||
                                                             *(const uint32_t *)result.contents != 0);
                                        }];
                                    } else {
                                        fg_motion_result(YES);
                                    }
                                }
                                RESET_COMPUTE_CACHE();
                                [cb_retain addObject:ow_slot->depth];
                                [cb_retain addObject:ow_slot->motion];
                                fg_pass_populate_snap_meta(ow_slot, rev);
                                atomic_store_explicit(&fg_snap_valid, 1, memory_order_release);
                                fg_pass_log_once("m3-pre-overwrite", ow_slot->depth, ow_slot->motion, rev, smv_sx, smv_sy);
                            }
                        }
                    }
                }
                // The pass's indirect draws, clamped in one batched compute dispatch before it starts.
                if (has_indirect_draws && clamped_at && scratch) {
                    u64 n_jobs = 0;
                    for (u64 i = at + len; i < a->words;) {
                        u64 h = w[i], l = (h >> 16) & 0xffff;
                        if (l == 0 || (h & 0xffff) == K_END_PASS || (h & 0xffff) == K_PASS) break;
                        if ((h & 0xffff) == K_INDIRECT && l == 17 && w[i + 1] != 2 && w[i + 5] && w[i + 2]) n_jobs++;
                        i += l;
                    }
                    if (n_jobs > 0) {
                        u64 jobs_off = scratch_used;
                        scratch_used += n_jobs * sizeof(struct clamp_job);
                        struct clamp_job *jobs = (struct clamp_job *)((uint8_t *)scratch.contents + jobs_off);
                        u64 ji = 0;
                        for (u64 i = at + len, k = indirect_seen; i < a->words && ji < n_jobs;) {
                            u64 h = w[i], l = (h >> 16) & 0xffff;
                            if (l == 0 || (h & 0xffff) == K_END_PASS || (h & 0xffff) == K_PASS) break;
                            if ((h & 0xffff) == K_INDIRECT && l == 17) {
                                const u64 *c = w + i + 1;
                                if (c[0] != 2 && c[4] && c[1]) {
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
                        COMPUTE
                        if (compute_dirty) {
                            [compute memoryBarrierWithScope:MTLBarrierScopeBuffers | MTLBarrierScopeTextures];
                            compute_dirty = 0;
                        }
                        dispatch_clamp_batch(compute, scratch, jobs_off, ji);
                        RESET_COMPUTE_CACHE();
                    }
                    // GPU-side indirect RECTANGLE_LIST vertex expansion right after clamping.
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
                            COMPUTE
                            [compute memoryBarrierWithScope:MTLBarrierScopeBuffers];
                            for (u64 i = at + len, k = indirect_seen; i < a->words;) {
                                u64 h = w[i], l = (h >> 16) & 0xffff;
                                if (l == 0 || (h & 0xffff) == K_END_PASS || (h & 0xffff) == K_PASS) break;
                                if ((h & 0xffff) == K_EXPAND_RECTS_INDIRECT && l >= 9) {
                                    // Find the immediately following K_INDIRECT's clamped slot `k` and rewrite once.
                                    u64 group_start = i, group_end = i;
                                    u64 min_max_rects = ~0ull;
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
                                            [compute setComputePipelineState:ep];
                                            [compute setBuffer:scratch offset:args_off atIndex:0];
                                            [compute setBuffer:OBJ(ro[1]) offset:ro[2] atIndex:1];
                                            [compute setBuffer:rect_scratch offset:out_off atIndex:2];
                                            [compute setBytes:&prm length:sizeof(prm) atIndex:3];
                                            [compute setBuffer:(is_idx ? OBJ(ro[6]) : scratch) offset:(is_idx ? ro[7] : 0) atIndex:4];
                                            [compute dispatchThreadgroups:MTLSizeMake((max_rects + 63) / 64, 1, 1)
                                                    threadsPerThreadgroup:MTLSizeMake(64, 1, 1)];
                                        }
                                        gi += gl;
                                    }
                                    if (rp && args_off && min_max_rects != ~0ull) {
                                        struct rect_rewrite_params rw = { (uint32_t)min_max_rects, group_indexed };
                                        [compute memoryBarrierWithScope:MTLBarrierScopeBuffers];
                                        [compute setComputePipelineState:rp];
                                        [compute setBuffer:scratch offset:args_off atIndex:0];
                                        [compute setBytes:&rw length:sizeof(rw) atIndex:1];
                                        [compute dispatchThreadgroups:MTLSizeMake(1, 1, 1)
                                                threadsPerThreadgroup:MTLSizeMake(1, 1, 1)];
                                        [compute memoryBarrierWithScope:MTLBarrierScopeBuffers];
                                    }
                                    RESET_COMPUTE_CACHE();
                                    i = group_end;
                                    continue;
                                }
                                if ((h & 0xffff) == K_INDIRECT && l == 17) k++;
                                i += l;
                            }
                        }
                    }
                }
                END_COMPUTE
                MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
                static const MTLLoadAction loads[3] = {MTLLoadActionLoad, MTLLoadActionClear, MTLLoadActionDontCare};
                static const MTLStoreAction stores[2] = {MTLStoreActionStore, MTLStoreActionDontCare};
#if defined(__aarch64__)
                int split_store = pass_has_inpass_barrier(w, a->words, at + len);
#endif
                for (int i = 0; i < 8; i++) {
                    const u64 *c = o + 5 * i;
                    if (!c[0]) continue;
                    __unsafe_unretained MTLRenderPassColorAttachmentDescriptor *d = pass.colorAttachments[i];
                    __unsafe_unretained id<MTLTexture> ct = OBJ(c[0]);
                    d.texture = ct;
                    d.level = c[1] & 0xffff;
                    // A 3D texture's slices are its depth planes.
                    if (ct.textureType == MTLTextureType3D) d.depthPlane = c[1] >> 16 & 0xffff;
                    else d.slice = c[1] >> 16 & 0xffff;
                    d.loadAction = loads[(c[2] & 0xff) % 3];
#if defined(__aarch64__)
                    d.storeAction = split_store ? MTLStoreActionStore : stores[(c[2] >> 8 & 0xff) % 2];
#else
                    d.storeAction = stores[(c[2] >> 8 & 0xff) % 2];
#endif
                    d.clearColor = MTLClearColorMake(as_float(c[3]), as_float(c[3] >> 32), as_float(c[4]), as_float(c[4] >> 32));
                }
                const u64 *dp = o + 40, *st = o + 44;
                if (dp[0]) {
                    __unsafe_unretained MTLRenderPassDepthAttachmentDescriptor *da = pass.depthAttachment;
                    da.texture = OBJ(dp[0]);
                    da.level = dp[1] & 0xffff;
                    da.slice = dp[1] >> 16 & 0xffff;
                    da.loadAction = loads[(dp[2] & 0xff) % 3];
#if defined(__aarch64__)
                    da.storeAction = split_store ? MTLStoreActionStore : stores[(dp[2] >> 8 & 0xff) % 2];
#else
                    da.storeAction = stores[(dp[2] >> 8 & 0xff) % 2];
#endif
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
                    sa.slice = st[1] >> 16 & 0xffff;
                    sa.loadAction = loads[(st[2] & 0xff) % 3];
#if defined(__aarch64__)
                    sa.storeAction = split_store ? MTLStoreActionStore : stores[(st[2] >> 8 & 0xff) % 2];
#else
                    sa.storeAction = stores[(st[2] >> 8 & 0xff) % 2];
#endif
                    sa.clearStencil = (uint32_t)st[3];
                }
                // A pass with no attachment (rasterizing for its side effects)
                // needs its size and sample count given.
                pass.renderTargetWidth = o[48];
                pass.renderTargetHeight = o[49];
                pass.defaultRasterSampleCount = o[50] ? o[50] : 1;
                if (o[51] > 1) pass.renderTargetArrayLength = o[51];
                if (gt_sb && gt_n < GT_MAX) {
                    pass.sampleBufferAttachments[0].sampleBuffer = gt_sb;
                    pass.sampleBufferAttachments[0].startOfVertexSampleIndex = 2 * gt_n;
                    pass.sampleBufferAttachments[0].endOfFragmentSampleIndex = 2 * gt_n + 1;
                    gt_cur = &gt_rec[gt_n++]; memset(gt_cur, 0, sizeof *gt_cur); GT_PRE();
                    gt_cur->kind = 1; gt_cur->w = (uint32_t)o[48]; gt_cur->h = (uint32_t)o[49];
                } else {
                    gt_cur = NULL;
                }
                render = [commands renderCommandEncoderWithDescriptor:pass];
                ENC_LABEL(render, 'R')
                if (!render) { ok = 0; break; }
                RESET_RENDER_CACHE();
                [render waitForFence:fence beforeStages:ALL_RENDER];
                pass_w = o[48];
                pass_h = o[49];
                if (fg_pass_capture_enabled() && !fg_temporal_seen) {
                    fg_pass_desc = pass;
                    fg_draw_writes = 0;
                    fg_draw_rev_z = -1;
                }
#if defined(__aarch64__)
                cur_pass_o = o;
#endif
                break;
            }
            case K_END_PASS:
                if (cur_begin) { prev_begin = cur_begin; adj = 1; }
                END_RENDER
                break;
            case K_RENDER_PIPELINE:
                if (len != 3 || !render) { ok = 0; break; }
                fp_rp = o[0];
                if (cur_rpipe != o[0]) { [render setRenderPipelineState:OBJ(o[0])]; cur_rpipe = o[0]; }
                if (cur_rdstate != o[1]) { [render setDepthStencilState:o[1] ? OBJ(o[1]) : default_depth]; cur_rdstate = o[1]; }
                if (fg_pass_desc) {
                    NSNumber *cw = objc_getAssociatedObject(OBJ(o[0]), &fg_color_writes_key);
                    fg_pipe_writes = cw ? cw.unsignedIntValue : 0u;
                    NSNumber *dc = o[1] ? objc_getAssociatedObject(OBJ(o[1]), &fg_depth_compare_key) : nil;
                    fg_pipe_rev_z = dc ? fg_pass_reverse_for_compare(dc.unsignedIntegerValue) : -1;
                }
                break;
            case K_RASTER:
                if (len != 8 || !render) { ok = 0; break; }
                if (!cur_has_raster || memcmp(cur_raster, o, sizeof(cur_raster)) != 0) {
                    memcpy(cur_raster, o, sizeof(cur_raster));
                    cur_has_raster = 1;
                    [render setCullMode:(MTLCullMode)o[0]];
                    [render setFrontFacingWinding:(MTLWinding)o[1]];
                    [render setTriangleFillMode:(MTLTriangleFillMode)o[2]];
                    [render setDepthBias:as_float(o[3]) slopeScale:as_float(o[4]) clamp:as_float(o[5])];
                    [render setDepthClipMode:(MTLDepthClipMode)o[6]];
                }
                break;
            case K_VIEWPORTS: {
                if (len < 2 || !render || len != 2 + 3 * o[0] || o[0] > 16) { ok = 0; break; }
                MTLViewport v[16];
                for (u64 i = 0; i < o[0]; i++) {
                    const u64 *x = o + 1 + 3 * i;
                    v[i] = (MTLViewport){as_float(x[0]), as_float(x[0] >> 32), as_float(x[1]), as_float(x[1] >> 32),
                                         as_float(x[2]), as_float(x[2] >> 32)};
                }
                [render setViewports:v count:o[0]];
#if defined(__aarch64__)
                cur_n_vp = o[0];
                memcpy(cur_vp, v, (size_t)o[0] * sizeof(MTLViewport));
#endif
                break;
            }
            case K_SCISSORS: {
                if (len < 2 || !render || len != 2 + 2 * o[0] || o[0] > 16) { ok = 0; break; }
                MTLScissorRect r[16];
                for (u64 i = 0; i < o[0]; i++) {
                    const u64 *x = o + 1 + 2 * i;
                    NSUInteger sx = (NSUInteger)(x[0] & 0xffffffff), sy = (NSUInteger)(x[0] >> 32);
                    NSUInteger sw = (NSUInteger)(x[1] & 0xffffffff), sh = (NSUInteger)(x[1] >> 32);
                    if (pass_w && sx > pass_w) sx = pass_w;
                    if (pass_h && sy > pass_h) sy = pass_h;
                    if (pass_w && sx + sw > pass_w) sw = pass_w - sx;
                    if (pass_h && sy + sh > pass_h) sh = pass_h - sy;
                    r[i] = (MTLScissorRect){sx, sy, sw, sh};
                }
                [render setScissorRects:r count:o[0]];
#if defined(__aarch64__)
                cur_n_sc = o[0];
                memcpy(cur_sc, r, (size_t)o[0] * sizeof(MTLScissorRect));
#endif
                break;
            }
            case K_BLEND_COLOR:
                if (len != 3 || !render) { ok = 0; break; }
                if (!cur_has_blend || cur_blend[0] != o[0] || cur_blend[1] != o[1]) {
                    cur_blend[0] = o[0]; cur_blend[1] = o[1]; cur_has_blend = 1;
                    [render setBlendColorRed:as_float(o[0]) green:as_float(o[0] >> 32) blue:as_float(o[1]) alpha:as_float(o[1] >> 32)];
                }
                break;
            case K_STENCIL_REF:
                if (len != 3 || !render) { ok = 0; break; }
                if (!cur_has_sref || cur_sref[0] != o[0] || cur_sref[1] != o[1]) {
                    cur_sref[0] = o[0]; cur_sref[1] = o[1]; cur_has_sref = 1;
                    [render setStencilFrontReferenceValue:(uint32_t)o[0] backReferenceValue:(uint32_t)o[1]];
                }
                break;
            case K_ARGS: {
                if (len != 6 || !render) { ok = 0; break; }
                const void *bytes = (const void *)(uintptr_t)o[1];
                u64 stage = o[0];
                if (reuse_args && stage < 4 && cur_rtlab[stage] &&
                    (!o[3] || cur_rh[stage][0] == o[3]) && (!o[4] || cur_rh[stage][1] == o[4]) &&
                    same_args(render_args[stage], bytes, o[2], 256)) break;
                int use_tlab = (tlab_ptr && o[2] && tlab_used + o[2] <= tlab_cap);
                u64 toff = 0;
                if (use_tlab) {
                    toff = tlab_used;
                    memcpy(tlab_ptr + toff, bytes, o[2]);
                    if (reuse_args && stage < 4) render_args[stage] = (struct bound_args){tlab_ptr + toff, o[2]};
                    tlab_used += (o[2] + 15) & ~15ull;
                }
                switch (o[0]) {
                case 0:
                    if (o[3] && cur_rh[0][0] != o[3]) { [render setVertexBuffer:OBJ(o[3]) offset:0 atIndex:0]; cur_rh[0][0] = o[3]; }
                    if (o[4] && cur_rh[0][1] != o[4]) { [render setVertexBuffer:OBJ(o[4]) offset:0 atIndex:1]; cur_rh[0][1] = o[4]; }
                    if (use_tlab) {
                        if (!cur_rtlab[0]) { [render setVertexBuffer:tlab offset:toff atIndex:2]; cur_rtlab[0] = 1; }
                        else [render setVertexBufferOffset:toff atIndex:2];
#if defined(__aarch64__)
                        cur_rarg_kind[0] = 1; cur_rarg_off[0] = toff;
#endif
                    } else {
                        [render setVertexBytes:bytes length:o[2] atIndex:2]; cur_rtlab[0] = 0;
#if defined(__aarch64__)
                        cur_rarg_kind[0] = 2; cur_rarg_ptr[0] = bytes; cur_rarg_len[0] = o[2];
#endif
                    }
                    break;
                case 1:
                    if (o[3] && cur_rh[1][0] != o[3]) { [render setFragmentBuffer:OBJ(o[3]) offset:0 atIndex:0]; cur_rh[1][0] = o[3]; }
                    if (o[4] && cur_rh[1][1] != o[4]) { [render setFragmentBuffer:OBJ(o[4]) offset:0 atIndex:1]; cur_rh[1][1] = o[4]; }
                    if (use_tlab) {
                        if (!cur_rtlab[1]) { [render setFragmentBuffer:tlab offset:toff atIndex:2]; cur_rtlab[1] = 1; }
                        else [render setFragmentBufferOffset:toff atIndex:2];
#if defined(__aarch64__)
                        cur_rarg_kind[1] = 1; cur_rarg_off[1] = toff;
#endif
                    } else {
                        [render setFragmentBytes:bytes length:o[2] atIndex:2]; cur_rtlab[1] = 0;
#if defined(__aarch64__)
                        cur_rarg_kind[1] = 2; cur_rarg_ptr[1] = bytes; cur_rarg_len[1] = o[2];
#endif
                    }
                    break;
                case 2:
                    if (o[3] && cur_rh[2][0] != o[3]) { [render setMeshBuffer:OBJ(o[3]) offset:0 atIndex:0]; cur_rh[2][0] = o[3]; }
                    if (o[4] && cur_rh[2][1] != o[4]) { [render setMeshBuffer:OBJ(o[4]) offset:0 atIndex:1]; cur_rh[2][1] = o[4]; }
                    if (use_tlab) {
                        if (!cur_rtlab[2]) { [render setMeshBuffer:tlab offset:toff atIndex:2]; cur_rtlab[2] = 1; }
                        else [render setMeshBufferOffset:toff atIndex:2];
#if defined(__aarch64__)
                        cur_rarg_kind[2] = 1; cur_rarg_off[2] = toff;
#endif
                    } else {
                        [render setMeshBytes:bytes length:o[2] atIndex:2]; cur_rtlab[2] = 0;
#if defined(__aarch64__)
                        cur_rarg_kind[2] = 2; cur_rarg_ptr[2] = bytes; cur_rarg_len[2] = o[2];
#endif
                    }
                    break;
                case 3:
                    if (o[3] && cur_rh[3][0] != o[3]) { [render setObjectBuffer:OBJ(o[3]) offset:0 atIndex:0]; cur_rh[3][0] = o[3]; }
                    if (o[4] && cur_rh[3][1] != o[4]) { [render setObjectBuffer:OBJ(o[4]) offset:0 atIndex:1]; cur_rh[3][1] = o[4]; }
                    if (use_tlab) {
                        if (!cur_rtlab[3]) { [render setObjectBuffer:tlab offset:toff atIndex:2]; cur_rtlab[3] = 1; }
                        else [render setObjectBufferOffset:toff atIndex:2];
#if defined(__aarch64__)
                        cur_rarg_kind[3] = 1; cur_rarg_off[3] = toff;
#endif
                    } else {
                        [render setObjectBytes:bytes length:o[2] atIndex:2]; cur_rtlab[3] = 0;
#if defined(__aarch64__)
                        cur_rarg_kind[3] = 2; cur_rarg_ptr[3] = bytes; cur_rarg_len[3] = o[2];
#endif
                    }
                    break;
                default:
                    ok = 0;
                }
                break;
            }
            case K_DRAW:
                if (len != 6 || !render) { ok = 0; break; }
                FLUSH_RENDER_BARRIER();
                if (fg_pass_desc) {
                    fg_draw_writes |= fg_pipe_writes | (fg_pipe_rev_z >= 0 ? FG_DEPTH_WRITE : 0u);
                    if (fg_pipe_rev_z >= 0) fg_draw_rev_z = fg_pipe_rev_z;
                }
                render_dirty = 1;
                FP_COUNT(fp_rp);
                FP_ADD(fp_rp, o[3]);
                [render drawPrimitives:(MTLPrimitiveType)o[0] vertexStart:o[1] vertexCount:o[2] instanceCount:o[3] baseInstance:o[4]];
                break;
            case K_DRAW_INDEXED:
                if (len != 9 || !render) { ok = 0; break; }
                FLUSH_RENDER_BARRIER();
                if (fg_pass_desc) {
                    fg_draw_writes |= fg_pipe_writes | (fg_pipe_rev_z >= 0 ? FG_DEPTH_WRITE : 0u);
                    if (fg_pipe_rev_z >= 0) fg_draw_rev_z = fg_pipe_rev_z;
                }
                render_dirty = 1;
                FP_COUNT(fp_rp);
                FP_ADD(fp_rp, o[5]);
                [render drawIndexedPrimitives:(MTLPrimitiveType)o[0] indexCount:o[1]
                                    indexType:o[2] ? MTLIndexTypeUInt32 : MTLIndexTypeUInt16
                                  indexBuffer:OBJ(o[3]) indexBufferOffset:o[4]
                                instanceCount:o[5] baseVertex:(NSInteger)o[6] baseInstance:o[7]];
                break;
            case K_UPLOAD:
                if (profile_cpu) atomic_fetch_add(&cmd_upload, 1);
                if (len != 14) { ok = 0; break; }
                FP_COUNT(o[4] | 3);
                BLIT
                gt_pre[2]++;
                // A combined depth-stencil texture takes its depth plane (the plane D3D12 copies as subresource plane 0).
                [blit copyFromBuffer:OBJ(o[0]) sourceOffset:o[1] sourceBytesPerRow:o[2] sourceBytesPerImage:o[3]
                          sourceSize:MTLSizeMake(o[10], o[11], o[12]) toTexture:OBJ(o[4]) destinationSlice:o[6]
                    destinationLevel:o[5] destinationOrigin:MTLOriginMake(o[7], o[8], o[9])
                             options:depth_plane_option(OBJ(o[4]))];
                break;
            case K_COPY_TEXTURE:
                if (profile_cpu) atomic_fetch_add(&cmd_copytex, 1);
                if (len != 16) { ok = 0; break; }
                FP_COUNT(o[9] | 4);
                BLIT
                gt_pre[2]++;
                [blit copyFromTexture:OBJ(o[0]) sourceSlice:o[1] sourceLevel:o[2] sourceOrigin:MTLOriginMake(o[3], o[4], o[5])
                           sourceSize:MTLSizeMake(o[6], o[7], o[8]) toTexture:OBJ(o[9]) destinationSlice:o[10]
                     destinationLevel:o[11] destinationOrigin:MTLOriginMake(o[12], o[13], o[14])];
                break;
            case K_RESOLVE: {
                // An empty render pass that loads the multisample texture and resolves it into the single-sample
                // one, keeping the multisample texels for later passes. Colour formats only (the caller checks).
                if (len != 7 || !o[0] || !o[3]) { ok = 0; break; }
                __unsafe_unretained id<MTLTexture> ms = OBJ(o[0]), one = OBJ(o[3]);
                if (ms.sampleCount < 2 || one.sampleCount != 1 || ms.pixelFormat != one.pixelFormat) { ok = 0; break; }
                END_COMPUTE END_BLIT END_RENDER
                MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
                __unsafe_unretained MTLRenderPassColorAttachmentDescriptor *ra = pass.colorAttachments[0];
                ra.texture = ms;
                ra.slice = o[1];
                ra.level = o[2];
                ra.loadAction = MTLLoadActionLoad;
                ra.storeAction = MTLStoreActionStoreAndMultisampleResolve;
                ra.resolveTexture = one;
                ra.resolveSlice = o[4];
                ra.resolveLevel = o[5];
                render = [commands renderCommandEncoderWithDescriptor:pass];
                ENC_LABEL(render, 'R')
                if (!render) { ok = 0; break; }
                RESET_RENDER_CACHE();
                [render waitForFence:fence beforeStages:ALL_RENDER];
                END_RENDER
                break;
            }
            case K_CLEAR_RECT: {
                // A pass on each slice that loads it and draws the colour over the scissor rectangle; the
                // texels outside the rectangle stay.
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
                END_COMPUTE END_BLIT END_RENDER
                for (u64 cs = 0; cs < (o[3] ? o[3] : 1); cs++) {
                    MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
                    __unsafe_unretained MTLRenderPassColorAttachmentDescriptor *ra = pass.colorAttachments[0];
                    ra.texture = ct;
                    ra.level = o[2];
                    if (ct.textureType == MTLTextureType3D) ra.depthPlane = o[1] + cs;
                    else ra.slice = o[1] + cs;
                    ra.loadAction = MTLLoadActionLoad;
                    ra.storeAction = MTLStoreActionStore;
                    render = [commands renderCommandEncoderWithDescriptor:pass];
                    ENC_LABEL(render, 'R')
                    if (!render) { ok = 0; break; }
                    RESET_RENDER_CACHE();
                    [render waitForFence:fence beforeStages:ALL_RENDER];
                    [render setRenderPipelineState:cp];
                    [render setScissorRect:(MTLScissorRect){ cx, cy, rw, rh }];
                    [render setFragmentBytes:cv length:sizeof(cv) atIndex:0];
                    [render drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
                    END_RENDER
                }
                break;
            }
            case K_DOWNLOAD:
                if (profile_cpu) atomic_fetch_add(&cmd_download, 1);
                if (len != 14) { ok = 0; break; }
                FP_COUNT(o[0] | 5);
                BLIT
                gt_pre[2]++;
                [blit copyFromTexture:OBJ(o[0]) sourceSlice:o[2] sourceLevel:o[1] sourceOrigin:MTLOriginMake(o[3], o[4], o[5])
                           sourceSize:MTLSizeMake(o[6], o[7], o[8]) toBuffer:OBJ(o[9]) destinationOffset:o[10]
               destinationBytesPerRow:o[11] destinationBytesPerImage:o[12]
                              options:depth_plane_option(OBJ(o[0]))];
                break;
            case K_VERTEX_BUFFERS: {
                if (len < 2 || !render || len != 2 + 4 * o[0]) { ok = 0; break; }
                for (u64 i = 0; i < o[0]; i++) {
                    const u64 *b = o + 1 + 4 * i;
#if defined(__aarch64__)
                    if (b[0] < 25) {
                        cur_vb[b[0]] = (struct saved_vb){ OBJ(b[1]), b[2], b[3], 1, 1 };
                    }
#endif
                    if (reuse_args && b[0] < 25) {
                        const u64 *previous = vertex_slots[b[0]];
                        vertex_slots[b[0]] = b;
                        if (previous && previous[1] == b[1] && previous[3] == b[3]) {
                            if (previous[2] == b[2]) continue;
                            if (b[1]) {
                                [render setVertexBufferOffset:b[2] attributeStride:b[3] atIndex:6 + b[0]];
                                continue;
                            }
                        }
                    }
                    [render setVertexBuffer:OBJ(b[1]) offset:b[2] attributeStride:b[3] atIndex:6 + b[0]];
                }
                break;
            }
            case K_DRAW_GEOMETRY: {
                if (len != 11 || !render) { ok = 0; break; }
                if (fg_pass_desc) {
                    fg_draw_writes |= fg_pipe_writes | (fg_pipe_rev_z >= 0 ? FG_DEPTH_WRITE : 0u);
                    if (fg_pipe_rev_z >= 0) fg_draw_rev_z = fg_pipe_rev_z;
                }
                FP_COUNT(fp_rp);
                uint32_t count = (uint32_t)o[2], instances = (uint32_t)o[3];
                uint32_t vertices = (uint32_t)o[7], prims = (uint32_t)o[8];
                if (!count || !instances || !vertices || !prims) break;
                // {count, instances, first, base instance} drawn, {count,
                // instances, first index, base vertex, base instance} indexed.
                uint32_t args[5] = {count, instances, (uint32_t)o[4], (uint32_t)(o[0] ? o[5] : o[6]), (uint32_t)(o[0] ? o[6] : 0)};
                struct draw_info info = {
                    .index_type = (uint16_t)o[0], .topology = 3,
                    .primitives_per_mesh_group = (uint16_t)prims, .object_group_vertices = (uint16_t)vertices,
                    .mesh_group_primitives = (uint16_t)prims, .geometry_instances = (uint16_t)(o[9] ? o[9] : 1),
                    .index_buffer = o[1],
                };
                [render setObjectBytes:args length:sizeof(args) atIndex:4];
                object_scratch = false;
                if (!reuse_args || !has_info || memcmp(&last_info, &info, sizeof(info))) {
                    [render setObjectBytes:&info length:sizeof(info) atIndex:5];
                    [render setMeshBytes:&info length:sizeof(info) atIndex:5];
                    last_info = info;
                    has_info = true;
                }
                FLUSH_RENDER_BARRIER();
                render_dirty = 1;
                [render drawMeshThreadgroups:MTLSizeMake((count + vertices - 1) / vertices, instances, 1)
                 threadsPerObjectThreadgroup:MTLSizeMake(vertices, 1, 1)
                   threadsPerMeshThreadgroup:MTLSizeMake(prims, 1, 1)];
                break;
            }
            case K_DRAW_MESH:
                if (len != 7 || !render) { ok = 0; break; }
                if (fg_pass_desc) {
                    fg_draw_writes |= fg_pipe_writes | (fg_pipe_rev_z >= 0 ? FG_DEPTH_WRITE : 0u);
                    if (fg_pipe_rev_z >= 0) fg_draw_rev_z = fg_pipe_rev_z;
                }
                FP_COUNT(fp_rp);
                FP_ADD(fp_rp, o[0] * o[1] * o[2]);
                FLUSH_RENDER_BARRIER();
                render_dirty = 1;
                [render drawMeshThreadgroups:MTLSizeMake(o[0], o[1], o[2])
                 threadsPerObjectThreadgroup:MTLSizeMake(1, 1, 1)
                   threadsPerMeshThreadgroup:MTLSizeMake(o[3], o[4], o[5])];
                break;
            case K_SYNC_DEPTH: {
                if (len != 6) { ok = 0; break; }
                u64 mode = o[0], w = o[3], h = o[4];
                if (!o[1] || !o[2] || !w || !h) break;
                if (mode == 1 || mode == 3 || mode == 5) {
                    // Depth/stencil -> color uint twin: compute read of depth/stencil is valid on Metal.
                    u64 pidx = mode == 1 ? 1 : (mode == 3 ? 2 : 3);
                    __unsafe_unretained id<MTLComputePipelineState> sp = sync_depth_pipeline(pidx);
                    if (!sp) break;
                    COMPUTE
                    if (compute_dirty) [compute memoryBarrierWithScope:MTLBarrierScopeTextures];
                    if (enc_notes && enc_note.length < 512) [enc_note appendFormat:@" depth=%llu@%llu", mode, at];
                    [compute setComputePipelineState:sp];
                    cur_cpipe = 0;
                    [compute setTexture:OBJ(o[1]) atIndex:0];
                    [compute setTexture:OBJ(o[2]) atIndex:1];
                    [compute dispatchThreadgroups:MTLSizeMake((w + 7) / 8, (h + 7) / 8, 1)
                            threadsPerThreadgroup:MTLSizeMake(8, 8, 1)];
                    [compute memoryBarrierWithScope:MTLBarrierScopeTextures];
                } else if (mode == 0 || mode == 2 || mode == 4) {
                    // Color uint twin -> depth/stencil: use blit via scratch buffer (Apple Silicon forbids
                    // compute shader writes directly to depth/stencil pixel formats).
                    __unsafe_unretained id<MTLTexture> sv = OBJ(o[1]);
                    __unsafe_unretained id<MTLTexture> dv = OBJ(o[2]);
                    __unsafe_unretained id<MTLTexture> st = sv.parentTexture ?: sv;
                    NSUInteger sl = sv.parentTexture ? sv.parentRelativeLevel : 0;
                    NSUInteger ss = sv.parentTexture ? sv.parentRelativeSlice : 0;
                    __unsafe_unretained id<MTLTexture> dt = dv.parentTexture ?: dv;
                    NSUInteger dl = dv.parentTexture ? dv.parentRelativeLevel : 0;
                    NSUInteger ds = dv.parentTexture ? dv.parentRelativeSlice : 0;
                    MTLPixelFormat dfmt = dt.pixelFormat;
                    MTLBlitOption bopt = MTLBlitOptionNone;
                    if (dfmt == MTLPixelFormatDepth32Float_Stencil8) {
                        bopt = (mode == 4) ? MTLBlitOptionStencilFromDepthStencil : MTLBlitOptionDepthFromDepthStencil;
                    }
                    if (mode == 0 && dfmt != MTLPixelFormatDepth16Unorm) {
                        // Upgraded D16 -> Depth32Float / Depth32Float_Stencil8: expand u16 to float32 in scratch.
                        __unsafe_unretained id<MTLComputePipelineState> sp = sync_depth_pipeline(0);
                        u64 bpr = ((w * 4) + 255ull) & ~255ull;
                        u64 bytes = bpr * h;
                        id<MTLBuffer> scratch = sp ? sync_depth_scratch_buf(bytes, &cb_retain) : nil;
                        if (!scratch) break;
                        uint32_t stride = (uint32_t)(bpr / 4);
                        COMPUTE
                        if (compute_dirty) [compute memoryBarrierWithScope:MTLBarrierScopeBuffers | MTLBarrierScopeTextures];
                        [compute setComputePipelineState:sp];
                        RESET_COMPUTE_CACHE();
                        [compute setTexture:sv atIndex:0];
                        [compute setBuffer:scratch offset:0 atIndex:0];
                        [compute setBytes:&stride length:sizeof(stride) atIndex:1];
                        [compute dispatchThreadgroups:MTLSizeMake((w + 7) / 8, (h + 7) / 8, 1)
                                threadsPerThreadgroup:MTLSizeMake(8, 8, 1)];
                        BLIT
                        [blit copyFromBuffer:scratch sourceOffset:0 sourceBytesPerRow:bpr sourceBytesPerImage:bytes
                                  sourceSize:MTLSizeMake(w, h, 1)
                                   toTexture:dt destinationSlice:ds destinationLevel:dl
                           destinationOrigin:MTLOriginMake(0, 0, 0) options:bopt];
                    } else {
                        u64 bpp = (mode == 0) ? 2 : (mode == 2 ? 4 : 1);
                        u64 bpr = ((w * bpp) + 255ull) & ~255ull;
                        u64 bytes = bpr * h;
                        id<MTLBuffer> scratch = sync_depth_scratch_buf(bytes, &cb_retain);
                        if (!scratch) break;
                        BLIT
                        [blit copyFromTexture:st sourceSlice:ss sourceLevel:sl
                                 sourceOrigin:MTLOriginMake(0, 0, 0) sourceSize:MTLSizeMake(w, h, 1)
                                     toBuffer:scratch destinationOffset:0
                         destinationBytesPerRow:bpr destinationBytesPerImage:bytes];
                        [blit copyFromBuffer:scratch sourceOffset:0 sourceBytesPerRow:bpr sourceBytesPerImage:bytes
                                  sourceSize:MTLSizeMake(w, h, 1)
                                   toTexture:dt destinationSlice:ds destinationLevel:dl
                           destinationOrigin:MTLOriginMake(0, 0, 0) options:bopt];
                    }
                }
                break;
            }
            case K_AMBIENT: {
                if (len != 10) { ok = 0; break; }
                __unsafe_unretained id<MTLComputePipelineState> ap = ambient_pipeline(o[0]);
                if (!ap || !ambient_cells || !ambient_points || !o[4] || !o[5] || !o[6]) break;
                bool store_depth = ambient_depth && o[0] == 3 && o[2] && o[4] == 20 && o[5] == 45 && o[6] == 1;
                bool use_depth = o[0] == 4 && depth_gather && o == depth_gather + 10 &&
                    o[2] == depth_gather[2] && o[8] && o[8] == depth_gather[8] &&
                    !memcmp((const void *)(uintptr_t)o[7], (const void *)(uintptr_t)depth_gather[7], o[8]);
                depth_gather = store_depth ? o : NULL;
                if (store_depth) ap = cached_gather;
                if (use_depth) ap = cached_raise;
                static const MTLSize tgs[8] = {
                    {8, 4, 1}, {1, 1, 1}, {8, 4, 1}, {8, 2, 1}, {8, 8, 1}, {8, 8, 2}, {8, 8, 1}, {8, 8, 1}
                };
                // The stream counts 8x8 shading tiles. Combine 4x4 of them;
                // ambient_raise bounds-checks the last partial row and column.
                MTLSize groups = MTLSizeMake(o[4], o[5], o[6]);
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
                GT_OWN(GT_AMBIENT + o[0])
                COMPUTE
                GT_OWNED(GT_AMBIENT + o[0])
                if (compute_dirty) [compute memoryBarrierWithScope:MTLBarrierScopeBuffers | MTLBarrierScopeTextures];
                [compute setComputePipelineState:ap];
                RESET_COMPUTE_CACHE();
                [compute setBuffer:ambient_cells offset:0 atIndex:0];
                [compute setBuffer:ambient_points offset:0 atIndex:1];
                [compute setBytes:(const void *)(uintptr_t)o[7] length:o[8] atIndex:2];
                if (ambient_unroll_ao && o[0] == 4) {
                    const float spiral[2] = {2.399963f, 12.0f};
                    [compute setBytes:spiral length:sizeof spiral atIndex:4];
                }
                if (store_depth || use_depth) [compute setBuffer:ambient_depth offset:0 atIndex:3];
                if (o[1]) [compute setTexture:OBJ(o[1]) atIndex:0];
                if (o[2]) [compute setTexture:OBJ(o[2]) atIndex:1];
                if (o[3]) [compute setTexture:OBJ(o[3]) atIndex:2];
                [compute dispatchThreadgroups:groups threadsPerThreadgroup:threads];
                [compute memoryBarrierWithScope:MTLBarrierScopeBuffers | MTLBarrierScopeTextures];
                compute_dirty = 0;
                break;
            }
            case K_CLEAR_UAV: {
                if (profile_cpu) atomic_fetch_add(&cmd_clearuav, 1);
                if (len != 8) { ok = 0; break; }
                FP_COUNT(o[1] | 6);
                u64 mode = o[0];
                __unsafe_unretained id<MTLComputePipelineState> cp = clear_uav_pipeline(mode);
                if (!cp || !o[1]) break;
                struct clear_uav_args ca = {
                    .v = { (uint32_t)o[5], (uint32_t)(o[5] >> 32), (uint32_t)o[6], (uint32_t)(o[6] >> 32) },
                    .x0 = (uint32_t)o[2],
                    .y0 = (uint32_t)(o[2] >> 32),
                    .w = (uint32_t)o[3],
                    .h = (uint32_t)(o[3] >> 32),
                    .slices = (uint32_t)o[4],
                    .channels = (uint32_t)(o[3] >> 32),
                };
                if (mode == 0) {
                    if (!ca.w) break;
                    COMPUTE
                    if (compute_dirty) [compute memoryBarrierWithScope:MTLBarrierScopeBuffers | MTLBarrierScopeTextures];
                    [compute setComputePipelineState:cp];
                    RESET_COMPUTE_CACHE();
                    [compute setBuffer:OBJ(o[1]) offset:o[2] atIndex:0];
                    [compute setBytes:&ca length:sizeof(ca) atIndex:1];
                    [compute dispatchThreadgroups:MTLSizeMake((ca.w + 63) / 64, 1, 1)
                            threadsPerThreadgroup:MTLSizeMake(64, 1, 1)];
                    // Flush both buffer and texture scopes so typed Buffer<T>/RWBuffer<T>
                    // (MTLTextureTypeTextureBuffer) views do not read stale texture-cache
                    // lines under concurrent compute (`WINMAC_METAL_SERIAL_COMPUTE=0`).
                    [compute memoryBarrierWithScope:MTLBarrierScopeBuffers | MTLBarrierScopeTextures];
                    compute_dirty = 0;
                } else if (mode <= 10) {
                    if (!ca.w || !ca.h) break;
                    u64 z = (mode >= 4) ? (ca.slices ? ca.slices : 1) : 1;
                    COMPUTE
                    if (compute_dirty) [compute memoryBarrierWithScope:MTLBarrierScopeTextures];
                    [compute setComputePipelineState:cp];
                    RESET_COMPUTE_CACHE();
                    [compute setTexture:OBJ(o[1]) atIndex:0];
                    [compute setBytes:&ca length:sizeof(ca) atIndex:0];
                    if (mode <= 3) {
                        [compute dispatchThreadgroups:MTLSizeMake((ca.w + 7) / 8, (ca.h + 7) / 8, 1)
                                threadsPerThreadgroup:MTLSizeMake(8, 8, 1)];
                    } else {
                        [compute dispatchThreadgroups:MTLSizeMake((ca.w + 7) / 8, (ca.h + 7) / 8, z)
                                threadsPerThreadgroup:MTLSizeMake(8, 8, 1)];
                    }
                    compute_dirty = 1;
                }
                break;
            }
            case K_BUILD_BOTTOM: {
                if (len < 6 || len != 6 + o[3] * RT_GEOMETRY_WORDS || !o[0] || !o[3] || !rt_scratch) { ok = 0; break; }
                RT_SCRATCH(o[2])
                GT_ACCEL_KIND((o[1] & 0x100) ? GT_ACCEL + 1 : GT_ACCEL)
                if (gt_cur) gt_cur->calls++;
                if (enc_note) {
                    [enc_note appendFormat:@" [bottom at %llu: %lu bytes, scratch %llu at %llu of %lu, %llu geometries:", at, (unsigned long)((id<MTLAccelerationStructure>)OBJ(o[0])).size, o[2], rt_at, (unsigned long)rt_scratch.length, o[3]];
                    for (u64 gi = 0; gi < o[3]; gi++) { const u64 *g = o + 5 + gi * RT_GEOMETRY_WORDS;
                        [enc_note appendFormat:@" (%llu triangles, vertices format %llu stride %llu, %llu bytes from %llu of %lu%s, indices type %llu, %llu bytes from %llu of %lu%s%s)", g[7], g[3], g[2], g[11], g[1],
                            (unsigned long)(g[0] ? ((id<MTLBuffer>)OBJ(g[0])).length : 0), g[0] == o[4] ? " UNMAPPED" : "", g[6], g[12], g[5],
                            (unsigned long)(g[6] && g[4] ? ((id<MTLBuffer>)OBJ(g[4])).length : 0), g[6] && g[4] == o[4] ? " UNMAPPED" : "", g[9] ? ", a transform" : ""]; }
                    [enc_note appendString:@"]"];
                }
                // Usage bit 8 (RT_REFIT): the structure is refitted where it stands from the same geometries moved.
                if (o[1] & 0x100)
                    // rt_bottom supplies triangle vertices and no per-primitive payload.
                    [accel refitAccelerationStructure:OBJ(o[0]) descriptor:rt_bottom(o + 5, o[3], o[1], o[4])
                        destination:nil scratchBuffer:rt_scratch scratchBufferOffset:rt_at
                        options:MTLAccelerationStructureRefitOptionVertexData];
                else
                    [accel buildAccelerationStructure:OBJ(o[0]) descriptor:rt_bottom(o + 5, o[3], o[1], o[4]) scratchBuffer:rt_scratch scratchBufferOffset:rt_at];
                END_ACCEL_RUN
                break;
            }
            case K_BUILD_TOP: {
                if (len != 9 || !o[0] || !o[3] || !o[5] || !rt_scratch) { ok = 0; break; }
                RT_SCRATCH(o[2])
                GT_ACCEL_KIND(GT_ACCEL + 2)
                if (gt_cur) gt_cur->calls++;
                if (enc_note) [enc_note appendFormat:@" [top at %llu: %lu bytes, scratch %llu at %llu of %lu, at most %llu instances, records from %llu of %lu]", at, (unsigned long)((id<MTLAccelerationStructure>)OBJ(o[0])).size, o[2], rt_at, (unsigned long)rt_scratch.length, o[7], o[4], (unsigned long)((id<MTLBuffer>)OBJ(o[3])).length];
                if (o[1] & 0x100) // RT_REFIT: as many entries as it was built with, read again; the tree keeps its shape
                    [accel refitAccelerationStructure:OBJ(o[0]) descriptor:rt_top(o[3], o[4], o[5], o[6], o[7], o[1] & 0xff) destination:nil scratchBuffer:rt_scratch scratchBufferOffset:rt_at];
                else
                    [accel buildAccelerationStructure:OBJ(o[0]) descriptor:rt_top(o[3], o[4], o[5], o[6], o[7], o[1]) scratchBuffer:rt_scratch scratchBufferOffset:rt_at];
                END_ACCEL_RUN
                break;
            }
            case K_RT_VIEW: {
                if (len != 8 || !o[0]) { ok = 0; break; }
                id<MTLComputePipelineState> vp = rt_view_pipeline();
                uint32_t vw = (uint32_t)o[3], vh = (uint32_t)(o[3] >> 32);
                id<MTLTexture> vt = vp && vw && vh && vw <= 2048 && vh <= 2048 ? rt_view_texture(vw, vh, &cb_retain) : nil;
                if (!vt) break;
                struct rt_view_args va = { as_float(o[4]), as_float(o[4] >> 32), as_float(o[5]), as_float(o[5] >> 32),
                                           as_float(o[6]), as_float(o[6] >> 32), vw, vh };
                GT_OWN(GT_VIEW)
                COMPUTE
                GT_OWNED(GT_VIEW)
                if (compute_dirty) [compute memoryBarrierWithScope:MTLBarrierScopeBuffers | MTLBarrierScopeTextures];
                [compute setComputePipelineState:vp];
                RESET_COMPUTE_CACHE();
                [compute setTexture:vt atIndex:0];
                [compute setAccelerationStructure:OBJ(o[0]) atBufferIndex:0];
                [compute setBytes:&va length:sizeof va atIndex:1];
                [compute setBuffer:o[1] ? OBJ(o[1]) : rt_view_counts offset:o[1] ? o[2] : 0 atIndex:2];
                [compute dispatchThreadgroups:MTLSizeMake((vw + 7) / 8, (vh + 7) / 8, 1) threadsPerThreadgroup:MTLSizeMake(8, 8, 1)];
                [compute memoryBarrierWithScope:MTLBarrierScopeBuffers | MTLBarrierScopeTextures];
                compute_dirty = 0;
                break;
            }
            case K_RT_DECODE: {
                if (len != 10 || o[0] > 4 || !o[1] || !o[3]) { ok = 0; break; }
                id<MTLComputePipelineState> dp = rt_decode_pipeline(o[0]);
                __unsafe_unretained id<MTLBuffer> dsrc = OBJ(o[1]), dout = OBJ(o[3]);
                // A pair of 16-bit triangles is 12 bytes of output, as is one vertex or one 32-bit triangle.
                u64 dthreads = (o[0] == 0 || o[0] == 2) ? (o[5] + 1) / 2 : o[5];
                if (!dp || !dthreads) break;
                id<MTLBuffer> rdiag = rt_diag_buffer();
                if (!rdiag) { ok = 0; break; }
                // The source is bound on 16 bytes and the rest is the kernel's bias.
                u64 dat = o[2] & ~15ull;
                if (o[2] >= dsrc.length || o[4] % 4 || o[4] + 12 * dthreads > dout.length || o[5] > 0xffffffffull) { ok = 0; break; }
                // A source that is no longer mapped is read as zeros: indices 0 0 0, positions at one point.
                u64 dlimit = (o[8] && o[1] == o[8]) ? 0 : (dsrc.length - dat) / 4;
                if (!dlimit) { u64 k = atomic_fetch_add(&rt_emptied, 1);
                    if (k < 20 || k % 1000 == 0) fprintf(stderr, "winmac_metal: a decode pass's title memory is no longer mapped: decoded as zeros (%llu so far)\n", k + 1); }
                struct rt_decode_args da = { (uint32_t)o[5], (uint32_t)o[6], (uint32_t)(o[2] & 15),
                                             (uint32_t)(dlimit > 0x3fffffffull ? 0x3fffffffull : dlimit), (uint32_t)o[7] };
                // WINMAC_METAL_ERROR_ENCODERS: a call's decode passes get an encoder of their own, noted.
                if (enc_notes && compute && !enc_is_decode) { END_COMPUTE }
                GT_OWN(GT_DECODE + o[0])
                COMPUTE
                GT_OWNED(GT_DECODE + o[0])
                static const char *const dnames[5] = { "indices", "positions", "plain16", "plain32", "float3" };
                if (enc_notes && !enc_is_decode) { ENC_NOTED(compute, 'D') enc_is_decode = 1; }
                if (enc_note && enc_is_decode) [enc_note appendFormat:@" [%s at %llu: %llu from %llu (bound at %llu, %llu words) of %lu%s, to %llu of %lu, argument %llu, most %llu]", dnames[o[0]], at, o[5], o[2], dat, dlimit, (unsigned long)dsrc.length, dlimit ? "" : " UNMAPPED", o[4], (unsigned long)dout.length, o[6], o[7]];
                int independent = rt_overlap && rt_independent(&rt_run, GT_DECODE + o[0], o[3],
                    o[4], o[4] + 12 * dthreads, o[1] == o[3]);
                if (!independent) {
                    if (compute_dirty) [compute memoryBarrierWithScope:MTLBarrierScopeBuffers | MTLBarrierScopeTextures];
                    [compute setComputePipelineState:dp];
                    RESET_COMPUTE_CACHE();
                }
                [compute setBuffer:dsrc offset:dat atIndex:0];
                [compute setBuffer:dout offset:o[4] atIndex:1];
                [compute setBytes:&da length:sizeof da atIndex:2];
                [compute setBuffer:rdiag offset:0 atIndex:3];
                [compute dispatchThreadgroups:MTLSizeMake((dthreads + 63) / 64, 1, 1) threadsPerThreadgroup:MTLSizeMake(64, 1, 1)];
                // The builds that follow read what this wrote: they are in an encoder of their own, which waits
                // for this one's fence (ACCEL ends it). Another decode pass writes elsewhere and needs no barrier.
                compute_dirty = 1;
                break;
            }
            case K_RT_COPY: {
                if (len != 4 || !o[0] || !o[1] || o[0] == o[1]) { ok = 0; break; }
                ACCEL
                if (o[2]) [accel copyAndCompactAccelerationStructure:OBJ(o[1]) toAccelerationStructure:OBJ(o[0])];
                else [accel copyAccelerationStructure:OBJ(o[1]) toAccelerationStructure:OBJ(o[0])];
                END_ACCEL_RUN
                break;
            }
            case K_DRAIN: {
                // An indirect dispatch whose group count GPU passes just before it fill
                // in ran with a stale count in the same command buffer; what was encoded is committed here first.
                if (len != 2) { ok = 0; break; }
                id<MTLCommandBuffer> drain_prev = commands;
                FLUSH_PRE_MFX();
                if (o[0] && drain_prev != commands) [drain_prev waitUntilCompleted];
                break;
            }
            case K_RT_SIZE: {
                if (len != 4 || !o[0] || !o[1] || o[2] % 4 || o[2] + 4 > ((id<MTLBuffer>)OBJ(o[1])).length) { ok = 0; break; }
                ACCEL
                [accel writeCompactedAccelerationStructureSize:OBJ(o[0]) toBuffer:OBJ(o[1]) offset:o[2] sizeDataType:MTLDataTypeUInt];
                END_ACCEL_RUN
                break;
            }
            case K_RT_POSITIONS: {
                if (len != 7 + RT_GEOMETRY_WORDS || !o[0]) { ok = 0; break; }
                const u64 *g = o + 6;
                id<MTLComputePipelineState> pp = rt_positions_pipeline();
                u64 ptriangles = g[7];
                if (!pp || !ptriangles || !g[0] || !o[4]) break;
                __unsafe_unretained id<MTLBuffer> pvb = OBJ(g[0]), pib = (g[6] && g[4]) ? OBJ(g[4]) : nil, ppool = OBJ(o[0]);
                if (o[1] % 16 || o[2] % 4 || o[1] + o[2] + 36 * (o[3] + ptriangles) > ppool.length || g[1] >= pvb.length || (pib && g[5] >= pib.length)) { ok = 0; break; }
                // Title memory that is no longer mapped is read as zeros, as a decode pass reads it.
                int pgone = o[5] && (g[0] == o[5] || (pib && g[4] == o[5]));
                u64 pvat = g[1] & ~15ull, piat = g[5] & ~15ull;
                u64 pvlimit = pgone ? 0 : (pvb.length - pvat) / 4, pilimit = (pgone || !pib) ? 0 : (pib.length - piat) / 4;
                struct rt_positions_args pa = { (uint32_t)ptriangles, (uint32_t)o[3], (uint32_t)o[2], (uint32_t)g[3], (uint32_t)g[2], (uint32_t)o[4],
                    (uint32_t)(g[1] & 15), (uint32_t)(pvlimit > 0x3fffffffull ? 0x3fffffffull : pvlimit), g[6] == 0 ? 0u : (g[6] == 2 ? 4u : 2u),
                    (uint32_t)(g[5] & 15), (uint32_t)(pilimit > 0x3fffffffull ? 0x3fffffffull : pilimit), g[9] != 0 };
                GT_OWN(GT_POSITIONS)
                COMPUTE
                GT_OWNED(GT_POSITIONS)
                int independent = rt_overlap && rt_independent(&rt_run, GT_POSITIONS, o[0],
                    o[1] + o[2] + 36 * o[3], o[1] + o[2] + 36 * (o[3] + ptriangles),
                    g[0] == o[0] || g[4] == o[0] || g[9] == o[0]);
                if (!independent) {
                    if (compute_dirty) [compute memoryBarrierWithScope:MTLBarrierScopeBuffers | MTLBarrierScopeTextures];
                    [compute setComputePipelineState:pp];
                    RESET_COMPUTE_CACHE();
                }
                id<MTLBuffer> rdiag = rt_diag_buffer();
                if (!rdiag) { ok = 0; break; }
                [compute setBuffer:pvb offset:pvat atIndex:0];
                [compute setBuffer:pib ? pib : pvb offset:pib ? piat : pvat atIndex:1];
                [compute setBuffer:g[9] ? OBJ(g[9]) : pvb offset:g[9] ? g[10] : pvat atIndex:2];
                [compute setBuffer:ppool offset:o[1] atIndex:3];
                [compute setBytes:&pa length:sizeof pa atIndex:4];
                [compute setBuffer:rdiag offset:0 atIndex:5];
                [compute dispatchThreadgroups:MTLSizeMake((ptriangles + 63) / 64, 1, 1) threadsPerThreadgroup:MTLSizeMake(64, 1, 1)];
                compute_dirty = 1;
                break;
            }
            case K_EXPAND_RECTS_INDIRECT: {
                if (len < 9 || !render) { ok = 0; break; }
                if (rect_scratch && rect_offs && rect_seen < rect_expands) {
                    u64 slot = o[0] & 0xffffffffu;
                    if (reuse_args && slot < 25) vertex_slots[slot] = NULL;
                    u64 roff = rect_offs[rect_seen++];
                    [render setVertexBuffer:rect_scratch offset:roff atIndex:6 + slot];
#if defined(__aarch64__)
                    if (slot < 25) cur_vb[slot] = (struct saved_vb){ rect_scratch, roff, 0, 1, 0 };
#endif
                    rect_expanded_next = 1;
                }
                break;
            }
            default:
                ok = 0;
            }
            if (!ok) break;
            at += len;
        }
        END_COMPUTE
        END_BLIT
        END_RENDER
        END_ACCEL
        free(clamped_at);
        free(rect_offs);
#undef GT_OWN
#undef GT_OWNED
#undef ENC_LABEL
#undef ENC_NOTED
#undef END_ACCEL_RUN
#undef RT_SCRATCH
#undef ACCEL
#undef END_ACCEL
#undef RESET_COMPUTE_CACHE
#undef RESET_RENDER_CACHE
#undef END_COMPUTE
#undef END_BLIT
#undef END_RENDER
#undef COMPUTE
#undef BLIT
#undef FLUSH_PRE_MFX
        if (!ok) {
            fg_composite_target = nil;
            a->bad = at;
            if (rt_scratch_serial_slot) *rt_scratch_serial_slot = 0;
            pthread_mutex_unlock(&submit_lock);
            return 0;
        }
        os_unfair_lock_lock(&residency_lock);
        drain_pending_residency();
        if (residency_dirty) {
            u64 rc0 = ct_on() ? now_ns() : 0;
            u64 began = commit_begin();
            pace_residency(residency);
            if (keep_ms() || detach_on()) keep_resident();
            residency_dirty = 0;
            if (rc0) { atomic_fetch_add(&rs_ns[2], now_ns() - rc0); atomic_fetch_add(&rs_n[2], 1); }
            commit_took(began, "submit");
        }
        os_unfair_lock_unlock(&residency_lock);
        u64 serial = ++last_serial;
        if (scratch_slot >= 0) scratch_serial[scratch_slot] = serial;
        if (tlab_slot >= 0) tlab_serial[tlab_slot] = serial;
        if (rt_scratch_serial_slot) *rt_scratch_serial_slot = serial;
        [commands encodeSignalEvent:event value:serial];
        struct gt_rec *gt_copy = NULL;
        if (gt_sb && gt_n) { gt_copy = malloc(gt_n * sizeof *gt_copy); memcpy(gt_copy, gt_rec, gt_n * sizeof *gt_copy); }
        int gt_count = gt_n;
        double tl_commit = tl_on() ? tl_now() : 0;
        unsigned tl_nec = 0, tl_nd = 0, tl_ner = 0, tl_ndraw = 0;
        for (int q = 0; tl_commit > 0 && gt_copy && q < gt_count; q++) {
            if (gt_copy[q].kind == 0) { tl_nec++; tl_nd += gt_copy[q].calls; }
            else if (gt_copy[q].kind == 1) { tl_ner++; tl_ndraw += gt_copy[q].calls; }
        }
        static int cb_log = -1;
        if (cb_log < 0) cb_log = commit_lines_on() && getenv("WINMAC_METAL_COMMIT_LOG") != NULL;
        double cb_log_at = cb_log ? tl_now() : 0;
        NSMutableArray<id<MTLAllocation>> *sub_defer_unres = defer_unresident_take();
        [commands addCompletedHandler:^(id<MTLCommandBuffer> done) {
            defer_unresident_drain(sub_defer_unres);
            atomic_fetch_sub(&cb_inflight, 1); atomic_store(&cb_last_done_ns, now_ns());
            // WINMAC_METAL_COMMIT_LOG=1: each submission's times (handed over, kernel start and end, GPU start and end,
            // this handler), in ms of the clock the commits' lines end with.
            if (cb_log_at > 0)
                fprintf(stderr, "winmac_metal: cb %llu %.2f %.2f %.2f %.2f %.2f %.2f\n", serial, cb_log_at * 1e3, done.kernelStartTime * 1e3,
                        done.kernelEndTime * 1e3, done.GPUStartTime * 1e3, done.GPUEndTime * 1e3, tl_now() * 1e3);
            // Keep pooled scratch and TLAB buffers alive until the GPU finishes.
            (void)scratch;
            (void)tlab;
            (void)rt_scratch;
            (void)cb_retain;
            if (gt_copy) {
                if (done.status == MTLCommandBufferStatusCompleted) gt_account(gt_sb, gt_copy, gt_count);
                free(gt_copy);
            }
            if (done.status == MTLCommandBufferStatusError && error_word) {
                atomic_fetch_add(error_word, 1);
                report_error(done, serial, enc_notes);
            }
            if (gpu_word && done.status == MTLCommandBufferStatusCompleted
                && done.GPUEndTime > done.GPUStartTime && (done.GPUEndTime - done.GPUStartTime) < 60.0)
                atomic_fetch_add(gpu_word, (u64)((done.GPUEndTime - done.GPUStartTime) * 1e9));
            if (tl_commit > 0 && done.GPUEndTime > done.GPUStartTime) {
                double hdl = tl_now();
                os_unfair_lock_lock(&tl_lock);
                tl_ring[tl_head++ % 64] = (struct tl_ev){ serial, tl_commit, done.GPUStartTime, done.GPUEndTime, hdl, tl_nec, tl_nd, tl_ner, tl_ndraw };
                if (tl_slow && tl_head >= 40 && hdl - tl_slow_at > 0.12) { fprintf(stderr, "winmac_metal: timeline SLOW FRAME (a present more than 45 ms after the one before)\n"); tl_dump(); tl_slow = 0; tl_last_dump = hdl; }
                else if (hdl - tl_last_dump > 60.0) { if (tl_last_dump > 0 && tl_head >= 40) tl_dump(); tl_last_dump = hdl; }
                os_unfair_lock_unlock(&tl_lock);
            }
            if (!completion_word) return;
            u64 seen = atomic_load(completion_word);
            while (seen < serial && !atomic_compare_exchange_weak(completion_word, &seen, serial)) {}
        }];
        atomic_fetch_add(&cb_inflight, 1); atomic_store(&cb_last_commit_ns, now_ns());
        commit_timed(commands);
        pthread_mutex_unlock(&submit_lock);
        a->serial = serial;
        a->ok = 1;
    }
    return 0;
}

// 8: waits until the GPU has finished serial `serial` or `timeout_ms` passed;
// `done` is the last serial finished.
static NTSTATUS wait_serial(void *p)
{
    struct wait_args *a = p;
    if (mtl4_cmd_active()) return wait_mtl4(a);
    @autoreleasepool {
        u64 t0 = now_ns();
        [event waitUntilSignaledValue:a->serial timeoutMS:a->timeout_ms];
        // The event is signalled when the GPU finishes the command buffer; the completion word the caller
        // checks is set by the buffer's completed handler, a little later. Returning before it is set made
        // the completion thread loop at full speed (millions of calls a second, one core busy), so wait for
        // the word, sleeping in between, within the same timeout.
        static int early = -1;
        if (early < 0) { const char *e = getenv("WINMAC_METAL_COMPLETION_EARLY"); early = !(e && strcmp(e, "0") == 0); }
        if (completion_word && early && event.signaledValue >= a->serial) {
            // The event is the last thing in the buffer, signalled once its commands have run: the work up to
            // the signalled serial is done, so the word can move now instead of when the completed handler
            // gets to run (it sets it too, never lower). Saves the handler's delay on every fence the title waits for.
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

// Private texture heap pools: separate long-lived render/depth targets (64 MiB
// heaps) from streamed CPU-fed textures (32 MiB heaps) so transient loading
// textures never pin render-target heaps and empty heaps reclaim cleanly.
#include "tex-census.h"
// Smaller texture heaps fragment less: a heap goes back to the system once its
// last texture dies, so 16 MiB heaps empty out far more often than 64 MiB ones.
// WINMAC_METAL_TEX_HEAP_MB overrides (default 16).
static NSUInteger tex_heap_bytes(void)
{
    static NSUInteger v;
    if (!v) { const char *e = getenv("WINMAC_METAL_TEX_HEAP_MB"); int mb = e ? atoi(e) : 16; v = (NSUInteger)(mb < 4 ? 4 : mb > 64 ? 64 : mb) << 20; }
    return v;
}
static const NSUInteger RT_HEAP_BYTES = 64ull << 20;
static const NSUInteger TEX_HEAP_MAX_ALLOC = 64ull << 20;

#include "heap-prune.h"

// WINMAC_METAL_TEX_HEAP_CACHE (default off; "1" enables): 512-slot 2-way cache
// of per-heap `maxAvailableSizeWithAlignment:` upper bounds, invalidated by
// `tex_heap_free_gen` when any heap-backed texture is released or pruned, plus
// unlocked new-heap creation.
static int tex_heap_cache_on(void)
{
    static int v = -1;
    if (v < 0) {
        const char *e = getenv("WINMAC_METAL_TEX_HEAP_CACHE");
        v = (e && strcmp(e, "1") == 0) ? 1 : 0;
    }
    return v;
}

#define TEX_HINT_SLOTS 512u
struct tex_heap_hint {
    uintptr_t heap_ptr;
    NSUInteger align;
    u64 free_gen;
    NSUInteger max_avail;
};
static struct tex_heap_hint tex_hints[TEX_HINT_SLOTS];

static inline NSUInteger tex_hint_idx(uintptr_t heap_ptr, NSUInteger align)
{
    return ((NSUInteger)(heap_ptr >> 6) ^ (NSUInteger)(heap_ptr >> 15) ^ (align * 2654435761u)) & (TEX_HINT_SLOTS - 1u);
}

static inline int tex_hint_skip_locked(uintptr_t heap_ptr, NSUInteger align, u64 cur_gen, NSUInteger need_size)
{
    NSUInteger idx = tex_hint_idx(heap_ptr, align);
    for (NSUInteger w = 0; w < 2; w++) {
        struct tex_heap_hint *e = &tex_hints[idx ^ w];
        if (e->heap_ptr == heap_ptr && e->align == align && e->free_gen == cur_gen) {
            return e->max_avail < need_size;
        }
    }
    return 0;
}

static inline void tex_hint_record_locked(uintptr_t heap_ptr, NSUInteger align, u64 cur_gen, NSUInteger avail)
{
    NSUInteger idx = tex_hint_idx(heap_ptr, align);
    struct tex_heap_hint *a = &tex_hints[idx];
    struct tex_heap_hint *b = &tex_hints[idx ^ 1u];
    struct tex_heap_hint *dst;
    if (a->heap_ptr == heap_ptr && a->align == align) {
        dst = a;
    } else if (b->heap_ptr == heap_ptr && b->align == align) {
        dst = b;
    } else if (a->free_gen != cur_gen) {
        dst = a;
    } else if (b->free_gen != cur_gen) {
        dst = b;
    } else {
        dst = a;
    }
    dst->heap_ptr = heap_ptr;
    dst->align = align;
    dst->free_gen = cur_gen;
    dst->max_avail = avail;
}

static inline void tex_hint_invalidate_locked(uintptr_t heap_ptr, NSUInteger align)
{
    NSUInteger idx = tex_hint_idx(heap_ptr, align);
    for (NSUInteger w = 0; w < 2; w++) {
        struct tex_heap_hint *e = &tex_hints[idx ^ w];
        if (e->heap_ptr == heap_ptr && e->align == align) {
            e->free_gen = 0;
        }
    }
}

static id<MTLTexture> alloc_private_texture(MTLTextureDescriptor *d)
{
    MTLSizeAndAlign sa = [device heapTextureSizeAndAlignWithDescriptor:d];
    if (sa.size == 0 || sa.size > TEX_HEAP_MAX_ALLOC) return nil;
    int is_rt = (d.usage & MTLTextureUsageRenderTarget) != 0;
    int use_cache = tex_heap_cache_on();
    os_unfair_lock_lock(&tex_heap_lock);
    if (!tex_heaps) tex_heaps = [NSMutableArray new];
    if (!rt_heaps) rt_heaps = [NSMutableArray new];
    NSMutableArray<id<MTLHeap>> *pool = is_rt ? rt_heaps : tex_heaps;
    NSUInteger heap_bytes = is_rt ? RT_HEAP_BYTES : tex_heap_bytes();
    id<MTLTexture> t = nil;
    NSUInteger count = pool.count;
    u64 cur_gen = use_cache ? atomic_load_explicit(&tex_heap_free_gen, memory_order_acquire) : 0;
    // First-fit from oldest heap so long-lived textures pack into early heaps
    // and newer heaps empty out cleanly after loading bursts.
    for (NSUInteger k = 0; k < count; k++) {
        id<MTLHeap> h = pool[k];
        uintptr_t hp = (uintptr_t)(__bridge void *)h;
        if (use_cache && tex_hint_skip_locked(hp, sa.align, cur_gen, sa.size)) {
            continue;
        }
        NSUInteger avail = [h maxAvailableSizeWithAlignment:sa.align];
        if (avail >= sa.size) {
            t = [h newTextureWithDescriptor:d];
            if (t) {
                if (use_cache) tex_hint_invalidate_locked(hp, sa.align);
                break;
            }
            if (use_cache) tex_hint_record_locked(hp, sa.align, cur_gen, sa.size - 1);
        } else if (use_cache) {
            tex_hint_record_locked(hp, sa.align, cur_gen, avail);
        }
    }
    if (t) {
        os_unfair_lock_unlock(&tex_heap_lock);
        return t;
    }
    { NSUInteger kp[3]; keep_heaps(kp); prune_heap_pool_locked(pool, is_rt ? kp[1] : kp[0]); }
    NSUInteger new_size = sa.size > heap_bytes ? sa.size : heap_bytes;
    if (!use_cache) {
        MTLHeapDescriptor *hd = [MTLHeapDescriptor new];
        hd.type = MTLHeapTypeAutomatic;
        hd.storageMode = MTLStorageModePrivate;
        hd.cpuCacheMode = MTLCPUCacheModeDefaultCache;
        hd.hazardTrackingMode = MTLHazardTrackingModeUntracked;
        hd.size = new_size;
        id<MTLHeap> h = [device newHeapWithDescriptor:hd];
        if (h) {
            make_resident(h);
            [pool addObject:h];
            t = [h newTextureWithDescriptor:d];
        }
        os_unfair_lock_unlock(&tex_heap_lock);
        return t;
    }
    os_unfair_lock_unlock(&tex_heap_lock);

    // Allocate the new Metal heap and make it resident outside `tex_heap_lock`
    // so concurrent texture allocations on other threads do not stall.
    MTLHeapDescriptor *hd = [MTLHeapDescriptor new];
    hd.type = MTLHeapTypeAutomatic;
    hd.storageMode = MTLStorageModePrivate;
    hd.cpuCacheMode = MTLCPUCacheModeDefaultCache;
    hd.hazardTrackingMode = MTLHazardTrackingModeUntracked;
    hd.size = new_size;
    id<MTLHeap> h = [device newHeapWithDescriptor:hd];
    if (h) {
        make_resident(h);
        t = [h newTextureWithDescriptor:d];
        os_unfair_lock_lock(&tex_heap_lock);
        [pool addObject:h];
        os_unfair_lock_unlock(&tex_heap_lock);
    }
    return t;
}

// 20: the device's memory, asked once a frame by the governor (WINMAC_METAL_GOVERNOR=1, winmac-gpu
// metal/governor.rs): what is allocated now and the working set macOS recommends. `target` (in) is what the caller
// aims to stay under, 0 for none: above it the empty heaps of every pool are given back here and at every release.
// With `detail` set the pools' sizes and what is used of them are counted too (a walk of every heap: the caller
// asks for it once a minute), and `resident` is the residency set's allocated size: what of `allocated` is outside it
// (wrapped title memory nothing has used yet, and what the set leaves out) is said in the governor's line and still
// counted as use. `pruned` is the bytes of empty heaps given back since the start.
struct memory_args { u64 target, detail, allocated, working_set, pruned, tex, tex_used, rt, rt_used, buf, buf_used, resident; };
static void pool_bytes_locked(NSMutableArray<id<MTLHeap>> *pool, u64 *size, u64 *used)
{
    u64 t = 0, u = 0;
    for (id<MTLHeap> h in pool) { t += h.size; u += h.usedSize; }
    *size = t;
    *used = u;
}
static NTSTATUS memory(void *p)
{
    struct memory_args *a = p;
    @autoreleasepool {
        if (!device) return 0;
        atomic_store(&governor_target, a->target);
        a->allocated = device.currentAllocatedSize;
        a->working_set = device.recommendedMaxWorkingSetSize;
        if (a->target && a->allocated > a->target) prune_empty_tex_heaps();
        a->pruned = atomic_load(&pruned_bytes);
        if (a->detail) {
            os_unfair_lock_lock(&tex_heap_lock);
            pool_bytes_locked(tex_heaps, &a->tex, &a->tex_used);
            pool_bytes_locked(rt_heaps, &a->rt, &a->rt_used);
            os_unfair_lock_unlock(&tex_heap_lock);
            os_unfair_lock_lock(&buf_heap_lock);
            pool_bytes_locked(buf_heaps, &a->buf, &a->buf_used);
            os_unfair_lock_unlock(&buf_heap_lock);
            os_unfair_lock_lock(&residency_lock);
            a->resident = residency.allocatedSize;
            os_unfair_lock_unlock(&residency_lock);
        }
    }
    return 0;
}

// 21: the title's alias pool as a placement heap (WINMAC_METAL_ALIAS_SHARE=1, winmac-gpu metal/poolheap.rs). By `op`:
// 0: the size and alignment a private texture of the description takes in a heap (`size`, `align` out; size 0: not
//    one a heap can hold);
// 1: a private placement heap of `size` bytes, made resident (`handle` out), given back when its handle and the
//    handles of every texture in it are released;
// 2: a texture of the description placed in `heap` at `offset` (`handle`, `resource_id` out). Metal has two textures
//    whose ranges overlap share that memory ("implicitly aliased"): what one holds is undefined once the other is
//    written. The caller keeps the offset on `align` and the range inside the heap.
static int format_supports_shader_atomic(MTLPixelFormat fmt)
{
    switch (fmt) {
    case MTLPixelFormatR32Uint:
    case MTLPixelFormatR32Sint:
        return 1;
    case MTLPixelFormatRG32Uint:
    case MTLPixelFormatRG32Sint:
        return winmac_family(device) >= 1009;
    default:
        return 0;
    }
}

static MTLTextureUsage sanitize_texture_usage(MTLTextureUsage u, MTLPixelFormat fmt, NSUInteger samples)
{
    const MTLTextureUsage kAtomic = (MTLTextureUsage)0x20;
    if (u & kAtomic) {
        int ok_atomic = 0;
        if (@available(macOS 14.0, *)) {
            ok_atomic = samples == 1 && format_supports_shader_atomic(fmt);
        }
        if (!ok_atomic) u &= ~kAtomic;
    }
    return u;
}

struct placed_args { u64 op, heap, offset, size, align, type, format, width, height, depth, layers, levels, samples, usage, ok, handle, resource_id; };
static NTSTATUS placed(void *p)
{
    struct placed_args *a = p;
    @autoreleasepool {
        if (!device) return 0;
        if (a->op == 1) {
            MTLHeapDescriptor *hd = [MTLHeapDescriptor new];
            hd.type = MTLHeapTypePlacement;
            hd.storageMode = MTLStorageModePrivate;
            hd.cpuCacheMode = MTLCPUCacheModeDefaultCache;
            hd.hazardTrackingMode = MTLHazardTrackingModeUntracked;
            hd.size = a->size;
            id<MTLHeap> h = [device newHeapWithDescriptor:hd];
            if (!h) return 0;
            h.label = @"alias pool";
            atomic_fetch_add(&placed_heaps, 1);
            atomic_fetch_add(&placed_heap_bytes, (long long)h.size);
            make_resident(h);
            a->size = h.size;
            a->handle = hand_out(h);
            a->ok = 1;
            return 0;
        }
        MTLTextureDescriptor *d = [MTLTextureDescriptor new];
        d.textureType = (MTLTextureType)a->type;
        d.pixelFormat = (MTLPixelFormat)a->format;
        d.width = a->width;
        d.height = a->height;
        d.depth = a->depth ? a->depth : 1;
        d.arrayLength = a->layers ? a->layers : 1;
        d.mipmapLevelCount = a->levels ? a->levels : 1;
        d.sampleCount = a->samples ? a->samples : 1;
        d.usage = sanitize_texture_usage((MTLTextureUsage)a->usage, d.pixelFormat, d.sampleCount);
        d.storageMode = MTLStorageModePrivate;
        d.cpuCacheMode = MTLCPUCacheModeDefaultCache;
        d.hazardTrackingMode = MTLHazardTrackingModeUntracked;
        MTLSizeAndAlign sa = [device heapTextureSizeAndAlignWithDescriptor:d];
        a->size = sa.size;
        a->align = sa.align;
        if (a->op == 0) { a->ok = sa.size != 0; return 0; }
        if (a->op != 2 || !a->heap || sa.size == 0 || sa.align == 0) return 0;
        id<MTLHeap> h = OBJ(a->heap);
        if (h.type != MTLHeapTypePlacement || a->offset % sa.align || a->offset + sa.size > h.size) return 0;
        id<MTLTexture> t = [h newTextureWithDescriptor:d offset:a->offset];
        if (!t) return 0;
        a->resource_id = t.gpuResourceID._impl;
        a->handle = hand_out(t);
        a->ok = 1;
    }
    return 0;
}

// 9: a texture, made resident. `usage` and `storage` are MTLTextureUsage and
// MTLStorageMode values; `resource_id` is its gpuResourceID for heap entries.
struct texture_args { u64 type, format, width, height, depth, layers, levels, samples, usage, storage, ok, handle, resource_id; };

static NTSTATUS make_texture(void *p)
{
    struct texture_args *a = p;
    @autoreleasepool {
        MTLTextureDescriptor *d = [MTLTextureDescriptor new];
        d.textureType = (MTLTextureType)a->type;
        d.pixelFormat = (MTLPixelFormat)a->format;
        d.width = a->width;
        d.height = a->height;
        d.depth = a->depth ? a->depth : 1;
        d.arrayLength = a->layers ? a->layers : 1;
        d.mipmapLevelCount = a->levels ? a->levels : 1;
        d.sampleCount = a->samples ? a->samples : 1;
        const MTLTextureUsage kAtomic = (MTLTextureUsage)0x20;
        d.usage = sanitize_texture_usage((MTLTextureUsage)a->usage, d.pixelFormat, d.sampleCount);
        d.storageMode = (MTLStorageMode)a->storage;
        d.cpuCacheMode = MTLCPUCacheModeDefaultCache;
        d.hazardTrackingMode = MTLHazardTrackingModeUntracked;
        id<MTLTexture> t = nil;
        int pooled = 0;
        if (a->storage == MTLStorageModePrivate) {
            t = alloc_private_texture(d);
            pooled = (t != nil);
        }
        if (!t) t = [device newTextureWithDescriptor:d];
        if (!t && (d.usage & kAtomic)) {
            static _Atomic uint32_t atomic_fb_warn = 0;
            if (atomic_fetch_add(&atomic_fb_warn, 1) < 8) {
                fprintf(stderr, "winmac_metal: make_texture rejected ShaderAtomic fmt=%lu type=%lu %lux%lu; retrying without\n",
                        (unsigned long)d.pixelFormat, (unsigned long)d.textureType,
                        (unsigned long)d.width, (unsigned long)d.height);
            }
            d.usage &= ~kAtomic;
            if (a->storage == MTLStorageModePrivate) {
                t = alloc_private_texture(d);
                pooled = (t != nil);
            }
            if (!t) t = [device newTextureWithDescriptor:d];
        }
        if (!t) return 0;
        if (!pooled) { make_resident(t); atomic_fetch_add(&mem_tex, (long long)t.allocatedSize); }
        tex_census_note(t, pooled);
        a->resource_id = t.gpuResourceID._impl;
        a->handle = hand_out(t);
        a->ok = 1;
    }
    return 0;
}

// 10: a sampler that heaps can hold. Filters, address modes and the compare
// function are MTLSampler* values; LOD clamps are float bits.
struct sampler_args { u64 min, mag, mip, u, v, w, compare, reduction, anisotropy, lod_min, lod_max, lod_bias, border, normalized, ok, handle, resource_id; };
static NTSTATUS make_sampler(void *p)
{
    struct sampler_args *a = p;
    @autoreleasepool {
        MTLSamplerDescriptor *d = [MTLSamplerDescriptor new];
        d.minFilter = (MTLSamplerMinMagFilter)a->min;
        d.magFilter = (MTLSamplerMinMagFilter)a->mag;
        d.mipFilter = (MTLSamplerMipFilter)a->mip;
        d.sAddressMode = (MTLSamplerAddressMode)a->u;
        d.tAddressMode = (MTLSamplerAddressMode)a->v;
        d.rAddressMode = (MTLSamplerAddressMode)a->w;
        d.compareFunction = (MTLCompareFunction)a->compare;
        if (a->reduction) {
            if (@available(macOS 26.0, *)) {
                d.reductionMode = (MTLSamplerReductionMode)a->reduction;
            }
        }
        d.maxAnisotropy = a->anisotropy ? a->anisotropy : 1;
        float lod_min, lod_max;
        uint32_t bits = (uint32_t)a->lod_min;
        memcpy(&lod_min, &bits, 4);
        bits = (uint32_t)a->lod_max;
        memcpy(&lod_max, &bits, 4);
        if (!(lod_min >= 0.0f)) lod_min = 0.0f;
        if (!(lod_max >= lod_min)) lod_max = lod_min;
        d.lodMinClamp = lod_min;
        d.lodMaxClamp = lod_max;
#if WINMAC_HAVE_MTL4
        if (native_lod_bias_on() && a->lod_bias) {
            if (@available(macOS 26.0, *)) {
                float lb = 0.0f;
                uint32_t lb_bits = (uint32_t)a->lod_bias;
                memcpy(&lb, &lb_bits, 4);
                if (isfinite(lb)) {
                    if (lb < -16.0f) lb = -16.0f;
                    else if (lb > 15.999f) lb = 15.999f;
                    d.lodBias = lb;
                }
            }
        }
#endif
        d.borderColor = (MTLSamplerBorderColor)a->border;
        d.normalizedCoordinates = a->normalized != 0;
        d.supportArgumentBuffers = YES;
        id<MTLSamplerState> s = [device newSamplerStateWithDescriptor:d];
        if (!s) return 0;
        a->resource_id = s.gpuResourceID._impl;
        a->handle = hand_out(s);
        a->ok = 1;
    }
    return 0;
}

// 11: copies bytes between PE memory and a region of a shared texture on the
// CPU: `write` 1 uploads from `memory`, 0 reads into it. For tests and shots;
// the GPU must not be using the texture.
struct region_args { u64 texture, write, level, slice, x, y, z, width, height, depth, memory, row_bytes, image_bytes, ok; };
static NTSTATUS texture_region(void *p)
{
    struct region_args *a = p;
    @autoreleasepool {
        id<MTLTexture> t = OBJ(a->texture);
        MTLRegion r = MTLRegionMake3D(a->x, a->y, a->z, a->width, a->height, a->depth ? a->depth : 1);
        if (a->write)
            [t replaceRegion:r mipmapLevel:a->level slice:a->slice withBytes:(const void *)(uintptr_t)a->memory
                 bytesPerRow:a->row_bytes bytesPerImage:a->image_bytes];
        else
            [t getBytes:(void *)(uintptr_t)a->memory bytesPerRow:a->row_bytes bytesPerImage:a->image_bytes
                fromRegion:r mipmapLevel:a->level slice:a->slice];
        a->ok = 1;
    }
    return 0;
}

// 14: a view of a texture in another format, type, range of levels and
// slices, or channel order (`swizzle`: MTLTextureSwizzle red, green, blue,
// alpha in bytes 0-3; 0 keeps the identity).
struct view_args { u64 texture, format, type, level, levels, slice, slices, swizzle, ok, handle, resource_id; };
static NTSTATUS make_view(void *p)
{
    struct view_args *a = p;
    @autoreleasepool {
        id<MTLTexture> t = OBJ(a->texture);
        MTLTextureSwizzleChannels s = MTLTextureSwizzleChannelsDefault;
        if (a->swizzle)
            s = MTLTextureSwizzleChannelsMake(a->swizzle & 0xff, a->swizzle >> 8 & 0xff, a->swizzle >> 16 & 0xff, a->swizzle >> 24 & 0xff);
        id<MTLTexture> v = [t newTextureViewWithPixelFormat:(MTLPixelFormat)a->format textureType:(MTLTextureType)a->type
                                                     levels:NSMakeRange(a->level, a->levels)
                                                     slices:NSMakeRange(a->slice, a->slices)
                                                    swizzle:s];
        if (!v) return 0;
        a->resource_id = v.gpuResourceID._impl;
        a->handle = hand_out(v);
        a->ok = 1;
    }
    return 0;
}

// 15: a typed buffer view: a texture buffer of `width` texels of `format`
// over `buffer` from byte `offset` (16-byte aligned), read and written by
// shaders. The converter takes a typed view's heap entry as {address,
// the texture buffer's resource id, length}; it applies no element offset
// of its own, so the view starts where the title's does.
struct buffer_view_args { u64 buffer, offset, width, format, bytes_per_texel, ok, handle, resource_id; };
static NTSTATUS make_buffer_view(void *p)
{
    struct buffer_view_args *a = p;
    @autoreleasepool {
        id<MTLBuffer> b = OBJ(a->buffer);
        MTLTextureUsage usage = MTLTextureUsageShaderRead | MTLTextureUsageShaderWrite;
        const MTLTextureUsage kAtomic = (MTLTextureUsage)0x20;
        if (@available(macOS 14.0, *)) {
            if (format_supports_shader_atomic((MTLPixelFormat)a->format))
                usage |= kAtomic;
        }
        MTLTextureDescriptor *d = [MTLTextureDescriptor textureBufferDescriptorWithPixelFormat:(MTLPixelFormat)a->format
                                                                                         width:a->width
                                                                               resourceOptions:b.resourceOptions
                                                                                         usage:usage];
        id<MTLTexture> t = [b newTextureWithDescriptor:d offset:a->offset bytesPerRow:a->width * a->bytes_per_texel];
        if (!t && (usage & kAtomic)) {
            d.usage = MTLTextureUsageShaderRead | MTLTextureUsageShaderWrite;
            t = [b newTextureWithDescriptor:d offset:a->offset bytesPerRow:a->width * a->bytes_per_texel];
        }
        if (!t) return 0;
        a->resource_id = t.gpuResourceID._impl;
        a->handle = hand_out(t);
        a->ok = 1;
    }
    return 0;
}

// Shared buffer heap pool for PhysicalHeap sections, staging chunks, and
// shadow slabs <= 32 MiB (64 KiB aligned). Smaller buffer heaps fragment
// less and empty out sooner when pager steps or idle staging chunks are
// released. WINMAC_METAL_BUF_HEAP_MB overrides (default 256, clamped 32..256).
static const NSUInteger BUF_HEAP_MAX_ALLOC = 32ull << 20;
static NSUInteger buf_heap_bytes(void)
{
    static NSUInteger v;
    if (!v) {
        const char *e = getenv("WINMAC_METAL_BUF_HEAP_MB");
        int mb = e ? atoi(e) : 256;
        if (mb <= 0) mb = 256;
        v = (NSUInteger)(mb < 32 ? 32 : mb > 256 ? 256 : mb) << 20;
    }
    return v;
}

// 16: allocates a shared, untracked Metal buffer of `len` bytes (zeroed) for
// backing a physical-page section, made resident (directly or via its heap).
// With `ok` 2 on the way in (WINMAC_METAL_ALIAS_LAZY, as call 4 has it for wraps): a buffer of its own, in no
// heap and not resident, so that a page of it nothing writes does not exist; call 17 makes it resident.
// With ok=3 the GPU writes all consumed bytes before use. Older bridges
// treat this as an ordinary resident buffer and still clear it.
struct new_buffer_args { u64 len, ok, handle, gpu, cpu; };
static NTSTATUS make_buffer(void *p)
{
    struct new_buffer_args *a = p;
    @autoreleasepool {
        if (a->len == 0) return 0;
        int deferred = a->ok == 2;
        int blit_scratch = a->ok == 3;
        a->ok = 0;
        MTLResourceOptions opts = MTLResourceStorageModeShared | MTLResourceHazardTrackingModeUntracked;
        id<MTLBuffer> b = nil;
        int pooled = 0;
        // Suballocate 64 KiB-multiple sections up to 32 MiB from shared heaps
        // (256 MiB default, configurable via WINMAC_METAL_BUF_HEAP_MB); verify
        // 16 KiB page alignment required by mach_vm_remap.
        if (!deferred && a->len <= BUF_HEAP_MAX_ALLOC && (a->len & 0xffffull) == 0) {
            NSUInteger heap_bytes = buf_heap_bytes();
            MTLSizeAndAlign sa = [device heapBufferSizeAndAlignWithLength:a->len options:opts];
            if (sa.size > 0 && sa.size <= heap_bytes) {
                os_unfair_lock_lock(&buf_heap_lock);
                if (!buf_heaps) buf_heaps = [NSMutableArray new];
                NSUInteger count = buf_heaps.count;
                for (NSUInteger k = 0; k < count; k++) {
                    id<MTLHeap> h = buf_heaps[k];
                    if ([h maxAvailableSizeWithAlignment:sa.align] >= sa.size) {
                        id<MTLBuffer> cand = [h newBufferWithLength:a->len options:opts];
                        if (cand && ((uintptr_t)cand.contents & 0x3fffull) == 0) {
                            b = cand;
                            pooled = 1;
                            break;
                        }
                    }
                }
                if (!b) {
                    { NSUInteger kp[3]; keep_heaps(kp); prune_heap_pool_locked(buf_heaps, kp[2]); }
                    MTLHeapDescriptor *hd = [MTLHeapDescriptor new];
                    hd.type = MTLHeapTypeAutomatic;
                    hd.storageMode = MTLStorageModeShared;
                    hd.cpuCacheMode = MTLCPUCacheModeDefaultCache;
                    hd.hazardTrackingMode = MTLHazardTrackingModeUntracked;
                    hd.size = heap_bytes;
                    id<MTLHeap> h = [device newHeapWithDescriptor:hd];
                    if (h) {
                        make_resident(h);
                        [buf_heaps addObject:h];
                        id<MTLBuffer> cand = [h newBufferWithLength:a->len options:opts];
                        if (cand && ((uintptr_t)cand.contents & 0x3fffull) == 0) {
                            b = cand;
                            pooled = 1;
                        }
                    }
                }
                os_unfair_lock_unlock(&buf_heap_lock);
            }
        }
        if (pooled) {
            // Reused heap regions are not guaranteed zeroed by Metal.
            if (!blit_scratch) memset(b.contents, 0, a->len);
        } else {
            b = [device newBufferWithLength:a->len options:opts];
            if (!b) return 0;
            atomic_fetch_add(&mem_buf, (long long)a->len);
            if (!deferred) make_resident(b);
        }
        a->handle = hand_out(b);
        a->gpu = b.gpuAddress;
        a->cpu = (u64)(uintptr_t)b.contents;
        a->ok = 1;
    }
    return 0;
}

// WINMAC_METAL_CPU_TIMES=1: the time every call into this library takes on the calling thread, summed per
// entry and printed every 5 s with the call counts (threads overlap, so the sums can pass the wall time).
// For finding where a frame's CPU time goes when the GPU time does not explain it; off by default.
#define CT_N 19
static const char *const ct_names[CT_N] = { "init", "nop", "layer", "present", "wrap", "release", "pipeline", "submit", "wait", "texture", "sampler",
    "tex_region", "graphics", "depth", "view", "buffer_view", "buffer", "resident", "panel" };
static _Atomic u64 ct_ns[CT_N], ct_calls[CT_N], ct_last;
static void ct_note(int i, u64 ns)
{
    atomic_fetch_add(&ct_ns[i], ns);
    atomic_fetch_add(&ct_calls[i], 1);
    u64 now = now_ns(), last = atomic_load(&ct_last);
    if (!last) { atomic_compare_exchange_strong(&ct_last, &last, now); return; }
    if (now - last < 5000000000ull || !atomic_compare_exchange_strong(&ct_last, &last, now)) return;
    char line[4096]; int n = snprintf(line, sizeof line, "winmac_metal: cpu in calls (5 s):");
    for (int k = 0; k < CT_N; k++) {
        u64 t = atomic_exchange(&ct_ns[k], 0), c = atomic_exchange(&ct_calls[k], 0);
        if (c && k != 8 && n < (int)sizeof line - 60) n += snprintf(line + n, sizeof line - n, " %s %llu ms/%llu", ct_names[k], t / 1000000, c);
        else if (c && k == 8 && n < (int)sizeof line - 60) n += snprintf(line + n, sizeof line - n, " (wait %llu ms/%llu)", t / 1000000, c);
    }
    n += snprintf(line + n, sizeof line - n, " | wrap split: protect %llu ms newbuffer %llu ms resident %llu ms",
                  atomic_exchange(&wrap_split_ns[0], 0) / 1000000, atomic_exchange(&wrap_split_ns[1], 0) / 1000000, atomic_exchange(&wrap_split_ns[2], 0) / 1000000);
    n += snprintf(line + n, sizeof line - n, " | residency: lock wait %llu ms/%llu add %llu ms/%llu commit %llu ms/%llu bg commit %llu ms/%llu",
                  atomic_exchange(&rs_ns[0], 0) / 1000000, atomic_exchange(&rs_n[0], 0), atomic_exchange(&rs_ns[1], 0) / 1000000, atomic_exchange(&rs_n[1], 0),
                  atomic_exchange(&rs_ns[2], 0) / 1000000, atomic_exchange(&rs_n[2], 0),
                  atomic_exchange(&rs_ns[3], 0) / 1000000, atomic_exchange(&rs_n[3], 0));
    n += snprintf(line + n, sizeof line - n, " | dispatches %llu barriers sent %llu skipped %llu at a pipeline change %llu",
                  atomic_exchange(&disp_n, 0), atomic_exchange(&bar_sent, 0), atomic_exchange(&bar_skipped, 0), atomic_exchange(&bar_auto, 0));
    n += snprintf(line + n, sizeof line - n, " | indirect dispatches: direct %llu clamped %llu in %llu clamp batches, %llu encoders ended for a direct one (%llu switch only)",
                  atomic_exchange(&ind_direct, 0), atomic_exchange(&ind_clamped, 0), atomic_exchange(&ind_clamp_batches, 0), atomic_exchange(&ind_direct_splits, 0),
                  atomic_exchange(&ind_switch_splits, 0));
    n += snprintf(line + n, sizeof line - n, " | encoders: compute %llu blit %llu (copy %llu fill %llu upload %llu copytex %llu download %llu clearuav %llu)",
                  atomic_exchange(&enc_compute, 0), atomic_exchange(&enc_blit, 0), atomic_exchange(&cmd_copy, 0), atomic_exchange(&cmd_fill, 0),
                  atomic_exchange(&cmd_upload, 0), atomic_exchange(&cmd_copytex, 0), atomic_exchange(&cmd_download, 0), atomic_exchange(&cmd_clearuav, 0));
    n += snprintf(line + n, sizeof line - n, " | passes %llu adjacent %llu same-targets %llu mergeable %llu (barrier between %llu: same-targets %llu mergeable %llu)",
                  atomic_exchange(&bp_passes, 0), atomic_exchange(&bp_pairs, 0), atomic_exchange(&bp_same, 0), atomic_exchange(&bp_merge, 0), atomic_exchange(&bp_bar, 0),
                  atomic_exchange(&bp_bar_same, 0), atomic_exchange(&bp_bar_merge, 0));
#if WINMAC_HAVE_MTL4
    if (rt_batch_on())
        n += snprintf(line + n, sizeof line - n, " | RT decode: %llu jobs in %llu batches",
                      atomic_exchange(&rt_batched_jobs, 0), atomic_exchange(&rt_batches, 0));
#endif
    n += snprintf(line + n, sizeof line - n, " | gpu busy %llu ms idle %llu ms (gaps>1ms %llu ms/%llu) in %llu CBs",
                  atomic_exchange(&gap_busy_ns, 0) / 1000000, atomic_exchange(&gap_idle_ns, 0) / 1000000,
                  atomic_exchange(&gap_big_ns, 0) / 1000000, atomic_exchange(&gap_big_n, 0), atomic_exchange(&gap_cbs, 0));
    snprintf(line + n, sizeof line - n, " (before commit %llu ms) | indirect scratch skipped %llu submits, %llu KiB avoided",
             atomic_exchange(&gap_late_ns, 0) / 1000000, atomic_exchange(&scratch_skips, 0), atomic_exchange(&scratch_saved, 0) / 1024);
    fprintf(stderr, "%s\n", line);
}
// WINMAC_METAL_COMMIT_LOG=1 (with WINMAC_METAL_HITCH_MS): a line for each call of 5 ms or more but the wait for a
// serial (its number, ms, when it ended in the commits' clock, its thread), to set beside the long commits.
static int call_log_on(void)
{
    static int on = -1;
    if (on < 0) on = commit_lines_on() && getenv("WINMAC_METAL_COMMIT_LOG") != NULL;
    return on;
}
#define CT(i, fn) static NTSTATUS fn##_ct(void *p) { int lg = call_log_on(); if (!ct_on() && !lg && !(i == 5 && pace_on())) return fn(p); u64 t = now_ns(); NTSTATUS r = fn(p); \
    u64 d = now_ns() - t; if (ct_on()) ct_note(i, d); if (i == 5 && pace_on()) pace_note(&pace_release, d); \
    if (lg && i != 8 && d >= 5000000ull) fprintf(stderr, "winmac_metal: call %d %.2f %.2f %u\n", i, d / 1e6, tl_now() * 1e3, pthread_mach_thread_np(pthread_self())); \
    return r; }
CT(0, init) CT(1, nop) CT(2, make_layer) CT(3, present) CT(4, wrap) CT(5, release_handle) CT(6, make_pipeline) CT(7, submit) CT(8, wait_serial)
CT(9, make_texture) CT(10, make_sampler) CT(11, texture_region) CT(12, make_graphics) CT(13, make_depth) CT(14, make_view) CT(15, make_buffer_view)
CT(16, make_buffer) CT(17, resident) CT(18, panel)

struct thread_qos_args {
    u64 qos_class;
    u64 relative;
    u64 rt_period_ns;
    u64 rt_comp_ns;
    u64 rt_constraint_ns;
    u64 ok;
    u64 qos_rc;
    u64 rt_kr;
};

static NTSTATUS set_thread_qos(void *p)
{
    struct thread_qos_args *a = p;
    int rc = pthread_set_qos_class_self_np((qos_class_t)a->qos_class, (int)(int64_t)a->relative);
    a->qos_rc = (u64)(int64_t)rc;
    a->rt_kr = 0;
    int ok = (rc == 0);
    if (a->rt_period_ns > 0) {
        mach_timebase_info_data_t tb;
        mach_timebase_info(&tb);
        double ns_to_abs = (double)tb.denom / (double)tb.numer;
        thread_time_constraint_policy_data_t tc;
        tc.period = (uint32_t)((double)a->rt_period_ns * ns_to_abs);
        tc.computation = (uint32_t)((double)a->rt_comp_ns * ns_to_abs);
        tc.constraint = (uint32_t)((double)a->rt_constraint_ns * ns_to_abs);
        tc.preemptible = 1;
        kern_return_t kr = thread_policy_set(
            pthread_mach_thread_np(pthread_self()),
            THREAD_TIME_CONSTRAINT_POLICY,
            (thread_policy_t)&tc,
            THREAD_TIME_CONSTRAINT_POLICY_COUNT
        );
        a->rt_kr = (u64)(int64_t)kr;
        if (kr == KERN_SUCCESS) ok = 1;
    } else if (!ok) {
        thread_precedence_policy_data_t prec;
        prec.importance = 31;
        kern_return_t kr = thread_policy_set(
            pthread_mach_thread_np(pthread_self()),
            THREAD_PRECEDENCE_POLICY,
            (thread_policy_t)&prec,
            THREAD_PRECEDENCE_POLICY_COUNT
        );
        a->rt_kr = (u64)(int64_t)kr;
        if (kr == KERN_SUCCESS) ok = 1;
    }
    a->ok = ok ? 1 : 0;
    return 0;
}

// 22: Metal acceleration structures (WINMAC_METAL_RT, crates/winmac-gpu/src/metal/rt.rs). Original Mac work.
//   op 0: the sizes of `count` descriptions at `descs` (struct rt_desc each: a bottom level's `count` geometries of
//         RT_GEOMETRY_WORDS words at `geometries`, or a top level of at most `count` indirect instances): the
//         structure's bytes, its build's scratch and a refit's scratch. `ok` 0 on a device with no ray tracing.
//   op 1: a structure of `size` bytes, of its own (in no heap) and resident: `handle` and its `resource_id`, which an
//         indirect instance or a shader's header names it by. It is released by entry 5 like any handle.
struct rt_desc { u64 top, count, geometries, usage, size, scratch, refit_scratch; };
struct structure_args { u64 op, count, descs, size, ok, handle, resource_id; };
static NTSTATUS structure(void *p)
{
    struct structure_args *a = p;
    a->ok = 0;
    @autoreleasepool {
        if (!device || !device.supportsRaytracing) return 0;
        if (a->op == 0) {
            struct rt_desc *d = (struct rt_desc *)(uintptr_t)a->descs;
            for (u64 i = 0; i < a->count; i++) {
                MTLAccelerationStructureDescriptor *desc = d[i].top
                    ? (MTLAccelerationStructureDescriptor *)rt_top(0, 0, 0, 0, d[i].count, d[i].usage)
                    : (MTLAccelerationStructureDescriptor *)rt_bottom((const u64 *)(uintptr_t)d[i].geometries, d[i].count, d[i].usage | 0x200, 0);
                MTLAccelerationStructureSizes sizes = [device accelerationStructureSizesWithDescriptor:desc];
                d[i].size = sizes.accelerationStructureSize;
                d[i].scratch = sizes.buildScratchBufferSize;
                d[i].refit_scratch = sizes.refitScratchBufferSize;
            }
            a->ok = 1;
        } else if (a->op == 1 && a->size) {
            id<MTLAccelerationStructure> made = [device newAccelerationStructureWithSize:a->size];
            if (!made) return 0;
            make_resident(made);
            a->resource_id = made.gpuResourceID._impl;
            a->handle = hand_out(made);
            a->ok = 1;
        }
    }
    return 0;
}

// 23: the mouse look's input since the last call (`install_mouse_monitor_main`): relative
// motion and scroll summed, buttons held or pressed since (bit 0 left, 1 right, 2 middle), whether the cursor is
// captured; and the click's trackpad pressure (WINMAC_TRACKPAD_PRESSURE): its last pressure 0..1 and stage, and
// `pressure_seen` 1 once this click had a pressure event, `pressure_capable` 1 when its mouse down came from a pressure
// device. `ok` 0 until the window's monitor is in.
struct poll_mouse_args { double dx, dy, scroll_y, pressure; u64 buttons, captured, stage, pressure_seen, pressure_capable, ok; };
static NTSTATUS poll_mouse(void *p)
{
    struct poll_mouse_args *a = p;
    os_unfair_lock_lock(&mouse_lock);
    a->dx = mouse_dx;
    a->dy = mouse_dy;
    a->scroll_y = mouse_scroll_y;
    a->buttons = (u64)(mouse_held | mouse_pressed);
    a->captured = (u64)mouse_captured;
    a->pressure = press_pressure;
    a->stage = (u64)(press_stage > 0 ? press_stage : 0);
    a->pressure_seen = (u64)press_seen;
    a->pressure_capable = (u64)press_capable;
    mouse_dx = 0.0;
    mouse_dy = 0.0;
    mouse_scroll_y = 0.0;
    mouse_pressed = 0;
    os_unfair_lock_unlock(&mouse_lock);
    a->ok = mouse_monitor_installed ? 1 : 0;
    return 0;
}

// Entry 24, called after offline pipeline workers have joined.
static NTSTATUS flush_archive(void *p)
{
    @autoreleasepool {
        u64 *out = p;
        flush_all_archives();
        u64 hits = atomic_load(&archive_hits);
        u64 added = atomic_load(&archive_added);
        u64 failed = atomic_load(&archive_add_failures) + atomic_load(&archive_save_failures) + atomic_load(&archive_rename_failures);
        u64 shards = atomic_load(&archive_shards_written);
        out[0] = hits;
        out[1] = added;
        out[2] = failed;
        out[3] = (hits > 0 || shards > 0 || (added > 0 && failed == 0)) ? 1 : 0;
    }
    return 0;
}

// Entry 25: binary archive and compiler summary (optional flush).
struct archive_stats_args { u64 flush, enabled, hits, misses, shards_loaded, shards_written, add_failures, save_failures, rename_failures, compiler_mtl4; };
static NTSTATUS archive_stats(void *p)
{
    @autoreleasepool {
        struct archive_stats_args *a = p;
        if (a->flush) flush_all_archives();
        a->enabled = archive_write_enabled();
        a->hits = atomic_load(&archive_hits);
        a->misses = atomic_load(&archive_misses);
        a->shards_loaded = atomic_load(&archive_shards_loaded);
        a->shards_written = atomic_load(&archive_shards_written);
        a->add_failures = atomic_load(&archive_add_failures);
        a->save_failures = atomic_load(&archive_save_failures);
        a->rename_failures = atomic_load(&archive_rename_failures);
        a->compiler_mtl4 = mtl4_compiler_active ? 1 : 0;
    }
    return 0;
}

#include "memory-writable.h" // 31
__attribute__((visibility("default"))) const void *__wine_unix_call_funcs[] = {
    init_ct,
    nop_ct,
    make_layer_ct,
    present_ct,
    wrap_ct,
    release_handle_ct,
    make_pipeline_ct,
    submit_ct,
    wait_serial_ct,
    make_texture_ct,
    make_sampler_ct,
    texture_region_ct,
    make_graphics_ct,
    make_depth_ct,
    make_view_ct,
    make_buffer_view_ct,
    make_buffer_ct,
    resident_ct,
    panel_ct,
    set_thread_qos,
    memory,
    placed,
    structure,
    poll_mouse,
    flush_archive,
    wm_dualsense_call,
    archive_stats,
    bridge_vm_remap,
    vm_detach,
    host_memory,
    hdr_display,
    memory_writable,
};
OBJC
/usr/bin/clang -include "$out/winmac-family.h" -arch "$clang_arch" "$@" -O2 -g -fobjc-arc -fvisibility=hidden \
    -iquote "$(dirname "$0")/../metal/frame-replay" \
    -iquote "$(dirname "$0")/../metal/bridge" \
    -Wall -Wno-unused-function -dynamiclib -install_name @rpath/winmac_metal.so -o "$so_tmp" \
    -I"$bridge" "$controller" $usb_flags -framework CoreAudio -framework GameController -framework CoreHaptics \
    -I"$(dirname "$0")/../.." -x objective-c "$bridge_src" -framework Metal -framework MetalFX -framework QuartzCore -framework Foundation -framework AppKit
codesign -s "${WINE_SIGNING_IDENTITY:--}" -f "$so_tmp" 2>/dev/null || codesign -s - -f "$so_tmp" 2>/dev/null
nm -gU "$so_tmp" | grep -q ___wine_unix_call_funcs || { echo "$so: no __wine_unix_call_funcs" >&2; exit 1; }
mv -f "$so_tmp" "$so"

if [ "$clang_arch" = x86_64 ]; then
    /usr/bin/clang -include "$out/winmac-family.h" -arch arm64 -mmacosx-version-min=15.0 -O2 -g -fobjc-arc -fvisibility=hidden \
        -iquote "$(dirname "$0")/../metal/frame-replay" \
        -iquote "$(dirname "$0")/../metal/bridge" \
        -Wall -Wno-unused-function -dynamiclib -install_name @rpath/winmac_metal.dylib -o "$dylib" \
        -I"$bridge" "$controller" $usb_flags -framework CoreAudio -framework GameController -framework CoreHaptics \
        -I"$(dirname "$0")/../.." -x objective-c "$bridge_src" -framework Metal -framework MetalFX -framework QuartzCore -framework Foundation -framework AppKit
    codesign -s - -f "$dylib" 2>/dev/null
    nm -gU "$dylib" | grep -q ___wine_unix_call_funcs || { echo "$dylib: no __wine_unix_call_funcs" >&2; exit 1; }
else
    cp -f "$so" "$dylib"
fi
[ "$cc" = none ] && exit 0

"$cc" -O2 -shared -o "$dll_tmp" -x c - <<'C'
/* The PE side of the Metal bridge: nothing but a module for Wine to bind
   winmac_metal.so to. WinMac finds the library's calls through ntdll. */
#include <windows.h>
BOOL WINAPI DllMain(HINSTANCE instance, DWORD reason, LPVOID reserved)
{
    (void)instance; (void)reason; (void)reserved;
    return TRUE;
}
C
# Wine treats a PE file as builtin when "Wine builtin DLL" and a NUL are at
# offset 0x40 (server/mapping.c). That is in the DOS stub, before the PE
# header (its offset is the 32-bit word at 0x3c), which must start at 0x60
# or later for the 32 bytes to fit.
pe=$(od -An -t u4 -j 60 -N 4 "$dll_tmp" | tr -d ' ')
[ "$pe" -ge 96 ] || { echo "$dll: PE header at $pe, inside the builtin mark" >&2; exit 1; }
{ printf 'Wine builtin DLL'; head -c 16 /dev/zero; } | dd of="$dll_tmp" bs=1 seek=64 conv=notrunc 2>/dev/null
mv -f "$dll_tmp" "$dll"

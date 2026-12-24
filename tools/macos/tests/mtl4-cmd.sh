#!/bin/sh
# Verifies the opt-in Metal 4 live command path (WINMAC_METAL4_CMD=1):
# 1. Builds the full dual-arch bridge (x86_64 .so + arm64 .dylib).
# 2. Compiles the bridge with -DWINMAC_HAVE_MTL4=0 at macOS 15.0 on both arches.
# 3. On macOS 26+ Apple Silicon, loads arm64-unix/winmac_metal.dylib with
#    WINMAC_METAL4_CMD=1 and WINMAC_METAL_GPU_TIMES=1 and runs live GPU
#    command streams exercising K_FILL, K_COPY, K_BARRIER, K_CLEAR_UAV,
#    K_UPLOAD, K_COPY_TEXTURE, K_CLEAR_RECT, K_PASS/K_END_PASS, K_RESOLVE,
#    K_DOWNLOAD, K_DRAIN, and wait_serial().
set -eu

ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
TMP=$(mktemp -d "${TMPDIR:-/tmp}/mtl4-cmd-test.XXXXXX")
trap 'rm -rf "$TMP"' EXIT

MINGW_CC=${WINDOWS_CC:-$(command -v x86_64-w64-mingw32-gcc || true)}
if [ -z "$MINGW_CC" ]; then
    echo "mtl4-cmd.sh: x86_64-w64-mingw32-gcc not found" >&2
    exit 1
fi

# 1. Full dual-arch bridge build.
sh "$ROOT/tools/macos/metal-bridge.sh" "$TMP/out" "$MINGW_CC"
test -f "$TMP/out/x86_64-unix/winmac_metal.so"
test -f "$TMP/out/arm64-unix/winmac_metal.dylib"
nm -gU "$TMP/out/x86_64-unix/winmac_metal.so" | grep -q ___wine_unix_call_funcs
nm -gU "$TMP/out/arm64-unix/winmac_metal.dylib" | grep -q ___wine_unix_call_funcs

# 2. Verify -DWINMAC_HAVE_MTL4=0 compiles cleanly on both x86_64 and arm64 at macOS 15.0.
sed -n '/^#import <AppKit\/AppKit.h>/,/^OBJC$/p' "$ROOT/tools/macos/metal-bridge.sh" | sed '$d' > "$TMP/bridge.m"
for arch in x86_64 arm64; do
    /usr/bin/clang -include "$TMP/out/winmac-family.h" -arch "$arch" \
        -mmacosx-version-min=15.0 -DWINMAC_HAVE_MTL4=0 -O2 -fobjc-arc -Wall -Wno-unused-function \
        -Werror=unguarded-availability-new \
        -iquote "$ROOT/tools/metal/frame-replay" -iquote "$ROOT/tools/metal/bridge" \
        -I"$ROOT" -c -x objective-c "$TMP/bridge.m" -o "$TMP/bridge-$arch.o"
done

# 3. Live Metal 4 execution smoke test on macOS 26+ Apple Silicon.
{
    cat <<'HDR'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <dlfcn.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
typedef uint64_t u64;
HDR
    sed -n '/^#define ABI /p; /^struct init_args /p; /^struct release_args /p; /^struct submit_args /p; /^struct wait_args /p; /^struct texture_args /p; /^struct new_buffer_args /p; /^struct memory_args /p; /^struct view_args /p; /^struct buffer_view_args /p' "$ROOT/tools/macos/metal-bridge.sh"
    cat <<'OBJC'
static u64 f32_bits(float v) { uint32_t u = 0; memcpy(&u, &v, 4); return (u64)u; }

int main(int argc, char **argv) {
    @autoreleasepool {
        if (argc != 2) return 2;
        void *lib = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
        if (!lib) { fprintf(stderr, "dlopen failed: %s\n", dlerror()); return 3; }
        uint32_t (**calls)(void *) = dlsym(lib, "__wine_unix_call_funcs");
        if (!calls) { fprintf(stderr, "missing __wine_unix_call_funcs\n"); return 4; }

        _Atomic u64 comp = 0, errs = 0, gpu_ns = 0;
        struct init_args ia;
        memset(&ia, 0, sizeof(ia));
        ia.abi = ABI;
        ia.completion = (u64)(uintptr_t)&comp;
        ia.errors = (u64)(uintptr_t)&errs;
        ia.gpu_ns = (u64)(uintptr_t)&gpu_ns;
        if (calls[0](&ia) || !ia.ok) {
            fprintf(stderr, "init failed: %s\n", ia.err);
            return 5;
        }

        // Create two 64 KiB shared buffers (A and B) and one 64 KiB readback buffer (C).
        struct new_buffer_args ba = { .len = 65536 }, bb = { .len = 65536 }, bc = { .len = 65536 };
        if (calls[16](&ba) || !ba.ok || calls[16](&bb) || !bb.ok || calls[16](&bc) || !bc.ok) {
            fprintf(stderr, "make_buffer failed\n");
            return 6;
        }
        memset((void *)(uintptr_t)ba.cpu, 0, 65536);
        memset((void *)(uintptr_t)bb.cpu, 0, 65536);
        memset((void *)(uintptr_t)bc.cpu, 0, 65536);

        // Create 2D RGBA8Unorm textures: t_src, t_dst, t_msaa (4x), t_res (1x).
        // MTLTextureType2D = 2, MTLTextureType2DMultisample = 4, MTLPixelFormatRGBA8Unorm = 70
        // Usage: ShaderRead(1) | ShaderWrite(2) | RenderTarget(4) = 7; storage: Private = 2
        struct texture_args t_src = { .type = 2, .format = 70, .width = 16, .height = 16, .depth = 1, .layers = 1, .levels = 1, .samples = 1, .usage = 7, .storage = 2 };
        struct texture_args t_dst = t_src;
        struct texture_args t_msaa = { .type = 4, .format = 70, .width = 16, .height = 16, .depth = 1, .layers = 1, .levels = 1, .samples = 4, .usage = 4, .storage = 2 };
        struct texture_args t_res = { .type = 2, .format = 70, .width = 16, .height = 16, .depth = 1, .layers = 1, .levels = 1, .samples = 1, .usage = 5, .storage = 2 };
        if (calls[9](&t_src) || !t_src.ok || calls[9](&t_dst) || !t_dst.ok
            || calls[9](&t_msaa) || !t_msaa.ok || calls[9](&t_res) || !t_res.ok) {
            fprintf(stderr, "make_texture failed\n");
            return 7;
        }

        // Stream 1: K_FILL(A, 0x5A), K_COPY(A->B), K_CLEAR_UAV(mode 0 buf B[256..512] = 0x11223344),
        //           K_BARRIER, K_UPLOAD(A->t_src), K_COPY_TEXTURE(t_src->t_dst),
        //           K_CLEAR_RECT(t_dst [0..8, 0..8] = (1,0,0,1)), K_DRAIN(1),
        //           K_DOWNLOAD(t_dst -> C[0..]),
        //           K_PASS(t_msaa clear green) + K_END_PASS + K_RESOLVE(t_msaa->t_res) + K_DOWNLOAD(t_res -> C[4096..]).
        u64 s[512];
        u64 n = 0;
        // K_FILL = 4, len 5
        s[n++] = 4ull | (5ull << 16); s[n++] = ba.handle; s[n++] = 0; s[n++] = 4096; s[n++] = 0x5A;
        // K_COPY = 3, len 6 (A[0..1024] -> B[0..1024])
        s[n++] = 3ull | (6ull << 16); s[n++] = ba.handle; s[n++] = 0; s[n++] = bb.handle; s[n++] = 0; s[n++] = 1024;
        // K_CLEAR_UAV = 25, len 8 (mode 0 buffer B, off 256, 64 dwords = 0x11223344)
        s[n++] = 25ull | (8ull << 16); s[n++] = 0; s[n++] = bb.handle; s[n++] = 256; s[n++] = 64; s[n++] = 0; s[n++] = 0x11223344ull; s[n++] = 0;
        // K_BARRIER = 2, len 1
        s[n++] = 2ull | (1ull << 16);
        // K_UPLOAD = 17, len 14 (A -> t_src, 16x16 RGBA8, bpr=256, bpi=4096)
        s[n++] = 17ull | (14ull << 16);
        s[n++] = ba.handle; s[n++] = 0; s[n++] = 256; s[n++] = 4096;
        s[n++] = t_src.handle; s[n++] = 0; s[n++] = 0;
        s[n++] = 0; s[n++] = 0; s[n++] = 0;
        s[n++] = 16; s[n++] = 16; s[n++] = 1;
        // K_COPY_TEXTURE = 20, len 16 (t_src -> t_dst)
        s[n++] = 20ull | (16ull << 16);
        s[n++] = t_src.handle; s[n++] = 0; s[n++] = 0; s[n++] = 0; s[n++] = 0; s[n++] = 0;
        s[n++] = 16; s[n++] = 16; s[n++] = 1;
        s[n++] = t_dst.handle; s[n++] = 0; s[n++] = 0; s[n++] = 0; s[n++] = 0; s[n++] = 0;
        // K_CLEAR_RECT = 44, len 10 (t_dst [0..8, 0..8] float (1.0, 0.0, 0.0, 1.0))
        s[n++] = 44ull | (10ull << 16);
        s[n++] = t_dst.handle; s[n++] = 0; s[n++] = 0; s[n++] = 1; s[n++] = 0;
        s[n++] = 0; s[n++] = 8ull | (8ull << 32);
        s[n++] = f32_bits(1.0f) | (f32_bits(0.0f) << 32);
        s[n++] = f32_bits(0.0f) | (f32_bits(1.0f) << 32);
        // K_DRAIN = 42, len 2 (wait_cpu = 1)
        s[n++] = 42ull | (2ull << 16); s[n++] = 1;
        // K_DOWNLOAD = 18, len 14 (t_dst -> C[0..4096])
        s[n++] = 18ull | (14ull << 16);
        s[n++] = t_dst.handle; s[n++] = 0; s[n++] = 0;
        s[n++] = 0; s[n++] = 0; s[n++] = 0;
        s[n++] = 16; s[n++] = 16; s[n++] = 1;
        s[n++] = bc.handle; s[n++] = 0; s[n++] = 256; s[n++] = 4096;
        // K_PASS = 5, len 53 (clear t_msaa to (0, 1, 0, 1))
        u64 pass_at = n;
        s[n++] = 5ull | (53ull << 16);
        memset(&s[n], 0, 52 * sizeof(u64));
        s[pass_at + 1] = t_msaa.handle;
        s[pass_at + 2] = 0;
        s[pass_at + 3] = 1ull | (0ull << 8); // Clear | Store
        s[pass_at + 4] = f32_bits(0.0f) | (f32_bits(1.0f) << 32);
        s[pass_at + 5] = f32_bits(0.0f) | (f32_bits(1.0f) << 32);
        s[pass_at + 49] = 16; s[pass_at + 50] = 16; s[pass_at + 51] = 4; s[pass_at + 52] = 1;
        n += 52;
        // K_END_PASS = 6, len 1
        s[n++] = 6ull | (1ull << 16);
        // K_RESOLVE = 43, len 7 (t_msaa -> t_res)
        s[n++] = 43ull | (7ull << 16);
        s[n++] = t_msaa.handle; s[n++] = 0; s[n++] = 0;
        s[n++] = t_res.handle; s[n++] = 0; s[n++] = 0;
        // K_DOWNLOAD = 18, len 14 (t_res -> C[4096..8192])
        s[n++] = 18ull | (14ull << 16);
        s[n++] = t_res.handle; s[n++] = 0; s[n++] = 0;
        s[n++] = 0; s[n++] = 0; s[n++] = 0;
        s[n++] = 16; s[n++] = 16; s[n++] = 1;
        s[n++] = bc.handle; s[n++] = 4096; s[n++] = 256; s[n++] = 4096;

        struct submit_args sa = { .stream = (u64)(uintptr_t)s, .words = n };
        if (calls[7](&sa) || !sa.ok) {
            fprintf(stderr, "submit failed at word %llu\n", sa.bad);
            return 8;
        }
        struct wait_args wa = { .serial = sa.serial, .timeout_ms = 5000 };
        if (calls[8](&wa) || wa.done < sa.serial) {
            fprintf(stderr, "wait failed: done=%llu serial=%llu\n", wa.done, sa.serial);
            return 9;
        }
        // Allow feedback handler a moment to finish updating completion_word & CounterHeap.
        for (int i = 0; i < 100 && atomic_load(&comp) < sa.serial; i++) usleep(1000);
        if (atomic_load(&comp) < sa.serial) {
            fprintf(stderr, "completion_word did not advance: %llu < %llu\n", atomic_load(&comp), sa.serial);
            return 10;
        }
        if (atomic_load(&errs) != 0) {
            fprintf(stderr, "GPU error count non-zero: %llu\n", atomic_load(&errs));
            return 11;
        }

        // Verify K_FILL + K_COPY + K_CLEAR_UAV on buffer B.
        const uint8_t *bptr = (const uint8_t *)(uintptr_t)bb.cpu;
        for (int i = 0; i < 256; i++) {
            if (bptr[i] != 0x5A) { fprintf(stderr, "B[%d] = 0x%02x != 0x5A\n", i, bptr[i]); return 12; }
        }
        const uint32_t *bu32 = (const uint32_t *)(bptr + 256);
        for (int i = 0; i < 64; i++) {
            if (bu32[i] != 0x11223344u) { fprintf(stderr, "B_u32[%d] = 0x%08x != 0x11223344\n", i, bu32[i]); return 13; }
        }

        // Verify K_UPLOAD + K_COPY_TEXTURE + K_CLEAR_RECT + K_DOWNLOAD on t_dst -> C[0..].
        const uint8_t *cptr = (const uint8_t *)(uintptr_t)bc.cpu;
        // (0,0) inside [0..8, 0..8] must be red (255, 0, 0, 255).
        if (cptr[0] != 255 || cptr[1] != 0 || cptr[2] != 0 || cptr[3] != 255) {
            fprintf(stderr, "t_dst(0,0) = (%u,%u,%u,%u) != (255,0,0,255)\n", cptr[0], cptr[1], cptr[2], cptr[3]);
            return 14;
        }
        // (12,12) outside clear rect must retain 0x5A uploaded from A.
        const uint8_t *p12 = cptr + 12 * 256 + 12 * 4;
        if (p12[0] != 0x5A || p12[1] != 0x5A || p12[2] != 0x5A || p12[3] != 0x5A) {
            fprintf(stderr, "t_dst(12,12) = (%u,%u,%u,%u) != 0x5A\n", p12[0], p12[1], p12[2], p12[3]);
            return 15;
        }

        // Verify K_PASS(MSAA clear green) + K_RESOLVE + K_DOWNLOAD on t_res -> C[4096..].
        const uint8_t *rptr = cptr + 4096;
        if (rptr[0] != 0 || rptr[1] != 255 || rptr[2] != 0 || rptr[3] != 255) {
            fprintf(stderr, "t_res(0,0) = (%u,%u,%u,%u) != (0,255,0,255)\n", rptr[0], rptr[1], rptr[2], rptr[3]);
            return 16;
        }

        // Stream 2: exercises post-queue-replacement execution when WINMAC_MTL4_TEST_QUEUE_REPLACE=1.
        u64 s2[32];
        u64 n2 = 0;
        // K_FILL(A, 0xA5, 512 bytes) + K_BARRIER + K_COPY(A -> B, 512 bytes)
        s2[n2++] = 4ull | (5ull << 16); s2[n2++] = ba.handle; s2[n2++] = 0; s2[n2++] = 512; s2[n2++] = 0xA5;
        s2[n2++] = 2ull | (1ull << 16);
        s2[n2++] = 3ull | (6ull << 16); s2[n2++] = ba.handle; s2[n2++] = 0; s2[n2++] = bb.handle; s2[n2++] = 0; s2[n2++] = 512;
        struct submit_args sa2 = { .stream = (u64)(uintptr_t)s2, .words = n2 };
        if (calls[7](&sa2) || !sa2.ok) {
            fprintf(stderr, "submit 2 failed at word %llu\n", sa2.bad);
            return 17;
        }
        struct wait_args wa2 = { .serial = sa2.serial, .timeout_ms = 5000 };
        if (calls[8](&wa2) || wa2.done < sa2.serial) {
            fprintf(stderr, "wait 2 failed: done=%llu serial=%llu\n", wa2.done, sa2.serial);
            return 18;
        }
        for (int i = 0; i < 100 && atomic_load(&comp) < sa2.serial; i++) usleep(1000);
        if (atomic_load(&comp) < sa2.serial) {
            fprintf(stderr, "completion_word 2 did not advance: %llu < %llu\n", atomic_load(&comp), sa2.serial);
            return 19;
        }
        if (atomic_load(&errs) != 0) {
            fprintf(stderr, "GPU error count 2 non-zero: %llu\n", atomic_load(&errs));
            return 20;
        }
        for (int i = 0; i < 512; i++) {
            if (bptr[i] != 0xA5) { fprintf(stderr, "B2[%d] = 0x%02x != 0xA5\n", i, bptr[i]); return 21; }
        }

        // Verify releasing texture views and typed buffer views does not disturb residency.
        {
            struct memory_args ma0 = { .detail = 1 }, ma1 = { .detail = 1 };
            struct view_args va = {
                .texture = t_src.handle, .format = 70, .type = 2,
                .level = 0, .levels = 1, .slice = 0, .slices = 1, .swizzle = 0x05040302ull
            };
            struct buffer_view_args bva = {
                .buffer = ba.handle, .offset = 0, .width = 16, .format = 70, .bytes_per_texel = 4
            };
            calls[20](&ma0);
            if (calls[14](&va) || !va.ok || calls[15](&bva) || !bva.ok) {
                fprintf(stderr, "view/buffer_view create failed (v=%llu bv=%llu)\n", va.ok, bva.ok);
                return 22;
            }
            struct release_args rv1 = { .handle = va.handle }, rv2 = { .handle = bva.handle };
            calls[5](&rv1);
            calls[5](&rv2);
            calls[20](&ma1);
            if (ma1.resident != ma0.resident) {
                fprintf(stderr, "view release mutated resident bytes: %llu != %llu\n", ma1.resident, ma0.resident);
                return 23;
            }
        }

        // Release handles cleanly.
        u64 handles[] = { ba.handle, bb.handle, bc.handle, t_src.handle, t_dst.handle, t_msaa.handle, t_res.handle };
        for (size_t i = 0; i < sizeof(handles) / sizeof(handles[0]); i++) {
            struct release_args ra = { .handle = handles[i] };
            calls[5](&ra);
        }
        return 0;
    }
}
OBJC
} > "$TMP/smoke.m"

/usr/bin/clang -arch arm64 -O2 -fobjc-arc -framework Foundation -framework Metal \
    -x objective-c "$TMP/smoke.m" -o "$TMP/smoke"

WINMAC_METAL4_CMD=1 WINMAC_METAL_GPU_TIMES=1 WINMAC_METAL_NO_CACHE=1 \
    "$TMP/smoke" "$TMP/out/arm64-unix/winmac_metal.dylib" > "$TMP/smoke.log" 2>&1 || {
    cat "$TMP/smoke.log"
    exit 1
}

grep -q 'Metal 4 command path active' "$TMP/smoke.log"
if grep -qE 'mtl4 .* failed|MTL4CommandQueueError' "$TMP/smoke.log"; then
    cat "$TMP/smoke.log"
    exit 1
fi

# 4. Live Metal 4 queue-replacement test (WINMAC_MTL4_TEST_QUEUE_REPLACE=1).
WINMAC_METAL4_CMD=1 WINMAC_MTL4_TEST_QUEUE_REPLACE=1 WINMAC_METAL_NO_CACHE=1 \
    "$TMP/smoke" "$TMP/out/arm64-unix/winmac_metal.dylib" > "$TMP/recover.log" 2>&1 || {
    cat "$TMP/recover.log"
    exit 1
}

grep -q 'mtl4 replaced command queue #1 (reason=test-replace, at_serial=1, probe=ran)' "$TMP/recover.log"
grep -qE 'gen=2 probe_ms=[0-9]+ ev=[0-9]+->[0-9]+/[0-9]+ xev=[0-9]+->[0-9]+/[0-9]+' "$TMP/recover.log"
if grep -qE 'mtl4 .* failed|MTL4CommandQueueError' "$TMP/recover.log"; then
    cat "$TMP/recover.log"
    exit 1
fi

# 5. Deterministic stale-generation fault filtering test (retired-queue callbacks must not cascade).
{
cat <<'OBJC'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <assert.h>
#include <os/lock.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
typedef uint64_t u64;
#define WINMAC_HAVE_MTL4 1
static id<MTLDevice> device;
static id<MTLSharedEvent> event;
static id<MTLResidencySet> residency;
static os_unfair_lock residency_lock = OS_UNFAIR_LOCK_INIT;
static int residency_dirty = 0;
static void drain_pending_residency(void) {}
static void pace_residency(id<MTLResidencySet> r) { (void)r; }
static int keep_ms(void) { return 0; }
static void keep_resident(void) {}
static u64 last_serial = 100;
static _Atomic u64 *completion_word = NULL;
static u64 now_ns(void) { return 1000000000ull; }
static int detach_on(void) { return 0; }
static void make_resident(id<MTLAllocation> a) { (void)a; }
static void unresident(id<MTLAllocation> a) { (void)a; }
static unsigned reports;
static void say_memory(const char *w) { (void)w; reports++; }
static id<MTLCommandQueue> queue;
static id<MTLFence> fence;
OBJC
sed -n '1,/^static int mtl4_wait_sem(/ { /^static int mtl4_wait_sem(/!p; }' "$ROOT/tools/metal/bridge/mtl4-cmd-state.h"
cat <<'OBJC'
#endif
int main(void) {
    @autoreleasepool {
        if (@available(macOS 26.0, *)) {
            NSError *revoked = [NSError errorWithDomain:@"MTL4CommandQueueErrorDomain"
                                                   code:(NSInteger)MTL4CommandQueueErrorAccessRevoked
                                               userInfo:@{NSLocalizedDescriptionKey: @"revoked"}];
            // The initial queue used up the shared log limit. Later errors still arm recovery.
            atomic_store(&mtl4_fault_logged, 16);
            unsigned enabled = mtl4_gpu_trail_on();
            assert(mtl4_note_fault_gen("submit", 98, 1, revoked) == 0);
            assert(mtl4_take_recover(&mtl4_recover_pending, 1) == 2);
            assert(reports == 0);
            // Retired compute queue gen=1 callback after replacement to gen=2 must be ignored.
            atomic_store(&mtl4_queue_gen, 2);
            atomic_store(&mtl4_recover_pending, 0);
            assert(mtl4_note_fault_gen("submit", 99, 1, revoked) == 0);
            assert(mtl4_take_recover(&mtl4_recover_pending, 2) == 0);
            // Preempted gen=1 token written after replacement to gen=2 must be discarded.
            mtl4_arm_recover(&mtl4_recover_pending, 1, 2);
            assert(mtl4_take_recover(&mtl4_recover_pending, 2) == 0);
            // Stale gen=1 token must not block current gen=2 callback from arming recovery.
            mtl4_arm_recover(&mtl4_recover_pending, 1, 2);
            assert(mtl4_note_fault_gen("submit", 101, 2, revoked) == 0);
            assert(mtl4_take_recover(&mtl4_recover_pending, 2) == 2);

            // Only the first fault on a replacement can exceed the shared log limit.
            if (reports != enabled) {
                fprintf(stderr, "replacement reports: expected %u, got %u\n", enabled, reports);
                return 1;
            }
            assert((mtl4_trail_last_log_ns != 0) == enabled);
            assert(mtl4_note_fault_gen("submit", 102, 2, revoked) == 0);
            assert(mtl4_take_recover(&mtl4_recover_pending, 2) == 2);
            assert(reports == enabled);

            // Same isolation for display queue callbacks and pending tokens.
            atomic_store(&mtl4_disp_gen, 2);
            atomic_store(&mtl4_disp_recover_pending, 0);
            assert(mtl4_note_fault_gen("present_real", 10, 1, revoked) == 0);
            assert(mtl4_take_recover(&mtl4_disp_recover_pending, 2) == 0);
            mtl4_arm_recover(&mtl4_disp_recover_pending, 1, 2);
            assert(mtl4_take_recover(&mtl4_disp_recover_pending, 2) == 0);
            mtl4_arm_recover(&mtl4_disp_recover_pending, 1, 2);
            assert(mtl4_note_fault_gen("present_real", 11, 2, revoked) == 0);
            assert(mtl4_take_recover(&mtl4_disp_recover_pending, 2) == 2);
            assert(reports == 2 * enabled);
            atomic_store(&mtl4_queue_gen, 3);
            assert(mtl4_note_fault_gen("submit", 103, 3, revoked) == 0);
            assert(mtl4_take_recover(&mtl4_recover_pending, 3) == 2);
            assert(reports == 3 * enabled);
            fprintf(stderr, "replacement queue diagnostics: trail=%u reports=%u\n", enabled, reports);
        }
    }
    return 0;
}
OBJC
} > "$TMP/gen_test.m"
/usr/bin/clang -arch arm64 -mmacosx-version-min=15.0 -O2 -fobjc-arc -Werror=unguarded-availability-new \
    -iquote "$ROOT/tools/metal/bridge" -framework Foundation -framework Metal \
    -x objective-c "$TMP/gen_test.m" -o "$TMP/gen_test"
WINMAC_MTL4_GPU_TRAIL=1 "$TMP/gen_test"
WINMAC_MTL4_GPU_TRAIL=0 "$TMP/gen_test"

echo "mtl4-cmd.sh: dual-arch build, WINMAC_HAVE_MTL4=0 check, live Metal 4 GPU smoke, and queue-recovery test passed"

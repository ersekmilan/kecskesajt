#!/bin/sh
# Exercise sharded Metal 3 binary archive batching/retry, external_cache_path
# guard, and Metal 4 MTL4Compiler + 4-slot MTL4Archive serialization/reload.
set -eu
cd "$(dirname "$0")/../../.."
REPO="$PWD"
tmp=$(mktemp -d "${TMPDIR:-/tmp}/winmac-archive-m3.XXXXXXXX")
tmp2=$(mktemp -d "${TMPDIR:-/tmp}/winmac-archive-m4.XXXXXXXX")
trap 'rm -rf "$tmp" "$tmp2"' EXIT

cat > "$tmp/check.m" <<'OBJC'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#import <objc/message.h>
#include <assert.h>
#include <errno.h>
#include <os/lock.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

typedef unsigned long long u64;
static id<MTLDevice> device;
static int winmac_family(id<MTLDevice> d)
{
    (void)d;
    return 1009;
}

#include "mtl4-pipeline.h"

int main(int argc, char **argv)
{
    assert(argc >= 4);
    const char *mode = argv[1];
    const char *cache_dir = argv[2];
    const char *repo_dir = argv[3];

    @autoreleasepool {
        device = MTLCreateSystemDefaultDevice();
        assert(device != nil);

        NSString *inside = [@(repo_dir) stringByAppendingPathComponent:@"target/should-not-write"];
        assert(!external_cache_path(inside));
        NSString *wine_cache = [@(repo_dir) stringByAppendingPathComponent:@"target/wineprefix-play/drive_c/users/crossover/AppData/Local/winmac/cache/metal"];
        assert(external_cache_path(wine_cache));
        NSString *wine_other = [@(repo_dir) stringByAppendingPathComponent:@"target/wineprefix-play/not-drive-c"];
        assert(!external_cache_path(wine_other));
        assert(external_cache_path(@(cache_dir)));

        // Nested .winmac-root checks: inner checkout's wineprefix drive_c is allowed,
        // while non-drive_c paths and clones inside drive_c are rejected.
        NSFileManager *fm = [NSFileManager defaultManager];
        NSString *nested_outer = [@(cache_dir) stringByAppendingPathComponent:@"nested-outer"];
        NSString *nested_inner = [nested_outer stringByAppendingPathComponent:@"nested-inner"];
        [fm createDirectoryAtPath:nested_inner withIntermediateDirectories:YES attributes:nil error:nil];
        [fm createFileAtPath:[nested_outer stringByAppendingPathComponent:@".winmac-root"] contents:[NSData data] attributes:nil];
        [fm createFileAtPath:[nested_inner stringByAppendingPathComponent:@".winmac-root"] contents:[NSData data] attributes:nil];
        NSString *nested_ok = [nested_inner stringByAppendingPathComponent:@"target/wineprefix-play/drive_c/users/crossover/AppData/Local/winmac/cache/metal"];
        assert(external_cache_path(nested_ok));
        assert(!external_cache_path([nested_inner stringByAppendingPathComponent:@"target/should-not-write"]));
        assert(!external_cache_path([nested_inner stringByAppendingPathComponent:@"cache"]));
        NSString *sneaky_repo = [nested_outer stringByAppendingPathComponent:@"target/wineprefix-play/drive_c/inner-repo"];
        [fm createDirectoryAtPath:sneaky_repo withIntermediateDirectories:YES attributes:nil error:nil];
        [fm createFileAtPath:[sneaky_repo stringByAppendingPathComponent:@".winmac-root"] contents:[NSData data] attributes:nil];
        assert(!external_cache_path([sneaky_repo stringByAppendingPathComponent:@"cache"]));

        // RAM-scaled compiler XPC concurrency defaults across 16 GB, 24 GB, and 64 GB tiers.
        assert(compiler_xpc_default_jobs(10, 16ull << 30, 10ull << 30, 0) == 3);
        assert(compiler_xpc_default_jobs(10, 16ull << 30, 10ull << 30, 1) == 4);
        assert(compiler_xpc_default_jobs(10, 24ull << 30, 16ull << 30, 0) == 5);
        assert(compiler_xpc_default_jobs(10, 24ull << 30, 16ull << 30, 1) == 7);
        assert(compiler_xpc_default_jobs(16, 64ull << 30, 51ull << 30, 0) == 8);
        assert(compiler_xpc_default_jobs(16, 64ull << 30, 51ull << 30, 1) == 12);

        NSError *err = nil;
        id<MTLLibrary> lib = [device newLibraryWithSource:@"kernel void basic() {}\nkernel void basic2(device int *a [[buffer(0)]]) { a[0] = 1; }\n" options:nil error:&err];
        assert(lib != nil);

        if (strcmp(mode, "m3") == 0) {
            init_cache(cache_dir, YES);
            assert(mtl4_compiler_active == 0);
            MTLComputePipelineDescriptor *desc = [MTLComputePipelineDescriptor new];
            desc.computeFunction = [lib newFunctionWithName:@"basic"];
            archive_fail_next_save = 1;
            enqueue_archive_add(ARCHIVE_KIND_COMPUTE, ^(id<MTLBinaryArchive> a, NSString *p) {
                (void)p;
                [a addComputePipelineFunctionsWithDescriptor:desc error:nil];
            });
            enqueue_archive_add(ARCHIVE_KIND_COMPUTE, ^(id<MTLBinaryArchive> a, NSString *p) {
                (void)p;
                [a addComputePipelineFunctionsWithDescriptor:desc error:nil];
            });
            flush_all_archives();
            assert(atomic_load(&archive_saved) >= 1);
            assert(atomic_load(&archive_shards_written) >= 1);
            NSString *shard0 = archive_shard_path(ARCHIVE_KIND_COMPUTE, 0);
            NSString *shard1 = archive_shard_path(ARCHIVE_KIND_COMPUTE, 1);
            assert(file_size_bytes(shard0) > 0);
            assert(file_size_bytes(shard1) == 0);
            return 0;
        }

        if (strcmp(mode, "m3_append") == 0) {
            init_cache(cache_dir, YES);
            assert(mtl4_compiler_active == 0);
            assert(atomic_load(&tail_shard_idx[ARCHIVE_KIND_COMPUTE]) == 0);
            MTLComputePipelineDescriptor *desc2 = [MTLComputePipelineDescriptor new];
            desc2.computeFunction = [lib newFunctionWithName:@"basic2"];
            enqueue_archive_add(ARCHIVE_KIND_COMPUTE, ^(id<MTLBinaryArchive> a, NSString *p) {
                (void)p;
                [a addComputePipelineFunctionsWithDescriptor:desc2 error:nil];
            });
            flush_all_archives();
            NSString *shard0 = archive_shard_path(ARCHIVE_KIND_COMPUTE, 0);
            NSString *shard1 = archive_shard_path(ARCHIVE_KIND_COMPUTE, 1);
            assert(file_size_bytes(shard0) > 0);
            assert(file_size_bytes(shard1) == 0);
            MTLBinaryArchiveDescriptor *bd = [MTLBinaryArchiveDescriptor new];
            bd.url = [NSURL fileURLWithPath:shard0];
            id<MTLBinaryArchive> check_a = [device newBinaryArchiveWithDescriptor:bd error:&err];
            assert(check_a != nil);
            MTLComputePipelineDescriptor *d1 = [MTLComputePipelineDescriptor new];
            d1.computeFunction = [lib newFunctionWithName:@"basic"];
            d1.binaryArchives = @[check_a];
            MTLComputePipelineDescriptor *d2 = [MTLComputePipelineDescriptor new];
            d2.computeFunction = [lib newFunctionWithName:@"basic2"];
            d2.binaryArchives = @[check_a];
            assert([device newComputePipelineStateWithDescriptor:d1 options:MTLPipelineOptionFailOnBinaryArchiveMiss reflection:nil error:&err] != nil);
            assert([device newComputePipelineStateWithDescriptor:d2 options:MTLPipelineOptionFailOnBinaryArchiveMiss reflection:nil error:&err] != nil);
            return 0;
        }

        if (strcmp(mode, "m3_preserve") == 0) {
            init_cache(cache_dir, YES);
            const char *asked = getenv("WINMAC_METAL_MTL4_COMPILER");
            if (asked && !strcmp(asked, "0")) assert(mtl4_compiler_active == 0);
            // Apple families 9 and 10 move to Metal 4 where they can; families 7 and 8 keep the warm Metal 3 archive.
            else if (gpu_family >= 1009) assert(mtl4_compiler_active == mtl4_compiler_enabled());
            else assert(mtl4_compiler_active == 0);
            return 0;
        }

#if WINMAC_HAVE_MTL4
        if (@available(macOS 26.0, *)) {
            if (![device supportsFamily:(MTLGPUFamily)5002]) return 0;

            MTL4LibraryFunctionDescriptor *lf = [MTL4LibraryFunctionDescriptor new];
            lf.library = lib;
            lf.name = @"basic";
            MTL4ComputePipelineDescriptor *d4 = [MTL4ComputePipelineDescriptor new];
            d4.computeFunctionDescriptor = lf;
            MTL4LibraryFunctionDescriptor *lf2 = [MTL4LibraryFunctionDescriptor new];
            lf2.library = lib;
            lf2.name = @"basic2";
            MTL4ComputePipelineDescriptor *d4b = [MTL4ComputePipelineDescriptor new];
            d4b.computeFunctionDescriptor = lf2;

            if (strcmp(mode, "m4_write") == 0) {
                init_cache(cache_dir, YES);
                assert(mtl4_compiler_active == 1);
                int expect_slots = host_is_low_mem(host_physical_mem_bytes(), (u64)device.recommendedMaxWorkingSetSize) ? 2 : 4;
                assert(mtl4_slot_count == expect_slots);
                int slot = mtl4_acquire_slot_rdlock(ARCHIVE_KIND_COMPUTE);
                id<MTL4Compiler> comp = mtl4_compilers[ARCHIVE_KIND_COMPUTE][slot];
                id<MTLComputePipelineState> pso = [comp newComputePipelineStateWithDescriptor:d4 compilerTaskOptions:nil error:&err];
                assert(pso != nil);
                atomic_fetch_add_explicit(&mtl4_slot_dirty[ARCHIVE_KIND_COMPUTE][slot], 1, memory_order_acq_rel);
                pthread_rwlock_unlock(&mtl4_slot_rwlock[ARCHIVE_KIND_COMPUTE][slot]);
                int slot2 = mtl4_acquire_slot_rdlock(ARCHIVE_KIND_COMPUTE);
                assert(slot2 == slot);
                id<MTLComputePipelineState> pso2 = [mtl4_compilers[ARCHIVE_KIND_COMPUTE][slot2] newComputePipelineStateWithDescriptor:d4b compilerTaskOptions:nil error:&err];
                assert(pso2 != nil);
                atomic_fetch_add_explicit(&mtl4_slot_dirty[ARCHIVE_KIND_COMPUTE][slot2], 1, memory_order_acq_rel);
                pthread_rwlock_unlock(&mtl4_slot_rwlock[ARCHIVE_KIND_COMPUTE][slot2]);
                flush_all_archives();
                assert(atomic_load(&archive_shards_written) == 1);
                return 0;
            }

            if (strcmp(mode, "m4_read") == 0) {
                init_cache(cache_dir, NO);
                assert(mtl4_compiler_active == 1);
                assert(atomic_load(&archive_shards_loaded) == 1);
                assert(mtl4_lookup_compute_archive(d4) != nil);
                assert(mtl4_lookup_compute_archive(d4b) != nil);
                return 0;
            }
        }
#endif
    }
    return 0;
}
OBJC

clang -fobjc-arc -DWINMAC_HAVE_MTL4=1 -iquote tools/metal/bridge \
    -framework Foundation -framework Metal "$tmp/check.m" -o "$tmp/check"

WINMAC_METAL_MTL4_COMPILER=0 "$tmp/check" m3 "$tmp" "$REPO"
WINMAC_METAL_MTL4_COMPILER=0 "$tmp/check" m3_append "$tmp" "$REPO"
WINMAC_PREBUILD=1 WINMAC_PREWARM=auto "$tmp/check" m3_preserve "$tmp" "$REPO"
WINMAC_METAL_MTL4_COMPILER=0 WINMAC_PREBUILD=1 WINMAC_PREWARM=auto "$tmp/check" m3_preserve "$tmp" "$REPO"
WINMAC_PREBUILD=1 WINMAC_PREWARM=pipelines "$tmp/check" m4_write "$tmp" "$REPO"
WINMAC_PREBUILD=1 "$tmp/check" m4_write "$tmp2" "$REPO"
"$tmp/check" m4_read "$tmp2" "$REPO"

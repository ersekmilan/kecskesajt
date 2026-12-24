#!/bin/sh
# Two MTLBuffers over the same memory, as title memory often has: is a write through one seen through the other behind
# the barriers the Metal 4 bridge makes (WINMAC_MTL4_ALIAS_VISIBILITY, tools/metal/bridge/mtl4-cmd-submit.h)? The
# reader's caches hold the old values first. Says how often plain Device visibility reads old ones, which depends on
# the chip, and fails when ResourceAlias does. Needs macOS 26 and a Mac with Metal 4; takes about 3 seconds.
set -e
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
cat > "$dir/alias.m" <<'EOF'
#import <Metal/Metal.h>
#include <sys/mman.h>
#include <stdio.h>
enum { W = 512, H = 512, N = W * H, ROUNDS = 24 };
int main(void) { @autoreleasepool {
    if (@available(macOS 26.0, *)) {} else { printf("skipped: needs macOS 26\n"); return 0; }
    id<MTLDevice> d = MTLCreateSystemDefaultDevice(); NSError *e = nil;
    if (![d supportsFamily:MTLGPUFamilyMetal4]) { printf("skipped: no Metal 4\n"); return 0; }
    id<MTLLibrary> l = [d newLibraryWithSource:@"#include <metal_stdlib>\nusing namespace metal;\n"
        "kernel void look(device const uint *b [[buffer(1)]], device uint *r [[buffer(2)]], uint i [[thread_position_in_grid]]) { r[i] = b[i]; }\n"
        "kernel void add(device atomic_uint *a [[buffer(0)]], uint i [[thread_position_in_grid]]) { atomic_fetch_add_explicit(a + i, 1, memory_order_relaxed); }\n"
        "vertex float4 whole(uint i [[vertex_id]]) { return float4(i & 1 ? 3 : -1, i & 2 ? 3 : -1, 0.5, 1); }\n"
        "fragment half4 put(float4 p [[position]], device atomic_uint *a [[buffer(0)]]) {\n"
        "    atomic_fetch_add_explicit(a + uint(p.y) * 512 + uint(p.x), 1, memory_order_relaxed); return half4(0); }\n"
        "fragment half4 get(float4 p [[position]], device const uint *b [[buffer(1)]], device uint *r [[buffer(2)]]) {\n"
        "    uint i = uint(p.y) * 512 + uint(p.x); r[i] = b[i]; return half4(0); }\n" options:nil error:&e];
    id<MTLComputePipelineState> look = [d newComputePipelineStateWithFunction:[l newFunctionWithName:@"look"] error:&e];
    id<MTLComputePipelineState> add = [d newComputePipelineStateWithFunction:[l newFunctionWithName:@"add"] error:&e];
    MTLRenderPipelineDescriptor *pd = [MTLRenderPipelineDescriptor new];
    pd.vertexFunction = [l newFunctionWithName:@"whole"]; pd.fragmentFunction = [l newFunctionWithName:@"put"];
    pd.colorAttachments[0].pixelFormat = MTLPixelFormatRGBA8Unorm;
    id<MTLRenderPipelineState> put = [d newRenderPipelineStateWithDescriptor:pd error:&e];
    pd.fragmentFunction = [l newFunctionWithName:@"get"];
    id<MTLRenderPipelineState> get = [d newRenderPipelineStateWithDescriptor:pd error:&e];
    MTLTextureDescriptor *td = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm width:W height:H mipmapped:NO];
    td.usage = MTLTextureUsageRenderTarget; td.storageMode = MTLStorageModePrivate;
    id<MTLTexture> target = [d newTextureWithDescriptor:td];
    if (!look || !add || !put || !get || !target) { printf("setup: %s\n", e.localizedDescription.UTF8String ?: "?"); return 1; }
    const char *order[3] = { "compute writes, compute reads        ", "a pixel program writes, compute reads", "a pixel program writes, another reads" };
    int failed = 0;
    for (int kind = 0; kind < 3; kind++) for (int alias = 0; alias < 2; alias++) {
        MTLResourceOptions o = MTLResourceStorageModeShared | MTLResourceHazardTrackingModeUntracked;
        void *m = mmap(0, N * 4, PROT_READ | PROT_WRITE, MAP_ANON | MAP_PRIVATE, -1, 0);
        id<MTLBuffer> a = [d newBufferWithBytesNoCopy:m length:N * 4 options:o deallocator:nil];
        id<MTLBuffer> b = [d newBufferWithBytesNoCopy:m length:N * 4 options:o deallocator:nil];
        id<MTLBuffer> seen = [d newBufferWithLength:N * 4 options:o];
        id<MTL4CommandQueue> q = [d newMTL4CommandQueue]; id<MTL4CommandAllocator> al = [d newCommandAllocator];
        id<MTL4CommandBuffer> cb = [d newCommandBuffer];
        id<MTLResidencySet> rs = [d newResidencySetWithDescriptor:[MTLResidencySetDescriptor new] error:&e];
        [rs addAllocation:a]; [rs addAllocation:b]; [rs addAllocation:seen]; [rs addAllocation:target]; [rs commit]; [rs requestResidency];
        [q addResidencySet:rs];
        MTL4ArgumentTableDescriptor *ad = [MTL4ArgumentTableDescriptor new]; ad.maxBufferBindCount = 3;
        id<MTL4ArgumentTable> t = [d newArgumentTableWithDescriptor:ad error:&e];
        [t setAddress:a.gpuAddress atIndex:0]; [t setAddress:b.gpuAddress atIndex:1]; [t setAddress:seen.gpuAddress atIndex:2];
        id<MTLSharedEvent> ev = [d newSharedEvent]; id<MTLFence> f = [d newFence];
        MTL4VisibilityOptions v = MTL4VisibilityOptionDevice | (alias ? MTL4VisibilityOptionResourceAlias : 0);
        MTLStages draws = MTLStageVertex | MTLStageFragment; int old = 0;
        for (unsigned r = 0; r < ROUNDS; r++) {
            for (int i = 0; i < N; i++) ((unsigned *)m)[i] = r;
            [al reset]; [cb beginCommandBufferWithAllocator:al];
            id<MTL4ComputeCommandEncoder> ce = nil; id<MTL4RenderCommandEncoder> re = nil;
#define RUN(p) [ce setComputePipelineState:p]; [ce dispatchThreads:MTLSizeMake(N, 1, 1) threadsPerThreadgroup:MTLSizeMake(64, 1, 1)]
#define COMPUTE() ce = [cb computeCommandEncoder]; [ce setArgumentTable:t]; [ce waitForFence:f beforeEncoderStages:MTLStageDispatch]
#define END_COMPUTE() [ce updateFence:f afterEncoderStages:MTLStageDispatch]; [ce endEncoding]
#define PASS(p, see) { \
    MTL4RenderPassDescriptor *pass = [MTL4RenderPassDescriptor new]; \
    pass.colorAttachments[0].texture = target; pass.colorAttachments[0].loadAction = MTLLoadActionClear; \
    re = [cb renderCommandEncoderWithDescriptor:pass]; [re waitForFence:f beforeEncoderStages:draws]; \
    if (see) [re barrierAfterQueueStages:draws beforeStages:draws visibilityOptions:v]; \
    [re setArgumentTable:t atStages:MTLRenderStageFragment]; [re setRenderPipelineState:p]; \
    [re drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3]; \
    [re updateFence:f afterEncoderStages:draws]; [re endEncoding]; }
            // The reader fills its caches, the writer adds one, the reader looks again.
            if (kind == 0) {
                COMPUTE(); RUN(look);
                [ce barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageDispatch visibilityOptions:MTL4VisibilityOptionDevice];
                RUN(add);
                [ce barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageDispatch visibilityOptions:v];
                RUN(look); END_COMPUTE();
            } else if (kind == 1) {
                COMPUTE(); RUN(look); END_COMPUTE();
                PASS(put, 0);
                COMPUTE(); [ce barrierAfterQueueStages:MTLStageDispatch | draws beforeStages:MTLStageDispatch visibilityOptions:v];
                RUN(look); END_COMPUTE();
            } else { PASS(get, 0); PASS(put, 0); PASS(get, 1); }
            [cb endCommandBuffer]; [q commit:&cb count:1];
            [q signalEvent:ev value:r + 1]; [ev waitUntilSignaledValue:r + 1 timeoutMS:5000];
            for (int i = 0; i < N; i++) if (((unsigned *)seen.contents)[i] != r + 1) { old++; break; }
        }
        printf("%s: %-22s old values in %2d of %d rounds\n", order[kind], alias ? "Device | ResourceAlias" : "Device alone",
               old, ROUNDS);
        failed |= alias && old;
        munmap(m, N * 4);
    }
    return failed;
} }
EOF
clang -fobjc-arc -O1 -Wno-unguarded-availability-new -framework Foundation -framework Metal "$dir/alias.m" -o "$dir/alias"
"$dir/alias" && echo ok

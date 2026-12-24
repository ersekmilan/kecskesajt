static NSString *const maskSource = @""
    "#include <metal_stdlib>\n"
    "using namespace metal;\n"
    "\n"
    "struct MaskSlot {\n"
    "    ulong address;\n"
    "    texture2d<float,access::read> flags;\n"
    "    ulong metadata;\n"
    "};\n"
    "\n"
    "kernel void maskBounds(device const MaskSlot *heap [[buffer(0)]], constant uint *root [[buffer(2)]],\n"
    "                       device uint4 *result [[buffer(3)]], constant uint &hair [[buffer(4)]],\n"
    "                       uint lane [[thread_index_in_threadgroup]], uint simd [[simdgroup_index_in_threadgroup]],\n"
    "                       uint local [[thread_index_in_simdgroup]]) {\n"
    "    auto flags=heap[(root[5]>>5)+5].flags;\n"
    "    if (flags.get_width()<52 || flags.get_height()<29) {\n"
    "        if (!lane) *result=uint4(104,58,1,2);\n"
    "        return;\n"
    "    }\n"
    "    uint2 end=0;\n"
    "    for (uint index=lane; index<52*29; index+=256) {\n"
    "        uint2 tile=uint2(index%52,index/52);\n"
    "        uint bits=as_type<uint>(flags.read(tile).x);\n"
    "        bool uncertain=(bits&0x7f800000u)==0x7f800000u;\n"
    "        if (uncertain || ((bits>>6)&1)==hair) end=max(end,(tile+1)*2);\n"
    "    }\n"
    "    threadgroup uint2 partial[8];\n"
    "    end=simd_max(end);\n"
    "    if (!local) partial[simd]=end;\n"
    "    threadgroup_barrier(mem_flags::mem_threadgroup);\n"
    "    if (!simd) {\n"
    "        end=simd_max(local<8 ? partial[local] : uint2(0));\n"
    "        if (!local) *result=uint4(end.x,max(end.y,1u),1,uint(all(end==uint2(104,58))));\n"
    "    }\n"
    "}\n"
    ;

static id<MTLComputePipelineState> maskPipeline;
static _Atomic uint64_t maskHandles[2], maskCounts[2][3];
static _Atomic unsigned maskMisses[2], maskPause[2];

static BOOL maskProbe(uint32_t hair)
{
    unsigned left=atomic_load(&maskPause[hair]);
    while (left) {
        if (atomic_compare_exchange_weak(&maskPause[hair],&left,left-1)) return NO;
    }
    return YES;
}

static void maskFeedback(uint32_t hair, unsigned groups)
{
    if (groups<=104*58/2) {
        atomic_store(&maskMisses[hair],0);
    } else if (atomic_fetch_add(&maskMisses[hair],1)>=2) {
        atomic_store(&maskMisses[hair],0);
        atomic_store(&maskPause[hair],60);
    }
}

static void maskPrepare(id<MTLDevice> gpu, uint64_t handle, uint64_t hash)
{
    if (hash!=0x79cff452a9d03aefull && hash!=0x62263841688637baull) return;
    static dispatch_once_t once;
    dispatch_once(&once,^{
        MTLCompileOptions *options=[MTLCompileOptions new];
        options.mathMode=MTLMathModeSafe;
        NSError *error=nil;
        id<MTLLibrary> library=[gpu newLibraryWithSource:maskSource options:options error:&error];
        id<MTLFunction> function=[library newFunctionWithName:@"maskBounds"];
        if (function) maskPipeline=[gpu newComputePipelineStateWithFunction:function error:&error];
        if (maskPipeline.threadExecutionWidth!=32 || maskPipeline.maxTotalThreadsPerThreadgroup<256) maskPipeline=nil;
        fprintf(stderr,"mask27: pipeline=%d %s\n",maskPipeline!=nil,error.localizedDescription.UTF8String ?: "");
    });
    if (maskPipeline) atomic_store(&maskHandles[hash==0x62263841688637baull],handle);
}

static void maskRelease(uint64_t handle)
{
    for (unsigned index=0; index<2; index++) {
        uint64_t expected=handle;
        if (atomic_load(&maskHandles[index])==handle)
            atomic_compare_exchange_strong(&maskHandles[index],&expected,0);
    }
}

static BOOL maskEligible(const uint64_t *args, id<MTLBuffer> heap, uint32_t hair)
{
    if (!args[0] || args[0]!=atomic_load(&maskHandles[hair]) || !args[1] || !args[3] || args[4]!=48 ||
        args[5]!=104 || args[6]!=58 || args[7]!=1 || args[8]!=(hair ? 8 : 4) || args[9]!=8 || args[10]!=1 ||
        heap.storageMode!=MTLStorageModeShared) return NO;
    uint32_t table;
    memcpy(&table,(const uint8_t *)(uintptr_t)args[3]+20,4);
    NSUInteger start=table/32;
    if ((table&31) || start>2097151-14 || start+14>=heap.length/24) return NO;
    const uint64_t *entries=(const uint64_t *)heap.contents+start*3;
    uint64_t flags=entries[5*3+1];
    return flags && !entries[5*3] && !entries[5*3+2] &&
        flags!=entries[12*3+1] && flags!=entries[13*3+1] && flags!=entries[14*3+1];
}

static id<MTLBuffer> maskEncode(id<MTLCommandBuffer> commands, id<MTLComputeCommandEncoder> encoder,
                                id<MTLComputePipelineState> original, uint32_t hair, BOOL adaptive)
{
    id<MTLBuffer> route=[commands.device newBufferWithLength:16 options:MTLResourceStorageModeShared];
    if (!route || !maskPipeline) return nil;
    [commands addCompletedHandler:^(id<MTLCommandBuffer> done) {
        if (done.status!=MTLCommandBufferStatusCompleted) return;
        const uint32_t *grid=route.contents;
        unsigned kind=grid[3];
        if (kind>2) return;
        if (adaptive) maskFeedback(hair,grid[0]*grid[1]);
        uint64_t count=atomic_fetch_add(&maskCounts[hair][kind],1)+1;
        if (!(count&(count-1))) fprintf(stderr,"mask27: %s %s=%llu grid=%ux%u\n",hair?"hair":"nohair",
            kind==0?"trim":kind==1?"full":"extent",count,grid[0],grid[1]);
    }];
    [encoder memoryBarrierWithScope:MTLBarrierScopeBuffers|MTLBarrierScopeTextures];
    [encoder setComputePipelineState:maskPipeline];
    [encoder setBuffer:route offset:0 atIndex:3];
    [encoder setBytes:&hair length:4 atIndex:4];
    [encoder dispatchThreadgroups:MTLSizeMake(1,1,1) threadsPerThreadgroup:MTLSizeMake(256,1,1)];
    [encoder memoryBarrierWithScope:MTLBarrierScopeBuffers];
    [encoder setComputePipelineState:original];
    [encoder dispatchThreadgroupsWithIndirectBuffer:route indirectBufferOffset:0 threadsPerThreadgroup:MTLSizeMake(hair?8:4,8,1)];
    return route;
}

static BOOL maskDispatch(id<MTLCommandBuffer> commands, id<MTLComputeCommandEncoder> encoder,
                         id<MTLComputePipelineState> original, id<MTLBuffer> heap, const uint64_t *args)
{
    uint32_t hair=args[0]==atomic_load(&maskHandles[1]);
    return maskEligible(args,heap,hair) && maskProbe(hair) && maskEncode(commands,encoder,original,hair,YES)!=nil;
}

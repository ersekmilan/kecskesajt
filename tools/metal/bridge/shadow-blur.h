static NSString *const shadowSource = @""
    "#include <metal_stdlib>\n"
    "using namespace metal;\n"
    "\n"
    "struct ShadowInput {\n"
    "    ulong address;\n"
    "    texture2d<float> image;\n"
    "    ulong metadata;\n"
    "};\n"
    "struct ShadowOutput {\n"
    "    ulong address;\n"
    "    texture2d<float,access::write> image;\n"
    "    ulong metadata;\n"
    "};\n"
    "struct ShadowParams {\n"
    "    device const float *data;\n"
    "    ulong view, length;\n"
    "};\n"
    "\n"
    "kernel void shadowPair(device const ShadowInput *heap [[buffer(0)]], constant uint *root [[buffer(2)]],\n"
    "                       device const ShadowOutput *outputs [[buffer(5)]], device const ShadowParams *constants [[buffer(6)]],\n"
    "                       device uint4 *route [[buffer(3)]], constant uint &vertical [[buffer(4)]],\n"
    "                       uint2 threadPos [[thread_position_in_grid]]) {\n"
    "    uint slot=root[5]>>5;\n"
    "    auto input=heap[slot].image;\n"
    "    auto output=outputs[slot+1].image;\n"
    "    auto params=constants+((root[4]>>5)+101);\n"
    "    uint reason=0;\n"
    "    float radius=0, scale=0;\n"
    "    uint4 seen=0;\n"
    "    if (params->length<1092 || !params->data) reason=1;\n"
    "    else {\n"
    "        radius=params->data[271];\n"
    "        scale=params->data[272];\n"
    "        seen=uint4(input.get_width()<<16|input.get_height(),output.get_width()<<16|output.get_height(),\n"
    "                   input.get_num_mip_levels(),slot);\n"
    "        // The original samples at the target's texel centres in normalized coordinates, so a 512x512\n"
    "        // source (the game's vertical pass) takes the same taps: each one a filtered 2x2 average.\n"
    "        uint side=input.get_width();\n"
    "        if ((side!=256 && side!=512) || input.get_height()!=side || output.get_width()!=256 ||\n"
    "            output.get_height()!=256 || input.get_num_mip_levels()!=1) reason=2;\n"
    "        else if (scale!=1.0f/512.0f || !(radius>=1 && radius<=16) || floor(radius*2)!=radius*2) reason=3;\n"
    "    }\n"
    "    if (all(threadPos==0)) {\n"
    "        route[0]=uint4(reason ? 32 : 0,32,1,reason);\n"
    "        route[1]=seen;\n"
    "    }\n"
    "    if (reason) return;\n"
    "    uint2 step=vertical ? uint2(0,1) : uint2(1,0);\n"
    "    uint2 pos=threadPos+step*threadPos;\n"
    "    float3 first=0, second=0;\n"
    "    float total=0;\n"
    "    constexpr sampler linearEdge(coord::normalized,address::clamp_to_edge,filter::linear);\n"
    "    for (uint tap=1; tap<=uint(2*radius); tap++) {\n"
    "        float offset=float(tap)-radius;\n"
    "        float2 uv=(float2(pos)+0.5f+float2(step)*offset)/256.0f;\n"
    "        float3 value=input.sample(linearEdge,uv,level(0)).xyz;\n"
    "        float weight=radius-abs(offset);\n"
    "        first=fma(float3(weight),value,first);\n"
    "        second=fma(float3(radius-abs(offset-1)),value,second);\n"
    "        total+=weight;\n"
    "    }\n"
    "    float factor=1.0f/total;\n"
    "    output.write(float4(first*factor,0),pos);\n"
    "    output.write(float4(second*factor,0),pos+step);\n"
    "}\n"
    ;

static id<MTLComputePipelineState> shadowPipeline;
static _Atomic uint64_t shadowHandles[2], shadowCounts[5];
// An incompatible texture often persists for a whole scene. Keep each axis
// independent so a rejected vertical pass cannot suppress horizontal work.
static _Atomic unsigned shadowMisses[2], shadowPause[2];

static inline BOOL shadowProbe(unsigned axis)
{
    unsigned left=atomic_load(&shadowPause[axis]);
    while (left) {
        if (atomic_compare_exchange_weak(&shadowPause[axis],&left,left-1)) return NO;
    }
    return YES;
}

static void shadowFeedback(unsigned axis, uint32_t reason)
{
    if (reason!=2) {
        atomic_store(&shadowMisses[axis],0);
    } else if (atomic_fetch_add(&shadowMisses[axis],1)>=2) {
        atomic_store(&shadowMisses[axis],0);
        atomic_store(&shadowPause[axis],60);
        static _Atomic uint64_t pauses[2];
        uint64_t count=atomic_fetch_add(&pauses[axis],1)+1;
        if (!(count&(count-1))) fprintf(stderr,"shadow26: %s pauses=%llu\n",axis?"vertical":"horizontal",count);
    }
}

static void shadowPrepare(id<MTLDevice> gpu, uint64_t handle, uint64_t hash)
{
    if (hash!=0x44a3ac0f2cbcd297ull && hash!=0x8fc77a7b0f9d3c54ull) return;
    static dispatch_once_t once;
    dispatch_once(&once,^{
        MTLCompileOptions *options=[MTLCompileOptions new];
        options.mathMode=MTLMathModeSafe;
        NSError *error=nil;
        id<MTLLibrary> library=[gpu newLibraryWithSource:shadowSource options:options error:&error];
        id<MTLFunction> function=[library newFunctionWithName:@"shadowPair"];
        if (function) shadowPipeline=[gpu newComputePipelineStateWithFunction:function error:&error];
        fprintf(stderr,"shadow26: pipeline=%d %s\n",shadowPipeline!=nil,error.localizedDescription.UTF8String ?: "");
    });
    if (shadowPipeline) atomic_store(&shadowHandles[hash==0x8fc77a7b0f9d3c54ull],handle);
}

static void shadowRelease(uint64_t handle)
{
    for (int axis=0; axis<2; axis++) {
        uint64_t expected=handle;
        if (atomic_load(&shadowHandles[axis])==handle)
            atomic_compare_exchange_strong(&shadowHandles[axis],&expected,0);
    }
}

static BOOL shadowEligible(const uint64_t *args, id<MTLBuffer> heap)
{
    if (!args[3] || args[4]!=40 || args[5]!=32 || args[6]!=32 || args[7]!=1 ||
        args[8]!=8 || args[9]!=8 || args[10]!=1 || heap.storageMode!=MTLStorageModeShared) return NO;
    uint64_t words[5];
    memcpy(words,(const void *)(uintptr_t)args[3],sizeof words);
    uint32_t params=(uint32_t)words[2], images=words[2]>>32;
    if ((params|images)&31 || params/32>2097151-101 || images/32>=2097151 || !words[4]) return NO;
    NSUInteger config=params/32+101, input=images/32;
    if (MAX(config,input+1)>=heap.length/24 || config==input || config==input+1) return NO;
    const uint64_t *entries=heap.contents;
    return entries[config*3] && !(entries[config*3]&3) && entries[config*3+2]>=1092 &&
        entries[input*3+1] && entries[input*3+4] && entries[input*3+1]!=entries[input*3+4] &&
        !entries[input*3+2] && !entries[input*3+5];
}

static id<MTLBuffer> shadowEncode(id<MTLCommandBuffer> commands, id<MTLComputeCommandEncoder> encoder,
                                 id<MTLComputePipelineState> original, id<MTLBuffer> heap, uint32_t vertical)
{
    id<MTLBuffer> route=[commands.device newBufferWithLength:32 options:MTLResourceStorageModeShared];
    if (!route || !shadowPipeline) return nil;
    [commands addCompletedHandler:^(id<MTLCommandBuffer> done) {
        if (done.status!=MTLCommandBufferStatusCompleted) return;
        uint32_t reason=((const uint32_t *)route.contents)[3];
        if (reason>3) return;
        shadowFeedback(vertical,reason);
        if (reason==2) {
            // Name the textures that were refused: the first few distinct sizes on each axis.
            const uint32_t *seen=(const uint32_t *)route.contents+4;
            static _Atomic uint64_t last[2];
            static _Atomic unsigned said[2];
            uint64_t key=((uint64_t)seen[0]<<32|seen[1])^((uint64_t)seen[2]<<56);
            if (atomic_exchange(&last[vertical],key)!=key && atomic_fetch_add(&said[vertical],1)<16)
                fprintf(stderr,"shadow26: %s extent input=%ux%u mips=%u output=%ux%u slot=%u\n",vertical?"vertical":"horizontal",
                        seen[0]>>16,seen[0]&65535,seen[2],seen[1]>>16,seen[1]&65535,seen[3]);
        }
        unsigned index=reason ? reason+1 : vertical;
        uint64_t count=atomic_fetch_add(&shadowCounts[index],1)+1;
        const char *names[]={"horizontal","vertical","params","extent","filter"};
        if (!(count&(count-1))) fprintf(stderr,"shadow26: %s=%llu\n",names[index],count);
    }];
    MTLSize threads=MTLSizeMake(8,8,1);
    [encoder memoryBarrierWithScope:MTLBarrierScopeBuffers|MTLBarrierScopeTextures];
    [encoder setComputePipelineState:shadowPipeline];
    [encoder setBuffer:route offset:0 atIndex:3];
    [encoder setBytes:&vertical length:4 atIndex:4];
    [encoder setBuffer:heap offset:0 atIndex:5];
    [encoder setBuffer:heap offset:0 atIndex:6];
    [encoder dispatchThreadgroups:MTLSizeMake(vertical?32:16,vertical?16:32,1) threadsPerThreadgroup:threads];
    [encoder memoryBarrierWithScope:MTLBarrierScopeBuffers|MTLBarrierScopeTextures];
    [encoder setComputePipelineState:original];
    [encoder dispatchThreadgroupsWithIndirectBuffer:route indirectBufferOffset:0 threadsPerThreadgroup:threads];
    [encoder memoryBarrierWithScope:MTLBarrierScopeBuffers|MTLBarrierScopeTextures];
    return route;
}

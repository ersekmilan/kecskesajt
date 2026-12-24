typedef struct {
    uint64_t address, view, length;
} MM25Slot;

typedef struct {
    __strong id<MTLCommandBuffer> owner;
    __strong id<MTLBuffer> routes;
    __strong NSMutableArray *heldViews;
    NSUInteger used;
} MM25Batch;

static NSMapTable<NSNumber *,id<MTLTexture>> *mm25Views;
static id<MTLComputePipelineState> mm25Pipeline;
static _Atomic uint64_t mm25Handle;
static _Atomic uint64_t mm25Counts[9];

static BOOL mm25Enabled(void)
{
    static dispatch_once_t once;
    static BOOL enabled;
    dispatch_once(&once,^{
        const char *value=getenv("WINMAC_REPLAY_MIXED");
        enabled=value && !strcmp(value,"1");
        if (enabled) mm25Views=[NSMapTable strongToWeakObjectsMapTable];
    });
    return enabled;
}

static void mm25Remember(id<MTLTexture> view)
{
    if (mm25Enabled() && view.pixelFormat==MTLPixelFormatRGBA16Float && view.buffer) {
        @synchronized(mm25Views) {
            [mm25Views setObject:view forKey:@(view.gpuResourceID._impl)];
        }
    }
}

static void mm25Prepare(id<MTLDevice> gpu, NSString *source, uint64_t handle)
{
    static dispatch_once_t once;
    dispatch_once(&once,^{
        MTLCompileOptions *options=[MTLCompileOptions new];
        if (@available(macOS 15.0,*)) options.mathMode=MTLMathModeSafe;
        NSError *error=nil;
        id<MTLLibrary> library=[gpu newLibraryWithSource:source options:options error:&error];
        id<MTLFunction> function=[library newFunctionWithName:@"guarded_matrix"];
        if (function) mm25Pipeline=mmPipeline(function,NO);
        fprintf(stderr,"matmul25: mixed pipeline=%d %s\n",mm25Pipeline!=nil,error.localizedDescription.UTF8String ?: "");
    });
    if (mm25Pipeline) atomic_store(&mm25Handle,handle);
}

static BOOL mm25Note(unsigned reason)
{
    static const char *names[]={"native","snapshot","format","shape","range","root","view","alias","scratch"};
    if (reason>=9) return NO;
    uint64_t count=atomic_fetch_add(&mm25Counts[reason],1)+1;
    if (!(count&(count-1))) fprintf(stderr,"matmul25: %s=%llu\n",names[reason],count);
    return NO;
}

static BOOL mm25Overlap(uint64_t first, uint64_t size, uint64_t second, uint64_t length)
{
    return first<=second ? second-first<size : first-second<length;
}

static BOOL mm25Encode(MM25Batch *batch, id<MTLCommandBuffer> commands, id<MTLComputeCommandEncoder> encoder,
                       id<MTLComputePipelineState> original, id<MTLBuffer> heap, const void *root, MTLSize grid)
{
    uint64_t words[5];
    memcpy(words,root,sizeof words);
    uint32_t table=(uint32_t)words[2];
    NSUInteger start=table/32;
    if (!mm25Pipeline || !words[4] || (words[4]&3) || (table&31) || start>2097151-3 ||
        heap.storageMode!=MTLStorageModeShared || heap.length<(start+4)*sizeof(MM25Slot)) return mm25Note(5);
    MM25Slot slots[4];
    memcpy(slots,(const MM25Slot *)heap.contents+start,sizeof slots);
    if (!slots[3].address || (slots[3].address&3) || slots[3].length<32 || slots[3].length>UINT32_MAX)
        return mm25Note(5);
    id<MTLTexture> views[3];
    @synchronized(mm25Views) {
        for (unsigned index=0; index<3; index++) views[index]=[mm25Views objectForKey:@(slots[index].view)];
    }
    for (unsigned index=0; index<3; index++) {
        id<MTLTexture> view=views[index];
        uint64_t length=(uint32_t)slots[index].length;
        if (!view || !length || (slots[index].address&15) || (slots[index].length&0x7fffffff00000000ull) ||
            view.buffer.gpuAddress+view.bufferOffset!=slots[index].address || view.width*8!=length)
            return mm25Note(6);
        if (index!=1 && mm25Overlap(slots[index].address,length,slots[1].address,(uint32_t)slots[1].length))
            return mm25Note(7);
    }
    for (unsigned index=0; index<3; index+=2) {
        if (views[index].buffer.storageMode==MTLStorageModeShared && views[1].buffer.storageMode==MTLStorageModeShared &&
            mm25Overlap((uintptr_t)views[index].buffer.contents+views[index].bufferOffset,(uint32_t)slots[index].length,
                        (uintptr_t)views[1].buffer.contents+views[1].bufferOffset,(uint32_t)slots[1].length))
            return mm25Note(7);
    }
    if (mm25Overlap(slots[1].address,(uint32_t)slots[1].length,slots[3].address,32) ||
        mm25Overlap(slots[1].address,(uint32_t)slots[1].length,words[4]+start*4,12) ||
        mm25Overlap(slots[1].address,(uint32_t)slots[1].length,heap.gpuAddress,heap.length)) return mm25Note(7);
    if (batch->owner!=commands) {
        id<MTLBuffer> routes=[commands.device newBufferWithLength:1024 options:MTLResourceStorageModeShared];
        if (!routes) return mm25Note(8);
        memset(routes.contents,0,routes.length);
        batch->owner=commands;
        batch->routes=routes;
        batch->used=0;
        NSMutableArray *heldViews=[NSMutableArray array];
        batch->heldViews=heldViews;
        [commands addCompletedHandler:^(id<MTLCommandBuffer> done) {
            [heldViews removeAllObjects];
            if (done.status!=MTLCommandBufferStatusCompleted) return;
            const uint32_t *values=routes.contents;
            for (NSUInteger index=0; index<64 && values[index*4+2]; index++)
                mm25Note(values[index*4+3]);
        }];
    }
    if (batch->used>=64) return mm25Note(8);
    for (unsigned index=0; index<3; index++) [batch->heldViews addObject:views[index]];
    NSUInteger offset=16*batch->used++;
    MTLSize threads=MTLSizeMake(16,16,1);
    [encoder memoryBarrierWithScope:MTLBarrierScopeBuffers|MTLBarrierScopeTextures];
    [encoder setComputePipelineState:mm25Pipeline];
    [encoder setBuffer:batch->routes offset:offset atIndex:3];
    [encoder setBytes:slots length:sizeof slots atIndex:4];
    const NSUInteger indices[]={6,7,5};
    for (unsigned index=0; index<3; index++)
        [encoder setBuffer:views[index].buffer offset:views[index].bufferOffset atIndex:indices[index]];
    [encoder dispatchThreadgroups:grid threadsPerThreadgroup:threads];
    [encoder memoryBarrierWithScope:MTLBarrierScopeBuffers|MTLBarrierScopeTextures];
    [encoder setComputePipelineState:original];
    [encoder dispatchThreadgroupsWithIndirectBuffer:batch->routes indirectBufferOffset:offset threadsPerThreadgroup:threads];
    [encoder memoryBarrierWithScope:MTLBarrierScopeBuffers|MTLBarrierScopeTextures];
    return YES;
}

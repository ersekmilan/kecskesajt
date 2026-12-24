typedef struct {
    uint64_t address, view, metadata;
} MatrixDescriptor;

static id<MTLComputePipelineState> originalPipeline(id<MTLDevice> gpu)
{
    NSString *path=NSProcessInfo.processInfo.environment[@"WINMAC_REPLAY_METALLIB"];
    check(path.length>0,@"Missing converted MatMul library");
    NSError *error=nil;
    id<MTLLibrary> library=[gpu newLibraryWithURL:[NSURL fileURLWithPath:path] error:&error];
    check(library!=nil,error.description);
    check(library.functionNames.count==1,@"Expected one MatMul entry point");
    id<MTLFunction> function=[library newFunctionWithName:library.functionNames.firstObject];
    check(function.functionType==MTLFunctionTypeKernel,@"Expected a compute function");
    id<MTLComputePipelineState> pipeline=mmPipeline(function,NO);
    check(pipeline!=nil,@"Cannot create fixed 16x16 MatMul pipeline");
    return pipeline;
}

static NSDictionary *originalBindings(id<MTLDevice> gpu, NSDictionary *inputs, id<MTLBuffer> product, NSData *params)
{
    NSUInteger segments=params.length/32;
    id<MTLBuffer> constants=[gpu newBufferWithBytes:params.bytes length:params.length options:MTLResourceStorageModeShared];
    id<MTLBuffer> heap=[gpu newBufferWithLength:(1+4*segments)*sizeof(MatrixDescriptor) options:MTLResourceStorageModeShared];
    id<MTLBuffer> formats=[gpu newBufferWithLength:(1+4*segments)*4 options:MTLResourceStorageModeShared];
    id<MTLBuffer> samplers=[gpu newBufferWithLength:256 options:MTLResourceStorageModeShared];
    check(constants && heap && formats && samplers,@"Cannot allocate MatMul descriptors");
    MatrixDescriptor *entries=heap.contents;
    uint32_t *stride=formats.contents;
    NSArray *buffers=@[inputs[@"right"],product,inputs[@"left"]];
    NSMutableArray *views=[NSMutableArray array];
    for (NSUInteger slot=0; slot<3; slot++) {
        id<MTLBuffer> buffer=buffers[slot];
        MTLTextureDescriptor *desc=[MTLTextureDescriptor textureBufferDescriptorWithPixelFormat:MTLPixelFormatRGBA16Float
            width:buffer.length/8 resourceOptions:buffer.resourceOptions usage:MTLTextureUsageShaderRead|MTLTextureUsageShaderWrite];
        id<MTLTexture> view=[buffer newTextureWithDescriptor:desc offset:0 bytesPerRow:buffer.length];
        check(view!=nil,@"Cannot create RGBA16Float buffer view");
        mm25Remember(view);
        [views addObject:view];
        for (NSUInteger segment=0; segment<segments; segment++) {
            NSUInteger index=1+4*segment+slot;
            entries[index]=(MatrixDescriptor){buffer.gpuAddress,view.gpuResourceID._impl,(1ull<<63)|buffer.length};
            stride[index]=8;
        }
    }
    for (NSUInteger segment=0; segment<segments; segment++)
        entries[4+4*segment]=(MatrixDescriptor){constants.gpuAddress+32*segment,0,32};
    return @{@"constants":constants,@"heap":heap,@"formats":formats,@"samplers":samplers,@"views":views,@"buffers":buffers};
}

static void encodeOriginal(id<MTLComputeCommandEncoder> encoder, NSDictionary *bindings, MTLSize grid, NSUInteger segments,
                           MM25Batch *batch, id<MTLCommandBuffer> commands, id<MTLComputePipelineState> original)
{
    id<MTLBuffer> formats=bindings[@"formats"];
    [encoder setBuffer:bindings[@"heap"] offset:0 atIndex:0];
    [encoder setBuffer:bindings[@"samplers"] offset:0 atIndex:1];
    [encoder useResource:formats usage:MTLResourceUsageRead];
    [encoder useResource:bindings[@"constants"] usage:MTLResourceUsageRead];
    for (NSString *key in @[@"buffers",@"views"])
        for (id<MTLResource> resource in bindings[key])
            [encoder useResource:resource usage:MTLResourceUsageRead|MTLResourceUsageWrite];
    for (NSUInteger segment=0; segment<segments; segment++) {
        if (segment) [encoder memoryBarrierWithScope:MTLBarrierScopeBuffers|MTLBarrierScopeTextures];
        uint64_t root[5]={0,0,32*(1+4*segment),0,formats.gpuAddress};
        [encoder setBytes:root length:sizeof root atIndex:2];
        uint64_t args[]={1,1,1,(uintptr_t)root,40,grid.width,grid.height,1,16,16,1};
        if (batch && mmShape(args) && mm25Encode(batch,commands,encoder,original,bindings[@"heap"],root,grid)) continue;
        [encoder dispatchThreadgroups:grid threadsPerThreadgroup:MTLSizeMake(16,16,1)];
    }
}

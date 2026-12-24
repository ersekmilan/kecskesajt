static BOOL exchangeRun(id<MTLCommandQueue> queue,MTLComputePipelineDescriptor *descriptor,
    id<MTLComputePipelineState> original,NSString *path,NSDictionary *sample,id<MTLTexture> flags,
    id<MTLTexture> indices,id<MTLBuffer> heap,id<MTLBuffer> blank,id<MTLBuffer> table,
    const uint64_t *root,int count,NSString *output,BOOL ballot)
{
    id<MTLDevice> gpu=queue.device;
    NSMutableDictionary *pipelines=[NSMutableDictionary dictionary];
    NSArray *names=ballot ? @[@"uniform",@"ballot",@"votes-before",@"votes-after"] : @[@"uniform",@"probe",@"uniform-probe"];
    for (NSString *name in names) {
        NSString *file=[path.stringByDeletingLastPathComponent stringByAppendingPathComponent:[name stringByAppendingString:@".metallib"]];
        NSError *error=nil;
        id<MTLLibrary> library=[gpu newLibraryWithURL:[NSURL fileURLWithPath:file] error:&error];
        check(library && library.functionNames.count==1,error.description ?: @"Invalid exchange library");
        descriptor.computeFunction=[library newFunctionWithName:library.functionNames.firstObject];
        id<MTLComputePipelineState> pipeline=[gpu newComputePipelineStateWithDescriptor:descriptor options:0 reflection:nil error:&error];
        check(pipeline && pipeline.threadExecutionWidth==32,error.description ?: @"Expected a 32-lane SIMD group");
        pipelines[name]=pipeline;
    }
    MTLTextureDescriptor *desc=[MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA32Float
        width:832 height:464 mipmapped:NO];
    desc.storageMode=MTLStorageModeShared;
    desc.usage=MTLTextureUsageShaderWrite;
    id<MTLTexture> target=[gpu newTextureWithDescriptor:desc];
    check(target!=nil,@"Cannot allocate exchange probe");
    MatrixDescriptor *entries=heap.contents;
    entries[14]=(MatrixDescriptor){0,target.gpuResourceID._impl,0};
    MTLRegion screen=MTLRegionMake2D(0,0,832,464);
    MTLRegion volume=MTLRegionMake3D(0,0,0,104,58,1);
    NSMutableData *values=[NSMutableData dataWithLength:104*58*4];
    uint32_t *ids=values.mutableBytes;
    for (unsigned index=0; index<104*58; index++)
        ids[index]=(index%11==7) ? UINT32_MAX : 0x3f800000u+index;
    [indices replaceRegion:volume mipmapLevel:0 slice:0 withBytes:ids bytesPerRow:416 bytesPerImage:416*58];
    __block id<MTLTexture> boundInput=flags;
    void (^encode)(id<MTLCommandBuffer>,id<MTLComputePipelineState>,BOOL)=
        ^(id<MTLCommandBuffer> commands,id<MTLComputePipelineState> state,BOOL bounded) {
            id<MTLComputeCommandEncoder> encoder=[commands computeCommandEncoderWithDispatchType:MTLDispatchTypeConcurrent];
            [encoder setComputePipelineState:state];
            [encoder setBuffer:heap offset:0 atIndex:0];
            [encoder setBuffer:table offset:0 atIndex:1];
            [encoder setBytes:root length:48 atIndex:2];
            [encoder useResource:boundInput usage:MTLResourceUsageRead];
            [encoder useResource:indices usage:MTLResourceUsageRead];
            [encoder useResource:blank usage:MTLResourceUsageRead];
            [encoder useResource:target usage:MTLResourceUsageWrite];
            if (bounded) check(maskEncode(commands,encoder,state,1,NO)!=nil,@"Mask dispatch failed");
            else [encoder dispatchThreadgroups:MTLSizeMake(104,58,1) threadsPerThreadgroup:MTLSizeMake(8,8,1)];
            [encoder endEncoding];
        };
    if (ballot) {
        [indices replaceRegion:volume mipmapLevel:0 slice:0 withBytes:blank.contents bytesPerRow:416 bytesPerImage:416*58];
        return ballotRun(queue,sample,pipelines,target,entries,&boundInput,encode,count,output);
    }
    NSMutableData *expected=[NSMutableData dataWithLength:832*464*16];
    const uint32_t *classification=[sample[@"flags"] bytes];
    unsigned active=0;
    for (unsigned row=0; row<464; row++) for (unsigned col=0; col<832; col++) {
        unsigned index=(row/8)*104+col/8;
        if (!(classification[(row/16)*52+col/16]&64) || ids[index]==UINT32_MAX) continue;
        float *pixel=(float *)expected.mutableBytes+(row*832+col)*4;
        pixel[0]=col/8;
        pixel[1]=row/8;
        memcpy(pixel+2,ids+index,4);
        pixel[3]=1;
        active++;
    }
    NSMutableDictionary *diffs=[NSMutableDictionary dictionary];
    NSData *baseline=nil;
    BOOL match=YES;
    for (NSString *name in @[@"probe",@"uniform-probe",@"bounded-probe"]) {
        NSMutableData *pixels=[NSMutableData dataWithLength:expected.length];
        [target replaceRegion:screen mipmapLevel:0 withBytes:pixels.bytes bytesPerRow:832*16];
        BOOL bounded=[name isEqual:@"bounded-probe"];
        id<MTLCommandBuffer> commands=[queue commandBuffer];
        encode(commands,pipelines[bounded ? @"uniform-probe" : name],bounded);
        finish(commands);
        [target getBytes:pixels.mutableBytes bytesPerRow:832*16 fromRegion:screen mipmapLevel:0];
        if (!baseline) baseline=pixels;
        unsigned changed=0, cpu=0;
        for (NSUInteger pos=0;pos<pixels.length;pos+=16) {
            const uint8_t *actual=(const uint8_t *)pixels.bytes+pos;
            changed+=memcmp(actual,(const uint8_t *)baseline.bytes+pos,16)!=0;
            cpu+=memcmp(actual,(const uint8_t *)expected.bytes+pos,16)!=0;
        }
        match &= !changed && !cpu;
        diffs[name]=@{@"vs_original":@(changed),@"vs_cpu":@(cpu)};
        printf("%s written=%u vs_original=%u vs_cpu=%u\n",name.UTF8String,active,changed,cpu);
    }
    [indices replaceRegion:volume mipmapLevel:0 slice:0 withBytes:blank.contents bytesPerRow:416 bytesPerImage:416*58];
    NSArray *modes=@[@"original",@"uniform",@"bounded27",@"bounded28"];
    NSMutableDictionary *samples=[NSMutableDictionary dictionary], *runs=[NSMutableDictionary dictionary];
    for (NSString *name in modes) samples[name]=[NSMutableArray array];
    for (int iteration=-4; iteration<count; iteration++) {
        for (int turn=0; turn<4; turn++) @autoreleasepool {
            unsigned mode=(iteration+4+turn)%4;
            id<MTLCommandBuffer> commands=[queue commandBuffer];
            encode(commands,(mode&1) ? pipelines[@"uniform"] : original,mode>=2);
            finish(commands);
            if (iteration>=0) [samples[modes[mode]] addObject:@((commands.GPUEndTime-commands.GPUStartTime)*1000)];
        }
    }
    for (NSString *name in modes) {
        runs[name]=v2Summary(samples[name]);
        printf("%s median_ms=%.6f p99_ms=%.6f\n",name.UTF8String,[runs[name][@"gpu_median_ms"] doubleValue],
            [runs[name][@"gpu_p99_ms"] doubleValue]);
    }
    if (output) {
        NSDictionary *report=@{@"device":gpu.name,@"pattern":sample[@"pattern"],@"synthetic":@YES,
            @"scope":@"HairOnly early exits and exchange probes",@"runs":runs,@"probe":diffs,
            @"threads":@(832*464),@"expected_writes":@(active),@"match":@(match)};
        NSData *json=[NSJSONSerialization dataWithJSONObject:report options:NSJSONWritingPrettyPrinted error:nil];
        check([json writeToFile:[output stringByAppendingPathComponent:@"report.json"] options:NSDataWritingWithoutOverwriting error:nil],@"Cannot write exchange report");
    }
    return match;
}

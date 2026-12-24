static void shadowFixture(NSString *path,const char *arg,const char *size)
{
    char *end=NULL;
    float radius=strtof(arg,&end);
    check(end!=arg && !*end && isfinite(radius) && radius>=0 && radius<=32,@"Invalid radius");
    check(replay_outside_tree(path),@"Choose a path outside WinMac");
    // The game also blurs a 512x512 source into the 256x256 target: the same pattern at that size.
    unsigned extent=size ? (unsigned)atoi(size) : 256;
    check(extent==256 || extent==512,@"Invalid input size (256 or 512)");
    NSMutableData *input=[NSMutableData dataWithLength:extent*extent*8];
    __fp16 *values=input.mutableBytes;
    uint32_t seed=26;
    for (unsigned pixel=0; pixel<extent*extent; pixel++) {
        seed=seed*1664525u+1013904223u;
        values[4*pixel]=(seed>>16)/65536.0f;
        values[4*pixel+1]=(pixel%extent<93*extent/256) ? 0 : 1;
        values[4*pixel+2]=(pixel/extent==175*extent/256) ? 4 : (pixel/extent)/(float)extent;
        values[4*pixel+3]=1;
    }
    NSDictionary *record=@{@"kernel":@"density_shadow",@"version":@2,@"synthetic":@YES,@"radius":@(radius),@"input":input,
        @"extent":@(extent)};
    NSData *data=[NSPropertyListSerialization dataWithPropertyList:record format:NSPropertyListBinaryFormat_v1_0 options:0 error:nil];
    check([data writeToFile:path options:NSDataWritingWithoutOverwriting error:nil],@"Cannot write shadow sample");
}

static unsigned shadowExtent(NSDictionary *sample)
{
    return [sample[@"extent"] isKindOfClass:NSNumber.class] ? [sample[@"extent"] unsignedIntValue] : 256;
}

static void shadowValidate(NSDictionary *sample)
{
    unsigned extent=shadowExtent(sample);
    check(extent==256 || extent==512,@"Bad shadow fixture");
    check([sample[@"synthetic"] isEqual:@YES] && [sample[@"radius"] isKindOfClass:NSNumber.class] &&
          [sample[@"radius"] floatValue]>=0 && [sample[@"radius"] floatValue]<=32 &&
          [sample[@"input"] isKindOfClass:NSData.class] && [sample[@"input"] length]==extent*extent*8,@"Bad shadow fixture");
    printf("version=2 synthetic=1 density_shadow %ux%u radius=%g\n",extent,extent,[sample[@"radius"] floatValue]);
}

static BOOL shadowRun(NSDictionary *sample,NSString *axis,int count,NSString *output)
{
    BOOL vertical=[axis isEqual:@"vertical"];
    check(vertical || [axis isEqual:@"horizontal"],@"Invalid shadow axis");
    if (output) check(replay_outside_tree(output) && ![NSFileManager.defaultManager fileExistsAtPath:output] &&
        [NSFileManager.defaultManager createDirectoryAtPath:output withIntermediateDirectories:NO attributes:nil error:nil],@"Choose a new output directory");
    id<MTLDevice> gpu=MTLCreateSystemDefaultDevice();
    id<MTLCommandQueue> queue=[gpu newCommandQueue];
    NSError *error=nil;
    NSString *path=NSProcessInfo.processInfo.environment[@"WINMAC_REPLAY_METALLIB"];
    check(path.length && queue,@"Missing converter output or Metal queue");
    id<MTLLibrary> library=[gpu newLibraryWithURL:[NSURL fileURLWithPath:path] error:&error];
    check(library && library.functionNames.count==1,error.description ?: @"Invalid shadow library");
    id<MTLFunction> function=[library newFunctionWithName:library.functionNames.firstObject];
    id<MTLComputePipelineState> original=[gpu newComputePipelineStateWithFunction:function error:&error];
    check(original!=nil,error.description);
    shadowPrepare(gpu,1,vertical ? 0x8fc77a7b0f9d3c54ull : 0x44a3ac0f2cbcd297ull);
    check(shadowPipeline!=nil,@"Native shadow pipeline unavailable");
    unsigned extent=shadowExtent(sample);
    id<MTLTexture> input=upload(gpu,MTLPixelFormatRGBA16Float,extent,extent,sample[@"input"]);
    MTLTextureDescriptor *desc=[MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA16Float width:256 height:256 mipmapped:NO];
    desc.storageMode=MTLStorageModeShared;
    desc.usage=MTLTextureUsageShaderWrite|MTLTextureUsageShaderRead;
    MTLSamplerDescriptor *filter=[MTLSamplerDescriptor new];
    filter.minFilter=filter.magFilter=MTLSamplerMinMagFilterLinear;
    filter.mipFilter=MTLSamplerMipFilterNearest;
    filter.supportArgumentBuffers=YES;
    id<MTLSamplerState> sampler=[gpu newSamplerStateWithDescriptor:filter];
    id<MTLBuffer> table=[gpu newBufferWithLength:256 options:MTLResourceStorageModeShared];
    id<MTLBuffer> params=[gpu newBufferWithLength:1104 options:MTLResourceStorageModeShared];
    check(params && table && sampler,@"Missing shadow resources");
    ((uint64_t *)table.contents)[0]=sampler.gpuResourceID._impl;
    ((float *)params.contents)[271]=[sample[@"radius"] floatValue];
    ((float *)params.contents)[272]=1.0f/512.0f;
    uint64_t root[5]={0,0,32ull|(128ull<<32),0,table.gpuAddress};
    uint64_t args[]={1,1,1,(uintptr_t)root,40,32,32,1,8,8,1};
    NSArray *modes=@[@"dxil",@"paired"];
    NSMutableDictionary *states=[NSMutableDictionary dictionary], *runs=[NSMutableDictionary dictionary];
    for (NSString *mode in modes) {
        id<MTLTexture> target=[gpu newTextureWithDescriptor:desc];
        id<MTLBuffer> heap=[gpu newBufferWithLength:128*sizeof(MatrixDescriptor) options:MTLResourceStorageModeShared];
        check(target && heap,@"Cannot allocate shadow textures");
        MatrixDescriptor *entries=heap.contents;
        entries[4]=(MatrixDescriptor){0,input.gpuResourceID._impl,0};
        entries[5]=(MatrixDescriptor){0,target.gpuResourceID._impl,0};
        entries[102]=(MatrixDescriptor){params.gpuAddress,0,params.length};
        check(shadowEligible(args,heap),@"Invalid shadow binding");
        states[mode]=@{@"heap":heap,@"target":target,@"times":[NSMutableArray array]};
    }
    int hits=0;
    for (int sampleIndex=-4; sampleIndex<count; sampleIndex++) {
        for (int turn=0; turn<2; turn++) @autoreleasepool {
            NSString *mode=modes[(sampleIndex+4+turn)%2];
            NSDictionary *state=states[mode];
            id<MTLCommandBuffer> commands=[queue commandBuffer];
            id<MTLComputeCommandEncoder> encoder=[commands computeCommandEncoderWithDispatchType:MTLDispatchTypeConcurrent];
            [encoder setComputePipelineState:original];
            [encoder setBuffer:state[@"heap"] offset:0 atIndex:0];
            [encoder setBuffer:table offset:0 atIndex:1];
            [encoder setBytes:root length:sizeof root atIndex:2];
            [encoder useResource:params usage:MTLResourceUsageRead];
            [encoder useResource:input usage:MTLResourceUsageRead];
            [encoder useResource:state[@"target"] usage:MTLResourceUsageWrite];
            id<MTLBuffer> route=nil;
            if ([mode isEqual:@"paired"]) route=shadowEncode(commands,encoder,original,state[@"heap"],vertical);
            if (!route) [encoder dispatchThreadgroups:MTLSizeMake(32,32,1) threadsPerThreadgroup:MTLSizeMake(8,8,1)];
            [encoder endEncoding];
            finish(commands);
            if (sampleIndex>=0) {
                [state[@"times"] addObject:@((commands.GPUEndTime-commands.GPUStartTime)*1000)];
                if (route && ((uint32_t *)route.contents)[0]==0) hits++;
            }
        }
    }
    NSData *baseline=nil;
    NSDictionary *diff=nil;
    for (NSString *mode in modes) {
        NSMutableData *pixels=[NSMutableData dataWithLength:256*256*8];
        id<MTLTexture> texture=states[mode][@"target"];
        [texture getBytes:pixels.mutableBytes bytesPerRow:256*8 fromRegion:MTLRegionMake2D(0,0,256,256) mipmapLevel:0];
        if (!baseline) baseline=pixels;
        else diff=v2Diff(@"shadow",pixels,baseline,MTLPixelFormatRGBA16Float);
        runs[mode]=v2Summary(states[mode][@"times"]);
        printf("%s median_ms=%.6f p99_ms=%.6f\n",mode.UTF8String,[runs[mode][@"gpu_median_ms"] doubleValue],[runs[mode][@"gpu_p99_ms"] doubleValue]);
        if (output) check([pixels writeToFile:[output stringByAppendingPathComponent:[mode stringByAppendingString:@".bin"]]
            options:NSDataWritingWithoutOverwriting error:nil],@"Cannot save shadow output");
    }
    BOOL match=![diff[@"changed"] unsignedIntegerValue];
    printf("%s native=%d fallback=%d changed=%lu/65536 max_abs=%g\n",axis.UTF8String,hits,count-hits,
        [diff[@"changed"] unsignedIntegerValue],[diff[@"max_abs"] doubleValue]);
    if (output) {
        NSDictionary *report=@{@"device":gpu.name,@"runs":runs,@"axis":axis,@"synthetic":@YES,@"radius":sample[@"radius"],
            @"native":@(hits),@"fallback":@(count-hits),@"diff":diff,@"match":@(match)};
        NSData *json=[NSJSONSerialization dataWithJSONObject:report options:NSJSONWritingPrettyPrinted error:nil];
        check([json writeToFile:[output stringByAppendingPathComponent:@"report.json"] options:NSDataWritingWithoutOverwriting error:nil],@"Cannot save shadow report");
    }
    shadowRelease(1);
    return match;
}

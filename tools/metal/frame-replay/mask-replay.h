static void maskFixture(NSString *path, NSString *pattern)
{
    NSArray *patterns=@[@"empty",@"corner",@"center",@"edge",@"scattered",@"full"];
    NSUInteger kind=[patterns indexOfObject:pattern];
    check(kind!=NSNotFound && replay_outside_tree(path),@"Choose a known pattern and a path outside WinMac");
    NSMutableData *data=[NSMutableData dataWithLength:52*29*4];
    uint32_t *tiles=data.mutableBytes;
    for (unsigned row=0; row<29; row++) for (unsigned col=0; col<52; col++) {
        BOOL active=kind==5 || (kind==1 && col<8 && row<6) ||
            (kind==2 && col>=20 && col<32 && row>=9 && row<20) ||
            (kind==3 && row==28 && col==51) || (kind==4 && (row*23+col*17)%13==0);
        tiles[row*52+col]=0x3f800000u | (active ? 64 : 0) | ((col*3+row)&63);
    }
    NSDictionary *fixture=@{@"kernel":@"mask_flags",@"version":@2,@"synthetic":@YES,@"flags":data,@"pattern":pattern};
    NSData *bytes=[NSPropertyListSerialization dataWithPropertyList:fixture format:NSPropertyListBinaryFormat_v1_0 options:0 error:nil];
    check([bytes writeToFile:path options:NSDataWritingWithoutOverwriting error:nil],@"Cannot write mask fixture");
}

static void maskValidate(NSDictionary *sample)
{
    check([sample[@"synthetic"] isEqual:@YES] && [sample[@"pattern"] isKindOfClass:NSString.class] &&
        [sample[@"flags"] isKindOfClass:NSData.class] && [sample[@"flags"] length]==52*29*4,@"Invalid flag texture");
    printf("version=2 synthetic=1 mask_flags 52x29 grid=104x58 pattern=%s\n",[sample[@"pattern"] UTF8String]);
}

static unsigned maskCoverage(id<MTLCommandQueue> queue,id<MTLTexture> flags,NSData *pixels,
                             id<MTLBuffer> route,MTLSize threads,BOOL hair)
{
    NSString *source=@"#include <metal_stdlib>\nusing namespace metal;\n"
        "kernel void mark(texture2d<float,access::read> flags [[texture(0)]],device uint *out [[buffer(0)]],"
        "constant uint &hair [[buffer(1)]],uint2 pos [[thread_position_in_grid]]) {"
        "uint2 tile=pos/uint2(hair?16:8,16);"
        "if (((as_type<uint>(flags.read(tile).x)>>6)&1)==hair) out[pos.y*(hair?832:416)+pos.x]=1;}";
    NSError *error=nil;
    id<MTLLibrary> library=[queue.device newLibraryWithSource:source options:nil error:&error];
    check(library!=nil,error.description);
    id<MTLComputePipelineState> probe=[queue.device newComputePipelineStateWithFunction:[library newFunctionWithName:@"mark"] error:&error];
    check(probe!=nil,error.description);
    uint32_t width=hair?832:416, mode=hair;
    id<MTLBuffer> data=[queue.device newBufferWithLength:width*464*4 options:MTLResourceStorageModeShared];
    check(data!=nil,@"Cannot allocate mask coverage buffer");
    memset(data.contents,0,data.length);
    id<MTLCommandBuffer> commands=[queue commandBuffer];
    id<MTLComputeCommandEncoder> encoder=[commands computeCommandEncoder];
    [encoder setComputePipelineState:probe];
    [encoder setTexture:flags atIndex:0];
    [encoder setBuffer:data offset:0 atIndex:0];
    [encoder setBytes:&mode length:4 atIndex:1];
    [encoder dispatchThreadgroupsWithIndirectBuffer:route indirectBufferOffset:0 threadsPerThreadgroup:threads];
    [encoder endEncoding];
    finish(commands);
    const uint32_t *actual=data.contents, *bits=pixels.bytes;
    unsigned changed=0;
    for (unsigned row=0; row<464; row++) for (unsigned col=0; col<width; col++) {
        BOOL selected=((bits[(row/16)*52+col/(hair?16:8)]>>6)&1)==hair;
        changed+=actual[row*width+col]!=(uint32_t)selected;
    }
    return changed;
}

static BOOL maskRun(NSDictionary *sample,NSString *variant,int count,NSString *output,NSString *mode)
{
    BOOL hair=[variant isEqual:@"hair"];
    check(hair || [variant isEqual:@"nohair"],@"Invalid mask variant");
    if (output) check(replay_outside_tree(output) && ![NSFileManager.defaultManager fileExistsAtPath:output] &&
        [NSFileManager.defaultManager createDirectoryAtPath:output withIntermediateDirectories:NO attributes:nil error:nil],@"Choose a new output directory");
    id<MTLDevice> gpu=MTLCreateSystemDefaultDevice();
    id<MTLCommandQueue> queue=[gpu newCommandQueue];
    NSError *error=nil;
    NSString *path=NSProcessInfo.processInfo.environment[@"WINMAC_REPLAY_METALLIB"];
    check(path.length && queue,@"Missing mask library or Metal queue");
    id<MTLLibrary> library=[gpu newLibraryWithURL:[NSURL fileURLWithPath:path] error:&error];
    check(library && library.functionNames.count==1,error.description ?: @"Invalid mask library");
    MTLComputePipelineDescriptor *descriptor=[MTLComputePipelineDescriptor new];
    descriptor.computeFunction=[library newFunctionWithName:library.functionNames.firstObject];
    MTLSize threads=MTLSizeMake(hair?8:4,8,1);
    if (@available(macOS 26.0,*)) descriptor.requiredThreadsPerThreadgroup=threads;
    descriptor.maxTotalThreadsPerThreadgroup=threads.width*threads.height;
    id<MTLComputePipelineState> original=[gpu newComputePipelineStateWithDescriptor:descriptor options:0 reflection:nil error:&error];
    check(original!=nil,error.description);
    maskPrepare(gpu,1,hair?0x62263841688637baull:0x79cff452a9d03aefull);
    check(maskPipeline!=nil,@"Missing mask bounds kernel");
    id<MTLTexture> flags=upload(gpu,MTLPixelFormatR32Float,52,29,sample[@"flags"]);
    MTLTextureDescriptor *volume=[MTLTextureDescriptor new];
    volume.textureType=MTLTextureType3D;
    volume.pixelFormat=MTLPixelFormatR32Float;
    volume.width=104;
    volume.height=58;
    volume.depth=1;
    volume.storageMode=MTLStorageModeShared;
    volume.usage=MTLTextureUsageShaderRead;
    id<MTLTexture> indices=[gpu newTextureWithDescriptor:volume];
    id<MTLBuffer> blank=[gpu newBufferWithLength:65536 options:MTLResourceStorageModeShared];
    id<MTLBuffer> heap=[gpu newBufferWithLength:512*sizeof(MatrixDescriptor) options:MTLResourceStorageModeShared];
    id<MTLBuffer> table=[gpu newBufferWithLength:256 options:MTLResourceStorageModeShared];
    check(indices && blank && heap && table,@"Mask resources unavailable");
    memset(blank.contents,0,blank.length);
    [indices replaceRegion:MTLRegionMake3D(0,0,0,104,58,1) mipmapLevel:0 slice:0 withBytes:blank.contents bytesPerRow:416 bytesPerImage:416*58];
    MatrixDescriptor *slots=heap.contents;
    for (unsigned index=0; index<512; index++)
        slots[index]=(MatrixDescriptor){blank.gpuAddress,flags.gpuResourceID._impl,blank.length};
    slots[5]=(MatrixDescriptor){0,flags.gpuResourceID._impl,0};
    slots[6]=(MatrixDescriptor){0,indices.gpuResourceID._impl,0};
    for (unsigned index=12; index<=14; index++) slots[index]=(MatrixDescriptor){0,0,0};
    uint64_t root[6]={0,0,256*32,0,blank.gpuAddress,table.gpuAddress};
    uint64_t args[]={1,1,1,(uintptr_t)root,48,104,58,1,threads.width,8,1};
    check(maskEligible(args,heap,hair),@"Rejected mask layout");
    if ([mode isEqual:@"compare-exchange"] || [mode isEqual:@"compare-ballot"]) {
        check(hair,@"SIMD exchange requires HairOnly");
        BOOL matched=exchangeRun(queue,descriptor,original,path,sample,flags,indices,heap,blank,table,root,count,output,[mode isEqual:@"compare-ballot"]);
        maskRelease(1);
        return matched;
    }
    uint32_t width=0,height=1,active=0;
    const uint32_t *pixels=[sample[@"flags"] bytes];
    for (uint32_t row=0; row<58; row++) for (uint32_t col=0; col<104; col++) {
        uint32_t bits=pixels[(row/2)*52+col/2];
        if (((bits>>6)&1)==hair || (bits&0x7f800000u)==0x7f800000u) {
            width=MAX(width,col+1);
            height=MAX(height,row+1);
            active++;
        }
    }
    NSMutableArray *times[3]={[NSMutableArray array],[NSMutableArray array],[NSMutableArray array]};
    unsigned probes=0;
    BOOL match=YES;
    id<MTLBuffer> lastRoute=nil;
    for (int iteration=-3; iteration<count; iteration++) {
        for (unsigned turn=0; turn<3; turn++) @autoreleasepool {
            unsigned candidate=(iteration+3+turn)%3;
            id<MTLCommandBuffer> commands=[queue commandBuffer];
            id<MTLComputeCommandEncoder> encoder=[commands computeCommandEncoderWithDispatchType:MTLDispatchTypeConcurrent];
            [encoder setComputePipelineState:original];
            [encoder setBuffer:heap offset:0 atIndex:0];
            [encoder setBuffer:table offset:0 atIndex:1];
            [encoder setBytes:root length:sizeof root atIndex:2];
            [encoder useResource:flags usage:MTLResourceUsageRead];
            [encoder useResource:indices usage:MTLResourceUsageRead];
            [encoder useResource:blank usage:MTLResourceUsageRead];
            id<MTLBuffer> route=nil;
            if (candidate==1) {
                route=maskEncode(commands,encoder,original,hair,NO);
                check(route!=nil,@"Cannot allocate indirect arguments");
            } else if (candidate==2 && maskDispatch(commands,encoder,original,heap,args)) {
                if (iteration>=0) probes++;
            } else [encoder dispatchThreadgroups:MTLSizeMake(104,58,1) threadsPerThreadgroup:threads];
            [encoder endEncoding];
            finish(commands);
            if (route) {
                lastRoute=route;
                const uint32_t *grid=route.contents;
                match &= grid[0]==width && grid[1]==height && grid[2]==1;
            }
            if (iteration>=0) [times[candidate] addObject:@((commands.GPUEndTime-commands.GPUStartTime)*1000)];
        }
    }
    unsigned missed=maskCoverage(queue,flags,sample[@"flags"],lastRoute,threads,hair);
    match &= missed==0;
    printf("coverage_changed=%u/%u\n",missed,(hair?832:416)*464);
    NSDictionary *base=v2Summary(times[0]), *bounded=v2Summary(times[1]), *adaptive=v2Summary(times[2]);
    printf("adaptive probes=%u/%d median_ms=%.6f\n",probes,count,[adaptive[@"gpu_median_ms"] doubleValue]);
    printf("%s expected=%ux%u active=%u match=%d dxil_ms=%.6f bounded_ms=%.6f\n",variant.UTF8String,width,height,active,match,
           [base[@"gpu_median_ms"] doubleValue],[bounded[@"gpu_median_ms"] doubleValue]);
    if (output) {
        NSDictionary *report=@{@"device":gpu.name,@"variant":variant,@"pattern":sample[@"pattern"],@"synthetic":@YES,
            @"scope":@"dispatch and early exits",@"bounds_match":@(match),@"expected_grid":@[@(width),@(height)],
            @"coverage_changed":@(missed),@"coverage_threads":@((hair?832:416)*464),
            @"active_groups":@(active),@"probes":@(probes),@"runs":@{@"dxil":base,@"bounded":bounded,@"adaptive":adaptive}};
        NSData *json=[NSJSONSerialization dataWithJSONObject:report options:NSJSONWritingPrettyPrinted error:nil];
        check([json writeToFile:[output stringByAppendingPathComponent:@"report.json"] options:NSDataWritingWithoutOverwriting error:nil],@"Cannot write mask report");
    }
    maskRelease(1);
    check(!maskEligible(args,heap,hair),@"Released mask pipeline still selected");
    return match;
}

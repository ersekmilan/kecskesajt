static NSString *const layoutName = @"matmul_aligned_v1";

static NSData *layoutParams(unsigned rows, unsigned inner, unsigned cols)
{
    check(rows && rows<=256 && inner && inner<=1536 && cols && cols<=256 &&
          !((rows|inner|cols)&7), @"Expected aligned M,N in 8..256 and K in 8..1536");
    NSMutableData *data = [NSMutableData data];
    for (unsigned segment=0; segment*256<inner; segment++) {
        uint32_t words[] = {7,9,13,0,rows,inner,cols,segment};
        [data appendBytes:words length:sizeof words];
    }
    return data;
}

static NSData *layoutValues(unsigned elements, uint32_t seed, BOOL wide)
{
    NSMutableData *data = [NSMutableData dataWithLength:2*(elements+8)];
    __fp16 *values = data.mutableBytes;
    for (unsigned index=0; index<data.length/2; index++) {
        seed = seed*1664525u+1013904223u;
        values[index] = wide ? ldexpf(((int)(seed>>8)-8388608)/8388608.0f,(int)((seed>>1)%14)-12) :
                               ((int)(seed>>20)-2048)/4096.0f;
    }
    return data;
}

static NSData *layoutTruth(NSData *left, NSData *right, NSData *initial, NSData *params)
{
    NSMutableData *truth = initial.mutableCopy;
    const uint32_t *words = params.bytes;
    unsigned rows=words[4], inner=words[5], cols=words[6];
    const __fp16 *lhs = (const __fp16 *)left.bytes+8*words[1];
    const __fp16 *rhs = (const __fp16 *)right.bytes+8*words[2];
    __fp16 *out = (__fp16 *)truth.mutableBytes+8*words[0];
    for (unsigned start=0; start<inner; start+=256) {
        for (unsigned row=0; row<rows; row++) for (unsigned col=0; col<cols; col++) {
            __fp16 sum=0;
            for (unsigned base=start; base<MIN(inner,start+256); base+=4) {
                __fp16 pair[2];
                for (unsigned part=0; part<2; part++) {
                    unsigned index=base+2*part;
                    __fp16 odd = lhs[row*inner+index+1]*rhs[(index+1)*cols+col];
                    pair[part] = fmaf(lhs[row*inner+index],rhs[index*cols+col],odd);
                }
                __fp16 delta = pair[0]+pair[1];
                sum += delta;
            }
            out[row*cols+col] += sum;
        }
    }
    return truth;
}

static void layoutFixture(NSString *path, char **dimensions, BOOL wide)
{
    check(replay_outside_tree(path), @"Choose a path outside WinMac");
    unsigned shape[3]={64,520,128};
    if (dimensions) for (int axis=0; axis<3; axis++) {
        const char *arg=dimensions[axis];
        check(*arg && strlen(arg)<=4 && !arg[strspn(arg,"0123456789")], @"Invalid dimension");
        shape[axis]=(unsigned)strtoul(arg,NULL,10);
    }
    unsigned rows=shape[0], inner=shape[1], cols=shape[2];
    NSData *params=layoutParams(rows,inner,cols);
    const uint32_t *words=params.bytes;
    NSData *left=layoutValues(words[1]*8+rows*inner,11,wide);
    NSData *right=layoutValues(words[2]*8+inner*cols,23,wide);
    NSData *initial=layoutValues(words[0]*8+rows*cols,37,wide);
    NSDictionary *fixture=@{@"version":@2,@"kernel":layoutName,@"synthetic":@YES,
        @"threads":@[@16,@16,@1],@"constants":params,@"left":left,@"right":right,
        @"initial":initial,@"wide":@(wide),@"expected":layoutTruth(left,right,initial,params)};
    NSData *data=[NSPropertyListSerialization dataWithPropertyList:fixture format:NSPropertyListBinaryFormat_v1_0 options:0 error:nil];
    check([data writeToFile:path options:NSDataWritingWithoutOverwriting error:nil], @"Cannot write aligned matrix fixture");
}

static void layoutValidate(NSDictionary *frame)
{
    NSData *params=frame[@"constants"];
    check([frame[@"synthetic"] isEqual:@YES] && [frame[@"threads"] isEqual:@[@16,@16,@1]] &&
          [params isKindOfClass:NSData.class] && params.length>=32, @"Invalid aligned matrix metadata");
    const uint32_t *words=params.bytes;
    unsigned rows=words[4], inner=words[5], cols=words[6];
    check([params isEqual:layoutParams(rows,inner,cols)], @"Invalid matrix offsets or segments");
    unsigned product=words[0]*8+rows*cols+8;
    NSDictionary *sizes=@{@"left":@(words[1]*8+rows*inner+8),@"right":@(words[2]*8+inner*cols+8),
                          @"initial":@(product),@"expected":@(product)};
    for (NSString *key in sizes)
        check([frame[key] isKindOfClass:NSData.class] && [frame[key] length]==2*[sizes[key] unsignedIntegerValue],
              @"Invalid aligned matrix payload");
    printf("version=2 synthetic=1 aligned M=%u K=%u N=%u grid=%ux%u segments=%lu\n",
        rows,inner,cols,(rows+63)/64,(cols+63)/64,params.length/32);
}

static NSDictionary *layoutDiff(NSData *actual, NSData *expected, NSData *initial, unsigned offset, unsigned elements)
{
    const __fp16 *values=actual.bytes, *truth=expected.bytes;
    const uint8_t *bytes=actual.bytes, *guards=initial.bytes;
    unsigned changed=0, invalid=0, tail=2*(offset+elements);
    double squared=0, peak=0;
    for (unsigned index=offset; index<offset+elements; index++) {
        changed += memcmp(values+index,truth+index,2)!=0;
        double delta=(double)values[index]-truth[index];
        if (!isfinite(delta)) { invalid++; continue; }
        peak=fmax(peak,fabs(delta));
        squared+=delta*delta;
    }
    BOOL intact=!memcmp(bytes,guards,offset*2) && !memcmp(bytes+tail,guards+tail,actual.length-tail);
    return @{@"changed":@(changed),@"elements":@(elements),@"nonfinite":@(invalid),
             @"max_abs":@(peak),@"rmse":@(sqrt(squared/elements)),@"guards_intact":@(intact)};
}

static BOOL layoutRun(NSDictionary *frame, id<MTLCommandQueue> queue, id<MTLLibrary> library,
                      int count, NSString *output, BOOL compare, BOOL original)
{
    id<MTLDevice> gpu=queue.device;
    NSData *params=frame[@"constants"], *initial=frame[@"initial"];
    const uint32_t *words=params.bytes;
    unsigned rows=words[4], inner=words[5], cols=words[6];
    MTLSize grid=MTLSizeMake((rows+63)/64,(cols+63)/64,1);
    BOOL trial=original && mm25Enabled();
    NSArray *modes=trial ? @[@"dxil",@"preset25",@"reference"] : original ? @[@"dxil",@"half4",@"reference"] :
        compare ? @[@"reference",@"half4",@"simd"] : @[@"reference"];
    NSMutableDictionary *bindings=[NSMutableDictionary dictionary];
    NSUInteger nativeCount=0, fallbackCount=0;
    if (trial) mm25Prepare(gpu,mm25Source,1);
    NSMutableDictionary *inputs=[NSMutableDictionary dictionary], *results=[NSMutableDictionary dictionary];
    for (NSString *key in @[@"left",@"right"]) {
        NSData *data=frame[key];
        id<MTLBuffer> buffer=[gpu newBufferWithBytes:data.bytes length:data.length options:MTLResourceStorageModeShared];
        check(buffer!=nil,@"Cannot allocate matrix inputs");
        inputs[key]=buffer;
    }
    for (NSString *mode in modes) {
        BOOL converted=[mode isEqual:@"dxil"] || [mode isEqual:@"preset25"];
        id<MTLFunction> function=converted ? nil : [library newFunctionWithName:[@"layout_" stringByAppendingString:mode]];
        NSError *error=nil;
        id<MTLComputePipelineState> state=converted ? originalPipeline(gpu) :
            [gpu newComputePipelineStateWithFunction:function error:&error];
        check(state && state.maxTotalThreadsPerThreadgroup>=256 && state.threadExecutionWidth==32,
              error.description ?: @"Expected 32-wide Metal SIMD groups");
        id<MTLBuffer> product=[gpu newBufferWithLength:initial.length options:MTLResourceStorageModeShared];
        check(product!=nil,@"Cannot allocate matrix output");
        if (converted) {
            bindings[mode]=originalBindings(gpu,inputs,product,params);
            if ([mode isEqual:@"preset25"] && getenv("WINMAC_REPLAY_TEST_STRIDE")) {
                id<MTLBuffer> formats=bindings[mode][@"formats"];
                for (NSUInteger slot=1; slot<formats.length/4; slot+=4) ((uint32_t *)formats.contents)[slot]=4;
            }
        }
        results[mode]=@{@"state":state,@"product":product,@"times":[NSMutableArray array]};
    }
    NSMutableDictionary *first=[NSMutableDictionary dictionary];
    NSMutableSet *unstable=[NSMutableSet set];
    for (int sample=-3; sample<count; sample++) {
        for (NSUInteger turn=0; turn<modes.count; turn++) @autoreleasepool {
            NSString *mode=modes[(sample+3+turn)%modes.count];
            NSDictionary *result=results[mode];
            id<MTLBuffer> product=result[@"product"];
            memcpy(product.contents,initial.bytes,initial.length);
            id<MTLCommandBuffer> commands=[queue commandBuffer];
            id<MTLComputeCommandEncoder> encoder=trial ?
                [commands computeCommandEncoderWithDispatchType:MTLDispatchTypeConcurrent] : [commands computeCommandEncoder];
            [encoder setComputePipelineState:result[@"state"]];
            MM25Batch batch={};
            BOOL preset=[mode isEqual:@"preset25"];
            if (bindings[mode]) {
                encodeOriginal(encoder,bindings[mode],grid,params.length/32,preset ? &batch : NULL,commands,result[@"state"]);
            } else {
                [encoder setBuffer:inputs[@"left"] offset:0 atIndex:0];
                [encoder setBuffer:inputs[@"right"] offset:0 atIndex:1];
                [encoder setBuffer:product offset:0 atIndex:2];
                for (NSUInteger segment=0; segment<params.length/32; segment++) {
                    if (segment) [encoder memoryBarrierWithScope:MTLBarrierScopeBuffers];
                    [encoder setBytes:words+segment*8 length:32 atIndex:3];
                    [encoder dispatchThreadgroups:grid threadsPerThreadgroup:MTLSizeMake(16,16,1)];
                }
            }
            [encoder endEncoding];
            finish(commands);
            if (preset && sample>=0) {
                const uint32_t *routes=batch.routes.contents;
                fallbackCount+=params.length/32-batch.used;
                for (NSUInteger index=0; index<batch.used; index++) {
                    check(routes[index*4+2]==1,@"Missing GPU routing decision");
                    if (routes[index*4+3]) fallbackCount++; else nativeCount++;
                }
            }
            if (original && sample>=0) {
                if (!sample) first[mode]=[NSData dataWithBytes:product.contents length:product.length];
                else if (memcmp([first[mode] bytes],product.contents,product.length)) [unstable addObject:mode];
            }
            if (sample>=0) [result[@"times"] addObject:@((commands.GPUEndTime-commands.GPUStartTime)*1000)];
        }
    }
    BOOL match=unstable.count==0;
    NSMutableDictionary *runs=[NSMutableDictionary dictionary];
    for (NSString *mode in modes) {
        id<MTLBuffer> product=results[mode][@"product"];
        NSData *bytes=[NSData dataWithBytes:product.contents length:product.length];
        NSDictionary *diff=layoutDiff(bytes,frame[@"expected"],initial,words[0]*8,rows*cols);
        NSMutableDictionary *stats=[v2Summary(results[mode][@"times"]) mutableCopy];
        stats[@"diff"]=diff;
        if ([mode isEqual:@"preset25"]) {
            stats[@"native_dispatches"]=@(nativeCount);
            stats[@"fallback_dispatches"]=@(fallbackCount);
            printf("preset25 native=%lu fallback=%lu\n",nativeCount,fallbackCount);
        }
        if (original) {
            stats[@"stable"]=@(![unstable containsObject:mode]);
            if (![mode isEqual:@"dxil"]) {
                NSDictionary *direct=layoutDiff(bytes,first[@"dxil"],initial,words[0]*8,rows*cols);
                stats[@"vs_dxil"]=direct;
                printf("%s vs_dxil changed=%u/%u max_abs=%.8g rmse=%.8g\n",mode.UTF8String,
                    [direct[@"changed"] unsignedIntValue],rows*cols,[direct[@"max_abs"] doubleValue],[direct[@"rmse"] doubleValue]);
            }
        }
        runs[mode]=stats;
        match &= ![diff[@"changed"] unsignedIntValue] && ![diff[@"nonfinite"] unsignedIntValue] && [diff[@"guards_intact"] boolValue];
        printf("%s median_ms=%.6f p99_ms=%.6f changed=%u/%u max_abs=%.8g rmse=%.8g guards=%d nonfinite=%u\n",
            mode.UTF8String,[stats[@"gpu_median_ms"] doubleValue],[stats[@"gpu_p99_ms"] doubleValue],
            [diff[@"changed"] unsignedIntValue],rows*cols,[diff[@"max_abs"] doubleValue],[diff[@"rmse"] doubleValue],
            [diff[@"guards_intact"] boolValue],[diff[@"nonfinite"] unsignedIntValue]);
        if (output) check([bytes writeToFile:[output stringByAppendingPathComponent:[mode stringByAppendingString:@".bin"]]
            options:NSDataWritingWithoutOverwriting error:nil],@"Cannot write aligned output");
    }
    if (output) {
        NSDictionary *report=@{@"kernel":layoutName,@"synthetic":@YES,@"device":gpu.name,@"match":@(match),
            @"dxil_fnv":original ? @"e78e489732c0cf68" : @"",@"wide":@([frame[@"wide"] isEqual:@YES]),
            @"M":@(rows),@"K":@(inner),@"N":@(cols),@"segments":@(params.length/32),@"runs":runs};
        NSData *json=[NSJSONSerialization dataWithJSONObject:report options:NSJSONWritingPrettyPrinted error:nil];
        check([json writeToFile:[output stringByAppendingPathComponent:@"report.json"] options:NSDataWritingWithoutOverwriting error:nil],
              @"Cannot write aligned report");
    }
    return match;
}

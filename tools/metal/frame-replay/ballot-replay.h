static BOOL ballotRun(id<MTLCommandQueue> queue,NSDictionary *sample,NSDictionary *pipelines,
    id<MTLTexture> target,MatrixDescriptor *entries,id<MTLTexture> __strong *boundInput,
    void (^encode)(id<MTLCommandBuffer>,id<MTLComputePipelineState>,BOOL),int count,NSString *output)
{
    const unsigned weights[]={2,2,5,2,2,2,2,2,3};
    const uint32_t *tiles=[sample[@"flags"] bytes];
    NSMutableData *input=[NSMutableData dataWithLength:832*464*4];
    NSMutableData *expected=[NSMutableData dataWithLength:832*464*16];
    uint32_t *values=input.mutableBytes;
    float *truth=expected.mutableBytes;
    uint32_t seed=29;
    for (unsigned row=0;row<58;row++) for (unsigned col=0;col<104;col++) {
        uint32_t sums[2]={};
        uint32_t tile=tiles[(row/2)*52+col/2];
        for (unsigned lane=0;lane<64;lane++) {
            seed=seed*1664525u+1013904223u;
            unsigned votes=(tile&64) ? ((seed>>16)^tile)&511 : 0;
            if (tile&64) {
                unsigned pattern=(row*104+col)%32;
                if (pattern<9) votes=1u<<pattern;
                else if (pattern==9) votes=511;
                else if (pattern==10) votes=lane<32 ? 511 : 0;
                else if (pattern==11) votes=lane>=32 ? 511 : 0;
                else if (pattern==12) votes=lane==0 || lane==31 || lane==32 || lane==63 ? 511 : 0;
            }
            values[(row*8+lane/8)*832+col*8+lane%8]=0x3f800000u|votes;
            for (unsigned bit=0;bit<9;bit++) if (votes&(1u<<bit))
                sums[lane/32]+=weights[bit]<<(lane%32);
        }
        for (unsigned lane=0;lane<64;lane++) {
            float *pixel=truth+((row*8+lane/8)*832+col*8+lane%8)*4;
            for (unsigned part=0;part<2;part++) {
                pixel[2*part]=sums[part]&65535;
                pixel[2*part+1]=sums[part]>>16;
            }
        }
    }
    id<MTLTexture> votes=upload(queue.device,MTLPixelFormatR32Float,832,464,input);
    id<MTLTexture> flags=*boundInput;
    NSArray *modes=@[@"votes-before",@"votes-after",@"uniform",@"ballot"];
    NSMutableDictionary *runs=[NSMutableDictionary dictionary], *timings=[NSMutableDictionary dictionary];
    for (NSString *name in modes) timings[name]=[NSMutableArray array];
    BOOL match=YES;
    NSData *baseline=nil;
    NSMutableDictionary *diffs=[NSMutableDictionary dictionary];
    for (int iteration=-4;iteration<count+1;iteration++) {
        for (int turn=0;turn<4;turn++) @autoreleasepool {
            unsigned mode=(iteration+4+turn)%4;
            NSString *name=modes[mode];
            *boundInput=mode<2 ? votes : flags;
            entries[5].view=(*boundInput).gpuResourceID._impl;
            NSMutableData *pixels=nil;
            if (iteration==count && mode<2) {
                pixels=[NSMutableData dataWithLength:expected.length];
                memset(pixels.mutableBytes,0xff,pixels.length);
                [target replaceRegion:MTLRegionMake2D(0,0,832,464) mipmapLevel:0 withBytes:pixels.bytes bytesPerRow:832*16];
            }
            id<MTLCommandBuffer> commands=[queue commandBuffer];
            encode(commands,pipelines[name],NO);
            finish(commands);
            if (iteration>=0 && iteration<count)
                [timings[name] addObject:@((commands.GPUEndTime-commands.GPUStartTime)*1000)];
            if (pixels) {
                [target getBytes:pixels.mutableBytes bytesPerRow:832*16 fromRegion:MTLRegionMake2D(0,0,832,464) mipmapLevel:0];
                if (!baseline) baseline=pixels;
                unsigned changed=0, cpu=0;
                for (NSUInteger pos=0;pos<pixels.length;pos+=16) {
                    const uint8_t *actual=(const uint8_t *)pixels.bytes+pos;
                    changed+=memcmp(actual,(const uint8_t *)baseline.bytes+pos,16)!=0;
                    cpu+=memcmp(actual,(const uint8_t *)expected.bytes+pos,16)!=0;
                }
                match &= !changed && !cpu;
                diffs[name]=@{@"vs_cpu":@(cpu),@"vs_peer":@(changed)};
                printf("%s cpu=%u peer=%u\n",name.UTF8String,cpu,changed);
            }
        }
    }
    for (NSString *name in modes) {
        runs[name]=v2Summary(timings[name]);
        printf("%s median_ms=%.6f p99_ms=%.6f\n",name.UTF8String,[runs[name][@"gpu_median_ms"] doubleValue],
            [runs[name][@"gpu_p99_ms"] doubleValue]);
    }
    if (output) {
        NSDictionary *report=@{@"device":queue.device.name,@"pattern":sample[@"pattern"],@"synthetic":@YES,
            @"scope":@"isolated ballot exchanges and full pipeline early exits",@"runs":runs,@"probe":diffs,
            @"threads":@(832*464),@"match":@(match)};
        NSData *json=[NSJSONSerialization dataWithJSONObject:report options:NSJSONWritingPrettyPrinted error:nil];
        check([json writeToFile:[output stringByAppendingPathComponent:@"report.json"] options:NSDataWritingWithoutOverwriting error:nil],@"Cannot write ballot report");
    }
    return match;
}

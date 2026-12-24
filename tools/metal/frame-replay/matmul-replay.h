static NSString *const mmName = @"matmul_16x16";
enum { mmJobs=30, mmCols=64, mmInner=32, mmRows=128*24+64*6 };
static NSString *const mmSource =
    @"#include <metal_stdlib>\n"
    "using namespace metal;\n"
    "kernel void reference(device const half *left [[buffer(0)]], device const half *right [[buffer(1)]],"
    "constant uint *args [[buffer(2)]], device float *out [[buffer(3)]], uint2 pos [[thread_position_in_grid]]) {\n"
    " for (uint row=0;row<4;row++) for (uint col=0;col<4;col++) {\n"
    "  uint y=args[0]+pos.y*4+row, x=pos.x*4+col; float sum=0;\n"
    "  for (uint inner=0;inner<32;inner++) sum=fma(float(left[y*32+inner]),float(right[args[1]+inner*64+x]),sum);\n"
    "  out[y*64+x]=sum;\n"
    " }\n"
    "}\n"
    "kernel void tiled(device const half *left [[buffer(0)]], device const half4 *right [[buffer(1)]],"
    "constant uint *args [[buffer(2)]], device float4 *out [[buffer(3)]], uint2 pos [[thread_position_in_grid]]) {\n"
    " uint base=args[0]+pos.y*4; float4 sums[4]={};\n"
    " for (uint inner=0;inner<32;inner++) {\n"
    "  float4 values=float4(right[args[1]/4+inner*16+pos.x]);\n"
    "  for (uint row=0;row<4;row++) sums[row]=fma(float4(float(left[(base+row)*32+inner])),values,sums[row]);\n"
    " }\n"
    " for (uint row=0;row<4;row++) out[(base+row)*16+pos.x]=sums[row];\n"
    "}\n";

static NSData *mmArgs(void)
{
    uint32_t args[mmJobs][10] = {};
    for (int job=0; job<mmJobs; job++) {
        args[job][0] = MIN(job,24)*128 + MAX(job-24,0)*64;
        args[job][1] = job*mmInner*mmCols;
        args[job][2] = job<24 ? 2 : 1;
    }
    return [NSData dataWithBytes:args length:sizeof(args)];
}

static void mmFixture(NSString *path)
{
    check(replay_outside_tree(path), @"Choose a matrix capture outside WinMac");
    NSMutableData *left = [NSMutableData dataWithLength:mmRows*mmInner*2];
    NSMutableData *right = [NSMutableData dataWithLength:mmJobs*mmInner*mmCols*2];
    NSMutableData *truth = [NSMutableData dataWithLength:mmRows*mmCols*4];
    __fp16 *lhs = left.mutableBytes, *rhs = right.mutableBytes;
    float *output = truth.mutableBytes;
    uint32_t seed = 24;
    for (NSData *data in @[left,right]) {
        __fp16 *values = data == left ? lhs : rhs;
        for (NSUInteger index=0; index<data.length/2; index++) {
            seed = seed*1664525u + 1013904223u;
            values[index] = ((int)(seed>>26)-32)/32.0f;
        }
    }
    NSData *constants = mmArgs();
    const uint32_t *args = constants.bytes;
    for (int job=0; job<mmJobs; job++,args+=10) {
        for (unsigned row=args[0]; row<args[0]+64*args[2]; row++) {
            for (int col=0; col<mmCols; col++) {
                double sum=0;
                for (int inner=0; inner<mmInner; inner++)
                    sum += (double)lhs[row*mmInner+inner] * rhs[args[1]+inner*mmCols+col];
                output[row*mmCols+col] = sum;
            }
        }
    }
    NSDictionary *record = @{@"version":@2,@"kernel":mmName,@"synthetic":@YES,@"constants":constants,
        @"left":left,@"right":right,@"expected":truth,@"threads":@[@16,@16,@1],@"batch":@6};
    NSData *data = [NSPropertyListSerialization dataWithPropertyList:record format:NSPropertyListBinaryFormat_v1_0 options:0 error:nil];
    check([data writeToFile:path options:NSDataWritingWithoutOverwriting error:nil], @"Cannot write matrix fixture");
}

static void mmValidate(NSDictionary *frame)
{
    check([frame[@"synthetic"] isEqual:@YES] && [frame[@"constants"] isEqual:mmArgs()] &&
          [frame[@"threads"] isEqual:@[@16,@16,@1]] && [frame[@"batch"] isEqual:@6], @"Invalid matrix dispatch layout");
    NSDictionary *sizes = @{@"left":@(mmRows*mmInner*2),@"right":@(mmJobs*mmInner*mmCols*2),@"expected":@(mmRows*mmCols*4)};
    for (NSString *key in sizes)
        check([frame[key] isKindOfClass:NSData.class] && [frame[key] length] == [sizes[key] unsignedIntegerValue], @"Invalid matrix payload");
    printf("version=2 synthetic=1 matmul fp16->fp32 dispatches=30 threads=16x16 grids=24*1x2+6*1x1 batch=6 K=32 N=64\n");
}

static BOOL mmRun(NSDictionary *frame, id<MTLCommandQueue> queue, id<MTLLibrary> library,
                  int count, NSString *output, BOOL compare)
{
    id<MTLDevice> gpu = queue.device;
    id<MTLFunction> function = [library newFunctionWithName:@"reference"];
    id<MTLComputePipelineState> base = mmPipeline(function,NO);
    id<MTLComputePipelineState> hinted = mmPipeline(function,YES);
    id<MTLComputePipelineState> tiled = mmPipeline([library newFunctionWithName:@"tiled"],YES);
    check(base && hinted && tiled, @"Matrix benchmark requires compatible macOS 26 Metal pipelines");
    NSDictionary *states = @{@"reference":base,@"encoded":base,@"preset24":hinted,@"tiled":tiled};
    NSArray *modes = compare ? @[@"reference",@"encoded",@"preset24",@"tiled"] : @[@"reference"];
    NSMutableDictionary *results = [NSMutableDictionary dictionary];
    id<MTLBuffer> left = [gpu newBufferWithBytes:[frame[@"left"] bytes] length:[frame[@"left"] length] options:MTLResourceStorageModeShared];
    id<MTLBuffer> right = [gpu newBufferWithBytes:[frame[@"right"] bytes] length:[frame[@"right"] length] options:MTLResourceStorageModeShared];
    id<MTLBuffer> arena = [gpu newBufferWithLength:mmJobs*48 options:MTLResourceStorageModeShared];
    check(left && right && arena, @"Matrix input allocation failed");
    for (NSString *mode in modes) {
        id<MTLBuffer> product = [gpu newBufferWithLength:[frame[@"expected"] length] options:MTLResourceStorageModeShared];
        check(product != nil, @"Matrix output allocation failed");
        results[mode] = @{@"product":product,@"gpu":[NSMutableArray array],@"cpu":[NSMutableArray array]};
    }
    const uint8_t *args = [frame[@"constants"] bytes];
    uint64_t stream[mmJobs*12+4] = {};
    NSUInteger words = 0;
    for (int job=0; job<mmJobs; job++) {
        if (job && job%6==0) stream[words++] = 1ull<<16 | 2;
        uint64_t packet[] = {12ull<<16 | 1, 1, 2, 3, (uintptr_t)(args+40*job),40,1,job<24?2:1,1,16,16,1};
        memcpy(stream+words,packet,sizeof(packet));
        words += 12;
    }
    for (int sample=-3; sample<count; sample++) {
        for (NSUInteger index=0; index<modes.count; index++) @autoreleasepool {
            NSString *mode = modes[(index+sample+3)%modes.count];
            BOOL batch = ![mode isEqual:@"reference"];
            NSDictionary *result = results[mode];
            id<MTLBuffer> product = result[@"product"];
            memset(product.contents,0xff,product.length);
            id<MTLCommandBuffer> commands = [queue commandBuffer];
            commands.label = mode;
            id<MTLComputeCommandEncoder> encoder = [commands computeCommandEncoderWithDispatchType:MTLDispatchTypeConcurrent];
            [encoder setComputePipelineState:states[mode]];
            [encoder setBuffer:left offset:0 atIndex:0];
            [encoder setBuffer:right offset:0 atIndex:1];
            [encoder setBuffer:arena offset:0 atIndex:2];
            [encoder setBuffer:product offset:0 atIndex:3];
            uint64_t used=0, followers=0, barriers=0;
            uint8_t *buffer = arena.contents;
            uint64_t began = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
            for (NSUInteger at=0; at<words;) {
                if ((stream[at]&65535)==2) {
                    [encoder memoryBarrierWithScope:MTLBarrierScopeBuffers];
                    barriers++;
                    at++;
                    continue;
                }
                const uint64_t *dispatch = stream+at+1;
                memcpy(buffer+used,(void *)(uintptr_t)dispatch[3],40);
                [encoder setBufferOffset:used atIndex:2];
                [encoder dispatchThreadgroups:MTLSizeMake(1,dispatch[6],1) threadsPerThreadgroup:MTLSizeMake(16,16,1)];
                used+=48;
                uint64_t extraJobs = batch ? mmFollowers(encoder,stream+at,words-at,buffer,arena.length,&used) : 0;
                followers+=extraJobs;
                at+=12*(1+extraJobs);
            }
            double cpu = (clock_gettime_nsec_np(CLOCK_UPTIME_RAW)-began)/1e6;
            check(used==mmJobs*48 && followers==(batch?25:0) && barriers==4, @"Matrix command order mismatch");
            [encoder endEncoding];
            finish(commands);
            if (sample>=0) {
                [result[@"cpu"] addObject:@(cpu)];
                [result[@"gpu"] addObject:@((commands.GPUEndTime-commands.GPUStartTime)*1000)];
            }
        }
    }
    BOOL match = YES;
    NSMutableDictionary *runs = [NSMutableDictionary dictionary];
    for (NSString *mode in modes) {
        NSDictionary *result = results[mode];
        id<MTLBuffer> product = result[@"product"];
        NSData *bytes = [NSData dataWithBytes:product.contents length:product.length];
        NSDictionary *diff = v2Diff(@"product",bytes,frame[@"expected"],MTLPixelFormatR32Float);
        if ([diff[@"changed"] unsignedIntegerValue]) match = NO;
        NSMutableDictionary *stats = [v2Summary(result[@"gpu"]) mutableCopy];
        stats[@"cpu_encode_median_ms"] = v2Summary(result[@"cpu"])[@"gpu_median_ms"];
        stats[@"cpu_samples_ms"] = result[@"cpu"];
        stats[@"diff"] = diff;
        runs[mode] = stats;
        printf("%s samples=%d gpu_median_ms=%.6f gpu_p99_ms=%.6f cpu_encode_ms=%.6f changed=%lu/%lu\n",
            mode.UTF8String,count,[stats[@"gpu_median_ms"] doubleValue],[stats[@"gpu_p99_ms"] doubleValue],
            [stats[@"cpu_encode_median_ms"] doubleValue],[diff[@"changed"] unsignedIntegerValue],[diff[@"elements"] unsignedIntegerValue]);
        if (output) check([bytes writeToFile:[output stringByAppendingPathComponent:[mode stringByAppendingString:@".bin"]]
            options:NSDataWritingWithoutOverwriting error:nil], @"Matrix output write failed");
    }
    if (output) {
        NSDictionary *report = @{@"runs":runs,@"synthetic":@YES,@"match":@(match),@"device":gpu.name};
        NSData *json = [NSJSONSerialization dataWithJSONObject:report options:NSJSONWritingPrettyPrinted error:nil];
        check([json writeToFile:[output stringByAppendingPathComponent:@"report.json"] options:NSDataWritingWithoutOverwriting error:nil],
              @"Matrix report write failed");
    }
    return match;
}

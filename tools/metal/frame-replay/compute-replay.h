static BOOL v2IsLighting(NSString *kernel)
{
    return [kernel isEqual:v2GatherFast] || [kernel isEqual:v2GatherSIMD];
}

static id<MTLLibrary> v2Library(id<MTLDevice> gpu, NSString *kernel)
{
    MTLCompileOptions *options = nil;
    NSString *source = src;
    if (!v2IsMotion(kernel)) {
        options = [MTLCompileOptions new];
        options.mathMode = MTLMathModeSafe;
        options.preprocessorMacros = @{@"GRID_WIDTH":@96, @"GRID_HEIGHT":@54};
        source = lightingSource;
    } else if ([NSProcessInfo.processInfo.environment[@"WINMAC_METALFX_FG_TILED"] isEqual:@"1"]) {
        options = [MTLCompileOptions new];
        options.preprocessorMacros = @{@"FG_TILED": @1};
    }
    NSError *error = nil;
    id<MTLLibrary> library = [gpu newLibraryWithSource:source options:options error:&error];
    check(library != nil, error.description);
    return library;
}

static NSUInteger v2BufferSize(NSString *name)
{
    if ([name isEqual:@"cells"]) return (2*2304+2)*16;
    if ([name isEqual:@"points"]) return 96*54*48;
    if ([name isEqual:@"sampleZ"]) return 96*54*4;
    return 0;
}

static NSArray *v2Inputs(NSString *kernel)
{
    if (v2IsLighting(kernel)) return @[@"cells",@"depth",@"light"];
    if ([kernel isEqual:v2Hold]) return @[@"cells",@"points",@"light"];
    return @[@"depth",@"motion"];
}

static NSArray *v2Outputs(NSString *kernel)
{
    if (v2IsLighting(kernel)) return @[@"points",@"sampleZ",@"light"];
    if ([kernel isEqual:v2Hold]) return @[@"light"];
    return @[@"outDepth",@"outMotion"];
}

static void v2Validate(NSDictionary *frame)
{
    NSString *kernel = frame[@"kernel"];
    BOOL motion = v2IsMotion(kernel);
    check(motion || v2IsLighting(kernel) || [kernel isEqual:v2Hold], @"Unknown compute kernel");
    NSUInteger width = number(frame[@"width"],4096), height = number(frame[@"height"],4096);
    check(width && height && width * height <= 4194304, @"Invalid compute dimensions");
    NSData *args = frame[@"constants"];
    check([args isKindOfClass:NSData.class] && args.length == (motion ? 24 : 116), @"Invalid constants");
    const uint32_t *words = args.bytes;
    check(words[motion ? 0 : 7] == width && words[motion ? 1 : 8] == height, @"Constant dimensions mismatch");
    check([frame[@"dispatch"] isEqual:v2Dispatch(kernel,width,height,NO)] ||
          (v2IsLighting(kernel) && [frame[@"dispatch"] isEqual:v2Dispatch(kernel,width,height,YES)]),
          @"Invalid dispatch or dependencies");
    for (NSString *side in @[@"inputs",@"outputs"]) {
        NSDictionary *resources = frame[side];
        NSArray *names = [side isEqual:@"inputs"] ? v2Inputs(kernel) : v2Outputs(kernel);
        check([resources isKindOfClass:NSDictionary.class] && resources.count == names.count, @"Invalid resource table");
        for (NSString *name in names) {
            NSDictionary *entry = resources[name];
            check([entry isKindOfClass:NSDictionary.class], @"Missing compute resource");
            NSUInteger format = number(entry[@"format"],1024);
            NSUInteger source = number(entry[@"source"],1024);
            NSUInteger size = v2BufferSize(name);
            if (size) check(!format, @"Expected a buffer");
            else if ([name isEqual:@"light"]) check(format == MTLPixelFormatR32Uint, @"Expected RGB9E5 in R32Uint");
            else if ([name isEqual:@"motion"] || [name isEqual:@"outMotion"]) {
                check(format == MTLPixelFormatRG16Float || format == MTLPixelFormatRG32Float ||
                      format == MTLPixelFormatRGBA16Float, @"Unsupported motion format");
            } else check(format == MTLPixelFormatR32Float, @"Invalid depth format");
            check(source == format || ([name isEqual:@"depth"] && (source == MTLPixelFormatDepth32Float ||
                  source == MTLPixelFormatDepth32Float_Stencil8)), @"Invalid source format");
            if (motion && [name isEqual:@"depth"])
                check((source != format) == [kernel isEqual:v2MotionDepth], @"Depth texture does not match kernel");
            if (!size) size = width * height * v2Bytes(format);
            NSData *bytes = entry[@"bytes"];
            check([bytes isKindOfClass:NSData.class] && bytes.length == size, @"Invalid compute resource length");
        }
    }
    if (motion) check([frame[@"inputs"][@"motion"][@"format"] isEqual:frame[@"outputs"][@"outMotion"][@"format"]],
                      @"Inconsistent motion formats");
    printf("version=2 frame=%lu synthetic=%lu kernel=%s size=%lux%lu constants=%lu\n",
           number(frame[@"frame"],UINT32_MAX), number(frame[@"synthetic"],1), kernel.UTF8String, width, height, args.length);
    for (NSDictionary *pass in frame[@"dispatch"][@"passes"]) {
        printf("%s groups=%lux%lu threads=%lux%lu reads=%s writes=%s\n", [pass[@"kernel"] UTF8String],
               [pass[@"groups"][0] unsignedIntegerValue], [pass[@"groups"][1] unsignedIntegerValue],
               [pass[@"threads"][0] unsignedIntegerValue], [pass[@"threads"][1] unsignedIntegerValue],
               [[pass[@"reads"] componentsJoinedByString:@","] UTF8String], [[pass[@"writes"] componentsJoinedByString:@","] UTF8String]);
    }
}

static NSDictionary *v2States(id<MTLLibrary> library, NSArray *passes)
{
    NSMutableDictionary *states = [NSMutableDictionary dictionary];
    for (NSDictionary *pass in passes) {
        NSString *name = pass[@"kernel"];
        id<MTLFunction> function = [library newFunctionWithName:name];
        check(function != nil, name);
        NSError *error = nil;
        id<MTLComputePipelineState> state = [library.device newComputePipelineStateWithFunction:function error:&error];
        check(state != nil, error.description);
        if ([name isEqual:@"ambient_raise_cached"]) {
            NSArray *threads = pass[@"threads"];
            check(supportsRaise(state, MTLSizeMake([threads[0] unsignedIntegerValue],[threads[1] unsignedIntegerValue],1)),
                  @"Unsupported ambient_raise_cached threadgroup");
        }
        check(!v2IsLighting(name) || state.threadExecutionWidth == 32, @"Lighting requires 32 SIMD lanes");
        states[name] = state;
    }
    return states;
}

static void v2Encode(id<MTLCommandBuffer> commands, NSArray *passes, NSDictionary *states,
                     NSDictionary *resources, NSData *args, id<MTLFence> fence)
{
    id<MTLComputeCommandEncoder> encoder = [commands computeCommandEncoder];
    if (fence) [encoder waitForFence:fence];
    for (NSDictionary *pass in passes) {
        NSString *name = pass[@"kernel"];
        [encoder setComputePipelineState:states[name]];
        if (v2IsMotion(name)) {
            [encoder setBytes:args.bytes length:args.length atIndex:0];
            NSArray *slots = @[@"depth",@"motion",@"outDepth",@"outMotion"];
            for (NSUInteger index = 0; index < slots.count; index++)
                [encoder setTexture:resources[slots[index]] atIndex:index];
        } else {
            [encoder setBuffer:resources[@"cells"] offset:0 atIndex:0];
            [encoder setBuffer:resources[@"points"] offset:0 atIndex:1];
            [encoder setBytes:args.bytes length:args.length atIndex:2];
            if (resources[@"sampleZ"]) [encoder setBuffer:resources[@"sampleZ"] offset:0 atIndex:3];
            if (resources[@"depth"]) [encoder setTexture:resources[@"depth"] atIndex:1];
            if (!v2IsLighting(name)) [encoder setTexture:resources[@"light"] atIndex:0];
        }
        NSArray *groups = pass[@"groups"], *threads = pass[@"threads"];
        [encoder dispatchThreadgroups:MTLSizeMake([groups[0] unsignedIntegerValue],[groups[1] unsignedIntegerValue],1)
                threadsPerThreadgroup:MTLSizeMake([threads[0] unsignedIntegerValue],[threads[1] unsignedIntegerValue],1)];
        if (v2IsLighting(name)) [encoder memoryBarrierWithScope:MTLBarrierScopeBuffers];
    }
    if (fence) [encoder updateFence:fence];
    [encoder endEncoding];
}

static id<MTLTexture> v2DepthTexture(id<MTLCommandQueue> queue, MTLPixelFormat format,
                                    NSUInteger width, NSUInteger height, NSData *bytes)
{
    MTLTextureDescriptor *desc = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:format
        width:width height:height mipmapped:NO];
    desc.storageMode = MTLStorageModePrivate;
    desc.usage = MTLTextureUsageShaderRead;
    id<MTLTexture> texture = [queue.device newTextureWithDescriptor:desc];
    NSUInteger stride = (width*4+255) & ~255ul;
    id<MTLBuffer> data = [queue.device newBufferWithLength:stride*height options:MTLResourceStorageModeShared];
    check(texture && data, @"Cannot allocate depth texture");
    for (NSUInteger row = 0; row < height; row++)
        memcpy((uint8_t *)data.contents+row*stride,(const uint8_t *)bytes.bytes+row*width*4,width*4);
    id<MTLCommandBuffer> commands = [queue commandBuffer];
    id<MTLBlitCommandEncoder> blit = [commands blitCommandEncoder];
    [blit copyFromBuffer:data sourceOffset:0 sourceBytesPerRow:stride sourceBytesPerImage:0
              sourceSize:MTLSizeMake(width,height,1) toTexture:texture destinationSlice:0 destinationLevel:0
       destinationOrigin:MTLOriginMake(0,0,0)
                 options:format == MTLPixelFormatDepth32Float_Stencil8 ? MTLBlitOptionDepthFromDepthStencil : MTLBlitOptionNone];
    [blit endEncoding];
    finish(commands);
    return texture;
}

static NSDictionary *v2Resources(id<MTLCommandQueue> queue, NSString *kernel, NSUInteger width, NSUInteger height,
                                 NSDictionary *inputs)
{
    id<MTLDevice> gpu = queue.device;
    NSMutableDictionary *resources = [NSMutableDictionary dictionary];
    for (NSString *name in [v2Inputs(kernel) arrayByAddingObjectsFromArray:v2Outputs(kernel)]) {
        if (resources[name]) continue;
        NSData *bytes = inputs[name][@"bytes"];
        NSUInteger size = v2BufferSize(name);
        if (size) {
            id<MTLBuffer> buffer = [gpu newBufferWithLength:size options:MTLResourceStorageModeShared];
            check(buffer != nil, @"Cannot allocate compute buffer");
            if (bytes) memcpy(buffer.contents, bytes.bytes, size);
            resources[name] = buffer;
        } else {
            MTLPixelFormat format = [inputs[name][@"format"] unsignedIntegerValue];
            if ([name isEqual:@"depth"] && [kernel isEqual:v2MotionDepth]) {
                resources[name] = v2DepthTexture(queue,[inputs[name][@"source"] unsignedIntegerValue],width,height,bytes);
                continue;
            }
            if ([name isEqual:@"outDepth"]) format = MTLPixelFormatR32Float;
            if ([name isEqual:@"outMotion"]) format = [inputs[@"motion"][@"format"] unsignedIntegerValue];
            MTLTextureDescriptor *desc = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:format
                width:width height:height mipmapped:NO];
            desc.storageMode = MTLStorageModeShared;
            desc.usage = MTLTextureUsageShaderRead | MTLTextureUsageShaderWrite;
            id<MTLTexture> texture = [gpu newTextureWithDescriptor:desc];
            check(texture != nil, @"Cannot allocate compute texture");
            if (bytes) [texture replaceRegion:MTLRegionMake2D(0,0,width,height) mipmapLevel:0
                                    withBytes:bytes.bytes bytesPerRow:width*v2Bytes(format)];
            resources[name] = texture;
        }
    }
    return resources;
}

static void v2Fixture(NSString *path, id<MTLCommandQueue> queue, id<MTLLibrary> library, NSString *kernel)
{
    BOOL motion = v2IsMotion(kernel);
    NSUInteger width = 832, height = 464;
    uint32_t settings[29] = {0};
    float values[29] = {0.6f,0.8f,1.2f,0.15f,0.55f,0,1.25f,0,0,0,0,0,0,0,0.04f,0.5f,0.2f,0.8f,0.25f,2,0,0,0,0,0,0,0,0,0.15f};
    memcpy(settings, values, sizeof(settings));
    settings[7] = width;
    settings[8] = height;
    if (motion) {
        settings[0] = width;
        settings[1] = height;
        settings[2] = settings[3] = 0x3f800000;
        settings[4] = 1;
        settings[5] = 2;
    }
    NSData *args = [NSData dataWithBytes:settings length:motion ? 24 : 116];
    NSMutableDictionary *inputs = [NSMutableDictionary dictionary];
    for (NSString *name in v2Inputs(kernel)) {
        NSUInteger size = v2BufferSize(name);
        NSMutableData *bytes = [NSMutableData dataWithLength:size ?: width*height*4];
        NSUInteger format = 0;
        if (size) {
            float *vectors = bytes.mutableBytes;
            for (NSUInteger index = 0; index < size/16; index++) {
                BOOL position = [name isEqual:@"cells"] && index > 2304 && index < 4609;
                vectors[4*index] = position ? ((int)(index%64)-32)*0.12f : 0.1f+(index%23)*0.012f;
                vectors[4*index+1] = position ? ((int)(index/64%36)-18)*0.09f : 0.25f;
                vectors[4*index+2] = position ? 2.0f+(index%13)*0.2f : 0.18f;
                vectors[4*index+3] = 1;
            }
        } else {
            for (NSUInteger index = 0; index < width*height; index++) {
                NSUInteger col = index%width, row = index/width;
                BOOL object = col > 200 && col < 550 && row > 110 && row < 350;
                if ([name isEqual:@"depth"]) {
                    format = MTLPixelFormatR32Float;
                    ((float *)bytes.mutableBytes)[index] = object ? 0.25f : 0.015f+row*0.00008f;
                } else if ([name isEqual:@"motion"]) {
                    format = MTLPixelFormatRG16Float;
                    ((uint16_t *)bytes.mutableBytes)[2*index] = col%53 == 0 ? 0x7000 : object ? 0x4a00 : 0;
                } else {
                    format = MTLPixelFormatR32Uint;
                    ((uint32_t *)bytes.mutableBytes)[index] = col%31 < 10 ? 0 : 0x84020100;
                }
            }
        }
        NSUInteger source = [name isEqual:@"depth"] && [kernel isEqual:v2MotionDepth] ? MTLPixelFormatDepth32Float_Stencil8 : format;
        inputs[name] = @{@"bytes":bytes, @"format":@(format), @"source":@(source)};
    }
    NSDictionary *resources = v2Resources(queue,kernel,width,height,inputs);
    BOOL wide = v2IsLighting(kernel) && [NSProcessInfo.processInfo.environment[@"WINMAC_REPLAY_WIDE_RAISE"] isEqual:@"1"];
    NSArray *passes = v2Dispatch(kernel,width,height,wide)[@"passes"];
    NSDictionary *states = v2States(library, passes);
    id<MTLCommandBuffer> commands = [queue commandBuffer];
    id<MTLFence> fence = [queue.device newFence];
    id<MTLBlitCommandEncoder> seed = [commands blitCommandEncoder];
    [seed updateFence:fence];
    [seed endEncoding];
    NSDictionary *job = v2Begin(path,42,kernel,args,[resources dictionaryWithValuesForKeys:v2Inputs(kernel)],commands,fence,wide);
    check(job != nil, @"Choose a new capture path outside WinMac");
    v2Encode(commands,passes,states,resources,args,fence);
    check(v2End(job,[resources dictionaryWithValuesForKeys:v2Outputs(kernel)],commands,fence,YES), @"Readback unavailable");
    finish(commands);
    check([NSFileManager.defaultManager fileExistsAtPath:path], @"No compute frame written");
}

static NSData *v2Read(NSString *name, id resource)
{
    if (v2BufferSize(name)) {
        id<MTLBuffer> buffer = resource;
        return [NSData dataWithBytes:buffer.contents length:buffer.length];
    }
    id<MTLTexture> texture = resource;
    NSUInteger row = texture.width * v2Bytes(texture.pixelFormat);
    NSMutableData *data = [NSMutableData dataWithLength:row*texture.height];
    [texture getBytes:data.mutableBytes bytesPerRow:row fromRegion:MTLRegionMake2D(0,0,texture.width,texture.height) mipmapLevel:0];
    return data;
}

static NSDictionary *v2Diff(NSString *name, NSData *actual, NSData *expected, NSUInteger format)
{
    check(actual.length == expected.length, @"Reference length mismatch");
    NSUInteger step = v2BufferSize(name) ? 4 : v2Bytes(format);
    const uint8_t *left = actual.bytes, *right = expected.bytes;
    NSUInteger changed = 0;
    double peak = 0, squared = 0;
    NSUInteger channels = [name isEqual:@"light"] ? 3 : (format == MTLPixelFormatRG16Float ||
        format == MTLPixelFormatRGBA16Float) ? step/2 : step/4;
    NSUInteger nonfinite = 0;
    for (NSUInteger at = 0; at < actual.length; at += step) {
        if (!memcmp(left+at,right+at,step)) continue;
        changed++;
        for (NSUInteger channel = 0; channel < channels; channel++) {
            double diff;
            if (format == MTLPixelFormatR32Uint) {
                uint32_t first, second;
                memcpy(&first,left+at,4);
                memcpy(&second,right+at,4);
                diff = ldexp((first >> (9*channel)) & 511,(int)(first >> 27)-24)
                     - ldexp((second >> (9*channel)) & 511,(int)(second >> 27)-24);
            } else if (channels*2 == step) {
                __fp16 first, second;
                memcpy(&first,left+at+2*channel,2);
                memcpy(&second,right+at+2*channel,2);
                diff = (double)first - second;
            } else {
                float first, second;
                memcpy(&first,left+at+4*channel,4);
                memcpy(&second,right+at+4*channel,4);
                diff = (double)first - second;
            }
            if (!isfinite(diff)) { nonfinite++; continue; }
            peak = fmax(peak,fabs(diff));
            squared += diff*diff;
        }
    }
    return @{@"changed":@(changed), @"elements":@(actual.length/step), @"max_abs":@(peak),
             @"rmse":@(sqrt(squared/(actual.length/step*channels))), @"nonfinite_deltas":@(nonfinite)};
}

static NSDictionary *v2Summary(NSArray *samples)
{
    NSArray *times = [samples sortedArrayUsingSelector:@selector(compare:)];
    NSUInteger count = times.count;
    double median = ([times[(count-1)/2] doubleValue]+[times[count/2] doubleValue])/2;
    return @{@"gpu_median_ms":@(median), @"gpu_p99_ms":times[(count-1)*99/100], @"samples_ms":samples};
}

static BOOL v2Run(NSDictionary *frame, id<MTLCommandQueue> queue, id<MTLLibrary> library,
                  int count, NSString *output, BOOL compare, BOOL split, BOOL compareRaise)
{
    NSString *kernel = frame[@"kernel"];
    NSArray *variants = compare ? @[kernel,[kernel isEqual:v2GatherFast] ? v2GatherSIMD : v2GatherFast] : @[kernel];
    NSUInteger width = [frame[@"width"] unsignedIntegerValue], height = [frame[@"height"] unsignedIntegerValue];
    BOOL recordedWide = v2IsLighting(kernel) && [frame[@"dispatch"] isEqual:v2Dispatch(kernel,width,height,YES)];
    if (compareRaise) variants = recordedWide ? @[@"16x48",@"8x8"] : @[@"8x8",@"16x48"];
    NSMutableDictionary *runs = [NSMutableDictionary dictionary], *report = [NSMutableDictionary dictionary];
    for (NSString *variant in variants) {
        BOOL wide = compareRaise ? [variant isEqual:@"16x48"] : recordedWide;
        NSArray *passes = v2Dispatch(compareRaise ? kernel : variant,width,height,wide)[@"passes"];
        NSMutableDictionary *timings = [NSMutableDictionary dictionary];
        for (NSDictionary *pass in passes) timings[pass[@"kernel"]] = [NSMutableArray array];
        runs[variant] = @{@"passes":passes, @"states":v2States(library,passes), @"times":[NSMutableArray array],
                          @"timings":timings,
                          @"resources":v2Resources(queue,compareRaise ? kernel : variant,width,height,frame[@"inputs"])};
    }
    for (int sample = -1; sample < count; sample++) {
        for (NSUInteger index = 0; index < variants.count; index++) @autoreleasepool {
            NSString *variant = variants[(sample & 1) ? variants.count-1-index : index];
            NSDictionary *run = runs[variant], *resources = run[@"resources"];
            if (resources[@"light"]) {
                NSData *original = frame[@"inputs"][@"light"][@"bytes"];
                [(id<MTLTexture>)resources[@"light"] replaceRegion:MTLRegionMake2D(0,0,width,height)
                    mipmapLevel:0 withBytes:original.bytes bytesPerRow:width*4];
            }
            NSArray *passes = run[@"passes"];
            for (NSUInteger stage = 0; stage < (split ? passes.count : 1); stage++) {
                NSString *label = split ? passes[stage][@"kernel"] : variant;
                id<MTLCommandBuffer> commands = [queue commandBuffer];
                commands.label = label;
                v2Encode(commands,split ? @[passes[stage]] : passes,run[@"states"],resources,frame[@"constants"],nil);
                finish(commands);
                double elapsed = (commands.GPUEndTime-commands.GPUStartTime)*1000;
                check(elapsed > 0 && isfinite(elapsed), @"GPU timestamps unavailable");
                NSMutableArray *samples = split ? run[@"timings"][label] : run[@"times"];
                if (sample >= 0) [samples addObject:@(elapsed)];
            }
        }
    }
    BOOL match = YES;
    for (NSString *variant in variants) {
        NSDictionary *run = runs[variant];
        NSMutableDictionary *stats = [NSMutableDictionary dictionary];
        if (compareRaise) {
            stats[@"passes"] = run[@"passes"];
            printf("raise_threads=%s\n",variant.UTF8String);
        }
        for (NSDictionary *pass in run[@"passes"]) {
            NSString *label = split ? pass[@"kernel"] : variant;
            NSDictionary *summary = v2Summary(split ? run[@"timings"][label] : run[@"times"]);
            if (split) stats[label] = summary;
            else [stats addEntriesFromDictionary:summary];
            printf("%s %s samples=%d gpu_median_ms=%.5f gpu_p99_ms=%.5f\n",split ? "stage" : "chain",
                   label.UTF8String,count,[summary[@"gpu_median_ms"] doubleValue],[summary[@"gpu_p99_ms"] doubleValue]);
            if (!split) break;
        }
        NSMutableDictionary *metrics = [NSMutableDictionary dictionary];
        for (NSString *name in v2Outputs(kernel)) {
            NSDictionary *entry = frame[@"outputs"][name];
            NSData *actual = v2Read(name,run[@"resources"][name]);
            NSDictionary *diff = v2Diff(name,actual,entry[@"bytes"],[entry[@"format"] unsignedIntegerValue]);
            metrics[name] = diff;
            if ((compareRaise || [variant isEqual:kernel]) && [diff[@"changed"] unsignedIntegerValue]) match = NO;
            printf("  %s changed=%lu/%lu max_abs=%.8g rmse=%.8g nonfinite_deltas=%lu\n",name.UTF8String,
                [diff[@"changed"] unsignedIntegerValue],[diff[@"elements"] unsignedIntegerValue],
                [diff[@"max_abs"] doubleValue],[diff[@"rmse"] doubleValue],[diff[@"nonfinite_deltas"] unsignedIntegerValue]);
            if (output) {
                NSString *file = [NSString stringWithFormat:@"%@-%@.bin",variant,name];
                check([actual writeToFile:[output stringByAppendingPathComponent:file] options:NSDataWritingWithoutOverwriting error:nil],
                      @"Cannot export compute output");
            }
        }
        stats[@"diff"] = metrics;
        report[variant] = stats;
    }
    if (output) {
        NSDictionary *result = @{@"device":queue.device.name, @"baseline":variants.firstObject, @"synthetic":frame[@"synthetic"],
            @"frame":frame[@"frame"], @"width":@(width), @"height":@(height), @"runs":report, @"baseline_match":@(match),
            @"split":@(split), @"dispatch":frame[@"dispatch"]};
        NSData *data = [NSJSONSerialization dataWithJSONObject:result options:NSJSONWritingPrettyPrinted error:nil];
        check([data writeToFile:[output stringByAppendingPathComponent:@"report.json"] options:NSDataWritingWithoutOverwriting error:nil],
              @"Cannot export report");
    }
    return match;
}

static NSString *const v2GatherFast = @"ambient_gather_fast";
static NSString *const v2GatherSIMD = @"ambient_gather_simd";
static NSString *const v2Motion = @"fg_snap_r32f_mv";
static NSString *const v2MotionDepth = @"fg_snap_depth_mv";
static NSString *const v2Hold = @"ambient_hold";

static BOOL v2IsMotion(NSString *kernel)
{
    return [kernel isEqual:v2Motion] || [kernel isEqual:v2MotionDepth];
}

static NSUInteger v2Bytes(NSUInteger format)
{
    if (format == MTLPixelFormatR32Uint) return 4;
    if (format == MTLPixelFormatRG16Float || format == MTLPixelFormatRG32Float ||
        format == MTLPixelFormatRGBA16Float || format == MTLPixelFormatR32Float)
        return replay_pixel_bytes(format);
    return 0;
}

static MTLSize raiseThreads(BOOL wide)
{
    return wide ? MTLSizeMake(16,48,1) : MTLSizeMake(8,8,1);
}

static MTLSize raiseGroups(NSUInteger width, NSUInteger height, MTLSize threads)
{
    return MTLSizeMake((width+threads.width-1)/threads.width, (height+threads.height-1)/threads.height, 1);
}

static BOOL supportsRaise(id<MTLComputePipelineState> state, MTLSize threads)
{
    MTLSize limit = state.device.maxThreadsPerThreadgroup;
    return threads.width <= limit.width && threads.height <= limit.height &&
           threads.width * threads.height <= state.maxTotalThreadsPerThreadgroup;
}

static NSDictionary *v2Dispatch(NSString *kernel, NSUInteger width, NSUInteger height, BOOL wide)
{
    BOOL lighting = [kernel isEqual:v2GatherFast] || [kernel isEqual:v2GatherSIMD];
    MTLSize threads = v2IsMotion(kernel) ? MTLSizeMake(16,16,1) : raiseThreads(lighting && wide);
    MTLSize groups = raiseGroups(width,height,threads);
    NSMutableArray *passes = [NSMutableArray array];
    if (lighting) {
        [passes addObject:@{@"kernel":kernel, @"groups":@[@96,@54,@1], @"threads":@[@32,@1,@1],
                            @"reads":@[@"cells",@"depth"], @"writes":@[@"points",@"sampleZ"]}];
    }
    NSArray *reads = lighting ? @[@"cells",@"depth",@"points",@"sampleZ",@"light"] :
        [kernel isEqual:v2Hold] ? @[@"cells",@"points",@"light"] : @[@"depth",@"motion"];
    [passes addObject:@{@"kernel":lighting ? @"ambient_raise_cached" : kernel,
                        @"groups":@[@(groups.width),@(groups.height),@1],
                        @"threads":@[@(threads.width),@(threads.height),@1], @"reads":reads,
                        @"writes":v2IsMotion(kernel) ? @[@"outDepth",@"outMotion"] : @[@"light"]}];
    return @{@"passes":passes, @"grid":@[@96,@54]};
}

static NSDictionary *v2Copy(id<MTLCommandBuffer> commands, id<MTLFence> barrier,
                            NSDictionary *resources, NSUInteger width, NSUInteger height)
{
    NSMutableDictionary *copies = [NSMutableDictionary dictionary];
    for (NSString *name in resources) {
        id resource = resources[name];
        NSUInteger format = 0, source = 0, row = 0, stride = 0, rows = 1;
        if ([resource conformsToProtocol:@protocol(MTLTexture)]) {
            id<MTLTexture> texture = resource;
            if (texture.textureType != MTLTextureType2D || texture.framebufferOnly ||
                texture.width < width || texture.height < height) return nil;
            source = format = texture.pixelFormat;
            if (format == MTLPixelFormatDepth32Float || format == MTLPixelFormatDepth32Float_Stencil8)
                format = MTLPixelFormatR32Float;
            row = width * v2Bytes(format);
            rows = height;
            stride = (row + 255) & ~255ul;
        } else {
            row = stride = [(id<MTLBuffer>)resource length];
        }
        if (!row || stride * rows > 64 * 1024 * 1024) return nil;
        id<MTLBuffer> staging = [commands.device newBufferWithLength:stride * rows options:MTLResourceStorageModeShared];
        if (!staging) return nil;
        copies[name] = @{@"buffer":staging, @"row":@(row), @"stride":@(stride), @"rows":@(rows),
                         @"format":@(format), @"source":@(source)};
    }
    id<MTLBlitCommandEncoder> blit = [commands blitCommandEncoder];
    if (!blit) return nil;
    if (barrier) [blit waitForFence:barrier];
    for (NSString *name in copies) {
        NSDictionary *entry = copies[name];
        id<MTLBuffer> staging = entry[@"buffer"];
        NSUInteger source = [entry[@"source"] unsignedIntegerValue];
        if (source) {
            [blit copyFromTexture:resources[name] sourceSlice:0 sourceLevel:0 sourceOrigin:MTLOriginMake(0,0,0)
                       sourceSize:MTLSizeMake(width,height,1) toBuffer:staging destinationOffset:0
           destinationBytesPerRow:[entry[@"stride"] unsignedIntegerValue] destinationBytesPerImage:0
                          options:source == MTLPixelFormatDepth32Float_Stencil8 ? MTLBlitOptionDepthFromDepthStencil : MTLBlitOptionNone];
        } else {
            [blit copyFromBuffer:resources[name] sourceOffset:0 toBuffer:staging destinationOffset:0 size:staging.length];
        }
    }
    if (barrier) [blit updateFence:barrier];
    [blit endEncoding];
    return copies;
}

static NSDictionary *v2Pack(NSDictionary *copies)
{
    NSMutableDictionary *packed = [NSMutableDictionary dictionary];
    for (NSString *name in copies) {
        NSDictionary *entry = copies[name];
        NSUInteger row = [entry[@"row"] unsignedIntegerValue], rows = [entry[@"rows"] unsignedIntegerValue];
        NSUInteger stride = [entry[@"stride"] unsignedIntegerValue];
        const uint8_t *source = [(id<MTLBuffer>)entry[@"buffer"] contents];
        NSMutableData *bytes = [NSMutableData dataWithLength:row * rows];
        for (NSUInteger index = 0; index < rows; index++)
            memcpy((uint8_t *)bytes.mutableBytes + index * row, source + index * stride, row);
        packed[name] = @{@"format":entry[@"format"], @"source":entry[@"source"], @"bytes":bytes};
    }
    return packed;
}

static NSDictionary *v2Begin(NSString *path, uint64_t frame, NSString *kernel, NSData *constants,
                             NSDictionary *inputs, id<MTLCommandBuffer> commands, id<MTLFence> barrier, BOOL wide)
{
    BOOL motion = v2IsMotion(kernel);
    if (constants.length != (motion ? 24 : 116) || !replay_outside_tree(path) ||
        [NSFileManager.defaultManager fileExistsAtPath:path]) return nil;
    const uint32_t *words = constants.bytes;
    NSUInteger width = words[motion ? 0 : 7], height = words[motion ? 1 : 8];
    if (!width || !height || width > 4096 || height > 4096 || width * height > 4194304) return nil;
    NSDictionary *before = v2Copy(commands, barrier, inputs, width, height);
    if (!before) return nil;
    return @{@"path":path, @"before":before, @"header":@{@"version":@2, @"frame":@(frame), @"kernel":kernel,
        @"width":@(width), @"height":@(height), @"constants":constants, @"device":commands.device.name,
        @"dispatch":v2Dispatch(kernel, width, height, wide)}};
}

static BOOL v2End(NSDictionary *job, NSDictionary *outputs, id<MTLCommandBuffer> commands,
                  id<MTLFence> barrier, BOOL synthetic)
{
    NSDictionary *header = job[@"header"];
    NSDictionary *after = v2Copy(commands, barrier, outputs, [header[@"width"] unsignedIntegerValue],
                                 [header[@"height"] unsignedIntegerValue]);
    if (!after) return NO;
    [commands addCompletedHandler:^(id<MTLCommandBuffer> done) {
        if (done.status != MTLCommandBufferStatusCompleted) {
            fprintf(stderr, "V2 GPU readback failed\n");
            return;
        }
        void (^save)(void) = ^{
            @autoreleasepool {
                NSMutableDictionary *record = [header mutableCopy];
                record[@"synthetic"] = @(synthetic);
                record[@"inputs"] = v2Pack(job[@"before"]);
                record[@"outputs"] = v2Pack(after);
                NSError *error = nil;
                NSData *data = [NSPropertyListSerialization dataWithPropertyList:record
                    format:NSPropertyListBinaryFormat_v1_0 options:0 error:&error];
                if (![data writeToFile:job[@"path"] options:NSDataWritingWithoutOverwriting error:&error])
                    fprintf(stderr, "V2 write failed: %s\n", error.description.UTF8String);
                else fprintf(stderr, "V2 saved: %s\n", [job[@"path"] UTF8String]);
            }
        };
        if (synthetic) save();
        else dispatch_async(dispatch_get_global_queue(QOS_CLASS_UTILITY, 0), save);
    }];
    return YES;
}

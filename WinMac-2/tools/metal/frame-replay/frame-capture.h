static NSUInteger replay_pixel_bytes(MTLPixelFormat format)
{
    switch (format) {
        case MTLPixelFormatRGBA8Unorm:
        case MTLPixelFormatRGBA8Unorm_sRGB:
        case MTLPixelFormatBGRA8Unorm:
        case MTLPixelFormatBGRA8Unorm_sRGB:
        case MTLPixelFormatRG16Float:
        case MTLPixelFormatR32Float: return 4;
        case MTLPixelFormatRG32Float:
        case MTLPixelFormatRGBA16Float: return 8;
        default: return 0;
    }
}

static BOOL replay_outside_tree(NSString *path)
{
    if (!path.isAbsolutePath) return NO;
    NSString *dir = path.stringByDeletingLastPathComponent.stringByResolvingSymlinksInPath.stringByStandardizingPath;
    BOOL directory = NO;
    if (![NSFileManager.defaultManager fileExistsAtPath:dir isDirectory:&directory] || !directory) return NO;
    while (dir.length > 1) {
        if ([[NSFileManager defaultManager] fileExistsAtPath:[dir stringByAppendingPathComponent:@".winmac-root"]])
            return NO;
        dir = dir.stringByDeletingLastPathComponent;
    }
    return YES;
}

static id<MTLTexture> replay_target(id<MTLDevice> gpu, NSUInteger width, NSUInteger height)
{
    MTLTextureDescriptor *desc = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatBGRA8Unorm
        width:width height:height mipmapped:NO];
    desc.storageMode = MTLStorageModeShared;
    desc.usage = MTLTextureUsageRenderTarget;
    return [gpu newTextureWithDescriptor:desc];
}

static void replay_draw(id<MTLCommandBuffer> commands, id<MTLRenderPipelineState> state,
                        NSDictionary *inputs, id<MTLTexture> target, BOOL guard, BOOL linear, BOOL fit,
                        id<MTLFence> barrier)
{
    MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
    pass.colorAttachments[0].texture = target;
    pass.colorAttachments[0].loadAction = MTLLoadActionClear;
    pass.colorAttachments[0].clearColor = MTLClearColorMake(0, 0, 0, 1);
    pass.colorAttachments[0].storeAction = MTLStoreActionStore;
    id<MTLRenderCommandEncoder> encoder = [commands renderCommandEncoderWithDescriptor:pass];
    if (barrier) [encoder waitForFence:barrier beforeStages:MTLRenderStageFragment];
    id<MTLTexture> shown = inputs[@"current"];
    if (fit) set_picture_viewport(encoder, picture_viewport(target.width, target.height, YES, shown.width, shown.height));
    [encoder setRenderPipelineState:state];
    [encoder setFragmentTexture:inputs[guard ? @"middle" : @"current"] atIndex:0];
    if (guard) {
        uint32_t mode = linear;
        [encoder setFragmentTexture:inputs[@"previous"] atIndex:1];
        [encoder setFragmentTexture:inputs[@"current"] atIndex:2];
        [encoder setFragmentBytes:&mode length:sizeof(mode) atIndex:0];
    }
    [encoder drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
    if (barrier) [encoder updateFence:barrier afterStages:MTLRenderStageFragment];
    [encoder endEncoding];
}

static NSData *replay_pixels(id<MTLTexture> texture)
{
    NSUInteger row = texture.width * replay_pixel_bytes(texture.pixelFormat);
    NSMutableData *data = [NSMutableData dataWithLength:row * texture.height];
    [texture getBytes:data.mutableBytes bytesPerRow:row fromRegion:MTLRegionMake2D(0, 0, texture.width, texture.height)
           mipmapLevel:0];
    return data;
}

static BOOL replay_capture(NSString *path, unsigned long long frame, id<MTLCommandBuffer> commands,
                           NSDictionary *inputs, NSUInteger width, NSUInteger height, BOOL linear, BOOL fit,
                           id<MTLRenderPipelineState> presentState, id<MTLRenderPipelineState> guardState,
                           id<MTLFence> barrier, BOOL synthetic)
{
    if (!replay_outside_tree(path) || [NSFileManager.defaultManager fileExistsAtPath:path] ||
        !presentState || !width || !height || width > 8192 || height > 8192)
        return NO;
    id<MTLDevice> gpu = commands.device;
    NSMutableDictionary *copies = [NSMutableDictionary dictionary];
    NSUInteger total = width * height * (guardState ? 8 : 4);
    for (NSString *key in inputs) {
        id<MTLTexture> texture = inputs[key];
        NSUInteger bytes = replay_pixel_bytes(texture.pixelFormat);
        if (!bytes || texture.textureType != MTLTextureType2D || texture.framebufferOnly ||
            texture.width > 8192 || texture.height > 8192) return NO;
        total += bytes * texture.width * texture.height;
        if (total > 256 * 1024 * 1024) return NO;
        MTLTextureDescriptor *desc = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:texture.pixelFormat
            width:texture.width height:texture.height mipmapped:NO];
        desc.storageMode = MTLStorageModeShared;
        id<MTLTexture> copy = [gpu newTextureWithDescriptor:desc];
        if (!copy) return NO;
        copies[key] = copy;
    }
    id<MTLTexture> real = replay_target(gpu, width, height);
    id<MTLTexture> guarded = guardState ? replay_target(gpu, width, height) : nil;
    if (!real || (guardState && !guarded)) return NO;
    id<MTLBlitCommandEncoder> blit = [commands blitCommandEncoder];
    if (barrier) [blit waitForFence:barrier];
    for (NSString *key in copies) {
        id<MTLTexture> texture = inputs[key];
        [blit copyFromTexture:texture sourceSlice:0 sourceLevel:0 sourceOrigin:MTLOriginMake(0, 0, 0)
                   sourceSize:MTLSizeMake(texture.width, texture.height, 1)
                    toTexture:copies[key] destinationSlice:0 destinationLevel:0 destinationOrigin:MTLOriginMake(0, 0, 0)];
    }
    if (barrier) [blit updateFence:barrier];
    [blit endEncoding];
    replay_draw(commands, presentState, inputs, real, NO, linear, fit, barrier);
    if (guarded) replay_draw(commands, guardState, inputs, guarded, YES, linear, fit, barrier);
    [commands addCompletedHandler:^(id<MTLCommandBuffer> done) {
        if (done.status != MTLCommandBufferStatusCompleted) {
            fprintf(stderr, "frame capture GPU error: %s\n", done.error.description.UTF8String);
            return;
        }
        void (^save)(void) = ^{
            @autoreleasepool {
                NSMutableDictionary *planes = [NSMutableDictionary dictionary];
                for (NSString *key in copies) {
                    id<MTLTexture> texture = copies[key];
                    planes[key] = @{@"width": @(texture.width), @"height": @(texture.height),
                        @"format": @(texture.pixelFormat), @"bytes": replay_pixels(texture)};
                }
                NSMutableDictionary *bundle = [@{@"version": @1, @"frame": @(frame), @"synthetic": @(synthetic),
                    @"device": gpu.name, @"width": @(width), @"height": @(height), @"linear": @(linear),
                    @"fit": @(fit), @"planes": planes, @"real": replay_pixels(real)} mutableCopy];
                if (guarded) bundle[@"guard"] = replay_pixels(guarded);
                NSError *error = nil;
                NSData *data = [NSPropertyListSerialization dataWithPropertyList:bundle
                    format:NSPropertyListBinaryFormat_v1_0 options:0 error:&error];
                if (![data writeToFile:path options:NSDataWritingWithoutOverwriting error:&error])
                    fprintf(stderr, "frame capture failed: %s\n", error.description.UTF8String);
                else fprintf(stderr, "frame saved: %s\n", path.UTF8String);
            }
        };
        if (synthetic) save();
        else dispatch_async(dispatch_get_global_queue(QOS_CLASS_UTILITY, 0), save);
    }];
    return YES;
}

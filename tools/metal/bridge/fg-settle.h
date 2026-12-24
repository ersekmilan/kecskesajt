// WINMAC_METALFX_FG_SETTLE (fg-settle-source.h) on the Metal 4 presenter: the optical flow between the two real
// pictures, encoded before the projection it helps. Included by mtl4-fx.h; its caller holds submit_lock.
enum { FG_FLOW_DIV = 2, FG_FLOW_LEVELS = 6, FG_FLOW_WIDE = 8, FG_FLOW_FINE = 4 };
static id<MTLComputePipelineState> fg_flow_luma, fg_flow_search[3], fg_flow_median, fg_flow_widen, fg_flow_half, fg_flow_histo, fg_flow_differ, fg_flow_verdict, fg_flow_light, fg_flow_dim;
static id<MTLTexture> fg_flow_pic[2], fg_flow_level[2][FG_FLOW_LEVELS], fg_flow_vec[2][FG_FLOW_LEVELS];
static id<MTLBuffer> fg_flow_field, fg_flow_scene, fg_flow_bins;
static NSUInteger fg_flow_w, fg_flow_h, fg_flow_ow, fg_flow_oh;
static BOOL fg_flow_failed;

static void fg_flow_release(void)
{
    for (int i = 0; i < 2; i++) {
        if (fg_flow_pic[i]) defer_unresident(fg_flow_pic[i]);
        fg_flow_pic[i] = nil;
        for (int k = 0; k < FG_FLOW_LEVELS; k++) {
            if (fg_flow_vec[i][k]) defer_unresident(fg_flow_vec[i][k]);
            fg_flow_vec[i][k] = fg_flow_level[i][k] = nil;
        }
    }
    if (fg_flow_field) defer_unresident(fg_flow_field);
    if (fg_flow_scene) defer_unresident(fg_flow_scene);
    if (fg_flow_bins) defer_unresident(fg_flow_bins);
    fg_flow_field = fg_flow_scene = fg_flow_bins = nil;
    fg_flow_w = fg_flow_h = 0;
}

static id<MTLComputePipelineState> fg_flow_kernel(id<MTLLibrary> lib, NSString *name, int radius, bool top, bool finest)
{
    MTLFunctionConstantValues *v = [MTLFunctionConstantValues new];
    [v setConstantValue:&radius type:MTLDataTypeInt atIndex:0];
    [v setConstantValue:&top type:MTLDataTypeBool atIndex:1];
    [v setConstantValue:&finest type:MTLDataTypeBool atIndex:2];
    NSError *e = nil;
    id<MTLFunction> f = [lib newFunctionWithName:name constantValues:v error:&e];
    id<MTLComputePipelineState> p = f ? [device newComputePipelineStateWithFunction:f error:&e] : nil;
    if (!p) {
        fprintf(stderr, "winmac_metal: FG settle: %s: %s\n", name.UTF8String, e.localizedDescription.UTF8String ?: "not made");
        fg_flow_failed = YES;
    }
    return p;
}

// Programs once, textures for this output size. NO: this and later pictures go without the step.
static BOOL fg_flow_init(NSUInteger outW, NSUInteger outH)
{
    if (fg_flow_failed) return NO;
    if (!fg_flow_luma) {
        NSError *e = nil;
        id<MTLLibrary> lib = [device newLibraryWithSource:FG_FLOW_SOURCE options:nil error:&e];
        if (!lib) {
            fprintf(stderr, "winmac_metal: FG settle: flow: %s\n", e.localizedDescription.UTF8String ?: "not compiled");
            fg_flow_failed = YES;
            return NO;
        }
        fg_flow_search[0] = fg_flow_kernel(lib, @"search", FG_FLOW_WIDE, true, false);
        fg_flow_search[1] = fg_flow_kernel(lib, @"search", FG_FLOW_WIDE, false, false);
        fg_flow_search[2] = fg_flow_kernel(lib, @"search", FG_FLOW_FINE, false, true);
        fg_flow_median = fg_flow_kernel(lib, @"median9", 8, false, false);
        fg_flow_widen = fg_flow_kernel(lib, @"widen", 8, false, false);
        fg_flow_half = fg_flow_kernel(lib, @"half_time", 8, false, false);
        fg_flow_histo = fg_flow_kernel(lib, @"histo", 8, false, false);
        fg_flow_differ = fg_flow_kernel(lib, @"differ", 8, false, false);
        fg_flow_verdict = fg_flow_kernel(lib, @"verdict", 8, false, false);
        fg_flow_light = fg_flow_kernel(lib, @"light", 8, false, false);
        fg_flow_dim = fg_flow_kernel(lib, @"dim", 8, false, false);
        fg_flow_luma = fg_flow_kernel(lib, @"luma", 8, false, false);
        if (fg_flow_failed) return NO;
    }
    NSUInteger w = outW / FG_FLOW_DIV, h = outH / FG_FLOW_DIV;
    if (fg_flow_w == w && fg_flow_h == h && fg_flow_ow == outW && fg_flow_oh == outH) return YES;
    fg_flow_release();
    BOOL ok = YES;
    for (int i = 0; i < 2; i++) {
        MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatR8Unorm width:w height:h mipmapped:YES];
        d.mipmapLevelCount = FG_FLOW_LEVELS;
        d.usage = MTLTextureUsageShaderRead | MTLTextureUsageShaderWrite | MTLTextureUsagePixelFormatView;
        d.storageMode = MTLStorageModePrivate;
        fg_flow_pic[i] = [device newTextureWithDescriptor:d];
        ok = ok && fg_flow_pic[i];
        if (fg_flow_pic[i]) make_resident(fg_flow_pic[i]);
        for (int k = 0; ok && k < FG_FLOW_LEVELS; k++) {
            fg_flow_level[i][k] = [fg_flow_pic[i] newTextureViewWithPixelFormat:MTLPixelFormatR8Unorm textureType:MTLTextureType2D
                                                                         levels:NSMakeRange(k, 1) slices:NSMakeRange(0, 1)];
            MTLTextureDescriptor *v = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRG16Sint
                width:((w >> k) + 7) / 8 height:((h >> k) + 7) / 8 mipmapped:NO];
            v.usage = MTLTextureUsageShaderRead | MTLTextureUsageShaderWrite;
            v.storageMode = MTLStorageModePrivate;
            fg_flow_vec[i][k] = [device newTextureWithDescriptor:v];
            ok = fg_flow_level[i][k] && fg_flow_vec[i][k];
            if (fg_flow_vec[i][k]) make_resident(fg_flow_vec[i][k]);
        }
    }
    if (ok) {
        NSUInteger blocks = fg_flow_vec[0][0].width * fg_flow_vec[0][0].height;
        fg_flow_field = [device newBufferWithLength:blocks * 8 options:MTLResourceStorageModePrivate];
        fg_flow_scene = [device newBufferWithLength:256 + ((outW + 7) / 8) * ((outH + 7) / 8) * 16 options:MTLResourceStorageModePrivate];
        fg_flow_bins = [device newBufferWithLength:18 * 256 * 4 options:MTLResourceStorageModePrivate];
        ok = fg_flow_field && fg_flow_scene && fg_flow_bins;
        if (fg_flow_field) make_resident(fg_flow_field);
        if (fg_flow_scene) make_resident(fg_flow_scene);
        if (fg_flow_bins) make_resident(fg_flow_bins);
    }
    if (!ok) {
        fg_flow_release();
        fg_flow_failed = YES;
        fprintf(stderr, "winmac_metal: FG settle: no memory for the flow, going without it\n");
        return NO;
    }
    fg_flow_ow = outW;
    fg_flow_oh = outH;
    fg_flow_w = w;
    fg_flow_h = h;
    return YES;
}

static void fg_flow_encode(id<MTL4ComputeCommandEncoder> ce, id<MTL4ArgumentTable> at, id<MTLTexture> current, id<MTLTexture> previous,
                           id<MTLTexture> motion, u64 scale)
    API_AVAILABLE(macos(26.0))
{
#define FLOW_SIZE(t) MTLSizeMake((t).width, (t).height, 1)
#define FLOW_THEN(a, b) [ce barrierAfterEncoderStages:(a) beforeEncoderStages:(b) visibilityOptions:MTL4VisibilityOptionDevice]
    MTLSize eight = MTLSizeMake(8, 8, 1), one = MTLSizeMake(1, 1, 1);
    id<MTLTexture> pictures[2] = { current, previous };
    [ce setComputePipelineState:fg_flow_luma];
    for (int i = 0; i < 2; i++) {
        [at setTexture:pictures[i].gpuResourceID atIndex:0];
        [at setTexture:fg_flow_level[i][0].gpuResourceID atIndex:1];
        [ce dispatchThreads:FLOW_SIZE(fg_flow_level[i][0]) threadsPerThreadgroup:eight];
    }
    FLOW_THEN(MTLStageDispatch, MTLStageBlit);
    for (int i = 0; i < 2; i++) [ce generateMipmapsForTexture:fg_flow_pic[i]];
    [ce fillBuffer:fg_flow_field range:NSMakeRange(0, fg_flow_field.length) value:0];
    [ce fillBuffer:fg_flow_bins range:NSMakeRange(0, fg_flow_bins.length) value:0];
    FLOW_THEN(MTLStageBlit, MTLStageDispatch);
    for (int k = FG_FLOW_LEVELS - 1; k >= 0; k--) {
        int which = k == FG_FLOW_LEVELS - 1 ? 0 : k ? 1 : 2, side = 8 + 2 * (k ? FG_FLOW_WIDE : FG_FLOW_FINE);
        [ce setComputePipelineState:fg_flow_search[which]];
        [at setTexture:fg_flow_level[0][k].gpuResourceID atIndex:0];
        [at setTexture:fg_flow_level[1][k].gpuResourceID atIndex:1];
        [at setTexture:fg_flow_vec[0][k].gpuResourceID atIndex:2];
        [at setTexture:fg_flow_vec[1][k].gpuResourceID atIndex:3];
        [ce setThreadgroupMemoryLength:128 atIndex:0];
        [ce setThreadgroupMemoryLength:(NSUInteger)(side * side * 2 + 15) & ~(NSUInteger)15 atIndex:1];
        [ce setThreadgroupMemoryLength:16 atIndex:2];
        [ce dispatchThreadgroups:FLOW_SIZE(fg_flow_vec[1][k]) threadsPerThreadgroup:MTLSizeMake(64, 1, 1)];
        FLOW_THEN(MTLStageDispatch, MTLStageDispatch);
        [ce setComputePipelineState:fg_flow_median];
        [at setTexture:fg_flow_vec[1][k].gpuResourceID atIndex:0];
        [at setTexture:fg_flow_vec[0][k].gpuResourceID atIndex:1];
        [ce dispatchThreads:FLOW_SIZE(fg_flow_vec[0][k]) threadsPerThreadgroup:eight];
        FLOW_THEN(MTLStageDispatch, MTLStageDispatch);
        if (!k) break;
        [ce setComputePipelineState:fg_flow_widen];
        [at setTexture:fg_flow_vec[0][k].gpuResourceID atIndex:0];
        [at setTexture:fg_flow_vec[0][k - 1].gpuResourceID atIndex:1];
        [at setTexture:fg_flow_level[0][k - 1].gpuResourceID atIndex:2];
        [at setTexture:fg_flow_level[1][k - 1].gpuResourceID atIndex:3];
        [ce dispatchThreads:FLOW_SIZE(fg_flow_vec[0][k - 1]) threadsPerThreadgroup:eight];
        FLOW_THEN(MTLStageDispatch, MTLStageDispatch);
    }
    [ce setComputePipelineState:fg_flow_half];
    [at setTexture:fg_flow_vec[0][0].gpuResourceID atIndex:0];
    [at setTexture:fg_flow_pic[0].gpuResourceID atIndex:1];
    [at setTexture:fg_flow_pic[1].gpuResourceID atIndex:2];
    [at setAddress:fg_flow_field.gpuAddress atIndex:0];
    [ce dispatchThreads:FLOW_SIZE(fg_flow_vec[0][0]) threadsPerThreadgroup:eight];
    [ce setComputePipelineState:fg_flow_light]; // behind the scene check's place in its buffer
    [at setTexture:current.gpuResourceID atIndex:0];
    [at setTexture:previous.gpuResourceID atIndex:1];
    [at setAddress:fg_flow_scene.gpuAddress atIndex:0];
    [ce dispatchThreads:MTLSizeMake((current.width + 7) / 8, (current.height + 7) / 8, 1) threadsPerThreadgroup:eight];
    [ce setComputePipelineState:fg_flow_dim]; // the pictures as for the light
    [at setTexture:motion.gpuResourceID atIndex:2];
    [at setAddress:scale atIndex:1];
    [ce dispatchThreadgroups:one threadsPerThreadgroup:MTLSizeMake(128, 1, 1)];
    [ce setComputePipelineState:fg_flow_histo];
    [at setTexture:fg_flow_level[0][1].gpuResourceID atIndex:0];
    [at setTexture:fg_flow_level[1][1].gpuResourceID atIndex:1];
    [at setAddress:fg_flow_bins.gpuAddress atIndex:0];
    [ce dispatchThreads:FLOW_SIZE(fg_flow_level[0][1]) threadsPerThreadgroup:eight];
    FLOW_THEN(MTLStageDispatch, MTLStageDispatch);
    [ce setComputePipelineState:fg_flow_differ];
    [at setAddress:fg_flow_bins.gpuAddress atIndex:0];
    [at setAddress:fg_flow_scene.gpuAddress atIndex:1];
    [ce dispatchThreads:MTLSizeMake(27, 1, 1) threadsPerThreadgroup:one];
    FLOW_THEN(MTLStageDispatch, MTLStageDispatch);
    [ce setComputePipelineState:fg_flow_verdict];
    [at setAddress:fg_flow_scene.gpuAddress atIndex:0];
    [ce dispatchThreads:one threadsPerThreadgroup:one];
    FLOW_THEN(MTLStageDispatch, MTLStageDispatch);
#undef FLOW_SIZE
#undef FLOW_THEN
}

// Whether the next made picture is this step's.
static BOOL fg_settle_now(void)
{
    int mode = fg_settle_mode();
    if (!mode || fg_flow_failed || fg_project_failed || !fg_settle_pso) return NO;
    return mode == 1 || (now_ns() / 8000000000ull) % 2 == 0;
}

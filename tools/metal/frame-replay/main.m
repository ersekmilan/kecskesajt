#import <Metal/Metal.h>
#import <AppKit/AppKit.h>
#include "bridge-source.h"
#include "frame-capture.h"
#include "compute-capture.h"

static void check(BOOL ok, NSString *reason)
{
    if (!ok) {
        fprintf(stderr, "%s\n", reason.UTF8String);
        exit(1);
    }
}

static NSString *absolute_path(NSString *path)
{
    if (!path.isAbsolutePath) path = [NSFileManager.defaultManager.currentDirectoryPath stringByAppendingPathComponent:path];
    return path.stringByStandardizingPath;
}

static NSUInteger number(id value, NSUInteger max)
{
    check([value isKindOfClass:NSNumber.class] && [value doubleValue] >= 0 &&
          [value doubleValue] <= max && [value doubleValue] == [value unsignedIntegerValue],
          @"Invalid frame metadata");
    return [value unsignedIntegerValue];
}

static id<MTLRenderPipelineState> pipeline(id<MTLLibrary> library, NSString *fragment)
{
    MTLRenderPipelineDescriptor *desc = [MTLRenderPipelineDescriptor new];
    desc.vertexFunction = [library newFunctionWithName:@"present_vertex"];
    desc.fragmentFunction = [library newFunctionWithName:fragment];
    desc.colorAttachments[0].pixelFormat = MTLPixelFormatBGRA8Unorm;
    NSError *error = nil;
    id<MTLRenderPipelineState> state = [library.device newRenderPipelineStateWithDescriptor:desc error:&error];
    check(state != nil, error.description);
    return state;
}

static id<MTLTexture> upload(id<MTLDevice> gpu, MTLPixelFormat format, NSUInteger width, NSUInteger height, NSData *data)
{
    NSUInteger row = width * replay_pixel_bytes(format);
    check(width && height && row && [data isKindOfClass:NSData.class] && data.length == row * height, @"Invalid plane");
    MTLTextureDescriptor *desc = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:format width:width height:height mipmapped:NO];
    desc.storageMode = MTLStorageModeShared;
    desc.usage = MTLTextureUsageShaderRead;
    id<MTLTexture> texture = [gpu newTextureWithDescriptor:desc];
    check(texture != nil, @"Cannot allocate plane");
    [texture replaceRegion:MTLRegionMake2D(0, 0, width, height) mipmapLevel:0 withBytes:data.bytes bytesPerRow:row];
    return texture;
}

static void finish(id<MTLCommandBuffer> commands)
{
    [commands commit];
    [commands waitUntilCompleted];
    check(commands.status == MTLCommandBufferStatusCompleted, commands.error.description ?: @"Metal command failed");
}

static void fixture(NSString *path, id<MTLCommandQueue> queue, id<MTLLibrary> library, BOOL guard)
{
    check(![[NSFileManager defaultManager] fileExistsAtPath:path], @"Output exists");
    NSMutableDictionary *inputs = [NSMutableDictionary dictionary];
    for (NSString *key in guard ? @[@"current", @"previous", @"middle"] : @[@"current"]) {
        NSMutableData *image = [NSMutableData dataWithLength:1664 * 936 * 4];
        uint32_t *pixels = image.mutableBytes;
        int shift = [key isEqual:@"previous"] ? 0 : [key isEqual:@"middle"] ? 12 : 24;
        for (int row = 0; row < 936; row++) {
            for (int col = 0; col < 1664; col++) {
                uint32_t color = 0xff301810u + (col / 16) + ((row / 8) << 8);
                if (abs(col - 720 - shift) < 240 && abs(row - 440) < 165) color = 0xff90bbf0;
                if (shift == 12 && col > 230 && col < 390 && row > 400 && row < 500) color = 0xff777777;
                pixels[row * 1664 + col] = color;
            }
        }
        inputs[key] = upload(queue.device, MTLPixelFormatRGBA8Unorm, 1664, 936, image);
    }
    if (guard) {
        NSMutableData *depth = [NSMutableData dataWithLength:832 * 464 * 4];
        NSMutableData *motion = [NSMutableData dataWithLength:depth.length];
        for (int index = 0; index < 832 * 464; index++) {
            BOOL moving = abs(index % 832 - 372) < 120 && abs(index / 832 - 220) < 82;
            ((float *)depth.mutableBytes)[index] = moving ? 0.9f : 0.1f;
            ((uint16_t *)motion.mutableBytes)[index * 2] = moving ? 0x4a00 : 0;
        }
        inputs[@"depth"] = upload(queue.device, MTLPixelFormatR32Float, 832, 464, depth);
        inputs[@"motion"] = upload(queue.device, MTLPixelFormatRG16Float, 832, 464, motion);
    }
    id<MTLCommandBuffer> commands = [queue commandBuffer];
    id<MTLFence> fence = [queue.device newFence];
    id<MTLBlitCommandEncoder> seed = [commands blitCommandEncoder];
    [seed updateFence:fence];
    [seed endEncoding];
    check(replay_capture(path, 42, commands, inputs, 1664, 936, guard, YES,
          pipeline(library, guard ? @"present_linear_fragment" : @"present_fragment"),
          guard ? pipeline(library, @"fg_guard_fragment") : nil, fence, YES),
          @"Cannot capture. Choose a path outside the WinMac source tree.");
    finish(commands);
    check([[NSFileManager defaultManager] fileExistsAtPath:path], @"No frame written");
}

#include "compute-replay.h"
#include <stdatomic.h>
#include "matmul-dispatch.h"
#include "matmul-replay.h"
#include "matmul-native.h"
#include "matmul-dxil.h"
#include "matmul-layout.h"
#include "../bridge/shadow-blur.h"
#include "shadow-replay.h"
#include "../bridge/shadow-mask.h"
#include "ballot-replay.h"
#include "exchange-replay.h"
#include "mask-replay.h"


static NSDictionary *load(NSString *path)
{
    NSFileManager *files = NSFileManager.defaultManager;
    NSDictionary *info = [files attributesOfItemAtPath:path error:nil];
    check([info.fileType isEqual:NSFileTypeRegular] && info.fileSize <= 257 * 1024 * 1024, @"Invalid frame file or size");
    NSData *data = [NSData dataWithContentsOfFile:path options:NSDataReadingMappedIfSafe error:nil];
    check(data.length >= 8 && !memcmp(data.bytes, "bplist00", 8), @"Expected binary Metal frame");
    NSDictionary *frame = [NSPropertyListSerialization propertyListWithData:data options:0 format:nil error:nil];
    check([frame isKindOfClass:NSDictionary.class], @"Invalid frame");
    NSUInteger version = number(frame[@"version"], 2);
    if (version == 2) {
        if ([frame[@"kernel"] isEqual:layoutName]) layoutValidate(frame);
        else if ([frame[@"kernel"] isEqual:mmName]) mmValidate(frame);
        else if ([frame[@"kernel"] isEqual:@"density_shadow"]) shadowValidate(frame);
        else if ([frame[@"kernel"] isEqual:@"mask_flags"]) maskValidate(frame);
        else v2Validate(frame);
        return frame;
    }
    check(version == 1, @"Unsupported frame");
    NSUInteger width = number(frame[@"width"], 8192), height = number(frame[@"height"], 8192);
    BOOL guard = frame[@"guard"] != nil;
    NSDictionary *planes = frame[@"planes"];
    check(width && height && [planes isKindOfClass:NSDictionary.class] && planes.count == (guard ? 5 : 1), @"Invalid frame layout");
    NSUInteger total = 0;
    for (NSString *key in guard ? @[@"real", @"guard"] : @[@"real"]) {
        NSData *bytes = frame[key];
        check([bytes isKindOfClass:NSData.class] && bytes.length == width * height * 4, @"Invalid reference image");
        total += bytes.length;
    }
    printf("frame=%lu synthetic=%lu output=%lux%lu linear=%lu fit=%lu\n",
        number(frame[@"frame"], UINT32_MAX), number(frame[@"synthetic"], 1), width, height,
        number(frame[@"linear"], 1), number(frame[@"fit"], 1));
    for (NSString *key in guard ? @[@"current", @"previous", @"middle", @"depth", @"motion"] : @[@"current"]) {
        NSDictionary *plane = planes[key];
        check([plane isKindOfClass:NSDictionary.class], @"Missing plane");
        NSUInteger cols = number(plane[@"width"], 8192), rows = number(plane[@"height"], 8192);
        NSUInteger format = number(plane[@"format"], 1024);
        NSUInteger size = cols * rows * replay_pixel_bytes(format);
        NSData *bytes = plane[@"bytes"];
        check(size && [bytes isKindOfClass:NSData.class] && bytes.length == size, @"Invalid plane data");
        total += size;
        printf("%s %lux%lu format=%lu bytes=%lu\n", key.UTF8String, cols, rows, format, size);
    }
    check(total <= 256 * 1024 * 1024, @"Frame exceeds memory limit");
    return frame;
}

static void export_png(NSData *pixels, NSUInteger width, NSUInteger height, NSString *path)
{
    NSBitmapImageRep *rep = [[NSBitmapImageRep alloc] initWithBitmapDataPlanes:NULL pixelsWide:width pixelsHigh:height
        bitsPerSample:8 samplesPerPixel:4 hasAlpha:YES isPlanar:NO colorSpaceName:NSDeviceRGBColorSpace
        bytesPerRow:width * 4 bitsPerPixel:32];
    const uint8_t *source = pixels.bytes;
    uint8_t *dest = rep.bitmapData;
    check(dest != NULL, @"Cannot allocate preview");
    for (NSUInteger offset = 0; offset < pixels.length; offset += 4) {
        dest[offset] = source[offset + 2];
        dest[offset + 1] = source[offset + 1];
        dest[offset + 2] = source[offset];
        dest[offset + 3] = 255;
    }
    NSData *png = [rep representationUsingType:NSBitmapImageFileTypePNG properties:@{}];
    check(replay_outside_tree(path) && [png writeToFile:path options:NSDataWritingWithoutOverwriting error:nil], @"Cannot write preview");
}

static BOOL run(NSDictionary *frame, id<MTLCommandQueue> queue, id<MTLLibrary> library, int count, NSString *output)
{
    NSUInteger width = [frame[@"width"] unsignedIntegerValue], height = [frame[@"height"] unsignedIntegerValue];
    BOOL linear = [frame[@"linear"] boolValue], fit = [frame[@"fit"] boolValue];
    NSMutableDictionary *inputs = [NSMutableDictionary dictionary];
    for (NSString *key in frame[@"planes"]) {
        NSDictionary *plane = frame[@"planes"][key];
        inputs[key] = upload(queue.device, [plane[@"format"] unsignedIntegerValue], [plane[@"width"] unsignedIntegerValue],
                             [plane[@"height"] unsignedIntegerValue], plane[@"bytes"]);
    }
    BOOL match = YES;
    for (NSString *key in frame[@"guard"] ? @[@"real", @"guard"] : @[@"real"]) {
        BOOL guard = [key isEqual:@"guard"];
        id<MTLRenderPipelineState> state = pipeline(library, guard ? @"fg_guard_fragment" :
            linear ? @"present_linear_fragment" : @"present_fragment");
        id<MTLTexture> target = replay_target(queue.device, width, height);
        check(target != nil, @"Cannot allocate output");
        NSMutableArray *times = [NSMutableArray array];
        for (int sample = -1; sample < count; sample++) @autoreleasepool {
            id<MTLCommandBuffer> commands = [queue commandBuffer];
            replay_draw(commands, state, inputs, target, guard, linear, fit, nil);
            finish(commands);
            if (sample >= 0) [times addObject:@((commands.GPUEndTime - commands.GPUStartTime) * 1000)];
        }
        [times sortUsingSelector:@selector(compare:)];
        NSData *pixels = replay_pixels(target);
        const uint8_t *actual = pixels.bytes, *expected = [frame[key] bytes];
        NSUInteger changed = 0;
        int peak = 0;
        for (NSUInteger offset = 0; offset < pixels.length; offset += 4) {
            changed += memcmp(actual + offset, expected + offset, 4) != 0;
            for (int channel = 0; channel < 4; channel++) {
                int diff = abs(actual[offset + channel] - expected[offset + channel]);
                if (diff > peak) peak = diff;
            }
        }
        printf("%s samples=%d gpu_median_ms=%.4f changed_pixels=%lu max_delta=%d\n",
               key.UTF8String, count, ([times[(count-1)/2] doubleValue] + [times[count/2] doubleValue]) / 2, changed, peak);
        if (changed) match = NO;
        if (output) export_png(pixels, width, height, [output stringByAppendingPathComponent:[key stringByAppendingString:@".png"]]);
    }
    return match;
}

int main(int argc, char **argv)
{
    @autoreleasepool {
        NSString *usage = @"frame-replay.sh fixture|single|motion|depth-motion|lighting|reflection|matmul|inspect FILE  or  matmul-layout|matmul-wide FILE [M K N]  or  compare-dxil|compare-mixed VSH2_FILE FILE [iterations [new-output-directory]]  or  replay|compare|profile|compare-raise|profile-raise|compare-matmul FILE [iterations [new-output-directory]]  or  trace FILE OUTPUT.gputrace";
        check(argc >= 3, usage);
        NSString *mode = @(argv[1]);
        if ([mode isEqual:@"shadow"]) {
            check(argc == 4 || argc == 5, @"shadow FILE RADIUS [256|512]");
            shadowFixture(absolute_path(@(argv[2])), argv[3], argc == 5 ? argv[4] : NULL);
            return 0;
        }
        if ([mode isEqual:@"masks"]) {
            check(argc == 4, @"masks FILE empty|corner|center|edge|scattered|full");
            maskFixture(absolute_path(@(argv[2])), @(argv[3]));
            return 0;
        }
        BOOL exchange = [mode isEqual:@"compare-exchange"] || [mode isEqual:@"compare-ballot"];
        if (exchange || [mode isEqual:@"compare-shadow"] || [mode isEqual:@"compare-masks"]) {
            check(argc >= 4 && argc <= 6, @"Expected axis, file and optional count and output directory");
            NSDictionary *sample = load(absolute_path(@(argv[3])));
            long iterations = argc > 4 ? strtol(argv[4], NULL, 10) : 100;
            check(iterations > 0 && iterations <= 1000 &&
                  (argc <= 4 || !argv[4][strspn(argv[4], "0123456789")]), @"Invalid count");
            NSString *output = argc == 6 ? absolute_path(@(argv[5])) : nil;
            if (exchange || [mode isEqual:@"compare-masks"]) {
                check([sample[@"kernel"] isEqual:@"mask_flags"], @"Expected mask flags");
                return maskRun(sample, @(argv[2]), (int)iterations, output, mode) ? 0 : 2;
            }
            check([sample[@"kernel"] isEqual:@"density_shadow"], @"Expected a density shadow sample");
            return shadowRun(sample, @(argv[2]), (int)iterations, output) ? 0 : 2;
        }
        if ([mode isEqual:@"matmul-layout"] || [mode isEqual:@"matmul-wide"]) {
            check(argc == 3 || argc == 6, @"matmul-layout|matmul-wide FILE [M K N] (multiples of 8)");
            layoutFixture(absolute_path(@(argv[2])),argc == 6 ? argv+3 : NULL,[mode isEqual:@"matmul-wide"]);
            return 0;
        }
        BOOL compare = [mode isEqual:@"compare"];
        BOOL compareRaise = [mode isEqual:@"compare-raise"] || [mode isEqual:@"profile-raise"];
        BOOL split = [mode isEqual:@"profile"] || [mode isEqual:@"profile-raise"];
        BOOL original = [mode isEqual:@"compare-dxil"];
        BOOL compareMatrix = [mode isEqual:@"compare-matmul"] || original;
        BOOL play = [mode isEqual:@"replay"] || compare || split || compareRaise || compareMatrix, inspect = [mode isEqual:@"inspect"], single = [mode isEqual:@"single"];
        NSString *kernel = @{@"motion":v2Motion, @"depth-motion":v2MotionDepth, @"lighting":v2GatherFast, @"reflection":v2Hold}[mode];
        BOOL trace = [mode isEqual:@"trace"];
        if ([mode isEqual:@"matmul"]) {
            check(argc == 3,usage);
            mmFixture(absolute_path(@(argv[2])));
            return 0;
        }
        check(trace ? argc == 4 : play ? argc <= 5 : argc == 3 && (kernel || inspect || single || [mode isEqual:@"fixture"]), usage);
        NSString *path = absolute_path(@(argv[2]));
        NSDictionary *frame = play || inspect || trace ? load(path) : nil;
        if (inspect) return 0;
        check(![frame[@"kernel"] isEqual:@"density_shadow"], @"Use compare-shadow with the original shader cache");
        check(![frame[@"kernel"] isEqual:@"mask_flags"], @"Use compare-masks with the original shader cache");
        BOOL compute = kernel || [frame[@"version"] isEqual:@2];
        BOOL aligned = [frame[@"kernel"] isEqual:layoutName];
        if (original) check(aligned, @"compare-dxil requires a matmul-layout sample");
        BOOL matrix = aligned || (compute && [frame[@"kernel"] isEqual:mmName]);
        if (compareMatrix) check(matrix, @"compare-matmul requires a matrix fixture");
        if (matrix) check(trace || compareMatrix || [mode isEqual:@"replay"],usage);
        if (split) check(compute, @"profile requires a V2 frame");
        if (compare || compareRaise) check(v2IsLighting(frame[@"kernel"]), @"compare requires a V2 lighting frame");
        id<MTLDevice> gpu = MTLCreateSystemDefaultDevice();
        id<MTLCommandQueue> queue = [gpu newCommandQueue];
        check(queue != nil, @"Metal device unavailable");
        NSError *error = nil;
        MTLCompileOptions *options = [MTLCompileOptions new];
        if (aligned) options.mathMode = MTLMathModeSafe;
        id<MTLLibrary> library = aligned ? [gpu newLibraryWithSource:layoutSource options:options error:&error] :
            matrix ? [gpu newLibraryWithSource:mmSource options:nil error:&error] :
            compute ? v2Library(gpu, kernel ?: frame[@"kernel"]) :
            [gpu newLibraryWithSource:PRESENT_SOURCE options:nil error:&error];
        check(library != nil, error.description);
        printf("device=%s\n", gpu.name.UTF8String);
        if (trace) {
            NSString *destination = absolute_path(@(argv[3]));
            check(replay_outside_tree(destination) && [destination.pathExtension isEqual:@"gputrace"] &&
                  ![NSFileManager.defaultManager fileExistsAtPath:destination], @"Choose a new .gputrace outside WinMac");
            MTLCaptureManager *manager = MTLCaptureManager.sharedCaptureManager;
            check([manager supportsDestination:MTLCaptureDestinationGPUTraceDocument], @"Metal trace unavailable");
            MTLCaptureDescriptor *desc = [MTLCaptureDescriptor new];
            desc.captureObject = queue;
            desc.destination = MTLCaptureDestinationGPUTraceDocument;
            desc.outputURL = [NSURL fileURLWithPath:destination];
            check([manager startCaptureWithDescriptor:desc error:&error], error.description);
            BOOL match = aligned ? layoutRun(frame,queue,library,1,nil,YES,NO) :
                matrix ? mmRun(frame,queue,library,1,nil,YES) :
                compute ? v2Run(frame, queue, library, 1, nil, NO, NO, NO) : run(frame, queue, library, 1, nil);
            [manager stopCapture];
            check([NSFileManager.defaultManager fileExistsAtPath:destination], @"No trace written");
            return match ? 0 : 2;
        }
        if (!play) {
            if (kernel) v2Fixture(path, queue, library, kernel);
            else fixture(path, queue, library, !single);
            return 0;
        }
        long count = argc >= 4 ? strtol(argv[3], NULL, 10) : 10;
        check(count >= 1 && count <= 1000 && (argc < 4 || !argv[3][strspn(argv[3], "0123456789")]), usage);
        NSString *output = nil;
        if (argc == 5) {
            output = absolute_path(@(argv[4]));
            check(replay_outside_tree(output) && ![NSFileManager.defaultManager fileExistsAtPath:output] &&
                  [NSFileManager.defaultManager createDirectoryAtPath:output withIntermediateDirectories:NO attributes:nil error:nil],
                  @"Choose a new output directory outside WinMac");
        }
        BOOL match = aligned ? layoutRun(frame,queue,library,(int)count,output,compareMatrix,original) :
            matrix ? mmRun(frame,queue,library,(int)count,output,compareMatrix) :
            compute ? v2Run(frame, queue, library, (int)count, output, compare, split, compareRaise) :
            run(frame, queue, library, (int)count, output);
        return match ? 0 : 2;
    }
}

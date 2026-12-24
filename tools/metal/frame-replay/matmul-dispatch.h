static id<MTLComputePipelineState> mmPipeline(id<MTLFunction> function, BOOL hint)
{
    if (@available(macOS 26.0, *)) {
        MTLComputePipelineDescriptor *descriptor = [MTLComputePipelineDescriptor new];
        descriptor.computeFunction = function;
        descriptor.requiredThreadsPerThreadgroup = MTLSizeMake(16,16,1);
        descriptor.maxTotalThreadsPerThreadgroup = 256;
        descriptor.threadGroupSizeIsMultipleOfThreadExecutionWidth = hint;
        id<MTLComputePipelineState> state = [function.device newComputePipelineStateWithDescriptor:descriptor
            options:MTLPipelineOptionNone reflection:nil error:nil];
        if (state.threadExecutionWidth && 256 % state.threadExecutionWidth == 0 &&
            state.maxTotalThreadsPerThreadgroup >= 256) return state;
    }
    return nil;
}

static inline BOOL mmShape(const uint64_t *args)
{
    return args[3] && args[4] == 40 && args[5] == 1 && (args[6] == 1 || args[6] == 2) &&
           args[7] == 1 && args[8] == 16 && args[9] == 16 && args[10] == 1;
}

static inline uint64_t mmFollowers(id<MTLComputeCommandEncoder> encoder, const uint64_t *stream,
                                  uint64_t remaining, uint8_t *arena, uint64_t capacity, uint64_t *used)
{
    const uint64_t *first = stream + 1;
    uint64_t count = 0;
    while (remaining >= 24 && *used <= capacity && capacity - *used >= 48) {
        const uint64_t *next = stream + 13;
        if (stream[12] != stream[0] || next[0] != first[0] || next[1] != first[1] ||
            next[2] != first[2] || !mmShape(next)) break;
        memcpy(arena + *used, (const void *)(uintptr_t)next[3], 40);
        [encoder setBufferOffset:*used atIndex:2];
        [encoder dispatchThreadgroups:MTLSizeMake(1,next[6],1) threadsPerThreadgroup:MTLSizeMake(16,16,1)];
        *used += 48;
        stream += 12;
        remaining -= 12;
        count++;
    }
    return count;
}

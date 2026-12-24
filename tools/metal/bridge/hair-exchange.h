static BOOL exchangeDigest(const void *data, size_t length, const char *expected)
{
    unsigned char digest[CC_SHA256_DIGEST_LENGTH];
    CC_SHA256(data,(CC_LONG)length,digest);
    char hex[65];
    for (unsigned index=0; index<sizeof digest; index++) snprintf(hex+index*2,3,"%02x",digest[index]);
    return !strcmp(hex,expected);
}

static id<MTLComputePipelineState> exchangePipeline(const void *original) API_AVAILABLE(macos(26.0))
{
    const char *path=getenv("WINMAC_EXCHANGE_DXIL");
    const char *enabled=getenv("WINMAC_EXCHANGE_28");
    if (!enabled || strcmp(enabled,"1") || !path || path[0]!='/') return nil;
    if (!exchangeDigest(original,281460,"57956b6b528faeb2377a294255c60425c54f01982daa0561fa0d73fd3026e241")) return nil;
    NSData *program=[NSData dataWithContentsOfFile:[NSString stringWithUTF8String:path]];
    if (program.length!=281080 ||
        !exchangeDigest(program.bytes,program.length,"aa75f88c4d1b76ce79dade09fb2645c3cc410ae770f2a8e6bba4c77650d3ee86")) {
        fprintf(stderr,"exchange28: original pipeline (missing or unmatched variant)\n");
        return nil;
    }
    NSString *json=nil;
    char reason[512]={};
    id<MTLFunction> function=convert((u64)(uintptr_t)program.bytes,program.length,reason,sizeof reason,&json);
    if (not_cached) return nil;
    u64 threads[3]={};
    if (function) three(json,"tg_size",threads);
    if (!function || threads[0]!=8 || threads[1]!=8 || threads[2]!=1) {
        fprintf(stderr,"exchange28: original pipeline (conversion or layout: %s)\n",reason);
        return nil;
    }
    MTLComputePipelineDescriptor *candidate=[MTLComputePipelineDescriptor new];
    candidate.requiredThreadsPerThreadgroup=MTLSizeMake(8,8,1);
    candidate.maxTotalThreadsPerThreadgroup=64;
    candidate.computeFunction=function;
    NSError *error=nil;
    id<MTLComputePipelineState> state=[function.device newComputePipelineStateWithDescriptor:candidate
        options:MTLPipelineOptionNone reflection:nil error:&error];
    if (state.threadExecutionWidth!=32 || state.maxTotalThreadsPerThreadgroup<64) state=nil;
    fprintf(stderr,"exchange28: uniform HairOnly active=%d %s\n",state!=nil,error.localizedDescription.UTF8String ?: "");
    return state;
}

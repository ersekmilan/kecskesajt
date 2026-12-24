#!/bin/sh
set -eu
root=$(cd "$(dirname "$0")/../../.." && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/winmac-matrix.XXXXXX")
trap 'rm -f "$work/check"; rmdir "$work"' EXIT
clang -O2 -fobjc-arc -framework Metal -framework Foundation -I"$root/tools/metal/frame-replay" -x objective-c - -o "$work/check" <<'OBJC'
#import <Metal/Metal.h>
#include <assert.h>
#include "matmul-dispatch.h"
static uint64_t calls;
@interface Recorder : NSObject
@end
@implementation Recorder
- (void)setBufferOffset:(NSUInteger)offset atIndex:(NSUInteger)index {
    assert(index==2 && offset==48*(calls+1));
}
- (void)dispatchThreadgroups:(MTLSize)groups threadsPerThreadgroup:(MTLSize)threads {
    assert(groups.width==1 && groups.height==calls+1 && groups.depth==1);
    assert(threads.width==16 && threads.height==16 && threads.depth==1);
    calls++;
}
@end
int main(void) {
    @autoreleasepool {
        id<MTLComputeCommandEncoder> recorder = (id)[Recorder new];
        uint8_t payload[3][40] = {}, arena[144] = {};
        uint64_t stream[36];
        for (unsigned job=0; job<3; job++) {
            memset(payload[job], job+1, 40);
            uint64_t packet[] = {12<<16|1,77,88,99,(uintptr_t)payload[job],40,1,job==1?1:2,1,16,16,1};
            memcpy(stream+job*12,packet,sizeof packet);
        }
        uint64_t used = 48;
        for (int word=0; word<12; word++) {
            uint64_t original = stream[12+word];
            stream[12+word] = word ? 0 : (1<<16|2);
            assert(mmFollowers(recorder,stream,36,arena,sizeof arena,&used)==0);
            stream[12+word] = original;
        }
        assert(!calls && used==48);
        assert(!mmFollowers(recorder,stream,23,arena,144,&used));
        assert(!mmFollowers(recorder,stream,36,arena,95,&used));
        assert(mmFollowers(recorder,stream,36,arena,96,&used)==1 && calls==1 && used==96);
        calls=0; used=48;
        assert(mmFollowers(recorder,stream,36,arena,144,&used)==2 && calls==2 && used==144);
        assert(!memcmp(arena+48,payload[1],40) && !memcmp(arena+96,payload[2],40));
        puts("MatMul dispatch boundaries passed");
    }
}
OBJC
"$work/check"

#!/bin/sh
# Exercise the CPU decision used before allocating a GPU route buffer.
set -eu
cd "$(dirname "$0")/../../.."
work=$(mktemp -d)
trap 'rm -f "$work/test"; rmdir "$work"' EXIT
clang -fobjc-arc -framework Foundation -framework Metal -Itools/metal/bridge \
    -x objective-c - -o "$work/test" <<'OBJC'
#import <Metal/Metal.h>
#include <assert.h>
#include <stdatomic.h>
#include "shadow-blur.h"

int main(void) {
    for (unsigned axis=0; axis<2; axis++) {
        for (unsigned reason=0; reason<=3; reason++) {
            if (reason==2) continue;
            shadowFeedback(axis,2);
            shadowFeedback(axis,2);
            shadowFeedback(axis,reason);
            assert(shadowProbe(axis));
        }
        for (unsigned miss=0; miss<3; miss++) {
            assert(shadowProbe(axis));
            shadowFeedback(axis,2);
        }
        for (unsigned skipped=0; skipped<60; skipped++) {
            assert(!shadowProbe(axis));
            assert(shadowProbe(1-axis));
        }
        assert(shadowProbe(axis));
        shadowFeedback(axis,0);
        assert(shadowProbe(axis));
    }
}
OBJC
"$work/test"
echo 'Shadow fallback checks passed'

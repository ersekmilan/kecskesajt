#!/bin/sh
set -eu
root=$(cd "$(dirname "$0")/../../.." && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/winmac-pace.XXXXXX")
trap 'rm -f "$work"/check "$work"/tick.log "$work"/report.json; rmdir "$work"' EXIT
clang -arch x86_64 -O2 -fobjc-arc -framework Metal -framework Foundation -framework QuartzCore \
    -iquote "$root/tools/metal/bridge" -x objective-c - -o "$work/check" <<'OBJC'
#import <Metal/Metal.h>
#import <QuartzCore/QuartzCore.h>
#include <assert.h>
#include <os/lock.h>
#include <stdatomic.h>
typedef uint64_t u64;
static os_unfair_lock gap_lock = OS_UNFAIR_LOCK_INIT;
static double gap_last_end;
static _Atomic u64 gap_busy_ns, gap_idle_ns, gap_big_ns, gap_big_n, gap_cbs, gap_late_ns;
static double tl_now(void) { return CACurrentMediaTime(); }
static u64 now_ns(void) { return (u64)(tl_now()*1e9); }
static int ct_on(void) { return getenv("WINMAC_METAL_CPU_TIMES") != NULL; }
#include "frame-pace.h"
@interface TestDrawable : NSObject
@property double presentedTime;
@end
@implementation TestDrawable
- (void)addPresentedHandler:(MTLDrawablePresentedHandler)handler { handler((id)self); }
@end
int main(void) {
    @autoreleasepool {
        id<MTLDevice> gpu = MTLCreateSystemDefaultDevice();
        id<MTLCommandQueue> queue = [gpu newCommandQueue];
        id<MTLResidencySet> set = [gpu newResidencySetWithDescriptor:[MTLResidencySetDescriptor new] error:nil];
        assert(queue && set);
        pace_residency(set);
        for (int index=0;index<8;index++) {
            id<MTLCommandBuffer> commands = [queue commandBuffer];
            commit_timed(commands);
            [commands waitUntilCompleted];
            assert(commands.status == MTLCommandBufferStatusCompleted);
        }
        assert(atomic_load(&pace_pending)==0);
        if (!pace_on()) {
            assert(!atomic_load(&pace_cb.count) && !atomic_load(&pace_rc.count));
            return 0;
        }
        assert(atomic_load(&pace_cb.count)==8 && atomic_load(&pace_rc.count)==1);
        pace_note(&pace_release,200000);
        pace_note(&pace_release,300000);
        pace_frame(101,3,2000000,5000000,1);
        pace_frame(102,0,0,1000000,1);
        TestDrawable *drawable = [TestDrawable new];
        drawable.presentedTime = 1.050;
        pace_display((id)drawable,102,0);
        drawable.presentedTime = 1;
        pace_display((id)drawable,101,0);
        drawable.presentedTime = 1.025;
        pace_display((id)drawable,102,1);
        drawable.presentedTime = 0;
        pace_display((id)drawable,101,1);
    }
}
OBJC
unset WINMAC_METAL_CPU_TIMES
WINMAC_PACE_32=0 "$work/check"
WINMAC_METAL_CPU_TIMES=1 WINMAC_PACE_32=1 "$work/check" 2>"$work/tick.log" || { cat "$work/tick.log"; exit 1; }
WINMAC_PACE_32=1 "$work/check" 2>"$work/tick.log" || { cat "$work/tick.log"; exit 1; }
python3 - "$root/tools/macos/frame-pace.py" "$work/tick.log" <<'PY'
import runpy
import sys
from pathlib import Path

pace = runpy.run_path(sys.argv[1])
lines = Path(sys.argv[2]).read_text().splitlines()
summary = " INFO metal frame summary frame={} fps=20 gpu_ms={} upload_ms=1 present_ms=2 worst_ms=123 skipped=0 gpu_errors=0 unmap_waits=0"
before = "2026-12-14T12:00:00Z" + summary.format(100,30)
middle = "2026-12-14T12:00:05Z" + summary.format(101,40)
end = "2026-12-14T12:00:10Z" + summary.format(102,50)
old = pace["parse"]([before, middle, end])
assert pace["analyze"](old,100,102)["detail"] is None
lines.extend([before, middle, end, "metal hitch: frame=101 ms=50 submit_ms=12 pso_us=1100",
              "2026-12-14T12:00:08Z shader translated hash=12ab cached=false ms=5000",
              "2026-12-14T12:00:11Z shader translated hash=cd34 cached=false ms=5000"])
lines.insert(0, "pace32 interp frame=101 projected=1 gpu_ns=1250000")
data = pace["parse"](lines)
result = pace["analyze"](data,100,102)
assert result["cold_overlap_seconds"]==7 and result["weighted"]["gpu_ms"]==45
detail = result["detail"]
assert detail["shown"]==3 and detail["generated_shown"]==1 and detail["zero_timestamps"]==1
assert detail["missing_real_callbacks"]==0 and detail["orphan_real_callbacks"]==0
metrics = detail["metrics"]
assert metrics["interp_gpu_ms"]["median"] == 1.25 and detail["projected"] == 1
pairs = [dict(frame=f, fg=g, shown_ns=t*1000000)
         for f,g,t in [(2,1,61),(1,0,26),(1,1,11),(2,0,80),(3,1,0),(4,1,111)]]
gaps = pace["detail"](0,4,{}, {}, pairs)["metrics"]
assert gaps["generated_to_real_ms"]["median"] == 15
assert gaps["real_to_generated_ms"]["median"] == 35
assert gaps["pair_imbalance_ms"]["samples"] == 1 and gaps["pair_imbalance_ms"]["median"] == 20
assert abs(metrics["display_ms"]["median"]-25)<0.001
assert metrics["pso_us"]["maximum"]==1100 and metrics["interval_ms"]["samples"]==1
assert metrics["free_us"]["maximum"]==500 and metrics["free_us"]["median"]==250
assert metrics["real_us"]["maximum"]==5000 and metrics["peak"]["maximum"]>=1
assert data[3][102]["cb_n"]==data[3][102]["rc_n"]==0
assert data[3][101]["cb_n"]==8 and data[3][101]["rc_n"]==1
partial = pace["detail"](100,102,{102:data[3][102]}, {}, data[2])
assert partial["metrics"]["interval_ms"] is None and partial["orphan_real_callbacks"] == 1
assert pace["distribution"](range(101))["p99"]==99
try:
    pace["parse"]([before, middle, before])
except ValueError:
    pass
else:
    raise AssertionError("Mixed sessions accepted")
print("Frame pace checks passed")
PY

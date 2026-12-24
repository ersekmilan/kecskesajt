#!/bin/sh
# WINMAC_MTL4_PRESENT_WHEN_DONE (tools/metal/bridge/mtl4-fx.h): presents run once their frame's event has come, one after
# the other in the order asked for, and after the time limit all the same. A real shared event signalled from the CPU; no
# GPU work.
set -eu
REPO="$(cd "$(dirname "$0")/../../.." && pwd)"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/winmac-present-in-turn.XXXXXX")"
trap 'rm -rf "$TMP"' EXIT
{
    cat <<'OBJC'
#import <Metal/Metal.h>
#include <assert.h>
#include <stdatomic.h>
#include <time.h>
#include <unistd.h>
typedef uint64_t u64;
OBJC
    sed -n '/^static int present_when_done(void)/,/^}/p; /^static void present_in_turn(/,/^}/p' "$REPO/tools/metal/bridge/mtl4-fx.h"
    cat <<'OBJC'
static double now(void) { return (double)clock_gettime_nsec_np(CLOCK_UPTIME_RAW) / 1e9; }
int main(void)
{
    @autoreleasepool {
        assert(present_when_done() == (getenv("WINMAC_MTL4_PRESENT_WHEN_DONE") != NULL));
        id<MTLDevice> device = MTLCreateSystemDefaultDevice();
        if (!device) { puts("present-in-turn: no Metal device; skipping"); return 0; }
        id<MTLSharedEvent> ev = [device newSharedEvent];
        static _Atomic int shown;
        static double at[4];
        // Three presents wait; nothing runs before its event, and a later event lets the earlier ones go first.
        for (int i = 0; i < 3; i++) present_in_turn(ev, (u64)(2 * i + 1), 20, ^{ assert(atomic_load(&shown) == i); at[i] = now(); atomic_store(&shown, i + 1); });
        usleep(60000);
        assert(atomic_load(&shown) == 0);
        double t = now();
        ev.signaledValue = 1;
        while (atomic_load(&shown) < 1 && now() - t < 2) usleep(100);
        assert(atomic_load(&shown) == 1 && at[0] >= t);
        printf("present-in-turn: %.0f us from the event to the present\n", (at[0] - t) * 1e6);
        usleep(30000);
        assert(atomic_load(&shown) == 1);
        ev.signaledValue = 6;
        t = now();
        while (atomic_load(&shown) < 3 && now() - t < 2) usleep(100);
        assert(atomic_load(&shown) == 3 && at[2] >= at[1]);
        // An event that never comes: after the limit it runs all the same.
        t = now();
        present_in_turn(ev, 100, 1, ^{ at[3] = now(); atomic_store(&shown, 4); });
        while (atomic_load(&shown) < 4 && now() - t < 4) usleep(1000);
        assert(atomic_load(&shown) == 4 && at[3] - t > 0.9 && at[3] - t < 2.0);
        puts("present-in-turn: PASS");
    }
    return 0;
}
OBJC
} > "$TMP/test.m"
/usr/bin/clang -arch arm64 -mmacosx-version-min=15.0 -O2 -fobjc-arc -Wall -Werror -x objective-c "$TMP/test.m" \
    -framework Foundation -framework Metal -o "$TMP/test"
"$TMP/test"
WINMAC_MTL4_PRESENT_WHEN_DONE=1 "$TMP/test"

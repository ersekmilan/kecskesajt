#!/bin/sh
set -eu
cd "$(dirname "$0")/../../.."
check=$(mktemp "${TMPDIR:-/tmp}/winmac-spacing.XXXXXX")
trap 'rm -f "$check"' EXIT
clang -std=c11 -Wall -Werror -x c -o "$check" - <<'C'
#include <assert.h>
#include "tools/metal/bridge/fg-spacing.h"
int main(void) {
    assert(!spacing_active(0, .037) && !spacing_active(0, .044));
    assert(spacing_active(0, .050) && spacing_active(1, .044));
    assert(!spacing_active(1, .040));
    // 35 ms of GPU work that spacing holds at 50 ms: let go within two seconds, and not taken up again.
    SpacingGate g = {0};
    double interval = .050;
    int on = 0, spaced = 0;
    for (int i = 0; i < 2000; ++i) {
        on = spacing_gate(&g, interval, .035);
        spaced += on;
        interval = .85 * interval + .15 * (on ? .050 : .035);
    }
    assert(!on && spaced <= SPACING_SETTLE + 1);
    // Slow for another reason (the CPU): spacing comes back after the look, and looks once in 1,200 frames.
    g = (SpacingGate){0};
    int off = 0;
    for (int i = 0; i < 2400; ++i) off += !spacing_gate(&g, .050, .035);
    assert(g.on && off <= 2 * SPACING_TRIAL && off >= SPACING_TRIAL);
    // The GPU itself needs the time, or its time is not known: never left out.
    for (int known = 0; known < 2; ++known) {
        g = (SpacingGate){0};
        for (int i = 0; i < 3000; ++i) assert(spacing_gate(&g, .050, known ? .047 : 0));
    }
    // Quick frames never start it.
    g = (SpacingGate){0};
    for (int i = 0; i < 100; ++i) assert(!spacing_gate(&g, .037, .030));
    FGSpacing s = {0};
    assert(spacing_delay(&s, .025, 1) == .025);
    // The display shows frames 8 ms earlier than requested.
    for (int i = 1; i <= 40; ++i) {
        double request = spacing_delay(&s, .025, 0);
        spacing_sample(&s, 1, i, .025, 1, 1 + request - .008);
        assert(fabs(spacing_delay(&s, .025, 0) - request) <= .001001);
    }
    assert(fabs(s.correction - .008) < .0005);
    double saved = s.correction;
    spacing_sample(&s, 1, 3, .025, 1, 1.010);
    spacing_sample(&s, 1, 41, .025, 0, .010);
    spacing_sample(&s, 1, 42, .025, 1, 1.090);
    assert(s.correction == saved);
    assert(spacing_delay(&s, .016, 1) == .016);
    spacing_sample(&s, 1, 43, .025, 1, 1.010);
    assert(s.correction == 0);
    for (int i = 1; i <= 100; i++) spacing_sample(&s, 2, i, .030, 1, 1.001);
    assert(spacing_delay(&s, .030, 0) == .035);
    for (int i = 101; i <= 200; i++) spacing_sample(&s, 2, i, .006, 1, 1.011);
    assert(spacing_delay(&s, .006, 0) == .004);
}
C
"$check"
# Both presenters, Metal 3's and Metal 4's, go by the gate.
for file in tools/macos/metal-bridge.sh tools/metal/bridge/mtl4-fx.h; do
    [ "$(grep -c 'spacing_slow = spacing_gate(&spacing_state, fg_ema_dt, spacing_gpu());' "$file")" = 1 ] || { echo "$file has no spacing gate" >&2; exit 1; }
done
echo 'Frame spacing checks passed'

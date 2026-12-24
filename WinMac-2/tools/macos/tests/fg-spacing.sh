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
echo 'Frame spacing checks passed'

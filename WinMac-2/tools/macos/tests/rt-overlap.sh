#!/bin/sh
# Exercise the bridge's private output range checks without a game or Metal device.
set -eu
root="$(cd "$(dirname "$0")/../../.." && pwd)"
tmp="$(mktemp -d "${TMPDIR:-/tmp}/winmac-rt-overlap.XXXXXX")"
trap 'rm -f "$tmp/check.c" "$tmp/check"; rmdir "$tmp"' EXIT
{
    printf '%s\n' '#include <assert.h>' '#include <stdint.h>' 'typedef uint64_t u64;'
    sed -n '/^struct rt_write_run {/,/^}/p' "$root/tools/macos/metal-bridge.sh"
    cat <<'C'
int main(void)
{
    struct rt_write_run run = {0};
    assert(!rt_independent(&run, 1, 7, 24, 48, 0));
    assert(rt_independent(&run, 1, 7, 48, 60, 0));
    assert(rt_independent(&run, 1, 7, 0, 24, 0));
    // An overlap with the first write, despite missing the last write.
    assert(!rt_independent(&run, 1, 7, 36, 48, 0));
    assert(!rt_independent(&run, 2, 7, 48, 60, 0));
    assert(!rt_independent(&run, 2, 8, 60, 72, 0));
    assert(!rt_independent(&run, 2, 8, 72, 84, 1));
    assert(!rt_independent(&run, 2, 8, 84, 96, 0));
    assert(!rt_independent(&run, 2, 8, 96, 96, 0));
    assert(!rt_independent(&run, 2, 8, UINT64_MAX, 12, 0));
    assert(!rt_independent(&run, 2, 8, 96, 108, 0));
    run.buffer = 0; // encoder boundary or unrelated command
    assert(!rt_independent(&run, 2, 8, 108, 120, 0));

    // Check against every outstanding write, including out-of-order ranges.
    uint32_t seed = 42, used = 0;
    for (int i = 0; i < 100000; ++i) {
        seed = seed * 1664525u + 1013904223u;
        unsigned start = seed >> 28, len = 1 + ((seed >> 22) & 7);
        uint32_t mask = ((1u << len) - 1) << start;
        if (!rt_independent(&run, 3, 9, start, start + len, 0)) used = 0;
        assert(!(used & mask));
        used |= mask;
    }
}
C
} > "$tmp/check.c"
cc -std=c11 -O2 -Wall -Wextra -Werror "$tmp/check.c" -o "$tmp/check"
"$tmp/check"
echo "RT output range checks passed"

#!/bin/sh
# Test the sizing helpers from the bridge without a Metal device or game files.
set -eu
root="$(cd "$(dirname "$0")/../../.." && pwd)"
tmp="$(mktemp -d "${TMPDIR:-/tmp}/winmac-scratch.XXXXXX")"
trap 'rm -f "$tmp/check.c" "$tmp/check"; rmdir "$tmp"' EXIT
{
    printf '%s\n' '#include <assert.h>' '#include <stdint.h>' 'typedef uint64_t u64;'
    sed -n '/^struct clamp_job {/,/^_Static_assert/p; /^static inline int direct_dispatch(/,/^}/p; /^enum indirect_fence {/,/^}/p; /^static inline u64 clamp_bytes(/,/^}/p' "$root/tools/macos/metal-bridge.sh"
    cat <<'C'
int main(void)
{
    u64 command[16] = {0};
    for (int mode = 0; mode <= 4; mode++)
    for (unsigned kind = 0; kind <= 5; kind++)
    for (unsigned records = 0; records <= 64; records++)
    for (int input = 0; input < 2; input++)
    for (int counted = 0; counted < 2; counted++) {
        command[0] = kind;
        command[1] = input;
        command[4] = records;
        command[5] = counted;
        int direct = mode && kind == 2 && records == 1 && input && !counted;
        unsigned payload = records * (kind >= 4 ? 32 : 20);
        assert(direct_dispatch(command, mode) == direct);
        assert(clamp_bytes(command, mode) == (direct ? 0 : 48 + 16 * ((payload + 15) / 16)));
    }
    for (int mode = 0; mode <= 4; mode++) {
        assert(indirect_fence_for(mode, 1, 1, 7, 7) == (mode >= 2 ? IND_BARRIER : IND_NONE));
        assert(indirect_fence_for(mode, 1, 0, 7, 7) == (mode >= 2 ? IND_BARRIER : IND_NONE));
        assert(indirect_fence_for(mode, 0, 0, 7, 8) == IND_NONE);
        assert(indirect_fence_for(mode, 0, 1, 7, 7) == (mode == 2 ? IND_SWITCH : IND_NONE));
        enum indirect_fence expected = mode == 2 || mode == 4 ? IND_SWITCH : IND_NONE;
        assert(indirect_fence_for(mode, 0, 1, 7, 8) == expected);
        assert(indirect_fence_for(mode, 0, 1, 0, 8) == expected);
    }
    // Direct dispatch, indexed draw, counted dispatch, mesh draw.
    u64 mixed[][16] = {{2, 1, 0, 0, 1}, {1, 1, 0, 0, 2}, {2, 1, 0, 0, 1, 1}, {4, 1, 0, 0, 3}};
    u64 total = 16;
    for (unsigned i = 0; i < 4; i++) total += clamp_bytes(mixed[i], 1);
    assert(total == 16 + 96 + 80 + 144);
}
C
} > "$tmp/check.c"
cc -std=c11 -O2 -Wall -Wextra -Werror "$tmp/check.c" -o "$tmp/check"
"$tmp/check"
echo "Indirect scratch sizing passed"

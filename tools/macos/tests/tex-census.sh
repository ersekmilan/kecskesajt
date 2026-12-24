#!/bin/sh
# Exercise the real census formatter at the last named shape and at overflow.
set -eu
root=$(cd "$(dirname "$0")/../../.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cat > "$tmp/check.m" <<'OBJC'
#import <Metal/Metal.h>
#import <objc/runtime.h>
#include <os/lock.h>
typedef uint64_t u64;
static u64 now_ns(void) {
    static u64 now;
    return now += 61000000000ull;
}
#include "tex-census.h"

int main(void) {
    tex_census_n = TEX_CENSUS_MAX - 1;
    tex_census[tex_census_n - 1] = (struct tex_census_group){
        .w = 16, .h = 32, .count = 1, .bytes = 1048576, .made = 1
    };
    tex_census_say();
    tex_census[tex_census_n++] = (struct tex_census_group){
        .count = 3, .bytes = 8388608, .made = 5
    };
    tex_census_say();
    return 0;
}
OBJC
/usr/bin/clang -fobjc-arc -framework Foundation -framework Metal -I"$root/tools/metal/bridge" \
    "$tmp/check.m" -o "$tmp/check"
WINMAC_METAL_MEMLOG=1 "$tmp/check" 2>"$tmp/report"
test "$(grep -c 'most: 16x32 ' "$tmp/report")" = 2
test "$(grep -c 'own 1 textures' "$tmp/report")" = 2
grep -F 'overflow 3 textures' "$tmp/report"
for kind in most grew; do
    grep -F "census $kind: every shape past the table's 4095: alive 3 (+3), 8.0 MiB, made 5" "$tmp/report"
done
echo 'tex-census: passed'

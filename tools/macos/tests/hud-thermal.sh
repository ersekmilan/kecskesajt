#!/bin/sh
# Verifies HEAT 0-4 glyph encoding, thermal pressure helper, Row 1 width budget,
# and live Metal shader compilation of PRESENT_SOURCE in tools/metal/bridge/layer-hud.h.
set -eu
ROOT="$(cd "$(dirname "$0")/../../.." && pwd)"
HUD="$ROOT/tools/metal/bridge/layer-hud.h"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/hud-thermal-test.XXXXXX")"
trap 'rm -rf "$TMP"' EXIT

# Extract PRESENT_SOURCE, hud_char_code, hud_thermal_name, and hud_read_thermal_level
# directly from tools/metal/bridge/layer-hud.h so the test exercises the real source.
python3 - "$HUD" "$TMP/hud_extract.h" <<'PYEOF'
import sys

src = open(sys.argv[1], "r", encoding="utf-8").read()

def extract(start_marker, end_marker, include_end=True):
    i = src.index(start_marker)
    j = src.index(end_marker, i)
    return src[i:j + (len(end_marker) if include_end else 0)]

present_src = extract("static NSString *const PRESENT_SOURCE =", '    "}\\n";')
char_code = extract("static uint8_t hud_char_code(char ch)", "\n}\n")
thermal_helpers = extract("static const char *hud_thermal_name(int level)", "\n// The counter of a real frame.", include_end=False)

with open(sys.argv[2], "w", encoding="utf-8") as out:
    out.write("#import <Foundation/Foundation.h>\n")
    out.write("#import <Metal/Metal.h>\n")
    out.write("#include <notify.h>\n")
    out.write("#include <stdio.h>\n")
    out.write("#include <string.h>\n\n")
    out.write(present_src + "\n\n")
    out.write(char_code + "\n\n")
    out.write(thermal_helpers + "\n")
PYEOF

cat > "$TMP/test_hud.m" <<'OBJC'
#include "hud_extract.h"

static void check(int cond, const char *msg)
{
    if (!cond) {
        fprintf(stderr, "FAIL: %s\n", msg);
        exit(1);
    }
}

int main(void)
{
    @autoreleasepool {
        // 1. Verify HEAT glyphs encode cleanly within [0, 44]
        check(hud_char_code('H') == 44, "hud_char_code('H') == 44");
        check(hud_char_code('E') == 43, "hud_char_code('E') == 43");
        check(hud_char_code('A') == 23, "hud_char_code('A') == 23");
        check(hud_char_code('T') == 32, "hud_char_code('T') == 32");

        // 2. Verify thermal level names
        check(strcmp(hud_thermal_name(0), "nominal") == 0, "thermal 0 == nominal");
        check(strcmp(hud_thermal_name(1), "moderate") == 0, "thermal 1 == moderate");
        check(strcmp(hud_thermal_name(2), "heavy") == 0, "thermal 2 == heavy");
        check(strcmp(hud_thermal_name(3), "trapping") == 0, "thermal 3 == trapping");
        check(strcmp(hud_thermal_name(4), "sleeping") == 0, "thermal 4 == sleeping");
        check(strcmp(hud_thermal_name(99), "unknown") == 0, "thermal 99 == unknown");

        // 3. Verify live thermal level read on macOS
        int level = hud_read_thermal_level();
        check(level >= 0 && level <= 4, "live hud_read_thermal_level() in [0, 4]");

        // 4. Verify worst-case Row 1 fits inside the 32-glyph HUD row budget
        char row1[48];
        int n = snprintf(row1, sizeof(row1), "\x01" "CPU\x01 %s\x01 | RAM\x01 %s\x01 | HEAT\x01 %d", "100%", "99.9G", 4);
        check(n > 0 && (size_t)n < sizeof(row1), "row1 fits in buffer");
        unsigned visible = 0;
        for (const char *c = row1; *c; c++) {
            if (*c == '\x01' || *c == '\x02') continue;
            uint8_t g = hud_char_code(*c);
            check(g < 45, "all row1 glyphs < 45");
            visible++;
        }
        check(visible <= 32, "worst-case row1 visible glyphs <= 32");

        // 5. Compile live Metal shader library from PRESENT_SOURCE
        id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
        if (!dev) {
            fprintf(stderr, "FAIL: MTLCreateSystemDefaultDevice returned nil\n");
            return 1;
        }
        NSError *err = nil;
        id<MTLLibrary> lib = [dev newLibraryWithSource:PRESENT_SOURCE options:nil error:&err];
        if (!lib) {
            fprintf(stderr, "FAIL: PRESENT_SOURCE Metal compile failed: %s\n",
                    err ? err.localizedDescription.UTF8String : "unknown");
            return 1;
        }
        check([lib newFunctionWithName:@"fps_hud_vertex"] != nil, "fps_hud_vertex present");
        check([lib newFunctionWithName:@"fps_hud_fragment"] != nil, "fps_hud_fragment present");

        printf("hud-thermal.sh: ok (live thermal=%d [%s], worst row1=%u/32 glyphs, PRESENT_SOURCE compiled)\n",
               level, hud_thermal_name(level), visible);
    }
    return 0;
}
OBJC

clang -fobjc-arc -Wall -Wextra -Werror -I"$TMP" "$TMP/test_hud.m" -framework Foundation -framework Metal -o "$TMP/test_hud"
"$TMP/test_hud"

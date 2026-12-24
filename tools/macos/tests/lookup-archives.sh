#!/bin/sh
# A pipeline that is in none of the saved pipeline files is compiled without them: the compiler's first use of the
# files opens every one. WINMAC_METAL_LOOKUP_ARCHIVES=1 hands them over as before. Reads the two functions from the bridge.
set -eu
ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
TMP=$(mktemp -d "${TMPDIR:-/tmp}/lookup-archives.XXXXXX")
trap 'rm -rf "$TMP"' EXIT
{
    cat <<'OBJC'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <assert.h>
enum { ARCHIVE_KIND_COMPUTE, ARCHIVE_KIND_RENDER, ARCHIVE_KIND_MESH, KINDS };
static NSArray *read_mtl4_archives_by_kind[KINDS];
static int use_mtl4_archive_kind(int kind) { return read_mtl4_archives_by_kind[kind].count != 0; }
OBJC
    sed -n '/^static int compiler_reads_archives(void)$/,/^}$/p; /^static MTL4CompilerTaskOptions \*mtl4_lookup_options(int kind)$/,/^}$/p' \
        "$ROOT/tools/metal/bridge/mtl4-pipeline.h"
    cat <<'OBJC'
int main(void) { @autoreleasepool {
    int asked = getenv("WINMAC_METAL_LOOKUP_ARCHIVES") != NULL;
    read_mtl4_archives_by_kind[ARCHIVE_KIND_RENDER] = @[[NSObject new]];
    MTL4CompilerTaskOptions *o = mtl4_lookup_options(ARCHIVE_KIND_RENDER);
    assert((o != nil) == asked);
    assert(!asked || o.lookupArchives.count == 1);
    assert(mtl4_lookup_options(ARCHIVE_KIND_MESH) == nil);
    puts(asked ? "lookup-archives: handed over when asked" : "lookup-archives: not handed over");
    return 0;
} }
OBJC
} > "$TMP/test.m"
/usr/bin/clang -mmacosx-version-min=26.0 -fobjc-arc -Wall -Werror "$TMP/test.m" -framework Foundation -framework Metal -o "$TMP/test"
env -u WINMAC_METAL_LOOKUP_ARCHIVES "$TMP/test"
WINMAC_METAL_LOOKUP_ARCHIVES=1 "$TMP/test"

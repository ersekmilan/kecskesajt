#!/bin/sh
# Verify the multi-process MSC worker binary build, full metal-bridge.sh build
# with default Metal 4 support, and compile-time Metal 3 fallback (-DWINMAC_HAVE_MTL4=0).
set -eu
cd "$(dirname "$0")/../../.."
tmp=$(mktemp -d "${TMPDIR:-/tmp}/winmac-msc-pool.XXXXXXXX")
trap 'rm -rf "$tmp"' EXIT

# 1. Standalone x86_64 MSC worker compiles cleanly.
/usr/bin/clang -arch x86_64 -mmacosx-version-min=15.0 -O2 -Wall -Wextra -Werror \
    tools/metal/bridge/msc-worker.c -o "$tmp/winmac-msc-worker"
file "$tmp/winmac-msc-worker" | grep -q 'x86_64'

# 2. Full bridge build with default Metal 4 enabled produces .so, worker, and .dll.
mingw_cc="${MINGW_CC:-$(command -v x86_64-w64-mingw32-gcc || true)}"
if [ -z "$mingw_cc" ] && command -v brew >/dev/null 2>&1; then
    mingw_cc="$(brew --prefix)/bin/x86_64-w64-mingw32-gcc"
fi
[ -x "$mingw_cc" ] || { echo "msc-pool.sh: x86_64-w64-mingw32-gcc not found" >&2; exit 1; }
sh tools/macos/metal-bridge.sh "$tmp/out" "$mingw_cc"
test -f "$tmp/out/x86_64-unix/winmac_metal.so"
test -f "$tmp/out/arm64-unix/winmac_metal.dylib"
test -x "$tmp/out/x86_64-unix/winmac-msc-worker"
test -f "$tmp/out/x86_64-windows/winmac_metal.dll"
file "$tmp/out/x86_64-unix/winmac_metal.so" | grep -q 'x86_64'
file "$tmp/out/arm64-unix/winmac_metal.dylib" | grep -q 'arm64'
nm -gU "$tmp/out/arm64-unix/winmac_metal.dylib" | grep -q ___wine_unix_call_funcs
file "$tmp/out/x86_64-unix/winmac-msc-worker" | grep -q 'x86_64'

# 3. Compile-time Metal 3 fallback (-DWINMAC_HAVE_MTL4=0) compiles with zero errors on x86_64 and arm64.
sed -n '/^#import <AppKit\/AppKit.h>/,/^OBJC$/ { /^OBJC$/!p; }' tools/macos/metal-bridge.sh > "$tmp/bridge.m"
/usr/bin/clang -include "$tmp/out/winmac-family.h" -arch x86_64 -mmacosx-version-min=15.0 -O2 -fobjc-arc -DWINMAC_HAVE_MTL4=0 \
    -iquote tools/metal/frame-replay -iquote tools/metal/bridge -I. \
    -c "$tmp/bridge.m" -o "$tmp/bridge-m3.o"
test -s "$tmp/bridge-m3.o"
/usr/bin/clang -include "$tmp/out/winmac-family.h" -arch arm64 -mmacosx-version-min=15.0 -O2 -fobjc-arc -DWINMAC_HAVE_MTL4=0 \
    -iquote tools/metal/frame-replay -iquote tools/metal/bridge -I. \
    -c "$tmp/bridge.m" -o "$tmp/bridge-m3-arm64.o"
test -s "$tmp/bridge-m3-arm64.o"

# 4. RAM-tier worker sizing helper checks (16 GB, 24 GB, 64 GB).
cat > "$tmp/workers_test.m" <<'OBJC'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <assert.h>
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <os/lock.h>
#include <pthread.h>
#include <signal.h>
#include <spawn.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <unistd.h>
typedef unsigned long long u64;
static id<MTLDevice> device;
static int prebuild_mode(void) { return 0; }
static int load_converter(void) { return 0; }
#include "msc-pool.h"
int main(void) {
    assert(msc_pool_compute_workers(10, 16ull << 30, 10ull << 30, 0, 1) == 2);
    assert(msc_pool_compute_workers(10, 16ull << 30, 10ull << 30, 1, 1) == 6);
    assert(msc_pool_compute_workers(10, 16ull << 30, 10ull << 30, 0, 0) == 0);
    assert(msc_pool_compute_workers(10, 16ull << 30, 10ull << 30, 1, 0) == 6);
    assert(msc_pool_compute_workers(10, 24ull << 30, 16ull << 30, 0, 1) == 6);
    assert(msc_pool_compute_workers(10, 24ull << 30, 16ull << 30, 1, 1) == 6);
    assert(msc_pool_compute_workers(16, 64ull << 30, 51ull << 30, 0, 1) == 12);
    assert(msc_pool_compute_workers(16, 64ull << 30, 51ull << 30, 1, 1) == 12);
    return 0;
}
OBJC
/usr/bin/clang -fobjc-arc -iquote tools/metal/bridge -framework Foundation -framework Metal \
    "$tmp/workers_test.m" -o "$tmp/workers_test"
"$tmp/workers_test"

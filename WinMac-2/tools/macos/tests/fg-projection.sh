#!/bin/sh
# Exercise the exact pass recognizer and, on supported Macs, the live FG switch without title files.
set -eu
cd "$(dirname "$0")/../../.."
tmp=$(mktemp -d)
trap 'rm -f "$tmp/test"; rmdir "$tmp"' EXIT
{
    # The bridge compiler pre-includes this generated header.
    sed -n "/^cat > .*winmac-family.h.*'HEADER'$/,/^HEADER$/ {/^cat >/d; /^HEADER$/!p; }" tools/macos/metal-bridge.sh
    sed -n '/^#import <AppKit\/AppKit.h>/,/^OBJC$/ { /^OBJC$/!p; }' tools/macos/metal-bridge.sh
    cat <<'TEST'
#include <assert.h>
#define OP(kind, words) ((u64)(kind) | ((u64)(words) << 16))
int main(void)
{
    struct graphics_args g = {
        .kind = 1, .samples = 1, .fragment = 1,
        .colors = {MTLPixelFormatRGBA8Unorm}, .blend = {0x78284143}
    };
    assert(fg_composite_blend(&g));
    g.depth = MTLPixelFormatDepth32Float;
    assert(!fg_composite_blend(&g));
    g.depth = 0;
    g.blend[0] ^= 1;
    assert(!fg_composite_blend(&g));

    u64 pass[52] = {1};
    u64 stream[] = {
        OP(K_RENDER_PIPELINE, 3), 9, 0,
        OP(K_DRAW, 6), MTLPrimitiveTypeTriangle, 0, 6, 1, 0,
        OP(K_END_PASS, 1), OP(K_BARRIER, 1)
    };
    assert(fg_composite_pipeline(pass, stream, 0, 11) == 9);
    for (unsigned i = 0; i < 10; ++i) assert(!fg_composite_pipeline(pass, stream, 0, i));
    // Mip, actions, second target, depth, stencil, multisampling, layers.
    unsigned fields[] = {1, 2, 5, 40, 44, 50, 51};
    for (unsigned j = 0; j < sizeof fields / sizeof *fields; ++j) {
        unsigned i = fields[j];
        pass[i] = 2;
        assert(!fg_composite_pipeline(pass, stream, 0, 11));
        pass[i] = 0;
    }
    stream[10] = OP(K_DISPATCH, 12);
    assert(!fg_composite_pipeline(pass, stream, 0, 11));
    u64 later[17] = {OP(K_BARRIER, 1), OP(K_COPY_TEXTURE, 16)};
    assert(!fg_read_only_tail(later, 0, 17));
    // Buffer-to-buffer K_COPY (len 6) after K_END_PASS cannot touch the presented texture.
    u64 with_copy[] = {
        OP(K_RENDER_PIPELINE, 3), 9, 0,
        OP(K_DRAW, 6), MTLPrimitiveTypeTriangle, 0, 6, 1, 0,
        OP(K_END_PASS, 1), OP(K_COPY, 6), 0, 0, 0, 0, 0
    };
    assert(fg_composite_pipeline(pass, with_copy, 0, 16) == 9);
    assert(fg_read_only_tail(with_copy, 10, 16));
    // Truncated or wrong-length K_COPY must still be rejected.
    assert(!fg_composite_pipeline(pass, with_copy, 0, 15));
    assert(!fg_read_only_tail(with_copy, 10, 15));
    with_copy[10] = OP(K_COPY, 5);
    assert(!fg_composite_pipeline(pass, with_copy, 0, 15));
    assert(!fg_read_only_tail(with_copy, 10, 15));
    u64 disp_same[12] = {OP(K_DISPATCH, 12)};
    assert(!fg_read_only_tail(disp_same, 0, 12));
    stream[6] = 3;
    assert(!fg_composite_pipeline(pass, stream, 0, 10));
    stream[6] = 6;
    stream[3] = OP(K_DRAW_INDEXED, 6);
    assert(!fg_composite_pipeline(pass, stream, 0, 10));
    stream[3] = OP(K_DRAW, 0);
    assert(!fg_composite_pipeline(pass, stream, 0, 10));
    u64 twice[] = {OP(K_RENDER_PIPELINE, 3), 9, 0, OP(K_DRAW, 6), 3, 0, 6, 1, 0,
                   OP(K_DRAW, 6), 3, 0, 6, 1, 0, OP(K_END_PASS, 1)};
    assert(!fg_composite_pipeline(pass, twice, 0, 16));
    // Single-plane UI split is decoupled from M5-only projection and is opt-in.
    assert(!fg_ui_split_env(NO, NULL));
    assert(!fg_ui_split_env(NO, ""));
    assert(fg_ui_split_env(NO, "1"));
    assert(fg_ui_split_env(NO, "on"));
    assert(!fg_ui_split_env(NO, "0"));
    assert(!fg_ui_split_env(NO, "off"));
    assert(!fg_ui_split_env(NO, "false"));
    assert(fg_ui_split_env(YES, "0"));
    // Buffer-only tail ops (K_COPY/K_FILL/K_BARRIER) cannot write fg_composite_target;
    // dispatches and untargeted texture copies still invalidate it.
    u64 buf_tail[12] = {OP(K_BARRIER, 1), OP(K_COPY, 6), 0, 0, 0, 0, 0, OP(K_FILL, 5), 0, 0, 0, 0};
    assert(fg_tail_target_write_op(nil, buf_tail, 0, 12) == 0);
    u64 disp_tail[12] = {OP(K_DISPATCH, 12)};
    assert(fg_tail_target_write_op(nil, disp_tail, 0, 12) == K_DISPATCH);
    assert(fg_tail_target_write_op(nil, later, 0, 17) == K_COPY_TEXTURE);
#if WINMAC_HAVE_MFX_FG
    @autoreleasepool {
        device = MTLCreateSystemDefaultDevice();
        if (@available(macOS 26.0, *)) {
            if ([device supportsFamily:(MTLGPUFamily)1010] &&
                [MTLFXFrameInterpolatorDescriptor supportsDevice:device]) {
                setenv("WINMAC_METALFX_FG", "0", 1);
                fg_project_enabled = YES;
                mfx_fg_init();
                assert(!mfx_fg_enabled);
                struct panel_args toggle = {.op = 2, .slot = 0, .value = 1};
                panel(&toggle);
                assert(toggle.ok && toggle.value && fg_risk_pso);
                for (int n = 0; n < 6; ++n) fg_motion_result(NO);
                assert(!atomic_load(&fg_motion_hold));
                toggle.value = 2;
                panel(&toggle);
                assert(toggle.ok && !toggle.value);
                puts("Live FG switch and projection guard passed");
            }
        }
    }
#endif
    return 0;
}
TEST
} | /usr/bin/clang -mmacosx-version-min=15.0 -fobjc-arc -iquote tools/metal/frame-replay -iquote tools/metal/bridge -x objective-c - \
    tools/metal/bridge/dualsense.m -framework CoreAudio -framework GameController -framework CoreHaptics \
    -framework Metal -framework MetalFX -framework QuartzCore -framework Foundation -framework AppKit -o "$tmp/test"
"$tmp/test"
echo "Frame projection pass checks passed"

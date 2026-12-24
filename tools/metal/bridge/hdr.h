// `WINMAC_HDR=1` (crates/winmac-gpu/src/hdr.rs, off unless set): native HDR10 output on a screen with extended
// dynamic range (EDR) headroom. Adapted from earlier GPL-3.0-or-later projects (see NOTICE).
//
// The layer takes BT.2020 in PQ (`MTLPixelFormatBGR10A2Unorm`, `kCGColorSpaceITUR_2100_PQ`,
// `wantsExtendedDynamicRangeContent`), which is what the title writes into its HDR10 scene plane, so that plane is
// shown as it is. SDR pictures (the title's UI plane, an SDR scene, the FPS counter, panels) go through
// `out_colour()`: sRGB to linear, BT.709 to BT.2020 primaries, then PQ with diffuse white at `hdr_paper_white()`
// nits. Decided once, so the title (`XDisplayTryEnableHdrMode`, through `hdr_display`) and the layer always agree.
// Without the switch none of this runs: the layer, its format and the present shaders are as before.
// Included once, before layer-hud.h.

// The nits SDR white is mapped to in PQ: BT.2408's reference white.
#define HDR_REFERENCE_WHITE 203.0

// `WINMAC_HDR_PAPER_WHITE`: diffuse white of SDR pictures, 80 to 500 nits, 203 unless set.
static float hdr_paper_white(void)
{
    const char *e = getenv("WINMAC_HDR_PAPER_WHITE");
    float nits = e ? strtof(e, NULL) : 0.0f;
    return nits > 0.0f && isfinite(nits) ? fminf(fmaxf(nits, 80.0f), 500.0f) : (float)HDR_REFERENCE_WHITE;
}

// The screens' headroom over SDR white (best of all screens), now and at most; filled by hdr_headroom.
static double hdr_now, hdr_most;

// The headroom HDR10 output uses (the ratio of the brightest PQ value shown to 203 nits), or 0.0 for SDR:
// `WINMAC_HDR` unset or 0, or no screen with headroom over 1.0. Asked once, on the main thread; not called from
// the main thread.
static double hdr_headroom(void)
{
    static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
    static double found = -1.0;
    pthread_mutex_lock(&lock);
    if (found < 0.0) {
        const char *e = getenv("WINMAC_HDR");
        found = 0.0;
        if (e && strcmp(e, "0")) {
            __block double most = 0.0, now = 0.0;
            dispatch_block_t look = ^{
                for (NSScreen *s in NSScreen.screens) {
                    double m = s.maximumPotentialExtendedDynamicRangeColorComponentValue;
                    double n = s.maximumExtendedDynamicRangeColorComponentValue;
                    if (m > most) most = m;
                    if (n > now) now = n;
                }
            };
            if (!macdrv) macdrv = dlsym(RTLD_DEFAULT, "macdrv_functions");
            if (macdrv) macdrv->on_main_thread(look);
            else look();
            hdr_now = now;
            hdr_most = most;
            // The headroom now is often 1.0 until an EDR layer is on screen, while the most is over the screen's
            // lowest SDR brightness (16x on an XDR screen: 1600 nits at 100-nit white, not 16 x 203). So the
            // headroom now counts up to 1600 nits, and before EDR the most counts up to 1000 nits.
            if (most > 1.0) found = now > 1.0 ? fmin(now, 1600.0 / HDR_REFERENCE_WHITE) : fmin(most, 1000.0 / HDR_REFERENCE_WHITE);
            if (found > 0.0)
                fprintf(stderr, "winmac_metal: WINMAC_HDR: HDR10 output on: screen headroom %.2fx now, %.2fx at most; "
                                "reporting %.0f nits, paper white %.0f nits\n",
                        now, most, found * HDR_REFERENCE_WHITE, hdr_paper_white());
            else
                fprintf(stderr, "winmac_metal: WINMAC_HDR: no screen has EDR headroom (%.2fx now, %.2fx at most); staying SDR\n",
                        now, most);
        }
    }
    double h = found;
    pthread_mutex_unlock(&lock);
    return h;
}

static int hdr_on(void)
{
    return hdr_headroom() > 0.0;
}

// The format of the layer and of every present pipeline: BGRA8 as before, or BGR10A2 for HDR10.
static MTLPixelFormat hdr_present_format(void)
{
    return hdr_on() ? MTLPixelFormatBGR10A2Unorm : MTLPixelFormatBGRA8Unorm;
}

// HDR10 on the layer, on the main thread, over what make_layer set (the format and the sRGB colour space).
static void hdr_tag_layer(CAMetalLayer *l)
{
    l.pixelFormat = MTLPixelFormatBGR10A2Unorm;
    CGColorSpaceRef pq = CGColorSpaceCreateWithName(kCGColorSpaceITUR_2100_PQ);
    if (pq) {
        l.colorspace = pq;
        CGColorSpaceRelease(pq);
    }
    l.wantsExtendedDynamicRangeContent = YES;
}

// Put before PRESENT_SOURCE for HDR10 output. HDR_OUT 1: `out_colour()` makes an SDR colour BT.2020 PQ with
// diffuse white at PAPER_WHITE nits; HDR_OUT 0: it leaves the colour as it is (the title's PQ plane). Without this
// prefix (SDR output) PRESENT_SOURCE defines `out_colour(c)` as `(c)`.
static NSString *const OUT_COLOUR_SOURCE = @
    "#include <metal_stdlib>\n"
    "using namespace metal;\n"
    "#define WINMAC_OUT_COLOUR 1\n"
    "#if HDR_OUT\n"
    "static float3 hdr_pow(float3 v, float e) {\n"
    "    return select(float3(0.0), pow(max(v, float3(1e-7)), e), v > float3(0.0));\n"
    "}\n"
    "static float3 out_colour(float3 c) {\n"
    "    float3 l = hdr_pow(saturate(c), 2.2);\n"
    "    float3 w = float3(dot(l, float3(0.6274039, 0.3292830, 0.0433131)),\n"
    "                      dot(l, float3(0.0690973, 0.9195404, 0.0113623)),\n"
    "                      dot(l, float3(0.0163914, 0.0880133, 0.8955953)));\n"
    "    float3 p = hdr_pow(w * (PAPER_WHITE / 10000.0), 0.1593017578125);\n"
    "    return pow((0.8359375 + 18.8515625 * p) / (1.0 + 18.6875 * p), 78.84375);\n"
    "}\n"
    "#else\n"
    "static float3 out_colour(float3 c) { return c; }\n"
    "#endif\n";

// A present library for HDR10 output, `convert` choosing HDR_OUT.
static id<MTLLibrary> hdr_library(NSString *present_source, int convert, NSError **e)
{
    MTLCompileOptions *o = [MTLCompileOptions new];
    o.preprocessorMacros = @{
        @"HDR_OUT" : @(convert ? 1 : 0),
        @"PAPER_WHITE" : [NSString stringWithFormat:@"%.1ff", hdr_paper_white()],
    };
    return [device newLibraryWithSource:[OUT_COLOUR_SOURCE stringByAppendingString:present_source] options:o error:e];
}

// 30: what HDR10 output can show, in nits; `on` 0 for SDR. The headrooms are the screens' (for the log).
struct display_args { u64 on; double max_nits, paper_white, headroom_now, headroom_most; };
static NTSTATUS hdr_display(void *p)
{
    struct display_args *a = p;
    @autoreleasepool {
        double h = hdr_headroom();
        a->on = h > 0.0;
        a->max_nits = h * HDR_REFERENCE_WHITE;
        a->paper_white = hdr_paper_white();
        a->headroom_now = hdr_now;
        a->headroom_most = hdr_most;
    }
    return 0;
}

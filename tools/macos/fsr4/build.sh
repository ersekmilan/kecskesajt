#!/bin/sh
# Compile the local, pinned FSR4 runtime. No installation, fetching or model generation.
#   sh build.sh --check <folder>   only says (by its exit code) whether the folder holds a supported source
set -eu
check=0
if [ "$#" -eq 2 ] && [ "$1" = --check ]; then
    check=1
    shift
    set -- "$1" ""
    [ -d "$1/src" ] || exit 1
elif [ "$#" -ne 2 ] || [ ! -d "$1/src" ] || [ ! -d "$1/build" ]; then
    echo 'Usage: sh build.sh /absolute/path/to/fsr4-native-macos /path/to/adapter.o' >&2
    echo '       sh build.sh --check /absolute/path/to/fsr4-native-macos' >&2
    exit 2
fi
root=$(cd "$1" && pwd -P)
out=$2
tmp=--check
if [ "$check" = 0 ]; then
    dest=$(dirname "$out")
    tmp=$(mktemp -d "$dest/.winmac-fsr4.XXXXXXXX")
    trap 'rm -rf "$tmp"' EXIT
fi

# Supported sources are fsr4-native-macos at v3.2 (e9d12070) or v4.7, or the
# pikandchute crossover-v4.8 tag. All run the 4.1.2 INT8 Lite model. v4.7 and
# the tag also carry the reduced-grid path (WINMAC_FSR4_MODE=lite-rg, full-rg).
# Copy only verified sources. Insert the upstream encoder into WinMac's
# existing fence chain and disallow running graph preparation subprocesses.
python3 - "$root" "$tmp" <<'PY'
import hashlib
from pathlib import Path
import sys

root = Path(sys.argv[1])
check = sys.argv[2] == "--check"
out = Path(sys.argv[2])
v5 = (root / "src/fsr41x/fsr411_runtime.h").is_file()
if v5:
    manifest = """3b5973b4ebf442d5273a77b5e7473bb71093e3cd6f5e2c4f0a5e76862b045bda  src/fsr41x/fsr411_runtime.h
99c7001a829f382be42b68ccdba2a895888615d5689677061c6c1945407148e5  src/fsr41x/fsr412_session.inc
1ff6877a2a82cae4d00970f3675359bf2ec5d7d5ee26c4bce19aa003bca60fcc  src/fsr41x/shaders/fsr411_mpp.metal
fc5cfe7ead42348be7ad9950c6c3b3f43799667b650d0d7dd201358a1ec73286  src/fsr41x/shaders/fsr411_simd.metal
afda6b32cd4f3f02ce7d84084e31a46b7a121c4d8191c1c979e1bc08beb3b436  src/fsr41x/shaders/fsr411_helpers.metal
9238fa68bf13cc08034f25cca166aa388e6fe7085f6b298c25092093b2417b4d  src/fsr41x/fsr411_mpp_policy.h
b9babc06275a638736485acb43f8f799de08b993be6efa502338c321c4cb0cf6  src/fsr41x/fsr411_model.h
2e345c14d57bca459416381d08088960e6bad5139967e0384631ba8e25cfb77f  src/fsr41x/fsr412_neural_tile.h
096882b52a448aefc1e988165015961bd5dbcecb3ae12bb6f3a88e47581d5719  src/fsr41x/fsr41x_reduced_grid.h
867f733a9f60cf565bdda7e6edeb05c7d569bb80069b583994a5e766c0882f33  src/fsr41x/fsr411_simd_weights.h
771f8806e4cbfc2edeb2df0123f8448ce22692b19a159ccf9c7f89ff0adf93c7  src/fsr41x/fsr411_scratch_layout.h
486daef1dc04f9ec801279b742f20f2a20ece17c98025b588a78d6fc6097466e  src/common/fsr4_input.h
83865571ce5630f98485b5541528617fb64f2398cf4ad4e251f62ad3de689a85  src/common/fsr4_log.h
872f74cf4c056b37807478f262344980ef4508cb19633e5ef1c0470ab204bafb  src/fsr41x/shaders/fsr41x_reduced_grid.metal
07d85b5152a616bf9c8d8e7df44b15ce73c2b26cf1aa71719893f7da81c3b438  src/fsr41x/shaders/fsr41x_rg_heads_mpp.metal
"""
    # Also accept the narrowly scoped local 720p AE1 tile specialization.
    # The optional wide POST requires the GPU layout test, split
    # auto-exposure, exact geometry and an MPP Lite session.
    # The unmodified upstream runtime remains a supported build input.
    base = "3b5973b4ebf442d5273a77b5e7473bb71093e3cd6f5e2c4f0a5e76862b045bda"
    specialized = "8e5d151cfb715cb3419633731b3ddb33584f9ce8bbed45eaf6474e30d1f3861b"
    runtime = hashlib.sha256((root / "src/fsr41x/fsr411_runtime.h").read_bytes()).hexdigest()
    if runtime == specialized:
        manifest = manifest.replace(base, specialized)
    # The port's own v4.7 release, which install.sh downloads: the same layout before the tag's wide POST.
    v47 = runtime == "6a593ab8e3da11ab02736bb1e97c6a10cf300de3b21cf89f50f48b84d00d4918"
    if v47:
        manifest = """6a593ab8e3da11ab02736bb1e97c6a10cf300de3b21cf89f50f48b84d00d4918  src/fsr41x/fsr411_runtime.h
787f2b975acea31e621baae4511260fb0ba49a96d68c982a4eea1798c98ad83a  src/fsr41x/fsr412_session.inc
256948b7ed3c70b169bf1450cd8a0fa81c18a1c338a5e3a4cbd381bc54c18c3f  src/fsr41x/shaders/fsr411_mpp.metal
fc5cfe7ead42348be7ad9950c6c3b3f43799667b650d0d7dd201358a1ec73286  src/fsr41x/shaders/fsr411_simd.metal
afda6b32cd4f3f02ce7d84084e31a46b7a121c4d8191c1c979e1bc08beb3b436  src/fsr41x/shaders/fsr411_helpers.metal
3fb3e926bcc20011dcdc89241b67e6fd26b52ca60a4cb2dc5b148cd24d3b7dba  src/fsr41x/fsr411_mpp_policy.h
53241ebc19cd92a46695dbdc63fa130965748bc52d8e8ba51f673de6aa665060  src/fsr41x/fsr411_model.h
2e345c14d57bca459416381d08088960e6bad5139967e0384631ba8e25cfb77f  src/fsr41x/fsr412_neural_tile.h
f51116885af716a39f46216e8c5512b16613736a36c25098f2c760f3db26fc0b  src/fsr41x/fsr41x_reduced_grid.h
867f733a9f60cf565bdda7e6edeb05c7d569bb80069b583994a5e766c0882f33  src/fsr41x/fsr411_simd_weights.h
771f8806e4cbfc2edeb2df0123f8448ce22692b19a159ccf9c7f89ff0adf93c7  src/fsr41x/fsr411_scratch_layout.h
486daef1dc04f9ec801279b742f20f2a20ece17c98025b588a78d6fc6097466e  src/common/fsr4_input.h
83865571ce5630f98485b5541528617fb64f2398cf4ad4e251f62ad3de689a85  src/common/fsr4_log.h
7f403c1291415d15b443003ddb89514c9db2ed2d18346d668325f0339c5af19b  src/fsr41x/shaders/fsr41x_reduced_grid.metal
"""
else:
    v47 = False
    manifest = """9cff06a400f614b1218073b56f4d3a7a5d692f045f64dfa51997de672978b6e3  src/fsr411_runtime.h
486daef1dc04f9ec801279b742f20f2a20ece17c98025b588a78d6fc6097466e  src/fsr4_input.h
83865571ce5630f98485b5541528617fb64f2398cf4ad4e251f62ad3de689a85  src/fsr4_log.h
56b0a9d599da10a201a16ab073b877b2d0664bd484de22769096a83f4f269d83  src/fsr411_model.h
17b40f8f5735ba5e101e3a8700e5ae1c1b16d48f4faba9ec33d12fc67a77d743  src/fsr411_mpp_policy.h
611c09478aa32d2cb68670a620f345e99e88ac3eaa531c37b888f97861bd1ed4  src/fsr411_simd_weights.h
771f8806e4cbfc2edeb2df0123f8448ce22692b19a159ccf9c7f89ff0adf93c7  src/fsr411_scratch_layout.h
2e345c14d57bca459416381d08088960e6bad5139967e0384631ba8e25cfb77f  src/fsr412_neural_tile.h
62778066a80ab3af42fa0c320bc309353cb344badaf4b7660174e09b58f72f00  src/fsr412_original_geometry.h
e7ba769a932ca41ea2f1d883a74a21a88ab83473d33c74affd7f9db77e80f1e1  src/fsr412_mpp_policy.h
906bd009b52c0905c7fab9a3fe99c03154bdd47360ed9169f23654b9b28ebce4  src/fsr412_session.inc
1cbbbaa776fb2cf5ca33c58abe7425abd884fc2c361b2e9feaa8f7a6d510b418  src/fsr412_original_session.inc
afda6b32cd4f3f02ce7d84084e31a46b7a121c4d8191c1c979e1bc08beb3b436  src/fsr411_helpers.metal
44f32758642473dd4e805f5d5ed63096b019de42545a95b47696320f04fd9bcc  src/fsr412_mpp.metal
71d11f0b8cd73b417500b40368a0e127cf50121be7a9045e4a945070c93c51c1  src/fsr411_mpp.metal
8b61da9f478d53cd65b6c236007c91167d11fcdacb9b887e31d0e37ca2a3ac18  src/fsr411_simd.metal
"""
for line in manifest.splitlines():
    sha, name = line.split()
    try:
        data = (root / name).read_bytes()
    except OSError:
        data = b""
    if hashlib.sha256(data).hexdigest() != sha:
        # Another version of the port, for one: its own app keeps its files in the folder install.sh used before.
        sys.exit(f"WinMac FSR4 needs a verified runtime source for {name}: {root} is not a release of the port this adapter"
                 " supports (sh tools/macos/fsr4/install.sh sets up WinMac's own copy)")
    if not check and name.endswith((".h", ".inc")):
        (out / Path(name).name).write_bytes(data)
if check:
    sys.exit(0)
# GRAPH_V5: the fsr41x layout, with the reduced-grid options. WIDE: the tag's wide POST fields in the view.
(out / "winmac_version.h").write_text(f"#define WINMAC_FSR4_GRAPH_V5 {int(v5)}\n"
                                      f"#define WINMAC_FSR4_WIDE {int(v5 and not v47)}\n")

path = out / "fsr411_runtime.h"
source = path.read_text()
targets = ("if (!ensure_targets(view, *session, p, frame, options, rgGeom, rgZeroTargets, metal4Buffer, error))" if v47
           else "if (!ensure_targets(view, *session, p, frame, options, prepareColor, rgGeom, rgPre, rgZeroTargets,"
           if v5 else "if (!ensure_targets(view, *session, p, frame, options, error))")
color_size = "p.rw,p.rh,metal4)" if v5 else "p.rw,p.rh)"
# One invalid HDR sample can poison both the exposure reduction and history.
# Reuse the runtime's region copy, tracked scratch textures and barrier. Only
# scene color gets the finite check. A half source needs no wider staging.
finite_color = """
kernel void winmac_color(texture2d<float, access::read> src [[texture(0)]],
                         texture2d<float, access::write> dst [[texture(1)]],
                         constant Region &r [[buffer(0)]], uint2 p [[thread_position_in_grid]]) {
    if (any(p >= r.source.zw)) return;
    uint4 bits = as_type<uint4>(src.read(p + r.source.xy));
    bool4 bad = (bits & 0x7f800000u) == 0x7f800000u;
    dst.write(as_type<float4>(select(bits, uint4(0), bad)), p + r.destination.xy);
}
"""
for old, new in [
    (targets,
     """if (frame.color.pixelFormat == MTLPixelFormatRGBA16Float ||
            frame.color.pixelFormat == MTLPixelFormatRGBA32Float ||
            frame.color.pixelFormat == MTLPixelFormatRG11B10Float)
            p.copyMask |= FSR4_INPUT_COPY_COLOR;
        """ + targets),
    ("fit(v.colorCopy,MTLPixelFormatRGBA32Float," + color_size,
     """fit(v.colorCopy,
            f.color.pixelFormat == MTLPixelFormatRGBA16Float ? MTLPixelFormatRGBA16Float : MTLPixelFormatRGBA32Float,
            """ + color_size),
    ('"fsr411_copy","fsr411_copy_depth",', '"fsr411_copy","winmac_color","fsr411_copy_depth",'),
    ('depth?"fsr411_copy_depth":"fsr411_copy"', 'depth?"fsr411_copy_depth":tag=="copyColor"?"winmac_color":"fsr411_copy"'),
    ("MTLCompileOptions *co=[MTLCompileOptions new]; co.languageVersion=MTLLanguageVersion2_3;",
     'source = [source stringByAppendingString:[NSString stringWithUTF8String:R"msl(' + finite_color + ')msl"]];\n'
     '        MTLCompileOptions *co=[MTLCompileOptions new]; co.languageVersion=MTLLanguageVersion2_3;'),
    ("struct Frame {", "struct Frame {\n    id<MTLFence> fence = nil;"),
    ("if (m4) queue_before(enc);", "if (frame.fence) [enc waitForFence:frame.fence];\n            if (m4) queue_before(enc);"),
    ("if (m4) queue_after(enc);", "if (frame.fence) [enc updateFence:frame.fence];\n            if (m4) queue_after(enc);"),
    ("@try { [enc endEncoding]; } @catch (NSException *) {}\n            return fail(",
     "@try { if (frame.fence) [enc updateFence:frame.fence]; [enc endEncoding]; } @catch (NSException *) {}\n            return fail(")
]:
    if source.count(old) != 1:
        sys.exit("WinMac FSR4 encountered an incompatible runtime layout")
    source = source.replace(old, new)
start = source.index("    bool run(NSArray<NSString *> *args,")
end = source.index("\n    }", start)
source = source[:start] + """    bool run(NSArray<NSString *> *, std::string &error) {
        error = "WinMac FSR4 requires a prepared local graph";
        return false;""" + source[end:]
if "NSTask" in source or "executableURL" in source:
    sys.exit("Unexpected external task runner in native FSR runtime")
path.write_text(source)
PY
[ "$check" = 0 ] || exit 0

cat > "$tmp/winmac_fsr4.h" <<'HEADER'
#pragma once
#import <Metal/Metal.h>
#import <MetalFX/MetalFX.h>
#import <objc/message.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

// All textures use origin (0,0). Color is linear, motion is previous minus
// current in pixels after scaling, jitter in input pixels. Output is RGBA16F.
// The caller owns a retained, uncommitted command buffer on one serial queue.
// owner is a stable identity for one temporal stream, never dereferenced.
typedef struct WinMacFSR4Frame {
    const void *owner;
    __unsafe_unretained id<MTLTexture> color, depth, motion, output, exposure;
    __unsafe_unretained id<MTLFence> fence;
    uint32_t inWidth, inHeight, outWidth, outHeight;
    float jitterX, jitterY, mvScaleX, mvScaleY, preExposure;
    int reset, depthReversed, jitteredMV, outputResMV, autoExposure;
} WinMacFSR4Frame;

// Returns 1 for an encoded neural frame, 0 to run the unchanged fallback.
// Neither entry commits the buffer. Call invalidate on a skipped frame.
int winmac_fsr4_encode_frame(id<MTLCommandBuffer> cb, const WinMacFSR4Frame *frame);
int winmac_fsr4_encode(id<MTLCommandBuffer> cb, id<MTLFXTemporalScaler> scaler, uint64_t flags);
// The same frame on a Metal 4 command buffer that has no encoder open, in line with the caller's own work on its
// queue (`key` is that queue: a change of queue starts the stream again). The frame's fence must be nil: the port
// orders itself against the queue with barriers. The caller keeps the textures alive until the buffer completes.
int winmac_fsr4_encode_mtl4(id cb4, id key, id<MTLDevice> device, const WinMacFSR4Frame *frame);
void winmac_fsr4_invalidate(void);
// Classifies a failed Metal 3 command buffer error. Returns 0 when ignored as an
// innocent victim of another queue's recovery (scheduling history reset), 1 when
// FSR 4 is disabled for the session.
int winmac_fsr4_note_cb_error(NSError *error);

#ifdef __cplusplus
}
#endif
HEADER

arch="${WINMAC_BRIDGE_ARCH:-x86_64}"
case "$arch" in
    arm64|aarch64) arch=arm64 ;;
    x86_64) ;;
    *) echo "unsupported WINMAC_BRIDGE_ARCH: $arch" >&2; exit 2 ;;
esac
/usr/bin/clang++ -arch "$arch" -std=c++17 -fobjc-arc -mmacosx-version-min=26.0 \
    -O2 -fvisibility=hidden -I"$tmp" -c -x objective-c++ - -o "$tmp/adapter.o" <<'SOURCE'
#include "winmac_fsr4.h"
#include "winmac_version.h"
#include "fsr411_runtime.h"
#include <atomic>
#include <mutex>
#include <memory>

namespace {
struct State {
    __strong id queue;
    const void *owner = nullptr;
    fsr411::Runtime runtime;
    fsr411::View view;
    fsr411::Options options;
    // Simdgroup kernels that cannot be set up on this GPU would be compiled again for every frame: until a first
    // frame is encoded, three failures in a row leave one try in 300 frames.
    unsigned failures = 0, waited = 0;
    bool encoded = false;

    State(id q, id<MTLDevice> device, const std::string &root, const std::string &mode)
        : queue(q), runtime(device, root, root + "/build") {
        options.allowCompile = false;
#if WINMAC_FSR4_GRAPH_V5
        // The port's reduced grid: the same model and weights on a coarser grid every frame, with its own final
        // pass (cheaper, and lossy). Never a skipped frame: frame generation takes every picture.
        options.reducedGrid.enabled = mode == "lite-rg" || mode == "full-rg";
#endif
        // WINMAC_FSR4_MODE: which of the port's models upscales. Each needs its own prepared graphs.
        options.modelLite = mode == "lite" || mode == "lite-pixfix" || mode == "lite-rg";
        options.pixelFix = mode == "lite-pixfix";
        options.profile = mode == "full" || mode == "full-rg" ? fsr411::Profile::ExactFast
            : mode == "full-exact" ? fsr411::Profile::Exact
            : mode == "full-lossy" ? fsr411::Profile::Lossy : fsr411::Profile::Int8Lite;
        // Apple GPU family 10 (M5) has INT8 tensor instructions. M1 to M4 run the same model through the port's
        // simdgroup kernels. Never Auto: it can fall through to the scalar kernels, far too slow for play.
        options.backend = [device supportsFamily:static_cast<MTLGPUFamily>(1010)]
            ? fsr411::Backend::Native : fsr411::Backend::Simd;
    }
};

// lite: FSR 4.1.2 INT8 Lite. lite-pixfix: the same with the port's pixelization fix. full: the FSR 4.1.1 model
// with fast pre and post math. full-exact: the same with exact math. full-lossy: the 4.1.1 model run on fewer frames.
// lite-rg and full-rg: the Lite and the full model on the port's reduced grid, which its v4.7 release brought.
const char *requested_mode() {
    const char *mode = getenv("WINMAC_FSR4_MODE");
    if (!mode || !*mode) return "lite";
    for (const char *known : {"lite", "lite-pixfix", "full", "full-exact", "full-lossy",
#if WINMAC_FSR4_GRAPH_V5
                              "lite-rg", "full-rg",
#endif
                              })
        if (!strcmp(mode, known)) return known;
    return nullptr;
}

std::mutex gate;
std::unique_ptr<State> active;
std::atomic<bool> gpuFailed{false};
std::atomic<bool> resetHistory{false};

long iogpu_error_code(NSError *err, int depth) {
    if (!err || depth > 4) return 0;
    if ([err.domain isEqualToString:@"IOGPUCommandQueueErrorDomain"]) return (long)err.code;
    NSError *under = err.userInfo[NSUnderlyingErrorKey];
    if ([under isKindOfClass:[NSError class]]) {
        long c = iogpu_error_code(under, depth + 1);
        if (c) return c;
    }
    NSArray *multi = err.userInfo[NSMultipleUnderlyingErrorsKey];
    if ([multi isKindOfClass:[NSArray class]]) {
        for (id item in multi) {
            if ([item isKindOfClass:[NSError class]]) {
                long c = iogpu_error_code((NSError *)item, depth + 1);
                if (c) return c;
            }
        }
    }
    return 0;
}

bool is_innocent_victim(NSError *err) {
    if (!err) return false;
    if (iogpu_error_code(err, 0) == 5) return true;
    if ([err.domain isEqualToString:MTLCommandBufferErrorDomain]) {
        if (err.code == 5) return true;
        if (err.code == MTLCommandBufferErrorInternal) {
            NSString *desc = err.localizedDescription;
            if (desc && [desc containsString:@"kIOGPUCommandBufferCallbackErrorInnocentVictim"])
                return true;
        }
    }
    return false;
}

int skip(const char *reason) {
    if (active) active->view.invalidate();
    static std::string last;
    static unsigned warnings = 0;
    if (warnings < 8 && last != reason) {
        fprintf(stderr, "winmac_fsr4: fallback (%s)\n", reason);
        last = reason;
        ++warnings;
    }
    return 0;
}

Fsr4InputSurface surface(id<MTLTexture> tex) {
    return {uint32_t(tex.width), uint32_t(tex.height), 0, 0};
}

bool readable(id<MTLTexture> t) {
    return t && !t.framebufferOnly && (!t.usage || (t.usage & MTLTextureUsageShaderRead));
}

// `m4`: `anycb` is a Metal 4 command buffer of the queue `key`; otherwise a Metal 3 one, whose queue is the key.
int encode(id anycb, id key, id<MTLDevice> device, bool m4, const WinMacFSR4Frame &f) {
    if (gpuFailed.load(std::memory_order_acquire)) return skip("GPU command failed");
    if (resetHistory.exchange(false, std::memory_order_acq_rel) && active)
        active->view.invalidate();
    id<MTLCommandBuffer> cb = m4 ? nil : (id<MTLCommandBuffer>)anycb;
    if (!f.owner || !anycb || !key || !device)
        return skip("invalid stream, fence or command buffer");
    if (m4 ? f.fence != nil
           : (cb.status != MTLCommandBufferStatusNotEnqueued || !cb.retainedReferences ||
              (f.fence && f.fence.device != cb.device)))
        return skip("invalid stream, fence or command buffer");
    if (!readable(f.color) || !readable(f.depth) || !readable(f.motion) ||
        (f.exposure && !readable(f.exposure)) || f.output == f.color ||
        f.output == f.depth || f.output == f.motion || f.output == f.exposure ||
        f.output.pixelFormat != MTLPixelFormatRGBA16Float || f.output.framebufferOnly ||
        (f.output.usage && !(f.output.usage & MTLTextureUsageShaderWrite)))
        return skip("incompatible input or output textures");
    // The graph reads floating-point views. In particular packed R32Uint
    // scene color must already have been reinterpreted as RGB9E5Float.
    switch (f.color.pixelFormat) {
        case MTLPixelFormatRGBA16Float: case MTLPixelFormatRGBA32Float:
        case MTLPixelFormatRGB9E5Float: case MTLPixelFormatRG11B10Float:
        case MTLPixelFormatRGBA8Unorm: case MTLPixelFormatBGRA8Unorm:
        case MTLPixelFormatRGBA8Unorm_sRGB: case MTLPixelFormatBGRA8Unorm_sRGB:
            break;
        default: return skip("unsupported scene color format");
    }
    switch (f.depth.pixelFormat) {
        case MTLPixelFormatDepth32Float: case MTLPixelFormatDepth32Float_Stencil8:
        case MTLPixelFormatDepth16Unorm: case MTLPixelFormatR32Float:
        case MTLPixelFormatR16Float: case MTLPixelFormatR16Unorm:
            break;
        default: return skip("unsupported depth format");
    }
    switch (f.motion.pixelFormat) {
        case MTLPixelFormatRG16Float: case MTLPixelFormatRG32Float:
        case MTLPixelFormatRG16Snorm: case MTLPixelFormatRGBA16Float:
        case MTLPixelFormatRGBA32Float:
            break;
        default: return skip("unsupported signed motion format");
    }
    if (f.exposure && (f.autoExposure || f.exposure.width != 1 || f.exposure.height != 1 ||
        (f.exposure.pixelFormat != MTLPixelFormatR16Float && f.exposure.pixelFormat != MTLPixelFormatR32Float)))
        return skip("incompatible exposure");
    if (!f.inWidth || !f.inHeight || f.outWidth < f.inWidth || f.outHeight < f.inHeight ||
        f.outWidth != f.output.width || f.outHeight != f.output.height ||
        !f.mvScaleX || !f.mvScaleY)
        return skip("invalid resolution or motion scale");
    if (!active || active->queue != key) {
        const char *root = getenv("WINMAC_FSR4_ROOT");
        if (!root || *root != '/') return skip("set WINMAC_FSR4_ROOT to the native runtime folder");
        const char *model = requested_mode();
        if (!model) return skip("unknown WINMAC_FSR4_MODE (lite-rg and full-rg need the port's v4.7 release:"
                                " sh tools/macos/fsr4/install.sh)");
        active = std::make_unique<State>(key, device, root, model);
    }

    auto &s = *active;
    if (s.owner != f.owner) {
        s.view.invalidate();
        s.owner = f.owner;
    }
    if (s.options.backend == fsr411::Backend::Simd && !s.encoded && s.failures >= 3 && ++s.waited % 300)
        return skip("setup failed, trying again now and then");
    fsr411::Frame frame;
    frame.color = f.color;
    frame.depth = f.depth;
    frame.motion = f.motion;
    frame.output = f.output;
    frame.exposure = f.exposure;
    frame.fence = f.fence;
    Fsr4InputDesc &i = frame.input;
    i.geometry.color = surface(f.color);
    i.geometry.depth = surface(f.depth);
    i.geometry.motion = surface(f.motion);
    i.geometry.output = surface(f.output);
    i.geometry.maxInputWidth = i.geometry.color.width;
    i.geometry.maxInputHeight = i.geometry.color.height;
    i.rw = f.inWidth;
    i.rh = f.inHeight;
    i.uw = f.outWidth;
    i.uh = f.outHeight;
    i.jitterX = f.jitterX;
    i.jitterY = f.jitterY;
    i.mvScaleX = f.mvScaleX;
    i.mvScaleY = f.mvScaleY;
    i.preExposure = f.preExposure;
    i.reset = f.reset;
    i.depthReversed = f.depthReversed;
    i.jitteredMV = f.jitteredMV;
    i.outputResMV = f.outputResMV;
    i.autoExposure = f.autoExposure;
    i.hasExposureTexture = f.exposure != nil;
    i.inputContentProperties = i.rw != f.color.width || i.rh != f.color.height;

    std::string error;
    if (!s.runtime.encode(anycb, s.view, frame, s.options, error)) {
        ++s.failures;
        return skip(error.c_str());
    }
    s.encoded = true;
    static std::string last;
    if (last != s.view.variantKey) {
        last = s.view.variantKey;
#if WINMAC_FSR4_WIDE
        fprintf(stderr, "winmac_fsr4: encoded %s (%s) inline=%d wide=%d tensor=%d tuned=%u features=%x rg=%d\n",
                last.c_str(), s.view.backendLabel.c_str(), (int)s.view.inlineTileColor, (int)s.view.widePost,
                (int)s.view.preTensorProjection, s.view.mppFastPasses, s.view.mppFeatures, s.view.rgActive);
#elif WINMAC_FSR4_GRAPH_V5
        fprintf(stderr, "winmac_fsr4: encoded %s (%s) tuned=%u features=%x rg=%d\n",
                last.c_str(), s.view.backendLabel.c_str(), s.view.mppFastPasses, s.view.mppFeatures, s.view.rgActive);
#else
        fprintf(stderr, "winmac_fsr4: encoded %s (%s)\n", last.c_str(), s.view.backendLabel.c_str());
#endif
    }
    // A Metal 4 buffer reports through its commit's feedback, which is the caller's.
    if (!m4) [cb addCompletedHandler:^(id<MTLCommandBuffer> done) {
        if (done.status == MTLCommandBufferStatusError)
            winmac_fsr4_note_cb_error(done.error);
    }];
    return 1;
}
} // namespace

void winmac_fsr4_invalidate(void) {
    std::lock_guard<std::mutex> lock(gate);
    if (active) active->view.invalidate();
}

int winmac_fsr4_note_cb_error(NSError *error) {
    if (gpuFailed.load(std::memory_order_acquire)) return 1;
    if (is_innocent_victim(error)) {
        resetHistory.store(true, std::memory_order_release);
        static std::atomic<unsigned> victimLogs{0};
        if (victimLogs.fetch_add(1) < 8)
            fprintf(stderr, "winmac_fsr4: ignoring innocent-victim GPU error (%s); resetting history\n",
                    error.localizedDescription.UTF8String ?: "unknown");
        return 0;
    }
    if (!gpuFailed.exchange(true, std::memory_order_acq_rel))
        fprintf(stderr, "winmac_fsr4: disabling after GPU error %s\n",
                error ? (error.localizedDescription.UTF8String ?: "unknown") : "unknown");
    return 1;
}

static int encode_guarded(id cb, id key, id<MTLDevice> device, bool m4, const WinMacFSR4Frame *f) {
    std::lock_guard<std::mutex> lock(gate);
    const char *mode = getenv("WINMAC_FSR4");
    if (!mode || !strcmp(mode, "0") || !*mode) {
        if (active) active->view.invalidate();
        return 0;
    }
    if (!f) return skip("missing frame");
    if (strcmp(mode, "1") && strcmp(mode, "412")) return skip("unknown WINMAC_FSR4 mode");
    @try {
        try {
            return encode(cb, key, device, m4, *f);
        } catch (const std::exception &e) {
            return skip(e.what());
        }
    } @catch (NSException *exception) {
        return skip(exception.reason.UTF8String);
    }
}

int winmac_fsr4_encode_frame(id<MTLCommandBuffer> cb, const WinMacFSR4Frame *f) {
    return encode_guarded(cb, cb.commandQueue, cb.device, false, f);
}

int winmac_fsr4_encode_mtl4(id cb4, id key, id<MTLDevice> device, const WinMacFSR4Frame *f) {
    return encode_guarded(cb4, key, device, true, f);
}

int winmac_fsr4_encode(id<MTLCommandBuffer> cb, id<MTLFXTemporalScaler> scaler, uint64_t flags) {
    if (!scaler) return winmac_fsr4_encode_frame(cb, nullptr);
    if (scaler.reactiveMaskTexture) {
        std::lock_guard<std::mutex> lock(gate);
        return skip("reactive mask requires the original scaler");
    }
    WinMacFSR4Frame f = {};
    f.owner = (__bridge const void *)scaler;
    f.color = scaler.colorTexture;
    f.depth = scaler.depthTexture;
    f.motion = scaler.motionTexture;
    f.output = scaler.outputTexture;
    // The MetalFX path can substitute a unit texture to avoid black frames
    // from non-finite highlights. Keep that workaround local to MetalFX.
    // FidelityFX enable-auto-exposure is a context flag, even when the
    // fallback has already been configured with that dummy texture.
    f.exposure = (flags & 0x20u) ? nil : scaler.exposureTexture;
    f.fence = scaler.fence;
    f.inWidth = (uint32_t)scaler.inputContentWidth;
    f.inHeight = (uint32_t)scaler.inputContentHeight;
    f.outWidth = (uint32_t)scaler.outputWidth;
    f.outHeight = (uint32_t)scaler.outputHeight;
    f.jitterX = scaler.jitterOffsetX;
    f.jitterY = scaler.jitterOffsetY;
    f.mvScaleX = scaler.motionVectorScaleX;
    f.mvScaleY = scaler.motionVectorScaleY;
    f.preExposure = scaler.preExposure;
    f.reset = scaler.reset;
    // macOS 27.2 names the private scaler's getter depthReversed while the header still says
    // isDepthReversed: ask before reading, and fall back to the bridge's own flag bit (8).
    if ([scaler respondsToSelector:@selector(isDepthReversed)])
        f.depthReversed = scaler.depthReversed;
    else if ([scaler respondsToSelector:@selector(depthReversed)])
        f.depthReversed = ((BOOL (*)(id, SEL))objc_msgSend)(scaler, @selector(depthReversed));
    else
        f.depthReversed = !!(flags & 8);
    f.outputResMV = !!(flags & 2);
    f.jitteredMV = !!(flags & 4);
    f.autoExposure = f.exposure == nil;
    return winmac_fsr4_encode_frame(cb, &f);
}
SOURCE

mv -f "$tmp/winmac_fsr4.h" "$dest/winmac_fsr4.h"
mv -f "$tmp/adapter.o" "$out"

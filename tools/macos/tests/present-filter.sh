#!/bin/sh
# Check how the finished picture is scaled to the window, without starting Wine: the launcher's choice by GPU family, and
# the sizes the bridge uses MetalFX's spatial scaler for.
set -eu
cd "$(dirname "$0")/../../.."
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
mkdir -p "$root/tools/macos" "$root/target/metal"
cp tools/macos/play-main-mac.sh "$root/tools/macos/"
cat > "$root/tools/macos/winmac.sh" <<'STUB'
#!/bin/sh
printf '%s\n' "${WINMAC_METAL_PRESENT_FILTER-unset}"
STUB
chmod +x "$root/tools/macos/winmac.sh"
# The chip's name, as sysctl gives it.
mkdir "$root/bin"
printf '#!/bin/sh\necho "${CHIP:-Apple M5 Pro}"\n' > "$root/bin/sysctl"
chmod +x "$root/bin/sysctl"
check() {
    expected=$1
    shift
    actual=$(env -i PATH="$root/bin:/usr/bin:/bin:/usr/sbin:/sbin" WINMAC_GPU=metal RAYS=0 "$@" sh "$root/tools/macos/play-main-mac.sh" test.exe 2>/dev/null)
    [ "$actual" = "$expected" ] || { echo "Expected $expected for family ${family:-unknown} '$*', got $actual" >&2; exit 1; }
}
# No family helper (an old build): the cheap filter.
check linear
for family in 1007 1008 1009 1010; do
    printf '#!/bin/sh\necho %s\n' "$family" > "$root/target/metal/gpu-family"
    chmod +x "$root/target/metal/gpu-family"
    if [ "$family" = 1010 ]; then check metalfx; else check linear; fi
    # An M6 reports family 10 too, and stalls with metalfx (#517).
    check linear CHIP='Apple M6'
    for choice in nearest linear metalfx; do check "$choice" "WINMAC_METAL_PRESENT_FILTER=$choice"; done
done

{
    printf '%s\n' '#import <Metal/Metal.h>' '#import <MetalFX/MetalFX.h>' '#include <assert.h>' '#include <stdio.h>' 'static id<MTLDevice> device;'
    # The Objective-C source is embedded in the bridge's build script.
    sed -n '/^static id<MTLFXSpatialScaler> fx_scaler;/,/^}/p' tools/macos/metal-bridge.sh
    cat <<'OBJC'
int main(void)
{
    @autoreleasepool {
        device = MTLCreateSystemDefaultDevice();
        if (!device || ![MTLFXSpatialScalerDescriptor supportsDevice:device]) { puts("no MetalFX spatial scaler here: sizes not checked"); return 0; }
        MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm width:1920 height:1080 mipmapped:NO];
        d.storageMode = MTLStorageModePrivate;
        id<MTLTexture> plane = [device newTextureWithDescriptor:d];
        assert(!fx_prepare(plane, MTLPixelFormatBGRA8Unorm, 1920, 1080)); // the same size: nothing to scale
        assert(!fx_prepare(plane, MTLPixelFormatBGRA8Unorm, 1512, 850));  // it cannot shrink
        id<MTLTexture> out = fx_prepare(plane, MTLPixelFormatBGRA8Unorm, 3024, 1701);
        assert(out && out.width == 3024 && out.height == 1701);
        assert(fx_prepare(plane, MTLPixelFormatBGRA8Unorm, 3024, 1701) == out); // kept for the next frame
    }
    return 0;
}
OBJC
} > "$root/check.m"
/usr/bin/clang -fobjc-arc -Wall -Werror "$root/check.m" -framework Foundation -framework Metal -framework MetalFX -o "$root/check"
"$root/check"
echo 'Present filter tests passed'

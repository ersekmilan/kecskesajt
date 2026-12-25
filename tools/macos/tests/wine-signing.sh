#!/bin/sh
# Exercise the launcher's signature checks without running Wine or Cargo.
set -eu
root="$(cd "$(dirname "$0")/../../.." && pwd)"
fixture="$(mktemp -d "${TMPDIR:-/tmp}/winmac-signing.XXXXXX")"
trap 'rm -rf "$fixture"' EXIT
prefix="$fixture/target/wine-cx"
loader="$prefix/lib/wine/x86_64-unix"
mkdir -p "$fixture/tools/macos" "$fixture/bin" "$prefix/bin" "$loader" \
    "$prefix/lib/external/D3DMetal.framework"

# Keep the fixture's Cargo shim ahead of the system tools.
sed '/^export PATH=.*rustup\/bin:/d' "$root/tools/macos/winmac.sh" > "$fixture/tools/macos/winmac.sh"
printf '#!/bin/sh\nexit 0\n' > "$prefix/bin/wine"
touch "$loader/wine" "$loader/wine-preloader"
cat > "$fixture/bin/cargo" <<'CARGO'
#!/bin/sh
if [ "$1" = metadata ]; then
    printf '%s\n' '{"target_directory":"target"}'
fi
CARGO
cat > "$fixture/bin/codesign" <<'CODESIGN'
#!/bin/sh
case "$1" in
    --verify)
        if [ "${2:-}" = "--deep" ]; then
            test -f "$3.signed"
        else
            test -f "$2.signed"
        fi
        ;;
    -dv)
        printf '%s\n' 'CodeDirectory v=20500 size=100 flags=0x10000(runtime) hashes=1+7'
        ;;
    -d)
        cat <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>com.apple.developer.cross-architecture-support</key><true/>
<key>com.apple.security.cs.disable-library-validation</key><true/>
<key>com.apple.security.cs.allow-jit</key><true/>
<key>com.apple.security.cs.allow-unsigned-executable-memory</key><true/>
</dict></plist>
PLIST
        ;;
    -f) touch "$4.signed"; printf '%s\n' "$4" >> "$SIGNING_LOG" ;;
    *) exit 1 ;;
esac
CODESIGN
chmod +x "$prefix/bin/wine" "$fixture/bin/cargo" "$fixture/bin/codesign"

launch() {
    WINE="$prefix/bin/wine" PATH="$fixture/bin:/usr/bin:/bin" \
        WINMAC_GPU= WINMAC_SET= SIGNING_LOG="$fixture/signing.log" \
        sh "$fixture/tools/macos/winmac.sh" --version
}

launch
test -f "$loader/wine-preloader.signed"
cp "$fixture/signing.log" "$fixture/first-launch.log"
launch
cmp "$fixture/first-launch.log" "$fixture/signing.log"

# Native ARM64 Wine fail-fast guards: never fall back silently to Rosetta when
# WINMAC_WINE_ARM64=1 is requested without an installed, validly signed wine.app.
mkdir -p "$fixture/empty-home"
cat > "$fixture/bin/file" <<'FILE'
#!/bin/sh
case "$*" in
    *wine-arm64*) printf '%s\n' 'Mach-O 64-bit executable arm64' ;;
    *) printf '%s\n' 'Mach-O 64-bit executable x86_64' ;;
esac
FILE
chmod +x "$fixture/bin/file"

# 1. WINMAC_WINE_ARM64=1 with only Rosetta wine-cx present must fail fast.
if err=$(HOME="$fixture/empty-home" PATH="$fixture/bin:/usr/bin:/bin" \
    WINE= WINMAC_WINE_ARM64=1 WINMAC_GPU= WINMAC_SET= \
    sh "$fixture/tools/macos/winmac.sh" --version 2>&1); then
    echo "expected failure when wine-arm64 is absent" >&2
    exit 1
fi
printf '%s\n' "$err" | grep -q 'native ARM64 Wine is not installed'

# 2. WINMAC_WINE_ARM64=1 with an x86-64 WINE override must fail fast.
if err=$(HOME="$fixture/empty-home" PATH="$fixture/bin:/usr/bin:/bin" \
    WINE="$prefix/bin/wine" WINMAC_WINE_ARM64=1 WINMAC_GPU= WINMAC_SET= \
    sh "$fixture/tools/macos/winmac.sh" --version 2>&1); then
    echo "expected failure when WINMAC_WINE_ARM64=1 points at x86-64 Wine" >&2
    exit 1
fi
printf '%s\n' "$err" | grep -q 'not an arm64 Wine binary'

# 3. wine-arm64 binary present without wine.app loader must fail fast.
arm64_prefix="$fixture/target/wine-arm64"
arm64_app="$arm64_prefix/lib/wine/aarch64-unix/wine.app"
mkdir -p "$arm64_prefix/bin" "$arm64_prefix/lib/external/D3DMetal.framework"
printf '#!/bin/sh\nexit 0\n' > "$arm64_prefix/bin/wine"
chmod +x "$arm64_prefix/bin/wine"
if err=$(HOME="$fixture/empty-home" PATH="$fixture/bin:/usr/bin:/bin" \
    WINE= WINMAC_WINE_ARM64=1 WINMAC_ARM64EC=0 WINMAC_GPU= WINMAC_SET= \
    sh "$fixture/tools/macos/winmac.sh" --version 2>&1); then
    echo "expected failure when ARM64 wine.app loader is missing" >&2
    exit 1
fi
printf '%s\n' "$err" | grep -q 'loader is missing'

# 4. Unsigned ARM64 wine.app must fail fast (and never ad-hoc re-sign).
mkdir -p "$arm64_app/Contents/MacOS"
printf '#!/bin/sh\nexit 0\n' > "$arm64_app/Contents/MacOS/wine"
chmod +x "$arm64_app/Contents/MacOS/wine"
if err=$(HOME="$fixture/empty-home" PATH="$fixture/bin:/usr/bin:/bin" \
    WINE= WINMAC_WINE_ARM64=1 WINMAC_ARM64EC=0 WINMAC_GPU= WINMAC_SET= \
    SIGNING_LOG="$fixture/arm64-signing.log" \
    sh "$fixture/tools/macos/winmac.sh" --version 2>&1); then
    echo "expected failure when ARM64 wine.app is unsigned" >&2
    exit 1
fi
printf '%s\n' "$err" | grep -q 'not validly signed'
test ! -f "$fixture/arm64-signing.log"

# 5. Validly signed ARM64 wine.app passes without ad-hoc re-signing.
touch "$arm64_app.signed"
HOME="$fixture/empty-home" PATH="$fixture/bin:/usr/bin:/bin" \
    WINE= WINMAC_WINE_ARM64=1 WINMAC_ARM64EC=0 WINMAC_GPU= WINMAC_SET= \
    SIGNING_LOG="$fixture/arm64-signing.log" \
    sh "$fixture/tools/macos/winmac.sh" --version
test ! -f "$fixture/arm64-signing.log"

# A sound driver older than the level fix is warned of, and the start goes on; a current one says nothing.
sound_start() {
    HOME="$fixture/empty-home" PATH="$fixture/bin:/usr/bin:/bin" \
        WINE= WINMAC_WINE_ARM64=1 WINMAC_ARM64EC=0 WINMAC_GPU= WINMAC_SET= \
        SIGNING_LOG="$fixture/arm64-signing.log" \
        sh "$fixture/tools/macos/winmac.sh" --version 2>&1
}
sound_driver="$arm64_prefix/lib/wine/aarch64-unix/winecoreaudio.so"
echo WINMAC_AUDIO_CUSHION_MS > "$sound_driver"
out=$(sound_start) || { echo "an outdated sound driver stopped the start" >&2; exit 1; }
printf '%s\n' "$out" | grep -q 'out of date.*setup-arm64.sh' || { echo "no warning of an outdated sound driver" >&2; exit 1; }
echo WINMAC_AUDIO_LEVEL >> "$sound_driver"
out=$(sound_start)
if printf '%s\n' "$out" | grep -q 'out of date'; then echo "a current sound driver was called outdated" >&2; exit 1; fi

# SDK < 13.0 vs os_set_custom_x18_abi_enabled fail-fast guards.
cat > "$fixture/bin/nm" <<'NM'
#!/bin/sh
if [ "${NM_X18:-0}" = 1 ]; then
    printf '%s\n' '_os_set_custom_x18_abi_enabled'
fi
NM
cat > "$fixture/bin/otool" <<'OTOOL'
#!/bin/sh
cat <<EOF
Load command 11
      cmd LC_BUILD_VERSION
  cmdsize 32
 platform 1
    minos 15.0
      sdk ${OTOOL_SDK:-27.2}
EOF
OTOOL
chmod +x "$fixture/bin/nm" "$fixture/bin/otool"
touch "$arm64_prefix/lib/wine/aarch64-unix/ntdll.so"

# 6. winmac.sh rejects SDK 12.0 ARM64 loader when ntdll.so imports os_set_custom_x18_abi_enabled.
if err=$(HOME="$fixture/empty-home" PATH="$fixture/bin:/usr/bin:/bin" \
    NM_X18=1 OTOOL_SDK=12.0 \
    WINE= WINMAC_WINE_ARM64=1 WINMAC_ARM64EC=0 WINMAC_GPU= WINMAC_SET= \
    sh "$fixture/tools/macos/winmac.sh" --version 2>&1); then
    echo "expected failure when ARM64 loader has SDK 12.0 with x18-toggling ntdll.so" >&2
    exit 1
fi
printf '%s\n' "$err" | grep -q 'macOS SDK 12.0 (< 13.0)'

# 7. winmac.sh accepts SDK 13.0 ARM64 loader when ntdll.so imports os_set_custom_x18_abi_enabled.
HOME="$fixture/empty-home" PATH="$fixture/bin:/usr/bin:/bin" \
    NM_X18=1 OTOOL_SDK=13.0 \
    WINE= WINMAC_WINE_ARM64=1 WINMAC_ARM64EC=0 WINMAC_GPU= WINMAC_SET= \
    sh "$fixture/tools/macos/winmac.sh" --version

# 8. winmac.sh allows SDK 12.0 loader when ntdll.so does not import os_set_custom_x18_abi_enabled.
HOME="$fixture/empty-home" PATH="$fixture/bin:/usr/bin:/bin" \
    NM_X18=0 OTOOL_SDK=12.0 \
    WINE= WINMAC_WINE_ARM64=1 WINMAC_ARM64EC=0 WINMAC_GPU= WINMAC_SET= \
    sh "$fixture/tools/macos/winmac.sh" --version

# 9. build-wine-arm64.sh --check-loader accepts SDK 12.0 with a note (the Wine built here leaves the x18
# switch alone under such a loader) and SDK 15.0 without one.
note=$(PATH="$fixture/bin:/usr/bin:/bin" OTOOL_SDK=12.0 \
    zsh "$root/tools/macos/build-wine-arm64.sh" --check-loader "$arm64_app" 2>&1)
printf '%s\n' "$note" | grep -q 'macOS SDK 12.0 (< 13.0)'
note=$(PATH="$fixture/bin:/usr/bin:/bin" OTOOL_SDK=15.0 \
    zsh "$root/tools/macos/build-wine-arm64.sh" --check-loader "$arm64_app" 2>&1)
! printf '%s\n' "$note" | grep -q '< 13.0'

# 10. winmac.sh allows an SDK 12.0 loader when ntdll.so toggles x18 but carries the legacy-loader handling.
printf '%s\n' 'winmac-legacy-x18' >> "$arm64_prefix/lib/wine/aarch64-unix/ntdll.so"
HOME="$fixture/empty-home" PATH="$fixture/bin:/usr/bin:/bin" \
    NM_X18=1 OTOOL_SDK=12.0 \
    WINE= WINMAC_WINE_ARM64=1 WINMAC_ARM64EC=0 WINMAC_GPU= WINMAC_SET= \
    sh "$fixture/tools/macos/winmac.sh" --version

printf '%s\n' 'Wine signing: preloader signed once and ARM64 Wine fails fast when missing, unsigned, or linked with SDK < 13.0 under a Wine that does not allow for it'

#!/bin/zsh
# Builds upstream Wine 12.0-rc1+ natively for ARM64 macOS (no Rosetta 2) with
# ARM64EC/WoW64 support and stages FEX-darwin translators into target/wine-arm64.
#
# Signing mode A (drop-in pre-signed/notarized ~70 KB wine.app loader; no
# Apple Developer account required):
#   WINE_SIGNED_LOADER        Path to a signed/notarized wine.app (or .zip
#                             containing wine.app) with cross-architecture-support
#
# Signing mode B (self-signing with your own Apple Developer account):
#   WINE_SIGNING_IDENTITY     Apple Developer signing identity (codesign -s)
#   WINE_BUNDLE_ID            Explicit App ID matching the provisioning profile
#   WINE_PROVISIONING_PROFILE Path to the .provisionprofile with cross-architecture-support
#
# Optional:
#   WINE_ARM64_REF            Git tag/branch to build (default: wine-12.0-rc1)
#   LLVM_MINGW                Path to llvm-mingw installation
#
# Helper mode:
#   tools/macos/build-wine-arm64.sh --check-loader <path-to-wine.app-or-.zip>
set -eu
ROOT="${0:A:h:h:h}"
PATCHES=("${0:A:h}"/patches-wine12/*.patch(N))

LOADER_TMP=""
cleanup_loader_tmp() {
    [[ -n $LOADER_TMP ]] && rm -rf "$LOADER_TMP" 2>/dev/null || true
}
trap cleanup_loader_tmp EXIT

SIGNED_LOADER_APP=""
validate_signed_loader() {
    local src="$1" app=""
    [[ -e $src ]] || { echo "WINE_SIGNED_LOADER not found: $src" >&2; return 1; }
    if [[ -f $src && $src == *.zip ]]; then
        LOADER_TMP="$(mktemp -d /tmp/winmac-wine-loader.XXXXXX)"
        ditto -x -k "$src" "$LOADER_TMP" || { echo "could not extract $src" >&2; return 1; }
        app="$(find "$LOADER_TMP" -maxdepth 3 -name 'wine.app' -type d | head -1 || true)"
        [[ -n $app ]] || { echo "no wine.app found inside $src" >&2; return 1; }
    elif [[ -d $src ]]; then
        app="$src"
    else
        echo "WINE_SIGNED_LOADER must be a wine.app bundle or .zip archive: $src" >&2
        return 1
    fi
    [[ -x $app/Contents/MacOS/wine ]] || { echo "invalid wine.app (missing Contents/MacOS/wine): $app" >&2; return 1; }
    file -bL "$app/Contents/MacOS/wine" 2>/dev/null | head -n 1 | grep -q 'arm64' || {
        echo "wine.app is not an arm64 binary: $app" >&2
        return 1
    }
    codesign --verify --deep "$app" > /dev/null 2>&1 || {
        echo "wine.app failed codesign --verify --deep: $app" >&2
        return 1
    }
    local sig_info ent_info sdk_info
    sig_info="$(codesign -dv "$app" 2>&1 || true)"
    if print -r -- "$sig_info" | grep -q 'Signature=adhoc'; then
        echo "wine.app is ad-hoc signed; macOS 27 AMFI requires an Apple Developer or notarized Developer ID signature: $app" >&2
        return 1
    fi
    ent_info="$(codesign -d --entitlements - "$app" 2>&1 || true)"
    sdk_info="$(otool -arch arm64 -l "$app/Contents/MacOS/wine" 2>&1 || true)"
    python3 - "$sig_info" "$ent_info" "$app" "$sdk_info" <<'PY' || return 1
import re, sys

sig, ent, app, sdk_info = sys.argv[1:5]
hardened = bool(re.search(r"flags=0x[0-9a-fA-F]+\([^)]*runtime", sig))

def has_true(key):
    pat = rf"\[Key\]\s+{re.escape(key)}\s*\n\s*\[Value\]\s*\n\s*\[Bool\]\s+true\b"
    if re.search(pat, ent):
        return True
    if f"<key>{key}</key>" in ent and "<true/>" in ent.split(f"<key>{key}</key>", 1)[1][:64]:
        return True
    return False

if not has_true("com.apple.developer.cross-architecture-support"):
    print(f"wine.app is missing com.apple.developer.cross-architecture-support entitlement: {app}", file=sys.stderr)
    sys.exit(1)
if hardened and not has_true("com.apple.security.cs.disable-library-validation"):
    print(f"hardened-runtime wine.app must include com.apple.security.cs.disable-library-validation so it can load local ntdll.so and winmac_metal.so: {app}", file=sys.stderr)
    sys.exit(1)
if hardened:
    if not (has_true("com.apple.security.cs.allow-jit") or has_true("com.apple.security.cs.disable-executable-page-protection")):
        print(f"warning: hardened-runtime wine.app does not set com.apple.security.cs.allow-jit or disable-executable-page-protection (FEX JIT may require one)", file=sys.stderr)
    if not has_true("com.apple.security.cs.allow-unsigned-executable-memory"):
        print(f"warning: hardened-runtime wine.app does not set com.apple.security.cs.allow-unsigned-executable-memory (FEX JIT may require it)", file=sys.stderr)

in_ver = False
sdk_ver = None
for line in sdk_info.splitlines():
    parts = line.split()
    if len(parts) >= 2 and parts[0] == "Load" and parts[1] == "command":
        in_ver = False
    elif len(parts) >= 2 and parts[0] == "cmd" and parts[1] in ("LC_BUILD_VERSION", "LC_VERSION_MIN_MACOSX"):
        in_ver = True
    elif in_ver and len(parts) >= 2 and parts[0] == "sdk":
        sdk_ver = parts[1]
        break

if sdk_ver:
    m = re.match(r"^(\d+)(?:\.(\d+))?", sdk_ver)
    if m and 0 < int(m.group(1)) < 13:
        # Such a loader starts with the system's legacy x18 handling on, where Wine's own switch traps.
        # The Wine built here leaves the switch alone for it (wine-ntdll-macos-arm64-x18-legacy.patch).
        print(f"note: wine.app is linked against macOS SDK {sdk_ver} (< 13.0); this Wine allows for it", file=sys.stderr)
PY
    SIGNED_LOADER_APP="$app"
}

if [[ ${1:-} == --check-loader ]]; then
    [[ -n ${2:-} ]] || { echo "usage: $0 --check-loader <path-to-wine.app-or-.zip>" >&2; exit 2; }
    validate_signed_loader "$2"
    echo "valid signed ARM64 wine.app loader: $SIGNED_LOADER_APP"
    exit 0
fi

if [[ -n ${WINE_SIGNED_LOADER:-} ]]; then
    validate_signed_loader "$WINE_SIGNED_LOADER"
    echo "using pre-signed wine.app loader: $SIGNED_LOADER_APP"
else
    : "${WINE_SIGNING_IDENTITY:?set WINE_SIGNED_LOADER or WINE_SIGNING_IDENTITY (Apple Developer signing identity)}"
    : "${WINE_BUNDLE_ID:?set WINE_SIGNED_LOADER or WINE_BUNDLE_ID (Explicit Bundle ID matching your provisioning profile)}"
    : "${WINE_PROVISIONING_PROFILE:?set WINE_SIGNED_LOADER or WINE_PROVISIONING_PROFILE (path to .provisionprofile)}"
    [[ -f $WINE_PROVISIONING_PROFILE ]] || { echo "provisioning profile not found: $WINE_PROVISIONING_PROFILE" >&2; exit 1; }
    python3 - "$WINE_SIGNING_IDENTITY" "$WINE_PROVISIONING_PROFILE" <<'PY'
import hashlib, plistlib, re, subprocess, sys

wanted, prof = sys.argv[1].strip(), sys.argv[2].strip()
id_out = subprocess.check_output(
    ["security", "find-identity", "-v", "-p", "codesigning"],
    stderr=subprocess.DEVNULL,
    text=True,
)
sha1s = []
for line in id_out.splitlines():
    m = re.match(r'^\s*\d+\)\s+([0-9A-Fa-f]{40})\s+"([^"]+)"', line)
    if m and (wanted in (m.group(1), m.group(2)) or wanted.upper() == m.group(1).upper()):
        sha1s.append(m.group(1).upper())
if not sha1s:
    print(f"signing identity not found in Keychain: {wanted}", file=sys.stderr)
    sys.exit(1)
raw = subprocess.check_output(["security", "cms", "-D", "-i", prof], stderr=subprocess.DEVNULL)
pl = plistlib.loads(raw)
prof_sha1s = {hashlib.sha1(c).hexdigest().upper() for c in pl.get("DeveloperCertificates", [])}
if not any(s in prof_sha1s for s in sha1s):
    print(
        f"signing identity {wanted!r} does not match the certificates in {prof} "
        "(macOS AMFI will SIGKILL wine.app at launch)",
        file=sys.stderr,
    )
    sys.exit(1)
PY
fi

ALIAS="$HOME/Library/Caches/winmac-macos-arm64"
mkdir -p "$ALIAS" "$ROOT/target"
ln -sfn "$ROOT/target" "$ALIAS/target"

SRC="$ALIAS/target/wine-arm64-src"
OBJ="$ALIAS/target/wine-arm64-build"
PREFIX="$ALIAS/target/wine-arm64"
WINE_ARM64_REF="${WINE_ARM64_REF:-wine-12.0-rc1}"
WINE_ARM64_REPO="${WINE_ARM64_REPO:-https://gitlab.winehq.org/wine/wine.git}"
LLVM_MINGW="${LLVM_MINGW:-${WINMAC_LLVM_MINGW:-$ALIAS/target/llvm-mingw}}"
FEX_OUT="$ALIAS/target/fex-darwin-src/build/hadron-plus-perf"
BREW="${BREW:-/opt/homebrew}"
JOBS="$(sysctl -n hw.ncpu)"

[[ -x $LLVM_MINGW/bin/arm64ec-w64-mingw32-clang ]] || {
    echo "llvm-mingw not found at $LLVM_MINGW" >&2
    exit 1
}
if [[ ! -d $SRC ]]; then
    echo "cloning upstream Wine ($WINE_ARM64_REF) into $SRC"
    git clone --branch "$WINE_ARM64_REF" --depth 1 "$WINE_ARM64_REPO" "$SRC"
fi
if [[ ${SKIP_FEX_BUILD:-0} != 1 ]] && {
    [[ ! -f $FEX_OUT/build-arm64ec/Bin/libarm64ecfex.dll ]] || [[ ! -f $FEX_OUT/build-unix/libarm64ecfex.so ]]
}; then
    "${0:A:h}/build-fex-arm64.sh"
fi

# Apply patches idempotently. Earlier patches share hunks with later ones
# (e.g. ntdll/unix/loader.c), so skip the loop once the exact patch set is
# stamped on $SRC (or the final patch already reverse-applies).
if (( ${#PATCHES} )); then
    PATCHES_SHA="$(cat "${PATCHES[@]}" | shasum -a 256 | awk '{print $1}')"
    LAST_PATCH="${PATCHES[-1]}"
    if [[ -f $SRC/.winmac-patches-sha && $(<"$SRC/.winmac-patches-sha") == "$PATCHES_SHA" ]]; then
        :
    elif [[ ! -f $SRC/.winmac-patches-sha ]] &&
         patch -d "$SRC" -p1 -R -f -s --dry-run < "$LAST_PATCH" > /dev/null 2>&1; then
        print -r -- "$PATCHES_SHA" > "$SRC/.winmac-patches-sha"
    else
        if [[ -f $SRC/.winmac-patches-sha && -d $SRC/.git ]]; then
            echo "patch set changed; resetting $SRC before re-applying"
            git -C "$SRC" reset --hard -q
            git -C "$SRC" clean -fdq
        fi
        for p in "${PATCHES[@]}"; do
            patch -d "$SRC" -p1 -R -f -s --dry-run < "$p" > /dev/null 2>&1 && continue
            patch -d "$SRC" -p1 -f -s --dry-run < "$p" > /dev/null 2>&1 || {
                echo "${p:t} does not apply to $SRC" >&2
                exit 1
            }
            echo "applying ${p:t}"
            patch -d "$SRC" -p1 -f -s < "$p"
        done
        print -r -- "$PATCHES_SHA" > "$SRC/.winmac-patches-sha"
    fi
fi

export PATH="$BREW/opt/bison/bin:$BREW/opt/flex/bin:$BREW/bin:/usr/bin:/bin:/usr/sbin:/sbin:$LLVM_MINGW/bin"
mkdir -p "$OBJ"
cd "$OBJ"

if [[ ! -f Makefile ]]; then
    echo "configuring native ARM64 Wine"
    CONFIG_SITE=/dev/null "$SRC/configure" \
        ac_cv_func_pipe2=no \
        --prefix="$PREFIX" \
        --enable-archs=arm64ec,aarch64,i386 \
        --with-mingw=clang \
        CODESIGN_IDENTITY="-" \
        CC="/usr/bin/clang -arch arm64" CXX="/usr/bin/clang++ -arch arm64" \
        x86_64_CC="$LLVM_MINGW/bin/x86_64-w64-mingw32-clang" \
        i386_CC="$LLVM_MINGW/bin/i686-w64-mingw32-clang" \
        aarch64_CC="$LLVM_MINGW/bin/aarch64-w64-mingw32-clang" \
        arm64ec_CC="$LLVM_MINGW/bin/arm64ec-w64-mingw32-clang" \
        CFLAGS="-g -O2 -I$BREW/include" \
        LDFLAGS="-L$BREW/lib -Wl,-rpath,$BREW/lib" \
        PKG_CONFIG_PATH="$BREW/lib/pkgconfig" \
        --without-gstreamer --without-cups --without-sane --without-krb5 \
        --without-netapi --without-pcap --without-usb --without-v4l2 --without-capi \
        --without-gphoto --without-x --without-wayland --without-pulse --without-alsa \
        --without-oss --without-udev --without-inotify --without-vulkan --without-opencl \
        --without-ffmpeg > configure.log 2>&1 || { tail -30 configure.log; exit 1; }
fi

echo "building native ARM64 Wine ($JOBS jobs)"
make -j"$JOBS" > make.log 2>&1 || { grep -E 'error:|\*\*\*' make.log | head -20; exit 1; }
make install > install.log 2>&1 || { tail -20 install.log; exit 1; }

# Stage FEX-darwin translator DLLs and native ARM64 Unix helpers if built.
if [[ -f $FEX_OUT/build-arm64ec/Bin/libarm64ecfex.dll ]]; then
    echo "staging FEX-darwin translators into $PREFIX"
    install -m 755 "$FEX_OUT/build-arm64ec/Bin/libarm64ecfex.dll" "$PREFIX/lib/wine/aarch64-windows/libarm64ecfex.dll"
    install -m 755 "$FEX_OUT/build-arm64ec/Bin/libarm64ecfex.dll" "$PREFIX/lib/wine/aarch64-windows/xtajit64.dll"
fi
if [[ -f $FEX_OUT/build-wow64/Bin/libwow64fex.dll ]]; then
    install -m 755 "$FEX_OUT/build-wow64/Bin/libwow64fex.dll" "$PREFIX/lib/wine/aarch64-windows/libwow64fex.dll"
    install -m 755 "$FEX_OUT/build-wow64/Bin/libwow64fex.dll" "$PREFIX/lib/wine/aarch64-windows/xtajit.dll"
fi
for helper in libarm64ecfex.so libwow64fex.so; do
    if [[ -f $FEX_OUT/build-unix/$helper ]]; then
        install -m 755 "$FEX_OUT/build-unix/$helper" "$PREFIX/lib/wine/aarch64-unix/$helper"
        codesign -f -s - "$PREFIX/lib/wine/aarch64-unix/$helper" 2>/dev/null || true
    fi
done

# Install the signed wine.app loader: either swap in the pre-signed/notarized
# loader (preserving its signature and embedded.provisionprofile via ditto),
# or re-embed the user's provisioning profile and re-sign cleanly.
WINE_APP="$PREFIX/lib/wine/aarch64-unix/wine.app"
if [[ -n $SIGNED_LOADER_APP ]]; then
    echo "installing pre-signed wine.app loader into $WINE_APP"
    rm -rf "$WINE_APP"
    ditto --norsrc "$SIGNED_LOADER_APP" "$WINE_APP"
    codesign --verify --deep --strict "$WINE_APP"
elif [[ -d $WINE_APP ]]; then
    chmod u+w "$WINE_APP/Contents/Info.plist"
    /usr/bin/plutil -replace CFBundleIdentifier -string "$WINE_BUNDLE_ID" "$WINE_APP/Contents/Info.plist"
    cp "$WINE_PROVISIONING_PROFILE" "$WINE_APP/Contents/embedded.provisionprofile"
    codesign --force --sign "$WINE_SIGNING_IDENTITY" \
        --entitlements "$SRC/loader/wine_arm64_entitlements.plist" \
        "$WINE_APP"
    codesign --verify --deep --strict "$WINE_APP"
fi

if ! WINEDEBUG=-all "$WINE_APP/Contents/MacOS/wine" --version > /dev/null 2>&1; then
    echo "error: signed wine.app failed to launch (macOS AMFI may have rejected the signature/provisioning profile)" >&2
    exit 1
fi

echo "native ARM64 Wine installed in $PREFIX"

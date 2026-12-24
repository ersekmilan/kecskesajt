#!/bin/sh
# Verify WINMAC_AUDIO_STEADY defaults and ARM64 Wine binary detection across
# play-main-mac.sh and repro-native.sh without running Wine.
set -eu
cd "$(dirname "$0")/../../.."
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
mkdir -p "$root/tools/macos" \
         "$root/target/metal-arm64/aarch64-windows" \
         "$root/target/metal-arm64/aarch64-unix" \
         "$root/arm64-path"
cp tools/macos/play-main-mac.sh tools/macos/repro-native.sh "$root/tools/macos/"
: > "$root/target/metal-arm64/aarch64-windows/winmac_metal.dll"
: > "$root/target/metal-arm64/aarch64-unix/winmac_metal.so"
cat > "$root/arm64-path/wine" <<'FAKE'
#!/bin/sh
exit 0
FAKE
chmod +x "$root/arm64-path/wine"
cat > "$root/tools/macos/winmac.sh" <<'STUB'
#!/bin/sh
set -u
printf '%s|%s\n' "${WINMAC_AUDIO_STEADY:-_}" "${WINMAC_METAL_DLL:-_}"
STUB
chmod +x "$root/tools/macos/winmac.sh"

run_play() {
    env -i PATH="$PATH" WINMAC_GPU=metal RAYS=0 "$@" sh "$root/tools/macos/play-main-mac.sh" test.exe 2>/dev/null
}
run_repro() {
    env -i PATH="$PATH" RAYS=0 "$@" bash "$root/tools/macos/repro-native.sh" test.exe 2>/dev/null
}

# Probe a user install even on Macs with a system converter. Keep the real file
# command on PATH for the Wine architecture checks below.
cat > "$root/arm64-path/file" <<'FAKE'
#!/bin/sh
echo 'Mach-O 64-bit dynamically linked shared library x86_64'
FAKE
chmod +x "$root/arm64-path/file"
case "$(run_repro PATH="$root/arm64-path:$PATH" WINMAC_WINE_ARM64=1)" in
    '1|'*'\aarch64-windows\winmac_metal.dll') ;;
    *) echo "ARM64 discovery failed without HOME" >&2; exit 1 ;;
esac

# WINMAC_AUDIO_STEADY defaults to 1 on both Rosetta and ARM64; explicit 0 still wins.
test "$(run_play)" = '1|_'
test "$(run_play WINMAC_AUDIO_STEADY=0)" = '0|_'
test "$(run_play WINMAC_WINE_ARM64=1)" = '1|_'
test "$(run_play WINMAC_WINE_ARM64=1 WINMAC_AUDIO_STEADY=0)" = '0|_'

case "$(run_repro)" in
    '1|'*'\x86_64-windows\winmac_metal.dll') ;;
    *) echo "unexpected Rosetta repro output: $(run_repro)" >&2; exit 1 ;;
esac
case "$(run_repro WINMAC_AUDIO_STEADY=0)" in
    '0|'*'\x86_64-windows\winmac_metal.dll') ;;
    *) echo "unexpected Rosetta override output: $(run_repro WINMAC_AUDIO_STEADY=0)" >&2; exit 1 ;;
esac
case "$(run_repro WINMAC_WINE_ARM64=1)" in
    '1|'*'\aarch64-windows\winmac_metal.dll') ;;
    *) echo "unexpected ARM64 repro output: $(run_repro WINMAC_WINE_ARM64=1)" >&2; exit 1 ;;
esac
case "$(run_repro WINMAC_WINE_ARM64=1 WINMAC_AUDIO_STEADY=0)" in
    '0|'*'\aarch64-windows\winmac_metal.dll') ;;
    *) echo "unexpected ARM64 override output: $(run_repro WINMAC_WINE_ARM64=1 WINMAC_AUDIO_STEADY=0)" >&2; exit 1 ;;
esac

# A non-arm64 WINE binary inside a directory whose path contains "arm64" must NOT trigger ARM64 mode.
case "$(run_repro WINE="$root/arm64-path/wine")" in
    '1|'*'\x86_64-windows\winmac_metal.dll') ;;
    *) echo "path containing arm64 falsely triggered ARM64 mode: $(run_repro WINE="$root/arm64-path/wine")" >&2; exit 1 ;;
esac

# An actual arm64 binary on WINE without WINMAC_WINE_ARM64=1 selects ARM64 mode.
if file -bL /usr/bin/true 2>/dev/null | head -n 1 | grep -q 'arm64'; then
    case "$(run_repro WINE=/usr/bin/true)" in
        '1|'*'\aarch64-windows\winmac_metal.dll') ;;
        *) echo "arm64 WINE binary did not select ARM64 mode: $(run_repro WINE=/usr/bin/true)" >&2; exit 1 ;;
    esac
fi

# A clean environment has neither a compiler cache nor a default FSR runtime.
# Exercise cold bridge selection with a stub, without invoking a compiler.
rm "$root/target/metal-arm64/aarch64-unix/winmac_metal.so"
cat > "$root/tools/macos/metal-bridge.sh" <<'STUB'
test "$2" = arm64ec-w64-mingw32-clang
STUB
case "$(run_repro WINMAC_WINE_ARM64=1 WINMAC_FSR4=1)" in
    '1|'*'\aarch64-windows\winmac_metal.dll') ;;
    *) echo "ARM64 fallback failed without HOME" >&2; exit 1 ;;
esac

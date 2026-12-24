#!/bin/bash
# Build only committed sources and the launcher. Never copy a local game or Wine prefix.
set -euo pipefail
cd "$(dirname "$0")/../.."
tag=${1:?Usage: tools/macos/package-release.sh vMAJOR.MINOR.PATCH}
[[ $tag =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "Invalid release tag: $tag" >&2; exit 1; }

out="$PWD/target/release-assets"
mkdir -p "$out"
work=$(mktemp -d "$PWD/target/package.XXXXXX")
trap 'rm -rf "$work"' EXIT
git archive --format=tar --prefix=WinMac/ HEAD | tar -xf - -C "$work"
cd "$work/WinMac"
version=$(awk -F'"' '/^version = "/ {print $2; exit}' Cargo.toml)
[[ $tag == "v$version" ]] || { echo "Expected tag v$version, got $tag" >&2; exit 1; }

bash "./Build Launcher.command"
mv target "$work/build"
[[ $(plutil -extract CFBundleShortVersionString raw WinMac.app/Contents/Info.plist) == "$version" ]]
lipo WinMac.app/Contents/MacOS/WinMac -verify_arch arm64
cd "$work"
zip="WinMac-$tag-macOS-arm64.zip"
ditto -c -k --norsrc --noextattr --noqtn --keepParent WinMac "$zip"
ditto -x -k "$zip" unpacked
(
    cd unpacked/WinMac
    codesign --verify --strict WinMac.app
    test -x setup.sh && test -x tools/macos/repro-native.sh || exit 1
    test -f 'START HERE.txt'
    test -f .cargo/config.toml
    test ! -e target
    test ! -e winmac.toml
    test ! -e bench-logs
    test ! -e .git
    tools/macos/tests/picture-viewport.sh
    tools/macos/tests/ambient-defaults.sh
    sh tools/macos/tests/saves-folder.sh
    swiftc -module-cache-path "$work/build/launcher-cache" tools/macos/launcher/Launch.swift \
        tools/macos/tests/Launcher.swift -o "$work/test-launcher"
    "$work/test-launcher"
    swiftc -module-cache-path "$work/build/launcher-cache" tools/macos/launcher/Bindings.swift \
        tools/macos/tests/BindingTests.swift -o "$work/test-bindings"
    "$work/test-bindings"
    swiftc -module-cache-path "$work/build/launcher-cache" tools/macos/launcher/Update.swift \
        tools/macos/tests/Updates.swift -o "$work/test-updates"
    "$work/test-updates"
    swiftc -module-cache-path "$work/build/launcher-cache" tools/macos/launcher/Launch.swift \
        tools/macos/launcher/CommunityModel.swift tools/macos/tests/CommunityTests.swift -o "$work/test-community"
    "$work/test-community"
    bash tools/macos/tests/launcher-update.sh
)
shasum -a 256 "$zip" > "$zip.sha256"
mv "$zip" "$zip.sha256" "$out/"
echo "Verified $out/$zip"

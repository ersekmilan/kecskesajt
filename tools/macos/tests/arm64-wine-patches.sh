#!/bin/zsh
# Check that setup-arm64.sh tells a Wine built with other patches from a current one, without building anything.
set -eu
cd "${0:A:h}/../../.."
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/tools/macos/patches-wine12" "$tmp/alias/target/wine-arm64-src"
ROOT=$tmp ALIAS=$tmp/alias
print one > "$tmp/tools/macos/patches-wine12/a.patch"
print two > "$tmp/tools/macos/patches-wine12/b.patch"
eval "$(sed -n '/^WINE_PATCHES=(/,/^}/p' tools/macos/setup-arm64.sh)"
stamp=$ALIAS/target/wine-arm64-src/.winmac-patches-sha
wine_patches_current || { print -u2 "a build without a stamp would be built again"; exit 1; }
cat "$tmp"/tools/macos/patches-wine12/*.patch | shasum -a 256 | awk '{print $1}' > "$stamp"
wine_patches_current || { print -u2 "a current build would be built again"; exit 1; }
print three >> "$tmp/tools/macos/patches-wine12/b.patch"
if wine_patches_current; then print -u2 "a build with older patches would stay"; exit 1; fi
print "ARM64 Wine patch check passed"

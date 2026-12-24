#!/bin/bash
# Run after Build Launcher.command. Exercise the bundled installer offline.
set -euo pipefail
cd "$(dirname "$0")/../../.."
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
# Run only the launcher step with a stand-in build command. A setup
# started from the System page must leave the running launcher intact.
mkdir "$work/setup"
sed -n '/^# Leave the running app intact/,$p' setup.sh >"$work/setup/launcher-step"
(
    cd "$work/setup"
    echo 'echo built >> calls' > "Build Launcher.command"
    for skip in 1 0; do
        WINMAC_SKIP_LAUNCHER_BUILD=$skip /bin/zsh -efc 'say() { :; }; source ./launcher-step' >/dev/null
        if [[ $skip == 1 ]]; then test ! -e calls; else test "$(cat calls)" = built; fi
    done
)
echo "Setup builds the launcher once and skips it from System"
script="$PWD/WinMac.app/Contents/Resources/update.sh"
version=$(plutil -extract CFBundleShortVersionString raw WinMac.app/Contents/Info.plist)
stage="$work/WinMac"
live="$work/old installation"
mkdir -p "$stage/tools/macos" "$live/WinMac.app" "$live/target" "$live/tools"
cp -R WinMac.app "$stage/"
cp setup.sh .winmac-root "$stage/"
cp tools/macos/repro-native.sh "$stage/tools/macos/"
cp setup.sh .winmac-root "$live/"
touch "$live/WinMac.app/old" "$live/tools/local" "$live/winmac.toml" "$live/target/save"
if command -v x86_64-w64-mingw32-gcc >/dev/null; then
    cp tools/macos/metal-bridge.sh "$stage/tools/macos/"
    mkdir -p "$stage/tools/metal/"{bridge,frame-replay,fg-projection}
    cp tools/metal/fg-projection/projected.h "$stage/tools/metal/fg-projection/"
    cp tools/metal/frame-replay/*capture.h "$stage/tools/metal/frame-replay/"
    cp tools/metal/bridge/*.h tools/metal/bridge/dualsense.m tools/metal/bridge/dualsense-volume.m tools/metal/bridge/msc-worker.c "$stage/tools/metal/bridge/"
    mkdir "$live/target/metal"
    # An installed FSR 4 bridge is built again too (where its runtime folder is on this Mac).
    if [[ -d "$HOME/Library/Application Support/fsr4-native-macos/src" ]]; then
        mkdir -p "$stage/tools/macos/fsr4" "$live/target/metal-fsr4/x86_64-windows"
        cp tools/macos/fsr4/build.sh "$stage/tools/macos/fsr4/"
        echo old > "$live/target/metal-fsr4/x86_64-windows/winmac_metal.dll"
    fi
fi
ditto -c -k --keepParent "$stage" "$work/update.zip"
if bash "$script" "$live" "$work/update.zip" "v$version"0; then exit 1; fi
test -f "$live/WinMac.app/old"
test ! -e "$live/.winmac-update"
# Force a failure after the application has been replaced.
chflags uchg "$live/setup.sh"
trap 'chflags nouchg "$live/setup.sh"; rm -rf "$work"' EXIT
if bash "$script" "$live" "$work/update.zip" "v$version"; then exit 1; fi
chflags nouchg "$live/setup.sh"
test -f "$live/WinMac.app/old"
test ! -e "$live/.winmac-update"
bash "$script" "$live" "$work/update.zip" "v$version"
codesign --verify --strict "$live/WinMac.app"
test -x "$live/tools/macos/repro-native.sh"
test -f "$live"/.winmac-backup-*/files/tools/local
test -f "$live/winmac.toml"
test -f "$live/target/save"
if [[ -d $live/target/metal ]]; then
    test -x "$live/target/metal/gpu-family"
    test -x "$live/target/metal-speaker-trial/gpu-family"
    test -x "$live/target/metal/x86_64-unix/dualsense-volume"
    test -s "$live/target/metal/x86_64-unix/winmac_metal.so"
    test -s "$live/target/metal/x86_64-windows/winmac_metal.dll"
    test -x "$live/target/metal-speaker-trial/x86_64-unix/dualsense-volume"
    test -s "$live/target/metal-speaker-trial/x86_64-unix/winmac_metal.so"
    test -s "$live/target/metal-speaker-trial/x86_64-windows/winmac_metal.dll"
    ! cmp -s "$live/target/"{metal,metal-speaker-trial}/x86_64-unix/winmac_metal.so || exit 1
fi
if [[ -d $live/target/metal-fsr4 ]]; then
    test -s "$live/target/metal-fsr4/x86_64-unix/winmac_metal.so"
    [[ $(wc -c < "$live/target/metal-fsr4/x86_64-windows/winmac_metal.dll") -gt 1000 ]]
fi

# Redirect the official fetch to a local tag and verify clean and dirty checkouts.
export GIT_CONFIG_GLOBAL="$work/gitconfig" GIT_CONFIG_NOSYSTEM=1
git config --global user.email test@example.invalid
git config --global user.name Test
repo="$work/repo"
git init -q "$repo"
cp setup.sh .winmac-root "$repo/"
git -C "$repo" add setup.sh .winmac-root
git -C "$repo" commit -qm base
git clone -q "$repo" "$work/checkout"
mkdir "$work/checkout/WinMac.app"
touch "$repo/new"
git -C "$repo" add new
git -C "$repo" commit -qm release
git -C "$repo" tag "v$version"
git config --global url."$repo".insteadOf https://github.com/sahib453/WinMac.git
echo '# edit' >> "$work/checkout/setup.sh"
if bash "$script" "$work/checkout" "$work/update.zip" "v$version"; then exit 1; fi
test ! -e "$work/checkout/new"
git -C "$work/checkout" restore setup.sh
bash "$script" "$work/checkout" "$work/update.zip" "v$version"
test -f "$work/checkout/new"
codesign --verify --strict "$work/checkout/WinMac.app"

# A checkout that holds the release already (here one commit past it) with an older launcher: nothing of the release
# is installed and the launcher is built from the checkout's own sources.
touch "$work/checkout/local"
git -C "$work/checkout" add local
git -C "$work/checkout" commit -qm ahead
head=$(git -C "$work/checkout" rev-parse HEAD)
rm -rf "$work/checkout/WinMac.app"
mkdir "$work/checkout/WinMac.app"
if bash "$script" "$work/checkout" "$work/update.zip" "v$version" 2> "$work/ahead.err"; then exit 1; fi
grep -q "already has v$version" "$work/ahead.err"
printf '#!/bin/bash\ntouch WinMac.app/built\n' > "$work/checkout/Build Launcher.command"
bash "$script" "$work/checkout" "$work/update.zip" "v$version"
test -f "$work/checkout/WinMac.app/built"
test ! -e "$work/checkout/WinMac.app/Contents"
test "$(git -C "$work/checkout" rev-parse HEAD)" = "$head"
test ! -e "$work/checkout/.winmac-update"

# Histories that each have a commit the other lacks are still refused.
touch "$repo/next"
git -C "$repo" add next
git -C "$repo" commit -qm next
git -C "$repo" tag -f "v$version" > /dev/null
if bash "$script" "$work/checkout" "$work/update.zip" "v$version" 2> "$work/split.err"; then exit 1; fi
grep -q "Update it manually" "$work/split.err"
test "$(git -C "$work/checkout" rev-parse HEAD)" = "$head"

# A release from a mirror installs only from a tag signed by a key in release-signers.txt.
mirror_script="$PWD/WinMac.app/Contents/Resources/mirror-update.sh"
app="$PWD/WinMac.app"
ssh-keygen -q -t ed25519 -N '' -C '' -f "$work/release-key"
ssh-keygen -q -t ed25519 -N '' -C '' -f "$work/other-key"
echo "release namespaces=\"git\" $(cut -d' ' -f1,2 "$work/release-key.pub")" > "$work/signers"
mirror="$work/mirror"
git init -q "$mirror"
mkdir -p "$mirror/tools/macos"
cp setup.sh .winmac-root "$mirror/"
cp tools/macos/repro-native.sh "$mirror/tools/macos/"
printf '[workspace.package]\nversion = "%s"\n' "$version" > "$mirror/Cargo.toml"
printf '#!/bin/bash\nmkdir -p target\ncp -R "%s" WinMac.app\n' "$app" > "$mirror/Build Launcher.command"
git -C "$mirror" add -A
git -C "$mirror" commit -qm mirrored
export GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0="url.$mirror.insteadOf" GIT_CONFIG_VALUE_0=https://mirror.invalid/WinMac.git
mirror_live="$work/mirror installation"
mkdir -p "$mirror_live/WinMac.app"
cp setup.sh .winmac-root "$mirror_live/"
touch "$mirror_live/WinMac.app/old"
for kind in lightweight unsigned other; do
    git -C "$mirror" tag -d "v$version" >/dev/null 2>&1 || true
    case $kind in
        lightweight) git -C "$mirror" tag "v$version" ;;
        unsigned) git -C "$mirror" tag -a -m "v$version" "v$version" ;;
        other) git -C "$mirror" -c gpg.format=ssh -c user.signingkey="$work/other-key" tag -s -m "v$version" "v$version" ;;
    esac
    if bash "$mirror_script" "$mirror_live" https://mirror.invalid/WinMac.git "v$version" "$work/signers" \
            2> "$work/mirror.err"; then exit 1; fi
    grep -q "not signed" "$work/mirror.err"
    test -f "$mirror_live/WinMac.app/old"
done
git -C "$mirror" tag -d "v$version" >/dev/null
git -C "$mirror" -c gpg.format=ssh -c user.signingkey="$work/release-key" tag -s -m "v$version" "v$version"
bash "$mirror_script" "$mirror_live" https://mirror.invalid/WinMac.git "v$version" "$work/signers"
codesign --verify --strict "$mirror_live/WinMac.app"
test ! -e "$mirror_live/WinMac.app/old"
test -f "$mirror_live/Cargo.toml"
test ! -e "$mirror_live/target"
test ! -e "$mirror_live/.winmac-update"
echo "PASS launcher-update"

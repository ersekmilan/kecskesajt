#!/bin/bash
# Called with a verified release ZIP. Stage builds before touching the live install.
set -euo pipefail
export PATH=/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin
cd "$1"
zip=$2
tag=$3
# A release from a mirror (mirror-update.sh) names the mirror and the commit whose signed tag it verified.
source=${4:-https://github.com/sahib453/WinMac.git}
expected=${5:-}
fail() { echo "$*" >&2; exit 1; }
[[ -f .winmac-root && -x setup.sh && -d WinMac.app && ! -L WinMac.app ]] ||
    fail "Keep WinMac.app in its original writable WinMac folder."
[[ $tag =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || fail "Invalid release tag."
mkdir .winmac-update || fail "Check folder permissions and any unfinished .winmac-update folder."
work="$PWD/.winmac-update"
backup="$work/previous"
moved=()
installed=()
finished=no
cleanup() {
    set +eu
    if [[ $finished != yes ]]; then
        for path in "${installed[@]}"; do
            mv "$path" "$stage/$path" || return 1
        done
        for path in "${moved[@]}"; do
            mv "$backup/$path" "$path" || return 1
        done
    fi
    rm -rf "$work"
}
trap cleanup EXIT
mkdir -p "$backup/target"
ditto -x -k "$zip" "$work"
stage="$work/WinMac"
app="$stage/WinMac.app"
[[ -f $stage/.winmac-root && -x $stage/setup.sh && -x $stage/tools/macos/repro-native.sh &&
   $(plutil -extract CFBundleShortVersionString raw "$app/Contents/Info.plist") == "${tag#v}" &&
   $(plutil -extract CFBundleIdentifier raw "$app/Contents/Info.plist") == com.sahib453.winmac.launcher ]] ||
    fail "The release is incomplete or has the wrong version."
codesign --verify --strict "$app"
paths=(WinMac.app)
if [[ -e .git ]]; then
    changes=$(git status --porcelain --untracked-files=no)
    [[ -z $changes ]] ||
        fail "Commit or stash your changes before updating."
    git fetch --no-tags "$source" "refs/tags/$tag"
    commit=$(git rev-parse 'FETCH_HEAD^{commit}')
    [[ -z $expected || $commit == "$expected" ]] || fail "The mirror changed $tag during the update."
    if git merge-base --is-ancestor "$commit" HEAD; then
        # The checkout holds this release already (it was pulled, or is past it) and only the launcher is older. The
        # release's app and bridges would be older than the sources here, so the launcher is built from these sources
        # and nothing of the release is installed.
        [[ -f "Build Launcher.command" ]] && bash "./Build Launcher.command" > "$work/launcher.log" 2>&1 ||
            fail "This checkout already has $tag, but its launcher could not be built. Run Build Launcher.command."
        finished=yes
        exit 0
    fi
    git merge-base --is-ancestor HEAD "$commit" ||
        fail "This checkout has commits that $tag does not. Update it manually (git pull)."
else
    shopt -s dotglob nullglob
    for entry in "$stage"/*; do
        case ${entry##*/} in
            WinMac.app) continue ;;
            target|bench-logs|winmac.toml|.git|.winmac-update|.winmac-backup-*) fail "Unexpected release contents." ;;
        esac
        paths+=("${entry##*/}")
    done
fi
# Back up any retired optional outputs with the rest of the update. On
# rollback the old helper and speaker bridge must match the old sources.
retire=()
stage_bridge() {
    local bridge=$1 arch helper="$1/x86_64-unix/dualsense-volume"
    for arch in x86_64-unix x86_64-windows arm64-unix; do
        mkdir -p "$backup/$bridge/$arch" "$bridge/$arch"
    done
    # arm64-unix holds the library of the native shader preparation, which has to be of the same version (#664).
    paths+=("$bridge/gpu-family" "$bridge/x86_64-unix/winmac_metal.so" "$bridge/x86_64-windows/winmac_metal.dll"
            "$bridge/arm64-unix/winmac_metal.dylib")
    if [[ -x $stage/$helper ]]; then paths+=("$helper"); else retire+=("$helper"); fi
}
if [[ -d target/metal ]]; then
    [[ ! -L target && ! -L target/metal ]] || fail "Update the linked Metal bridge manually."
    mkdir "$stage/target"
    for bridge in target/metal target/metal-speaker-trial; do
        if [[ -L $bridge || -L $bridge/x86_64-unix || -L $bridge/x86_64-windows || -L $bridge/arm64-unix ]]; then
            [[ $bridge != target/metal ]] || fail "Update the linked Metal bridge manually."
            echo "Update the linked DualSense speaker bridge manually." >&2
            continue
        fi
        flag=""
        if [[ $bridge == target/metal-speaker-trial ]]; then flag=--speaker-trial; fi
        if (cd "$stage" && sh tools/macos/metal-bridge.sh "$bridge" "$(command -v x86_64-w64-mingw32-gcc)" "$flag"); then
            stage_bridge "$bridge"
        elif [[ $bridge == target/metal ]]; then
            fail "The Metal bridge failed to build."
        else
            echo "The optional DualSense speaker bridge failed to build. Run Setup to retry." >&2
            retire+=("$bridge/gpu-family" "$bridge/x86_64-unix/dualsense-volume"
                     "$bridge/x86_64-unix/winmac_metal.so" "$bridge/x86_64-windows/winmac_metal.dll"
                     "$bridge/arm64-unix/winmac_metal.dylib")
        fi
    done
fi
# The optional FSR 4 bridge, where it is installed: built again from the new sources against the same runtime
# folder. If it cannot be built the update goes on, and the launcher offers to install FSR 4 again.
fsr="$HOME/Library/Application Support/fsr4-native-macos"
# install.sh notes the folder it used beside the bridge. An install from before that used the folder above.
if [[ ! -L target && ! -L target/metal-fsr4 && -f target/metal-fsr4/fsr4-root && ! -L target/metal-fsr4/fsr4-root ]]; then
    IFS= read -r noted < target/metal-fsr4/fsr4-root || true
    [[ $noted != /* ]] || fsr=$noted
fi
if [[ ! -L target && ! -L target/metal-fsr4 &&
      ! -L target/metal-fsr4/x86_64-unix && ! -L target/metal-fsr4/x86_64-windows && ! -L target/metal-fsr4/arm64-unix &&
      -s target/metal-fsr4/x86_64-windows/winmac_metal.dll && -d $fsr/src ]]; then
    mkdir -p "$stage/target"
    if (cd "$stage" && WINMAC_FSR4_ROOT="$fsr" WINMAC_BUILD_FSR4=1 sh tools/macos/metal-bridge.sh target/metal-fsr4 \
            "$(command -v x86_64-w64-mingw32-gcc)") >/dev/null 2>&1; then
        stage_bridge target/metal-fsr4
    else
        echo "The FSR 4 bridge was not rebuilt. Install FSR 4 again from System." >&2
    fi
fi
# The optional Native ARM64 Metal bridge, where it is installed: rebuilt from the new sources if llvm-mingw is present.
if [[ -s target/metal-arm64/aarch64-windows/winmac_metal.dll && ! -L target/metal-arm64 &&
      ! -L target/metal-arm64/aarch64-unix && ! -L target/metal-arm64/aarch64-windows &&
      ! -L target/metal-arm64/arm64-unix ]]; then
    arm64_cc=""
    for cand in "$PWD"/target/llvm-mingw/bin/arm64ec-w64-mingw32-clang \
                "$HOME/Library/Caches/winmac-macos-arm64/target/llvm-mingw/bin/arm64ec-w64-mingw32-clang"; do
        [[ -x $cand ]] && { arm64_cc="$cand"; break; }
    done
    if [[ -n $arm64_cc ]]; then
        mkdir -p "$stage/target"
        if (cd "$stage" && WINMAC_BRIDGE_ARCH=arm64 sh tools/macos/metal-bridge.sh target/metal-arm64 "$arm64_cc") >/dev/null 2>&1; then
            mkdir -p "$backup"/target/metal-arm64/{aarch64-unix,aarch64-windows,arm64-unix} \
                     target/metal-arm64/{aarch64-unix,aarch64-windows,arm64-unix}
            paths+=(target/metal-arm64/aarch64-unix/winmac_metal.so target/metal-arm64/aarch64-windows/winmac_metal.dll
                    target/metal-arm64/arm64-unix/winmac_metal.dylib)
        else
            echo "The ARM64 Metal bridge was not rebuilt. Re-run ARM64 setup from System." >&2
        fi
    fi
    if [[ -s target/metal-arm64-fsr4/aarch64-windows/winmac_metal.dll && -d $fsr/src && -n $arm64_cc &&
          ! -L target/metal-arm64-fsr4 && ! -L target/metal-arm64-fsr4/aarch64-unix &&
          ! -L target/metal-arm64-fsr4/aarch64-windows && ! -L target/metal-arm64-fsr4/arm64-unix ]]; then
        mkdir -p "$stage/target"
        if (cd "$stage" && WINMAC_BRIDGE_ARCH=arm64 WINMAC_FSR4_ROOT="$fsr" WINMAC_BUILD_FSR4=1 \
                sh tools/macos/metal-bridge.sh target/metal-arm64-fsr4 "$arm64_cc") >/dev/null 2>&1; then
            mkdir -p "$backup"/target/metal-arm64-fsr4/{aarch64-unix,aarch64-windows,arm64-unix} \
                     target/metal-arm64-fsr4/{aarch64-unix,aarch64-windows,arm64-unix}
            paths+=(target/metal-arm64-fsr4/aarch64-unix/winmac_metal.so target/metal-arm64-fsr4/aarch64-windows/winmac_metal.dll
                    target/metal-arm64-fsr4/arm64-unix/winmac_metal.dylib)
        else
            echo "The ARM64 FSR 4 bridge was not rebuilt. Install FSR 4 again from System." >&2
        fi
    fi
fi
for path in ${retire[@]+"${retire[@]}"}; do
    if [[ -e $path || -L $path ]]; then
        mkdir -p "$backup/${path%/*}"
        mv "$path" "$backup/$path"
        moved+=("$path")
    fi
done
for path in "${paths[@]}"; do
    if [[ -e $path || -L $path ]]; then
        mv "$path" "$backup/$path"
        moved+=("$path")
    fi
    mv "$stage/$path" "$path"
    installed+=("$path")
done
if [[ -e .git ]]; then
    git merge --ff-only --no-overwrite-ignore "$commit"
else
    # Preserve local edits inside replaced source directories.
    saved=$(mktemp -d "$PWD/.winmac-backup-XXXXXX")
    mv "$backup" "$saved/files"
fi
finished=yes

#!/bin/bash
# Run with bash. Exercise the source updater offline with disposable installs.
set -euo pipefail
updater="$(cd "$(dirname "$0")/../launcher" && pwd)/update.sh"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# The updater sets PATH, so load these mocks as Bash functions.
cat > "$work/mocks" <<'MOCKS'
ditto() { cp -R "$FIXTURE/release" "$4/WinMac"; }
plutil() {
    case "$2" in
        CFBundleShortVersionString) echo 0.1.6 ;;
        CFBundleIdentifier) echo com.sahib453.winmac.launcher ;;
        *) return 1 ;;
    esac
}
codesign() { test -f "$3/new"; }
mv() {
    if [[ $UPDATE_CASE == *rollback && $1 == */WinMac/target/metal-fsr4/x86_64-windows/winmac_metal.dll ]]; then
        echo "Mock DLL install failure" >&2
        return 1
    fi
    command mv "$@"
}
MOCKS

release="$work/release"
mkdir -p "$release/WinMac.app" "$release/tools/macos"
touch "$release/.winmac-root" "$release/WinMac.app/new" "$release/setup.sh" "$release/tools/macos/repro-native.sh"
chmod +x "$release/setup.sh" "$release/tools/macos/repro-native.sh"
cat > "$release/tools/macos/metal-bridge.sh" <<'BUILD'
#!/bin/sh
set -eu
printf '%s\n' "$1" >> "$CASE_DIR/builds"
if [ "${WINMAC_BRIDGE_ARCH:-}" = arm64 ]; then
    # Run the selected compiler from the staged release, as the real bridge build does.
    "$2"
    mkdir -p "$1/aarch64-unix" "$1/aarch64-windows" "$1/arm64-unix"
    echo new-so > "$1/aarch64-unix/winmac_metal.so"
    echo new-dll > "$1/aarch64-windows/winmac_metal.dll"
    echo new-dylib > "$1/arm64-unix/winmac_metal.dylib"
    exit 0
fi
if [ "$1" = target/metal-fsr4 ]; then
    test "$WINMAC_BUILD_FSR4" = 1
    if [ "$UPDATE_CASE" = noted-root ]; then
        test "$WINMAC_FSR4_ROOT" = "$CASE_DIR/noted runtime"
    else
        test "$WINMAC_FSR4_ROOT" = "$HOME/Library/Application Support/fsr4-native-macos"
    fi
    if [ "$UPDATE_CASE" = build-failure ]; then exit 1; fi
fi
mkdir -p "$1/x86_64-unix" "$1/x86_64-windows" "$1/arm64-unix"
echo new-family > "$1/gpu-family"
case "$UPDATE_CASE/$1" in
    metal-failure/target/metal|speaker-failure/target/metal-speaker-trial|optional-rollback/target/metal-speaker-trial) exit 1 ;;
    guard-failure/*|optional-rollback/*) ;;
    *) echo new-volume > "$1/x86_64-unix/dualsense-volume"
       chmod +x "$1/x86_64-unix/dualsense-volume" ;;
esac
echo new-so > "$1/x86_64-unix/winmac_metal.so"
echo new-dll > "$1/x86_64-windows/winmac_metal.dll"
echo new-dylib > "$1/arm64-unix/winmac_metal.dylib"
BUILD

seed_bridge() {
    mkdir -p "$1/x86_64-unix" "$1/x86_64-windows" "$1/arm64-unix"
    echo old-family > "$1/gpu-family"
    echo old-volume > "$1/x86_64-unix/dualsense-volume"
    echo old-so > "$1/x86_64-unix/winmac_metal.so"
    echo old-dll > "$1/x86_64-windows/winmac_metal.dll"
    echo old-dylib > "$1/arm64-unix/winmac_metal.dylib"
}

run_case() {
    local name=$1 case_dir="$work/$1" variant
    local live="$case_dir/live" shared="$case_dir/shared" case_home="$case_dir/home"
    local status=0 expected_status=0 expected_builds= expected_file=old link=
    mkdir -p "$live/WinMac.app" "$live/target" "$shared" "$case_home/Library/Application Support/fsr4-native-macos/src"
    cp -p "$release/.winmac-root" "$release/setup.sh" "$live/"
    touch "$live/WinMac.app/old" "$case_dir/builds"
    local bridge="$live/target/metal-fsr4"
    if [[ $name == arm64-local ]]; then
        local cc="$live/target/llvm-mingw/bin/arm64ec-w64-mingw32-clang"
        mkdir -p "${cc%/*}"
        printf '#!/bin/sh\nexit 0\n' > "$cc"
        chmod +x "$cc"
        for variant in metal-arm64 metal-arm64-fsr4; do
            mkdir -p "$live/target/$variant/aarch64-windows" "$live/target/$variant/arm64-unix"
            echo old-dylib > "$live/target/$variant/arm64-unix/winmac_metal.dylib"
            echo old-dll > "$live/target/$variant/aarch64-windows/winmac_metal.dll"
        done
    fi
    seed_bridge "$bridge"
    # install.sh notes the runtime folder it used beside the bridge: the rebuild is against that folder.
    if [[ $name == noted-root ]]; then
        rm -r "$case_home/Library/Application Support/fsr4-native-macos"
        mkdir -p "$case_dir/noted runtime/src"
        printf '%s\n' "$case_dir/noted runtime" > "$bridge/fsr4-root"
    fi

    case "$name" in
        both-bridges|linked-target-with-metal|metal-failure|speaker-failure|guard-failure|optional-rollback)
            seed_bridge "$live/target/metal"
            seed_bridge "$live/target/metal-speaker-trial" ;;
    esac
    case "$name" in
        linked-target|linked-target-with-metal) link="$live/target" ;;
        linked-bridge) link="$bridge" ;;
        linked-unix) link="$bridge/x86_64-unix" ;;
        linked-windows) link="$bridge/x86_64-windows" ;;
        linked-native) link="$bridge/arm64-unix" ;;
    esac
    if [[ -n $link ]]; then
        mv "$link" "$shared/original"
        ln -s "$shared/original" "$link"
        cp -R "$shared" "$case_dir/expected"
    fi

    case "$name" in
        both-bridges|guard-failure|speaker-failure|optional-rollback)
            expected_builds=$'target/metal\ntarget/metal-speaker-trial\ntarget/metal-fsr4'
            if [[ $name == optional-rollback ]]; then expected_status=1; else expected_file=new; fi ;;
        metal-failure) expected_builds=target/metal; expected_status=1 ;;
        arm64-local)
            expected_builds=$'target/metal-fsr4\ntarget/metal-arm64\ntarget/metal-arm64-fsr4'
            expected_file=new ;;
        fsr4-only|noted-root) expected_builds=target/metal-fsr4; expected_file=new ;;
        build-failure) expected_builds=target/metal-fsr4 ;;
        rollback) expected_builds=target/metal-fsr4; expected_status=1 ;;
        linked-target-with-metal) expected_status=1 ;;
    esac

    env -i HOME="$case_home" BASH_ENV="$work/mocks" FIXTURE="$work" CASE_DIR="$case_dir" UPDATE_CASE="$name" \
        /bin/bash "$updater" "$live" "$case_dir/mock.zip" v0.1.6 > "$case_dir/output" 2>&1 || status=$?
    if [[ $status != "$expected_status" ]]; then
        cat "$case_dir/output" >&2
        echo "FAIL $name: expected exit $expected_status, got $status" >&2
        return 1
    fi
    if [[ -n $link ]]; then
        test -L "$link"
        if ! diff -r "$case_dir/expected" "$shared"; then
            echo "FAIL $name: shared bridge contents changed" >&2
            return 1
        fi
    fi
    if [[ $(cat "$case_dir/builds") != "$expected_builds" ]]; then
        echo "FAIL $name: unexpected builds: $(cat "$case_dir/builds")" >&2
        return 1
    fi
    test ! -e "$live/.winmac-update"
    test "$(cat "$bridge/gpu-family")" = "$expected_file-family"
    if [[ $name != guard-failure ]]; then test "$(cat "$bridge/x86_64-unix/dualsense-volume")" = "$expected_file-volume"; fi
    test "$(cat "$bridge/x86_64-unix/winmac_metal.so")" = "$expected_file-so"
    test "$(cat "$bridge/x86_64-windows/winmac_metal.dll")" = "$expected_file-dll"
    test "$(cat "$bridge/arm64-unix/winmac_metal.dylib")" = "$expected_file-dylib"
    if [[ $expected_status == 0 ]]; then
        test -f "$live/WinMac.app/new"
    else
        test -f "$live/WinMac.app/old"
        test ! -e "$live/WinMac.app/new"
    fi
    case "$name" in
        arm64-local)
            for variant in metal-arm64 metal-arm64-fsr4; do
                test "$(cat "$live/target/$variant/aarch64-windows/winmac_metal.dll")" = new-dll
                test "$(cat "$live/target/$variant/aarch64-unix/winmac_metal.so")" = new-so
                test "$(cat "$live/target/$variant/arm64-unix/winmac_metal.dylib")" = new-dylib
            done
            ;;
        both-bridges)
            for variant in metal metal-speaker-trial; do
                test "$(cat "$live/target/$variant/gpu-family")" = new-family
                test "$(cat "$live/target/$variant/x86_64-unix/dualsense-volume")" = new-volume
                test "$(cat "$live/target/$variant/arm64-unix/winmac_metal.dylib")" = new-dylib
            done
            test "$(cat "$live/target/metal/x86_64-windows/winmac_metal.dll")" = new-dll
            test "$(cat "$live"/.winmac-backup-*/files/target/metal-fsr4/x86_64-windows/winmac_metal.dll)" = old-dll
            ;;
        guard-failure)
            for variant in metal metal-speaker-trial metal-fsr4; do
                test ! -e "$live/target/$variant/x86_64-unix/dualsense-volume"
                test "$(cat "$live/target/$variant/x86_64-windows/winmac_metal.dll")" = new-dll
            done ;;
        speaker-failure)
            grep -q 'optional DualSense speaker bridge failed' "$case_dir/output"
            test "$(cat "$live/target/metal/x86_64-windows/winmac_metal.dll")" = new-dll
            test ! -e "$live/target/metal-speaker-trial/x86_64-windows/winmac_metal.dll"
            test ! -e "$live/target/metal-speaker-trial/x86_64-unix/winmac_metal.so"
            test ! -e "$live/target/metal-speaker-trial/arm64-unix/winmac_metal.dylib"
            test ! -e "$live/target/metal-speaker-trial/gpu-family" ;;
        metal-failure|optional-rollback)
            for variant in metal metal-speaker-trial; do
                test "$(cat "$live/target/$variant/gpu-family")" = old-family
                test "$(cat "$live/target/$variant/x86_64-unix/dualsense-volume")" = old-volume
                test "$(cat "$live/target/$variant/x86_64-windows/winmac_metal.dll")" = old-dll
            done ;;
        fsr4-only) test ! -e "$live/target/metal" ;;
        build-failure) grep -q 'The FSR 4 bridge was not rebuilt' "$case_dir/output" ;;
        rollback) grep -q 'Mock DLL install failure' "$case_dir/output" ;;
        linked-target-with-metal) grep -q 'Update the linked Metal bridge manually' "$case_dir/output" ;;
    esac
    echo "PASS $name"
}

for scenario in both-bridges guard-failure speaker-failure metal-failure optional-rollback \
    arm64-local fsr4-only noted-root build-failure rollback linked-bridge linked-unix linked-windows linked-native \
    linked-target-with-metal linked-target; do
    (run_case "$scenario")
done

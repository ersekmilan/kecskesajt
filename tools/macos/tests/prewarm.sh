#!/bin/bash
# Exercise the progress stream and failure propagation without Wine or game files.
set -eu
cd "$(dirname "$0")/../../.."
mkdir -p target
tmp=$(mktemp -d "$PWD/target/test-prewarm.XXXXXXXX")
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/tools/macos" "$tmp/target"
cp tools/macos/prewarm-metal.sh "$tmp/tools/macos/"
cd "$tmp"
export WINMAC_PREWARM_WINDOW=0
cat > fake-wine <<'RUN'
#!/bin/bash
set -eu
[[ $WINMAC_PREWARM == auto && $# == 6 && $* == 'app translate --cache --jobs 4 Test Pack' ]]
case "$RESULT" in
    cold|cached)
        n=0
        if [[ $RESULT == cold ]]; then n=2; fi
        for done in 2 4; do
            echo "test: $done of 10 containers (20%), 2 s; all files so far: 2 cached, $n translated, 0 refused"
        done
        echo 'containers   10 in 2.3 s: 8 already cached, 2 translated, 0 refused' ;;
    fresh) echo 'containers   10 in 1.3 s: 0 already cached, 9 translated, 1 refused' ;;
    ready) echo 'Shader pack scan skipped (previously processed). Metal pipelines are built during play.' ;;
    empty) echo 'containers   10 in 1.3 s: 0 already cached, 0 translated, 10 refused' ;;
esac
exit "$STATUS"
RUN
chmod +x fake-wine
run() { WINMAC_PREWARM=auto bash tools/macos/prewarm-metal.sh ./fake-wine app "Test Pack" 4; }
RESULT=fresh STATUS=0 run
RESULT=ready STATUS=0 run
grep -q '^WINMAC_END 0' target/prewarm.*
if RESULT=empty STATUS=0 run; then exit 1; fi
if RESULT=fresh STATUS=7 run; then exit 1; else [[ $? == 7 ]]; fi
grep -q '^WINMAC_END 7' target/prewarm.*

# A cache hit or a scan with no translations should never trigger a popup.
cat > target/prewarm-window <<'WINDOW'
#!/bin/bash
echo "$RESULT" >> target/shown
WINDOW
chmod +x target/prewarm-window
export WINMAC_PREWARM_WINDOW=1
RESULT=ready STATUS=0 run
RESULT=cached STATUS=0 run
RESULT=cold STATUS=0 run
for i in {1..30}; do
    [[ -s target/shown ]] && break
    sleep 0.1
done
[[ $(cat target/shown) == cold ]]

# Native ARM64 mode (empty wine arg) and Metal compute-PSO progress trigger.
cat > fake-native <<'NATIVE'
#!/bin/bash
set -eu
[[ $WINMAC_PREWARM == auto && $# == 5 && $* == 'translate --cache --jobs 4 Test Pack' ]]
case "$RESULT" in
    metal_warm)
        echo "test: 4 of 10 containers (40%), 2 s; all files so far: 4 cached, 0 translated, 0 refused; metal: 2 IR, 0 compute"
        echo 'containers   10 in 0.5 s: 10 already cached, 0 translated, 0 refused' ;;
    metal_cold)
        echo "test: 4 of 10 containers (40%), 2 s; all files so far: 4 cached, 0 translated, 0 refused; metal: 2 IR, 2 compute"
        echo 'containers   10 in 2.5 s: 10 already cached, 0 translated, 0 refused' ;;
    metal_none|metal_some)
        n=0; if [[ $RESULT == metal_some ]]; then n=3; fi
        echo 'containers   10 in 0.5 s: 10 already cached, 0 translated, 0 refused'
        echo "metal        $n graphics IR warmed, 0 compute PSOs built, 0 compute cached, 7 failed" ;;
esac
NATIVE
chmod +x fake-native
rm -f target/shown
RESULT=metal_warm WINMAC_PREWARM=auto bash tools/macos/prewarm-metal.sh "" ./fake-native "Test Pack" 4
[[ ! -s target/shown ]]
RESULT=metal_cold WINMAC_PREWARM=auto bash tools/macos/prewarm-metal.sh "" ./fake-native "Test Pack" 4
for i in {1..30}; do
    [[ -s target/shown ]] && break
    sleep 0.1
done
[[ $(cat target/shown) == metal_cold ]]

# Every pipeline failed: not a finished preparation. A few that fail are.
native() { WINMAC_PREWARM=auto bash tools/macos/prewarm-metal.sh "" ./fake-native "Test Pack" 4; }
if RESULT=metal_none native; then echo "A preparation without one pipeline passed" >&2; exit 1; fi
RESULT=metal_some native

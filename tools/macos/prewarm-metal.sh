#!/bin/bash
# Called with the final game environment and the Wine path of the shader pack.
set -eu -o pipefail
wine=$1
exe=$2
pack=$3
jobs=$4
log=$(mktemp "$PWD/target/prewarm.XXXXXXXX")
trap 'printf "\nWINMAC_END %s\n" "$?" >> "$log"' EXIT
echo "Shader preparation log: $log" >&2
show_progress() {
    local window="$PWD/target/prewarm-window" source_file=tools/macos/prewarm-window.swift
    if [ ! -x "$window" ] || [ "$source_file" -nt "$window" ]; then
        if ! swiftc -swift-version 5 "$source_file" -o "$window.$$" || ! mv -f "$window.$$" "$window"; then
            echo "Progress window unavailable. Continuing in the terminal." >&2
            return 0
        fi
    fi
    "$window" "$log" "$$" </dev/null >/dev/null 2>&1 &
}

# A startup delay doesn't mean there's any translation work. Wait for
# actual progress with new translations or compute PSO builds before opening a window.
progress() {
    local line shown=0
    while IFS= read -r line || [[ -n "$line" ]]; do
        printf '%s\n' "$line" >&2
        if [[ $shown == 0 && ${WINMAC_PREWARM_WINDOW:-1} != 0 &&
              $line == *" containers ("* && $line != *" containers (100%)"* &&
              ( $line =~ "cached, "[1-9][0-9]*" translated" || $line =~ "IR, "[1-9][0-9]*" compute" ) ]]; then
            shown=1
            show_progress
        fi
    done
}

if [[ -n "$wine" ]]; then
    WINMAC_PREWARM="${WINMAC_PREWARM:-auto}" "$wine" "$exe" translate --cache --jobs "$jobs" "$pack" 2>&1 |
        tee -a "$log" | progress
else
    WINMAC_PREWARM="${WINMAC_PREWARM:-auto}" "$exe" translate --cache --jobs "$jobs" "$pack" 2>&1 |
        tee -a "$log" | progress
fi
grep -Fq 'Shader pack scan skipped (previously processed).' "$log" && exit 0
grep -Eq '^containers +[1-9][0-9]* in .*: ([1-9][0-9]* already cached|[0-9]+ already cached, [1-9][0-9]* translated)' "$log" ||
    { echo "No usable shader entries reported for $pack" >&2; exit 1; }
# No Metal device, or a library of another version: every pipeline fails, and that is no finished preparation (#664).
if grep -Eq '^metal +0 graphics IR warmed, 0 compute PSOs built, 0 compute cached, [1-9][0-9]* failed' "$log"; then
    echo "No Metal pipeline could be prepared for $pack" >&2
    exit 1
fi

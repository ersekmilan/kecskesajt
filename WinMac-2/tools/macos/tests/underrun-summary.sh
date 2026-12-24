#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
result=$(python3 underrun-summary.py <<'LOG'
winmac_coreaudio: stream 0xabc ran dry 2 times in the last 5 s (2 in all, 99 frames of silence), held 30
winmac_coreaudio: stream 0xabc ran dry 3 times in the last 5 s (5 in all, 130 frames of silence), held 20
wine: winmac_coreaudio: stream 123 ran dry 1 times in the last 5 s (1 in all, 40 frames of silence), held 10
winmac_coreaudio: stream 123 ran dry 9 times
LOG
)
test "$result" = "Reported underruns 6 across 3 reports (2 stream IDs)
Most underruns in one 5 s report 3"
if python3 underrun-summary.py </dev/null; then exit 1; fi

#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
result=$(printf 'audio diag mixer_hz=187.0 gap_max_ms=8.30\nspatial audio diag full=3\naudio diag gap_max_ms=14.32 \033[1mmixer_hz\033[0m=186.9\naudio diag mixer_hz=1\n' | python3 mixer-summary.py)
test "$result" = "Mixer below 187 Hz in 1/2 intervals
Minimum rate 186.9 Hz, longest mixer gap 14.32 ms"
if python3 mixer-summary.py </dev/null; then exit 1; fi

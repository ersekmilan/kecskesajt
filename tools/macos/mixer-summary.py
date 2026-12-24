"""Summarize WINMAC_AUDIO_DIAG mixer intervals from one run on stdin."""

import re
import sys

ansi = re.compile(r"\x1b\[[0-9;]*m")
field = re.compile(r"\b(mixer_hz|gap_max_ms)=(\d+(?:\.\d+)?)(?=\s|$)")
samples = slow = 0
lowest = float("inf")
longest = 0.0
for line in sys.stdin.buffer:
    line = ansi.sub("", line.decode(errors="replace"))
    if "audio diag" not in line or "spatial audio diag" in line:
        continue
    values = dict(field.findall(line))
    if len(values) != 2:
        continue
    rate = float(values["mixer_hz"])
    samples += 1
    slow += rate < 187
    lowest = min(lowest, rate)
    longest = max(longest, float(values["gap_max_ms"]))

if not samples:
    sys.exit("No complete mixer intervals found. Record with WINMAC_AUDIO_DIAG=1.")
print(f"Mixer below 187 Hz in {slow}/{samples} intervals")
print(f"Minimum rate {lowest:.1f} Hz, longest mixer gap {longest:.2f} ms")

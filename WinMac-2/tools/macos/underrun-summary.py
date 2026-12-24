"""Count reported CoreAudio underruns in one WINMAC_AUDIO_DIAG log on stdin."""

import re
import sys

report = re.compile(
    rb"winmac_coreaudio: stream (\S+) ran dry (\d+) times in the last 5 s "
    rb"\(\d+ in all, \d+ frames of silence\)"
)
streams = set()
reports = total = peak = 0
for line in sys.stdin.buffer:
    match = report.search(line)
    if match:
        streams.add(match[1])
        # Only the first count is per interval. The other counters accumulate.
        count = int(match[2])
        reports += 1
        total += count
        peak = max(peak, count)

if not reports:
    sys.exit("No underrun reports found. Quiet intervals and missing diagnostics look alike.")
print(f"Reported underruns {total} across {reports} reports ({len(streams)} stream IDs)")
print(f"Most underruns in one 5 s report {peak}")

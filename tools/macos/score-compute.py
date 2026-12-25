#!/usr/bin/env python3
"""Rank compute pipelines by total GPU time in the last N reports of each launch.

Use WINMAC_METAL_GPU_TIMES=2 WINMAC_METAL_GPU_TIMES_ROWS=600 WINMAC_PROGRAM_NAMES=1.
Only logged rows count. By default mixed encoders charge their work to the first pipeline.
Use --unmixed-only with WINMAC_METAL_GPU_TIMES=1 to keep only single-pipeline rows.
Use --by-dispatches to find high-frequency kernels independently of total time.
Use --frame-marker with the exact name of a program dispatched once per rendered frame.
Use --skip-last to inspect an earlier slowdown after the game has recovered.
"""
import argparse
import re
from collections import Counter, deque
from pathlib import Path


def render_sizes(lines, count, skip_last=0):
    """Rank reported render sizes over exactly the selected GPU reports."""
    reports = deque(maxlen=count + skip_last)
    for line in lines:
        if "winmac_metal: gpu times (" in line:
            reports.append([])
        elif "winmac_metal: render passes by size (" in line and reports:
            reports[-1].extend(re.findall(
                r"(\d+x\d+) (\d+) passes (\d+) draws ([\d.]+) ms;", line))
    if len(reports) < count + skip_last:
        raise ValueError("too few GPU reports for this render window")
    for _ in range(skip_last):
        reports.pop()
    if not all(reports):
        raise ValueError("missing render sizes in selected GPU reports")
    times, passes, draws, seen = Counter(), Counter(), Counter(), Counter()
    for report in reports:
        seen.update({size for size, *_ in report})
        for size, n, d, duration in report:
            times[size] += float(duration)
            passes[size] += int(n)
            draws[size] += int(d)
    for size, duration in times.most_common():
        yield (f"{duration:9.1f} {passes[size]:10} {draws[size]:10} {seen[size]:7}  {size}")


def measure(lines, count, details=False, frame_marker=None, skip_last=0, unmixed_only=False, by_dispatches=False):
    reports = deque(maxlen=count + skip_last)
    shaders = {}
    binaries = {}
    groups = {}
    # Synthetic pipeline IDs from metal-bridge.sh. GT_ACCEL covers all
    # acceleration structure commands in the encoder, including refits. The
    # classic bridge splits out bottom refits and top work at level 2 and up.
    names = {
        "0xa8b103": "ambient_gather", "0xa8b104": "ambient_raise",
        "0xacce10": "metal_acceleration_structures",
        "0xacce11": "metal_bottom_refit",
        "0xacce12": "metal_top_build_or_refit",
        "0xdec0d0": "metal_decode_indices", "0xdec0d1": "metal_decode_positions",
        "0xc0b1e0": "metal_copy_positions", "0x51e3e0": "metal_structure_view",
    }
    for line in lines:
        if "winmac_metal: gpu times (" in line:
            reports.append([])
        elif "by pipeline " in line and reports:
            row = re.search(r"by pipeline (0x\w+): ([\d.]+) ms in \d+ encoders "
                            r"\((\d+) with other pipelines too\), (\d+) dispatches", line)
            if row:
                handle, ms, mixed, calls = row.groups()
                shader = shaders.get(handle, handle)
                if details and handle not in groups:
                    shape = re.search(r"groups of (\d+x\d+x\d+)", line)
                    if shape:
                        groups[handle] = shape[1]
                key = (shader, binaries.get(handle), groups.get(handle)) if details else shader
                reports[-1].append((key, float(ms), int(mixed), int(calls)))
        elif "dxil " in line and " fnv " in line:
            match = re.search(r"compute pipeline (0x\w+) dxil (\d+) bytes fnv ([0-9a-f]{16})", line)
            if match:
                handle, size, fnv = match.groups()
                binaries[handle] = (fnv, size)
                # Metal can reuse an address after a pipeline is released.
                shaders.pop(handle, None)
                groups.pop(handle, None)
        elif "compute pipeline made" in line:
            match = re.search(r"compute pipeline made handle=(0x\w+) shaders=\[compute (\w+)", line)
            if match:
                shaders[match[1]] = match[2]
                if details:
                    shape = re.search(r"threads=\[(\d+), (\d+), (\d+)\]", line)
                    if shape:
                        groups[match[1]] = "x".join(shape.groups())
        elif "program first seen" in line:
            match = re.search(r'program first seen stage="?compute"? hash="?(\w+)"? program=(\S+)', line)
            if match:
                names[match[1]] = match[2]

    if len(reports) < count + skip_last:
        raise ValueError(f"need {count + skip_last} GPU reports before skipping the last {skip_last}")
    for _ in range(skip_last):
        reports.pop()
    if not all(reports):
        raise ValueError(f"need {count} consecutive GPU reports with pipeline timings")
    total, mixed, calls, seen = Counter(), Counter(), Counter(), Counter()
    frames = 0
    for report in reports:
        if frame_marker:
            markers = []
            for key, _, other, dispatches in report:
                shader = key[0] if details else key
                if names.get(shader, shader) == frame_marker:
                    markers.append((other, dispatches))
            if len(markers) != 1 or markers[0][0] or not markers[0][1]:
                raise ValueError("need one unmixed frame marker in every report")
            frames += markers[0][1]
        if unmixed_only:
            # Filter after validating frame markers. Dropping a mixed marker
            # would silently undercount frames and inflate costs per frame.
            report = [row for row in report if not row[2]]
        seen.update({key for key, *_ in report})
        for key, duration, other, dispatches in report:
            total[key] += duration
            mixed[key] += other
            calls[key] += dispatches
    if not total:
        raise ValueError("no single-pipeline rows in selected reports")
    ranking = calls if by_dispatches else total
    for key, _ in ranking.most_common():
        duration = total[key]
        average = f"{duration / calls[key]:.4f}" if calls[key] else "n/a"
        if details:
            shader, binary, group = key
            fnv, size = binary or ("-", "-")
            label = f"{fnv:16} {size:>7} {group or '-':>10}  {names.get(shader, shader)}"
        else:
            label = names.get(key, key)
        per_frame = f"{duration / frames:9.4f} " if frames else ""
        yield (f"{per_frame}{duration:9.1f} {average:>11} {calls[key]:10} {mixed[key]:7} "
               f"{seen[key]:7}  {label}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--render-sizes", action="store_true",
                        help="also rank reported render target sizes in the same windows")
    parser.add_argument("--reports", type=int, default=5)
    parser.add_argument("--skip-last", type=int, default=0, help="exclude this many recent GPU reports")
    parser.add_argument("--frame-marker", help="exact program name dispatched once per frame")
    parser.add_argument("--details", action="store_true", help="split by DXIL binary and show threadgroup sizes")
    parser.add_argument("--unmixed-only", action="store_true", help="exclude rows containing mixed encoders")
    parser.add_argument("--by-dispatches", action="store_true", help="rank by dispatch count instead of duration")
    parser.add_argument("--top", type=int, default=15)
    parser.add_argument("logs", nargs="+", type=Path)
    args = parser.parse_args()
    if min(args.reports, args.top) < 1:
        parser.error("reports and top must be positive")
    if args.skip_last < 0:
        parser.error("skip-last must be nonnegative")
    for path in args.logs:
        try:
            with path.open(errors="replace") as log:
                suffix = f" before the latest {args.skip_last}" if args.skip_last else ""
                print(path.name, "last", args.reports, "reports" + suffix)
                columns = "DXIL FNV           bytes    threads  " if args.details else ""
                prefix = " ms/frame " if args.frame_marker else ""
                print(f"{prefix} total ms ms/dispatch dispatches   mixed reports  {columns}program")
                rows = measure(log, args.reports, args.details, args.frame_marker, args.skip_last,
                               args.unmixed_only, args.by_dispatches)
                for _, row in zip(range(args.top), rows):
                    print(row)
                if args.render_sizes:
                    log.seek(0)
                    print(" total ms     passes      draws reports  render target (reported sizes only)")
                    for _, row in zip(range(args.top), render_sizes(log, args.reports, args.skip_last)):
                        print(row)
        except (ValueError, OSError) as error:
            parser.error(f"{path}  {error}")

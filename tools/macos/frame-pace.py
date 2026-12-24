#!/usr/bin/env python3
"""Summarize one Metal log. Each --span START:END selects (START, END] by summary frame."""
import argparse
import json
import re
from datetime import datetime, timedelta, timezone
from pathlib import Path
from statistics import median


def numbers(line):
    return {key: float(value) if "." in value else int(value)
            for key, value in re.findall(r"\b(\w+)=(\d+(?:\.\d+)?)\b", line)}


def stamp(line):
    return datetime.fromisoformat(line.split()[0].replace("Z", "+00:00"))


def utc(value):
    return value.astimezone(timezone.utc).isoformat(timespec="milliseconds")


def distribution(values):
    ordered = sorted(values)
    if not ordered:
        return None
    last = len(ordered) - 1
    return dict(samples=len(ordered), median=median(ordered), p95=ordered[last*95//100],
                p99=ordered[last*99//100], maximum=ordered[-1])


def parse(lines):
    summaries, cold, displays = [], [], []
    ticks, hitches, interp = {}, {}, {}
    transfer = None
    verified = translated = 0
    for line in lines:
        line = re.sub(r"\x1b\[[0-9;]*m", "", line)
        if "metal frame summary" in line:
            row = numbers(line)
            row["end"] = stamp(line)
            if summaries and (row["frame"] <= summaries[-1]["frame"] or row["end"] <= summaries[-1]["end"]):
                raise ValueError("Expected a single launch with increasing summary frames and times")
            if transfer and 0 <= (row["end"]-transfer[0]).total_seconds() < 1:
                row.update(copy_mb=transfer[1], copy_ms=transfer[2])
            summaries.append(row)
            transfer = None
        elif "texture copy-back (" in line:
            match = re.search(r"([\d.]+) MB/frame in ([\d.]+) ms/frame", line)
            if match:
                transfer = stamp(line), float(match[1]), float(match[2])
        elif "metal clean verify:" in line:
            verified += numbers(line)["verify_frames"]
        elif "shader translated" in line:
            translated += 1
            if "cached=false" in line:
                end = stamp(line)
                duration = numbers(line)["ms"]
                match = re.search(r"\bhash=([0-9a-fA-F]+)\b", line)
                if not match:
                    raise ValueError("Missing shader hash in uncached translation")
                shader = match[1]
                cold.append((end-timedelta(milliseconds=duration), end, shader, duration))
        elif "pace32 interp " in line:
            row = numbers(line)
            interp[row["frame"]] = row
        elif "pace32 display " in line:
            displays.append(numbers(line))
        elif "pace32 tick " in line or "metal hitch:" in line:
            target = ticks if "pace32 tick " in line else hitches
            row = numbers(line)
            if row["frame"] in target:
                raise ValueError("Duplicate frame in telemetry")
            target[row["frame"]] = row
    if len(summaries) < 2:
        raise ValueError("Need two or more complete frame summaries")
    # GPU completion and the CPU tick may arrive in either order.
    for frame, row in interp.items():
        if frame in ticks:
            ticks[frame].update(interp_gpu_ms=row["gpu_ns"]/1e6, projected=row["projected"])
    return summaries, cold, displays, ticks, hitches, verified, translated


def detail(start, end, ticks, hitches, displays):
    records = []
    for frame in sorted(frame for frame in ticks if start < frame <= end):
        current = ticks[frame]
        previous = ticks.get(frame-1)
        record = dict(current)
        if previous:
            duration = (current["ns"] - previous["ns"])/1e6
            if duration <= 0:
                raise ValueError("Non-increasing Metal clock")
            record["interval_ms"] = duration
        record.update(hitches.get(frame, {}))
        records.append(record)
    callbacks = [row for row in displays if start < row["frame"] <= end]
    expected = {row["frame"] for row in records if row["ok"]}
    actual = {row["frame"] for row in callbacks if not row["fg"]}
    shown = sorted(row["shown_ns"] for row in callbacks if row["shown_ns"] > 0)
    metrics = {}
    for key in ("interp_gpu_ms", "interval_ms", "submit_ms", "guard_wait_ms", "upload_ms", "pso_us", "pso_max_us",
                "cb_us", "cb_max_us", "rc_us", "rc_max_us", "fg_us", "real_us", "free_us",
                "free_n", "peak", "pending", "pipes"):
        metrics[key] = distribution(row[key] for row in records if key in row)
    metrics["display_ms"] = distribution((later-earlier)/1e6 for earlier, later in zip(shown, shown[1:]))
    # Use only complete consecutive pairs. A missing timestamp must never
    # join the rendered frame to an unrelated generated frame.
    times = {(row["frame"], row["fg"]): row["shown_ns"] for row in callbacks if row["shown_ns"]}
    pairs = []
    for (frame, fg), first in times.items():
        if not fg:
            continue
        second = times.get((frame, 0), 0)
        third = times.get((frame+1, 1), 0)
        if first < second < third:
            pairs.append(((second-first)/1e6, (third-second)/1e6))
    metrics["generated_to_real_ms"] = distribution(a for a, b in pairs)
    metrics["real_to_generated_ms"] = distribution(b for a, b in pairs)
    metrics["pair_imbalance_ms"] = distribution(abs(a-b) for a, b in pairs)
    timed = [row for row in records if "interval_ms" in row]
    return dict(projected=sum(row.get("projected", 0) for row in records),
                ticks=len(records), failed_drawables=sum(not row["ok"] for row in records),
                intervals_over_50ms=sum(row["interval_ms"] > 50 for row in timed) if timed else None,
                intervals_over_100ms=sum(row["interval_ms"] > 100 for row in timed) if timed else None,
                missing_real_callbacks=len(expected-actual), orphan_real_callbacks=len(actual-expected),
                shown=len(shown), generated_shown=sum(row["fg"] for row in callbacks if row["shown_ns"]),
                zero_timestamps=len(callbacks)-len(shown), metrics=metrics,
                longest=sorted(timed, key=lambda row: row["interval_ms"], reverse=True)[:10])


def analyze(data, start, end):
    summaries, cold, displays, ticks, hitches, _, _ = data
    selected = [row for row in summaries if start <= row["frame"] <= end]
    if len(selected) < 2 or selected[0]["frame"] != start or selected[-1]["frame"] != end:
        raise ValueError("Span endpoints must be increasing summary frame numbers")
    first, last = selected[0]["end"], selected[-1]["end"]
    seconds = (last-first).total_seconds()
    frames = end-start
    averages = {}
    for key in ("gpu_ms", "upload_ms", "present_ms", "copy_ms", "copy_mb"):
        if all(key in row for row in selected[1:]):
            averages[key] = sum((row["frame"]-prev["frame"])*row[key]
                                for prev, row in zip(selected, selected[1:]))/frames
    active = sorted((max(first, begin), min(last, finish)) for begin, finish, _, _ in cold
                    if begin < last and finish > first)
    union = 0
    cursor = first
    for begin, finish in active:
        union += max(0, (finish-max(cursor, begin)).total_seconds())
        cursor = max(cursor, finish)
    return dict(start=utc(first), end=utc(last), frames=frames, seconds=seconds,
                fps=frames/seconds, mean_ms=1000*seconds/frames, weighted=averages,
                worst_ms=max(row["worst_ms"] for row in selected[1:]),
                skips=sum(row["skipped"] for row in selected[1:]),
                unmap_waits=sum(row["unmap_waits"] for row in selected[1:]),
                gpu_errors=selected[-1]["gpu_errors"]-selected[0]["gpu_errors"],
                cold_starts=sum(first < begin <= last for begin, *_ in cold),
                cold_overlap_seconds=union,
                detail=detail(start, end, ticks, hitches, displays) if ticks else None)


def report(data, spans):
    summaries, cold, _, ticks, hitches, verified, translated = data
    if not spans:
        spans = [(summaries[0]["frame"], summaries[-1]["frame"])]
    return dict(summary_count=len(summaries), verified_frames=verified, ticks=len(ticks),
                hitch_lines=len(hitches), translations=translated,
                cold=[dict(start=utc(begin), end=utc(finish), shader=shader, ms=duration)
                      for begin, finish, shader, duration in cold],
                spans={f"{start}:{end}": analyze(data, start, end) for start, end in spans},
                windows=[dict(row, end=utc(row["end"])) for row in summaries])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("log", type=Path)
    parser.add_argument("--span", action="append", default=[])
    args = parser.parse_args()
    try:
        with args.log.open(errors="replace") as logfile:
            data = parse(logfile)
        spans = [tuple(map(int, item.split(":"))) for item in args.span]
        print(json.dumps(report(data, spans), indent=2))
    except (OSError, KeyError, ValueError) as error:
        parser.error(str(error))

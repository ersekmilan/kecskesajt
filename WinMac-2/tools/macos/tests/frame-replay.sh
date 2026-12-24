#!/bin/sh
set -eu
root=$(cd "$(dirname "$0")/../../.." && pwd)
tool="$root/tools/macos/frame-replay.sh"
work=$(mktemp -d "${TMPDIR:-/tmp}/winmac-frame.XXXXXX")
trap 'rm -rf "$work"' EXIT
cd "$work"
"$tool" single single.wmf1
"$tool" replay single.wmf1 2
"$tool" fixture pair.wmf1
"$tool" inspect pair.wmf1
"$tool" replay pair.wmf1 3 images
test -s images/real.png
test -s images/guard.png
if cmp -s images/real.png images/guard.png; then exit 1; fi
python3 - <<'PY'
from pathlib import Path
import plistlib

frame = plistlib.loads(Path("pair.wmf1").read_bytes())
assert len(frame["planes"]) == 5
assert frame["real"][0:4] == bytes((48, 24, 16, 255))
index = (450 * 1664 + 320) * 4
assert frame["guard"][index:index+4] == frame["real"][index:index+4]
assert frame["planes"]["middle"]["bytes"][index:index+3] == b"\x77" * 3
reference = bytearray(frame["real"])
reference[0] ^= 1
frame["real"] = bytes(reference)
Path("changed.wmf1").write_bytes(plistlib.dumps(frame, fmt=plistlib.FMT_BINARY))
frame["planes"]["motion"]["bytes"] = b""
Path("bad.wmf1").write_bytes(plistlib.dumps(frame, fmt=plistlib.FMT_BINARY))
PY
status=0
"$tool" replay changed.wmf1 1 > result || status=$?
test "$status" = 2
grep 'real .*changed_pixels=1 max_delta=1' result
if "$tool" inspect bad.wmf1; then exit 1; fi
if "$tool" fixture single.wmf1; then exit 1; fi
if "$tool" replay pair.wmf1 0; then exit 1; fi
if "$tool" replay single.wmf1 1 images; then exit 1; fi
"$tool" replay single.wmf1 1
for mode in lighting reflection motion depth-motion; do
    "$tool" "$mode" "$mode.wmf2"
    "$tool" inspect "$mode.wmf2"
    "$tool" replay "$mode.wmf2" 3 "$mode"
done
"$tool" compare lighting.wmf2 4 comparison
"$tool" profile lighting.wmf2 3 profile
WINMAC_REPLAY_WIDE_RAISE=1 "$tool" lighting wide.wmf2
"$tool" compare-raise lighting.wmf2 4 raise
"$tool" profile-raise wide.wmf2 4 raiseProfile
"$tool" replay wide.wmf2 2 wide
python3 - <<'PY'
import json
import plistlib
from pathlib import Path

def record(name):
    return plistlib.loads(Path(name + ".wmf2").read_bytes())

def report(name):
    return json.loads(Path(name, "report.json").read_text())

motion = record("motion")
depth = record("depth-motion")
assert depth["inputs"]["depth"]["source"] == 260
assert motion["inputs"]["depth"]["bytes"] == depth["inputs"]["depth"]["bytes"]
assert motion["outputs"] == depth["outputs"]
assert motion["inputs"]["motion"]["bytes"][:2] == b"\x00\x70"
assert motion["outputs"]["outMotion"]["bytes"][:2] == b"\x00\x00"
assert motion["outputs"]["outDepth"]["bytes"] == motion["inputs"]["depth"]["bytes"]
for name in ("lighting", "reflection"):
    frame = record(name)
    assert frame["inputs"]["light"]["bytes"] != frame["outputs"]["light"]["bytes"]
    assert report(name)["baseline_match"]
    assert Path(name, frame["kernel"] + "-light.bin").read_bytes() == frame["outputs"]["light"]["bytes"]
split = report("profile")
assert split["split"] and split["baseline_match"]
for stage in ("ambient_gather_fast", "ambient_raise_cached"):
    assert len(split["runs"][split["baseline"]][stage]["samples_ms"]) == 3
comparison = report("comparison")
assert set(comparison["runs"]) == {"ambient_gather_fast", "ambient_gather_simd"}
assert all(len(run["samples_ms"]) == 4 for run in comparison["runs"].values())
assert comparison["baseline_match"]
assert record("wide")["outputs"] == record("lighting")["outputs"]
assert record("wide")["dispatch"]["passes"][1]["groups"] == [52,10,1]
for folder, baseline in (("raise", "8x8"), ("raiseProfile", "16x48")):
    test = report(folder)
    assert test["baseline"] == baseline
    assert set(test["runs"]) == {"8x8", "16x48"}
    for variant, run in test["runs"].items():
        assert run["passes"][0] == record("lighting")["dispatch"]["passes"][0]
        assert run["passes"][1]["threads"] == ([8,8,1] if variant == "8x8" else [16,48,1])
        assert all(entry["changed"] == 0 for entry in run["diff"].values())
        assert len((run["ambient_raise_cached"] if test["split"] else run)["samples_ms"]) == 4
lighting = record("lighting")
for failure in ("constants", "dispatch", "length", "reference"):
    frame = record("lighting")
    if failure == "constants":
        frame["constants"] = bytes(116)
    if failure == "dispatch":
        frame["dispatch"]["passes"][0]["groups"][0] += 1
    if failure == "length":
        frame["inputs"]["cells"]["bytes"] = b""
    if failure == "reference":
        pixels = bytearray(lighting["outputs"]["light"]["bytes"])
        pixels[0] ^= 1
        frame["outputs"]["light"]["bytes"] = bytes(pixels)
    Path(failure + ".wmf2").write_bytes(plistlib.dumps(frame,fmt=plistlib.FMT_BINARY))
PY
for invalid in constants dispatch length; do
    if "$tool" inspect "$invalid.wmf2"; then exit 1; fi
done
if "$tool" compare motion.wmf2 1; then exit 1; fi
if "$tool" lighting lighting.wmf2; then exit 1; fi
status=0
"$tool" replay reference.wmf2 2 > result || status=$?
test "$status" = 2
grep 'light changed=1/386048' result
"$tool" matmul matrix.wmf2
"$tool" inspect matrix.wmf2
"$tool" compare-matmul matrix.wmf2 5 matrices
python3 - <<'PY'
import json
import plistlib
from pathlib import Path

fixture = plistlib.loads(Path("matrix.wmf2").read_bytes())
report = json.loads(Path("matrices/report.json").read_text())
assert report["synthetic"] and report["match"]
assert set(report["runs"]) == {"reference","encoded","preset24","tiled"}
for name, stats in report["runs"].items():
    assert stats["diff"]["changed"] == 0
    assert stats["diff"]["elements"] == 221184
    assert len(stats["samples_ms"]) == len(stats["cpu_samples_ms"]) == 5
    assert Path("matrices",name+".bin").read_bytes() == fixture["expected"]
original = fixture["expected"]
fixture["expected"] = bytes([original[0]^1])+original[1:]
Path("wrong.wmf2").write_bytes(plistlib.dumps(fixture,fmt=plistlib.FMT_BINARY))
fixture["constants"] = bytes(1200)
Path("unsafe-layout.wmf2").write_bytes(plistlib.dumps(fixture,fmt=plistlib.FMT_BINARY))
PY
if "$tool" inspect unsafe-layout.wmf2; then exit 1; fi
if "$tool" compare-matmul lighting.wmf2 1; then exit 1; fi
status=0
"$tool" replay wrong.wmf2 1 > result || status=$?
test "$status" = 2
grep 'changed=1/221184' result
"$tool" matmul-layout aligned.wmf2 72 264 120
if "$tool" matmul-layout bad.wmf2 64 258 64; then exit 1; fi
if "$tool" matmul-layout aligned.wmf2; then exit 1; fi
"$tool" replay aligned.wmf2 3
python3 - <<'PY'
import plistlib
import struct
from pathlib import Path

frame = plistlib.loads(Path("aligned.wmf2").read_bytes())
def save(name, **updates):
    Path(name).write_bytes(plistlib.dumps({**frame, **updates}, fmt=plistlib.FMT_BINARY))

params = frame["constants"]
assert struct.unpack("<16I", params) == (7,9,13,0,72,264,120,0,7,9,13,0,72,264,120,1)
save("bad-segment.wmf2", constants=params[:32]*2)
save("short.wmf2", right=frame["right"][:-2])
left = bytearray(len(frame["left"]))
right = bytearray(len(frame["right"]))
initial = bytearray(frame["initial"])
truth = bytearray(initial)
for row in range(72):
    struct.pack_into("<e", left, 2*(72+row*264+row), 1)
    struct.pack_into("<e", left, 2*(72+row*264+256+row%8), 2)
    for col in range(120):
        struct.pack_into("<e", right, 2*(104+row*120+col), row-col)
        struct.pack_into("<e", right, 2*(104+(256+row%8)*120+col), row%8+col)
        offset = 2*(56+row*120+col)
        struct.pack_into("<e", initial, offset, 3)
        struct.pack_into("<e", truth, offset, 3+row-col+2*(row%8+col))
save("exact.wmf2", left=bytes(left), right=bytes(right), initial=bytes(initial), expected=bytes(truth))
PY
if "$tool" inspect bad-segment.wmf2; then exit 1; fi
if "$tool" inspect short.wmf2; then exit 1; fi
"$tool" compare-matmul exact.wmf2 3 exact
status=0
"$tool" compare-matmul aligned.wmf2 3 aligned || status=$?
python3 - "$status" <<'PY'
import json
import sys
from pathlib import Path

for name in ("exact", "aligned"):
    report = json.loads(Path(name, "report.json").read_text())
    assert report["segments"] == 2 and report["synthetic"]
    assert set(report["runs"]) == {"reference", "half4", "simd"}
    for mode, stats in report["runs"].items():
        diff = stats["diff"]
        assert diff["guards_intact"] and not diff["nonfinite"]
        assert diff["elements"] == 72*120 and len(stats["samples_ms"]) == 3
        if name == "exact" or mode == "reference":
            assert diff["changed"] == 0
    assert report["match"] == all(not stats["diff"]["changed"] for stats in report["runs"].values())
assert int(sys.argv[1]) == (0 if report["match"] else 2)
PY
if "$tool" compare-dxil aligned.wmf2 exact.wmf2 1; then exit 1; fi
if [ -n "${WINMAC_TEST_MATMUL_CACHE:-}" ]; then
    "$tool" compare-dxil "$WINMAC_TEST_MATMUL_CACHE" exact.wmf2 3 converted
    "$tool" matmul-wide matrix-wide.wmf2 128 768 128
    status=0
    "$tool" compare-dxil "$WINMAC_TEST_MATMUL_CACHE" matrix-wide.wmf2 3 matrix-wide || status=$?
    python3 - "$status" <<'PY'
import json
import plistlib
import sys
from pathlib import Path

for name, fixture in [("converted","exact"), ("matrix-wide","matrix-wide")]:
    directory = Path(name)
    report = json.loads((directory/"report.json").read_text())
    assert report["dxil_fnv"] == "e78e489732c0cf68"
    assert report["wide"] == (name == "matrix-wide")
    assert set(report["runs"]) == {"dxil","half4","reference"}
    baseline = (directory/"dxil.bin").read_bytes()
    assert baseline == plistlib.loads(Path(fixture+".wmf2").read_bytes())["expected"]
    for mode, stats in report["runs"].items():
        assert stats["stable"] and len(stats["samples_ms"]) == 3
        assert stats["diff"]["guards_intact"] and not stats["diff"]["nonfinite"]
        if mode == "dxil":
            continue
        candidate = (directory/(mode+".bin")).read_bytes()
        changes = sum(candidate[pos:pos+2] != baseline[pos:pos+2] for pos in range(0,len(baseline),2))
        assert changes == stats["vs_dxil"]["changed"]
        if mode == "reference" or name == "converted":
            assert changes == 0
assert int(sys.argv[1]) == (0 if report["match"] else 2)
PY
    "$tool" matmul-wide native.wmf2 64 1536 128
    "$tool" compare-mixed "$WINMAC_TEST_MATMUL_CACHE" native.wmf2 3 native
    WINMAC_REPLAY_TEST_STRIDE=1 "$tool" compare-mixed "$WINMAC_TEST_MATMUL_CACHE" native.wmf2 3 stride
    "$tool" compare-mixed "$WINMAC_TEST_MATMUL_CACHE" exact.wmf2 3 grid
    python3 - <<'PY'
import json
from pathlib import Path

for name, hits, fallback in [("native",18,0), ("stride",0,18), ("grid",0,6)]:
    folder = Path(name)
    report = json.loads((folder/"report.json").read_text())
    stats = report["runs"]["preset25"]
    assert report["match"] and stats["stable"] and stats["diff"]["guards_intact"]
    assert stats["native_dispatches"] == hits and stats["fallback_dispatches"] == fallback
    assert (folder/"preset25.bin").read_bytes() == (folder/"dxil.bin").read_bytes()
PY
fi
"$tool" shadow blur.wmf2 4
"$tool" inspect blur.wmf2
if "$tool" shadow blur.wmf2 3; then exit 1; fi
if "$tool" shadow invalid-radius.wmf2 nan; then exit 1; fi
if "$tool" shadow invalid-size.wmf2 4 300; then exit 1; fi
if "$tool" replay blur.wmf2 1; then exit 1; fi
if [ -n "${WINMAC_TEST_SHADOW_CACHE:-}" ]; then
    horizontal=$(find "$WINMAC_TEST_SHADOW_CACHE/f0" -name '79bd82084a62*' -type f -print -quit)
    vertical=$(find "$WINMAC_TEST_SHADOW_CACHE/d3" -name '60034eea1ab4*' -type f -print -quit)
    if "$tool" compare-shadow "$vertical" horizontal blur.wmf2 1; then exit 1; fi
    "$tool" shadow fractional.wmf2 2.5
    "$tool" shadow fallback.wmf2 3.25
    "$tool" compare-shadow "$horizontal" horizontal blur.wmf2 3 along
    "$tool" compare-shadow "$vertical" vertical blur.wmf2 3 across
    "$tool" compare-shadow "$horizontal" horizontal fractional.wmf2 3 fractional
    "$tool" compare-shadow "$vertical" vertical fallback.wmf2 3 restored
    "$tool" shadow source512.wmf2 4 512
    "$tool" inspect source512.wmf2 | grep -q '512x512'
    "$tool" compare-shadow "$vertical" vertical source512.wmf2 3 source512 | grep -q 'native=3 fallback=0 changed=0/'
    python3 - <<'PY'
import json
import struct
from pathlib import Path

for name in ("along", "across", "fractional", "restored"):
    folder = Path(name)
    report = json.loads((folder/"report.json").read_text())
    assert report["match"] and report["synthetic"]
    assert report["native"] == (0 if name == "restored" else 3)
    assert report["native"] + report["fallback"] == 3
    assert report["diff"]["elements"] == 65536
    pixels = (folder/"paired.bin").read_bytes()
    assert pixels == (folder/"dxil.bin").read_bytes()
    assert len(pixels) == 256*256*8
    if name in ("along", "across"):
        edge = struct.unpack_from("<4e",pixels,(175*256+92)*8)
        assert edge[1] == (0.375 if name=="along" else 0.0)
        assert edge[2] == (4.0 if name=="along" else 1.5126953125)
        assert edge[3] == 0.0
PY
fi
"$tool" masks center.wmf2 center
"$tool" masks edge.wmf2 edge
"$tool" masks empty-mask.wmf2 empty
"$tool" masks all-mask.wmf2 full
"$tool" inspect center.wmf2
if "$tool" masks center.wmf2 corner; then exit 1; fi
if "$tool" masks invalid.wmf2 invalid; then exit 1; fi
if "$tool" replay center.wmf2 1; then exit 1; fi
python3 - <<'PY'
import plistlib
from pathlib import Path

record = plistlib.loads(Path("center.wmf2").read_bytes())
record["flags"] = record["flags"][:-4]
Path("short-mask.wmf2").write_bytes(plistlib.dumps(record,fmt=plistlib.FMT_BINARY))
PY
if "$tool" inspect short-mask.wmf2; then exit 1; fi
if [ -n "${WINMAC_TEST_MASK_CACHE:-}" ]; then
    hair=$(find "$WINMAC_TEST_MASK_CACHE/97" -name 'cc8861c77b19*' -type f -print -quit)
    nohair=$(find "$WINMAC_TEST_MASK_CACHE/26" -name 'e7d5e671c11e*' -type f -print -quit)
    if "$tool" compare-masks "$hair" nohair center.wmf2 1; then exit 1; fi
    "$tool" compare-masks "$hair" hair center.wmf2 70 mask-center
    "$tool" compare-masks "$hair" hair edge.wmf2 70 mask-edge
    "$tool" compare-masks "$hair" hair empty-mask.wmf2 4 mask-empty
    "$tool" compare-masks "$nohair" nohair all-mask.wmf2 4 mask-full
    "$tool" compare-masks "$nohair" nohair center.wmf2 70 mask-inverse
    if "$tool" compare-exchange "$nohair" center.wmf2 1; then exit 1; fi
    "$tool" compare-exchange "$hair" center.wmf2 4 exchange-center
    "$tool" compare-exchange "$hair" all-mask.wmf2 4 exchange-full
    if "$tool" compare-ballot "$nohair" center.wmf2 1; then exit 1; fi
    "$tool" compare-ballot "$hair" all-mask.wmf2 4 ballot-full
    python3 - <<'PY'
import json
from pathlib import Path

for name, grid, active, count in [
    ("center", [64,40], 528, 70), ("edge", [104,58], 4, 70),
    ("empty", [0,1], 0, 4), ("full", [0,1], 0, 4), ("inverse", [104,58], 5504, 70),
]:
    report = json.loads(Path("mask-"+name,"report.json").read_text())
    assert report["bounds_match"] and not report["coverage_changed"]
    assert report["active_groups"] == active and report["expected_grid"] == grid
    assert all(len(run["samples_ms"]) == count for run in report["runs"].values())
    if grid == [104,58]:
        assert 0 < report["probes"] < 10
    else:
        assert report["probes"] == count
for pattern, writes in [("center",30720), ("full",350976)]:
    report = json.loads(Path("exchange-"+pattern,"report.json").read_text())
    assert report["match"] and report["expected_writes"] == writes
    assert set(report["runs"]) == {"original","uniform","bounded27","bounded28"}
    assert all(len(stats["samples_ms"]) == 4 for stats in report["runs"].values())
    assert set(report["probe"]) == {"probe","uniform-probe","bounded-probe"}
    assert all(not diff["vs_cpu"] and not diff["vs_original"] for diff in report["probe"].values())
report = json.loads(Path("ballot-full/report.json").read_text())
assert report["match"] and report["threads"] == 386048
assert set(report["runs"]) == {"uniform","ballot","votes-before","votes-after"}
assert all(len(stats["samples_ms"]) == 4 for stats in report["runs"].values())
assert set(report["probe"]) == {"votes-before","votes-after"}
assert all(not diff["vs_cpu"] and not diff["vs_peer"] for diff in report["probe"].values())
PY
fi
echo 'Frame replay checks passed'

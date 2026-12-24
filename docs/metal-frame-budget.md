# Measuring the 30 fps frame budget

Applies to Apple family 10, measured on M5 Pro with 24 GB only. Other
family 10 chips and families 7–9 are untested. Off by default everywhere.

## What changes

`WINMAC_FRAME_BUDGET=observe` adds present interval percentiles, counts of
frames over 40 ms and temporal dispatch counts to the five-second Metal
reports. Times are for rendered frames. A generated frame does not count
as another rendered frame.

`WINMAC_FRAME_BUDGET=adaptive` also enables an experimental two-size
controller on the supported build with balanced scaling at 1920×1080.
It starts at 1120×624. Two consecutive reports over 33.33 ms of GPU time
per frame and below 29.9 rendered fps request 960×544. Returning to
1120×624 requires six reports below 23 ms at 29.9 fps or better. This
margin allows for the larger pixel count. Mixed sizes, missing temporal
dispatches and loading screens interrupt the count. Both sizes retain
the output size, ray settings and selected temporal upscaler.

The title records its viewport in the command list at title+0x33431.
The frequent calls to the scale function at title+0x28ef680 also supply
shader constants. Changing those alone leaves the scene targets and
temporal input at the old size. The hook asks the settings manager to
schedule a resize and changes the scale only when the target allocator
passes the global dimension pair. The request method and both address
loads must match the supported build. The existing viewport commands,
scissors and compute dispatches stay under the title's control.

## Reproduce

Use the same save, stationary camera, lighting and warm shader cache.
Set EXE to the local executable outside the checkout. With the FSR 4
bridge installed, run the same series with FG set to 0 or 1. Keep FG
constant within a series.

```sh
tools/macos/winmac.sh --version
FG=1
for trial in a1 b1 b2 a2
do
    case "$trial" in a*) mode=observe ;; b*) mode=adaptive ;; esac
    tools/macos/bench-native.sh "$EXE" "budget-$FG-$trial" 130 \
        WINMAC_LOG=info RAYS=1 WINMAC_FSR4=1 WINMAC_METALFX_FG="$FG" \
        WINMAC_PREWARM=0 WINMAC_FRAME_BUDGET="$mode"
    sleep 25
done
python3 tools/macos/score-window.py 60 130 bench-logs/budget-"$FG"-[ab][12].log
python3 tools/macos/score-window.py 90 130 bench-logs/budget-"$FG"-[ab][12].log
```

Include the resize in the first comparison. Check the second window
for steady state, inspect the worst frame separately and reject runs
with GPU errors, shader compilation or different scenes. The `balanced` and
`half` fields count 1080p temporal dispatches at 1120×624 and 960×544
respectively. Compare those counts with the number of rendered frames.

## In-game results on M5 Pro

Hardware rays, FSR 4, frame generation on and a 30 rendered fps cap.
The first two timing columns cover whole reports within seconds 60–130,
including any switch. The remaining columns use seconds 90–130, about
30 seconds of whole reports. Slow frames are intervals over 40 ms.
The p95 is the median of the five-second p95 readings.

| Run in launch order | Rendered fps incl. switch | Worst ms | Steady fps | GPU ms/frame | p95 ms | Slow frames |
|---|---:|---:|---:|---:|---:|---:|
| Fixed 1 | 27.21 | 98 | 27.70 | 35.87 | 41.73 | 277 |
| Adaptive 1 | 27.63 | 985 | 27.40 | 36.24 | 41.67 | 315 |
| Adaptive 2 | 28.51 | 904 | 28.81 | 34.30 | 41.61 | 134 |
| Fixed 2 | 27.35 | 93 | 27.33 | 36.02 | 45.38 | 303 |
| Adaptive 3 | 29.53 | 904 | 30.00 | 31.50 | 34.91 | 0 |

All five runs reported zero GPU errors. Exclude the wider Fixed 1 window
and both Adaptive 1 windows from comparisons because shaders compiled.
Adaptive 3 started lighter at 33.54 ms/frame just before the switch.
Scene bounds and instance counts varied. Fixed 1 and Adaptive 2 had
similar steady scene bounds and instance counts, but even there p95
barely moved. This is evidence of potential GPU savings under sustained
load. It does not establish a consistent gain in driving or on smaller
Macs. All adaptive runs downshifted once. The reverse direction was
checked with a forced resize and the recovery logic with a unit test.

## Cost of a size change

A size change is one long frame: the title gives every render target
back and lays all of them out again. Measured on M5 Pro only, with
`WINMAC_FRAME_BUDGET_TOGGLE=300` (a forced change every 300 temporal
dispatches), hardware rays, FSR 4, frame generation off, 1920×1080:

| Launch, in order | Long frames at the changes, ms | GPU errors |
|---|---|---:|
| Before 1 | 823, 760, 818, 790, 809, 539, 801 | 0 |
| After 1 | 298, 228, 284, 241, 298, 246 | 0 |
| Before 2 | 813, 770, 812, 801, 877, 789 | 0 |
| After 2 | 321, 243, 286, 252, 299, 253 | 0 |

"Before" sets `WINMAC_FRAME_BUDGET_OVERLAPS=0 WINMAC_METAL_UNMAP_BATCH=0`.
Metal calls take under 100 ms of a change either way. The time went to
two things, both now on by default in adaptive mode:

- The title compares the page lists of every pair of its 645 target
  entries to find the ones that share memory: about 320 ms. An index of
  the pages gives the same answers; the layout call now takes about
  100 ms. `WINMAC_FRAME_BUDGET_OVERLAPS=0` keeps the title's loop. The
  patch is placed only where the loop's 231 bytes are the supported
  build's.
- The old targets' memory came back one 64 KiB view at a time, about
  1,030 releases: about 340 ms. `WINMAC_METAL_UNMAP_BATCH` joins them
  and is on with adaptive mode unless set to 0.

About 70 ms of what is left is the title waiting for two frames of GPU
work, 100 ms its layout call, and the rest smaller steps. A change is
still a visible stutter of 7 to 9 frames. Keeping the targets at their
largest size and changing only the drawn region was tried first in
many forms (viewports, dispatch sizes, shader constants, texture views,
the title's own size fields) and every form left wrong pixels, because
passes that sample with normalized coordinates read the padding.

`WINMAC_METALFX_PREWARM=0` also disables preparing the other MetalFX
scaler in the background. One additional scaler may be resident.

## Frame generation at half size

The projected interpolation path used on M5 Pro previously rejected
960×544. Adaptive mode admits this grid and recreates the motion history
when the dimensions change. Run `sh tools/metal/fg-projection/run.sh --time`
to validate the four grids and time generated inputs. At 960×544 the
two cases took 0.21 and 0.40 ms with projection, compared with 1.84 and
1.85 ms for the MetalFX fallback. Projection won all 48 pairs in each
case. These timings cover interpolation alone.

## Ray-tracing trials

On the same M5 Pro, static bottom-level structures with the fast-intersection
hint took 33.30 and 32.78 ms of total GPU time per frame in two warm runs.
The two surrounding controls took 32.70 and 32.54 ms. These were the
78–108 second windows with hardware rays, frame generation off, FSR 4
and fixed balanced targets. Instance counts varied slightly. All four
runs reported zero GPU errors. There was no repeatable saving.

A separate top-level build microbenchmark compared direct and indirect
instance counts over 40 pairs at each of 1, 920, 2250 and 3500 instances.
The median differences were below one microsecond and changed sign.
Neither experiment changes the ray-tracing path.

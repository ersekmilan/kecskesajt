# Tuning guide

How to set WinMac up for your Mac before the first start, and what to change while you play. Every setting has a working default; this page says what each one trades.

For general settings, the higher source wins. [DualSense launch defaults](#dualsense-launch-defaults) have separate live overrides.

1. **Environment variables** you put in front of a launcher (`WINMAC_*`, `RAYS`). They win over everything.
2. **The F10 menu** and its file, **`settings.ini`**, beside your saves.
3. **The launcher's defaults** (`tools/macos/play-main-mac.sh`, `tools/macos/rays.sh`, `tools/macos/repro-native.sh`).

```bash
# A variable before the launcher applies to that run only:
WINMAC_METAL_PRESENT_FILTER=linear tools/macos/repro-native.sh "/path/to/<title executable>.exe"
```

---

## 1. Pick a launcher

| Launcher | Use it for |
|---|---|
| `tools/macos/repro-native.sh <exe>` | **Recommended.** Native Metal backend, Series S profile, the title's own output size (the stand-in lighting unless `RAYS` says otherwise, see section 3) |
| `WINMAC_GAME_EXE=<exe> tools/macos/play-logged.sh <name>` | The same, with the session's log kept in `bench-logs/<name>.log` (frames over 100 ms are noted) |
| `tools/macos/play-main-mac.sh <exe>` | Apple's D3DMetal path. No Metal ray tracing |

`WINMAC_CONSOLE=series-x` plays the Series X profile (more memory and GPU load; Series S is the measured one).
In the launcher’s **Advanced** tab, search for `WINMAC_SKIP_CPU_CHECK`, enable it and enter `1` only if your environment can execute AVX2 instructions despite failing the startup check. This skips the check alone. Without AVX2 support or emulation, the game can still crash with an illegal instruction. Leave it disabled by default.


The launchers press Enter on the first screens (20, 30 and 40 s in) so a start reaches the menu by itself. `WINMAC_KEYS=` (empty) turns that off.

Intro movies: `WINMAC_SKIP_MOVIES=all` tells the game its Bink movies are not there, so it goes on without them. A list of file names picks some (`WINMAC_SKIP_MOVIES=intro*.bk2,logo.bk2`; `*` is any run of letters, case is ignored). Each movie the game opens is logged once with its name (`a Bink movie opened`), so a `play-logged.sh` log shows which to list. Off by default: a game may wait for a movie it cannot open. If a start hangs at a black screen with it on, unset it.

---

## 2. The F10 settings menu

Press **F10** (fn+F10 on a Mac keyboard), or a pad's **View and Menu buttons together**. Arrows or the d-pad move, Enter or A changes a value, Esc or B goes back, Tab or the shoulders change the page. While the menu is open the game gets no input.

Each change takes effect at once and is written at once to `settings.ini`. `default` leaves what the launcher sets. The menu holds WinMac's own options only; the title's own settings stay the title's.

### Picture page

| Option | Values | Notes |
|---|---|---|
| Upscaler (MetalFX) | temporal, spatial, bilinear | What stands in for the title's FidelityFX upscaler; temporal is the sharpest |
| Frame generation | off, on | MetalFX frame interpolation, macOS 26 or newer. Doubles the frames shown; fast pans show streaks at the edges |
| FG motion clean-up | off, on | Mended motion vectors for frame generation: less flicker behind fast-moving things |
| Window scaling | nearest, linear, metalfx | How the picture is scaled to the window |
| Frame-rate counter | off, on | The counter at the top: fps, frame time, CPU, memory, Metal pipeline progress, `FG` when frame generation runs |

What frame generation costs: on a 24 GB M5 Pro standing in the city (1920x1080 output, a 3008x1632 window,
one 100 s run each), frame generation took about 2.4 ms of GPU time for each real frame (32.7 ms with it off,
35.0 to 35.1 ms with it on), and with the GPU already busy the whole time the real frame rate went from 29.8 to
27.9 to 28.0 while the window showed twice that. The motion clean-up and the guard were not measurable in it:
35.0 ms with both off, 35.1 ms with both on. The time is MetalFX's interpolation and the second picture drawn
to the window. When frame generation is on and makes no frame, the log says why once, in a line starting
`winmac_metal: frame generation makes no frame:`.

### Controls page

| Option | Values | Notes |
|---|---|---|
| Mouse look speed | 0.5x to 3x | Camera speed for the mouse and trackpad |

### DualSense page

See [USB and Bluetooth support](dualsense.md) before enabling wired playback or the speaker trial.

This page appears with a connected native DualSense and feedback enabled. Xbox and other Wine controllers
keep their existing controls. Press **F10** or click the touchpad and Options together. Use **L1/R1** to
change pages, **Cross** to edit, the D-pad to choose, and **Cross** again to apply. **Circle** cancels
an edit. Disconnecting the pad hides the page and cancels any unfinished change.
After closing the panel with a native DualSense, release any held button, stick or trigger
before using that control again. Other controls work immediately. Wine input retains the
usual wait for all keys and pads to return to rest. Sticks and triggers within 25% of
neutral count as released.
The menu drops queued button taps, trigger peaks and steering left over from before it opened.
The first gameplay poll also discards the menu's buffered neutral input.

| Option | Choices | What changes |
|---|---|---|
| Grip vibration | off, 1 through 10 | Overall grip strength. 10 keeps the original level. |
| Soft vibration boost | off, light, medium, high | Raises quiet effects while keeping silence and full impacts unchanged. |
| Short grip pulses | off, on | Keeps brief vibrations that finish between polls. |
| Grip routing | combined, split | Split sends low tones to the left and high tones to the right when the pad supports both. |
| Trigger vibration | off, 1 through 10 | Vibration on L2 and R2 independently of the grips. |
| Vehicle resistance | off, 10% through 40% in steps of 5% | Strength of active vehicle stops at about 70% travel. The [vehicle observers](macos.md#optional-vehicle-resistance-on-r2) must be enabled at launch. |
| Adaptive resistance | off, 1 through 10 | Strength of game resistance effects outside vehicles. Defaults to 5 with the effects observer enabled. |
| Light bar | system, game, custom, off, blue, red, amber, white | Game follows the title. System restores the previous color. Custom uses the launch RGB value. |
| USB haptics | off, trace, USB | Trace measures the stereo haptics mix without playback. USB sends it to a compatible wired controller. Requires the audio observer. |
| USB strength | off, 1 through 10 | Linear gain for USB haptics. Defaults to 10. Off closes the shared USB output. |
| Controller speaker | off, on | Copy supported controller sounds to the wired speaker. Off mutes both the title and scanner copies. |
| Police scanner | off, Dispatch, Environmental radio, Automatic | Dispatch follows the game's scanner audio by default. Off mutes only the scanner. Environmental radio plays nearby chatter instead. Automatic adds nearby chatter when dispatch is quiet. |
| Test speaker | Cross or Enter | Play two notes on a ready wired speaker at the selected volume. Works with Police scanner off. Requires Controller speaker on and USB playback. |
| Speaker volume | off, 1 through 10 | Software gain for the speaker copy and test notes. Start at 3. Quiet radio gets a gentle boost. Peaks are limited to 50% of full scale. |
| Touchpad | click, map, swipes, both | One-finger map drag, two-finger map zoom and optional gameplay D-pad swipes. Physical click always sends View. |

Each choice is saved under `[dualsense]`. Select `default` to restore the value shown in parentheses.
The optional [controller observers](macos.md#experimental-controller-observers) are set up at launch.
With them installed, changes apply in play, including switching USB haptics between trace and playback.
The two routing and pulse defaults come from `WINMAC_DUALSENSE_SPLIT` and `WINMAC_DUALSENSE_PULSES`.
Grip and trigger vibration default to 10, boost to off and vehicle resistance to 20%.
Turning resistance off lets trigger vibration through even during an active vehicle effect.

Highlight **USB haptics** or **USB strength** to see the current output status below the list.
A muted or unreadable controller output falls back to ordinary grip vibration.
The output level is checked again during playback. An open output can still be silent.
“Sending” means that Core Audio received nonzero samples for the actuator channels.
It cannot tell you whether the motors moved.

With automatic prompts, scripted startup keys do not switch the active device.
The PC layout uses its actual button bindings. With mouse input disabled the camera
directions show I/J/K/L and the stick click shows Z. Unbound triggers keep their pad icons.

---

## 3. Ray-traced lighting (`RAYS`)

On the native Metal backend the title's own lighting can be ray traced: lamps light their own pools, shade is shade, and headlamps throw light where they point. `RAYS` in front of the launcher picks how:

| Setting | Lighting | Needs |
|---|---|---|
| nothing | The stand-ins: the translated shaders with an even fill light in place of the rays, flatter at night | nothing |
| **`RAYS=compute`** | The title's own ray programs, unchanged: its structure builder runs on the Mac and its ray passes walk the structures as translated compute (`tools/macos/rays-compute.sh`). No Metal ray queries | Takes the eight compute helpers of a folder given with `WINMAC_SHADERS_DIR`, where it has them. Set `WINMAC_COMPUTE_PACK=0` to leave them out |
| **`RAYS=1`** | Metal hardware ray tracing: the title's own ray programs, translated as Metal ray queries (`WINMAC_RAY_QUERIES=1`). No shader files are needed | Native Metal backend. Also selected automatically with `WINMAC_SHADERS_DIR` or `WINMAC_SHADER_REPLACE_DIR` |
| **`WINMAC_SHADERS_DIR=<folder>`** | A folder of [replacement shaders](../shaders/replace/README.md) of your own (`<hash>.<stage>.hlsl`, with `.views` beside a tracing one; an `rt/` folder inside is read too). The build compiles it and `RAYS=1` takes every tracing replacement in it; a program with one runs it in place of its translation | Build again after changing it (`tools/macos/winmac.sh --version`). `RAYS=hybrid` needs one. `RAYS_PLUS=1` takes every replacement in it |
| **`WINMAC_RAY_QUERIES`** | `1` (set by `RAYS=1`): a ray program whose every walk of a ray-tracing structure the translator explains is a Metal ray query. A list of 16-digit program hashes: those programs only. `0`: off, tracing is left to replacements | A program `WINMAC_SHADER_REPLACE` names keeps its replacement. The log says `ray queries:` once per program, with the reason where one is not translated |
| **`RAYS=0`** | The stand-ins even with local tracing replacements installed | |
| `RAYS_PLUS=1` | With hardware ray tracing: takes all replacements in the folder `WINMAC_SHADERS_DIR` names and its `rt/` | as above |

```bash
RAYS=compute tools/macos/repro-native.sh "/path/to/<title executable>.exe"
RAYS=compute WINMAC_GAME_EXE="/path/to/<title executable>.exe" tools/macos/play-logged.sh compute1
```

**`RAYS=compute`** sets `WINMAC_BVH_BUILDER=1` (the builder's own programs run), `WINMAC_STRUCTURE_VIEWS=1` (a structure's view gives the ray programs its address; without it every ray misses), `WINMAC_BVH_BRANCH=3` (branch by node kind and box layout with compact parallel ray tests), `WINMAC_RAY_SKIP=0`, and `WINMAC_AMBIENT` and `WINMAC_ALPHA_LIGHT` empty (the stand-ins off). The launcher warns if `WINMAC_METAL_RT` is also set. The title keeps its own quality settings and output size, and the F10 menu is there as in the other modes. The first starts translate every shader again (its switches are part of the translation): about 4,900 programs over two starts of 2.5 minutes here. Measured on a 24 GB M5 Pro (night, standing, 1280x720 rendered for 1920x1080, frame generation off, three runs each): 18.5 fps (lowest 5 s window 16.2) with the GPU at 53 ms a frame, where the stand-ins give 22.7 fps (lowest 21.0) at 42 ms. The README's "Which to choose" says which mode suits what.

Mode 3 reuses direction signs across four child boxes and simplifies parallel ray tests. Use `WINMAC_BVH_BRANCH=2` for the previous implementation. Experimental `WINMAC_BVH_BRANCH=4` builds on mode 3. When a 32-bit box node straddles two 64 KiB pages, it fetches the remaining 48 bytes only through the second page's view. Each mode warms a separate shader cache.

To compare the compute pack, build with `tools/macos/winmac.sh --version` and run the same save with `RAYS=compute` and `WINMAC_COMPUTE_PACK=0` or `1`. Keep the BVH mode fixed. The pack changes auxiliary passes, leaving ray traversal in compute. The log reports `shader replaced hash=` for each active replacement. A custom `WINMAC_SHADER_REPLACE` list overrides the pack.

On native Metal, `WINMAC_METAL_F16_RNE=1` opts into [native half conversion](metal/FP16.md) when the shader requests nearest-even rounding. The switch defaults off. It uses a separate shader cache, so let translation finish before comparing frame rates.

On native Metal, `WINMAC_METALFX_TEMPORAL_CLAMP=1` (off unless set, #364) clamps negative and non-finite colour to zero before temporal upscaling: MetalFX temporal, and FSR 4 on either command queue. It targets green and magenta speckles on edges and lights in dark scenes, mostly near water (#356). One compute pass a frame at render size, on half-float colour only. Reported to help on Apple family 10 (M5 Air, M5 Pro, M5 Max) with MetalFX temporal; with FSR 4 it runs without errors on an M5 Pro but the effect on the speckles is not confirmed yet. Other families are not measured.

On native Metal, `WINMAC_METALFX_EXPOSURE=0.03` (1 unless set, 0.01 to 100) steadies far bright signs at night that pulse behind moving leaves. The title asks the scaler to find the exposure itself; WinMac holds it at a constant instead, because the scaler's own turns the whole picture black at one infinite pixel. The scaler weighs bright against dark by that constant. In a synthetic picture (a sign of brightness 50 behind swaying leaves) 1 keeps 8 % of the sign's light, which swings by 7 % between frames, and 0.03 keeps 65 % and swings by 2 %; small lamps are no worse, and very bright edges get harder. No cost. Applies to every Apple family with MetalFX temporal; played on Apple family 10 (M5 Pro) only.

On native Metal, `WINMAC_METAL_LIGHTING_OPT=1` (default) enables compiler cleanup for two classified lighting gather shaders. Each gets a separate cache entry on first use. Set `WINMAC_METAL_LIGHTING_OPT=0` to restore the original translations. Ray counts, shadow resolution and MetalFX settings stay the same.

Set `WINMAC_METAL_REFLECTION_OPT=1` to test the same compiler cleanup on 16 reflection material shaders. Each selected shader compiles once into a separate cache entry. This switch is independent of `WINMAC_METAL_LIGHTING_OPT`. Set `WINMAC_METAL_REFLECTION_OPT=0` (default) to use the original translations.

On native Metal, a pipeline the title made for one colour format that draws into an attachment of another (the phone camera's copy shader is made for R10G10B10A2 and draws into an R11G11B10 target) is made again for the attachment's format, once for each set of formats; without it the camera picture is covered in saturated per-pixel colour noise. `WINMAC_METAL_RT_VARIANTS=0` keeps the title's pipeline, for comparing or troubleshooting.

Hardware rays use `WINMAC_METAL_RT_OVERLAP=1` by default. Metal can run consecutive geometry preparation jobs together when they use the same pipeline and write disjoint ranges in the same private buffer. Set `WINMAC_METAL_RT_OVERLAP=0` to restore a barrier between jobs when comparing performance or troubleshooting rendering issues.

To profile the ray passes, set `WINMAC_METAL_GPU_TIMES=2 WINMAC_METAL_GPU_TIMES_ROWS=600 WINMAC_PROGRAM_NAMES=1` for both logged launches. Use a warm cache and the same view. Pick a program that runs once per rendered frame from the output of `tools/macos/score-compute.py --details` and pass its exact name as the marker.

```bash
tools/macos/score-compute.py --details --frame-marker "<program name>" bench-logs/branch2.log bench-logs/branch3.log
```

The first column estimates GPU milliseconds per rendered frame, counting all dispatches of each program. The marker must appear in every report in a single row with no mixed encoders. Check the dispatch counts against the frame summaries. A report boundary can fall partway through a frame.

**Default resolution** is the title's own unless `WINMAC_OUTPUT` sets it (below): 1920x1080 output in the Series S profile, 1120×624 internal rendering at Balanced (58%) on the supported build, scaled up by MetalFX temporal on native Metal. A smaller size set in the title's own saved settings leaves the output at 1920x1080.

### Compute ray measurements on the M5 Pro

The following runs used a 24 GB M5 Pro, the same nighttime save, 1280×720 rendering, 1920×1080 output and frame generation off. Eight compute helper replacements, since removed from the repository, were active throughout. `tools/macos/score-window.py 76 105` selected about 25 seconds of gameplay per log. The camera angle matched, traffic varied and all four runs reported zero GPU errors.

| Run | Rendered FPS | GPU ms/frame |
|---|---:|---:|
| Mode 3, earlier run | 19.15 | 51.38 |
| Mode 4 | 19.05 | 51.62 |
| Mode 3, repeat | 18.69 | 52.68 |
| Mode 3 with an additional volumetric lighting shader | 19.29 | 50.96 |

Mode 4 fell within the observed range for mode 3. The default stays at 3. The last run used a local build of a 16-stride volumetric lighting shader (`6697dff15287e544.compute.hlsl`). Its pass took 0.183 ms per frame versus 0.209 ms in the mode 3 repeat, measured over the last five GPU reports. Other passes varied by more than this difference. The extra shader remains outside the pack pending broader visual and performance tests.

### Balanced rendering

```bash
RAYS=1 WINMAC_UPSCALER_MODE=balanced tools/macos/repro-native.sh "/path/to/<title executable>.exe"
```

At 1920×1080 output this asks the game for 1120×624 internal rendering instead of 1280×720, about 24% fewer pixels. The window, UI output resolution and lighting selection stay the same. Fine details may look softer. Balanced (58%) is the default for all lighting modes. Choose **Graphics → Render quality → Quality** or set `WINMAC_UPSCALER_MODE=quality` for the game’s original render dimensions.

This startup option uses the FidelityFX render-size function on the supported executable. It checks the executable hash and function entry before installing the hook. Other builds keep their own dimensions. The balanced size is 58% per side rounded to 16 pixels, capped at the game's own size. Check `MetalFX upscaling first dispatch` in the log to verify input and output dimensions.

For experiments, `WINMAC_UPSCALER_MODE` also accepts whole percentages from `44%` through `66%`. Below Balanced the game runs faster where the GPU is the limit and looks softer: `52%` requests 992×560 and `50%` 960×544 at 1080p output (FSR 4 Lite's GPU check passes at 960×544). `44%` is meant for `WINMAC_OUTPUT=2304x1440`: 1008×624, about the pixels Balanced renders at 1728×1080 (1008×624). For a little more detail, `RAYS=1 WINMAC_UPSCALER_MODE=60%` requests 1152×656 at 1080p output. Include the percent sign. `balanced` is equivalent to `58%`. `quality` keeps the original size, which is slightly higher than `66%`.

### Screen-probe reflections on Metal

If reflective surfaces show colored speckles or bright flashes, try
`WINMAC_METAL_INIT_PROBE_RAYS=1` (off by default). When the BVH builder
is inactive and `WINMAC_RAY_SKIP` omits ray activation, this initializes
the reused direction buffer before the screen probes evaluate ray requests.
Both reflection outputs remain enabled. Look for `Metal initialized probe
ray directions` in the log. Omit the switch for a control run.

### M4 Max Series X ray-tracing preset (`WINMAC_SET=m4max-seriesx`)

**Applies to:** Apple family 9 (measured on M4 Max, 36 GB, macOS 27.2.1 only). Other Apple Silicon families are unchanged unless opted in; `WINMAC_METAL_BOUNDS=0` and `WINMAC_METAL_IR_YIELD=0` are gated on Apple GPU families 9 and 10 (`1009`/`1010`) while keeping Apple 9's LOD-bias and sample-NaN-to-zero compatibility flags (`0x6be`), leaving bounds checks and default IR flags/yield on for families 7 and 8 (M1/M2).

```sh
tools/macos/play-seriesx-rt.sh "/path/to/<title executable>.exe"
```

Or equivalently `RAYS=1 WINMAC_SET=m4max-seriesx tools/macos/repro-native.sh "/path/to/<title executable>.exe"` (also selectable in **WinMac.app** under **Performance & memory preset → M4 Max Series X RT**). It pairs the Series X profile with hardware ray tracing (`RAYS=1`), MetalFX temporal upscaling (`WINMAC_UPSCALER=metalfx`, `WINMAC_UPSCALER_MODE=balanced`), `WINMAC_OUTPUT=2560x1440` + `WINMAC_VIRTUAL_4K_UI=1`, the Metal 4 live command queue + blit coalescing + hoisted indirect draw clamping + read-only depth/stencil `DontCare` + inline `MTL4FX` + Metal 4 pipeline compiler (`WINMAC_METAL4_CMD=1`, `WINMAC_MTL4_BLIT_COALESCE=2`, `WINMAC_MTL4_FX=1`, `WINMAC_METAL_MTL4_COMPILER=1`, `WINMAC_METAL_FWD_PROGRESS=2`, `WINMAC_METAL_CONTENTION_RELIEF=1`), native binary16 + fast math/minmax/legacy-mul/DXIL fast-math + wave64 group skips + DXIL cleanup (`WINMAC_NATIVE_F16=1`, `WINMAC_F16_HOST=1`, `WINMAC_METAL_F16_RNE=0`, `WINMAC_FAST_LEGACY_MUL=1`, `WINMAC_DXIL_FAST_MATH=1`), targeted compute barriers + stage/access-scoped enhanced barrier filtering + direct uncounted indirect compute (`WINMAC_METAL_SERIAL_COMPUTE=0`, `WINMAC_METAL_BARRIER_AFTER_PIPES=d511f57ab09c0a90`, `WINMAC_METAL_BARRIER_FILTER=1`, `WINMAC_METAL_SCOPED_BARRIERS=1`, `WINMAC_METAL_DIRECT_INDIRECT_COMPUTE=1`), and 1 GiB DirectStorage decode caching. The first launch warms a separate shader and Metal 4 pipeline cache (`WINMAC_PREWARM_JOBS=10`, translated DXIL cache 695 MB vs 1,700 MB baseline).

Measured on an M4 Max (36 GB, macOS 27.2.1, warm cache, 0 GPU errors, 0 hitches):

| Mode | Render → Output | Real FPS (FG off) | Displayed FPS (MetalFX 4 FG on) | GPU ms |
|---|---|---:|---:|---:|
| Baseline Series X 4K (`RAYS=1`, Metal 3) | 2226×1252 → 3840×2160 | 13.8–14.5 | — | 67–77 ms |
| `m4max-seriesx` at 4K (`WINMAC_OUTPUT=3840x2160 WINMAC_VIRTUAL_4K_UI=0`) | 2226×1252 → 3840×2160 | 21.4–23.3 (19–21 driving) | — (FG off measured) | 45–53 ms |
| `m4max-seriesx` default (1440p + Virtual 4K UI) | 1484×834 → 2560×1440 | 25.8–30.0 | 48.0–57.4 | 29–39 ms |
| `m4max-seriesx` at 1080p unlocked (`WINMAC_OUTPUT=1920x1080 WINMAC_FRAME_RATE=60`) | 1120×624 → 1920×1080 | 31.3–39.2 | 60+ | 25–32 ms |

If distant trees or buildings blink for a frame on Apple family 9 (M3/M4), put `WINMAC_WAIT_FOR_CULL=1` in front of the command.

### Experimental M1 and M2 profile

Rebuild the Metal bridge, then start with

```sh
WINMAC_APPLE78=1 tools/macos/repro-native.sh "/path/to/<title executable>.exe"
```

On Apple GPU families 7 and 8 this sets 1280×720 output and disables Retina
drawing. Explicit `WINMAC_OUTPUT` and `WINMAC_METAL_RETINA` values win.
Render quality, frame generation and memory settings keep their usual
defaults. A new output size may need several starts to warm the shader cache.
The profile is off by default. Other families and unavailable probes leave
the launcher defaults unchanged. Omit `WINMAC_APPLE78` to turn it off.

For single uncounted dispatches, `WINMAC_METAL_DIRECT_INDIRECT_COMPUTE=3` fences after explicit barriers only. Use mode 2 if the producer can write arguments without a barrier.

On M2 the profile sets `WINMAC_METAL_DIRECT_INDIRECT_COMPUTE=4`.
It keeps the mode 2 fence after a barrier. On a pipeline change it skips
the fence only when consecutive single-record indirect dispatches read
the same argument buffer. This assumes the title marks any intervening
write to that buffer with a barrier. Return to `2` if objects disappear,
lighting flickers or the GPU reports an error.

With `WINMAC_METAL_CPU_TIMES=1`, the five-second indirect dispatch report
includes the number of encoder splits caused solely by a pipeline switch.
A split after an explicit barrier counts toward the total only, even if
the pipeline also changed.

### Single-record indirect arguments

Set `WINMAC_METAL_SINGLE_CLAMP=1` to let one lane clamp a single indirect record without
the shared cost array and two threadgroup barriers. The default is off. Counted jobs
with a zero count still write an empty record. Jobs with multiple records keep the
original path. Only commands that go through the clamp kernel benefit.

### Output size (`WINMAC_OUTPUT`)

The bridge keeps the temporal scaler the upscale last had made (sizes, formats and flags) beside
the shader cache, in `temporal-scaler.key`, and the next start makes the same one in the background
at its first present, while the menus show. The first upscale in the world then takes it (the log says
`reusing prewarmed MetalFX temporal scaler`) and does not wait for its making with the submit lock held.
A first use that comes while it is still being made waits for the rest of it. A key that no longer fits
(another output or render size) is not used: the upscale makes its own, as before, and that one is kept
for the next start. A first start, and a start with `WINMAC_METAL_CACHE=0`, have no key.

`WINMAC_METALFX_PREWARM=1120x624,1920x1080` (render size, output size) makes that scaler instead of the
remembered one, for the usual fixed-size RGBA16Float, Depth32Float_Stencil8 and RG16Float inputs with no
extra flags. `WINMAC_METALFX_PREWARM=0` makes none in the background. Compare the first temporal frame and
earlier menu frames with `WINMAC_METAL_HITCH_MS=1` on repeated warm-cache starts.

`WINMAC_OUTPUT=<width>x<height>` makes the title's output that size, one of its display modes; on the Series S profile at most 1920x1080 (its back buffers hold no more). Sizes that are not 16:9 go another way (below) and are not held to that: 2304x1440 runs on Series S. At 1280×720 output, Balanced renders at 736×416 on the supported build. It is the way to run `RAYS=compute` faster:

```bash
RAYS=compute WINMAC_OUTPUT=1280x720 tools/macos/repro-native.sh "/path/to/<title executable>.exe"
```

| `RAYS=compute WINMAC_UPSCALER_MODE=quality`, 24 GB M5 Pro, night, standing, frame generation off | fps (lowest 5 s window) | GPU ms |
|---|---|---|
| 1280x720 output, 853x480 rendered (two warm runs) | 24.6 (24.4), 24.4 (24.1) | 40 |
| 1920x1080 output, 1280x720 rendered (the title's own; three runs) | 18.5 on average (16.2) | 53 |

A size that is not 16:9 (640..=7680 by 360..=4320, `crates/winmac-ultrawide`) suits Mac screens. Full screen on a MacBook with a camera notch keeps to the area below it, which is 16:10 on every notched model, and the M1 MacBook Air and the 13-inch MacBook Pro have 16:10 panels, so a 16:10 output such as `WINMAC_OUTPUT=1920x1200` fills each of them with the picture fit on (`WINMAC_METAL_ASPECT_16_9`, below), where 1920x1080 leaves bars above and below. The full-screen drawable is the size in points with `WINMAC_METAL_RETINA=0`, in pixels with `1`:

| Mac (M1 to M5) | Panel | Default "looks like" | Full screen below the camera, points (pixels) | Output that fills it |
|---|---|---|---|---|
| MacBook Air 13" (M1), MacBook Pro 13" (M1, M2) | 2560x1600 | 1440x900 | 1440x900 (2880x1800), no notch | 1920x1200, 1440x900 |
| MacBook Air 13" (M2 to M5) | 2560x1664 | 1470x956 | 1470x918 (2940x1836) | 1920x1200, 1470x918 |
| MacBook Air 15" (M2 to M5) | 2880x1864 | 1710x1107 | about 1710x1069 | 1920x1200, 1710x1068 |
| MacBook Pro 14" (M1 Pro and later) | 3024x1964 | 1512x982 | 1512x945 (3024x1890) | 1920x1200, 1512x945 |
| MacBook Pro 16" (M1 Pro and later) | 3456x2234 | 1728x1117 | 1728x1080 (3456x2160) | 1920x1200, 1728x1080 |
| iMac 24" (M1, M3, M4) | 4480x2520 | 2240x1260 | 2240x1260, no notch | the title's own 1920x1080 |

Another "looks like" size moves the drawable with it (1710x1112 on the 13-inch Air gives 1710x1074 below the camera); a 16:10 output then leaves at most a few pixels of bar. Measured on a 16 GB M5 MacBook Air 13" at 1710x1112: `WINMAC_OUTPUT=1470x918`, full screen, `WINMAC_METAL_RETINA=0`, drew 1710x1074 with 3-pixel bars above and below (`tools/macos/tests/picture-viewport.sh` holds every row). An external display is fitted the same way, in the output's shape.

The first starts at a new size translate shaders again (about 4,200 programs over two starts at 1280x720 here). The first of them stopped by itself about a minute into play: the title's own hang check, which ends the title when frames stall that long while shaders are translated. Start it again; `WINMAC_NO_HANG_WATCHDOG=1` turns that check off.

It changes the title's code at load (`crates/winmac-loader/src/resolution.rs`), at places built in for the supported build, or named by a **title profile**'s `[resolution]` in their place (`docs/asset-policy.md`). Every place is compared before anything is written: on another build the run says `resolution not applied` and the title keeps its own size. The section, every offset an RVA in the executable and every `bytes` what is there in your copy:

```toml
[resolution]
# The block that hands the saved output size to the screen size: 61 bytes of
# mov ecx,[rip+d] / mov eax,[rsi+w] / cmp / jne / mov edx,[rsi+h] / call setter / jmp /
# mov edi,[rsi+h] / mov ebp,[rip+d] / mov ecx,eax / mov edx,edi / call setter /
# cmp ebp,edi / je / mov cl,1 / call (the height changed).
output = { rva = 0x..., bytes = [...] }
pool_check = { rva = 0x..., bytes = [0x48, 0x3d, ..., 0x76, 0x01, 0xcc] }  # cmp rax, imm32 ; jbe +1 ; int3
divide = { rva = 0x..., bytes = [0xf7, 0xb7, ...] }                        # div dword [rdi + disp32]
padding = { rva = 0x..., bytes = [0xcc, ...] }                             # 15 or more int3 of padding
modes = [[1280, 720], [1664, 936], [1920, 1080]]                           # the title's display modes
```

The run checks that each place holds those instructions and compares every byte before it writes any; one that differs leaves the title as it is (`resolution not applied`, with the reason). The start-up lines say which profile was read (`title profile`) and what came of it (`resolution on: the title's output is 1280x720`).

### Upscaler routing and render scale (`WINMAC_UPSCALER`, `WINMAC_RENDER_SCALE`, `WINMAC_RENDER_SIZE`)

All three switches are off by default and apply pure in-place x86-64 guest patches at load time (`crates/winmac-loader/src/upscaler.rs`), so they work identically under both Rosetta and native ARM64/ARM64EC Wine:

- **`WINMAC_UPSCALER=fsr|metalfx|ffx|fidelityfx|own|title`** *(numeric aliases `7|6`; default off)*: Forces both copies of the title's upscaler picker to return type `6` (`own`/`title`, the title's own upscaler) or type `7` (`fsr`/`metalfx`/`ffx`/`fidelityfx`). The Series X profile takes `WINMAC_UPSCALER=metalfx` by default from `play-main-mac.sh` and WinMac.app (played on Apple family 10 at 2560×1440; `WINMAC_UPSCALER=own` gives the title's own upscaler back, and with it no FSR 4 or frame generation). There `metalfx` (or `fsr` / `7`) routes upscaling through WinMac's FidelityFX / MetalFX path (`WINMAC_FIDELITYFX_METALFX`); if neither `WINMAC_RENDER_SCALE` nor `WINMAC_RENDER_SIZE` is set, a render scale is automatically derived from `WINMAC_UPSCALER_MODE` (`quality` = `0.67`, `balanced` = `0.58`, `performance` = `0.50`, or `44%..99%`, defaulting to `0.67`) so the title does not assert at `1.0x` on init. With a 16:10 or ultrawide `WINMAC_OUTPUT` (such as `1728x1080`) the title takes its own upscaler, and MetalFX frame generation, which starts from the FidelityFX path, stays off; `metalfx` brings both back (Series S profile, `1728x1080`, Apple family 10). Not measured on other Apple families.
- **`WINMAC_RENDER_SCALE=<0.2..2.0>`** *(default off)*: Sets an explicit render-scale multiplier for both the title's own upscaler and the FidelityFX path (scales above `1.0` lift the 1.0 upper clamp on the title's own path; render dimensions are capped at 3840×2160). When active, it takes precedence over `WINMAC_UPSCALER_MODE`. Not measured on any Apple family yet.
- **`WINMAC_RENDER_SIZE=<w>x<h>`** *(default off)*: Computes the exact scale for `<w>x<h>` relative to `WINMAC_OUTPUT` (requires `WINMAC_OUTPUT` and wins if both `WINMAC_RENDER_SIZE` and `WINMAC_RENDER_SCALE` are set). Not measured on any Apple family yet.

When `WINMAC_UPSCALER` or a custom render scale is applied without `WINMAC_OUTPUT`, the upscaler's divide-by-zero guard from `[resolution]` is installed automatically so lower render scales (such as `0.5` at 4K) cannot trap. Site offsets can be overridden via an optional `[upscaler]` section in a title profile (`picker`, `picker_copy`, `own_scale`, `own_scale_max`, `own_scale_clamp`, `ffx_scale`).

### Virtual-4K UI scaling (`WINMAC_VIRTUAL_4K_UI`)

- **`WINMAC_VIRTUAL_4K_UI=1`** *(default: on with the Series X profile, off with Series S; `0` turns it off)*: When `WINMAC_OUTPUT` sets a non-4K display mode (such as `2560x1440` or `1920x1080`), applies an atomic 14-site in-place x86-64 guest patch (`crates/winmac-loader/src/virtual_ui.rs`) that keeps Scaleform UI layout in virtual 3840×2160, rescales `Movie::SetViewport` into the physical output size (`Viewport::Scale = 3840.0 / width`), and converts pause-map cursor, hit-testing, world-unproject, and GPU picking coordinates between virtual 4K and physical output pixels. Works identically under both Rosetta and native ARM64/ARM64EC Wine. Site offsets can be overridden via an optional `[virtual_ui]` section in a title profile. Checked on Apple family 10 (M5 Pro) with Series X at 2560×1440; not checked on other families.

**After adding replacement shaders, build WinMac again.** Shader sources (`<hash>.<stage>.hlsl`) in the folder `WINMAC_SHADERS_DIR` names are compiled only when WinMac is built, into `target/shader-replace`. Run `./setup.sh` again (finished steps are skipped) or `tools/macos/winmac.sh --version`, then start the game. A folder of compiled replacements (`.dxil` with their `.views` files) named by `WINMAC_SHADER_REPLACE_DIR` needs no build; give it as a `Z:\...` path, and name the programs to replace with `WINMAC_SHADER_REPLACE=<hash>,<hash>,...` (the launcher lists them by itself only from `shaders/replace`).

---

## 4. Mouse and keyboard

| Variable | Default | Effect |
|---|---|---|
| `WINMAC_KEYMAP` | `pc` | `legacy` brings back the older keyboard table |
| `WINMAC_MOUSE_PAD` | on | `0` turns mouse look off |
| `WINMAC_MOUSE_SENS`, `WINMAC_MOUSE_DEADZONE` | | Mouse look speed and dead zone |
| `WINMAC_STEER_RAMP` | on | A / D steering ramps to full lock in about 110 ms; `0` is instant |
| `WINMAC_STICK_DEADZONE` | `0.15` | A pad's stick dead zone |
| `WINMAC_PAD_RUMBLE` | `0` | `1` turns XInput rumble on |
| `WINMAC_PROMPTS` | `auto` with native DualSense input on Metal unless using Xbox layout | `playstation` for fixed symbols or `auto` for live keyboard, PlayStation and Xbox prompts on the supported build. Legacy `switch` selects Nintendo and `0` follows the keyboard fallback. Use `xbox` for original icons |
| `WINMAC_DUALSENSE` | `0` | `1` reads one DualSense via Apple GameController while present (native Metal only) |
| `WINMAC_DUALSENSE_FEEDBACK` | `1` | With native DualSense, `0` disables grip vibration and all trigger effects |
| `WINMAC_DUALSENSE_SPLIT` | `0` | Send low-frequency rumble to the left grip and high-frequency rumble to the right when both are available |
| `WINMAC_DUALSENSE_PULSES` | `0` | Preserve short grip vibrations between polls and during player startup. See [DualSense diagnostics](macos.md#dualsense-diagnostics) |
| `WINMAC_DUALSENSE_NOTCH` | `0` | `1` enables [experimental vehicle resistance on R2](macos.md#optional-vehicle-resistance-on-r2) with native DualSense feedback on the supported Series build |
| `WINMAC_DUALSENSE_SPEED_LIMITER` | `0` | With the notch enabled, `1` permits the [adaptive speed limiter](macos.md#optional-adaptive-speed-limiter) and its F10 switch. Changes driving controls. |
| `WINMAC_DUALSENSE_BRAKE` | `0` | With `WINMAC_DUALSENSE_NOTCH=1`, `1` enables the same stop on L2 for the [known heavy-brake effect](macos.md#optional-brake-resistance-on-l2) |
| `WINMAC_DUALSENSE_EFFECTS` | `0` | With the notch observer, enable game light and both triggers. With brake support, also recognize the second brake pattern. |
| `WINMAC_DUALSENSE_EARLY_BRAKE` | `0` | With notch, brake and effects enabled, [prepare L2 during the transition from throttle to braking](macos.md#optional-brake-resistance-on-l2). Experimental. |
| `WINMAC_DUALSENSE_BRAKE_RETRY` | `1` with early braking | Allows repeated short L2 pulls, a longer coast after sustained throttle and a second pair of brake curves. Set `0` for the original timing. Has no effect without early braking. [Check reverse transitions](macos.md#optional-brake-resistance-on-l2). |
| `WINMAC_DUALSENSE_USB_VOLUME` | `0` | `1` allows [temporary volume adjustment](macos.md#temporary-usb-volume) on a single compatible wired controller. |
| `WINMAC_DUALSENSE_USB_DETAIL` | `2` | `0` leaves samples unchanged. `1` (Standard) lifts quiet USB effects by up to 2.5×. `2` (Strong) raises this to 6× and rejoins Standard at 25% peak. Both grips share a peak follower with immediate attack and 40 ms decay. USB strength applies afterward. Ordinary rumble and triggers are independent. |
| `WINMAC_DUALSENSE_AUDIO` | `0` | Install the PadHaptics observer and default to USB playback. Muted or unavailable output falls back to ordinary vibration. |
| `WINMAC_DUALSENSE_MAP` | `0` | Enable the map camera callback and default to map gestures. |
| `WINMAC_DUALSENSE_TRACE` | `0` | Log per-second request counts and peak motor levels during feedback. See [DualSense diagnostics](macos.md#dualsense-diagnostics) |
| `WINMAC_DUALSENSE_LIGHT` | unset | With native DualSense, an optional six-digit RGB color, e.g. `2864ff` |
| `WINMAC_DUALSENSE_SWIPES` | `0` | With native DualSense, `1` sends D-pad presses for directional swipes |
| `WINMAC_DUALSENSE_GRIP` | `10` | Grip strength from 0 to 10 |
| `WINMAC_DUALSENSE_TRIGGER` | `10` | Trigger vibration from 0 to 10 |
| `WINMAC_DUALSENSE_BOOST` | `0` | Soft grip boost, 0 off, 1 light, 2 medium, 3 high |
| `WINMAC_DUALSENSE_RESISTANCE` | `20` | Vehicle stop strength, 0 off or 10 through 40 in steps of 5 percent |
| `WINMAC_DUALSENSE_ADAPTIVE` | `5` with effects, otherwise `0` | Outside-vehicle resistance from 0 to 10 |
| `WINMAC_DUALSENSE_LIGHT_MODE` | see below | 0 system, 1 game, 2 custom RGB, 3 off, 4 blue, 5 red, 6 amber, 7 white |
| `WINMAC_DUALSENSE_TOUCHPAD` | see below | 0 click, 1 map, 2 D-pad swipes, 3 both. Click always works. |
| `WINMAC_DUALSENSE_AUDIO_MODE` | `2` with audio | 0 off, 1 trace, 2 USB playback. Requires the audio observer. Invalid values select trace only. |
| `WINMAC_DUALSENSE_GAIN` | `10` | USB strength from 0 to 10 |
| `WINMAC_DUALSENSE_SPEAKER` | `0` | Enable the [wired trial](macos.md#wired-controller-speaker-trial) and its F10 controls. Trace reports controller sends and separate levels for the controller mix and scanner. |
| `WINMAC_DUALSENSE_CONTROLLER_SPEAKER` | `1` in the trial | Master switch for the wired speaker copy and test notes. |
| `WINMAC_DUALSENSE_SCANNER` | `1` in the trial | 0 disables only the scanner, 1 selects dispatch, 2 selects environmental radio and 3 selects automatic switching. |
| `WINMAC_DUALSENSE_SPEAKER_LEVEL` | `3` | Speaker copy gain from 0 to 10. Independent of haptic enhancement. |

Left click is the right trigger and right click the left trigger, each a full press.

---

## 5. Memory

| Mac | What to do |
|---|---|
| 16 GB | `WINMAC_SET=16gb` (reads `tools/macos/sets/16gb.txt`: unused textures given up near the device's working set with `WINMAC_METAL_GOVERNOR=1`, shader containers kept on disk) |
| 24 GB | Nothing; the launcher sets a Metal budget of 45 % of memory and logs memory every 5 s |
| 32 GB | Nothing; as 24 GB |
| 48 GB and more | Nothing. If runs slow down partway, see [SLOW-RUNS.md](SLOW-RUNS.md) for the wire limit |

If memory is tight or textures turn to coloured noise:

| Variable | Effect |
|---|---|
| `WINMAC_METAL_TEX_MIP_DROP=0..3` | Leaves out the finest levels of large textures (saves memory, less sharp). Default 0 |
| `WINMAC_METAL_BLIT_SCRATCH=1` | Experimental, off by default. Skip the CPU clear between allocation and paired GPU copies for block-compressed formats and depth planes. Set to 0 if those copies show artifacts. |
| `WINMAC_METAL_BUDGET_GB=<n>` | Above this the device gives empty heaps back at once |
| `WINMAC_METAL_GOVERNOR=1` | Frees unused textures and trims idle upload/readback/rect staging buffer pools down to warm floors when the device nears its working set, and refuses a settings change that resets the frame with less than 1.5 GiB of room. The `16gb` set turns it on (`0` turns it off). Its line once a minute says how much of the use is outside the residency set: that part is counted, and no pass can free it |
| `WINMAC_ELASTIC_CUT_MB=<n>` | With the governor on and the device over its target, the title's streaming pool is made smaller by at most this much (default 512 MiB), and after each 256 MiB the device's use is read again: when it fell by less than a quarter of that, the pool grows back and is left alone for 1,800 frames. Before, it was cut down to what the title was using, and on 16 GB Macs that freed next to nothing and starved the title (missing textures, frames of seconds, #331). `WINMAC_ELASTIC_STREAM_BUDGET=0` turns the cuts off. Every Apple family; not measured on a 16 GB Mac yet |
| `WINMAC_METAL_BUF_HEAP_MB=<32..256>` | Size of each shared Metal buffer heap in MiB (launcher: 32, and 256 on Apple family 9, M3 and M4, as before v0.1.16, see `WINMAC_MTL4_ALIAS_VISIBILITY`; `16gb` set: 64; 256 without either). A frame waits while macOS wires a new heap, about 46 ms for 256 MiB and 4 ms for 32 on an M5 Pro. Smaller heaps empty and return to macOS sooner when pager steps or idle staging chunks are released |
| `WINMAC_TRIM_DEFER=1` | Experimental, off by default. With mip handles on the card, defer the submission-time cache check if the store is busy. After three consecutive deferrals the next check waits for the lock. Releasing a texture still enforces the cache limit. |

---

## 6. Picture and speed

| Variable | Default | Effect |
|---|---|---|
| `WINMAC_FIDELITYFX_METALFX` | `temporal` | `spatial`, `bilinear`, or `0` for the title's own upscaler |
| `WINMAC_FSR4` | off; WinMac.app: on once installed (M1 to M4 too, where it costs more GPU time) | `1`: AMD's FSR 4 upscales in MetalFX temporal's place, which keeps thin things such as wires whole in motion. Optional: WinMac.app's **System → FSR 4 upscaler → Install FSR 4**, or `sh tools/macos/fsr4/install.sh`, sets it up once ([tools/macos/fsr4/README.md](../tools/macos/fsr4/README.md)). Frame generation works with it as with MetalFX temporal. Needs 1920×1080 output |
| `WINMAC_FSR4_MODE` | `lite` | The FSR 4 model: `lite` (4.1.2 INT8 Lite), `lite-pixfix` (Lite with the port's pixelization fix), `full` (the 4.1.1 model), `full-exact` (the same with exact math), `full-lossy` (the 4.1.1 model on fewer frames), and with the port's v4.7 release `lite-rg` and `full-rg` (Lite and the 4.1.1 model on the port's reduced grid, which is lossy and not yet played here). The full models cost more GPU time |
| `WINMAC_METALFX_FG` | `1` | MetalFX frame generation; `0` off |
| `WINMAC_METALFX_FG_SPACING` | `1` on Apple family 10 (M5), `0` on other GPUs | Targets half the smoothed render interval, with feedback from actual drawable presentation times. Feedback starts at 46 ms per rendered frame and stops below 42 ms. When the GPU needs less than 85% of the interval, spacing is left out for 30 frames, about once a minute, and stays off if the frames then come faster: before, its own delay could hold 35 ms frames at 50 ms. Requests stay within 4–35 ms. A longer delay may increase latency or expose interpolation artifacts. `0` goes back to the fixed delay. On an M4 Max (#250) it held pacing at 50 ms / 20 fps, so other GPUs keep it off unless it is set to `1`. |
| `WINMAC_METAL_DRAWABLE` | the window's size | `game`: the window's drawable has no more pixels than the game's picture, and macOS scales it to the window. For full screen on a 4K display with a smaller output size (#453, reported on Apple family 10; not measured here). The picture and the frame-rate display may look softer. `<W>x<H>` forces a size. |
| `WINMAC_METALFX_FG_FALLBACK` | off | Set `1` to use the first drawable for the rendered frame when the second request fails during frame generation. This skips interpolation for that pair and lets the normal single-frame path refresh history. It does not shorten the wait for the second drawable. |
| `WINMAC_METALFX_FG_PASS_CAPTURE` | off | Set `1` to track render passes (`>= 640×360`) writing `Depth32Float[_Stencil8]` and `RG16Float` motion-vector targets so MetalFX Frame Generation (`WINMAC_METALFX_FG=1`) can run even when the title does not invoke FidelityFX (`K_TEMPORAL_UPSCALE`), such as RAGE `type 6`. Snapshots targets ahead of any overwriting pass (or during `present()` when intact). Distinct from `WINMAC_METALFX_FG_FALLBACK`. Not measured on any Apple family yet. |
| `WINMAC_METALFX_FG_REVERSE_Z` | auto | Optional `0` or `1` override for the reverse-Z depth convention inferred by `WINMAC_METALFX_FG_PASS_CAPTURE=1`. Pairs with `WINMAC_METALFX_FG_MV_SCALE` (`sx,sy`) if motion-vector scaling needs tuning. Not measured on any Apple family yet. |
| `WINMAC_METALFX_FG_PROJECT` | `1` | [Motion projection](#projected-frames) for the frame between two rendered pictures. Apple family 10 GPUs only: other GPUs keep MetalFX interpolation whatever this is set to. Requires frame generation. `0` goes back to MetalFX interpolation. |
| `WINMAC_METALFX_FG_SETTLE` | `1` | Apple family 10 only, with `WINMAC_METALFX_FG_PROJECT=1` on the Metal 4 presenter; other GPUs keep MetalFX. Every generated frame is made by one step that checks each motion against both rendered frames, in place of MetalFX interpolation, projection and the colour guard: far less tearing in the shadow under the car, at poles and at overhead wires. The road behind the car is taken from the picture that shows it, in the light of its place, so the pale outline of the car's shadow at the bottom edge is gone lane lines reach the bumper, and no ring in the shape of the car stands on the road. The title darkens the picture towards its edges, more so at speed; that is measured in every frame and evened out. GPU time a generated frame, in one drive on an M5 Pro: about 2.2 ms against 3.3 of MetalFX (and 0.45 of projection, which made a quarter of the frames, the slow ones). The car's shadow on dirt can still break up, and at very high speed a faint cut can show near the bottom edge. `0` goes back; `swap`: 8 s with it, marked by a green dot at the top middle, and 8 s without, to compare. |
| `WINMAC_METALFX_FG_UI_SPLIT` | off (on with `WINMAC_METALFX_FG_PROJECT=1`) | Opt-in, macOS 26+. Not measured per Apple family: on M5 (family 10) an FG-on run with it on by default was 0.8 fps slower, and each frame the HUD pass is not found restarts the interpolator's history. Decouples single-plane HUD composite splitting from `WINMAC_METALFX_FG_PROJECT` so native `MTLFXFrameInterpolator` receives a clean pre-UI `colorTexture` and post-UI `uiTexture` (`uiTextureComposited = YES`) on all Apple Silicon GPUs when the title blends its HUD onto the backbuffer in a final single-quad pass. Set `1` to enable (always on when `WINMAC_METALFX_FG_PROJECT=1`). |
| `WINMAC_METALFX_FG_CLEAN` | `1` | Motion-vector clean-up for frame generation |
| `WINMAC_METALFX_FG_TILED` | off | Set to `1` to share depth and motion validity across each 16×16 frame generation group. Helps when many vectors need repair. Can cost more when all are valid. Compare both paths with `swift tools/macos/tests/FrameMotion.swift --benchmark`. |
| `WINMAC_METALFX_FG_SAFE_MATH` | off | `1` preserves non-finite checks in the frame generation depth and motion snapshot shaders. Motion cleanup still follows `WINMAC_METALFX_FG_CLEAN`. |
| `WINMAC_METALFX_FG_PRESERVE` | `1` | With motion clean-up on, keep valid motion at vehicle edges and repair invalid vectors. Set `0` to widen foreground motion by one pixel. |
| `WINMAC_METALFX_FG_EDGE` | `1` | With projection and the colour guard enabled, repairs the slow side of a depth and motion boundary during fast-motion MetalFX fallback. Checks that the two motion-adjusted samples agree before replacing a generated pixel. |
| `WINMAC_METALFX_FG_GUARD` | `1` | Reduce seams and duplicate outlines in generated frames when both rendered frames agree. It compares the strongest colour channel and leaves alone what the motion explains, so the light of tail lamps on the road is no longer torn while driving, and passing lamps, windows and signs are not broken up. Checked on saved frames of a night drive on Apple family 10 (M5 Pro): 0.34 ms of GPU time a frame against 0.16 before. `old`: the guard before, by brightness only. `0` disables it, if fast-moving detail looks soft. |
| `WINMAC_METALFX_FG_HITCH_SKIP` | off | `1` bails out of real-frame pacing hold on moderate hitches (`>1.35×` EMA and `>50 ms`) and skips interpolation on severe hitches (`>2×` EMA and `>80 ms`) so slow frames do not compound into multi-frame stalls |
| `WINMAC_METAL_AMBIENT_RECIP` | on for estimated lighting | `1` computes the estimated lighting weights with reciprocals. Keeps all samples, with small rounding changes. Applies only to `WINMAC_AMBIENT=estimate`. |
| `WINMAC_METAL_AMBIENT_SHADE` | on for estimated lighting | `1` reuses reciprocals in the full-resolution estimated light pass. Keeps all 12 occlusion samples. Can be combined with `WINMAC_METAL_AMBIENT_RECIP`. |
| `WINMAC_METAL_AMBIENT_UNROLL_AO` | off | `1` unrolls all 12 occlusion samples using runtime spiral parameters (takes precedence over WINMAC_METAL_AMBIENT_OCCLUSION_UNROLL) to preserve texel selection. Compare output and timing with `sh tools/metal/ambient/run.sh ao-cached` or `ao` without cached depth. |
| `WINMAC_METAL_AMBIENT_LARGE_GROUPS` | on for estimated lighting | `0` restores 8×8 groups. The launcher uses 32×32 groups for native estimated shading when the pipeline supports 1,024 threads. Falls back to 8×8. |
| `WINMAC_METAL_AMBIENT_DEPTH_CACHE` | on for estimated lighting on native Metal | Set `0` to disable. Saves the 160×90 gather depths in a 56.25 KiB GPU buffer for the immediately following estimated lighting pass. Reuse requires the same depth texture and constants. Compiles two additional pipelines on first use and falls back to the original paths if unavailable. |
| `WINMAC_METAL_AMBIENT_CACHED_GROUPS` | off | With `WINMAC_METAL_AMBIENT_DEPTH_CACHE=1`, set to `1` to use 16×48 groups for cached shading only, falling back to 8×8 if unsupported. Overrides `WINMAC_METAL_AMBIENT_LARGE_GROUPS` only for that pass. |
| `WINMAC_METAL_AMBIENT_OCCLUSION_UNROLL` | on for M2 Pro | Unroll the 12 occlusion samples in cached estimated lighting with `WINMAC_METAL_AMBIENT_SHADE=1`. Set `0` for the original loop or `1` to try it on other GPUs. Compare with `sh tools/metal/ambient/run.sh occlusion`. On M5 Pro this changed four packed pixels in one synthetic scene and slowed two of the four scenes. Leave it off there. |
| `WINMAC_METAL_AMBIENT_UNROLL` | on for estimated lighting | `0` restores the compiler default. The launcher asks Metal to unroll the estimated lighting gather loop six iterations at a time. Keeps all 2,304 cells per point. |
| `WINMAC_AUDIO_STEADY` | on for native Metal | Retry a full spatial audio buffer at 1 ms intervals for up to 40 ms. Set `0` to return the error immediately. |
| `WINMAC_AUDIO_PRIORITY` | on for native Metal | The title's mixer thread on macOS's real-time policy and the audio decoder threads at high priority. With `WINMAC_PROCESS_PRIORITY` it keeps the mixer at its 187.5 blocks a second while other programs load every core. `0` turns it off; `WINMAC_AUDIO_RT=0` keeps the mixer off the real-time policy. |
| `WINMAC_PROCESS_PRIORITY` | on for native Metal | The process above normal priority and out of the efficiency mode, so other programs' work does not hold its threads back. `0` turns it off. |
| `WINMAC_AUDIO_DIAG` | off | `1` logs mixer timing, opened spatial streams, full buffers, failures and maximum retry time. `mixer_hz` under 187 in an `audio diag` line means the title's mixer made fewer blocks than play in that time (heard as stutter). With the Wine built by `setup.sh`, a `winmac_coreaudio: stream ... ran dry` line says how often the output buffer had less than CoreAudio asked for. Run `python3 tools/macos/underrun-summary.py < run.log` to count reported underruns. Wine omits quiet intervals, so the report count cannot tell you how long the run lasted. |
| `WINMAC_SLEEP_DIRECT` | on for native Metal | For sound that stutters while the CPU is busy. Wine yields before every `Sleep`, and on macOS a yield with every core busy can hold a thread back for a 10 ms scheduler quantum: the title's mixer paces its 5.33 ms blocks with `Sleep(2)`, which then took exactly 10 ms again and again. `1`: a timed `Sleep` of any of the title's threads waits without the yield, and `Sleep(0)` on its audio threads returns at once. `0`: Wine's own `Sleep`. `audio`: its audio threads only (the mixer's pacing thread is not one of them, so this was not enough). With 12 busy processes beside the game on an M5 Pro the mixer made 178 blocks a second on average (101.8 at worst) without it and 187.5 (186.0 at worst) with `1`. `WINMAC_FRAME_WAITS=1` shows the sleeps: `asked` and `latest ... over` |
| `WINMAC_AUDIO_OUTPUT_RT` | off | `1`: the thread that writes each 10 ms period to the output device goes on macOS's real-time policy, as the mixer is. Not measured to help yet |
| `WINMAC_AUDIO_CUSHION_MS` | off | `1` to `100`: playback of the title's output stream waits at its start, and after it ran dry, until that many milliseconds are held, and the buffer is that much longer. Adds that much latency. For Macs whose log shows `ran dry` lines again and again; not measured to help yet. Needs the Wine built by `setup.sh`. |
| `WINMAC_AUDIO_TIMER_RT` | on with the ARM64 Wine | The timer thread of an event-driven output stream on macOS's real-time policy, so it keeps its period while every core is busy. `0` turns it off. Needs the Wine built by `setup-arm64.sh`. |
| `WINMAC_AUDIO_LEVEL` | on with the ARM64 Wine | Leaves out one timer tick when the output buffer has held more than one callback, the cushion and one period for four ticks in a row, so that a buffer filled while the Mac was overloaded comes down again. `0` turns it off. Needs the Wine built by `setup-arm64.sh`. |
| `WINMAC_METAL_ERROR_ENCODERS` | `0` | Set to `1` to log faulted encoders. Compute notes show depth copy modes and direct or indirect pipeline handle changes followed by @ and a command stream word offset. Notes are length limited. An encoder can contain several programs. |
| `WINMAC_METAL_RETINA` | `1` | Draws at the display's own pixels. `0` if you get a black window |
| `WINMAC_METAL_PRESENT_FILTER` | `metalfx` on the M5 chips, `linear` elsewhere | How the finished picture is scaled to the window: `metalfx` (MetalFX spatial, where the window is larger than the picture), `linear` or `nearest` (uneven edges unless the scale is a whole number). `metalfx` cost 0.5 to 0.6 ms a frame on a 16-core M5 Pro, 0.5 to 1.1 ms with frame generation; its cost on families 7 to 9 is not measured. On an M6 (family 10 too) with FSR 4 it came with freezes of 4 s, so `linear` is the default there (#517, one 16 GB M6) |
| `WINMAC_METAL_ASPECT_16_9` | `1` | **Graphics → Aspect ratio** applies on the next launch. **Fit** keeps the picture centered in windowed and fullscreen modes in its own shape (16:9, or the 16:10 or ultrawide `WINMAC_OUTPUT` asked for), with black bars only where the window's shape differs. **Stretch to fill** (`0`) uses the entire window, which can distort the picture. |
| `WINMAC_METAL_FPS_OVERLAY` | on | `0` hides the counter; `WINMAC_METAL_HUD_SCALE=1..6` sizes it. Row 1 shows CPU %, RAM footprint, and macOS thermal pressure `HEAT 0–4` (`0` nominal, `1` moderate, `2` heavy where GPU clocks may throttle, `3` trapping, `4` sleeping; transitions are logged as `winmac_metal: thermal pressure level N (<name>)`) |
| `WINMAC_METAL_NO_APP_NAP` | `1` | Keeps macOS App Nap away from the game's process only |
| `WINMAC_METAL_CPU_TIMES` | unset | Set to `1` for five-second bridge reports. GPU intervals include MetalFX and presentation. “Before commit” is the part of idle time before the CPU submitted the next buffer. Pacing and loading can contribute. Scratch savings count cumulative requests, not resident memory. Unset to disable. |
| `WINMAC_METAL_STATS` | unset | Set to `1` for five-second Rust-side `metal cpu breakdown` lines alongside `metal frame summary` (leaving `metal frame summary` unchanged): per-frame queue CPU phases (`exec`, `bitmap_ms`, `sync_ms`, `sub_ms`, `shadow_ms`, `up_full_ms`, `up_un_ms`, `resolve_ms`, `comp_ms`, `reap_ms`, `sub_wait_ms`, `present_wait_ms`) and per-window frame-time percentiles (`p50_ms`, `p95_ms`, `p99_ms`, `max_ms`, `over_100ms`), plus write-watch `take_many` and placed-view cache sweep timing. Summarized by `BUCKETS=1 tools/macos/score-bench.sh` (or `--buckets`). Zero overhead when unset. |
| `WINMAC_METAL_BUFFER_CACHE` | `1` | Keeps buffer view entries per recording thread while nothing moves; `0` off |
| `WINMAC_METAL_CANONICAL_SPANS` | off (the launcher turned it on from 16 to 18 Dec 2026) | `1` routes buffer lookups and GPU page-table entries inside owned multi-wrap spans through the canonical owned `MTLBuffer`, meant to fix disappearing and reappearing geometry. With it on and `WINMAC_METAL_LAZY_RESIDENCY` on (whose 32 MiB steps make those spans), the water showed sharp black squares for a frame at a time, 64x64 render pixels each; they went away with this off alone |
| `WINMAC_HANDLE_FIX` | off | `1` enables the supported build's instance handle-table guard and bounded-lookup fix (adapted from earlier GPL-3.0-or-later projects, see NOTICE) to prevent multi-core frame freezes where the emptier loses finish-job counts or a view lookup probes forever. Not measured on any Apple family yet. |
| `WINMAC_METAL_LOOKUP_ARCHIVES` | off | `1` hands the saved pipeline files to Metal 4's compiler too when a pipeline is in none of them, as before. They were already searched, and the compiler is no faster with them, also not for a pipeline whose programs are there with other blending. But its first use opens every file. Measured alone on an M5 Pro (family 10, macOS 27): 0.2 to 0.3 s with 87 files, 0.9 to 1.7 s with 266 (3.8 GB); without it the same compile takes 7 to 10 ms. In play this held the picture for 1.2 to 1.4 s, for example when the pause menu first opened. Other families not measured. |
| `WINMAC_MTL4_PRESENT_WHEN_DONE` | off | Metal 4 path: `1` gives a present to the GPU only once the frame it shows is done, instead of at once behind a wait; with frame generation both presents, the made picture's first. For stalls of 4 s: in 15 of 15 (five logs, M5 Pro, Apple family 10, macOS 27) a waiting present and MetalFX's temporal scaler stood still together until the present's wait ran out after 4.0 s. The order is the same, and no fence or event is left out. Costs the time from the event to the commit on the CPU (about 0.1 ms alone). Measured on that Mac only. |
| `WINMAC_METAL_BARRIER_AFTER_PIPES` | off | Comma-separated compute shader hashes after which Metal emits a targeted compute memory barrier. Pairing `WINMAC_METAL_SERIAL_COMPUTE=0` with `WINMAC_METAL_BARRIER_AFTER_PIPES=d511f57ab09c0a90` (the exposure histogram clear) replaces whole-frame direct-dispatch pipeline barriers with one targeted barrier per frame. Not measured on any Apple family yet. |
| `WINMAC_METAL_TEX_HEAP_CACHE` | off | `1` caches full private texture heaps so `alloc_private_texture` skips redundant `maxAvailableSizeWithAlignment:` scans until a heap texture is released, and allocates new heaps outside `tex_heap_lock` |
| `WINMAC_METAL_SYNC_SCRATCH` | off | `1` reuses empty descriptor vectors on each recording thread, up to 640 KiB per thread |
| `WINMAC_PACKET_REUSE` | off | `1` borrows large single Metal command segments and defers assembly of multi-segment batches to the submit thread. Single segments up to 640 bytes keep the copy path. Retains up to 1 MiB of scratch space. |
| `WINMAC_PACKET_WINDOW` | on for native Metal | Set `0` to disable. `1` raises the Metal batch merge threshold from 56,000 to 88,000 words when at least two jobs remain queued and the next is a nonempty batch. Does not wait for more work. |
| `WINMAC_BIND_REUSE` | on for native Metal | Set `0` to disable. `1` skips redundant bindings within a Metal encoder. Compares up to 1,024 bytes of compute arguments or 256 bytes per render stage, and reuses vertex and geometry bindings where possible. |
| `WINMAC_METAL_HEAP_ASSIST` | off | `1` keeps Metal descriptor passes of up to 4,096 slots on the caller. Larger parallel passes use the existing heap workers with the caller (`WINMAC_HEAP_LOCKS=1`, `WINMAC_HEAP_SYNC_THREADS=4`), falling back to Rayon if unavailable. |
| `WINMAC_GLASS_LIMIT` | off | Experimental highlight control for one static glass mesh/pixel pair. Try `0.25`. RGB peaks above half the limit roll off toward it, with alpha unchanged. Values outside `0.0001` to `64` disable it. Other glass, including vehicle windows, is unaffected. |
| `WINMAC_SHADOW_26` | off | Set to `1` to share samples between adjacent pixels of the supported density shadow blur (a 256×256 or 512×512 source into a 256×256 target). After three consecutive texture size or mip mismatches, that axis uses the original shader directly for 60 eligible dispatches before retrying. |
| `WINMAC_EXCHANGE_28` | off | On macOS 26+, set to `1` with `WINMAC_EXCHANGE_DXIL` pointing to the [locally generated HairOnly variant](frame-replay.md#haironly-simd-exchange). The bridge verifies both shader digests and falls back to the original on incompatible inputs. |
| `WINMAC_MIP_LAYOUT_REUSE` | off | Apple family 10, CPU microbenchmark on M5 Pro only. Reuse the shape lookup on new handles and compute a shifted layout once outside the shared handles lock. Same texture identity, read checks, fallback and upload order. Compare null views by wait length, CPU time and frame tails. |
| `WINMAC_MIP_BANDS` | off | `1` splits large streamed 2D mip levels across the storage thread and up to three helpers. |
| `WINMAC_DEPTH_TWIN_POOL` | off | `1` pools up to 64 released writable depth twin planes for reuse across matching shapes/formats, draining the pool under memory pressure in `evict_unused`. Applies to Apple families 7–10; measured together with `WINMAC_METAL_EVICT_IDLE_WRAPS=1` in isolated interleaved A/B vs `main` (Metal 3, ARM64): on Apple family 9 (M4 Max 64 GB), `>100 ms` 3.5 → 0.0, `worst_max` 246 → 100 ms, `p95/p99` 28.1/29.3 → 27.8/28.6 ms, FPS 39.0 → 39.2; on Apple family 10 (M5 Air 16 GB, thermally soaked), neutral median FPS (15.1 → 15.1; `r2` 14.0 → 14.9, `r1` noisy after retry). Apple families 7 and 8 untested. |
| `WINMAC_METAL_EVICT_IDLE_WRAPS` | off | `1` unwires cold, untouched, unexposed owned Metal wraps under governor pressure and re-wraps them transparently on demand via `UNWIRED_WRAPS`. Applies to Apple families 7–10; measured together with `WINMAC_DEPTH_TWIN_POOL=1` on Apple family 9 (M4 Max 64 GB) and Apple family 10 (M5 Air 16 GB); Apple families 7 and 8 untested. |
| `WINMAC_METAL_TARGET_EVICT_ANY` | on (launcher) | With `WINMAC_METAL_TARGET_EVICT`, releases a render target the title gave up at any time, not only at a frame reset, once unused for 300 frames and held by nothing else. Stops render targets piling up across cutscenes and new areas. Measured on Apple family 10 (M5 Pro) only. `0` turns it off. |
| `WINMAC_RAY_EMPTY_PROGRAMS` | off | Comma-separated program hashes whose ray queries get the empty top level, so their rays miss at once and see the sky. For experiments. `b58eb3ca6ee46427`, the world radiance cache's second tier, was the default with `RAYS=1` on 22 Dec 2026: about 0.9 fps faster on Series X, but indoors by day people glowed white and rooms went dark. Seen and measured on Apple family 10 (M5 Pro) only. |
| `WINMAC_CONES_SMOOTH` | off | `1`: with `RAYS=1`, smooths the title's contact darkening (its screen-space bent cones) over neighbours on the same surface, right after its pass. It looks in two directions a pixel and leaves the noise to averaging over frames, so road a moving car has just left showed dark specks around the tyres and the bumper. Measured on Apple family 10 (M5 Pro) only: 73% less scatter around contacts on the same frames, the darkening as strong as before, no measurable cost (25.4 and 25.5 fps with it, 25.6 and 24.8 without). `swap`: 8 s with it, 8 s without, to compare. `WINMAC_CONES_SMOOTH_ROUNDS` (`1`; `2` is softer) and `WINMAC_CONES_SMOOTH_TOLERANCE` (`0.03` of the depth) are for tests |
| `WINMAC_WIRE_OVERLAY` | on (launcher) | Draws overhead wires again at output resolution (MetalFX or FSR 4): the title draws them with conservative rasterization, which Apple GPUs lack, so at render resolution they lose most of their pixels. Right after the title's own pass its wires are drawn again into a coverage target at 9 sub-pixel offsets, and after the upscale the image is darkened by that coverage where the wire is not behind the scene. `WINMAC_WIRE_OVERLAY_COLOR` (`0.05`), `_SAMPLES` (`1`, `4`, `9`), `_GAIN` (`0.85`), `_BIAS` (`0.01`), `_FADE` (metres, `140`), `_JITTER` (`1`, `0`, `-1`), `_OPACITY` (`4`: how strongly the title's own opacity of a wire counts, so a wire the title fades out is not drawn as a dark shape; `0`: not at all) tune it. The wires are drawn without the upscaler's jitter, which is told from the frames before; `_STEADY=0` draws them with it and shifts them back afterwards, as before 22 Dec 2026, when they flickered in the jitter's rhythm. Played on Apple family 10 (M5 Pro) only. `0` turns it off. |
| `WINMAC_RAIN_LAYER` | off | `1`: raindrops and splashes go over the picture after the upscale (MetalFX or FSR 4) instead of through it. The upscaler takes them for noise and averages them away, so a storm looks nearly dry. The title's own draws, arguments and depth test are used, once, into a layer of the render size. Needs rain: `WINMAC_RAIN_FIX=1`. `WINMAC_RAIN_SPREAD=2` (1 to 4) draws each drop that many times within its pixel, so thin streaks do not break into dashes. `WINMAC_RAIN_LAYER_LOOK="<shine> <dark>"` (`1 1`): how much of what drops make brighter and darker counts, 0 to 1. `WINMAC_RAIN_LAYER_EDGE=<metres>` (20): splashes grow faint toward where the title stops making them, a straight line across the road; 0: not. Seen on Apple family 10 (M5 Pro) with MetalFX only. |
| `WINMAC_HDR` | off | `1` turns on native HDR10 output with the native Metal backend when a screen has extended dynamic range (EDR) headroom: the title is told HDR is available, with the screen's peak in nits, and renders its scene plane in HDR10 (BT.2020 PQ), which a 10-bit PQ layer shows as it is. The title's UI plane is composited over it (`WINMAC_PRESENT_COMPOSITE` defaults on), and SDR pictures (UI, the FPS counter, panels) are shown with white at the paper white. `WINMAC_HDR_MAX_NITS` (200 to 10000) replaces the peak told to the title; `WINMAC_HDR_PAPER_WHITE` (80 to 500, `203`) sets the paper white. Without headroom the game stays SDR and the log says why. With frame generation, frames are interpolated in PQ values and the opt-in FG colour and edge guards are off. Not yet played. |
| `WINMAC_CONSERVATIVE_GRID` | off | `1` gives every cell of the title's light and fog grids the volumes that touch it. The title draws a box per volume into a grid of 32x32-pixel cells with conservative rasterization, which Apple GPUs lack: a cell whose centre the box missed lost the light, so lamps went black in square tiles, small and distant ones altogether, coming and going with the camera. With it such draws go through a geometry stage that covers every cell the box touches; the title's pixel program still tests each cell itself. Of 300 point lights drawn with the title's own programs outside the game 154 were missing without it and none with it. Played on Apple family 10 (M5 Pro) only: the black squares at lamps are gone, for about 1 fps on one drive by day (35.1 to 34.0, one start each). |
| `WINMAC_METAL_TYPED_SWEEP` | off | Apple families 7–10, unmeasured in play. Scan at most one of 16 typed-view shards per ordinary present, avoiding the 15-frame texture sweep. A batch merges all due shards. Governor requests still scan all 16. Compare `reap_ms`, p95/p99 and peak memory. A busy shard may still take longer than the others. |
| `WINMAC_METAL_ASYNC_REAP` | off | `1` offloads Metal grave reaping, deferred unmap drains, and periodic texture/typed-view eviction onto a background `winmac-metal-reap` thread so `m.completed()` / `m.release()` / `VirtualFree` do not stall the submit thread. Applies to Apple families 7–10; isolated interleaved A/B (`OFF→ON→OFF→ON`): on Apple family 9 (M4 Max 64 GB), `reap_ms` 0.19 → 0.00 ms, `p95/p99` 30.4/31.9 → 29.0/30.3 ms, FPS neutral (37.9 → 37.8 med); on Apple family 10 (M5 Air 16 GB, thermally soaked), `reap_ms` 0.88 → 0.01 ms, though `sync_ms` (6.57 → 7.13 ms) and `p95/p99` (85.8/98.3 → 90.4/104.5 ms) rose slightly from background-thread contention. Apple families 7 and 8 untested. |
| `WINMAC_METAL_DIRTY_BALANCE` | off | Apple families 7–10, unmeasured in play. Repartition dirty texture jobs only when estimated peak bytes fall, keeping upload order. Two workers with eight equal 64 KiB textures, two full and six 4 KiB updates, can go from a 136 KiB peak to 88 KiB in the synthetic test. Actual detiling also depends on format and mip layout. Compare CPU time and p95/p99 frame times with the same worker settings. |
| `WINMAC_UPLOAD_ASSIST` | off | `1` lets the Metal submission thread share dirty texture preparation with three dedicated helpers. Try it for upload stalls during streaming. The extra threads may compete with other CPU work. Restart to change it. |
| `WINMAC_DSTORAGE_ZLIB` | off | `1` or `zlib-rs` switches DirectStorage zlib inflation from `miniz_oxide` to `zlib-rs` with SIMD Adler-32 |
| `WINMAC_DSTORAGE_MEMCACHE` | off | `1` caches decoded file-backed BCPack (and zlib+BCPack) DirectStorage results across 16 LRU shards (`WINMAC_DSTORAGE_MEMCACHE_MB`, default `256`, clamped `32..=4096`). `WINMAC_DSTORAGE_MEMCACHE_ZLIB=1` enables an isolated pool for zlib-only file reads (`WINMAC_DSTORAGE_MEMCACHE_ZLIB_MB`, default `256`). `WINMAC_DSTORAGE_MEMCACHE_CHECK=1` verifies hits against fresh decodes |
| `WINMAC_DSTORAGE_BATCH` | off | `1` drains DirectStorage status batches shortest-remaining-first (with an aging cap) and stages non-full enqueues in a per-queue mutex off the global scheduler lock |
| `WINMAC_DSTORAGE_CHECK` | on | Looks at a streamed read's destination before it is written: a read-only page is opened for the copy and closed again, memory that is not committed fails that one request. Before, either ended the storage worker, and the world could stop streaming. macOS is asked, and Wine only when macOS says no: ten threads making 4,000 checks take 4 ms that way and 256 ms through Wine (M5 Pro, a synthetic test). `wine` asks Wine alone, `verify` compares both, `0` looks at nothing |
| `WINMAC_METAL_THREAD_PRIORITY` | off | `1` keeps the threads a frame waits for on the performance cores while storage and shader workers are busy; or a list of `submit`, `completion`, `heap`, `upload`. For Macs where the CPU holds the frame back (`gpu_ms` in the log well under `frame_ms`). Adapted from earlier GPL-3.0-or-later projects (see NOTICE); on an M5 Pro (Apple family 10), where the GPU sets the pace, these switches together changed nothing in one session each; not measured on other families |
| `WINMAC_HOT_CODE` | off | `1` rewrites four hot loops of the title's code, or a list of `lock`, `jobs`, `stream`, `prefetch`: a waiting lock reads before it exchanges, the job queue pauses between retries, a streaming bit already set is not written again, the pre-render bucket fetches its next record ahead. The supported build only, where the original bytes match. Adapted from earlier GPL-3.0-or-later projects (see NOTICE); on an M5 Pro (Apple family 10), where the GPU sets the pace, these switches together changed nothing in one session each; not measured on other families |
| `WINMAC_ARENA_KEEP` | `0` | MB of empty streaming memory kept for the next area rather than given back after 2 s, for hitches while driving fast. `256` is a good first try; it costs that much memory. Adapted from earlier GPL-3.0-or-later projects (see NOTICE); on an M5 Pro (Apple family 10), where the GPU sets the pace, these switches together changed nothing in one session each; not measured on other families |
| `WINMAC_MTL4_EARLY_COMMIT` | off | Milliseconds of encoding after which a long submission is committed in parts, so that the GPU starts on the first while the rest is encoded (`2` is a good first try). Needs `WINMAC_METAL4_CMD=1`, the default. Gains nothing where the GPU holds the frame back. Adapted from earlier GPL-3.0-or-later projects (see NOTICE); on an M5 Pro (Apple family 10), where the GPU sets the pace, these switches together changed nothing in one session each; not measured on other families |
| `WINMAC_AUDIO_PATIENCE_MS` | `0` | For crackling while the world loads: how long the title's sound output may take nothing before the title may close it and open it again (`1000` is a good first try). The title does that after 100 ms, which is heard as a crackle. The supported build only. Adapted from earlier GPL-3.0-or-later projects (see NOTICE); on an M5 Pro (Apple family 10), where the GPU sets the pace, these switches together changed nothing in one session each; not measured on other families |
| `WINMAC_XINPUT_ASYNC` | off | `1` polls XInput controllers and dispatches rumble on background threads so Wine HID stalls do not block the title thread |
| `WINMAC_MSC_SERIAL` | `1` | One shader conversion at a time: D3DMetal's converter gave damaged programs when several ran at once (pipelines refused, a black screen); `0` lets them overlap |
| `WINMAC_EARLY_CACHED` | `1` | Pipelines started early make their programs from the Metal cache only; the others wait for the draw that asks for them. `0` converts them too |
| `WINMAC_CROWD_DENSITY` | `0.5` | How much of the title's own crowd is about, 0 to 1.5 (`0.5` or `50%`). `1` is the title's own |
| `WINMAC_TRAFFIC_DENSITY` | `0.5` | The same for vehicles, on the road and parked |
| `WINMAC_WAIT_FOR_CULL` | off | Set to `1` if distant scenery blinks out for a frame. Waits for the GPU before meshlet culling, which can reduce FPS. An explicit `WINMAC_DRAIN_BEFORE` overrides it, including an empty value. |
| `WINMAC_FRAME_RATE` | the title's own (30) | The most frames a second the title makes, 10 to 240: written into the title's own frame-rate setting, from which it makes both the interval it asks for and the least step of its game clock, so the world keeps its speed (physics, driving, animation) at any limit. Also in F10 (**Frame-rate limit**: 20 to 120) and `settings.ini` (`frame_rate`); an F10 choice wins over this switch. Unlike the test switch `WINMAC_FRAME_HZ`, which only speeds the frame clock up and so makes the world run fast. Checked on Apple family 10 (M5 Pro) only |
| `WINMAC_MTL4_ALIAS_VISIBILITY` | on; launcher: `0` on Apple family 9 (M3, M4) | `0` turns off, on the Metal 4 path, that barriers and new encoders also make writes visible at the other GPU addresses of the same title memory (`MTL4VisibilityOptionResourceAlias`). Without it a program behind a barrier can read what was there before: tree trunks and small props lost their shadows in a quarter of the frames. Measured on Apple family 10 (M5 Pro) only: 25.0 to 25.2 ms GPU instead of 24.6 to 24.8 in a frozen street. Off on family 9 since GPU hangs were reported there with v0.1.16 (#663, #241): an M4 Max had 29 GPU errors in 2.8 minutes with it and none in 3.2 without, one run each, both with `WINMAC_NATIVE_ATOMICS=0 WINMAC_METAL_BUF_HEAP_MB=256`. The cause is not known, and an M3 Max had no error with it on v0.1.15 (#562), where it also stopped far scenery from blinking: `1` turns it on. |
| `WINMAC_DRAW_SCALE` | `0.7` | How far the world's detail is drawn, as a part of the title's own, 0.2 to 1.5. Lower is lighter, and far things appear later. `1` leaves it alone. Also in F10 (**Object detail distance**, 0.5 to 1.5, changes at once) and `settings.ini` (`detail_distance`); an F10 choice wins over this switch |
| `WINMAC_F16_LEAN` | `1` | Shorter exact f16 nearest-even narrowing (f32 addition) and round-to-odd fused `v_fma_f16`, the same bits as the default forms (separate shader cache key, so the first launch translates every shader again). Measured on a 24 GB M5 Pro only, hardware rays, FSR 4, 1920×1080 Balanced, frame generation off: GPU time 30.4 → 27.6 ms a frame standing still (one interleaved pair) and 43.9 → 41.2 ms facing a crowd (separate launches). On for every family because the results are the same; families 7 to 9 (M1 to M4) are not measured for speed (#374). `0` turns it off. |
| `WINMAC_NATIVE_F16` | `1` on Apple family 10 (M5), off on other GPUs | Scalar and packed f16 arithmetic, exact rounding ops (`trunc`/`floor`/`ceil`/`rndne`), `v_cvt_f32_f16`, f16 compares, clamped `v.clamp` forms, and f16 `min`/`max`/`min3`/`max3`/`med3` (when paired with `WINMAC_FAST_MINMAX=1`) as native DXIL binary16 arithmetic (`half` ALU, separate shader cache key, so the first launch translates every shader again); 16-bit transcendentals (`rcp`/`sqrt`/`rsq`/`log`/`exp`/`fract`) additionally require `WINMAC_DXIL_FAST_MATH=1`. Exact where the GPU rounds once to nearest even and keeps denormals. Measured on a 24 GB M5 Pro (facing a crowd, per-program GPU timing: matrix-multiply programs 2.19 → 0.46 ms, compute-graph programs 3.41 → 1.69 ms, no GPU error, no visible change) and on Apple family 9 (M4 Max 36 GB) as part of `m4max-seriesx`. Families 7 and 8 (M1, M2) are not checked: set `1` to try it, `0` turns it off. |
| `WINMAC_FAST_MINMAX` | off | `1` lowers float `min`/`max`/`med3` directly to DXIL `FMin`/`FMax` (and `v_med3_f32(x, 0, 1)` to `Saturate`) without bitcast denormal flushes or signed-zero ordering (separate shader cache key). Measured on Apple family 9 (M4 Max 36 GB) as part of `m4max-seriesx`. |
| `WINMAC_FAST_LEGACY_MUL` | off | `1` lowers `v_mul_legacy_f32` directly to `fmul` and `v_mad_legacy_f32`/`v_mac_legacy_f32` to `FMad`, dropping the D3D9 zero-exponent `0 * anything = +0` guard (separate shader cache key). Measured on Apple family 9 (M4 Max 36 GB) and Apple family 10 (M5 Pro 48 GB) as part of `m4max-seriesx`. |
| `WINMAC_DXIL_FAST_MATH` | off | `1` emits LLVM 3.7 `FastMathFlags` (`UnsafeAlgebra | NoSignedZeros | AllowReciprocal`) on DXIL float/half arithmetic, enables float identity/constant folding in the DXIL optimizer, and simplifies emulated RDNA2 float conversions/modifiers (`v_cvt_f32_u32`, `v.omod`, `v_cvt_pkrtz_f16_f32`, `trig_turns`, `fract`, `v_cvt_flr/rpi_i32_f32`, `ftz`, and native `fpext`/`fptrunc` and 16-bit transcendentals with `WINMAC_NATIVE_F16=1`, separate shader cache key). Measured on Apple family 9 (M4 Max 36 GB, macOS 27.2.1) and Apple family 10 (M5 Pro 48 GB, macOS 26.6.2) as part of `m4max-seriesx`. |
| `WINMAC_METAL_BARRIER_FILTER` | off | `1` inspects D3D12 enhanced barrier groups (`D3D12_BARRIER_GROUP`) and skips calls whose entries are all `SYNC_NONE`, split-barrier begin halves, or strictly read-to-read transitions (excluding `COMMON` and `NO_ACCESS` execution/aliasing barriers). Measured on Apple family 9 (M4 Max 36 GB) as part of `m4max-seriesx`. |
| `WINMAC_METAL_SCOPED_BARRIERS` | off | `1` intersects `D3D12_BARRIER_SYNC_*` with `D3D12_BARRIER_ACCESS_*` (falling back to sync scope if the intersection is empty) to emit stage- and visibility-scoped Metal 4 barriers (omitting device cache flushes on write-after-read barriers, scoping blit brackets, and preserving TBDR render pipelining across non-render barriers). Measured on Apple family 9 (M4 Max 36 GB) as part of `m4max-seriesx`. |
| `WINMAC_MTL4_HOIST_DRAW_CLAMPS` | on (Metal 4) | `0` disables hoisting indirect draw clamp batches across consecutive render passes with no intervening buffer writers or render-write barriers. Measured on Apple family 9 (M4 Max 36 GB, macOS 27.2.1). |
| `WINMAC_METAL_IR_YIELD` | family default | Overrides Metal Shader Converter loop yield (`IRCompilerEnableYield`, on by default on Apple families 9 and 10). `0` disables inserted yield points (separate IR cache key). Gated to Apple families 9 and 10 under `WINMAC_SET=m4max-seriesx` (measured on M4 Max 36 GB and M5 Pro 48 GB; M5 Pro effect was within run variation). |
| `WINMAC_HALVES_GROUP_SKIP` | off | `1` (with `WINMAC_HALVES_WHOLE_WAVE=1`) preserves non-trivial opened `s_cbranch_execz` skips as threadgroup-uniform lockstep branches so empty threadgroups skip the body in hardware (separate shader cache key). Not measured on any Apple family yet. |
| `WINMAC_WINE_ARM64` | off | `1`: run on native ARM64 macOS Wine 12 + `arm64ec-pc-windows-msvc` instead of Rosetta CrossOver Wine. Requires the ARM64 Wine build, standalone Metal Shader Converter, and ARM64EC SDK ([macos-arm64.md](macos-arm64.md)) |
| `WINMAC_ARM64_TRANSLATOR` | `auto` (when `WINMAC_WINE_ARM64=1`) | Selects the default ARM64 Wine prefix when `WINEPREFIX` is unset: `crossarch` (`wineprefix-arm64-play-crossarch`), `fex` (`wineprefix-arm64-play`), or `auto` (prefers CrossArchitecture.framework when `libcrossarchitecture.dll` is installed) |
| `WINMAC_NATIVE_ATOMICS` | `1` on Apple family 10 and later, off on 7 to 9 | The 64-bit image maxima and minima of the title's hair raster and alpha prepasses run as Metal's own texture atomics. `0` puts them back under locks in the shader, where a thread at a held lock spins up to 4 million times: single GPU jobs of 130 to 450 ms while a crowd loads in (on an M5 Pro; the freezes of #366, #509 and #512 look alike and may be the same). The same saved hair work run 40,000 times on Apple family 10 (M5 Pro): locks 27 times over 50 ms, 362 ms at most; atomics never over 7 ms, the same picture. The two programs that ask for the old value or compare and swap keep the locks. Separate shader cache key. Off again on family 9 (M3, M4), where it was never measured, with the GPU hangs of #663 (see `WINMAC_MTL4_ALIAS_VISIBILITY`). |
| `WINMAC_WATER_FIX` | `1` | Fixes in the water's own programs, each for memory the console wrote and the host reads unwritten: coloured specks along every edge between water and what stands in front of it (the temporal resolve's two fallback searches took a neighbour's reflected radiance where no ray was traced), black 16x16 blocks along the waterline and dark blocks on open water (a tile's shared words and tile-list slots), and diamond holes in the water's resolve. 7 programs in the supported build, each under a shader cache key of its own; `0` translates them as they are |
| `WINMAC_FOG_FIX` | `1` | The atmospheric fog's classifier leaves out the tiles its last group lists past the visible grid: rectangular patches of the previous frame's sky while panning past a bright sky. 1 program, under a shader cache key of its own; `0` translates it as it is |
| `WINMAC_DEPTH_OF_FIELD` | `1` | `0` leaves depth of field out: the programs that work out a pixel's circle of confusion make it 0, so the whole picture stays in focus, backgrounds in cutscenes and when aiming included. 12 programs in the supported build |
| `WINMAC_DARK_EDGES` | `1` | `0` leaves out the screen gradient behind the dark screen edges (at night the top of the picture is multiplied by 0.1 and the bottom by 0.3), in the composite and in the local-exposure grid's copy of it together. 7 programs |
| `WINMAC_VIGNETTE` | `1` | `0` leaves out the composite's vignette, the darker corners. 13 programs |
| `WINMAC_HEAT_HAZE` | `1` | `0` takes the early composite's and the in-scattering programs' own no-heat-haze path: no shimmer, with the sky and haze kept. 6 programs |

**Water and fog.** `WINMAC_WATER_FIX` and `WINMAC_FOG_FIX` come from earlier GPL-3.0-or-later projects (see [NOTICE](../NOTICE)), ported in `crates/winmac-shader/src/emit/water.rs`: stretches of a program's console code are replaced before translation, and only in the program whose code has the length and hash looked for; the resolve's fallback loads get the ray-ID test the program makes everywhere else. The first start after a change of either switch translates those programs again.

**Screen effects.** The last four rows are screen-effect rows from earlier GPL-3.0-or-later projects (see [NOTICE](../NOTICE)), from Darner, ported in `crates/winmac-shader/src/emit/postfx.rs`: the console code of a program is patched before translation, and only where it has exactly the shape looked for. A switch that is off translates only the programs it changes again, under keys of their own; every other program keeps its translation. In WinMac.app they are **Graphics → Screen effects**, and a change applies on the next start. To check a cache's programs: `WINMAC_TEST_POSTFX_DIR=<cache>/shader-containers cargo test --release -p winmac-shader --lib postfx::tests::real_containers -- --ignored --nocapture`.

### Switching frame generation during play

To reproduce the M5 Pro launcher test, choose Hardware rays, FSR 4 Lite, 1920×1080 output and Balanced render quality. Start with Frame generation off. Leave the frame clock at the title's requested interval and display sync on. Projection, spacing and the edge repair are on by default. In WinMac.app, add these custom switches for the test.

```text
WINMAC_METAL_F16_RNE=1
WINMAC_METAL_SINGLE_CLAMP=1
WINMAC_METAL_DISPLAY_SYNC=1
```

Enable log retention and add `WINMAC_PACE_32=1` for per-frame diagnostics. Toggle frame generation from F10 during play. Check the log for `MetalFX Frame Generation active` and compare `present_ms` across switches. With display sync disabled, presentation stalled for about one second per frame on the tested Mac. Check `projected=1` in the interpolation timings separately to verify that projection actually ran.

### Projected frames

On an Apple family 10 GPU with MetalFX frame generation available, the launchers turn projection on with frame generation (`WINMAC_METALFX_FG_PROJECT=1`, with `WINMAC_METALFX_FG_SPACING=1` and `WINMAC_METALFX_FG_EDGE=1`). Other GPUs keep MetalFX interpolation.

Look for `projected interpolation active` in the terminal. The switch leaves the render size, temporal upscaler, lighting and presentation timing alone. To go back to MetalFX interpolation, set `WINMAC_METALFX_FG_PROJECT=0`:

```bash
WINMAC_METALFX_FG_PROJECT=0 tools/macos/repro-native.sh "/path/to/<title executable>.exe"
```

The motion guard samples the repaired motion vectors on the GPU. During quick turns or fast local movement, MetalFX takes over until six quiet snapshots have completed. The guard reads completed work asynchronously, so the first frame of a sudden movement can still use projection. The log reports the first 24 changes of state. During sustained fast movement expect the usual MetalFX cost.

When the title supplies a separate overlay plane, the bridge projects the scene and draws the same overlay on both frames. This keeps the overlay out of the motion calculation.

For a single picture, the bridge looks for one final, blended six-vertex draw into the presented RGBA8 texture. It keeps a copy of the scene just before that draw and projects motion toward the middle of the frame interval. Nearer samples win overlaps. Where the final draw changed a pixel, the generated picture uses the current composite. A cut or a change between separated and combined pictures starts a new history.

Every output from 1280×720 to 3840×2160 is eligible with every render quality the launcher offers: a motion grid of up to 4,194,304 pixels, at least 43% of the output on a side and in nearly its shape. The first sizes measured were 1120×624 and 1280×720 for 1920×1080 on Apple family 10 (M5 Pro). Other sizes and unrecognized single-plane final passes use the regular MetalFX path. This switch does not select a resolution. The extra motion and depth history plus scratch buffers take about 14 MiB at 1280×720 with RG16F motion (18 MiB with RG32F), or about 56 MiB at 2560×1440 with RG16F motion (70 MiB with RG32F).

The final draw is a heuristic. Earlier UI, transparent details, newly visible surfaces and quick changes of direction can still produce artifacts. The colour guard is skipped on separated pictures because comparing the two scenes can erase the HUD.

Run `tools/macos/tests/fg-projection.sh` to check pass selection. On macOS 26+ with the matching SDK, `tools/metal/fg-projection/run.sh --time` compares the two interpolators using synthetic motion and an independently calculated midpoint. The reported GPU times cover interpolation, including clearing its buffers and updating history. Rendering, frame presentation and CPU preparation are outside the measurement.

### Texture data and shader cache

**Textures packed in BCPack.** Many of the title's textures are stored in Microsoft's BCPack format. WinMac unpacks them with the format's constant tables, built in (`crates/winmac-formats/src/bcpack-tables.bin`). `WINMAC_BCPACK_TABLES=<file>` reads another copy of the tables instead (a macOS or `Z:\...` path); you should not need it.

**Shader cache.** Native Metal launches prepare the pack before play by default. `WINMAC_PREWARM=0` skips preparation, `1` forces a rescan and `only` prepares shaders without starting the game. Automatic launches skip completed passes. Use a forced rescan after manually removing individual cache entries. Apple's converter output and the compiled GPU pipelines are kept too, in the `metal` folder beside the translated shaders (`target/wineprefix-play/drive_c/users/crossover/AppData/Local/winmac/cache/metal`), so later starts skip that work as well. New pipelines are saved in small batch files (`pipelines-*.metallib`) every 256 pipelines, 30 s after the first new one, and when the game quits. A new converter (a D3DMetal update) or GPU starts a new folder. `WINMAC_METAL_CACHE=<folder>` moves it; `WINMAC_METAL_CACHE=0` or `WINMAC_METAL_NO_CACHE=1` turns it off.

**Recent Metal pipelines.** After playing, you can prepare matching pipelines from your play history and exit. This is useful after a Metal cache reset if the pipeline history is still available. Use the same rendering options and cache folders as during play. For example, with hardware ray tracing run

```bash
RAYS=1 WINMAC_PREWARM=recent tools/macos/repro-native.sh "/path/to/game.exe"
```

In WinMac.app, choose **Graphics → Prepare recent pipelines** for the same one-time operation with your current settings. Follow progress in Session. The command reports progress, archive hits and additions. It can take several minutes. It skips the full shader scan and leaves the usual shader preparation setting unchanged. Without matching history it builds nothing. New scenes and pipelines the pack cannot reproduce still need work during play.

---

### DualSense launch defaults

In WinMac.app, open **Controls**. Just below **Control layout**, choose **Configure…**
next to **DualSense**. This works with PC, Xbox and Legacy layouts.
**Basic** shows native input, grip vibration, driving triggers
and the controller speaker. Selecting **Controller speaker → On** also enables the USB audio
observer and wired speaker trial. Speaker volume appears when these options are enabled.
An explicit **Trace only**, a zero USB strength or a saved F10 mute can still silence it.
**Temporary USB volume** requires separate permission in Advanced.
Expand **Advanced** in the dialog for braking, the speed limiter, prompts, touchpad, lights,
USB setup, radio and diagnostics. Collapsing it leaves all choices in effect.
The controller speaker requires USB. Over Bluetooth, navigation audio stays on the Mac.
The dialog saves changes for the next start. Native input defaults to off. Enable it on Metal
to use a connected DualSense. Wine input and its rumble switch stay separate.
The status line reports GameController capabilities. Only the runtime verifies USB audio, the game
build and the available observers. See [requirements and recovery](macos.md#native-dualsense-experimental-metal-only).

* Explicit pickers override the launcher's inherited environment. Default inherits the variable,
  then the script or runtime default. With the CLI, set the variables directly. Named switch sets
  fill missing values. These controls require no changes to the title profile or `winmac.toml`.
* Live DualSense choices in `settings.ini` override the corresponding launch defaults, including
  CLI levels. Select **Default** on an F10 row to follow the launcher again. An F10 selection
  cannot install a missing observer. The speed limiter requires launch permission even if saved on.
* Touchpad defaults combine `MAP` and `SWIPES`. Light defaults to custom with a six-digit `LIGHT`
  color, then game with `EFFECTS`, otherwise system. Numeric switches use decimal integers.
  Invalid CLI levels fall back to defaults. Check the dialog for invalid saved values before launch.
* **Reset DualSense** restores the dialog's launch settings, including button prompts and any old swipe override.
  Existing Advanced entries for managed switches move to the dialog when loaded. The reset leaves
  the selected control layout, saved F10 choices, Wine input and graphics alone.

### Changes on by default since v0.1.10, by Apple family

**Applies to:** measured on Apple family 10 (M5 Pro, 24 GB) only; families 7 to 9 (M1 to M4) are not tested.
Together they gave +2.0 to +3.2 fps and 3 to 6 ms less GPU time a frame with frame generation off (1920x1080,
Balanced, FSR 4, `RAYS=1`). Each one can be turned off on its own if it misbehaves on your Mac:

| Switch | Off with | What it does |
|---|---|---|
| `WINMAC_METAL_GPU_PAGE_PATCH` | `=0` | GPU page-table and released-descriptor patches go through ordered GPU copies, so streamed geometry no longer pops or shows black bands |
| `WINMAC_METAL_RT_PLACE_REUSE` | off | With hardware rays and top refits, retain CPU lookup and scratch capacity for lists up to 4096 slots per thread. Larger lists use temporary storage. The GPU structure, fences and rebuild interval do not change. Apple family 10 (M5 Pro) only, synthetic timing. |
| `WINMAC_METAL_RT_TOP_REFIT` | `0`; launcher: `12` on Apple family 10 with `RAYS=1` | With `RAYS=1`, a number above 0 updates a top-level structure where it stands instead of building it again each frame, at most so many times in a row (12 is a good value). The title builds five a frame. Instances keep a place of their own in it, and the ray programs read the title's index from the instance's ID and contribution, so changing between 0 and a number translates the shaders again. A structure is still built in full when more than one instance in 16 is new. Measured on Apple family 10 (M5 Pro) only, 1728x1080 Balanced, drives on, off, off, on in one start: GPU 28.0 to 27.2 ms by day (twelve drives in two starts), 30.3 to 29.4 by night (eight), 0 GPU errors; 0.2 to 0.4 ms of processor time a frame. By night +1 fps, by day none, where the processor was the limit. With `WINMAC_SHADER_CLEAN_PASSES` 64 and 128, Series X, 2304x1440 Quality, a 60 s drive by day (M5 Pro): 25.3 fps (three runs) to 27.0 (six), 39.2 to 36.5 ms of GPU time. |
| `WINMAC_METAL_RT_CLAMP_PLAIN`, `WINMAC_METAL_RT_SANITIZE_FLOAT3` | `=0` | Out-of-range indices and broken vertices are cleaned before ray-tracing structures are built (`RAYS=1`). Bad vertices become NaN, which the hardware builder of family 9 and 10 and the older builder of families 7 and 8 may treat differently |
| `WINMAC_VIEW_SHAPE_PADDING` | `=0` | Unused fields of a view are zeroed so the view-shape table stays small |
| `WINMAC_COMPUTE_WAIT_MS` | `100` | Native Metal gives compute passes a separate wait budget per frame. This reduces skipped dispatches that feed later passes, including skinning and blendshapes during pipeline compilation. With `1000` (the default until 21 Dec 2026) a frame could wait a whole second while pipelines were compiled: with a cold pipeline cache the game ran at about 1 fps for some 45 seconds on an M5 Pro (family 10); `100` was fine in play there. Set `0` to use the shared budget. Applies to all Apple GPU families; not measured on families 7 to 9. |
| `WINMAC_PREWARM_METAL`, `WINMAC_NATIVE_PREBUILD` | `=0` | Shader preparation also builds Metal compute pipelines, natively on Apple Silicon |
| `WINMAC_METAL_REQ_TPG` | `=0` | Compute pipelines declare their threadgroup size to Metal |
| `WINMAC_METAL_MTL4_COMPILER` | `=0` | Apple families 9 and 10 (M3, M4, M5): pipelines are compiled and cached with Metal 4, also when a warm Metal 3 archive exists (the first launch after the switch prepares shaders again, about 3–4 minutes on an M5 Pro). Family 10: same frame rate and GPU time as Metal 3 on an M5 Pro, about 10 s faster loads. Family 9: a tester's M3 Max built 28,128 of 28,164 pipelines with Metal 4 and no failures and saw fewer freezes; frame rate not compared. Families 7 and 8 (M1, M2) keep a warm Metal 3 archive and move to Metal 4 only with `=1` or Prepare all pipelines; not measured there. **macOS 26: off by default**, since it ended the game at the start there (#484, Apple family 9). |
| `WINMAC_F16_LEAN` | `=0` | Every family: shorter 16-bit float roundings in translated shaders, the same results. About 2.5 to 3 ms less GPU time a frame on an M5 Pro (families 7 to 9 not measured, #374); the first launch translates every shader again |
| `WINMAC_NATIVE_F16` | `=0` | Every family since 20 Dec 2026 (measured on Apple family 10, M5, only): 16-bit float maths in translated shaders on the GPU's own half-float arithmetic. About 1.7 ms less GPU time a frame in the title's compute-graph programs when a crowd is in view (M5 Pro, per-program timing); the first launch translates every shader again. Other families: off, set `=1` to try |
| The performance switches of `m4max-seriesx` (#381): `WINMAC_FAST_MATH`, `WINMAC_FAST_FLUSH`, `WINMAC_FAST_MINMAX`, `WINMAC_FAST_LEGACY_MUL`, `WINMAC_DXIL_FAST_MATH`, `WINMAC_F16_HOST`, `WINMAC_HALVES_FAST_FIRST`, `WINMAC_HALVES_GROUP_SKIP`, `WINMAC_SHADER_CLEAN`, `WINMAC_METAL_REFLECTION_OPT`, `WINMAC_SHADOW_26`, `WINMAC_METAL4_CMD`, `WINMAC_MTL4_FX`, `WINMAC_METAL_FWD_PROGRESS`, `WINMAC_METAL_CONTENTION_RELIEF`, `WINMAC_METAL_BARRIER_FILTER`, `WINMAC_METAL_SCOPED_BARRIERS`, `WINMAC_METAL_DIRECT_INDIRECT_COMPUTE`, `WINMAC_METAL_SINGLE_CLAMP`, `WINMAC_METAL_TEX_HEAP_CACHE`, `WINMAC_METAL_SYNC_SCRATCH`, `WINMAC_PACKET_REUSE`, `WINMAC_METAL_HEAP_ASSIST`, `WINMAC_DSTORAGE_MEMCACHE`, `WINMAC_DSTORAGE_BATCH`, `WINMAC_HANDLE_FIX`, `WINMAC_XINPUT_ASYNC`; `WINMAC_METAL_IR_YIELD`, `WINMAC_METAL_F16_RNE` and `WINMAC_METAL_SERIAL_COMPUTE` at `0`; `WINMAC_MTL4_BLIT_COALESCE=2`; `WINMAC_METAL_BOUNDS=0` and `WINMAC_METAL_MTL4_COMPILER=1` on every family; `WINMAC_DSTORAGE_MEMCACHE_MB` 1024 (24 GB and more), 512 (16 GB) or 256 | `=0` each (`WINMAC_METAL_BOUNDS=1`, `WINMAC_METAL_IR_YIELD=1`, `WINMAC_METAL_SERIAL_COMPUTE=1` to undo those) | Every family since 20 Dec 2026. Measured on Apple family 10 (24 GB M5 Pro, hardware rays, FSR 4 1920×1080 Balanced, frame generation off, uncapped): 34.4 → 38.5 fps mean, frame time 32.2 → 27.7 ms; by the author on family 9 (M4 Max 36 GB). Families 7 and 8 (M1, M2) are not measured. The fast-maths switches relax float results around zeros, denormals and rounding. The first launch translates every shader again and prepares the Metal 4 pipelines |
| `WINMAC_SHADER_CLEAN_PASSES` | `31` | On Apple families 9 and 10 (M3, M4, M5) `WINMAC_SHADER_CLEAN=1` runs every pass, among them 64, which keeps no old register value that nothing reads (47.3 to 45.9 ms a frame), and 128, which leaves out waits of a thread group that nothing needs (44.2 to 43.6 ms), both measured on an M4 Pro, and so on Apple family 10 (M5 Pro: with `WINMAC_METAL_RT_TOP_REFIT=12`, 25.3 to 27.0 fps; alone about half of that). Other families keep the passes they had (`31`) until someone measures them. The results are the same with either; a change translates every shader again once |
| `WINMAC_METALFX_FG_UI_SPLIT` | (off by default) | Opt-in; see the frame generation rows above |

## 7. `settings.ini`

The F10 menu writes `settings.ini` beside the saves:

```
<Wine prefix>/drive_c/users/crossover/AppData/Local/winmac/data/<title id>/settings.ini
```

The default prefix is `target/wineprefix-play` (set `WINEPREFIX` to use another). You can edit the file by hand with the game closed. Example:

```ini
[picture]
upscaler = temporal
frame_generation = on
frame_generation_cleanup = on
present_filter = metalfx
frame_counter = on

[controls]
mouse_speed = 1x

[dualsense]
dualsense_grip = 10
dualsense_boost = light
dualsense_pulses = on
dualsense_split = combined
dualsense_trigger = 10
dualsense_resistance = 20%
dualsense_adaptive = 5
dualsense_light = game
dualsense_audio = default
dualsense_gain = 10
dualsense_touchpad = map
```

With the native Metal launcher, an explicit `WINMAC_METALFX_FG=0` or
`WINMAC_METALFX_FG=1` overrides `frame_generation` for that launch.
`WINMAC_METALFX_FG_CLEAN` works the same way for `frame_generation_cleanup`.
Omit either switch to use its saved setting. Launching leaves the file
unchanged. You can still change and save either option in F10.

A value the option does not take is reported in the log and ignored. Keys from older versions are left in the file and not used.

---

## 8. When something is wrong

Fixes that depend on the chip are marked by Apple GPU family (M1 is 7, M2 is 8, M3 and M4 are 9, M5 is 10); the README's [Known issues and fixes](../README.md#known-issues-and-fixes) lists the ones you may have to switch yourself. An AI agent helping with setup must tell the user the entries for their chip.

| Symptom | Try |
|---|---|
| Input stops right after an update, or the mouse does nothing | Build the Metal bridge again (`sh tools/macos/metal-bridge.sh target/metal <mingw compiler>`). A bridge older than the program reads the wrong fields |
| A crash some seconds into the start after an update | The same: rebuild the bridge |
| Skin or other surfaces in one flat colour, `BCPack requests fail` in the log | The BCPack tables did not load: unset `WINMAC_BCPACK_TABLES`, or check the file it names (section 6) |
| Very slow first minutes | The in-game `Pipelines` row shows pending Metal pipelines. This queue can grow as you encounter new scenes, even after the shader pack scan finishes. |
| Black window | `WINMAC_METAL_RETINA=0` |
| Runs slow down after hours of play | App Nap or the wire limit: see [SLOW-RUNS.md](SLOW-RUNS.md) |
| A pad is not seen | [macos.md](macos.md), game controllers |
| Distant trees or buildings blink out for a frame | `WINMAC_WAIT_FOR_CULL=1`, or **Scenery flicker fix** in WinMac.app. It can lower the frame rate: see [Known issues and fixes](../README.md#known-issues-and-fixes) |

More switches, and the problems they solve: [macos.md](macos.md).

## Separating render passes and ray work on a drive

Tested with synthetic reports only on Apple family 10 (M5 Pro). Keep the same
output and internal resolution, upscaler, hardware rays, crowd, traffic, and
`WINMAC_METALFX_FG=0`. Warm the same route before sampling. In a separate
diagnostic run use `WINMAC_METAL_GPU_TIMES=2`, `WINMAC_METAL_GPU_TIMES_ROWS=600`
and `WINMAC_PROGRAM_NAMES=1`. Capture at least seven complete five-second
reports including at least six driving windows before the exit window. For
example, when only the final report covers shutdown, run

```sh
python3 tools/macos/score-compute.py --reports 6 --skip-last 1 --details --render-sizes drive.log
```

The classic queue can split bottom refits and top builds/refits at level 2.
The combined acceleration row can include several kinds of work on other
paths. Size rows group reported render passes by target dimensions. The
bridge logs at most twelve sizes per report, so missing rows are unknown.
Sizes alone do not identify shaders. GPU durations can overlap. Do not sum
these rows with CPU waits or use the profiling run to judge FPS.

Choose a repeated expensive pass on the same route before trying a GPU
change. Keep ray count, output, render scale and quality fixed. Compare
images in motion, memory, errors and frame tails without timing instrumentation
before adopting it. For CPU trials start with both `WINMAC_MIP_LAYOUT_REUSE`
and `WINMAC_METAL_RT_PLACE_REUSE` at 0 and enable only one per run.
The synthetic refit benchmark is `refit_scratch_timing` in the GPU crate's
Windows tests. It times CPU placement including the input copy, not ray traversal.

### Metal 4 RT decode batching

`WINMAC_METAL_RT_DECODE_BATCH=1` (default off) groups 8–32 consecutive jobs
in one dispatch. They must use the same decoder and write disjoint ranges of
one private build buffer. Each original 64-thread group runs once. A batch
holds at most 256 groups. Source aliases, missing mappings, large jobs and
unavailable batch pipelines use the original path. The two variants share
the decode arithmetic and have separate in-process pipeline slots.
Metal 3, `WINMAC_METAL_RT_OVERLAP=0` and GPU timing instrumentation
(`WINMAC_METAL_GPU_TIMES` above zero) also use the original path.

Measured on Apple family 10 (M5 Pro) only. The synthetic `rt_decode_batch_cost`
test submits 384 jobs alternating runs of plain 16-bit index and float3 position
decodes. Run the ignored test alone, using `WINMAC_METAL4_CMD=1` and
`WINMAC_METAL_COMPLETION_EARLY=0` in both arms so Metal reports GPU time
before the sample ends. The table shows median GPU microseconds for the
whole submission in two processes per mode, in off/on/on/off order, with
10 warm-up and 60 measured submissions per run length in each process.

| Consecutive jobs | CrossArch off | CrossArch on | Rosetta off | Rosetta on |
| ---: | ---: | ---: | ---: | ---: |
| 8 | 95 | 84 | 92–95 | 82–83 |
| 16 | 72 | 45–46 | 70–72 | 44–45 |
| 32 | 62 | 26 | 62 | 26 |

Four-job batches increased GPU time in an earlier trial, so short runs
stay on the original path. These samples exclude acceleration structure
builds, ray traversal and rendering. The frequency of eligible jobs in
play is unknown.

For a driving comparison, keep normal completion settings and leave GPU
timing instrumentation off. Change only `WINMAC_METAL_RT_DECODE_BATCH`
between launches. With `WINMAC_METAL_CPU_TIMES=1` in both, look for
`first RT decode batch` and `RT decode: ... jobs in ... batches` in the
enabled run. Repeat the same warm route at the same time of day and thermal
pressure. Compare GPU ms, p95/p99 frame times, frames over 40 ms, GPU errors
and moving reflections. Set the switch to 0 and restart to revert.

## Metal frame pacing diagnostics

To isolate scenery that appears late on approach, compare the launcher's
`WINMAC_DRAW_SCALE=0.7` with `1` (the title's own distance). Leave crowd and
traffic unchanged. Keeping more scenery in view can cost CPU and GPU time.
A one-frame disappearance at a fixed camera is a different test. Leave
`WINMAC_WAIT_FOR_CULL` off for the distance test.

For mip preparation, compare `WINMAC_MIP_LAYOUT_REUSE=0` and `1` after
fixing draw distance. A synthetic shifted BC1 handle measures layout lookup
and construction only, excluding storage, detiling and GPU execution:
`cargo test --release -p winmac-gpu --lib mip_layout_timing -- --ignored --nocapture`.
The kept texture store still uses the explicit `WINMAC_KEPT_MIPS_MB` limit or
1/24 of the governor target clamped to 128–512 MiB (128 MiB without a target),
reduced by the amount over target. No change to the device budget.

For the two experimental scheduling switches, set `WINMAC_METALFX_FG=0` and
`WINMAC_METAL_STATS=1` in every run. Keep the runtime, resolution, ray mode,
render scale, camera and route fixed. Warm the cache first. Start with
`WINMAC_METAL_DIRTY_BALANCE=0` and `WINMAC_METAL_TYPED_SWEEP=0`. Test one
switch at a time, restarting in A/B/A/B order with equal warm intervals.
Compare `up_full_ms` and `reap_ms` in the CPU breakdown with `gpu_ms`,
`gpu_errors`, `p95_ms` and `p99_ms` over the same sections. At 30 rendered
frames per second the frame budget is 33.33 ms. Check texture detail,
flicker and memory across scene changes before keeping either switch.

Set `WINMAC_PACE_32=1` before launch with a rebuilt Metal bridge. Save
stderr and the application's timestamped log together for one session.
Unset the variable and restart to disable the extra logging. Per-frame
logging and callbacks add overhead, so use this mode for diagnosis.

```sh
python3 tools/macos/frame-pace.py session.log > report.json
python3 tools/macos/frame-pace.py session.log --span 100:300 --span 300:500
```

Use actual `metal frame summary` frame numbers as endpoints. The first
endpoint is excluded and the second included. Without `--span`, the tool
uses the first and last summaries. At least two are required. Older logs
without `pace32` ticks still provide summary statistics. Times use UTC.

`interval_ms` measures consecutive bridge ticks. `display_ms` uses sorted
positive presentation timestamps, including generated frames. Missing
callbacks or zero timestamps alone do not prove dropped frames. `longest`
lists up to ten tick intervals with available hitch information. Sample
percentiles use the zero-based index `floor((n-1)*p)`.

For each generated, rendered, next-generated sequence with valid timestamps,
`generated_to_real_ms` and `real_to_generated_ms` give the two display gaps.
`pair_imbalance_ms` measures their absolute difference. Inspect the tail of
`display_ms` as well as the median. `interp_gpu_ms` covers the interpolation
command buffer including its final display pass. It excludes the earlier
motion snapshot and scene capture. `projected` counts projected frames
with valid GPU timing, so a fallback to MetalFX is visible in the report.

`fg_us` and `real_us` measure drawable acquisition. `cb_us`, `rc_us` and
`free_us` accumulate CPU time for command buffer commits, residency commits
and handle releases. Concurrent operations can overlap and counters may
straddle a tick boundary. `pending` and `peak` track outstanding timed
command buffers. Shader translation overlap is elapsed wall time, not a
measurement of time blocked on compilation.

## Metal 4 live command path (macOS 26+)

- **`WINMAC_METAL4_CMD=1`** *(default `0`)*: Opts into the Metal 4 command
  submission path (`MTL4CommandQueue`, `MTL4CommandAllocator` ring,
  `MTL4CommandBuffer`, `MTL4ArgumentTable`, unified compute/blit/RT encoding,
  disjoint upload/blit barrier coalescing, and TBDR fragment-only render pass
  pipelining) on macOS 26+ Apple Silicon GPUs supporting `MTLGPUFamilyMetal4`.
  Automatically falls back to Metal 3 on older macOS or GPUs. Works with both
  Metal 3 and Metal 4 (`WINMAC_METAL_MTL4_COMPILER=1`) pipeline archives and
  preserves `WINMAC_FSR4=1` and `WINMAC_METALFX_FG=1` via shared-event
  synchronization. When combined with `WINMAC_METAL_GPU_TIMES=1..4`, uses
  pooled `MTL4CounterHeap` timestamp heaps feeding the same per-stage summary.
- **`WINMAC_MTL4_TBDR_PIPE`** *(default `1`)*: Fragment-only `MTLFence`
  pipelining between consecutive render passes (`0` forces full render-stage
  waits).
- **`WINMAC_MTL4_BLIT_COALESCE`** *(default `1`)*: Coalesces disjoint buffer
  and texture blit barriers (`0` disables, `1` uses 64×64 tile-rounded texture
  regions, `2` uses exact texture boxes).
- **`WINMAC_MTL4_HALT_ON_FAULT`** *(default `1`)*: Halts further Metal 4
  submissions on fatal GPU faults (`AccessRevoked` / `iogpu=11`) or repeated
  timeouts (3 in 15 s) to protect WindowServer.
- **`WINMAC_MTL4_WAIT_SECS`** *(default `20`, range `6`–`60`)*: Bounded wait
  before tripping the Metal 4 halt breaker on a stalled ring slot.
- **`WINMAC_MTL4_MESH_WAR`** *(default `1`)*: Toggles an unused mesh/object
  argument-table slot before mesh draws to work around macOS 26 dirty-tracking
  issues.
- **`WINMAC_MTL4_RT_SPLIT`** *(default `0`, disabled)*: Optionally splits
  compute encoders after N indirect compute dispatches to aid debugging
  long-running IOGPU command buffers.
- **`WINMAC_MTL4_FX`** *(default `1` when `WINMAC_METAL4_CMD=1`)*: Encodes
  `MTL4FXTemporalScaler`, `MTL4FXSpatialScaler`, and
  `MTL4FXFrameInterpolator` inline on the Metal 4 command queue (eliminating
  cross-queue handoffs during upscaling and presentation, while keeping
  `WINMAC_FSR4=1` on its shared-event Metal 3 bridge). Set `WINMAC_MTL4_FX=0`
  to force the Metal 3 MetalFX fallback for A/B testing. Not measured on any Apple family yet.
- **`WINMAC_MTL4_QUEUE_RECOVERY`** *(default `1` when `WINMAC_METAL4_CMD=1`)*:
  Replaces a Metal 4 command queue (`mtl4_queue` or `mtl4_disp_queue`) with a
  fresh `MTL4CommandQueue` on the same device when macOS revokes it, hits
  repeated timeouts, or silently ignores submitted work while advancing fences
  (capped at 32 replacements before falling back to the halt breaker). Adapted
  from earlier GPL-3.0-or-later projects (see NOTICE). Set `0`
  to disable queue replacement and keep the immediate halt breaker. Not measured on any Apple family yet.
- **`WINMAC_MTL4_GPU_TRAIL`** *(default `1` when `WINMAC_METAL4_CMD=1`)*:
  Stamps a lightweight GPU breadcrumb serial at the end of each Metal 4
  submission and keeps a 64-entry ring of bound pipeline handles and
  draw/dispatch/RT counts so any fault or silent queue skip logs the first
  uncompleted submission. After the first 16 error reports, the first fault on
  each replacement command or display queue can still print a diagnostic. Trail
  dumps retain their half-second rate limit. Set `0` to disable the trail and
  the extra reports. Applies to all Apple families using Metal 4. Synthetic
  replacement faults tested on M2 Max (Apple family 8) only.
- **`WINMAC_MTL4_TEST_QUEUE_REPLACE`** *(default `0`, test-only)*: When set to
  a positive submission count `N`, forces a live `MTL4CommandQueue`
  replacement once `last_serial >= N` and probes the replacement queue.
- **Note on `WINMAC_METAL_GPU_TIMES` with `WINMAC_METAL4_CMD=1`:** Metal 4
  `MTL4CounterHeap` timestamps (`writeTimestampIntoHeap:`) drain prior GPU work
  in the command buffer; use `WINMAC_METAL_GPU_TIMES=1..4` for pass attribution
  and leave it off (`0`) when benchmarking frame rate.



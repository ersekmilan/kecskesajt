# WinMac

![WinMac: a program window above the layers WinMac, Wine with D3DMetal, Metal and Apple Silicon](docs/images/banner.svg)

[![License: GPL-3.0-or-later](https://img.shields.io/badge/license-GPL--3.0--or--later-blue.svg)](LICENSE)
[![Join the WinMac community on Fluxer](https://img.shields.io/badge/Fluxer-join%20the%20community-5865F2)](https://fluxer.gg/z1ZmC3sG)

**WinMac** is a compatibility layer that runs an Xbox Series title on Apple Silicon Macs, from files you supply. The layer is a Windows program that runs under CrossOver Wine (x86-64 code through Rosetta 2). GPU work goes through WinMac's own **native Metal backend** (with the title's own ray-traced lighting, run as compute, or on Metal's ray-tracing hardware with bundled shaders), or through Apple's D3DMetal.

**This repository contains no game files, code or assets.** You need your own copy of the title. WinMac is not affiliated with or endorsed by any developer, publisher or platform holder. See [NOTICE](NOTICE).

---

## Documentation

| Guide | What it covers |
|---|---|
| **[Tuning guide](docs/tuning.md)** | Every setting worth changing before and during play: the F10 menu, `settings.ini`, rays, memory presets, the frame-rate counter |
| **[Mac reference](docs/macos.md)** | Controls, game controllers, Wine patches, Metal and Rosetta problems and the switches that fix them |
| **[Native ARM64 (optional)](docs/macos-arm64.md)** | Guided setup (`tools/macos/setup-arm64.sh`) for running natively on ARM64 Wine 12 + ARM64EC (CrossArchitecture.framework or FEX) on macOS 27+ |
| **[Architecture](docs/architecture.md)** | How the loader, runtime, GPU layer and shader translator fit together |
| **[Asset policy](docs/asset-policy.md)** | What may and may not be committed |
| **[Developing](DEVELOPING.md) / [Contributing](CONTRIBUTING.md)** | Building, tests, the rules for a change |

---

## Requirements

- Apple Silicon Mac (M1 or newer), macOS 15 or newer. Measured mostly on a Mac mini M5 Pro with 24 GB.
- Rosetta 2 (`softwareupdate --install-rosetta`), the Xcode command line tools and [Homebrew](https://brew.sh).
- About 15 GB of free disk space. The first `./setup.sh` run takes about an hour.
- Apple's **Game Porting Toolkit 4.0 beta 3 or newer** (the `.dmg`, left unopened in `~/Downloads`).
- An `x86_64-w64-mingw32` C compiler for the Windows side of the Metal bridge (`brew install mingw-w64`, or llvm-mingw).
- Your own copy of the title, in its original folder layout.

## Start with the macOS launcher

[Download WinMac for Apple Silicon](https://github.com/sahib453/WinMac/releases/latest). Choose the **WinMac-v…-macOS-arm64.zip** asset for the prebuilt launcher. GitHub’s automatic source archives only include the source files. Read **START HERE.txt** after extracting the ZIP.

If your download includes **WinMac.app**, extract the whole folder to a writable location and keep the app beside `setup.sh`. A source checkout can build the app first with **Build Launcher.command** once the Xcode Command Line Tools are installed.

WinMac checks GitHub for a newer stable release when it opens. If GitHub doesn’t answer, it checks the Radicle mirror and installs only a release signed by the maintainer, after building the launcher on your Mac (a few minutes). Choose **Update & Restart** to download and verify the release, update the launcher and sources, and rebuild the Metal bridge if installed. Finish setup or stop the game first. **Later** dismisses the offer. To retry, use **WinMac → Check for Updates…**. If the shader translator changed, expect another shader warm-up on the next game start.

Updates keep your settings, Wine prefix, saves and logs. Saves, F10 settings and controls are in one **saves folder** outside every Wine prefix (`~/Library/Application Support/WinMac/Saves`), shared by Rosetta 2 and Native ARM64 Wine. **System → Saves** shows it and moves it to another folder; the first start brings in the saves already in your Wine prefixes and leaves those copies in place. When two copies differ, the newest saves are used and the other copy is kept in the folder's `Backups`. To keep saves inside the Wine prefix instead, set `WINMAC_SAVES_FOLDER=0`. ZIP installations keep replaced files in a hidden `.winmac-backup-*` folder. Git checkouts update only when tracked files are clean and the current branch can fast-forward to the release tag.

**If macOS cannot verify the developer**, open WinMac.app once and dismiss the warning. This preview is not notarized. Only proceed if you trust the source and are confident the files are intact. Go to **Apple menu → System Settings → Privacy & Security → Security**, find WinMac and click **Open Anyway**. Authenticate if asked and confirm **Open**. This creates an exception for WinMac. If macOS reports malware or damage, stop. See [Apple’s guidance](https://support.apple.com/en-us/102445) and [START HERE.txt](START%20HERE.txt).

WinMac.app always uses native Metal. Apple’s Game Porting Toolkit supplies required shader tools. On a fresh installation the **System** page guides you through Rosetta, Xcode Command Line Tools and Homebrew. Download the **Game Porting Toolkit** disk image yourself from Apple and select it with **Choose .dmg**. Click **Run setup** to review the installation before approving it. Keep the launcher open and follow progress under **Session**. Setup saves a log in `bench-logs/`. If a step fails, fix the problem and run setup again from **System**.

Once setup finishes, choose your own game’s `.exe` under **Play**. Start with Series S. Series X is untested. On native Metal, press **F10** or **fn + F10** in game for quick settings. Read step 5 below before the first launch.

## Quick start

1. **Get Apple's Game Porting Toolkit** `.dmg` from [developer.apple.com](https://developer.apple.com/games/game-porting-toolkit/) (any Apple account) into `~/Downloads`.
2. **Build everything**: Wine, D3DMetal, WinMac and the Metal bridge. About an hour the first time; finished steps are skipped when you run it again.
   ```bash
   ./setup.sh
   ```
3. **Open WinMac.app** in the WinMac folder. Choose your own game’s `.exe` outside the repository, review the launch options and click **Play game**. If the executable is in a subfolder, select the main game folder under **System**. Skip to step 5 for the first start.

   Already set up? Double-click **Build Launcher.command** in Finder to build or update the app by itself. Keep the app beside `setup.sh`. You can drag it to the Dock. It saves your choices locally, passes the game folder directly to Wine and leaves `winmac.toml` alone. **Default** follows the launch scripts and game settings. **Advanced** lists extra switches from the scripts and guides. **Session** shows recent output and a copyable command. Turn on logging under **Play** to keep the full log in `bench-logs/`.

   **For command-line play**, setup makes `winmac.toml` from `winmac.example.toml`: set `game_dir` in it to your game folder (outside this repository). `tools/macos/winmac.sh config` shows what was read.
   The patches WinMac places in the title's code (the streaming pager, mip streaming, the recording threads, the lookup guard and others) take their offsets from tables built in for the supported build; every patch compares the bytes it replaces first, so another build is left as it is. A **title profile** (a TOML file of those offsets, `crates/winmac-core/src/profile.rs`) takes their place where it has a section, You need none to play. Name one with `title_profile` in `winmac.toml` (or `WINMAC_TITLE_PROFILE`), or put it in `<data_dir>/profiles/`; the start-up line `title profile` says whether it was found and matches your executable, and each patch's line says `from the profile` or `built in`.
4. **Play on the native Metal backend** with the measured defaults:
   ```bash
   tools/macos/repro-native.sh "/path/to/<title executable>.exe"
   ```
   Or keep a log of the session in `bench-logs/<name>.log`:
   ```bash
   WINMAC_GAME_EXE="/path/to/<title executable>.exe" tools/macos/play-logged.sh mysession
   ```
5. **Wait for shader preparation.** On the first native Metal launch, WinMac translates the shader pack before starting the game automatically. This can take several minutes. Subsequent launches reuse the cache. Metal builds pipelines as you play, so new effects can still cause short pauses.

Using an AI agent? Point it at [AGENTS.md](AGENTS.md): it has the setup, the run command, the defaults and what to tell you about the first run.

`tools/macos/play-main-mac.sh "<title executable>"` alone runs the D3DMetal path, which has no Metal ray tracing.

---

## Shader preparation

The launcher’s **Shader cache** setting defaults to **Automatic**. WinMac reads
`shaders.rpf` beside the executable when needed. It skips the scan after a successful
pass for the same pack revision, translator and translation settings. A missing
pack or failed automatic pass falls back to in-game translation. Unsupported
shaders and runtime variants may still need work during play.

| Setting | Environment | Behavior |
|---|---|---|
| Automatic | `WINMAC_PREWARM=auto` | Prepare when needed, then launch |
| Rescan before launch | `WINMAC_PREWARM=1` | Recheck the pack even if already prepared |
| Prepare only | `WINMAC_PREWARM=only` | Recheck the pack and exit before gameplay |
| Off | `WINMAC_PREWARM=0` | Skip preparation and use existing cache entries |

To prepare shaders separately, use the same graphics settings as for play.

```sh
WINMAC_PREWARM=only tools/macos/repro-native.sh "/path/to/game.exe"
```

Closing the progress window leaves preparation running. `WINMAC_PREWARM_WINDOW=0`
hides it. `WINMAC_PREWARM_JOBS` sets the worker count (default 4). The launcher
leaves Metal pipeline creation to gameplay.

When updating an existing build, rebuild the bridge for ABI 32 before running.

```sh
sh tools/macos/metal-bridge.sh target/metal "$(brew --prefix)/bin/x86_64-w64-mingw32-gcc"
```

## Tune before you play

Everything below has a working default; change it only if your Mac or your taste differs. Full details: **[docs/tuning.md](docs/tuning.md)**.

| What | How | Default |
|---|---|---|
| **Settings menu over the game** | **F10** (fn+F10 on a Mac keyboard), or a pad's **View + Menu** together | on (`WINMAC_SETTINGS_MENU=0` turns it off) |
| **Ray-traced lighting** | `RAYS=compute` before the launcher: the title's own ray programs, eight built-in compute helpers. See [Lighting modes](#lighting-modes) for every mode, its command and which to choose | off: the stand-in lighting |
| **Aspect ratio** (native Metal) | **Graphics → Aspect ratio** in WinMac.app. Select **Stretch to fill** or set `WINMAC_METAL_ASPECT_16_9=0` to use the whole screen. | Fit 16:9 with black bars where needed |
| **Render quality** | **Graphics → Render quality** or `WINMAC_UPSCALER_MODE=quality` for the game’s original render size | Balanced (58%) |
| **Output size** | `WINMAC_OUTPUT=1280x720` (or `1664x936`) | the title's own, 1920x1080 |
| **Frame generation** | F10 > Frame generation (MetalFX, macOS 26 or newer), or `WINMAC_METALFX_FG=0` | on |
| **Mouse look** | Click the window to capture the mouse; **F6** or **Option+Esc** releases it. F10 > Mouse look speed | on |
| **Frame-rate counter** | F10 > Frame-rate counter, or `WINMAC_METAL_FPS_OVERLAY=0` | on |
| **16 GB Macs** | `WINMAC_SET=16gb` before the launcher | Macs with 32 GB or less get a Metal budget of 45 % of memory automatically |

Examples:

```bash
# Keep 16:9 in fullscreen and windowed mode (default)
WINMAC_METAL_ASPECT_16_9=1 tools/macos/repro-native.sh "/path/to/<title executable>.exe"

# Stretch the image to fill the entire window or screen
WINMAC_METAL_ASPECT_16_9=0 tools/macos/repro-native.sh "/path/to/<title executable>.exe"

# A 16 GB Mac:
WINMAC_SET=16gb tools/macos/repro-native.sh "/path/to/<title executable>.exe"
```

A `WINMAC_*` variable you set before a launcher wins over the launcher's default. Every F10 change is saved at once to `settings.ini` beside your saves and is read again at the next start; an option set there (not `default`) wins over its `WINMAC_*` variable.

## Lighting modes

**Hardware ray tracing with balanced rendering.** Replace the example path with the executable from your own copy.

```bash
RAYS=1 WINMAC_UPSCALER_MODE=balanced tools/macos/repro-native.sh "/path/to/<title executable>.exe"
```

This keeps 1920×1080 output and renders at 1120×624 internally. Fine details can look softer. Set `WINMAC_UPSCALER_MODE=quality` to restore the game’s render size.

The native Metal launchers take the lighting from `RAYS`, set in front of the command. Each line runs as written; put the path of your own copy's executable in place of `/path/to/<title executable>.exe`.

| Lighting | Command |
|---|---|
| **Stand-in lighting** (the default): the title's translated shaders with an even fill light in place of its rays; flat, above all at night | `tools/macos/repro-native.sh "/path/to/<title executable>.exe"` |
| **The title's own ray-traced lighting from its own programs** (`RAYS=compute`): lamps, headlamps and windows light their surroundings, with shadows and reflections. The title's structure builder and ray programs run as translated compute. No extra files are required | `RAYS=compute tools/macos/repro-native.sh "/path/to/<title executable>.exe"` |
| **Metal hardware ray tracing** (`RAYS=1`) translates the title's own ray programs to Metal ray queries over Metal acceleration structures. No shader files are needed. The first launch compiles shaders and may show missing effects. | `RAYS=1 tools/macos/repro-native.sh "/path/to/<title executable>.exe"` |
| **Experimental hybrid tracing** (`RAYS=hybrid`) runs one screen-probe pass in compute and keeps the remaining hardware replacements. It pays for both structure builders. | `RAYS=hybrid tools/macos/repro-native.sh "/path/to/<title executable>.exe"` |
| The stand-in lighting even with replacements in place | `RAYS=0 tools/macos/repro-native.sh "/path/to/<title executable>.exe"` |

**Hardware rays.** Run `RAYS=1` on the native Metal backend. Allow shader preparation to finish before measuring. The title's ray programs trace by their own translation (`WINMAC_RAY_QUERIES`, [tuning](docs/tuning.md)); the Series S profile is covered, the Series X profile only in part. To use replacement shaders of your own, give their folder: `WINMAC_SHADERS_DIR=/path/to/folder`, then run `tools/macos/winmac.sh --version` to compile them ([format](shaders/replace/README.md)). A folder given also selects hardware rays without `RAYS=1`.

**Your own shaders.** WinMac ships no title shaders. `WINMAC_SHADERS_DIR=/path/to/folder` gives a folder of [replacement shaders](shaders/replace/README.md) of your own: the build compiles it, `RAYS=1` takes its tracing replacements and `RAYS=compute` its eight compute helpers, where it has them.

```bash
tools/macos/winmac.sh --version
RAYS=compute tools/macos/repro-native.sh "/path/to/<title executable>.exe"
```

The build compiles the included sources locally. Set `WINMAC_COMPUTE_PACK=0` to compare with the translated shaders. An explicit `WINMAC_SHADER_REPLACE` list takes precedence. Both runs use `WINMAC_BVH_BRANCH=3` by default. Set it to `2` to restore the previous box test. See [tuning](docs/tuning.md) for profiling instructions.

In one nighttime comparison on a 24 GB M5 Pro at 1920×1080 output with frame generation off, the seven replaced passes visible in both timing windows took 1.71 ms per frame with the pack off and 1.18 ms with it on. Rendered FPS went from 18.88 to 19.25. A single comparison cannot establish a consistent FPS gain.

To keep a log in `bench-logs/<name>.log`, the same `RAYS` goes in front of `play-logged.sh`:

```bash
RAYS=compute WINMAC_GAME_EXE="/path/to/<title executable>.exe" tools/macos/play-logged.sh compute1
```

**Default resolution.** Series S outputs 1920×1080. On the supported build, the Mac launchers default to [Balanced (58%)](docs/tuning.md#balanced-rendering) in every lighting mode. At 1080p, MetalFX temporal scales 1120×624 up to the output size. Choose Quality for 1280×720 internal rendering. Other executable builds keep their original render size.

**FSR 4 (optional).** In WinMac.app, **System → FSR 4 upscaler → Install FSR 4** sets up AMD's FSR 4 upscaler through a community Metal port (about a minute, a 31 MB download); **Skip for now** puts it off, and the same panel installs it later. From a terminal, `sh tools/macos/fsr4/install.sh` does the same. It keeps thin things such as overhead wires whole while the camera moves, where MetalFX temporal breaks them into dashes. Once installed, WinMac.app uses FSR 4 Lite by default on every Apple Silicon Mac (**Graphics → Upscaler** lists the other FSR 4 models, two of them on the port's cheaper, lossy reduced grid, and MetalFX). M1 to M4 run slower kernels, so it costs more GPU time there than on M5: choose MetalFX temporal on that menu if the frame rate matters more. If FSR 4 cannot start, MetalFX temporal upscales. On the command line `WINMAC_FSR4=1` in front of a launcher turns it on. It works with frame generation and needs 1920×1080 output. See [tools/macos/fsr4/README.md](tools/macos/fsr4/README.md).

`WINMAC_OUTPUT=<width>x<height>` sets another output size, one of the title's display modes (1280x720, 1664x936 or 1920x1080 on the Series S profile, or the 16:10 sizes [below](#a-macbook-screen-with-no-black-bars-and-series-x-defaults-v014)), and the render size follows it (736×416 at 1280×720 with Balanced). It changes the title's code at load, at places built in for the supported build or named by a title profile's `[resolution]` ([docs/tuning.md](docs/tuning.md#output-size-winmac_output)); every place is compared first, so another build keeps its own size (`resolution not applied`). The first starts at a new size translate shaders again (here about 4,200 programs over two starts; the first of them stopped by itself once, the title's own hang check, so start it again).

```bash
RAYS=compute WINMAC_OUTPUT=1280x720 tools/macos/repro-native.sh "/path/to/<title executable>.exe"
```

Frame generation is the F10 menu's row (MetalFX, macOS 26 or newer); with that row at `default`, `WINMAC_METALFX_FG=0` turns it off.

**Compute lighting** changes translation settings and may trigger a separate shader preparation pass.

### Which to choose

On **Play → Lighting**, choose **No rays** for the highest expected frame rate at a given resolution. **Hardware rays** is the recommended speed option for ray tracing on supported GPUs. The launcher sets `RAYS=1 RAYS_PLUS=1` and uses the local replacement pack, ignoring conflicting shader list, folder and tracing overrides for this mode. **Compute rays** is the slower fallback without hardware ray queries. **Hybrid** is experimental. **Automatic** follows the launch scripts, normally fill lighting. Actual speeds vary by Mac and scene. The table below has no matched hardware measurement.

| You want | Use | Output (rendered) | Measured |
|---|---|---|---|
| **Balanced hardware rays at 1080p** | `RAYS=1 WINMAC_UPSCALER_MODE=balanced tools/macos/repro-native.sh "/path/to/<title executable>.exe"` | 1920×1080 (1120×624) | — |
| **Highest measured ray-traced FPS at 720p output** | `RAYS=compute WINMAC_OUTPUT=1280x720 WINMAC_UPSCALER_MODE=quality tools/macos/repro-native.sh "/path/to/<title executable>.exe"` | 1280x720 (853x480) | 24.5 fps (lowest 5 s window 24.1), GPU 40 ms a frame |
| **Ray-traced lighting, sharper**: `RAYS=compute` at the title's size | `RAYS=compute WINMAC_UPSCALER_MODE=quality tools/macos/repro-native.sh "/path/to/<title executable>.exe"` | 1920x1080 (1280x720) | 18.5 fps (lowest 16.2), GPU 53 ms |
| **Higher resolution and frame rate, no ray tracing**: the title's size + the stand-in lighting | `WINMAC_UPSCALER_MODE=quality tools/macos/repro-native.sh "/path/to/<title executable>.exe"` | 1920x1080 (1280x720) | 22.7 fps (lowest 21.0), GPU 42 ms |
| Metal hardware ray tracing | `RAYS=1 WINMAC_UPSCALER_MODE=quality tools/macos/repro-native.sh "/path/to/<title executable>.exe"` | 1920x1080 (1280x720) | — |

Frame generation (on by default, macOS 26) doubles the frames shown in every mode. The compute and stand-in measurements used a 24 GB M5 Pro, a stationary nighttime scene and frame generation off. They cover seconds 70–105 across three runs each at 1920×1080 and two warm runs at 1280×720. `RAYS=compute` is not yet tried driving, by day, indoors, in long sessions, with the Series X profile or measured with frame generation on.

---

## Known issues and fixes

Each entry says which Macs it applies to, by chip and Apple GPU family: M1 is family 7, M2 is family 8, M3 and M4 are family 9, M5 is family 10. `sysctl -n machdep.cpu.brand_string` prints your chip. A fix marked for another family may only cost you frame rate.

**If an AI agent is setting WinMac up for you:** it must read this section, find your chip, and tell you which entries apply to your Mac before the first start.

### Experimental road lighting

Applies to no verified Apple family yet. Target for testing is family 10 (M5 Pro).
For dark speckles on roads under headlights, try `WINMAC_ROAD_GRADIENTS=1` with the normal
`WINMAC_SHADER_CLEAN=1`. Off by default. Only matching pixel programs take explicit gradients
for four normal reads. The first run with each setting needs its own shader cache. Compare the
same road at night after warming each cache. Check markings and distant surfaces for shimmer
and blur. Remove the variable to revert. No frame-rate or visual result has been measured.

### Experimental frame pacing switches

Apple families 7–10. These experiments are off by default. No in-game measurements yet.
Restart after changing a switch and compare the same warm scene with frame generation off.

- For uneven texture preparation during streaming, try `WINMAC_METAL_DIRTY_BALANCE=1`.
  It estimates work from changed byte ranges. The extra planning can cost more than it saves.
- For periodic CPU spikes, try `WINMAC_METAL_TYPED_SWEEP=1`. This spreads typed buffer view
  cleanup over 30 frames. A memory governor request still visits every shard immediately.
- For repeated mip layouts, try `WINMAC_MIP_LAYOUT_REUSE=1`. It saves CPU work on the storage
  thread and keeps one small layout per shifted shape. Tested on Apple family 10 (M5 Pro) only,
  using synthetic inputs. It does not change draw distance or the texture budget.
- With hardware rays, `WINMAC_METAL_RT_PLACE_REUSE=1` reuses CPU scratch for matching
  top-level instances. Measured on Apple family 10 (M5 Pro) only with synthetic lists.
  This keeps the refit schedule, ray count and output resolution unchanged.
- With Metal 4 and hardware rays, `WINMAC_METAL_RT_DECODE_BATCH=1` groups independent
  geometry decodes. Tested on Apple family 10 (M5 Pro) only, with synthetic inputs.
  See [RT decode measurements](docs/tuning.md#metal-4-rt-decode-batching) for timings and limits.

### Coloured speckles on water, and fringes on edges in dark scenes

**Applies to:** seen on Apple family 10 (M5 Air, M5 Pro, M5 Max, with temporal upscaling) and on an M6; other families are not measured.

Two different things look alike here:

- **Specks, black blocks or holes on water**, next to anything standing in front of it (a shoreline, a pole, a figure), by day or night. Fixed by default since 21 Dec 2026 (`WINMAC_WATER_FIX`, #469). `WINMAC_WATER_FIX=0` brings the old picture back, for comparing.
- **Green or magenta fringes on object edges in dark scenes** that move with the camera (#356). Set `WINMAC_METALFX_TEMPORAL_CLAMP=1` (**WinMac.app:** under **Advanced**, type the name as a custom switch; **command line:** in front of the launcher). It is off by default. Testers report it removes the fringes with MetalFX temporal; with FSR 4 it is not confirmed yet.

### White haze from the top of the picture in indoor cutscenes (v0.1.15 and older)

**Applies to:** every Apple family, wherever the game puts black bars above and below the picture: in cutscenes, and when its own camera takes over after you stand still for a minute. The fix was checked on Apple families 9 (M4 Pro) and 10 (M5 Pro) only.

A soft white light came down from under the top bar, mostly on the right, and covered faces and walls (#385, #481). WinMac kept the black bars from writing their depth, so the fog behind them was worked out as open sky. The bars write it again by default. On an older version set `WINMAC_NO_DEPTH_WRITE=0` (**WinMac.app:** under **Advanced**, type the name as a custom switch; **command line:** in front of the launcher).

### Black squares at lamps by night, and small lamps that give no light

**Applies to:** every Apple family, as none has conservative rasterization. Played on Apple family 10 (M5 Pro) only.

Lamps lose their light in whole squares of the picture, which come and go as you move past, mostly at the foot of buildings; small and distant lamps may stay dark. Set `WINMAC_CONSERVATIVE_GRID=1` (**WinMac.app:** under **Advanced**, type the name as a custom switch; **command line:** in front of the launcher). It is off by default and cost about 1 fps on one drive by day (35.1 to 34.0, one start each).

### Faster defaults from 20 Dec 2026: what to switch off if something breaks

**Applies to:** every Apple family. Measured on family 10 (M5) and family 9 (M4 Max); families 7 and 8 (M1, M2) are not measured yet.

`main` turns on the faster shader translation, the Metal 4 command queue and pipeline compiler, and the barrier changes of #381 on every Mac (about 4 fps more on an M5 Pro at 1080p). The first start after updating prepares every shader again, which takes several minutes.

If you see new GPU errors, crashes at start, flickering or wrong colours, add these switches one group at a time (**WinMac.app:** under **Advanced**; **command line:** in front of the launcher) and tell us which group fixed it:

- Freezes of about 4 seconds with FSR 4 (#452): from v0.1.14 FSR 4 is encoded in line on the Metal 4 command queue, which removes the hand-off that stalled (measured on Apple family 10, M5 Pro: 40,499 frames without one; not yet confirmed on the 16 GB Mac it was reported on). If freezes come back, set `WINMAC_METAL4_CMD=0`. On v0.1.13 set `WINMAC_METAL4_CMD=0`, or choose MetalFX temporal.
- Far trees and buildings blinking for a frame, which came back with these defaults (v0.1.13): fixed in v0.1.14, where indirect compute dispatches go through the clamp again (seen and checked on Apple family 10, M5 Pro, only). On v0.1.13 set `WINMAC_METAL_DIRECT_INDIRECT_COMPUTE=0`. The **M4 Max Series X RT** preset still sets it to 1.
- Black or flickering surfaces after a cutscene or a new area (from 21 Dec 2026 render targets the title gave up are released, so memory no longer climbs across scenes; played on Apple family 10, M5 Pro, only): `WINMAC_METAL_TARGET_EVICT_ANY=0`.
- Dark specks around tyres, under the bumper or where things touch the ground, with `RAYS=1`: set `WINMAC_CONES_SMOOTH=1`. Applies to: Apple family 10 (M5), measured on an M5 Pro only; untested on other chips.
- Dark lines or black blocks around overhead wires, or wires drawn in front of things that should hide them (from 21 Dec 2026 power lines are drawn again at full resolution after the upscale, so they are no longer thin and broken; played on Apple family 10, M5 Pro, only): `WINMAC_WIRE_OVERLAY=0`.
- HDR10 (opt-in from 22 Dec 2026: **WinMac.app → Graphics → HDR (HDR10)**, or `WINMAC_HDR=1`; played on Apple family 10, M5 Pro, only): on a screen with HDR headroom the game renders HDR10. If the picture stops at the start screen (seen once in two launches), or looks too dark or bright, turn it off, or try `WINMAC_HDR_PAPER_WHITE=150` or `300`.
- **macOS 26 only:** the game ends at the start with `0xc0000094` in the log (#484, #516). The Metal 4 pipeline compiler is off by default there now; on v0.1.12 to v0.1.15 set `WINMAC_METAL_MTL4_COMPILER=0`. If it still ends, also try `WINMAC_METALFX_FG=0`. Reported on Apple family 9 (M3 Max, M4) and confirmed by one M4 user; not reproduced on macOS 27.
- **M3 or M4 (Apple family 9) on v0.1.16:** GPU errors with `iogpu=3` in the log, freezes of the game or the whole Mac (#663). Set `WINMAC_MTL4_ALIAS_VISIBILITY=0 WINMAC_NATIVE_ATOMICS=0 WINMAC_METAL_BUF_HEAP_MB=256`, the values of v0.1.15; later versions set them on this family. One M4 Max had no GPU error with them in 3 minutes; the cause is not known. Far scenery can blink without the first: `WINMAC_WAIT_FOR_CULL=1`.
- **After updating to v0.1.16**, "Prepare all pipelines" fails with `the library has ABI 38 and the caller 41`, or the game starts at a few fps with scrambled or missing parts while it makes thousands of pipelines (every Apple family, #664): quit the game, run `rm -f target/metal*/arm64-unix/winmac_metal.dylib` and then `./setup.sh` in the WinMac folder, and prepare all pipelines again. Later versions repair it by themselves.
- **M6:** freezes of 4 s again and again with FSR 4 (#517): `WINMAC_METAL_PRESENT_FILTER=linear`. Later versions set it on the M6. Seen on one 16 GB M6.
- Hair missing, or holes in leaves and fences, on M5 or later: `WINMAC_NATIVE_ATOMICS=0` (from 22 Dec 2026 they are drawn with the GPU's own 64-bit atomics, which ends the freezes of about 0.4 s when a crowd loads in; measured on Apple family 10, M5 Pro, only).
- M1 or M2 crashes or GPU faults: `WINMAC_METAL_BOUNDS=1`, then `WINMAC_METAL4_CMD=0 WINMAC_METAL_MTL4_COMPILER=0`.
- Flicker, missing shadows or reflections: `WINMAC_METAL_BARRIER_FILTER=0 WINMAC_METAL_SCOPED_BARRIERS=0 WINMAC_METAL_SERIAL_COMPUTE=1`.
- Wrong colours, black spots or NaN-looking pixels: `WINMAC_DXIL_FAST_MATH=0 WINMAC_FAST_LEGACY_MUL=0 WINMAC_FAST_MATH=0`.

### A MacBook screen with no black bars, and Series X defaults (v0.1.14)

**Applies to:** every Apple family. Played on family 10 (M5 Pro) only; not checked on families 7, 8 and 9.

- **16:10 output.** In **WinMac.app** choose **Output size → 1728 × 1080** (or `WINMAC_OUTPUT=1728x1080`): the picture fills a MacBook screen, with FSR 4 or MetalFX and frame generation as at 1920 × 1080. **2304 × 1440** gives a sharper picture on both console profiles; on Series S set **Render quality** to **44%** with it, which renders about as much as 1728 × 1080 does at Balanced. Loading-screen art is cut a little at the sides at these sizes. `WINMAC_UPSCALER=own` gives the title's own upscaler back (no FSR 4 or frame generation).
- **Series X profile.** Its menus and HUD are now the right size below 3840 × 2160 by default (`WINMAC_VIRTUAL_4K_UI=0` turns that off), and it takes MetalFX or FSR 4 with frame generation by default (`WINMAC_UPSCALER=own` turns that off). Series X is still heavy: about 24 to 27 fps at 2560 × 1440 on a 24 GB M5 Pro, close to that Mac's memory limit.
- **FSR 4 above 1920 × 1080** needs the FSR 4 Lite model's larger tier: install the FSR 4 component again (**System → FSR 4 upscaler**) if you installed it before v0.1.14. Until then MetalFX temporal upscales at those sizes. The full FSR 4 models run at 1920 × 1080 only.
- **Missing heads or faces right after shaders were prepared again** (#456): compute pipelines now get a wait allowance of their own.

### Solid power lines, and memory that stays down across scenes (v0.1.15)

**Applies to:** every Apple family. Played on family 10 (M5 Pro) only; not checked on families 7, 8 and 9.

- **Overhead wires.** Power lines were thin and broken (dotted against the sky) with MetalFX and FSR 4 alike: the title draws them with conservative rasterization, which Apple GPUs do not have. They are now drawn again at full output resolution right after the upscale, as solid, smooth lines. `WINMAC_WIRE_OVERLAY=0` turns it off.
- **Render targets after cutscenes and new areas** are released once the title gives them up, so memory no longer climbs from scene to scene. `WINMAC_METAL_TARGET_EVICT_ANY=0` turns it off.
- Fixes to Metal 4 residency, buffer overflows and releases, the texture census in the memory log, and opt-in memory switches (`WINMAC_DEPTH_TWIN_POOL`, `WINMAC_METAL_EVICT_IDLE_WRAPS`, `WINMAC_METAL_ASYNC_REAP`, see [docs/tuning.md](docs/tuning.md)).
- The bridges' interface changed (ABI 38): updating rebuilds them, as usual.

### Fewer freezes, faster shaders and cleaner generated frames (v0.1.16)

**Applies to:** every Apple family unless a line says otherwise. Played on family 10 (M5 Pro) only.

- **The first start prepares every shader again**, so it takes longer than usual. Updating also rebuilds the bridges (ABI 41) and brings Wine up to date with four new patches.
- **Faster shaders, same picture.** Apple families 9 and 10 (M3, M4, M5): 34.2 to 36.3 fps on an M4 Max. With `RAYS=1` on family 10, ray structures are also updated in place: 25.3 to 27.0 fps with both on an M5 Pro. `WINMAC_SHADER_CLEAN_PASSES=31` and `WINMAC_METAL_RT_TOP_REFIT=0` turn them off.
- **Frame generation** tears far less under and behind a moving car and at poles. Apple family 10 (M5) only; `WINMAC_METALFX_FG_SETTLE=0` turns it off.
- **Black patches on faces and necks** with the Series X profile at 2304 × 1440 and Quality are gone: that size now renders at 1552 × 970.
- **Native ARM64 setup** no longer stops with `Undefined symbols: _thread_set_x86_64_compat` where Xcode's SDK lacks that function (#649). Checked by linking only, not with the Xcode version it was reported on. Run the ARM64 setup again after updating.

### The game closes at the start on M1 and M2 (v0.1.10)

**Applies to:** Apple families 7 and 8 (M1 and M2, every variant), on v0.1.10 only. Families 9 and 10 (M3, M4, M5) are not affected.

After shader preparation the game closes, and the log ends with:

```
failed assertion `Texture Descriptor Validation
This device does not support ulong texture atomics, so MTLPixelFormatRG32Uint cannot be used with texture atomics
```

v0.1.10 asked Metal for a texture feature that M1 and M2 do not have, in the path that lets the title's render targets share GPU memory. It is fixed on `main` (#267; reports #298 and #362) and in every release after v0.1.10. In a source checkout, update with `git pull` and run `./setup.sh` again. The guard was confirmed in the game on M1 Max; no M2 has reported yet.

If you stay on v0.1.10, turn that sharing off. It uses about 1 GiB more GPU memory, so keep `WINMAC_SET=16gb` on a 16 GB Mac:

- **WinMac.app:** under **Advanced**, add the switch `WINMAC_METAL_ALIAS_SHARE` with the value `0`.
- **Command line:** put `WINMAC_METAL_ALIAS_SHARE=0` in front of the launcher:

  ```bash
  WINMAC_METAL_ALIAS_SHARE=0 tools/macos/repro-native.sh "/path/to/<title executable>.exe"
  ```

Take the switch out again once you have updated.

### Distant trees and buildings blink in and out

**Applies to:** Apple family 9 (reported on M3 Max and M4 Max). On family 10 (M5 Pro) the fix lowers the frame rate.

On some Macs (reported on M3 Max and M4 Max), far trees, forests and buildings vanish or appear for a single frame, about once a second, also when the camera is still. The fix is off by default because it lowers the frame rate on other Macs. Turn it on in one of these ways:

- **WinMac.app:** **World detail → Scenery flicker fix → On**.
- **Command line:** put `WINMAC_WAIT_FOR_CULL=1` in front of the launcher:

  ```bash
  WINMAC_WAIT_FOR_CULL=1 tools/macos/repro-native.sh "/path/to/<title executable>.exe"
  ```

- **v0.1.8 and older**, which do not have that switch: use `WINMAC_DRAIN_BEFORE=4fb41636` in the same place. It does the same thing.

What it costs: nothing measurable on an M3 Max (24.1 fps with it, 21 to 26 fps without). On a 24 GB M5 Pro with hardware rays, FSR 4 and frame generation at 1920x1080, it took the game from 25.1 fps to between 20.7 and 22.1 fps. If you do not see the blinking, leave it off.

### Sustained GPU load below 30 rendered fps

**Applies to Apple family 10, measured on M5 Pro only.** Other chips are untested.

For testing at 1920×1080 with balanced scaling, `WINMAC_FRAME_BUDGET=adaptive` lets the title change the internal size after sustained GPU load. Output and lighting stay the same. The smaller image is softer, and each switch stutters for about a quarter of a second while the title rebuilds targets. This experiment is off by default. Remove the variable to return to fixed scaling or use `WINMAC_FRAME_BUDGET=observe` for timing alone. See the [measurements and limitations](docs/metal-frame-budget.md).

### Black squares on water, or nearby foliage popping in and out

**Applies to:** measured on Apple family 10 (M5 Pro, 24 GB) only; other families are not tested.

With `WINMAC_METAL_CANONICAL_SPANS=1`, open water showed sharp black squares for a frame at a time, so the launchers leave that switch off. It was added to stop nearby foliage and geometry popping in and out. If you see that popping and no squares on water, put `WINMAC_METAL_CANONICAL_SPANS=1` in front of the launcher; if the squares appear, take it out again.

More symptoms and the switches for them: [tuning guide, "When something is wrong"](docs/tuning.md#8-when-something-is-wrong).

---

## Testing it yourself

Every command runs from the WinMac folder. Put your game's executable in a variable once (a macOS path; the launchers turn it into Wine's `Z:` path):

```bash
export GAME="/path/to/<title executable>.exe"
```

**1. Build and the tests.** The first command runs the platform-neutral tests on the Mac; the second builds for Windows and runs the tests of the app, the loader, the title tables and the profile reader under Wine; the third checks that nothing from the game is in the tree.

```bash
cargo test -p winmac-core -p winmac-loader -p winmac-game
```
```bash
tools/macos/test-wine.sh -p winmac -p winmac-loader -p winmac-game -p winmac-core
```
```bash
cargo xtask policy
```

**2. A load-only check (no game code runs).** `winmac run` without `--execute` maps the executable, places every patch that is switched on, prints one line for each and stops. Each line ends with `built in` (the table WinMac carries) or `from the profile`; a patch that does not find the bytes it expects says so and changes nothing.

```bash
WINMAC_GUARD_LOOKUP=1 WINMAC_MAPDATA_BUDGET=40 WINMAC_TIME_STEP_MAX=0.25 WINMAC_NO_HANG_WATCHDOG=1 WINMAC_OUTPUT=1280x720 tools/macos/winmac.sh run "$GAME" --console series-s
```

The same with your title profile (any path outside this repository), and with profiles turned off:

```bash
WINMAC_TITLE_PROFILE="/path/to/profile.toml" WINMAC_GUARD_LOOKUP=1 WINMAC_OUTPUT=1280x720 tools/macos/winmac.sh run "$GAME" --console series-s
```
```bash
WINMAC_TITLE_PROFILE=0 WINMAC_GUARD_LOOKUP=1 WINMAC_OUTPUT=1280x720 tools/macos/winmac.sh run "$GAME" --console series-s
```

The first line, `title profile`, says which profile was read and whether its BLAKE3 matches your executable (`none` and `not used: ...` say why not).

**3. Play, one command per lighting mode** (see [Lighting modes](#lighting-modes)). The patches the launcher turns on (the pager arena, mips on the card, 8 recording threads, the lookup guard, ...) take their tables as above.

| What | Command |
|---|---|
| The defaults: stand-in lighting, the title's size | `tools/macos/repro-native.sh "$GAME"` |
| Balanced hardware ray tracing | `RAYS=1 WINMAC_UPSCALER_MODE=balanced tools/macos/repro-native.sh "$GAME"` |
| Ray-traced lighting from the title's own programs | `RAYS=compute tools/macos/repro-native.sh "$GAME"` |
| The same at 1280x720 output (the fastest ray-traced setup) | `RAYS=compute WINMAC_OUTPUT=1280x720 tools/macos/repro-native.sh "$GAME"` |
| With your title profile in place of the built-in tables | `WINMAC_TITLE_PROFILE="/path/to/profile.toml" tools/macos/repro-native.sh "$GAME"` |
| With the built-in tables only (a profile in `<data_dir>/profiles/` ignored) | `WINMAC_TITLE_PROFILE=0 tools/macos/repro-native.sh "$GAME"` |

A new output size or lighting mode may trigger shader preparation before play.

**4. A logged run and its score.** The run's log goes to `bench-logs/<name>.log` (git-ignored); the score is the frame rate of its 5-second windows (minimum, low percentiles, median, mean, and the share at 20, 25 and 30 fps), and the start-up lines say which patch was placed and from where.

```bash
WINMAC_GAME_EXE="$GAME" tools/macos/play-logged.sh mytest
```
```bash
tools/macos/score-bench.sh bench-logs/mytest.log
```
```bash
grep -E "^(title profile|shader names|hang watchdog|heap reports|lookup guard|map budget|mips on card|pager arena|stream budget|time step|resolution)|recording threads" bench-logs/mytest.log
```

**5. An A/B of two settings**, for example your profile against the built-in tables, or the two ray-traced setups. Stand still (or drive the same street in the same vehicle) in both, with nothing else running on the Mac:

```bash
WINMAC_TITLE_PROFILE="/path/to/profile.toml" WINMAC_GAME_EXE="$GAME" tools/macos/play-logged.sh ab-profile
```
```bash
WINMAC_TITLE_PROFILE=0 WINMAC_GAME_EXE="$GAME" tools/macos/play-logged.sh ab-builtin
```
```bash
tools/macos/score-bench.sh bench-logs/ab-profile.log bench-logs/ab-builtin.log
```

---

## Controls (PC layout, the default)

W A S D move, mouse looks, left / right button shoot / aim, 1 to 8 pick from the weapon wheel, W / S drive. The full table and `controls.ini` are in [docs/macos.md](docs/macos.md#controls). F10 opens the settings menu.

Open **WinMac.app → Controls → View and edit…** to change keyboard, mouse and controller buttons. Save and restart the game. WASD drives while the arrow keys navigate the phone. Backspace sends B during gameplay and in menus. F6 or Option+Esc releases the mouse.

For the controls from before PR #21, select **Controls → Control layout → Xbox (pre-PR #21)** or set `WINMAC_KEYMAP=xbox`. This restores Xbox prompts, the fixed key layout, stick-based mouse look and F8 for mouse release. The separate Legacy layout remains available.

Pair a DualSense, DualShock 4, Xbox or other SDL-compatible pad with macOS. Select **Controls → Button prompts** for PlayStation, Xbox or Nintendo icons. See [Game controllers](docs/macos.md#game-controllers) for setup and troubleshooting.

On Metal, open **Controls** and choose **Configure…** next to **DualSense** under **Control layout**
for [native DualSense input and feedback](docs/dualsense.md) over USB or Bluetooth.
The experimental controller speaker and audio-based grip effects require USB.

---

## Repository layout

| Path | What it is |
|---|---|
| `apps/winmac` | The `winmac.exe` program: commands and the run loop |
| `crates/winmac-loader` | Maps and patches the title's image and starts it |
| `crates/winmac-hle` | The console runtime: system library stand-ins, input, memory, the settings file |
| `crates/winmac-gpu` | D3D12.X to PC D3D12, and the native Metal backend in `src/metal/` |
| `crates/winmac-shader` | The shader recompiler (console GPU shaders to DXIL and Metal) |
| `crates/winmac-formats` | Texture layouts and codecs |
| `crates/winmac-game` | Build identification, hooks and shader-pack formats |
| `crates/winmac-metal-host`, `crates/winmac-metal-proto` | The macOS side of the Metal bridge and its protocol |
| `shaders/replace` | The replacement shader format and the heap layout include. No title shaders |
| `tools/macos` | Setup, the Wine build and its patches, launchers, `metal-bridge.sh`, the test runner |

## Development

```bash
cargo test --workspace
tools/macos/test-wine.sh --workspace   # GPU tests, under Wine
```

One fix per commit, and new behaviour behind a `WINMAC_*` switch. See [DEVELOPING.md](DEVELOPING.md).

## Licence

GPL-3.0-or-later. See [LICENSE](LICENSE) and [NOTICE](NOTICE).

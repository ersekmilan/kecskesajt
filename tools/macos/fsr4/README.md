# Native FSR 4 for WinMac

This optional adapter encodes the **FSR 4.1.2 INT8 Lite** temporal upscaler.
Apple GPU family 10 (M5) runs it with Metal Performance Primitives; M1 to M4
run the same model through the port's slower simdgroup kernels. It uses the
community
[Metal port at v4.7](https://github.com/UzenUPoZiTiV4ik/fsr4-native-macos/releases/tag/crossover-v4.7),
which `install.sh` downloads, its
[v3.2](https://github.com/UzenUPoZiTiV4ik/fsr4-native-macos/tree/e9d12070dd9b81dc7ec1725368c71a4d3859a108),
which it downloaded before, or
[the native port at crossover-v4.8](https://github.com/pikandchute/fsr4-native-macos/tree/crossover-v4.8).
The adapter verifies each supported source tree separately. Each version
requires the matching graph revision: v3 for v3.2 and v5 for the other two.
AMD describes the upstream algorithm in
[FSR Upscaling](https://gpuopen.com/amd-fsr-upscaling/).
This is an experimental Apple Silicon integration. Image sharpening is
outside the adapter; frame generation stays MetalFX's.

## Install

```sh
sh tools/macos/fsr4/install.sh
```

In WinMac.app the same is **System → FSR 4 upscaler → Install FSR 4**, offered
once WinMac itself is set up. **Skip for now** puts it off; the panel keeps an
**Install** button, and **Reinstall** once it is there.

One command, safe to run again. It needs macOS 26 or newer, Xcode with the
Metal toolchain (`xcodebuild -downloadComponent MetalToolchain`), Python 3,
Rosetta and a finished `./setup.sh`. It

1. downloads `fsr4-mac-v4.7-crossover.zip` from the port's
   [v4.7 release](https://github.com/UzenUPoZiTiV4ik/fsr4-native-macos/releases/tag/crossover-v4.7)
   (31 MB, checked against its SHA-256) into
   `~/Library/Application Support/WinMac/fsr4-native-macos-v4.7`, or the folder
   `WINMAC_FSR4_ROOT` names. That release carries the model data;
2. compiles the graphs and native weights for every mode below with the
   port's own tools, inside that folder (about a minute);
3. runs `smoke.sh` for each mode on this Mac's GPU;
4. builds the bridge with the adapter into `target/metal-fsr4`
   (`WINMAC_BUILD_FSR4=1 tools/macos/metal-bridge.sh`). The regular bridge in
   `target/metal` is not touched and needs none of this.

If every model fails its check the script stops with the reason and builds
no bridge, so what was installed before stays as it was.

### An install from before (the port's v3.2)

The script downloaded the port's v3.2 release until WinMac moved to v4.7, at
first into `~/Library/Application Support/fsr4-native-macos`, which is where
the port's own app (FSR 4 for CrossOver) keeps its files too. Such an install
keeps working with nothing to do: the adapter still builds against v3.2, an
update of WinMac builds the bridge again against the same folder, and the five
modes it had are the ones it has. Only the two reduced-grid modes need v4.7.

Running the script again (or **Reinstall** in WinMac.app) is the whole move to
v4.7: it downloads the release into WinMac's own folder above and builds the
bridge against it. The older folder is left where it is, since it may be the
port's app's. `WINMAC_FSR4_PORT=3.2 sh tools/macos/fsr4/install.sh` installs
or keeps v3.2 instead, which is the way back.

Keep the runtime folder where it is: the graphs name it by its full path, and
the bridge reads its `src` and `build` at run time. The script notes the folder
in `target/metal-fsr4/fsr4-root`, where the launchers and the updater read it;
a `WINMAC_FSR4_ROOT` in front of a launcher still wins. No installer of the port
runs and no subprocess is started from the game.

## Running the game with it

```sh
WINMAC_FSR4=1 tools/macos/repro-native.sh "/path/to/<the game's executable>.exe"
```

`repro-native.sh` picks `target/metal-fsr4` when `WINMAC_FSR4` is `1` or `412`
and that bridge is built. Frame generation keeps its usual setting: it takes
the same depth and motion as before and FSR 4's picture, and has been played
that way on a 24 GB M5 Pro. Without
the bridge it says so and MetalFX temporal upscales as before. An explicit
`BRIDGE_DIR` or `WINMAC_METAL_DLL` still wins.

WinMac.app asks for FSR 4 Lite by default on every Apple Silicon Mac, so it is
used as soon as it is installed; **Graphics → Upscaler** lists the modes below
and the MetalFX choices. M1 to M4 run it on the port's slower kernels, so it
costs more GPU time there than on M5, and the launcher says so: choose MetalFX
temporal on that menu if the frame rate matters more. If FSR 4 cannot start,
MetalFX temporal upscales.

FSR 4 takes MetalFX temporal's place on the title's own FidelityFX upscale,
with the same color, depth, motion and jitter, at whatever render size is set
(`WINMAC_UPSCALER_MODE`; Balanced by default). The graphs are for 1920 × 1080
output; the Lite model also gets its 2160 tier, for outputs above that (2304 × 1440
on either console profile; the Series X profile at 2560 × 1440 with `WINMAC_UPSCALER=metalfx`: seen running on
an M5 Pro, Apple family 10, at 1484 × 834 to 2560 × 1440; the full models fall
back to MetalFX temporal there). A run that uses it logs `winmac_metal: first FSR 4 frame encoded
<render size> -> 1920x1080`; a frame the adapter refuses logs
`winmac_fsr4: fallback (<reason>)` and MetalFX temporal upscales it.

### Modes (`WINMAC_FSR4_MODE`)

| Mode | In WinMac.app | What runs |
|---|---|---|
| `lite` (default) | FSR 4 Lite | FSR 4.1.2 INT8 Lite |
| `lite-pixfix` | FSR 4 Lite + pixel fix | The same with the port's pixelization fix: a wider filter where history is rejected |
| `full` | FSR 4.1.1 full model | The larger FSR 4.1.1 network with the port's fast pre and post math |
| `full-exact` | FSR 4.1.1 full, exact math | The same network with exact math |
| `full-lossy` | FSR 4.1.1 full, lossy | The 4.1.1 network with the port's lossy coefficients, which runs it on fewer frames |
| `lite-rg` | FSR 4 Lite, reduced grid | The Lite network on the port's reduced grid (its Beta 3): a coarser grid every frame and the port's own final pass. Needs the v4.7 release |
| `full-rg` | FSR 4.1.1 full, reduced grid | The 4.1.1 network on the reduced grid. Needs the v4.7 release |

With the port's v3.2 release, the first five passed `smoke.sh` and encoded the
game's frames at 1120 × 624 to 1920 × 1080 on a 24 GB M5 Pro with no fallback
and no GPU error. Their pictures and speeds have not been compared; in those
short starts Lite held about 29 to 30 fps and the full models 26 to 29. The
port's other profiles (Lite Lossy, Lossy 2) need weights it downloads
separately and are not set up.

With the v4.7 release all seven pass `smoke.sh` on that Mac (1280 × 720 to
1920 × 1080, synthetic frames). **None of them has been run in the game with
v4.7 yet**, on any Mac, and the simdgroup kernels of M1 to M4 have not been
run with it at all. The reduced grid is lossy and the port calls it a beta:
it runs the network on fewer cells than the picture has (1400 × 784 for Lite
and 1280 × 720 for the full model at 1920 × 1080) and never skips a frame
here. The port measured 1.75 ms a frame for it against 2.14 ms for Lite on an
M5 at 720p to 1080p; that is its figure for its own benchmark, not one from
the game. An install of v3.2 refuses both modes with
`winmac_fsr4: fallback (unknown WINMAC_FSR4_MODE ...)` and MetalFX temporal
upscales.

What Lite does to the picture, from play on that Mac at Balanced: overhead
wires stay whole while the camera moves, where MetalFX temporal breaks them
into dashes (each 1120 × 624 frame holds well under half of a wire). It draws
them thinner than MetalFX does.

The pikandchute crossover-v4.8 port, which `build.sh` also recognises, and a
Series X route to this path are not set up here.

The smoke test requires both graphs
`build/fsr412_1080_di1_lm1_jm0_cs0_ae0_o1_up0_pc1_v3` and
`build/fsr412_1080_di1_lm1_jm0_cs0_ae1_o1_up0_pc1_v3`, the native weights and
parameters in `build/fsr412_native_1080`, and the initializer recorded in
`bindings.json`. Its absolute path must resolve. A game needs its own matching
variant for the output tier, depth convention, motion-vector flags and exposure.
Metal compiles helper and neural shaders on the first frame and verifies the
MPP layout. That first frame can stall. Incomplete caches, invalid inputs or an
unsupported GPU return zero so the caller can use its existing scaler. An
asynchronous GPU failure disables this adapter for subsequent frames.

## Temporal contract

`build.sh ROOT OUTPUT.o` generates `winmac_fsr4.h` beside the object.
Link with libc++, Foundation, Metal and MetalFX. Both entry points encode
onto a retained, uncommitted command buffer. The caller submits it and
preserves queue order. Provide a fence if the bridge uses untracked textures.

* `winmac_fsr4_encode` takes the already configured MetalFX scaler and WinMac
  flags. A reactive mask requests the original path to preserve its effect.
* `winmac_fsr4_encode_frame` takes a stable stream identity, source textures
  and explicit metadata. Supply linear scene color before temporal filtering
  and before the HUD, matching depth with the correct reversed-Z flag, and
  signed motion vectors. The tested inputs are RGBA16Float, R32Float and
  RG16Float. Use a separate shader-writable RGBA16Float output. All textures
  are single-sample 2D with active content at the origin.
* Scaled motion is previous position minus current position in pixels, with
  positive Y down. Supply the actual projection jitter in input pixels,
  independently of whether it is present in motion. Pass the correct
  pre-exposure and either a 1×1 exposure texture, automatic exposure, or
  neutral exposure if the scene uses unity. The tested graphs use
  render-resolution motion without jitter, reversed depth and either manual
  or automatic exposure. When the game requests automatic exposure the
  adapter ignores the fallback's neutral 1×1 texture.
* The adapter stages floating-point HDR color in the runtime's region copy.
  An integer exponent check replaces non-finite channels with zero before
  exposure reduction and history updates. The original texture is read-only.
  RGBA16Float input uses RGBA16Float scratch. Other floating-point inputs
  use RGBA32Float. The same fence and barriers cover the region copy.
* Set reset for a camera cut. Call `winmac_fsr4_invalidate()` when a frame is
  skipped. Reset the original scaler's history when returning to it. One
  temporal stream is cached at a time.

An existing spatial upscale draw and its dimensions alone cannot establish
the temporal inputs. Verify depth, velocity, jitter and exposure at the scene
resolve before adding any draw-specific dispatch. The wrapper only processes
frames explicitly submitted by the bridge. Check for an encoded variant
ending in `int8-mpp` (M5) or `int8-simd` (M1 to M4) and a successful command
completion when testing a title.

## Test coverage

On an Apple M5 Pro, the synthetic test produced six finite 1920×1080 outputs
from a 1280×720 input with dark and bright reference patches. Two direct
frames exercise a reset followed by history with alternating jitter. A third
uses the bridge's MetalFX entry with a separate stream. A fourth exercises
the automatic exposure graph (`ae1`) requested by the game, even when the
fallback uses a unit exposure texture. The fifth injects a pixel with
infinities and a NaN and verifies that the input is unchanged. The sixth
checks the following frame with history. The probe checks both patches and
initializes the destination to NaNs before each dispatch.
With the port's v3.2 release, the first five modes also pass it on an Apple M3
Max with the simdgroup kernels.
There, 1120×624 to 1920×1080 took 2.1 ms of GPU time a frame with Lite and 3.9
to 4.3 ms with the full models, against 0.4 ms for MetalFX temporal. M1, M2 and
M4 have not been run; expect more on chips with fewer GPU cores.
Deliberately invalid requests log fallback messages. A successful run ends in
`PASS`. The functional test establishes neither in-game routing nor a speedup.

## Provenance

The port's [runtime header](https://github.com/UzenUPoZiTiV4ik/fsr4-native-macos/blob/e9d12070dd9b81dc7ec1725368c71a4d3859a108/src/fsr411_runtime.h)
and [Lite session loader](https://github.com/UzenUPoZiTiV4ik/fsr4-native-macos/blob/e9d12070dd9b81dc7ec1725368c71a4d3859a108/src/fsr412_session.inc)
carry MIT notices. Preserve applicable notices when distributing builds.
The `fsr411` namespace is shared by the port's 4.1.1 and 4.1.2 code. This
adapter explicitly selects the 4.1.2 Lite model and native backend.

The [upstream model importer](https://github.com/UzenUPoZiTiV4ik/fsr4-native-macos/blob/e9d12070dd9b81dc7ec1725368c71a4d3859a108/tools/fsr412_import_model.py)
identifies a separate AMD driver data source. The runtime verifies the
27,392-byte common Lite initializer against SHA-256
`4b9898da719dc2dca5dc45fd71dec5f80bdb9886a580fe3038af59efe637d55e`.
Check applicable rights separately for the driver data and generated graphs.
Keep the provider, weights, compiled shaders, generated objects and any game
content outside source control.

# Offline Metal replay

Use `tools/macos/frame-replay.sh` to generate a synthetic input, replay a
small set of Metal passes and compare the final output with the reference
stored in the file. The tool runs on macOS with the command line developer
tools and a Metal device. It builds `target/frame-replay` on first use.
It does not start Wine, a launcher or a game.

## Quick start

Run these commands from the checkout root. Use new paths outside the
checkout for fixtures, exported results and traces. Keep all captures local.

```sh
tool=tools/macos/frame-replay.sh
out=$(mktemp -d "${TMPDIR:-/tmp}/winmac-replay.XXXXXX")
"$tool" lighting "$out/light.wmf2"
"$tool" inspect "$out/light.wmf2"
"$tool" replay "$out/light.wmf2" 10 "$out/replay"
"$tool" compare-raise "$out/light.wmf2" 120 "$out/groups"
"$tool" profile-raise "$out/light.wmf2" 120 "$out/stages"
```

`inspect` checks metadata, dispatch descriptions and resource lengths
without creating a Metal device. The sample is a binary property list.
Use fixtures you generated locally. `replay` accepts 1 to 1,000 iterations
and defaults to 10. Omit the final directory to print results only.

## Fixtures

| Command | Format | Work covered |
| --- | --- | --- |
| `single` | V1 `.wmf1` | Present a single plane |
| `fixture` | V1 `.wmf1` | Present and check the frame generation guard |
| `lighting` | V2 `.wmf2` | Gather lighting and shade using cached depth |
| `reflection` | V2 `.wmf2` | Limit reflection history brightness with `ambient_hold` |
| `motion` | V2 `.wmf2` | Repair motion vectors with R32Float depth |
| `depth-motion` | V2 `.wmf2` | Reconstruct the depth plane of a depth/stencil texture for motion repair |

V1 exports PNGs. V2 exports raw output buffers and `report.json` with
the device, pass descriptions, GPU timing samples, median, P99 and final
output differences. `trace FILE NEW.gputrace` records a replay for Xcode
on devices supporting trace documents.

## Comparisons

- `compare` alternates the two lighting gather kernels. The recorded
  kernel determines success. Inspect the other kernel's differences in
  the report even when the command succeeds.
- `profile` times each V2 pass in a separate command buffer. Compare
  whole-chain times separately because submission boundaries differ.
- `compare-raise` keeps the gather kernel fixed and alternates 8×8 and
  16×48 shading groups. `profile-raise` measures the same pair by pass.
  Both variants must match. Set `WINMAC_REPLAY_WIDE_RAISE=1` when creating
  a lighting fixture to record 16×48 as its baseline.

V2 excludes one warm-up, alternates comparison order, and restores the
initial light texture before each iteration. It checks final outputs only.
Exit status 2 indicates a reference mismatch. Status 1 indicates an
input, device or execution error.

## Scope

Presentation and motion sources come from `tools/macos/metal-bridge.sh`.
The lighting fixture uses its own 96×54 grid and requires 32 SIMD lanes.
The wide variant also requires support for 768 threads in a 16×48 group.
These timings describe the fixture, not game FPS or the runtime's 160×90
lighting path. This tool does not load
[D3D12 replay](replay.md) directories.

## Capture one presentation frame

Rebuild the Metal bridge and set both variables in the launch environment.
Capture is off by default. Choose a positive frame number up to 4294967295
and an existing absolute directory outside the checkout.

```sh
export WINMAC_FRAME_DIR="$(mktemp -d)"
export WINMAC_FRAME_AT=120
```

After launching normally, wait for `frame saved` in the log. The writer
runs asynchronously and refuses to overwrite an existing file. Keep the
file local because it can contain rendered game content. Unset both
variables before the next launch to disable capture.

```sh
sample="$WINMAC_FRAME_DIR/frame-$WINMAC_FRAME_AT.wmf1"
tools/macos/frame-replay.sh inspect "$sample"
tools/macos/frame-replay.sh replay "$sample" 3
```

The V1 file includes the presented input and an offscreen reference
without overlays. If the interpolation guard ran without extra spatial
scaling, it also includes previous and intermediate colors, depth, motion
and a guard reference. Replay does not rerun MetalFX interpolation.
Unsupported textures and captures over the 256 MiB texture budget are
skipped. The extra copies and reference draws affect frame timing.

## Capture one motion snapshot

With MetalFX frame generation active on the rebuilt bridge, use a separate
launch to capture the depth and motion snapshot used for interpolation.
The feature is off by default. Set an existing absolute output directory
outside the checkout and a positive 32-bit frame number.

```sh
export WINMAC_FRAME_DIR="$(mktemp -d)"
export WINMAC_COMPUTE_AT=120
```

The presentation call for frame 119 opens the window for frame 120.
The first eligible snapshot in that window consumes the request. The
window follows presentation calls, so the number alone does not identify
a displayed image. If the pass never runs, no file is written.

Wait for `V2 saved` before reading the file. Existing files are preserved.
Keep captures local and unset `WINMAC_COMPUTE_AT` before the next launch.

```sh
sample="$WINMAC_FRAME_DIR/frame-$WINMAC_COMPUTE_AT-motion.wmf2"
tools/macos/frame-replay.sh inspect "$sample"
tools/macos/frame-replay.sh replay "$sample" 3
```

The V2 file contains the active input rectangle, snapshot constants,
dispatch dimensions and both output textures. Supported depth formats
are R32Float, Depth32Float and Depth32Float_Stencil8 (depth plane only).
Motion can be RG16Float, RG32Float or RGBA16Float. Both dimensions must
be at most 4096 and the area at most 4,194,304 pixels. Extra encoder
boundaries and GPU readbacks affect timing. Replay checks the snapshot
kernel only and does not run the MetalFX interpolator.

Run `tools/macos/tests/frame-replay.sh` on a compatible Mac with Python 3
to check fixture generation, replay, reference mismatches and invalid inputs.

## Matrix multiplication

Use the V2 matrix fixtures to compare dispatch overhead and numerical
results separately. The following commands generate synthetic inputs.
The fixed dispatch benchmark and converted pipeline need macOS 26 or
later. The aligned paths require 32-lane SIMD groups.

```sh
tool=tools/macos/frame-replay.sh
out=$(mktemp -d "${TMPDIR:-/tmp}/winmac-matrix.XXXXXX")
"$tool" matmul "$out/jobs.wmf2"
"$tool" compare-matmul "$out/jobs.wmf2" 100 "$out/jobs"
"$tool" matmul-layout "$out/layout.wmf2" 64 520 128
"$tool" inspect "$out/layout.wmf2"
"$tool" compare-matmul "$out/layout.wmf2" 100 "$out/layout"
```

`matmul` records 30 synthetic dispatches in five groups of six, with
FP16 inputs and FP32 outputs. Compare the reference, encoded, preset24
and tiled paths using both GPU and CPU encoding times.

`matmul-layout` takes M, K and N in that order, defaulting to 64, 520
and 128. All must be multiples of eight. M and N are limited to 256
and K to 1,536. Each K segment covers at most 256 elements. The tool
restores the same nonzero initial output before each run. `matmul-wide`
uses a wider range of input magnitudes to expose rounding differences.

The aligned comparison uses an explicit mixed-precision reference,
`half4` and SIMD matrix operations. Exit status 2 can be an expected
numerical difference. Inspect `report.json` for changed elements,
maximum absolute error, RMSE, nonfinite differences and guard integrity.
Use `replay` to run only the reference path.

### Optional local DXIL comparison

These commands require a matching local MatMul VSH2 file, an x86_64
Metal IR Converter, Rosetta on Apple Silicon and cached Cargo dependencies.
Set `WINMAC_MSC_LIB` if the converter is outside the checkout's Wine
installation. The helper checks the input size and SHA-256, rebuilds
the root signature, verifies the resulting DXIL fingerprint and removes
the temporary converted library on exit. No cache or converter is bundled.

```sh
"$tool" matmul-wide "$out/wide.wmf2" 64 1536 128
"$tool" compare-dxil "$cache" "$out/wide.wmf2" 100 "$out/dxil"
"$tool" compare-mixed "$cache" "$out/wide.wmf2" 100 "$out/mixed"
```

Set `cache` to the local VSH2 path before running these commands.
`compare-dxil` compares the converted shader with `half4` and the
reference. `compare-mixed` replaces the `half4` candidate with a guarded
mixed-precision path labeled `preset25`. Check `native_dispatches` and
`fallback_dispatches` before interpreting its times. The converted and
native paths use different resource bindings and synchronization, so the
timings include more than arithmetic. The matrices are synthetic even
when the shader comes from a cache.

`tools/macos/tests/matmul-dispatch.sh` checks dispatch boundaries with a
mock encoder. Set `WINMAC_TEST_MATMUL_CACHE` to the verified cache path
to include the optional converter checks in `tools/macos/tests/frame-replay.sh`.
Keep samples, cache files, binaries, traces and reports outside the repository.

## Density shadow blur

`shadow FILE RADIUS [256|512]` writes a synthetic 256×256 RGBA16Float
texture with random values, a hard edge and a bright row. The radius must
be finite and between 0 and 32. `512` makes the source 512×512, as the
game's vertical pass reads it. The target stays 256×256. Use `inspect` to check the sample. Comparison needs
your own horizontal or vertical VSH2 file and the same local converter
setup as `compare-dxil`. Set `horizontal` and `vertical` to the respective
absolute file paths. The helper checks each file's size and SHA-256 digest
and verifies the reconstructed DXIL fingerprint before conversion.

```sh
tool=tools/macos/frame-replay.sh
out=$(mktemp -d)
"$tool" shadow "$out/blur.wmf2" 4
"$tool" inspect "$out/blur.wmf2"
"$tool" compare-shadow "$horizontal" horizontal "$out/blur.wmf2" 100 "$out/h"
"$tool" compare-shadow "$vertical" vertical "$out/blur.wmf2" 100 "$out/v"
```

Each path warms up four times. The tool alternates submission order for
1–1000 measured iterations per path (default 100). An optional new output
directory receives `dxil.bin`, `paired.bin` and `report.json`. The report
includes GPU timings, native and fallback counts and the final pixel
comparison. Exit status 2 indicates a pixel mismatch.

Try radius 2.5 for paired sampling and 3.25 for indirect DXIL fallback.
Check the counts before interpreting a match. A fallback compares DXIL
against itself. These synthetic inputs cannot establish in-game hit rates.

The optional live path uses `WINMAC_SHADOW_26=1`. Check the `shadow26:`
log lines for successful horizontal and vertical dispatches, fallback reasons
and pauses. Counts are printed at powers of two. A refused texture is named
once per size (`extent input=... output=...`). Replay always measures the
requested path. Only the live bridge pauses repeated extent failures.
`tools/macos/tests/shadow-backoff.sh` checks pause length and axis independence.

Set `WINMAC_TEST_SHADOW_CACHE` to the absolute shader cache directory
containing the `f0` and `d3` subdirectories to run the optional comparisons
in `tools/macos/tests/frame-replay.sh`.

## Shadow mask dispatch coverage

`masks FILE PATTERN` writes a synthetic 52×29 classification texture.
Choose `empty`, `corner`, `center`, `edge`, `scattered` or `full`.
Patterns describe the hair tiles. The `nohair` shader uses the opposite
classification. Set `hair` and `nohair` to absolute paths to your own
matching VSH2 files and use the converter setup described above.

```sh
tool=tools/macos/frame-replay.sh
out=$(mktemp -d)
"$tool" masks "$out/center.wmf2" center
"$tool" inspect "$out/center.wmf2"
"$tool" compare-masks "$hair" hair "$out/center.wmf2" 70 "$out/hair"
"$tool" compare-masks "$nohair" nohair "$out/center.wmf2" 70 "$out/nohair"
```

The helper checks the cache digest and reconstructed DXIL fingerprint.
After three warmups per path, the tool rotates between full dispatch
(`dxil`), scanning every time (`bounded`) and adaptive scanning (`adaptive`).
Specify 1–1000 measured iterations per path (default 100). An optional
new output directory receives `report.json`. `expected_grid` describes
the CPU reference bounds. `probes` counts measured adaptive scans.
`coverage_changed` counts differences between a separate GPU coverage
probe and the CPU reference. A bounds or coverage mismatch exits with 2.

Effective screen dimensions are zero so the shader exits before lighting.
The results cover dispatch and early exits only. They cannot establish final
shadow quality or game performance. To run the optional regression cases,
set `WINMAC_TEST_MASK_CACHE` to the absolute cache directory containing
the `97` and `26` subdirectories and run `tools/macos/tests/frame-replay.sh`.

## HairOnly SIMD exchange

`compare-exchange` checks whether replacing group exchanges with lane-local
values preserves the HairOnly entry calculations. Use the same converter
setup and absolute HairOnly VSH2 path as for `compare-masks`. This command
requires 32-lane SIMD execution and the exact supported shader revision.

For the optional live path on macOS 26 or later, build the bridge and use
your own cached shader. Keep the generated file outside the checkout.

```sh
out=$(mktemp -d)
cargo run --quiet --locked --offline -p winmac-shader --example matmul_dxil -- hair uniform < "$hair" > "$out/uniform.dxil" &&
WINMAC_EXCHANGE_28=1 WINMAC_EXCHANGE_DXIL="$out/uniform.dxil" tools/macos/repro-native.sh "$exe"
```

Look for `exchange28: uniform HairOnly active=1`. An early cache miss defers
the pipeline until the game requests it. Leave `WINMAC_EARLY_CACHED` at its
default. Run `tools/macos/tests/exchange-bridge.sh "$hair"` to check variant
activation, cache retries and fallback with the installed local bridge.

```sh
tool=tools/macos/frame-replay.sh
out=$(mktemp -d)
"$tool" masks "$out/center.wmf2" center
"$tool" compare-exchange "$hair" "$out/center.wmf2" 100 "$out/result"
```

The converter generates the optimized program and two diagnostic variants
locally. Each diagnostic records coordinates, an index and a classification
value. The tool compares all 832×464 positions against a CPU reference and
the original diagnostic, including positions expected to remain zero.
`probe`, `uniform-probe` and `bounded-probe` cover the original, optimized
and optimized cropped paths. A mismatch returns exit status 2.

The optional new output directory receives `report.json`. `expected_writes`
is the CPU count. `vs_cpu` and `vs_original` count differing positions.
Timing runs rotate four paths after four warmups each. `original` and
`uniform` use the full grid. `bounded27` and `bounded28` apply the bounds
scan to the original and optimized shaders respectively. The iteration
count defaults to 100 and accepts 1–1000. Screen dimensions are zero for
these timings, so they measure early exits and exclude lighting.

## HairOnly ballot reuse

`compare-ballot` uses the same local HairOnly file and converter setup as
`compare-exchange`. The offline experiment reuses the first vote for a
repeated condition within each of nine groups in one shader revision.
Ballot reuse is limited to offline replay.

```sh
tool=tools/macos/frame-replay.sh
out=$(mktemp -d)
"$tool" masks "$out/full.wmf2" full
"$tool" compare-ballot "$hair" "$out/full.wmf2" 100 "$out/result"
```

The optional new output directory receives `report.json`. Four paths
rotate after four warmups each. Choose 1–1000 iterations per path
(default 100). Read the two pairs separately.

- `votes-before` and `votes-after` exercise all nine groups in isolation.
  After timing, the tool compares aggregate low and high vote masks at
  832×464 positions against a CPU reference and the first probe. A
  disagreement returns status 2. The sums do not check every intermediate
  vote independently.
- `uniform` and `ballot` run the complete shader variants with zero
  effective screen dimensions. Both return before the affected lighting
  branches. These timings check early-exit overhead only.

The input includes empty and full votes, half groups, lanes 0, 31, 32
and 63, and deterministic pseudorandom masks. No final shadow image is
produced. The isolated timings cannot predict frame rates.

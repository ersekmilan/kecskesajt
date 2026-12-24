# Reproduce the native Metal numbers

This is the exact setup behind the published fps numbers, so that someone with the same Mac gets the same result. You need
your own copy of the title. The repository ships no title shaders (see [asset-policy.md](asset-policy.md)).

## The machine the numbers come from

| | |
|---|---|
| Mac | MacBook Pro, Apple M5 Pro (Mac17,16), 15 CPU threads, 16 GPU cores, **24 GB** |
| macOS | 27.2.1 (26B131) |
| Wine | CrossOver Wine built by `tools/macos/build-crossover-wine.sh` (x86-64 through Rosetta 2), with Apple's D3DMetal from the Game Porting Toolkit |
| Rust | 1.98.1 (`rust-toolchain.toml`) |
| Windows side of the bridge | llvm-mingw 20261117 (`x86_64-w64-mingw32-clang`) |
| Profile | Series S (`--console series-s`), 1280x720, native Metal (`WINMAC_GPU=metal`) |

Other memory sizes work but were not measured: results will differ. 16 GB Macs need `WINMAC_SET=16gb`.

## Steps

1. Install the requirements in the [README](../README.md#requirements) (Rosetta 2, Xcode command line tools, Homebrew, the Game
   Porting Toolkit `.dmg` left unopened in `~/Downloads`, llvm-mingw) and run `./setup.sh` (about an hour the first time).
2. Build the native Metal bridge once into `target/metal`:
   ```bash
   sh tools/macos/metal-bridge.sh target/metal /path/to/llvm-mingw/bin/x86_64-w64-mingw32-clang
   ```
3. Build the executable once, so a run does not spend its time compiling:
   ```bash
   export PATH="/opt/homebrew/opt/rustup/bin:$PATH"
   cargo build --release -p winmac --target x86_64-pc-windows-gnullvm
   ```
4. **Throw-away warm-up run.** The first start after a build compiles every shader; it runs at 2 to 5 fps for minutes and its
   numbers mean nothing. Start it once, wait until the world is up, close it.
5. Play, with exactly the measured settings:
   ```bash
   WINMAC_UPSCALER_MODE=quality tools/macos/repro-native.sh "/path/to/<title executable>.exe"
   ```
   These measurements predate the Balanced (58%) default. Use Quality for the warm-up and timed runs to keep the original render size.
6. Measure a timed run (5 minutes, passes the first screens by key press, stops only its own processes):
   ```bash
   WINMAC_UPSCALER_MODE=quality tools/macos/bench-native.sh "/path/to/<title executable>.exe" mytag 300
   ```
   It prints one line, for example `min=14.6 p5=16.6 p10=22.9 med=27.1 mean=26.3 >=20:95% >=25:78% >=30:9%` (5 s windows). The log
   is `bench-logs/mytag.log`. `BUCKETS=1 tools/macos/score-bench.sh bench-logs/mytag.log` (or `--buckets`) prints the aggregate ms-bucket summary (including `WINMAC_METAL_STATS=1` Rust phases/percentiles and `WINMAC_METAL_CPU_TIMES=1` bridge timings when present); `DETAIL=1` (or `--detail`) prints the bucket summary and every window.

## What you should see on the same Mac

Eleven default runs (300 s each, warm shader cache):

| | range |
|---|---|
| median of the 5 s windows | 24.8 to 27.1 fps |
| mean | 24.6 to 26.6 fps |
| windows at 20 fps or more | 88 to 95 % |
| windows at 25 fps or more | 50 to 81 % |
| lowest window | 10 to 16 fps |

- The frame is GPU-bound at about 37 ms in the water scene the run reaches; the first 40 s sit at the title's 30 fps cap.
- **A dip to 6 to 20 fps around 150 to 190 s** appears in most runs (a scene change; the cause is not found).
- The title crashes sporadically at load (a page fault), also with every switch off. Start again.
- Two identical runs differ by about 1.5 fps. Compare variants only in **interleaved pairs** (A, B, A, B), 25 s apart, and
  trust a gain only when every pair leans the same way and it is larger than the noise.
- `bench-native.sh` refuses to start while the GPU still holds more than 3 GB from an earlier run (a crashed Wine process can
  keep 14 GB until the Mac restarts).

## Reporting a result

Post the one-line score, `sysctl -n machdep.cpu.brand_string hw.memsize`, `sw_vers -productVersion`, the commit
(`git rev-parse --short HEAD`) and every switch you set. Without these a number cannot be compared.

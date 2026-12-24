# Native ARM64 Wine + ARM64EC on Apple Silicon (Optional)

By default, WinMac runs under CrossOver Wine via Rosetta 2 (`./setup.sh`, see [docs/macos.md](macos.md)). That remains the default and is completely untouched.

If you are on **macOS 27 or newer** and want WinMac's own runtime, GPU command translation, descriptor sync, texture hashing/staging, DirectStorage workers, and Metal bridge to execute as **native ARM64 code** (zero Rosetta 2), you can opt in with `WINMAC_WINE_ARM64=1`. The x86-64 title runs in-process inside ARM64 Wine 12 via either **Apple CrossArchitecture.framework** (GPTK 4.0 beta 4+, recommended) or **FEX-darwin**.

| Component | Default (`./setup.sh`) | Opt-in Native ARM64 (`WINMAC_WINE_ARM64=1`) |
|---|---|---|
| Wine host | CrossOver x86_64 Wine (Rosetta 2) | Upstream Wine 12 (`arm64`, zero Rosetta) |
| x86-64 translation | Rosetta 2 | Apple `CrossArchitecture.framework` (GPTK 4.0 beta 4+) or FEX-darwin |
| `winmac.exe` | `x86_64-pc-windows-gnullvm` | `arm64ec-pc-windows-msvc` (auto-enabled) |
| Metal bridge | `target/metal/x86_64-unix/winmac_metal.so` | `target/metal-arm64/aarch64-unix/winmac_metal.so` |
| Metal Shader Converter | D3DMetal (`x86_64`-only) | Standalone Apple MSC (`/usr/local/lib/libmetalirconverter.dylib`, universal `arm64`) |

---

## Quick start (guided setup)

If you use `WinMac.app`, open **System → Native ARM64 Wine** for the guided checklist and one-click installer, then switch **Performance → Wine runtime** once installed.

From the command line, run the guided setup script from the top of the repository:

```sh
tools/macos/setup-arm64.sh
```

Just like `./setup.sh`, **you can run it as many times as you like**: completed steps are skipped automatically. It installs Homebrew tools, sets up Rust `arm64ec-pc-windows-msvc`, downloads and checksum-verifies `llvm-mingw`, fetches Microsoft's ARM64EC SDK import libraries, checks your signing certificate and provisioning profile, builds ARM64 Wine 12 + FEX, stages Apple CrossArchitecture.framework if GPTK 4.0 beta 4+ is in `~/Downloads`, builds `target/metal-arm64`, and smoke-tests `winmac.exe --version`.

Whenever an Apple sign-in step is missing, the script stops with exact numbered instructions (including **your Mac's exact Provisioning UDID**) and picks up right where it left off when you run `tools/macos/setup-arm64.sh` again.

### What Apple requires you to download yourself

1. **Standalone Apple Metal Shader Converter (universal `arm64`)**
   - Open [developer.apple.com/metal/shader-converter/](https://developer.apple.com/metal/shader-converter/), sign in with any Apple account, download the macOS installer, and double-click it so `/usr/local/lib/libmetalirconverter.dylib` is installed.
   - *(D3DMetal 3.x / `apple_gptk3`'s bundled `libmetalirconverter.dylib` is `x86_64`-only and cannot load inside a native `arm64` process. If you have **CrossOver Preview** installed in `/Applications` or `~/Applications`, `setup-arm64.sh`, `repro-native.sh`, and `WinMac.app` automatically detect its fat `x86_64`+`arm64` copy under `lib/apple_gptk/external/D3DMetal.framework/Versions/A/Resources/libmetalirconverter.dylib` when `/usr/local/lib/libmetalirconverter.dylib` is absent.)*
2. **Signed ~70 KB `wine.app` loader** *(macOS 27 AMFI requires `com.apple.developer.cross-architecture-support` on the `wine.app` process stub — none of WinMac's Wine 12 patches touch `loader/main.c`, so only this tiny stub needs an Apple signature)*:
   - **Default — nothing to sign:** when you give no loader or profile of your own, `setup-arm64.sh` runs `tools/macos/fetch-arm64-loader.sh`. It reads a Developer ID signed and notarized `wine.app` (about 4 MB) out of a public Wine release by HTTP range requests, checks every file against pinned checksums and the bundle against its signature and signing team, and keeps it in `~/Library/Caches/winmac-macos-arm64/loader`. `WINMAC_ARM64_LOADER_FETCH=0` skips the download. That loader is linked against the macOS 12 SDK and keeps the first 4 GB reserved; `wine-ntdll-macos-arm64-x18-legacy.patch` makes the Wine built here allow for both. Measured on Apple family 10 only (24 GB M5 Pro, macOS 27.2.1, 19 Dec 2026: FSR 4, hardware rays, 9 minutes played, 0 GPU errors); families 7 to 9 (M1 to M4) are not measured. If that release or its signing certificate is withdrawn, use one of the options below.
   - **Option A — Drop-in pre-signed / notarized `wine.app` (no \$99/yr Apple Developer account needed):**
     If you have a notarized ARM64 `wine.app` loader (e.g. from a companion release `wine-arm64-loader.zip`, a local **CrossOver Preview** install's `lib/wine/aarch64-unix/wine.app` — auto-detected by `setup-arm64.sh` and `WinMac.app` — or an existing signed Wine 12 / Hadron install), either place it at `~/.config/winmac-macos/wine.app`, drop `wine-arm64-loader.zip` in `~/Downloads`, or pass it directly:
     ```sh
     WINE_SIGNED_LOADER="/path/to/wine.app" tools/macos/setup-arm64.sh
     ```
     `build-wine-arm64.sh` still compiles all of Wine 12 + WinMac's Wine 12 patches + FEX from source, validates the loader's signature and entitlements, and swaps it into `target/wine-arm64/lib/wine/aarch64-unix/wine.app` with `ditto` (preserving its signature). Because a notarized loader with `disable-library-validation` loads locally built `ntdll.so`, `winmac_metal.so`, `libarm64ecfex.so`, `/usr/local/lib/libmetalirconverter.dylib`, and `libcrossarchitecture.so`, it never needs re-notarization when WinMac updates its patches.
   - **Xcode signed in to a paid Apple Developer team (no website steps), with `WINMAC_AUTO_PROVISION=1`:**
     It registers an App ID and this Mac on your team, so it runs only when asked for. With `WINMAC_AUTO_PROVISION=1` and no loader or profile found, `setup-arm64.sh` runs `tools/macos/provision-arm64-loader.sh`. It picks a paid team that is signed in to **Xcode → Settings → Accounts** and has an Apple Development certificate in the Keychain, and has `xcodebuild -allowProvisioningUpdates -allowProvisioningDeviceRegistration` register this Mac, the App ID `com.winmac.wine.<team id>` with Cross-Architecture Support and a development profile, saved to `~/.config/winmac-macos/`. The team ID makes the App ID unique to each team, and the same on every run, so running setup again reuses it. `WINE_TEAM_ID` picks a team when several qualify, `WINE_BUNDLE_ID` sets an App ID of your own, and `WINMAC_AUTO_PROVISION=0` turns this off. Free (Personal) teams cannot get the entitlement.
   - **Option B — Self-sign with your own Apple Developer account:**
     - **Certificate (once):** Open **Xcode → Settings → Accounts**, sign in with your Apple Developer account, click **Manage Certificates… → `+` → Apple Development**.
     - **Provisioning Profile (once):**
       1. Run `tools/macos/setup-arm64.sh` once — it prints **your Mac's exact Provisioning UDID** (use this value, *not* the Hardware UUID).
       2. Open [Apple Developer → Devices](https://developer.apple.com/account/resources/devices/list), click **`+`**, and register your Mac using that Provisioning UDID.
       3. Open **Identifiers → `+` → App IDs → App**, enter any Explicit Bundle ID (for example `com.yourname.winmac.wine`), tick **Cross-Architecture Support** under Additional Capabilities, and register it.
       4. Open **Profiles → `+` → macOS App Development**, choose that App ID, your Apple Development certificate, and your Mac, then download the `.provisionprofile` file into `~/Downloads` (or `~/.config/winmac-macos/`).
       5. Run `tools/macos/setup-arm64.sh` again — it automatically detects the profile, verifies that your Mac's Provisioning UDID is included, and reads the Bundle ID from the profile.
3. **Optional (recommended): Apple Game Porting Toolkit 4.0 beta 4+ `.dmg` (or local CrossOver Preview)**
   - Leave the unopened `Game_Porting_Toolkit*.dmg` in `~/Downloads` (or have **CrossOver Preview** installed in `/Applications` or `~/Applications`) before running `tools/macos/setup-arm64.sh`.
   - The script automatically stages `CrossArchitecture.framework`, `libcrossarchitecture.so`, and `libcrossarchitecture.dll` into `target/wine-arm64/` and configures `target/wineprefix-arm64-play-crossarch`.
   - Without GPTK 4.0 beta 4, setup completes cleanly using **FEX-darwin** (`target/wineprefix-arm64-play`), and you can upgrade to CrossArchitecture later simply by dropping the `.dmg` into `~/Downloads` and re-running `tools/macos/setup-arm64.sh`.

---

## Playing and testing

Launch with Native ARM64 Wine + ARM64EC + native Metal (MetalFX temporal or optional FSR 4 — `sh tools/macos/fsr4/install.sh` and `WinMac.app` **System → FSR 4 upscaler** automatically build `target/metal-arm64-fsr4` alongside the `x86_64` bridge):

```sh
WINMAC_WINE_ARM64=1 tools/macos/repro-native.sh "/path/to/<title executable>.exe"
```

Choose a specific translator if both are installed:

```sh
# Apple CrossArchitecture.framework (default when staged):
WINMAC_WINE_ARM64=1 WINMAC_ARM64_TRANSLATOR=crossarch \
  tools/macos/repro-native.sh "/path/to/<title executable>.exe"

# FEX-darwin:
WINMAC_WINE_ARM64=1 WINMAC_ARM64_TRANSLATOR=fex \
  tools/macos/repro-native.sh "/path/to/<title executable>.exe"
```

Run Windows unit tests under native ARM64 Wine:

```sh
WINMAC_WINE_ARM64=1 tools/macos/test-wine.sh -p winmac-gpu --lib
```

### Sharing caches with an existing Rosetta prefix

By default, WinMac stores its shader translation cache (`shaders/`), `early-pipelines.txt`, and Metal pipeline archive (`metal/`) under `%LOCALAPPDATA%\winmac\cache` inside `WINEPREFIX`. In addition, the Metal bridge buckets compiled IR and `MTLBinaryArchive` batches under `metal-cache-v2-f<gpu_family>-c<converter_id>` keyed on `WINMAC_MSC_LIB`'s file size and mtime (Rosetta defaults to CrossOver's `x86_64`-only copy while ARM64 defaults to `/usr/local/lib/libmetalirconverter.dylib`).

- **Automatic APFS seeding (`setup-arm64.sh`):** When `setup-arm64.sh` initializes a fresh ARM64 prefix and finds an existing Rosetta cache under `target/wineprefix-play`, it automatically clones `shaders/`, `early-pipelines.txt`, and `metal/` via APFS copy-on-write (`cp -cR`, zero extra disk space; set `WINMAC_ARM64_SEED_CACHE=0` to skip). Re-running `setup-arm64.sh` leaves an already-populated ARM64 cache untouched and merges only new `early-pipelines.txt` lines from Rosetta.
- **Prewarm ARM64 Metal archives from the seeded list:** run `WINMAC_WINE_ARM64=1 tools/macos/winmac.sh prebuild` (or **System → Prepare recent pipelines** in `WinMac.app`).
- **Live sharing across Rosetta and ARM64:** point `WINMAC_CACHE_DIR` at a shared folder **outside the repository** (WinMac's asset policy rejects cache paths inside the checkout; `winmac.sh` automatically converts POSIX paths to Wine `Z:\...` paths for `winmac.exe`, and `metal-bridge.sh` reads `Z:\...` natively), and point both runtimes at the same universal (`x86_64`+`arm64`) `WINMAC_MSC_LIB` to share `MTLBinaryArchive` batches too:
  ```sh
  WINMAC_WINE_ARM64=1 \
  WINMAC_CACHE_DIR="$HOME/Library/Caches/winmac-shared-cache" \
  WINMAC_MSC_LIB=/usr/local/lib/libmetalirconverter.dylib \
    tools/macos/repro-native.sh "/path/to/<title executable>.exe"
  ```

---

## Manual & advanced reference

### Switching an existing Wine prefix between CrossArchitecture and FEX

Wine 12's `load_arm64ec_module()` reads the `(Default)` value (`/ve`) of `HKLM\Software\Microsoft\Wow64\amd64`:

```sh
# Switch prefix to Apple CrossArchitecture.framework:
WINEPREFIX="$PWD/target/wineprefix-arm64-play-crossarch" \
  target/wine-arm64/bin/wine reg add \
  'HKLM\Software\Microsoft\Wow64\amd64' /ve /t REG_SZ /d libcrossarchitecture.dll /f

# Switch prefix to FEX:
WINEPREFIX="$PWD/target/wineprefix-arm64-play" \
  target/wine-arm64/bin/wine reg add \
  'HKLM\Software\Microsoft\Wow64\amd64' /ve /t REG_SZ /d xtajit64.dll /f
```

When staging GPTK 4.0 beta 4 manually (preserving Apple code signatures with `ditto`):
- `CrossArchitecture.framework` → `target/wine-arm64/lib/external/CrossArchitecture.framework`
- `libcrossarchitecture.so` → `target/wine-arm64/lib/wine/aarch64-unix/libcrossarchitecture.so`
- `libcrossarchitecture.dll` → `target/wine-arm64/lib/wine/aarch64-windows/libcrossarchitecture.dll`

### Environment variables

| Variable | Default / Effect |
|---|---|
| `WINMAC_WINE_ARM64=1` | Opt into native ARM64 Wine (`target/wine-arm64/bin/wine` or `~/Library/Caches/winmac-macos-arm64/target/wine-arm64/bin/wine`) in `winmac.sh`, `repro-native.sh`, and `test-wine.sh` |
| `WINMAC_ARM64_TRANSLATOR` | `auto` (prefers CrossArchitecture when `libcrossarchitecture.dll` is installed), `crossarch`, or `fex` |
| `WINMAC_ARM64EC=1\|0` | Auto-enabled when `WINE` is `arm64` and the cached ARM64EC SDK + Rust target exist; set `0` to run x86-64 `winmac.exe` under FEX/CrossArch |
| `WINMAC_BRIDGE_ARCH` | `arm64` or `x86_64` for `tools/macos/metal-bridge.sh` (auto-selected in `repro-native.sh`) |
| `WINMAC_ARM64EC_SDK` | Override cached ARM64EC SDK path (default `~/Library/Caches/winmac-macos-arm64/arm64ec-sdk`) |
| `WINMAC_LLVM_MINGW` | Override `llvm-mingw` root (default `target/llvm-mingw`) |
| `WINMAC_MSC_LIB` | Override Metal Shader Converter dylib (defaults to `/usr/local/lib/libmetalirconverter.dylib` on ARM64) |
| `WINE_SIGNED_LOADER` | Path to a pre-signed/notarized ARM64 `wine.app` (or `.zip` containing `wine.app`) used by `setup-arm64.sh` and `build-wine-arm64.sh` without requiring a local Apple Developer account |
| `WINMAC_ARM64_LOADER_FETCH=0` | Do not download the signed `wine.app` loader in `setup-arm64.sh` (`WINMAC_ARM64_LOADER_URL` names another release archive that holds the same loader) |
| `WINMAC_AUTO_PROVISION=1` | Let `setup-arm64.sh` create a provisioning profile with `xcodebuild -allowProvisioningUpdates` when no loader or profile is found; it registers an App ID and this Mac on your paid team (`WINE_TEAM_ID` and `WINE_BUNDLE_ID` choose the team and App ID used by `provision-arm64-loader.sh`). Off unless set |
| `WINMAC_SLEEP_DIRECT` | `audio` under `WINMAC_WINE_ARM64=1` (set by `play-main-mac.sh`; Rosetta keeps `1`): only the title's audio threads sleep without Wine's yield. With `1` on ARM64 Wine the title's mixer fell behind and the sound stuttered (Apple family 10, M5 Pro) |
| `WINMAC_AUDIO_CUSHION_MS` | `20` under `WINMAC_WINE_ARM64=1` (set by `play-main-mac.sh`): a 20 ms reserve in front of CoreAudio for the title's output stream. `0` turns it off |
| `LMISXH_AKMOCL_EFLAGS=0` | Auto-set for ARM64 Wine (required by FEX-darwin on upstream Wine 12) |
| `FEX_MULTIBLOCK=1`, `FEX_DISKCACHE=1`, `FEX_DISABLEL2CACHE=1`, `FEX_DISKCACHEMAXFILESIZE=4294967296` | Auto-set for ARM64 Wine; disabling FEX's L2 cache prevents 2,048-page cap thrashing on large executables |
| `WINMAC_CACHE_DIR` | Override `%LOCALAPPDATA%\winmac\cache` (must be outside the repository; `winmac.sh` normalizes POSIX paths to `Z:\...`) to share the arch-independent DXIL shader cache (and, with a matching fat `WINMAC_MSC_LIB`, the `metal-cache-v2-*` pipeline archive) across Rosetta and ARM64 prefixes |
| `WINMAC_ARM64_SEED_CACHE=0` | Skip automatic APFS copy-on-write seeding of a fresh ARM64 prefix cache from `target/wineprefix-play` in `setup-arm64.sh` |

### Wine 12, FEX, and ARM64 Metal notes

- **Wine 12 patches (`tools/macos/patches-wine12/`):**
  - `ntdll-skip-host-mappings.patch`: skips host-mapped regions (e.g. Metal allocations) when scanning for free Wine VA space.
  - `coreaudio-event-timer.patch`: CoreAudio event-driven timer fix.
  - `coreaudio-follow-default-output.patch`, `coreaudio-underrun-cushion.patch`, `coreaudio-vanished-output.patch`: the three CoreAudio patches of `tools/macos/patches`, rebased onto Wine 12.0-rc1. The second counts render streams that run dry (`WINMAC_AUDIO_DIAG=1`) and gives `WINMAC_AUDIO_CUSHION_MS` its effect; without it the switch does nothing on ARM64 Wine.
  - `coreaudio-z-timer-and-level.patch`: the timer thread of an event-driven stream on the real-time policy (`WINMAC_AUDIO_TIMER_RT=0` turns it off), and a tick left out when the buffer stays too full, so that crackling after an overload ends (`WINMAC_AUDIO_LEVEL=0`). Applied after the cushion patch, which it builds on.
  - `wine-ntdll-macos-arm64-x18-legacy.patch`: for a loader linked against a macOS SDK older than 13.0 (the fetched one). Wine leaves the per-thread x18 switch alone, since the system keeps x18 for such a process and the switch traps; the first 4 GB such a loader reserves as `__PAGEZERO` are handed back before the first mapping, which the system allows to a loader holding the cross-architecture entitlement; and the loader's own preload ranges are ignored. A loader built on SDK 13.0 or newer with the x86-64 layout is not affected.
  - `mmdevapi-spatial-stream-release.patch`: stops a spatial audio stream's audio client and timer thread as soon as the client releases the stream, even if spatial audio objects are released later.
  - `winemac-metal-functions.patch`: exports `macdrv_functions` so `winmac_metal.so` can attach `CAMetalLayer` to a Wine `HWND` without CrossOver, and detaches `data->client_view` so GDI flushes during fullscreen transitions do not hide the Metal view (`tools/macos/metal-bridge.sh` also auto-resizes and syncs the view on fullscreen enter/exit).
  - `wine-msync.patch`: CrossOver's LGPL 2.1+ Mach-semaphore `inproc_sync` backend for `WINEMSYNC=1`.
  - `wine-ntdll-macos-arm64-tso-cpuregs.patch`: enables per-thread Apple Silicon Hardware TSO via `thread_set_x86_64_compat(1)` and populates dynamic ARM64 CPU ID registers + synthesized `CTR_EL0` so FEX detects LSE/LSE2/AFP/RPRES.
  - `wine-ntdll-macos-map-jit.patch`: backs `MEM_EXTENDED_PARAMETER_WINE_UNIX_JIT` with `MAP_JIT`, eliminating software W^X `mprotect` TLB shootdowns on FEX JIT buffers.
  - `wine-ntdll-arm64ec-reset-insimulation.patch`: clears stale `InSimulation` after `ResetToConsistentState` for `libcrossarchitecture.dll` exceptions without affecting FEX.
  - `wine-ntdll-arm64ec-crossarch-protect-lock.patch`: avoids holding `libcrossarchitecture.dll`'s global `NotifyMemoryProtect` spinlock across `PAGE_READONLY`/`PAGE_READWRITE` `NtProtectVirtualMemory` syscalls.
- **FEX build & patches (`tools/macos/build-fex-arm64.sh`, `tools/macos/patches-fex/`):**
  - Pulls the macOS patch queue from `https://github.com/dbc-hbin/FEX-darwin.git` (pinned to `FEX_DARWIN_COMMIT=08348006f2362249d5d4957c955bfc3a9e76e0fd`) against upstream `FEX-2611` (`FEX_UPSTREAM_COMMIT=e3b30dda25342362588ed1096494bea019cde4cd`). To update, bump those two commits in `tools/macos/build-fex-arm64.sh` and re-verify the filtered patch list and `tools/macos/patches-fex/` apply cleanly.
  - Applies the 5 `hadron/` macOS patches + 14 verified non-codegen `FEX-darwin` `local/` patches, initializes all required submodules (including `Source/Common/cpp-optparse`), and passes macOS-safe CMake tuning flags (`-DTUNE_ARCH=generic -DTUNE_CPU=none -DRANGES_NATIVE=OFF -DENABLE_JEMALLOC_GLIBC_ALLOC=OFF` + host page alignment) so fresh builds succeed cleanly on macOS.
  - `0001-macos-arm64-perf-codebuffer-readfile-diskcache.patch`: raises `SharedCodeBuffer` to 512 MiB initial / 1024 MiB max, short-circuits `BTCpu64NotifyReadFile` on non-executable ranges, and guards concurrent `DiskCache::Lookup` races.
  - `0002-fexcore-flush-avx-high-before-side-effects.patch`: flushes dirty `AVXHigh`/`DF`/`MM` lanes to `CPUState` before faulting instructions so `PAGE_READONLY` VEH fault-resume preserves upper 128-bit `YMM` lanes (`DiskCache::FormatVersion` `44 -> 4401`).
- **`WINMAC_SUBRENDER_WORKERS` on ARM64EC:**
  - `apps/winmac/src/subrender.rs` patches x86-64 code/data tables and is `x86_64`-only. Under ARM64EC, WinMac keeps the title's 5 recording threads with async compute enabled (whereas Rosetta's `WINMAC_SUBRENDER_WORKERS=8` disables async compute), which is why ARM64 logs ~60% more GPU submits per 5 s than Rosetta for the same frames.
- **Spatial audio steady retry on Wine 12 (`crates/winmac-hle/src/modules/audio/steady.rs`):**
  - `retry_full` uses `sleep_direct::sleep(1)` (yield-free wait when `WINMAC_SLEEP_DIRECT` is active) and `EndUpdatingAudioObjects` clears any stale Wine 12 timer wake (`ResetEvent`) fired while waiting for CoreAudio to drain a full buffer, so `WINMAC_AUDIO_STEADY=1` runs cleanly on ARM64 Wine 12 without phase-locking the mixer.
- **Native ARM64 Metal in-pass render barriers (`tools/macos/metal-bridge.sh`):**
  - On native `arm64` Metal, `memoryBarrierWithScope:afterStages:beforeStages:` with `MTLRenderStageFragment` in `afterStages` fails Metal validation and drops fragment UAV ordering. On `__aarch64__`, `K_BARRIER` inside an open render pass splits the pass across `fence` (promoting intermediate `DontCare` store actions to `Store` and replaying bound render state onto the reopened encoder).

### Maintainer note: signing & notarizing a redistributable 70 KB `wine.app` stub

To host a tiny one-time `wine-arm64-loader.zip` so end users do not need a paid Apple Developer account:

1. Embed a Developer ID provisioning profile (with `Cross-Architecture Support` enabled) at `wine.app/Contents/embedded.provisionprofile`.
2. Sign `wine.app` with your `Developer ID Application` identity, Hardened Runtime (`--options runtime --timestamp`), and an entitlements plist granting:
   - `com.apple.developer.cross-architecture-support` = `true`
   - `com.apple.security.cs.disable-library-validation` = `true` *(required so Hardened Runtime allows `dlopen()` of locally built `ntdll.so`, `winmac_metal.so`, `libarm64ecfex.so`, `/usr/local/lib/libmetalirconverter.dylib`, and `libcrossarchitecture.so`)*
   - `com.apple.security.cs.allow-jit` = `true`
   - `com.apple.security.cs.allow-unsigned-executable-memory` = `true`
3. Link `wine.app` against macOS SDK 13.0 or newer (never legacy SDK 12.0, which forces custom `x18` ABI on at thread startup and traps Wine 12's `os_set_custom_x18_abi_enabled(true)` on macOS 26.4+). Notarize and staple `wine.app`, archive with `ditto -c -k --keepParent wine.app wine-arm64-loader.zip`, and validate locally with:
   ```sh
   tools/macos/build-wine-arm64.sh --check-loader wine-arm64-loader.zip
   ```

---

## Troubleshooting

| Symptom | Cause | Fix |
|---|---|---|
| `wine.app` killed immediately by AMFI / `CPProfileManager Code=-212` | Profile used Hardware UUID instead of Provisioning UDID, or `wine.app` was ad-hoc re-signed | Re-run `tools/macos/setup-arm64.sh` — it prints the exact **Provisioning UDID**, validates your profile against it, and never ad-hoc signs `wine.app` |
| `EXCEPTION_ILLEGAL_INSTRUCTION` (`c000001d`) + `invalid frame` on `wineboot --init` (inside `os_set_custom_x18_abi_enabled`) | `wine.app` loader linked against macOS SDK < 13.0 with a Wine built without `wine-ntdll-macos-arm64-x18-legacy.patch`; or `wine` itself was linked against macOS SDK < 13.0 (e.g. legacy `-platform_version macos 15.0 12.0`), which starts threads with custom `x18` ABI already enabled on macOS 26.4+ and aborts Wine 12's `os_set_custom_x18_abi_enabled(true)` toggle | Rebuild ARM64 Wine with `tools/macos/setup-arm64.sh` or use a `WINE_SIGNED_LOADER` linked against macOS SDK 13.0+ (check with `otool -arch arm64 -l <loader> \| grep -A 6 LC_BUILD_VERSION`) |
| `dlopen(...libmetalirconverter.dylib): incompatible architecture (have 'x86_64', need 'arm64')` | `WINMAC_MSC_LIB` points at D3DMetal's x86_64-only copy | Install Apple's standalone Metal Shader Converter and use `WINMAC_MSC_LIB=/usr/local/lib/libmetalirconverter.dylib` |
| `winmac_metal.dll loaded without its unix library` | Missing `arm64` bridge build or `x86_64` stub on `WINMAC_METAL_DLL` | Re-run `tools/macos/setup-arm64.sh` or `WINMAC_BRIDGE_ARCH=arm64 sh tools/macos/metal-bridge.sh target/metal-arm64 target/llvm-mingw/bin/arm64ec-w64-mingw32-clang` |
| FEX aborts or hangs at startup on upstream Wine | `LMISXH_AKMOCL_EFLAGS` unset | Export `LMISXH_AKMOCL_EFLAGS=0` (`winmac.sh` and `test-wine.sh` set this automatically) |
| `ARM64EC SDK not found` when linking `arm64ec-pc-windows-msvc` | Cached Microsoft ARM64X `.lib` files missing | Run `tools/macos/fetch-arm64ec-sdk.sh` (or `tools/macos/setup-arm64.sh`) |

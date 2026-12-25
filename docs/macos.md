# WinMac on macOS

This is the reference for running WinMac on Apple Silicon Macs: how the pieces fit, setup, controls, the patches applied to Wine, what D3DMetal, Metal and Rosetta 2 do differently from a Windows PC and how WinMac works around it, and the switches that change that behaviour.

Related pages:

- [tuning.md](tuning.md): the launchers, the F10 settings menu, ray-traced lighting, memory settings by Mac size.
- [SLOW-RUNS.md](SLOW-RUNS.md): runs that slow down partway (the wire limit and App Nap).
- [REPRODUCE.md](REPRODUCE.md): the exact setup behind the published frame rates.
- [metal/](metal/): the design and measurements of the native Metal backend.

## How WinMac runs on a Mac

- WinMac is built for Windows (`x86_64-pc-windows-gnullvm`) and runs under CrossOver's Wine, built from CodeWeavers' published source. Rosetta 2 runs the x86-64 code of both WinMac and the title, including AVX2.
- Direct3D 12 reaches the GPU one of two ways:
  - **Apple's D3DMetal** (from the Game Porting Toolkit), which turns desktop Direct3D 12 into Metal. This is the default of `tools/macos/play-main-mac.sh`.
  - **The native Metal backend** (`WINMAC_GPU=metal`): a bridge inside the Wine process that hands title memory to Metal without copies and encodes the title's work itself. `tools/macos/repro-native.sh` and `tools/macos/play-logged.sh` start it. Its design is in [metal/](metal/).
- DXMT cannot be used, because it covers Direct3D 11 only.

The target is `x86_64-pc-windows-gnullvm`, not `x86_64-pc-windows-gnu`: on `windows-gnu` Rust keeps its thread-locals in OS TLS slots, and WinMac's loader only saves and restores static TLS, so std aborts when a thread starts. Homebrew has no llvm-mingw, so `tools/macos/gnullvm-cc.sh` links with Homebrew clang and lld against Homebrew's mingw-w64 runtime.

The workspace also builds natively on macOS (aarch64), for development. The Windows-only parts are gated with `cfg(windows)` and small stubs stand in for them: the text entry dialog is cancelled, a relaunch request stops the process, and the `translate` command reports that it needs Windows. A native build runs the tests of the portable code (formats, shader recompiler, PE analysis and most of the HLE layer); it cannot run a title, because the loader maps a Windows PE image into the process and calls Windows APIs. A few tests read their own test binary as a PE file or use Windows paths, so they are ignored there.

## Setup

Run `./setup.sh` from the top of the repository (the requirements are in the [README](../README.md#requirements)). It checks the Mac, installs the Homebrew tools, builds checksum-verified x86_64 GMP, Nettle, GnuTLS, FreeType and SDL2, builds CrossOver Wine into `target/wine-cx` (`tools/macos/build-crossover-wine.sh`), adds D3DMetal from the Game Porting Toolkit `.dmg` in your Downloads folder, and builds WinMac. The only manual step is downloading the toolkit from Apple. The first run takes about an hour and needs about 15 GB; later runs skip finished steps.

Wine built with a macOS 27 SDK used to crash on macOS 26 at its first start, in `server_pipe`: configure found `pipe2`, which only macOS 27 exports (of the 33 functions Wine's configure checks for, it is the only one that macOS 27 has and the macOS 26.5 SDK lacks). `build-crossover-wine.sh` tells configure that `pipe2` is missing, so Wine falls back to `pipe` and `fcntl`. A Wine that crashes this way has to be built again: remove `target/crossover/build` and `target/wine-cx`, then run `./setup.sh`.

### What `tools/macos/winmac.sh` does

Every launcher ends in `tools/macos/winmac.sh`, which takes `winmac.exe`'s arguments (`config`, `gpu-check`, `run --execute <exe>`, ...). It:

- uses `target/wine-cx/bin/wine` unless `WINE` is set, and stops if D3DMetal is not installed in that Wine;
- builds a minimal DXC front end over the `libdxcompiler.dylib` that D3DMetal ships (`tools/macos/dxc-d3dmetal.sh`) and sets `WINMAC_HELPER_DXC` to it, unless you set it yourself (see "The indirect argument clamp" below);
- signs Wine's loader ad hoc if it has no valid signature, because macOS services that check their caller, such as the Neural Engine behind MetalFX temporal upscaling, refuse an unsigned process; an unsigned loader leaves MetalFX on its spatial scaler;
- builds `winmac.exe` (with the `diagnostics` feature when `WINMAC_DIAGNOSTICS=1`);
- applies a switch set from `tools/macos/sets/<name>.txt` when `WINMAC_SET=<name>` is given (a variable already set wins over the set);
- uses `target/wineprefix-play` unless `WINEPREFIX` is set, sets `WINEDLLOVERRIDES` so Wine loads D3DMetal's `d3d12`, `d3d12core` and `dxgi`, and sets `ROSETTA_ADVERTISE_AVX=1` so Rosetta reports AVX and AVX2 to the title.

`tools/macos/winmac.sh gpu-check` needs no game files: it runs the renderer's own D3D12 device and feature checks, prints the result for each feature (`query failed` for a query that failed) and exits successfully when the device reports both mesh shaders and shader model 6.6.

### The launchers

- `tools/macos/play-main-mac.sh <exe> [winmac arguments]` sets the launcher's defaults and runs `winmac.sh run`. Each default has a comment in the script saying what it does and what it measured; any switch you set before running it wins. With `WINMAC_GPU=metal` it also sets the native Metal defaults and reads the lighting mode `RAYS` asks for: `tools/macos/rays.sh` (hardware ray tracing with `RAYS=1` or custom tracing replacements), `tools/macos/rays-compute.sh` with `RAYS=compute` (the title's own ray programs and eight bundled compute helpers), or neither with `RAYS=0` (the default without custom tracing replacements).
- `tools/macos/repro-native.sh <exe>` sets `WINMAC_GPU=metal`, the bridge built by `tools/macos/metal-bridge.sh` into `target/metal`, and the Series S profile (`WINMAC_CONSOLE=series-x` for Series X), then calls `play-main-mac.sh`.
- `tools/macos/bench-native.sh` and `tools/macos/score-bench.sh` time a run; see [REPRODUCE.md](REPRODUCE.md).

[tuning.md](tuning.md) says which launcher to pick and what each setting trades.

### D3DMetal 4.0 beta 3 or newer

Use the D3DMetal of Game Porting Toolkit 4.0 beta 3 or newer, not the D3DMetal 3.0 bundled with CrossOver 26.2 and 26.3:

- With D3DMetal 3.0 the title can stop about seven seconds in at its own assert, in a subsystem checked during start-up; with 4.0 beta 3 the same executable and profile reached the world. 4.0 beta 3 is not the only factor, though: the same assert has also been seen with 4.0 beta 3 on both profiles, so something else in a setup decides it too.
- D3DMetal 3.0 names the adapter `VirtualApple @ 2.50GHz` and refuses an empty pipeline library blob. WinMac asks for an empty library with a null pointer, so host pipelines are kept across runs on 3.0 too.
- D3DMetal 3.0 returns zeros when a 24-bit depth texture (`R24G8_TYPELESS` or `D24_UNORM_S8_UINT`) is filled by a copy or copied out, while a clear reads back correctly in a shader. 32-bit depth works. 4.0 beta 3 does not have this problem, and `a_depth_texture_written_through_unordered_views_reads_as_depth` passes there. The test stays as it is on 3.0 so the failure remains visible.

The older GPTK cask (Wine 7.7 with the D3DMetal of GPTK 1.1) gives a working D3D12 device and passes the shader tests, but its Wine is too old for the rest of WinMac: the console memory tests (xmem and DirectStorage) and the display test fail on it, and it lacks `WSAConnectByNameA`. A stock Wine 11 passes those, but D3DMetal crashes in `libsystem_pthread` on it, because D3DMetal needs Apple's or CrossOver's patched Wine. CrossOver's Wine built from source, with D3DMetal copied in, is the combination that works.

### Tests under Wine

```sh
WINEDLLOVERRIDES="d3d12,d3d12core,dxgi=b" tools/macos/test-wine.sh --workspace --no-fail-fast
```

`test-wine.sh` builds for `x86_64-pc-windows-gnullvm` and runs the tests under this checkout's Wine (`target/wine-cx`) unless `WINE` names another. The override makes Wine load D3DMetal's `d3d12`, `d3d12core` and `dxgi`, which the GPU tests need. The xtask policy test starts git from inside Wine, so run `cargo xtask policy` natively instead. Wine lacks three network exports (`WSAConnectByList`, `GetAddrInfoExA` and `WinHttpGetProxySettingsEx`), and WinMac fails those calls cleanly. Build-script regression checks for controller support (no controller or Wine build needed): `zsh tools/macos/tests/controller-build.sh`.

## Controls

Pads come from XInput (host slots 0 to 3). While no pad is connected, the keyboard drives one stand-in pad, only while the title's window has focus (`crates/winmac-hle/src/modules/gameinput.rs`). The F10 settings menu has a Controls page that sets the mouse look speed in play ([tuning.md](tuning.md)).

### PC layout (`WINMAC_KEYMAP=pc`, set by the launcher)

After the "Classic PC" profile of earlier GPL-3.0-or-later projects (see [NOTICE](../NOTICE)), for the title's **Default** controller scheme. Click the window to capture the mouse; F6 or Option+Esc gives the cursor back.

| Input | On foot |
|---|---|
| W A S D, G (held) | Move, walk |
| Mouse | Camera (direct on supported builds) |
| Left / right button | Shoot / aim (RT / LT) |
| 1 to 8 (top row or keypad) | Weapon wheel slot |
| Tab (held) + mouse | Weapon wheel; Q or Mouse5 turns its page |
| Scroll wheel | Cycle weapons (d-pad left / right); while aiming, zoom the camera (up in, down out; letting go of aim ends it) |
| Shift / Space / Ctrl | Sprint (L3) / jump (A) / crouch (B) |
| F | Enter or leave a vehicle (Y) |
| E | Interact (d-pad right) |
| Q or Mouse5 | Cover (RB) |
| B | Melee (X) |
| R, Mouse4 (held) + mouse | Right / left stick drag, for puzzles |
| O (held) | Half pressure on the triggers, for minigames that ask for a light trigger |
| Alt (held) + mouse | Mouse as the right stick, for minigames |
| C or middle click / X or Caps Lock | Look behind (R3) / focus (L3+R3) |
| V (held), M, Esc or P | Hotwire: the sticks pushed together; move the mouse while holding V to turn the right stick, as R does (break-ins). View, menu |
| Arrows | D-pad (up / down / left / right), including while driving |
| Backspace | B in play, including phone and menu prompts |
| `[` / `]` | Mouse look slower / faster (the F10 Controls page's speed; aim speed, zoom and more are there too) |

With no weapon out, the left button also presses X to fight (F10's "Left click fights").

**At the wheel** (car, boat, bike): W / S gas / brake, A / D steer, Space handbrake, Shift / Ctrl lean, left button shoot (RB), N horn, Z or Q radio, H headlights. F5 switches back to the on-foot keys.

Use **WASD** to drive while the arrows navigate the phone. Up opens the phone and Backspace goes back. The optional `drive_gas`, `drive_brake`, `drive_left` and `drive_right` bindings add extra driving keys and default to `none`.

**Flying:** W / S throttle, A / D (or keypad 7 / 9) rudder, the mouse pitches and rolls (pull it down to climb; Alt held looks around), keypad 8 / 5 and 4 / 6 too (F10's "Fly the plane with" set to keys gives I / K pitch, J / L roll and I J K L the camera instead), Space or keypad 0 fire, G gear.

**Map:** drag with the left button to pan, scroll to zoom, left click to select and right click to place a waypoint.

In **WinMac.app → Controls → View and edit…**, filter by action or button. Enter comma-separated keys such as `F, E`, use `NONE` to unbind, or click the reset arrow for one row. The PC layout uses these bindings. Save and restart the game. In the game, F10’s Keys page changes them too: pick an action, press Enter, then the new key or mouse button (Esc cancels, Backspace restores the default, Delete unbinds). A change works as soon as the menu closes; the on-screen button prompts show it from the next start. Keys set this way show as "yours", and later default changes leave them alone.

The editor uses `controls.ini` in the saves folder (`~/Library/Application Support/WinMac/Saves` unless moved under **System → Saves**), which Rosetta 2 and Native ARM64 Wine share. Set `WINMAC_CONTROLS_FILE` to override the file. The editor labels actions for the Default scheme. In the file, `sprint` sends A (jump), `jump` sends X (melee), `crouch` sends L3 (sprint) and `reload` sends B (crouch).

The bindings and options (`sensitivity`, `ads_sensitivity`, `invert_y`, `wheel_invert`, `keyboard_driving`, `vehicle_auto_center`, `walk_scale`, `soft_trigger_scale`, `lmb_melee`, `wheel_radial_panels`, `stick_drag_range`, `flight_mouse`, `scroll_zoom`), are in `controls.ini` in WinMac's data folder, written on the first start. `WINMAC_WHEEL_SLOTS` reorders the number keys' slots (angles clockwise from the top). Driving, flying, the direct camera and the map require a supported game build.

The PC layout shows bound keys by default. With native DualSense input enabled, prompts follow the last device used on supported builds. Choose **Button prompts** or set `WINMAC_PROMPTS` to `playstation`, `nintendo` or `xbox` for controller icons. Prompts follow the selected style and show the logical game button after remapping.

### Xbox layout from before PR #21 (`WINMAC_KEYMAP=xbox`)

In WinMac.app choose **Controls → Control layout → Xbox (pre-PR #21)** and restart the game. This bypasses the new camera, driving and prompt hooks. The game uses its own Xbox icons and the original fixed bindings. Your custom keyboard and controller mappings stay saved for when you switch back to PC. Connected controllers use separate slots by default, so disconnect them to use the keyboard.

| Input | Xbox control |
|---|---|
| WASD, Left Alt to walk | Left stick |
| Mouse or I J K L | Right stick |
| Left / right click | RT / LT |
| Shift or Enter, R or Backspace | A, B |
| Space, F | X, Y |
| Arrow keys | D-pad |
| Tab, Q or E | LB, RB |
| Scroll up / down | LB / RB |
| Left Ctrl or C, Z or middle click | L3, R3 |
| V, Esc or P | View, Menu |
| F8 or Option+Esc | Release mouse |

### Legacy layout (`WINMAC_KEYMAP=legacy`, or no `WINMAC_KEYMAP`)

Scripted key presses (`WINMAC_KEYS`) always use this table.

| Key | Pad input |
|---|---|
| W / S | Left stick up / down |
| A / D | Left stick left / right |
| I / K | Right stick up / down |
| J / L | Right stick left / right |
| Z | Left trigger |
| C | Right trigger |
| Enter | A |
| Backspace | B |
| X | X |
| Y | Y |
| Arrow keys | D-pad up, down, left, right |
| Q | Left shoulder |
| E | Right shoulder |
| F | Left stick click |
| H | Right stick click |
| Esc | Menu |
| Tab | View |

### Game controllers

#### Native DualSense (experimental, Metal only)

See [USB and Bluetooth support](dualsense.md) for the feature comparison, first setup and audio checks.

Open **Controls** in the native launcher. Below **Control layout**, choose **Configure…**
next to **DualSense** to set input and [launch defaults](tuning.md#dualsense-launch-defaults)
offline. A connected controller is optional. Discovery runs while the dialog is open and does not play effects.
For local wrappers, set `WM_LAUNCHER_PRESET` to an absolute path to a trusted JSON file outside the checkout.
Use the launcher's `Settings` fields. A minimal example is

```json
{"exe":"","folder":"","profile":"","keepLog":false,"values":{"WINMAC_DUALSENSE":"1"},"extra":{}}
```

This seeds a separate set of launch preferences keyed by the file path. Future edits in the app are saved
separately. Reset loads the preset defaults and keeps chosen paths. Keep Wine and prefix selection in the
wrapper's environment. Open the app executable from that wrapper each time. The session page omits the
copyable command for these profiles because it would leave out the wrapper. Missing or unreadable presets
stop startup. Ordinary Finder launches keep their original preferences.

Run `tools/macos/tests/bench-dualsense.sh` from the repository root for five rounds of simulated input,
feedback and audio on Apple Silicon and Rosetta, plus launcher settings timings. The optional first argument
is a local text file of normalized peak amplitudes, one per line. All waveforms and devices are simulated.


Build both halves of the bridge together (ABI 33). With the controller paired in macOS or attached by USB, run

```bash
sh tools/macos/metal-bridge.sh target/metal /opt/homebrew/bin/x86_64-w64-mingw32-gcc
WINMAC_DUALSENSE=1 tools/macos/repro-native.sh "$GAME"
```

The first DualSense reported by Apple GameController takes slot zero. While it is connected all XInput
slots are suppressed to avoid duplicate buttons from Wine. Disconnect it to return to Wine. Keyboard
input and the one-pad setting still work. `WINMAC_HOST_PADS=0` wins. Leave the separate XInput rumble
switch off. The touchpad click and Create both send View. Options sends Menu. The last 5% of trigger
travel counts as a full press.
For optional swipes and a fixed light color see [tuning](tuning.md).

With native feedback active, the [DualSense tab in F10](tuning.md#dualsense-page) sets grip strength,
soft vibration boost, short pulses, grip routing, trigger vibration, vehicle and adaptive resistance,
light bar, USB haptics and touchpad behavior. The native
input poll sends changes through entry 25, operation 6. The main queue applies them on its next tick.
An older bridge ignores the operation and the tab stays hidden. Saved choices survive reconnects.

GameInput's low and high motor levels control the strength and sharpness of one continuous Core Haptics
effect. With `WINMAC_DUALSENSE_SPLIT=1`, the low level goes to the left grip and the high level goes
to the right. A controller without both localities, or an engine that fails to start, falls back to
the combined effect. The other two levels drive L2 and R2 vibration independently when the title sends them.
The optional observers below add adaptive resistance and experimental USB audio. Use
`WINMAC_DUALSENSE_FEEDBACK=0` for input alone. The bridge drops stale output on reconnect, focus loss,
shutdown or 350 ms without a fresh request. It does not require changes to the Wine registry.

`WINMAC_DUALSENSE_PULSES=1` preserves brief grip effects. When both grips are silent at two
consecutive 120 Hz polls, the bridge plays the last nonzero low/high pair received between
them for one poll. Several pulses in one interval become one. A starting haptic player can
hold a request for up to four poll intervals (about 33 ms) from the original write. The
bridge discards any pending effect on focus loss or disconnect. This option leaves trigger
levels and the strength of each pulse unchanged. It cannot supply effects absent from GameInput.

Run `tools/metal/bridge/test-dualsense.sh` for the Mac and Rosetta synthetic tests. Add `--live` for a
60-second interactive check outside Wine. Squeeze each trigger separately for light feedback. Options
exits. In play, check one press per button, touchpad click, Create + Options, focus loss, disconnect and
reconnect on both USB and Bluetooth. Check that vibration stops on exit. No performance or hardware
compatibility claim is made from the synthetic tests.

Run `tools/metal/bridge/test-dualsense.sh --wine` after setup to exercise the Windows to Mac
controller interface without a game or controller. It builds a separate scripted bridge in
`target/metal-dualsense-test`. The test checks vehicle changes, F10 map interruptions, light
events, stereo haptic samples, mute, stale buffers and 64 reconnects. It runs the audio
callback in memory without opening an audio device. The standard Wine suite skips this test
because it needs the scripted bridge. Set `WINDOWS_CC` to override the MinGW compiler path.

#### Reading USB traces

With the audio observer installed, select Trace to measure the stereo mix without
queueing samples. Choose USB to resume playback on the DualSense page.
A nonzero active count only means a block contained at least one
nonzero input sample. Check the effective mode, USB gain, open state and
rendered frame count separately. Only the latter counts frames copied to
Core Audio, including silent frames. It cannot verify vibration.

Each summary gives pre-gain left/right RMS and positive-going zero
crossings. The latter track cycles of a simple tone but cannot identify a
sound or its frequency content in a complex mix. The maximum queue time
measures software buffering up to the callback, excluding device latency.
Each block expires after 45 ms, even if a newer block has arrived.

For wired playback, `WINMAC_DUALSENSE_USB_DETAIL=1` (Standard) boosts quiet
input by up to 2.5×. The default `2` (Strong) boosts by up to 6×. Both follow the
louder channel and use the same gain above 25% peak. A full-scale peak
passes at unity before the USB strength setting. Compare at the same
USB strength. The log's `usb_peak` and `usb_rms` measure frames delivered
to Core Audio after both gains, before the device volume. They do not
measure physical vibration. The original `peak` and `rms` measure the
game signal. This option has no effect over Bluetooth.

#### Optional vehicle resistance on R2

Rebuild the Metal bridge, then opt in for one launch with

```bash
WINMAC_DUALSENSE=1 WINMAC_DUALSENSE_NOTCH=1 WINMAC_DUALSENSE_TRACE=1 tools/macos/repro-native.sh "$GAME"
```

This experiment requires native pad input and feedback. At load time WinMac checks
the expected call before wrapping one vehicle routine in the mapped image.
The original routine still runs. WinMac reads the current vehicle state on the same thread and leaves
the files on disk, throttle input and speed control unchanged. Other builds skip the observer.
Look for `vehicle R2 observer installed` at startup. With tracing enabled, `vehicle R2 on` and
`vehicle R2 off` report changes sent to GameController.

The vehicle checks follow earlier GPL-3.0-or-later projects (see [NOTICE](../NOTICE)).
On macOS the bridge requests 20% strength in one of Apple's ten trigger zones (index 7, about
70% of travel). The force you feel can vary. Resistance takes priority over R2 vibration while
active. The bridge clears it on release, loss of focus, disconnect, shutdown or after 250 ms
without a fresh request. L2 and grip vibration remain independent.

Check that R2 moves freely on foot, then slowly squeeze it while driving a car. Check that you can
push through to full throttle. Exit the car, switch focus and reconnect the controller. Check for
stuck resistance after each transition. Repeat over USB and Bluetooth. The automated tests use a
simulated trigger and cannot measure physical force or verify driving behaviour.

To check just the controller, quit the game and run `tools/metal/bridge/test-dualsense.sh --live-notch`.
This opens a temporary Mac app. Click **Start test** and keep its window in front. Switching apps
pauses the timer and releases R2. The launcher saves the log under `target/controller-tests`.
Pull R2 slowly, releasing it fully between trials. Try R2 alone, then with Cross held (the vehicle
profile), then with Circle held (maximum resistance from 40% travel, only in this test).
Hold each button for a second before squeezing R2. Release both and try R2 alone again.
Options ends the test early. The log separates requests from the controller's reported mode,
load status and arm position. Responses can lag. The summary ignores the first 150 ms after
each switch. A missing load report is inconclusive. Check the physical feel separately.

#### Offline driving tests

Run `cargo test -p winmac --bin winmac -- vehicle_` for synthetic cases.
To replay a local trace, set `WINMAC_TEST_DRIVE_LOG` to an absolute log
path for this test command only and add `--nocapture` after the filter.
The native tests decode L2 events again and compare recorded brake flags.
For logs with road targets, run the same filter with `tools/macos/test-wine.sh`
in place of `cargo test` and use an absolute Windows path for the log.
The Wine fixture supplies recorded targets and synthetic pedal demands
to a simulated controls update. It verifies handoff, update counts and
pedal bounds. The log cannot reconstruct road geometry, actual vehicle
speed or every pedal sample. Keep all logs outside version control.

#### Optional adaptive speed limiter

Add `WINMAC_DUALSENSE_SPEED_LIMITER=1` to the R2 command above to opt in for
one launch. On the supported build, **F10 → DualSense → Adaptive speed limiter**
toggles the feature during play. Setting it to **default** follows the launcher.
A saved **on** cannot install it on a later launch without the switch. The
vehicle resistance setting still controls the physical stop independently.

The limiter uses the game's driving controls and road target. It can alter gas
and braking while accelerating. The target can differ from the posted limit.
Hold R2 against the 70% stop on a straight road. Brake or squeeze R2 to 88%
to override. After an override, hold a partial pull and let the game's re-arm
timer clear. Coasting with zero throttle leaves the pedals alone and does not restart
the timer. When R2 is at rest (5% or less) and another device accelerates, the game
keeps its normal timing and throttle control. The original lookup runs before WinMac
checks the limiter. WinMac sets the limiter flag only if it is clear and releases its
own request in the same update, even if there is no next controller frame. If a brake or full-throttle override is still counting down, the
remaining delay applies when you accelerate again. Loss of focus, a disconnected
pad or a mismatched vehicle returns control to the normal driving routine.

An earlier Windows implementation (see [NOTICE](../NOTICE))
provides the driving routine's layout. WinMac checks
both calls and the intervening instructions before changing the mapped image.
With tracing enabled, look for `adaptive speed limiter installed` at startup.
During play, `DualSense speed limiter` reports transitions between `Normal`,
`Coasting`, `Rearming` and `Held`. After a simple lift, look for `Coasting`
followed directly by `Held` on a partial pull. A valid `target_mps` is the
game's target in metres per second. Compare the same route and vehicle with
the switch off and on. Check braking through a stop and reverse from rest.

#### Optional brake resistance on L2

Add `WINMAC_DUALSENSE_BRAKE=1` to the R2 command above. Both switches default to off.
The brake option also checks the original controller handler before observing effect changes
in the mapped game. A successful load prints `title effects installed` and `brakes=true`.

While the vehicle observer is active, the exact ten-zone
heavy-brake preset
on the left trigger requests the same 20% stop at about 70% travel. The title decides when to
send it. WinMac does not infer speed, direction or braking from trigger input. An L2 release,
unrecognized L2 effect, change of vehicle, loss of focus, disconnect or 250 ms without a vehicle
update clears the stop. Other effects on R2 and the grips stay independent.

With tracing enabled, compare `DualSense title effect` with `target_id=2` to `vehicle L2 on` and
`vehicle L2 off`. The first describes the game's request. The other two describe what the
bridge sends to the controller. Look for `L2 brake load reported` to confirm that GameController
actually reported resistance. The standalone R2 test cannot verify the game's brake signal.
Check L2 on foot, reverse from rest, then drive forward and brake. Hold through the stop into
reverse and check whether the resistance clears. Verify these transitions in the same car.

To enable early braking, also set `WINMAC_DUALSENSE_EFFECTS=1` and
`WINMAC_DUALSENSE_EARLY_BRAKE=1`. This prepares the same stop when the
lighter L2 curve is active, the R2 stop is available, R2 is at least 15% down and L2 is
at most 5% down. The initial window expires after 2.25 seconds of coasting or 500 ms
after L2 passes 5%, whichever comes first.
Changing the effect cancels preparation immediately. A recognized brake takes over
without resending the stop. Holding only L2 from rest cannot start preparation.
The game can still send its own brake effect. This test has no signed speed signal,
so check quick changes into reverse separately. Neither trigger input is altered.

Early braking includes retry by default. Set `WINMAC_DUALSENSE_BRAKE_RETRY=0` before
launch to keep only the initial window. Setting it to `1` cannot enable early braking by itself.
After at least half a second of continuous qualifying throttle on the same light
curve, preparation can last up to 3.75 seconds from the last qualifying sample.
Returning L2 to 5% or less before its 500 ms deadline lets a new pull use a fresh
500 ms within that same coast. A held pull that times out loses this extra window.
A brake confirmation, effect change, missing R2 stop, expired vehicle, change of
car or loss of focus clears the extension. Neither a tap nor a release extends the coast.

This opt-in does not determine direction. A quick stop followed by reverse while
the light effect persists may still encounter resistance. Compare a three-second
coast, three quick taps, reverse from rest and holding through a stop. A `stop=retry`
crossing means only the extra window requested the stop. Offline bridge tests simulate
the same pulls with the default, explicit retry and retry disabled.

Retry also recognizes an alternate pair of L2 curves. Switching profiles
clears the previous preparation. The alternate light curve requires the same
throttle and release checks. The stronger curve can occur during coasting, so it
only confirms a pending pull on that profile with L2 above 5%. The hold ends
on release, a changed effect or after one second, whichever comes first.
The trace labels these hints `AlternatePrepare` and `AlternateConfirm`.
They do not independently request a brake stop. Check the crossing and load
reports as well as the hints. Test a five-second acceleration, brake to a stop,
release both triggers for five seconds, then reverse for five seconds.

With `WINMAC_DUALSENSE_TRACE=1`, compare the packet numbers on `L2 preparation`,
`L2 crossed 70%` and the title effect. The crossing reports the requested stop on
the first sample at or beyond 70% in a pull. Check the load report separately.

#### Experimental controller observers

Each requires a native DualSense on the supported Series build. The switches below are optional.
Use a matching build of the Metal bridge. The launcher can install the observers before
the title starts, then the [DualSense page](tuning.md#dualsense-page) controls them live.
The build check and the expected controller, mixer and camera entries protect other builds.
Controller effects and gestures are local to the native route. Keep Wine rumble disabled
if your setup needs the XInput workaround.

```bash
WINMAC_DUALSENSE=1 WINMAC_DUALSENSE_NOTCH=1 WINMAC_DUALSENSE_BRAKE=1 \
WINMAC_DUALSENSE_EFFECTS=1 WINMAC_DUALSENSE_MAP=1 WINMAC_DUALSENSE_AUDIO=1 \
WINMAC_DUALSENSE_TRACE=1 WINMAC_PROMPTS=auto tools/macos/repro-native.sh "$GAME"
```

**Effects and lights.** With the vehicle observer, `WINMAC_DUALSENSE_EFFECTS=1`
reads effect changes for both triggers and the light bar. Each trigger can receive
a single position, a range, a slope, a ten-zone curve or single- or multi-zone
vibration. The bridge normalizes strengths, positions and frequency to Apple's
[trigger modes](https://developer.apple.com/documentation/gamecontroller/gcdualsenseadaptivetrigger).
The physical force and frequency need comparison on a controller. Each side releases
independently. Non-vehicle effects expire after two seconds without a new request.
A vehicle stop takes precedence over vibration on its side. The brake observer also
recognizes an additional recorded L2 profile.
Its presence during braking and absence during reverse on this build need a driving test.
A trigger stop changes the feel only. It does not control road speed.

**Touchpad.** `WINMAC_DUALSENSE_MAP=1` installs a callback in the open world map.
Lift before starting a drag. A single finger pans and changing the distance between two
fingers zooms around the center. A click, loss of focus, entering F10 or a gap longer than
250 ms clears pending movement. Map motion goes directly to the active camera. It cannot
issue driving commands. Compare one and two fingers while opening and closing the map,
then repeat in F10 and check that the menu selection stays still.

**USB haptics.** `WINMAC_DUALSENSE_AUDIO=1` enables the
PadHaptics
observer and defaults to USB playback. The observer is off by default.
For a measurement without playback, select **Trace only** or set
`WINMAC_DUALSENSE_AUDIO_MODE=1`. This mode logs activity, peak and RMS, with timestamps
and buffer counts, without opening audio output or saving samples. A stored F10 choice
overrides the launch mode. Choose **Default** in F10 to follow the launcher.

Run `tools/metal/bridge/test-dualsense.sh --probe-usb` to check the device format without
playing anything. With the game closed, `--probe-usb-output` also queues about 200 ms
of silence. It checks that the output callback runs and closes the stream. Both the probe
and the live USB path disable and verify all input streams for their own callback before
starting. Other clients keep their current routing.

The experimental `USB` mode needs one native DualSense and one matching four-channel USB
endpoint at 48 kHz with interleaved Float32 output. USB strength defaults to 10
with Strong detail enhancement. Only channels 3 and 4 receive samples in the ordinary build. The separate speaker trial
below also uses channels 1 and 2. Neither build selects a system output. The queue holds at most 2,048 frames and discards queued samples after a 45 ms gap in input.
USB playback releases the grips to ordinary vibration if the device is muted, its
level is unavailable or the stream stalls. F10 reports the current status. Bluetooth
uses GameController feedback. [Sony's compatibility notes](https://www.playstation.com/en-us/support/hardware/pair-dualsense-controller-bluetooth/)
do not list native Mac support for the full haptic feature. A supported endpoint and
rendered samples do not prove that the actuators moved.

**Wired comparison with the game closed.** Run
`tools/metal/bridge/test-dualsense-usb.sh` for offline checks or add `--inspect`
to read the USB endpoint, gamepad and available output controls. With just one
DualSense wired and Bluetooth disconnected, `--compare` sends short left and
right cues. The comparison makes two nonexclusive HID output requests
with the emulated rumble flags clear, as described in
[SDL's PS5 driver](https://github.com/libsdl-org/SDL/blob/main/src/joystick/hidapi/SDL_hidapi_ps5.c).
The test leaves the system output, volume, microphone, triggers and lights alone.

| Cue | What to compare |
|---|---|
| A | USB alone before this process starts GameController feedback |
| B | Same USB cue after the first mode request |
| C | Ordinary Apple grip vibration on both sides |
| D | USB with the Apple player stopped and engine open |
| E | USB after requesting engine shutdown |
| F | USB after another mode request |

Record which letters you felt. If B or F restores a missing cue, investigate
mode selection. If D fails but E works, investigate engine lifetime. C alone
does not prove the USB output is usable. A successful write only means the OS
accepted the report. Use **Trace only** for comparisons with ordinary vibration.

#### USB recovery

The standard bridge now includes wired recovery. The older `--usb-audio-trial`
build flag remains compatible. When USB playback opens, the bridge requests
audio mode from one matching wired pad. It repeats that request after trigger
changes, including release. It waits 50 ms for paired changes to
settle and limits that wait to 125 ms during continuous updates. Unchanged
trigger settings do not cause new reports.

USB playback reserves the grips for 250 ms at startup and after each buffer
consumed from the game, including quiet passages. Empty callbacks cannot
extend the reservation. A stalled stream, missing device, or failed or
timed-out request allows Apple vibration again. Switch to Trace and back to
USB to retry. Check the first effect after a quiet interval and after applying
and releasing each trigger. Return to Trace for conventional vibration and
check a Bluetooth reconnect separately.
A successful HID request does not tell us which pulses a player felt.

#### Temporary USB volume

The Advanced option **Temporary USB volume** (`WINMAC_DUALSENSE_USB_VOLUME=1`) is
off by default. The permission is saved like other launcher choices. The
helper attempts restoration when playback ends. Choose it before launch and keep the
controller wired with the headphone jack empty. Lower USB strength in F10 for gentler vibration.

USB discovery, stream setup and speaker routing run on a serial device queue separate
from the 120 Hz input timer. A route change silences buffered audio immediately and
discards replies from the old route. The bridge checks the output level every half second while open. A level
at or below −90 dB, a mute flag or an unreadable level prevents USB playback.
Ordinary vibration remains available. With permission, only the low-level case
can start the helper beside the bridge. It checks the device UID, USB format,
headphone jack and both macOS default outputs before raising the pad to −12 dB.
It never clears a mute flag or writes the Mac’s default output. A manual volume
change takes priority. Switch to Trace and back to retry after correcting a problem.

The helper restores the saved level when USB playback ends, focus is lost or
the game exits. A pipe closes even if the process crashes. If the pad disappears,
the helper waits up to 90 seconds for the same UID. It checks that the wired
pad is still present and reads back the level on a live audio device after
250 ms. On reconnect, ordinary rumble remains available while the previous
helper finishes. The new helper allows up to two seconds for the wired gamepad
and its audio output to become available. It matches the same controller by UID
even if macOS assigns a different device number. If the first volume or UID
read fails, the bridge checks again before deciding whether to adjust it.
An interrupted helper, a long disconnect or switching the controller to a default
output can leave the temporary level in place. Before raising it the helper saves the
original dB value in a private file in `.winmac-dualsense` under the Wine prefix
(Application Support outside Wine). The filename uses a SHA-256 digest of the audio UID.
If it cannot safely save and lock the record, it skips the adjustment.

On the next opted-in selection with the same UID and prefix, an isolated output and a
clear jack, the helper restores an outstanding −12 dB adjustment before starting another.
A different manual level wins. A manual selection of exactly −12 dB looks like the
temporary level. Recovery cannot run while the option is off, with a different UID or
prefix, or when macOS reports the pad as a default output. Verify the level if in doubt.
The helper is an optional build. No system service or driver is installed.

#### Wired controller speaker trial

This is opt-in on the supported Series build. Setup and the launcher updater build the separate
speaker bridge alongside the standard bridge. For a manual developer build, run

```sh
sh tools/macos/metal-bridge.sh target/metal-speaker-trial /opt/homebrew/bin/x86_64-w64-mingw32-gcc --speaker-trial
bash "Build Launcher.command"
```

In the DualSense dialog, choosing **Controller speaker → On** enables **USB audio observer** and
**USB speaker trial** for the next launch. The launcher selects the trial bridge.
When FSR 4 is selected, its bridge also supports the wired speaker. If that bridge
is missing or outdated, the trial bridge keeps speaker support with MetalFX temporal.
The F10 speaker switch can mute or resume sound without changing the upscaler.
This leaves the hardware volume permission and any explicit trace or mute settings alone.
From the shell set
`BRIDGE_DIR=metal-speaker-trial`, `WINMAC_DUALSENSE_SPEAKER=1` and the existing
native input, feedback and audio observer switches. With one USB DualSense,
set **USB haptics** to USB and **USB strength** above zero. In F10 switch
**Controller speaker** on and start with **Speaker volume** 3. A saved F10
choice wins over its launcher default. The speaker shares the [USB output level](#temporary-usb-volume) with the grips.

The supported Series build's trial can mirror voices that the title directs to its
controller output (selector 6). It adds a mono send after the normal output
is built. Ordinary dialogue, music and effects are never selected by name or
taken from the main mix. A call, navigation prompt or minigame cue is only
eligible if it uses this route. Specific scenes still need listening tests.

With the wired speaker enabled, **Police scanner** defaults to **Dispatch**.
It follows the game's front-end scanner audio as soon as the game sends it.
There is no need to change a setting after unlocking the scanner. An explicit
**Off** stays off and leaves other controller sounds alone. Older settings saved
as `on` select Dispatch. **Environmental radio** copies the positional group.
**Automatic** gives dispatch priority and resumes environmental audio after
80 ms without a dispatch signal. Normal game output stays audible.
When the wired speaker is ready, select **Test speaker** and press Cross or
Enter for two rising notes. The notes briefly replace the controller copy.
This action is never saved. An absent or ambiguous USB pad,
missing jack status, headphones in the pad, or an unavailable bridge disables
the copy. Switching away, disconnecting, or turning the copy off clears its
queues. All original game sends remain intact, including when there is no
room for another send or when the controller disconnects.

The F10 volume curve keeps level 3 at its original chime amplitude. Level 5
is 7.1 dB above 3. Level 10 is 7.6 dB above the previous maximum for the
same chime. For radio audio, a peak follower raises quieter passages by up
to 4.1 dB and releases over 120 ms. The test notes bypass this compression.
Both paths use a soft limiter above 40% of digital full scale, with a 50%
ceiling. The speaker's hardware setting and the two grip channels are unchanged.

With `WINMAC_DUALSENSE_TRACE=1`, compare an idle interval with separate
phone dialing, connected speech, a GPS turn, and a dispatch. The log records
selector 6 visits, successful extra sends, and separate block counts and
peaks for the controller group and each scanner source. A nonzero visit
count by itself does not confirm that a voice reached the speaker. Speaker
status includes the mode and volume, even when only the level changes.
Playback summaries include input and output peak and RMS, digital gain,
limited, dropped, stale and invalid sample counts, and chime frames and
completion. A chime request can be accepted before any samples play.
These counters measure digital output. Only listening confirms audibility.
No audio recording is saved.

Run `sh tools/metal/bridge/test-dualsense-speaker.sh` for offline checks on
both architectures. `target/test-dualsense-speaker --inspect-jack` reads
jack status only. The optional standalone `--speaker-test` needs a single
foreground wired pad set to −12 dB with no headphones. A plays two notes,
B adds grip pulses, C adds the vehicle stops. The program releases the stops
and selects the jack on exit. With the same setup, `--volume-test` plays
two rounds of identical notes at three different F10 levels with no vibration.
Neither test sets the device volume. Keep the cable connected. The scripted
Wine test uses synthetic samples only.

#### DualSense diagnostics

`WINMAC_DUALSENSE_TRACE=1` writes one summary per active second and flushes it on focus loss,
disconnect or shutdown. All lists use GameInput order (low, high, L2, R2). `calls` counts accepted
requests and `nonzero` counts those above zero for each motor. `replaced` counts writes superseded
before the next controller tick. A replacement can be an identical value or a deliberate stop.
`short_pulses` counts quiet poll intervals with a recent nonzero grip pair in between, even
when preservation is off. `preserve=1` indicates that the option is enabled. To compare the
two modes, the synthetic test moves a 4 ms pulse through 100 equally spaced start times.
At a simulated 120 Hz the mock player starts 48 times by default and 100 with preservation.
`request_peak` and `output_peak` use a 0–65535 scale. Output grip values describe the low and high
levels passed to the player before the strength curve. Trigger values include the vibration setting.
In combined mode the two grip numbers describe the inputs to the same player.
For a normalized grip level `x`, boost gives `x * (1 + k * (1 - x)^2)` before grip strength scaling.
Off, light, medium and high use `k` of 0, 0.5, 1 and 2. At full grip strength, medium raises a 10%
request to 18.1%. The synthetic tests check all 65,536 levels for each curve and changes to held effects.
Peaks can cross a second boundary while a player starts. These are software measurements.
Check the physical vibration separately. The brake option also logs changes to the L2 effect
kind and the strengths of unrecognized ten-zone curves. The trace omits button presses and
stick and trigger positions.

#### PlayStation button pictures

`WINMAC_PROMPTS=playstation` redraws the button icons in memory for the supported Series build only.
It works separately from controller routing, including with a controller read by Wine.
`WINMAC_PROMPTS=auto` uses native PlayStation symbols, keyboard and mouse key caps or
the original Xbox symbols according to deliberate input before the one-pad merge.
Small stick drift and held buttons do not change devices. The settings diagram is unchanged.
Native DualSense input on Metal defaults to **Follow input** when game controllers are enabled.
An explicit choice takes priority. Xbox layout and other builds keep their original pictures.
Check for `PlayStation symbols enabled` during a load-only run and compare the pause menu
and HUD in play. No controller, icon movie or game file is distributed with the code.

The icon renderer, format readers and loader helpers are from
[prex-xo's WinMac port](https://github.com/sahib453/WinMac/pull/21) of
earlier GPL-3.0-or-later projects (see [NOTICE](../NOTICE)) (commit `a16f0bf` of the WinMac port).
Automatic prompts follow the active input and use the PC key bindings.

#### Wine controllers

Connect the pad to macOS before play. **Controls → View and edit… → Controller** maps each physical button to a game button across all pads. For example, `pad_a = B` and `pad_b = A` swap Cross and Circle on DualSense. Analog triggers and stick axes keep their original functions. The launcher combines pads with keyboard and mouse by default. Set `WINMAC_ONE_PAD=0` for separate slots, or `WINMAC_HOST_PADS=0` for keyboard and mouse only.

Run `./setup.sh` again to add controller support to an older install, then reconnect the controller and restart the title. Setup builds checksum-verified x86_64 SDL2 2.32.10 (controller, joystick and haptic support, without audio, video or rendering) and rebuilds Wine's HID bus. No game files or saves need to change.

Wine's HID bus delegates gamepads to SDL; building it with `--without-sdl` can leave even an Xbox pad invisible to XInput. SDL supplies the controller mappings and macOS GameController support. A controller must first be recognized by macOS. The keyboard stand-in above remains available when no pad is connected.

Tested: a wired Xbox 360 adapter (045e:028e) on an M1 Max (buttons, D-pad diagonals, sticks, triggers, rumble and menu input) and a wireless Xbox controller. The launcher sets `WINMAC_PAD_RUMBLE=0`; `WINMAC_PAD_RUMBLE=1` turns rumble on. An Xbox One S or Elite 2 controller that connects over Bluetooth LE but gives the title no input may need the optional `WINMAC_WINE_XBOX_BLE=1` build (see the switch reference).

PlayStation pads (Sony, vendor 054C) need one registry value in the title's Wine prefix as well. For a DualShock 4 or DualSense, Wine's HID bus prefers the raw HID device over SDL's (`is_dualshock4_gamepad` and `is_dualsense_gamepad` in `dlls/winebus.sys`), and the raw device is not a gamepad to XInput, so the pad stays invisible even with SDL. The Mac launcher and setup set `DisableHidraw` to 1 in the dedicated play prefix if SDL is installed and the value is absent. Existing values and custom prefixes are left alone. Quit Wine and reopen the game if the bus was already running. To configure it manually with the game closed, run

```sh
WINEPREFIX=<the title's prefix> target/wine-cx/bin/wine reg add \
  "HKLM\System\CurrentControlSet\Services\winebus" /v DisableHidraw /t REG_DWORD /d 1 /f
```

`tools/macos/winmac.sh` uses `target/wineprefix-play` unless `WINEPREFIX` is set. `DisableHidraw` turns the raw HID bus off for every device. The narrower choice, not tested, is the DWORD value `Hidraw` = 0 in the key `HKLM\System\CurrentControlSet\Services\winebus\Devices\054C/09CC` (one pad model; `Devices\054C` covers every Sony device). To keep raw HID enabled, set the same DWORD to 0.

With `DisableHidraw` = 1 and SDL2 2.32.10 in Wine's HID bus, a DualShock 4 (054C:09CC) shows `creating non-hidraw device 054c:09cc` in a `WINEDEBUG=+hid` trace, is connected in XInput slot 0 on the USB cable, and moves the player character and the camera in play over Bluetooth. A DualSense (054C:0CE6) works the same way on an M4 Max. Rumble on PlayStation pads is not tested.

The build stamp includes SDL2, so setup upgrades existing installs once. Wine's configure must find SDL2 or the build stops. The shared library is installed with `install` rather than overwritten in place, so Rosetta does not keep an old cached code signature.

## CrossOver's Wine is patched

`tools/macos/build-crossover-wine.sh` applies the patches in `tools/macos/patches` to CrossOver's source.

### `wineserver-view-tree.patch`: memory views in a tree

Wine's server keeps a process's memory views in a list and walks the list on every map and unmap request (WineHQ bug 60868). The patch also keeps them in a red-black tree by base address, so those requests take O(log n). The protocol is unchanged. On an M5 Pro with 20,000 live views, a remap pair took 105 to 124 µs on CrossOver's server and 30 to 32 µs on the patched one (six rounds each), and the whole Wine test suite passed with the patched server.

### `ntdll-skip-host-mappings.patch`: thread stacks past host mappings

To find room for a new thread's stack, Wine's `try_map_free_area` tries an address and, if something is mapped there already, moves on by one 64 KiB granule. Memory that the host maps outside Wine, such as Metal's, looks free to Wine, so the search stepped through gigabytes of it one granule at a time with `virtual_mutex` held, and every page fault, `VirtualQuery`, `VirtualProtect` and `GetWriteWatch` of the other threads waited for that lock. On an M3 Max with the Series S profile each thread the title made took about 2.5 s, and the intro ran at 0.1 fps with frames of 7.6 s; stack dumps showed one thread in `NtCreateThreadEx` → `virtual_alloc_thread_stack` → `map_view` → `try_map_free_area` → `mach_vm_map` and the others waiting for `virtual_mutex`.

With the patch, a failed address asks `mach_vm_region` for the mapping in the way and moves past it. Every address it skips overlaps that mapping, so no free area is missed. The same intro runs at 20 to 30 fps, and the longest wait for the lock fell from 2.5 to 7 s to 27 ms. World frames with the Series X profile are unchanged: the title does not make threads there at that rate.

`WINMAC_WINE_ADDR=1` (off by default, not measured on a Mac) avoids those scans on an unpatched Wine as well: under Wine `xmem::low_guards` leaves 2.75 GiB of bottom-up slack below 4 GiB (keeping the top ~1 GiB below 4 GiB reserved for 32-bit `XMemVirtualAlloc` requests; `WINMAC_LOW_GUARDS=0` disables the low-address guards), and DirectStorage's whole-section and fallback `xmem` views ask for addresses at or above 2 TiB through `MapViewOfFile3`.

### `ntdll-futex-lock-sleeps.patch`: a held wait-on-address lock no longer stops the game

Wine keeps the waiters of `WaitOnAddress` (which Rust's mutexes and condition variables, SRW locks and Windows condition variables all use) in 256 queues, each behind a lock that only spins. Wine gives a thread of idle priority the lowest macOS priority, so when such a thread is taken off its core with the lock held, the threads waiting for the lock keep the cores busy and it is not run again. On an M4 Pro a title thread of idle priority was caught in `RtlWakeAddressSingle`, waking a DirectStorage worker, with 12 to 14 of the 14 DirectStorage workers in `spin_lock` for the same queue: no frame for about 60 s with every core busy, and 30 s in the title crashed in its own code (`write 0x0` in `crashes.log`). It was caught twice in an hour of play, once during a Time Machine backup and once with none running.

With the patch a waiter spins 1024 times and then sleeps, 50 µs eight times and then 1 ms at a time, so the holder gets a core. Whether a freeze was this one shows in the stacks WinMac writes after 5 s with no frame (`WinMac: no frame for 5 s`): many threads with `ntdll.dll+0x3c4..` or `ntdll.dll+0x3c8..` as their first frame (where `spin_lock` is in CrossOver 26.3's `ntdll.dll` without the patch).

### `setupapi-devinst-lock.patch`: a crash when a controller appears

Wine's setupapi keeps its table of device ids without a lock. Both XInput modules enumerate from threads of their own, so when a controller first appeared one could read the table while the other was making it, and the game ended with `0xc0000005` in `setupapi.dll`. The patch puts a lock around the table. With 24 threads enumerating at once in a fresh process, 6 of 48 processes ended before and 0 of 48 after (M5 Pro, macOS 27.0.1).

### `coreaudio-follow-default-output.patch`: sound follows the default output

CrossOver's `winecoreaudio.drv` opens each playback stream on the output device that was the default when the stream started (`kAudioUnitSubType_HALOutput` pinned to that `AudioDeviceID`). Plugging in or taking out EarPods, connecting AirPods, or picking another output in Control Center then leaves the title playing to the old device, or to none, until it is restarted. With the patch a playback stream opened on the default device uses `kAudioUnitSubType_DefaultOutput`, which CoreAudio moves to the new default device and resamples on its own; the stream's latency, stream and volume queries ask the unit which device it is on now. `WINMAC_AUDIO_FOLLOW_DEFAULT=0` gives the pinned behaviour back.

### `coreaudio-vanished-output.patch`: the sound comes back after a switch

Taking out AirPods mid-game, or connecting them after the start, still left the title silent until a restart: a following unit whose device goes away can stop pulling, the title's spatial stream stays full, and the title opens new streams on the endpoint it had at the start, which is either gone (pinned to no device) or still there (pinned to the old device). With the patch every playback stream follows the default output, a following stream starts its unit again whenever the default output changes (`winmac_coreaudio: the default output changed to <id>: stream <p> started again` on stderr), and a request for a playback device that is gone is answered from the default output.

The title's sound reaches macOS's screen recorder (`screencapture -v -A` and ScreenCaptureKit, in a whole-display capture and in a capture of the title's app alone) when **Include System Audio** is ticked in the Options menu of Cmd+Shift+5. ScreenCaptureKit lists the title as an app named `wine` with no bundle identifier, so a recorder that offers apps to pick by bundle identifier (OBS's per-application audio, for one) may not offer it: record the whole display's audio there instead.

### `mmdevapi-spatial-stream-release.patch`: a released spatial stream stops its timer thread

The title plays through Wine's spatial audio (`ISpatialAudioObjectRenderStream`) and reopens that stream often, about a dozen times a minute in play. In CrossOver's `mmdevapi` every spatial audio object holds a reference on its stream, and the title releases the stream before its objects. So each released stream, its audio client and the client's `audio_client_timer` thread stayed alive, the thread waking every 10 ms. After two hours one session held 1506 such threads of 1628 in the process; `sample` showed most of their time in `cthread_yield`, and the process at 190 % CPU while the title was frozen.

With this patch the objects no longer hold the stream. When the title releases it, the audio client and its timer thread stop at once; objects the title still holds keep only the stream's lock and object list, and `GetBuffer` on them returns `SPTLAUDCLNT_E_RESOURCES_INVALIDATED`, which is what Windows answers for a stream that is gone. `tools/macos/tests/mmdevapi-spatial-stream-release.sh` opens a stream with two objects, releases the stream first and checks that the process has no `audio_client_timer` thread left (it needs `x86_64-w64-mingw32-gcc`, from Homebrew's `mingw-w64`). The patch changes `dlls/mmdevapi/spatialaudio.c`; `build-crossover-wine.sh` rebuilds that DLL and puts it in the installed Wine and in `target/wineprefix-play`.

### `winemac-fullscreen-mask-offset.patch`: the green button's full screen is not black

With the game window on an external display to the left of the built-in one (the external at x = -2560 in the virtual screen), the green button's full screen showed black with a strip of the picture 4 points wide at the left edge; Option-green (maximize) was fine. The game kept rendering and the Metal layer was presented at the screen's size: the black is Wine's. When a window covers its monitor and its window rect differs from its visible rect, `macdrv_WindowPosChanged` asks the Cocoa window for black bars (`setMask:`) that cover everything but the window rect. `setMask:` draws in the content view's coordinates, whose origin is the visible rect's, but the window rect is in the virtual screen's: here the stand-in window, captioned, had its frame hanging 4 points outside the screen, so Wine asked for bars, and the hole landed at the virtual screen's x = -2564 to 4, that is, 4 points of the view. The code is the same in upstream Wine.

With this patch the hole is the window rect offset by the visible rect's origin, so a window whose frame hangs outside its monitor gets no bars and one in an emulated display mode smaller than its monitor gets them around it. The patch changes `dlls/winemac.drv/window.c`; `build-crossover-wine.sh` rebuilds `winemac.so` (the Mac driver's Unix library) and installs it.

### `coreaudio-underrun-cushion.patch`: the output stream says when it ran dry

The title plays through one of Wine's spatial audio streams, which writes one 10 ms period at each of the driver's timer events into a 30 ms buffer. When CoreAudio asks for more than the buffer holds, `winecoreaudio.drv` fills the rest with silence and records nothing, so a log could not tell a gap made here from a mixer that fell behind. With the patch the driver counts those callbacks, and with `WINMAC_AUDIO_DIAG=1` a stream that ran dry writes a line every 5 s of audio:

```
winmac_coreaudio: stream 0x... ran dry 4 times in the last 5 s (4 in all, 128 frames of silence), held 992, callback 512, period 480, cushion 0, waits 0, event-driven 1
```

`held` is what the buffer had after the last write, `callback` what CoreAudio takes at a time, both in frames. A few such lines in the seconds after a stream opens are usual (0.7 ms of silence each on a 24 GB M5 Pro); lines that keep coming while playing are heard as crackle.

`WINMAC_AUDIO_CUSHION_MS=<1 to 100>` is off unless set. With it an event-driven shared playback stream waits at its start, and again after it ran dry, until that many milliseconds are held beyond one callback (or that long has passed), and its buffer is that much longer than the size the client is told, so a full period still fits on top. It adds that much latency. With 20, two runs on a 24 GB M5 Pro had no `ran dry` line where runs without it had 2 to 10; whether it helps a Mac whose sound crackles has not been measured. Unset or 0, playback is exactly Wine's.

**Experimental adaptive output.** Set `WINMAC_SPATIAL_QUEUE=1` to try a WinMac
output worker for 48 kHz static float objects. Leave it unset to use the usual
spatial stream. This path uses shared WASAPI and requires no custom Wine audio
modules. With Wine builds that add a driver cushion, use
`WINMAC_AUDIO_CUSHION_MS=0` for a comparable test. Select the output device
before starting. This mode requires a supported static speaker mask. It does
not implement dynamic objects, per-object volume or position changes, end-of-stream
trimming or live device switching.

The worker asks for 256-frame packets. On a device with enough capacity it
primes at 11 packets and targets at most 12 (about 59–64 ms). A low reserve
raises the ceiling to 16 packets, then up to 18 (85–96 ms) for repeated dips
or depletion. Playback stays active while requests speed up to refill. After
15 seconds without another low reading, the ceiling falls by one packet every
three seconds until it reaches the initial target. This trades latency for
more tolerance of scheduling gaps. A long enough stall can still cause silence.

Compare the same workload and output device. The five-second `WinMac PCM queue`
lines report `pad`, `low_water` and `limit` in frames, cumulative client `starts`,
and `dry` episodes observed when padding hits zero. The latter is a proxy for
starvation, not a count of audible glitches or CoreAudio underruns.

**Reading a stuttering run.** Start with `WINMAC_AUDIO_DIAG=1` and keep the log (`tools/macos/play-logged.sh`, or "keep log" in the app):

| In the log | What it means | What to try |
|---|---|---|
| `audio diag` lines with `mixer_hz` under 187 (summarize with `python3 tools/macos/mixer-summary.py < run.log`) | The title's mixer made fewer than its 187.5 blocks a second: other work held it back | Check that `WINMAC_SLEEP_DIRECT` is not `0` (on by default on native Metal: Wine's yield before each `Sleep` held the mixer's pacing back while the CPU was busy). `WINMAC_AUDIO_PRIORITY` and `WINMAC_PROCESS_PRIORITY` are on by default on native Metal; check for the `audio thread priority elevated` line, quit other programs, and try `WINMAC_DSTORAGE_WORKERS=4` |
| `winmac_coreaudio: ... ran dry` lines that keep coming | The output buffer had too little for CoreAudio | `WINMAC_AUDIO_CUSHION_MS=20` |
| `spatial audio diag` with `returned_full` above 0 | A full buffer was not free again within 40 ms | Report it with the log |
| None of these | The gaps are in what the title mixed (decoding), not in its timing | Report it with the log |

### Rebuilding after a patch changes

`./setup.sh` compares a stamp of the patches with `target/wine-cx/.winmac-patches`. A Wine built before a patch was added or changed, or before SDL2 support, gets only its server, `ntdll.so` (ntdll's Unix library), `ntdll.dll`, `winebus.so` (the HID bus) and `winecoreaudio.so` (the CoreAudio driver) rebuilt and installed, which takes a few minutes, because `make install` would put Wine's own DLLs back over D3DMetal's, and D3DMetal replaces none of those five. A patch that changes anything outside `server/`, `dlls/ntdll/unix/`, `dlls/ntdll/sync.c` and `dlls/winecoreaudio.drv/coreaudio.c` needs a new Wine: remove `target/wine-cx` and run `./setup.sh` again.

`./setup.sh` compares a stamp of the patches with `target/wine-cx/.winmac-patches`. A Wine built before a patch was added or changed, or before SDL2 support, gets only its server, `ntdll.so` (ntdll's Unix library), `winebus.so` (the HID bus), `winecoreaudio.so` (the CoreAudio driver) and `winemac.so` (the Mac driver) rebuilt and installed, which takes a few minutes, because `make install` would put Wine's own DLLs back over D3DMetal's, and D3DMetal replaces none of those five. A patch that changes anything outside `server/`, `dlls/ntdll/unix/`, `dlls/winecoreaudio.drv/coreaudio.c` and `dlls/winemac.drv/window.c` needs a new Wine: remove `target/wine-cx` and run `./setup.sh` again.

`tools/macos/patches-optional` holds patches applied only on request (`WINMAC_WINE_XBOX_BLE=1`, `WINMAC_WINE_GAME_MODE=1`, below).

## D3DMetal: differences and workarounds

### Run-time HLSL under Wine

Under Wine, `D3DCompile` is Wine's HLSL compiler (vkd3d-shader). In CrossOver 26.3's Wine it differs from Microsoft's compilers in four ways that matter here:

- It ignores `[RootSignature]` (warning W5302) and writes no root signature into the bytecode, so `CreateRootSignature` on that bytecode fails with `E_FAIL`. Run-time compute shaders are built with `compute::pipeline` in `winmac-gpu`, which serializes the root signature itself.
- `RWByteAddressBuffer` has no `Load`, and `RWStructuredBuffer` stores are not implemented. The depth converter in `twin.rs` reads its scratch buffer through a structured view and writes it through a raw one.
- Shader model 5.1 resource arrays are not implemented, bounded or unbounded (`E_NOTIMPL`), and `NonUniformResourceIndex` is not defined. So `lists_share_a_table_and_copies_keep_their_views` and the memory test skip under Wine. Embedding FXC's bytes instead is ruled out by the repository's policy check, which refuses long runs of embedded hex outside `shaders/replace/` ([asset-policy.md](asset-policy.md)).
- It still compiles plain `cs_5_1` shaders, and D3DMetal runs their bytecode.

### The indirect argument clamp

The argument clamp (`winmac-gpu/src/indirect.rs`) has a 64-thread form that neither CrossOver's `d3dcompiler` (E5005 on `RWByteAddressBuffer.Load`) nor any `dxcompiler.dll` under Wine can build. Without a DXC, WinMac falls back to a one-thread form (`WORDS_SOURCE`) that reads its buffers through structured views and charges every record in a single thread, with the same results. `tools/macos/winmac.sh` builds the 64-thread form at build time with the DXC that D3DMetal ships, which signs its output.

With a DXC of your own, set `WINMAC_HELPER_DXC` to a native DXC executable, or use the Wine wrapper with an x64 Microsoft DXC distribution. The compiled shader stays in Cargo's build output:

```sh
export DXC_WINE="$WINE"
export DXC_EXE="/absolute/path/to/dxc.exe"
export WINMAC_HELPER_DXC="$PWD/tools/macos/dxc-wine.sh"
cargo build --locked --target x86_64-pc-windows-gnullvm -p winmac
tools/macos/test-wine.sh -p winmac-gpu --lib hardware_uses_precompiled_clamp -- --ignored
```

Keep the compiler and its companion DLLs together. DXC signs its output (the digest in the container header and the digest in the `HASH` part, which D3DMetal uses to find compiled shaders) only when `dxil.dll` sits next to `dxc.exe`. Without it both digests are zero, and zero digests make unrelated shaders run each other's code (next section). The runtime therefore checks the compiled clamp when it loads it, sets both digests from the program if they are zero, and logs when it had to. The ignored test runs the precompiled clamp and the runtime-compiled one on the same records and compares every word they write. On success the runtime logs `argument clamp: using precompiled 64-thread shader`. Without a configured compiler, or if the device rejects the compiled shader, the runtime compilation paths remain.

### D3DMetal's shader cache needs unique shader hashes

D3DMetal keeps a compiled-shader cache for each executable, in `$(getconf DARWIN_USER_CACHE_DIR)d3dm/<exe name>/shaders.cache`. It finds shaders by the DXIL container's shader hash (the `HASH` part), apparently together with the shader's length: two shaders collide only when their lengths match. With the same hash in every container, two different shaders of the same length share a cache entry and the one compiled second runs the first one's code, on every later run too, since the cache is on disk. In the tests this showed as `v_min_f32` and `v_min3_f32` returning +0 where the console gives -0 (each minimum shader is the same length as the maximum built just before it), and `v_cmp_class_f16_matches_rdna2` failing whenever the max/min test ran before it.

`container::shader_hash` writes the MD5 of the program into the `HASH` part. Cache entries written under an all-zero hash are never looked up again, so old caches need no cleaning.

### Formats

- D3DMetal has no Metal format for `R10G10B10_XR_BIAS_A2_UNORM`. It refuses any castable format list that names it, and creating a texture in that format stops the process in Metal's validation.
- It also refuses any list that names the packed formats `R8G8_B8G8_UNORM` and `G8R8_G8B8_UNORM` (68 and 69). Without castable formats, each format of one memory needs its own host texture, and a run on a 16 GB Mac grew to 6.9 GB of host textures and ran out of GPU memory.
- `castable` leaves all three out, so textures of one memory share one host texture. D3DMetal 4.0 beta 3 takes all 96 lists `castable` makes, checked by creating each format's texture with its list.
- D3DMetal rounds float depth down when it stores 24-bit depth (a clear to 0.5 stores 8388607, not 8388608), where Windows GPUs round to nearest. Apple GPUs have no 24-bit depth format, so D3DMetal keeps it as 32-bit float. The depth test clears to 0.75, where both roundings agree.

### R32G32B32 typed buffer views

D3DMetal 4.0 beta 3 reports support for `R32G32B32_FLOAT`, `_UINT` and `_SINT` typed buffer SRVs, but reads them as `R32G32`: later elements shift and z is zero. Under Wine, WinMac backs these views with a cached 16-byte-element copy of the source shadow (`widened.rs`). The copy keeps the title's 12-byte stride and supplies a format-correct w (`1.0f` bits for FLOAT, integer `1` for UINT and SINT). It refreshes with the source shadow, and views of the same range and w share one copy.

This is a separate host copy, so a buffer or UAV barrier also records a GPU widening copy for the live cached views that overlap UAV writes before it. The copy reads the shadow the UAV wrote, so raw aliases also reach an off-element SRV's exact copy; heap-indexed writes use the ranges their views can reach. A view made after the barrier is brought current before its first read. Widened buffers have explicit host states and return to common when the list closes. Only overlapping views are copied, and the title must still issue the normal UAV barrier between a write and a read.

For UAVs, D3DMetal 3.0 (CrossOver 26.3, M1, macOS 27.0.1) answers `CheckFeatureSupport(D3D12_FEATURE_FORMAT_SUPPORT)` for the three formats with `Support1=0x3`, typed UAV support included, but `CreateUnorderedAccessView` then logs `VK_ERROR_FORMAT_NOT_SUPPORTED` and aborts in Metal's `MTLPixelFormatInvalid` alignment assertion before it returns. `CreateUnorderedAccessView` returns `void`, so no result check after the call can prevent this. Under Wine, `buffer_uav` refuses typed three-channel 32-bit UAVs before creation: its caller installs the null `R32_UINT` buffer UAV, keeps no host resource and leaves the write mark clear. Raw and structured views are unchanged. On native hosts the code checks typed-UAV format support and device health before and after creation, and a removed device is rejected without a kept descriptor or mark. The guard also applies on D3DMetal 4.0, where it has not been measured; do not narrow it without measuring.

### Other differences found by the tests

The tests skip only the affected checks under Wine, so the rest of each test still runs.

- **64-bit image atomics.** D3DMetal reports `AtomicInt64OnTypedResourceSupported` and `AtomicInt64OnDescriptorHeapResourceSupported`, but its 64-bit atomics leave every texel at zero (`image_atomics_of_64_bits`). The title's alpha prepasses use them. Under Wine the translator emulates them; see "64-bit atomics through locks" below.
- **Sample bias in compute programs.** D3DMetal ignores the bias of a sample in a compute shader: a bias of 1 reads level 1 where the console reads level 2. Under Wine the translator runs those samples as gradient samples with the quad gradients scaled by `2^bias` (`Options::bias_as_gradients`; `WINMAC_BIAS_AS_GRADIENTS=0` or `1` overrides). Pixel shaders keep the plain biased sample. On the native Metal backend, `WINMAC_METAL_NATIVE_SAMPLES=1` leaves biased compute samples to Apple's converter instead, since the gradient rewrite's fine derivatives are wrong where compute threads are not quads and across a cube's faces.
- **Depth bounds.** D3DMetal reports `DepthBoundsTestSupported` and does not apply the test (Metal has none). Under Wine `Host::depth_bounds_supported` is false, so pipelines are made without bounds and one warning says so.
- **Marked write shaders.** Wine's HLSL compiler cannot build the shader of the `marked_subpage_uav_*` and `marked_unaligned_root_uav_*` tests (an interlocked write into a byte address buffer), so they skip under Wine.
- **Root signature blobs.** D3DMetal accepts a truncated root signature blob and crashes on garbage, where Windows returns `E_INVALIDARG`, so `malformed_blobs_are_rejected_by_the_host` skips under Wine.
- **Pipeline library blobs.** D3DMetal accepts any pipeline library bytes, so the cache file carries a mark and a checksum that WinMac checks itself.
- **Uploads into title memory.** VirtualQuery cannot see D3DMetal's mappings under Wine, so an upload queued as a copy into title memory was skipped. It is queued as a fill of the list's upload memory instead.
- **Hard links.** `a_kept_blob_past_the_link_limit_is_copied` needs NTFS's limit of 1024 links to a file. APFS has no such limit, so the test skips where the 1025th link succeeds.
- **Gather positions.** D3DMetal's gather rounds the position as the console does, but from u × size taken in f32, where the console takes the exact product. It starts a texel over on all 12 lanes of `gathers_at_a_level_match_the_hardware` where the two products fall on either side of a texel's threshold. WinMac's gathers at a level follow the console, but its level-0 gathers are the host's own, so the test accepts either result.
- **Size queries on writable images.** D3DMetal answers the undefined level DXC writes for a size query on a writable image with a size of 0. In the shadow min/max program that gives one flat value and 16x16-tile edges on sun shadows; `WINMAC_UAV_SIZE_LEVEL0` (by default for that program: the title profile's `[shaders]`) asks for level 0 instead.
- **`WriteBufferImmediate`** writes nothing, and GPU timestamps read 0.

### 64-bit atomics through locks

Under Wine the translator emulates 64-bit image atomics (`Options::atomic_locks`, the module notes' "Atomic locks"; `WINMAC_ATOMIC_LOCKS=0` or `1` overrides): the lanes of a wave take turns in a loop over lane indices, and in its turn a lane takes a 32-bit lock word, reads the texel, writes the result and frees the lock.

Two simpler forms fail under D3DMetal: lanes of one wave spinning on each other's locks never finish, and `WaveIsFirstLane` and `WaveReadLaneFirst` inside a divergent loop return other lanes' values.

The spin is bounded, so a lock nobody frees can never hang the GPU: 2^22 tries in compute and mesh shaders, which macOS never ends for running long, and 65536 in pixel shaders, whose draws macOS ends after about 50 ms. A lane past the bound goes on without the lock and can lose its update (65536 tries in compute under heavy contention lost adds in 2 of 100 runs of 2,048 groups adding into one texel). A shader the GPU ends while one of its lanes holds a lock never frees it, so after a submission the GPU ended WinMac frees every lock. D3DMetal can also end one command buffer (macOS ends a compute command buffer of about 500 ms when WindowServer needs the GPU) while the submission still reaches its end; then nothing frees the locks unless `WINMAC_FREE_LOCKS=1`, which frees them after every submission in which lanes gave up (off by default; a 5-second `free locks` line counts give-ups and lock words found taken). Each lane that gives up adds one to a count after the lock words, and WinMac logs `lanes gave up waiting for a 64-bit atomic's lock` with the total, so a run shows whether the bound is ever reached.

Taking turns alone cost about 6 s of a 7.4 s world frame on an M2 Pro, almost all of it in the alpha prepasses' 64-bit `umax`. **Rounds**, on by default wherever the locks are (`WINMAC_ATOMIC_LOCK_ROUNDS=0` goes back to the turns alone), make every lane of a wave first try its lock once in each of four rounds, all at once, so lanes whose locks differ do not wait for each other; only lanes still not done take turns, and a wave whose lanes all finished skips the turns. No lane waits on a lock inside a round, so lanes of one wave still never wait for each other's locks. A wave's 64-bit `umax` on distinct texels takes 29 µs in turns and 6 µs in rounds on an M5 Pro (`atomic_lock_rounds_timing`, ignored, run under Wine). In the title the rounds took a world frame from 7.9 to 2.5 s on an M2 Max, from 5.29 to 0.71 s on an M4 Pro and from 2.9 to 0.88 s on a 16 GB M4, and the GPU resets and queue recoveries seen with turns stopped. In pixel programs the rounds leave helper lanes out: their atomics are discarded, so they could never take a lock, and in their turn they would spin to the bound.

`WINMAC_ATOMIC_UMAX=1` (opt-in, only with the rounds) uses what the prepasses' one operation is: a glc-clear `umax` needs no old value and the maximum is associative, so the wave first folds each texel's lanes to their maximum key, in registers, and one representative per group runs the rounds and the turns. A wave whose lanes meet on one texel locks once instead of 32 times. A glc-set `umax` reads its old value, so it keeps the general form. The result is exact: the representative applies the group's maximum key, which equals every member's contribution in any order. The cost was never lanes waiting on locks but the serialized sections themselves, which the reduction cuts at every shape, ties included.

### Host view heaps are filled with other threads' submissions held off

Under Wine on D3DMetal, a list that one thread submits while another thread fills a new host view heap can lose its views: its shaders' writes are dropped and its reads give zeros, whatever heap the list binds. Each host view heap has 2,359,296 slots, and `HostHeap::fill_null` makes every one null with 36 copies of 65,536 null views, which takes 30 to 50 ms on an M5 Pro.

A texture that a dispatch wrote in that time read back as zeros, through the copy engine too, and in fresh lists, with fresh pipelines or with the views made again. It took writes again by itself 31 to 49 ms later, once the fills had ended. Skipping the fill, or holding submissions off while a heap is made and filled, stopped it; holding them off only while its upload buffers were made did not. A standalone D3D12 program (16 threads writing and reading textures while 3 or 4 others made and filled heaps of the same size) did not reproduce it, so something else WinMac does is needed as well.

So `Host::quiet` holds the submission lock while a view heap is made and filled (`HostHeap::new`, and the first `Heap::host` of a title view heap, which also writes the views queued before it). The fill waits for the submission running then, and the next submission waits for the fill, once per view heap. Elsewhere than Wine nothing is held. In 100 runs of the `winmac-gpu` library tests, the four texture tests this hit failed 62 times before and not once after.

Buffers are still open: `root_views_reach_their_copy_and_read_zeros_past_it` and the two `heap_views_` tests fail in a few runs in a hundred, with or without the change. In a failed `root_views` run the source's host copy held the title's values while the output stayed zero, when run again at once, 100 ms later and with its view written again.

### Metal ends long draws, and can stop the queue

On macOS 27 with D3DMetal 4.0 beta 3, a draw whose every pixel runs long is ended about 50 ms in. D3DMetal logs `Caused GPU Hang Error (00000003:kIOGPUCommandBufferCallbackErrorHang)`, and the draw writes no pixels. The fence still completes, and `GetDeviceRemovedReason` still returns `S_OK`. The time is per pixel, not per draw: a 512x256 draw of 700 ms and a 4096x256 draw of 2 s ran whole, while a 512x256 draw of 1 s was ended. A compute dispatch was never ended, even one of 29 s.

After its second end, a queue ignores everything submitted to it, presents included (7 of 7 runs; a first end never did it). D3DMetal logs `Ignored (for causing prior/excessive GPU errors) (00000004:kIOGPUCommandBufferCallbackErrorSubmissionsIgnored)`. Its fence still completes, so a run carries on with nothing drawn and the window frozen. A new queue on the same device runs work again, and so does a new swap chain for the same window on the new queue.

So every submission ends with a small list that copies the submission's number into read-back memory (`Mark` in `winmac-gpu/src/host.rs`; a copy, since `WriteBufferImmediate` writes nothing). When a submission did not run as far as its mark, it was ended, and what it drew is missing. WinMac logs that, then submits the mark alone. If that does not run either, a new queue replaces the old one, and the next present makes its swap chain on it. If the new queue does not run work either, the run ends with a host GPU failure. `work_goes_on_after_macos_stops_the_queue` (ignored, run under Wine on a Mac) shows the whole sequence.

The same recovery covers GPU page faults (`gpuEvent-wine` reports with `MMU interrupt`, signature 675, as opposed to lockups with signature 579): in one run the queue was replaced 8 times in 1 min 44 s, each new queue ran work, and the picture kept updating. The warning names both causes.

### Deferred UAV-to-SRV transitions

On D3DMetal 4.0 beta 3, a test writing and then reading a 3D texture returned some zero texels when both command lists and the consumer's transition prelude were submitted in one native call. `WINMAC_GPU_SPLIT_UAV_SRV_PRELUDE=1` starts a separate native queue call at a deferred UAV-to-SRV prelude when earlier work is already in the batch. The calls use the same queue and share one final fence wait. Each native call still has a completion mark, so an incomplete earlier call reaches the queue recovery above. `WINMAC_GPU_TIMING=1` already submits each list separately and takes precedence.

### Indirect dispatches wider than 65,535 groups

The title's tile passes are indirect dispatches of one group per 8x4 tile of the picture: 67,440 and 47,760 groups for its two tile classes in one frame at 2560x1440. The console runs dispatches that wide. Cutting every dispatch to D3D12's limit of 65,535 groups in x left the last tiles of such a pass, the lowest of the picture, unrun. On D3DMetal 4.0 beta 3 an indirect dispatch sent as it is runs every one of its groups at 65,536, 67,440, 131,072 and 2^20 groups wide, so under Wine the argument clamp lets dispatches up to 2^20 groups wide in x run whole (`indirect::widest`; `WINMAC_INDIRECT_WIDE=0` or `1` overrides); 2^20 groups in all still bound a dispatch, and other hosts keep 65,535. `a_wide_tile_pass_runs_every_group_the_host_runs` fails if a later D3DMetal stops running them.

### Mesh pipelines over 32 KiB hang the queue

A submission that holds the title's indirect mesh draws can never complete ("still waiting for the host GPU" without end), right after a title card on the way into the world, when it holds mesh pipelines whose outputs exceed Metal's 32 KiB.

Two counts of a mesh shader's outputs disagree. `MeshOutputs::bytes` counts four bytes per declared component. The layout Metal allocates puts clip and cull distances first, then the position, then each other output aligned to its own size, the same for primitives, times the declared maxima. For the measured title the packed count puts every world mesh shader at or under 32,768 bytes, while the aligned layout puts about 20 of them at 34,816 to 38,400, and those are the pipelines in the submission that hangs.

Under Wine, linking mesh and pixel outputs is on by default, and a mesh pipeline that is still over 32 KiB after it, by either count, is refused: its draws are dropped and the queue keeps running (20 to 25 pipelines per run). `WINMAC_LINK_MESH_OUTPUTS=0` turns linking off and `WINMAC_MESH_OVER_LIMIT=1` makes over-limit pipelines anyway.

### Presented planes

On Series S the title presents two planes: plane 0 is a 1920x1080 overlay and plane 1 the 3840x2160 picture. The window shows the plane whose first resource has the most pixels, and `WINMAC_PRESENT_PLANE=<n>` picks another one. With `WINMAC_PRESENT_COMPOSITE=1` the other plane is also blended over the shown one by a compute pass (`winmac-gpu/src/composite.rs`), scaled to it and using its alpha as straight alpha. Both are off by default; the launcher sets `WINMAC_PRESENT_PLANE=0` and `WINMAC_PRESENT_COMPOSITE=1` for the Series S profile, so the world's plane is shown with the subtitles drawn over it.

`WINMAC_PRESENT_MAX=1280x720` caps the host presentation pass and DXGI swap chain at 720p. Smaller pictures keep their size. The cap preserves the aspect ratio and applies after the title's rendering and upscaling.

### Host textures on Macs with 8 or 16 GB

Host textures fed from title memory are given up when the title has not used them for two minutes, or, past 90 % of the card's memory budget, least recently used first (`winmac_gpu::resource::evict_unused`). On a Mac that budget does little, as measured with D3DMetal 4.0 beta 3 on an M5 Pro with 48 GB:

- `QueryVideoMemoryInfo` gives a budget of about four fifths of the Mac's memory (40,201 MB of 51,540 MB), the same for local and non-local memory, and `D3D12_FEATURE_ARCHITECTURE` says the adapter is not UMA. Its use follows WinMac's textures, heaps and buffers exactly.
- The title's own memory shares that memory but is not in the budget. On an 8 GB Mac the textures alone filled memory into swap long before 90 % of the budget.
- Memory freed through D3DMetal stays with the process. Released heaps and released committed buffers leave the process's physical footprint (`footprint -p`) where it was, 20 seconds later too, and `ID3D12Device::Evict` does not lower it. New resources reuse that memory first. So the process holds the most GPU memory it ever used, and giving textures up helps only before that peak.

`WINMAC_GPU_BUDGET_MB=<MB>` sets the budget host textures are kept under, in place of the device's. `WINMAC_RAM_LOW` and `WINMAC_RAM_FREE` give textures up by the computer's free memory instead (switch reference). A diagnostics build logs `host textures given up: N (M MB); made again after being given up: ...`, so a run shows whether the pass gives textures up and whether it gives up ones still in use. `WINMAC_SET=16gb` sets the switches used on 16 GB Macs. None of this section applies to the native Metal backend, which has no host textures: there the set turns on `WINMAC_METAL_GOVERNOR=1` (native Metal memory, below).

### Title buffers on D3DMetal's pages

Under Rosetta with D3DMetal, memory the title commits read-write with `XMemVirtualAlloc`, in whole 64 KiB pages, can be pointed at the pages of a D3DMetal buffer with `mach_vm_remap` (`WINMAC_ALIAS_BUFFERS=1`, set by the launcher). The GPU then reads and writes the title's own memory, so those buffers need no host copy, no copy-back after a submission that wrote them, and no refresh before one. A probe at start-up falls back to the copies if the remap does not work. It needs `WINMAC_COPY_ORDER=split` (refused otherwise, with a line that says why; also set by the launcher): title copies are made on the CPU before the GPU runs the submission, and in aliased memory only the split's cuts keep them behind the commands recorded before them. GPU writes into aliased memory mark the other trackers without opening their write guards, memory the title frees or decommits and commits again is pointed back at its buffer, and the frame line counts what took the zero-copy path against the copy path.

Such a buffer is one host buffer of the region's length, which can exceed 512 MiB. Root views are raw views from a copy's first byte, and D3DMetal returns zeros for raw loads past a view's end, so under Wine raw views hold up to 2 GiB instead of D3D12's 2^27 elements (512 MiB). `WINMAC_RAW_VIEWS_512MIB=1` keeps the D3D12 size.

### CPU-visible tiles in reserved buffers

With D3DMetal 4.0 beta 3, a reserved buffer stays at one GPU address as its four 64 KiB tiles are mapped and remapped ([Direct3D 12 tile mapping](https://learn.microsoft.com/en-us/windows/win32/api/d3d12/nf-d3d12-id3d12commandqueue-updatetilemappings)). The probe reads all four CPU-written tiles on the GPU, checks that a GPU write reaches the remapped tile's CPU memory, and verifies that a tile mapped to NULL reads as zeros. The host reports tiled resources tier 2. Its file-mapping heap API (`OpenExistingHeapFromAddress*`) returns `E_NOTIMPL` at 64 KiB, 4 MiB and 256 MiB, and null tile mappings are ignored. A separate 6.10 GiB heap and reserved buffer also work: readback matched four sampled tiles, including the last two in the heap, and a GPU write reached the final tile's CPU mapping.

```sh
tools/macos/test-wine.sh -p winmac-gpu --lib inplace_probe_6_remap_cpu_visible_tiles -- --ignored --test-threads=1
```

The diagnostics switch `WINMAC_PHYSICAL_TILES=1` lets XMem use CPU-visible D3D12 heaps for physical page allocations on Rosetta. Wine supplies its usual placeholder views, and the mapped view and DirectStorage share the heap's bytes. The XMem test checks page aliases, remapping, unmapping and DirectStorage writes, and the GPU probe checks both directions of a copy through an aliased Windows view, including after that view is unmapped. It wires about 7.5 GB, too much for a 24 GB Mac ([metal/ARCHITECTURE.md](metal/ARCHITECTURE.md)).

## Rosetta 2

### Stores into protected pages

WinMac protects title memory (guarded blocks in `winmac-gpu/src/watch.rs`, and `MEM_WRITE_WATCH` memory, which Wine emulates with page protection) to see which title GPU memory changed. Without that, host copies of title memory take it whole every time, 55 to 129 GB per world frame. Rosetta cannot resume every store that faults on such a page: it stops with `rosetta error: unexpectedly need to EmulateForward on a synchronous exception` and the process hangs. It seems to have written the first lanes before the fault and cannot finish the instruction afterwards.

Measured with a native x86-64 test that stores against a no-access page (the whole store inside it or starting before it, from code translated ahead of time and at run time):

- Plain stores of every width (`mov`, `movups`, `vmovups`, `vmovdqu`, `vmovntdq`, `movnti`, `vmovq`, `vpextrq`, `vextractf128`), adjacent pairs of them, `rep stosb`, `rep movsq` and locked atomics resume when they fault, with one exception: a plain 32-byte `vmovups`, `vmovdqu` or `vmovaps` that begins in a writable page and faults in the next one stops Rosetta (seen on macOS 26 and 27). The same store wholly inside one page resumes.
- Every AVX masked store (`vpmaskmovd`, `vpmaskmovq`, `vmaskmovps` and `vmaskmovpd`, at 128 and 256 bits) stops Rosetta when it starts before the page, and resumes when it is wholly inside it or its lanes in the page are masked off.
- `vcvtps2ph` to memory stops Rosetta even wholly inside the page.

So under Rosetta, which `winmac_gpu::fault_tracking` detects as Wine on Darwin, fault tracking is off unless `WINMAC_FAULT_TRACKING=1` (set by the launcher), and the stores Rosetta cannot resume are patched at load time. `WINMAC_FAULT_TRACKING=0` turns tracking off anywhere. `winmac` prints `fault tracking on` or `off` at start-up, with the variable that turns it on when it is off under Rosetta.

**Masked stores.** The measured title holds 1130 masked stores (789 `vpmaskmovd`, 160 `vpmaskmovq`, 180 `vmaskmovps` and 1 `vmaskmovpd`), which `winmac` reports at start-up. `WINMAC_PATCH_MASKED=all` (or a comma list of hex RVAs) rewrites each one at load time as a jump to a small trampoline that does the same stores one lane at a time with plain `mov`s (`winmac-loader/src/masked.rs`). The scan and the patch also cover `vcvtps2ph`, `vextractf128` and `vextracti128` stores, which are redone into the stack and then copied out with plain `mov`s. Whenever tracking runs under Rosetta and `WINMAC_PATCH_MASKED` is unset, `all` is the default; `none` turns the patch off. The scan reads bytes, so a rare false match could be patched with `all`; naming RVAs avoids that. With the masked stores patched, copies during loading fell from 158.7 MB to 0.7 MB per frame and frames from 125.7 ms to 38.3 ms, and runs on an M2 Pro and an M5 Pro lasted 6 to 35 minutes copying 100 to 200 MB per frame with no Rosetta stop.

A listed RVA that the scan did not find is decoded as an unaligned 256-bit store (`vmovups`, `vmovupd` or `vmovdqu`) and redone the same way. `all` and RVAs can be given together, as in `WINMAC_PATCH_MASKED=all,1e09b31,1e09b37`. A listed RVA that is neither kind is left alone with a warning, and so is a store shorter than the 5-byte jump.

**Plain 256-bit stores.** The measured title has 119,296 plain 256-bit stores. `cargo xtask wide-stores <image> > wide-sites.txt` lists all of them from the mapped title image in the cache (`<cache_dir>/images/winmac-image-<hash>.dll`) with `llvm-objdump`, in about two minutes, as offsets and lengths only. With `WINMAC_PATCH_WIDE=<list>`, `winmac-loader/src/wide.rs` turns each into a jump to a trampoline that writes the low half with the same store at 128 bits and the high half with `vextractf128 [m+16], ymm, 1`. A store of four bytes has no room for the jump: its site takes in the instructions next to it that can be moved (copied, RIP-relative ones with their displacement redone, conditional jumps re-encoded), never across a branch target. For the measured title that is 117,413 sites, with 35 four-byte stores left that have nothing movable beside them. Every site's bytes are checked before it is patched; one that does not match is left alone and counted.

### The `clwb` write-back loops

The title has eight loops that write cache lines back with `clwb`, which faults under Rosetta and costs an exception each time. Under Rosetta (the same check that decides fault tracking), `winmac` turns the `clwb` of each loop into a NOP when it loads the image. It patches only when it finds exactly eight loops, and logs the number it found otherwise. `WINMAC_NOP_CLWB=0` leaves the loops alone and `WINMAC_NOP_CLWB=1` patches them where Rosetta is not detected. `clzero` and the SSE4a `insertq` also cost an exception each time under Rosetta. For known builds, `WINMAC_NATIVE_CLEAR_LOOPS=1` translates the title's `clzero` loops to ordinary stores and `WINMAC_NATIVE_SSE4A=1` translates its `insertq` sites to SSE2 at load time (both set by `repro-native.sh`); `WINMAC_REWRITE_TRAPS=1` (set by the launcher on native Metal) rewrites any other AMD-only instruction where it first traps.

### Stacks during a freeze

When every thread stops logging, `WINMAC_STACKS` can print nothing, not even its first line: printing takes the stderr lock and allocates, and the thread snapshot goes through Wine, so a thread stuck while it holds one of those locks stops the dump too. With `WINMAC_STACKS_FILE=<path>` as well (in a build with `WINMAC_DIAGNOSTICS=1`), the dumps go to that file instead. The module table is written at start-up, and each dump writes a marker line before each step and raw addresses for each frame, with no allocation and no stderr lock. Where the file stops shows which step blocked.

## Lighting stand-ins

With `RAYS=1` the launcher runs the title's own ray-traced lighting on the Mac GPU's ray-tracing hardware (`tools/macos/rays.sh`; [tuning.md](tuning.md)), and with `RAYS=compute` it runs the title's own structure builder and ray programs as translated compute (`tools/macos/rays-compute.sh`); in both the stand-ins below are off. With the default stand-ins, with `RAYS=0`, or on the D3DMetal path, where nothing builds the title's acceleration structures, rays that would light the scene never hit, and these passes stand in for the light they would have brought. The launcher sets `WINMAC_AMBIENT=estimate` with `WINMAC_AMBIENT_FLOOR=0.22`, `WINMAC_AMBIENT_SETTLE=800,12`, `WINMAC_AMBIENT_REFLECT_FLOOR=0.15` and `WINMAC_AMBIENT_SKY=0.36,0.01,0.4`, `WINMAC_ALPHA_LIGHT=0` and `WINMAC_RAY_SKIP=activate,shadow` (switch reference).

All of them find the title's programs by the names in their shader containers and its images by fixed places in their tables, so they only fit this title's shader build. They change no shader translation and no cached pipeline: turning them on or off leaves both caches warm.

### The constant ambient light: `WINMAC_AMBIENT=1`

The title lights what the sun does not reach with probes it fills by tracing rays. Right after the program that resolves those probes, a compute pass of WinMac's own (`winmac-gpu/src/ambient.rs`) replaces that program's output with an ambient light: the same everywhere in a frame, darker in creases and under objects (worked out from the depth image). By default its level and colour follow the sky dome the title draws for its reflections. After the title's last reflection pass, a second pass of the same shader holds reflections to half of that light.

WinMac logs one line at start when the switch is on, one line for each program it found by name, and one line the first time each part runs (`ambient light: the first image it writes`, `ambient light follows the sky dome`, `reflections held to the ambient light`). `no ambient light: ...` says why a pass did not run.

| Variable | Effect |
| --- | --- |
| `WINMAC_AMBIENT=1` | Turns the stand-in on. Unset, empty, `0` and `off` leave the title's own output. |
| `WINMAC_AMBIENT_SKY=off` or `gain,least,power` | `off` keeps a constant level. Otherwise the level is `gain * mean^power + least` of the sky dome's mean (0.36, 0.05, 0.4). |
| `WINMAC_AMBIENT_LEVEL=<level>` | The constant level (0.6), used while the light does not follow the sky. |
| `WINMAC_AMBIENT_TINT=r,g,b` | The constant light's colour (1, 0.98, 0.94). |
| `WINMAC_AMBIENT_SHADE=s,r,n,t` | The shading: strength (1; 0 for none), radius in metres (0.6), near plane (0.1), tangent of half the vertical field of view (0.45). |
| `WINMAC_AMBIENT_REFLECT=<part>` | The most a reflection may hold, as a part of the light (0.5). 0 leaves reflections alone. |
| `WINMAC_AMBIENT_FILE=<file>` | Diagnostics builds: the file is read twice a second, to tune a running title. `gain least [power] [s r n t]` follows the sky; `level r g b [s r n t [part [least]]]` sets a constant light. |

The pass is compiled at run time, so under Wine its shader keeps to what Wine's compiler takes ("Run-time HLSL under Wine" above): its root signature is built in code, and the image sizes are constants, because Wine's compiler has no `GetDimensions` on unordered views (`RWTexture2D`).

### The estimate: `WINMAC_AMBIENT=estimate`

`WINMAC_AMBIENT=estimate` (or `estimate:<share>`) turns on another stand-in in the same place (`winmac-gpu/src/ambient_estimate.rs`). The constant one gives the whole picture one light; the estimate works the light out from the frame, so it follows the hour, the room and its lamps by itself:

- The title keeps the light its visible surfaces send out, for its own screen traces (an R11G11B10 image of half the picture's size). Right after that program, in the same host list, WinMac averages the image in 64x36 cells of a buffer of its own, and moves a slow mean of all cells toward this frame's.
- Right after the program that resolves the screen probes, in the next frame, WinMac places the cells in space by the depth image the resolve reads. At 160x90 points of the picture it sums the cells' light, each cell weighted by the share of the point's surroundings it covers, as a mean and a direction per colour. Every texel of the resolve's light image then gets what lies between the four points around it (those at its own depth first), turned by its normal, a fifth of it the slow mean, darker in creases.
- After the title's last reflection pass, reflections are held to a part of that light, as with the constant stand-in.

It assumes that what is not on screen sends out what is on screen. It has no occlusion but the creases'. Where little light is on screen it has nothing to spread: a room lit only by its own bounce (the windows off screen, no lamp, no patch of sun) settles at black, because each frame's light is the walls' colour times the last frame's, and a night street stays black. So no texel gets less than a floor: a share of the constant stand-in's light, worked out once a frame from the same sky dome.

| Variable | Effect |
| --- | --- |
| `WINMAC_AMBIENT=estimate` or `estimate:<share>` | Turns the estimate on, with that share of it (1). A share that is not a number above 0 counts as 1. |
| `WINMAC_AMBIENT_SETTLE=<ms>[,<jump>[,<fresh s>]]` | How the slow mean settles: by a time constant in milliseconds, a change by more than `jump` times at once (unset: `250,3`). `0`: 0.04 of the way a frame, which is about 8 s at 3 frames a second. |
| `WINMAC_AMBIENT_FLOOR=<share>` | The least any texel gets, as a share of the constant stand-in's light (0.3; the launcher sets 0.22). With the sky followed that is `share * gain * mean^power + least`: the sky's part cut to the share, the least level (the night's) whole; `WINMAC_AMBIENT_SKY`, `_LEVEL` and `_TINT` say what that light is. 0: no floor. 1: never darker than the constant stand-in. |
| `WINMAC_AMBIENT_LEFT=<multiple>` | How much of what the title's resolve left counts: up to that many times the estimate's luminance, and the larger of the two is written. Unset or 0: the estimate replaces it. With it, `fresh` seconds after a jump the leftover counts for no more than the estimate. |
| `WINMAC_AMBIENT_AIR=<multiple>` | Bounds what the air scatters by that multiple of the light around, right after the program that adds the lamps' light to it. Unset or 0: the title's own. Without rays the air of a room is lit by the sky's light. |
| `WINMAC_AMBIENT_SHADE=s,r,n,t` | The shading in creases, as above. |
| `WINMAC_AMBIENT_MIX=<mean part>,<turn>,<least>,<most>` | How a texel's light is put together: the part of it that is the slow mean of the whole picture (0.2), how strongly its normal turns it toward where the light comes from (1.2), and the least and most it may be as multiples of the mean around it (0.2 and 2.5). The sky's cells lie far away along the view, so a surface that faces the camera has the sky behind it: a larger mean part or a smaller turn gives it more of the sky. |
| `WINMAC_AMBIENT_REFLECT=<part>` | The most a reflection may hold, as a part of the light around the point seen there (0.5). 0 leaves reflections alone. |
| `WINMAC_AMBIENT_PROBE=<n>` | Leaves the estimate's passes out in turn, each step for `n` frame lines, to measure what each costs on the GPU (below). |

`WINMAC_AMBIENT_SKY`, `_LEVEL`, `_TINT` and `_FILE` belong to the constant stand-in; with the estimate they only say what the floor is a share of. `WINMAC_AMBIENT_LEFT` is no floor: it bounds what the title's resolve left by a multiple of the estimate, so where the estimate is next to nothing it keeps next to nothing.

WinMac logs one line at start (`WINMAC_AMBIENT=estimate: ...`), one line for each program it found by name, and one line the first time each part runs (`ambient estimate: the first light it keeps`, `the first image it writes`, `reflections held to the light around`, `the first volume of air it bounds`). With every frame line it logs what the estimate is:

```
ambient estimate (WINMAC_AMBIENT=estimate): the light around (slow mean) is 0.2000 0.1000 0.0500, luminance 0.1177; the picture's 160x90 points hold a luminance of 0.3000 on average (least 0.0100, most 2.0000); the floor (WINMAC_AMBIENT_FLOOR=0.3) is 0.2500, and 60% of the points are under it; texels are written about 0.3100 (the share 1 of the estimate, or the floor; the constant stand-in writes its level); 1.0 keepings, 2.0 raisings, 1.0 holds of reflections and 0.0 bounds of the air/frame
```

The number after `texels are written about` is what to compare with the constant stand-in's level. The share of the points under the floor says how much of the picture is the floor's flat light: nearly all of it in a room with nothing lit on screen, little where the estimate has light to work with. `nothing kept yet` means the title has not run that program: until it does, the title's own light stays.

Under Wine the passes' shader keeps to what Wine's compiler takes. Besides what the constant stand-in's shader avoids, it does not store through `RWStructuredBuffer` (each buffer is read through a structured view and written through a raw one, as the depth converter does), and it has one `main` per pass, chosen by a `#define`. It reads the R11G11B10 image through a shader resource view of its own, because Metal has no R11G11B10 texture that one view reads and writes. The air's pass does read and write the R11G11B10 volume through one unordered view, as the title's own program just before it does.

Per frame it adds two small dispatches after the program that keeps that light (2,304 and 1 threads), three after each resolve (2,304 threads, 14,400 threads that each walk the 2,304 cells, and one thread per texel of the light image), and one per texel of the reflection image. The constant stand-in adds one per resolve and one for the reflections.

To find what the estimate costs on the GPU in a scene, `WINMAC_AMBIENT_PROBE=<n>` leaves its passes out in turn, each step for `n` frame lines: nothing, the gather, the creases' shade, the reflections' hold, the keeping, the raising, every pass. The estimate's line ends with the step the frame line above it was measured with (`probe (WINMAC_AMBIENT_PROBE) step 1 of 7: these frames were recorded without the gather ...`), so one run gives the frame line's GPU time with and without each part. The picture changes with the steps. Each pass is also named among its list's pipelines (`[ambient estimate: gather]` and so on), so a `slow host submission` or `slow host list` line says when a slow list holds one. In a diagnostics build with `WINMAC_GPU_TIMING=1` and `WINMAC_D3D12_DRED=1`, a slow list also logs `slow list commands by kind`, since GPU timestamps read 0 under D3DMetal.

## Switch reference

Each switch is read from the environment when the title starts. "Default" is the built-in behaviour; `tools/macos/play-main-mac.sh` sets many of these differently, and each of its lines has a comment saying why. The launcher's value is noted where it differs. Switches covered in the sections above (`WINMAC_PATCH_MASKED`, `WINMAC_FAULT_TRACKING`, `WINMAC_ALIAS_BUFFERS`, the ambient switches and others) are not repeated here unless they need more than was said there. [tuning.md](tuning.md) covers the picture, input and memory settings most people change.

### Memory, storage and loading

| Switch | What it does |
| --- | --- |
| `WINMAC_SET=<name>` | `tools/macos/winmac.sh` sets the switches listed in `tools/macos/sets/<name>.txt` (one `NAME=value` a line) before it starts the title, and prints the values that apply. A variable already set in the environment wins over the set. `16gb` holds the switches 16 GB Macs need for the world (fault tracking, the hang watchdog off, shader containers on disk, and earlier texture eviction: `WINMAC_METAL_GOVERNOR=1` on native Metal, `WINMAC_RAM_LOW`, `WINMAC_RAM_FREE` and `WINMAC_EVICT_HEAP_UAV` on the D3DMetal host). |
| `WINMAC_NO_HANG_WATCHDOG=1` | Turns off the title's hang watchdog. Once a second it crashes the title on purpose when a thread's heartbeat is too old or the main thread has not finished a frame for 30 checks, and a world load from slow storage outlasts that. Only in the build it was written for, and only where the original bytes match. |
| `WINMAC_RANGE_FIX=0` | Leaves out the range allocator fix (on by default, the build it was written for only, where the original bytes match). The title's slot ensure reads a slot's sizes outside the allocator's lock, so two workers can both overwrite a live node: the free lists take a cycle (a hang) or a link becomes -1 (a crash far outside the array). The fix runs the slot ensure under the allocator's own recursive lock and never takes -1 for a free node. Ported from earlier GPL-3.0-or-later projects (see [NOTICE](../NOTICE)). |
| `WINMAC_HANDLE_FIX=1` | Opt-in fix (off by default, the supported build only, where the original bytes match) for the instance handle-table freeze. Replaces the title emptier's non-atomic guard-word read and store-zero with atomic claim/release + reader exclusion, and skips missing handles after a brief retry instead of probing forever. Adapted from earlier GPL-3.0-or-later projects (see [NOTICE](../NOTICE)). |
| `WINMAC_RAIN_RANGE_FIX=0` | Leaves out the rain height range fix (on by default, same conditions). In rain the height-map build read the rain volume's top and bottom after the next tick may have written the next frame's, so ground fog jumped for a frame whenever the range changed; the pair is now copied when the rain phase prepares and the build reads the copy. Ported from earlier GPL-3.0-or-later projects (see [NOTICE](../NOTICE)). |
| `WINMAC_DSTORAGE_WORKERS=<n>` | Reads with `n` workers (1 to 256) instead of one per core, for storage with a long wait per read such as a network share. |
| `WINMAC_READ_STATS=1` | Logs the requests and bytes read from each file, every 30 seconds, for the 30 most read. It shows which files a slow share serves most, so you can copy those to fast local storage. |
| `WINMAC_EVICT_HEAP_UAV=1` | D3DMetal host only (nothing reads it with `WINMAC_GPU=metal`). Lets textures viewed for unordered access in shader-visible heaps be given up until a shader writes through a heap, then made again. About 1.5 GB on an 8 GB Mac. |
| `WINMAC_SPILL_SHADERS=1` | Keeps shader containers on disk until they are translated. The title passes tens of thousands of containers and draws with a few hundred, and holding them all took about 700 MB of an 8 GB Mac. |
| `WINMAC_RAM_LOW=<share>`, `WINMAC_RAM_FREE=<share>` | D3DMetal host only (nothing reads them with `WINMAC_GPU=metal`; there `WINMAC_METAL_GOVERNOR=1` gives unused textures up). Set when host textures are given up for the computer's free memory, each as a share of its memory from 0 to 0.5: below `WINMAC_RAM_LOW` free (0.10 by default), until `WINMAC_RAM_FREE` is (0.15, or 0.05 above a `WINMAC_RAM_LOW` set alone). On a 24 GB Mac macOS was already compressing about 800 MB a second with 14 % free, and 0.20 and 0.26 brought the wired peak from 13.9 to 12.9 GB and a world frame from 516 to about 490 ms, with more textures given up and made again. |
| `WINMAC_RELEASE_COPIES=1`, `=host[:<low GB>[:<free GB>]]` | Off unless set. Gives up host copies of title memory that no view or list asked for in 60 frames. `1`: with the host textures, while Wine counts less than `WINMAC_RAM_LOW` free. Wine counts free plus inactive pages, which does not fall as macOS compresses and swaps (about 7 GB "free" on a 48 GB Mac with 0.1 GB really free and 7.4 GB in the compressor). `host`: while macOS counts less than `low` GB available (15 by default) until `free` (`low` + 2) is, by `kern.memorystatus_level` (what `memory_pressure` prints as the free percentage); textures keep Wine's count. Either writes a line every 5 s: the copies and MB given up, copies made again, what the copies that may go hold, and the memory by both counts with the compressor and swap. `host:0` gives nothing up and only writes the line. |
| `WINMAC_GPU_BUDGET_MB=<MB>` | Sets the budget host textures are kept under, in place of the device's (see "Host textures on Macs with 8 or 16 GB"). |
| `WINMAC_STREAM_BUDGET=<MB>` | Lowers the title's own budget for streamed textures and geometry to that many MB, with its ten category budgets in the same ratio, so the title drops texture detail itself to fit (`winmac-loader/src/stream_budget.rs`). The title's own is 3977 MB as a Series S and 6236 MB as a Series X; a number at or above it changes nothing, and one too low makes textures load and drop in turn. Only in the build it was written for, where the original bytes match. On native Metal, 2000 measured about 3 fps slower with no memory saved, because Metal textures are allocated whole whatever the title has streamed in. |

### Native Metal: memory and residency

| Switch | What it does |
| --- | --- |
| `WINMAC_METAL_BUDGET_GB=<n>` | Above this the device gives empty Metal heaps back at once. The launcher sets 45 % of the Mac's memory on Macs with 32 GB or less, with `WINMAC_METAL_MEMLOG=1` (memory logged every 5 s). |
| `WINMAC_METAL_GOVERNOR=1` | Off unless set; the `16gb` set turns it on. The device's allocated size is looked at once a frame against a target of fifteen sixteenths of the working set macOS recommends (11.10 of 11.84 GiB on a 16 GB Mac). Past it, textures no heap slot shows go after 30 frames, empty heaps are given back at once, and the settings menu refuses a change that resets the frame with less than 1.5 GiB of room (`WINMAC_METAL_RESET_ROOM_MB`). `WINMAC_METAL_GOVERNOR_GB=<n>` names a lower budget. One line a minute (`metal memory governor:`) says the use and how much of it is outside the residency set: title memory wrapped and not used by GPU work yet, which is counted and which no pass can free (3.1 of 11.2 GiB on a 16 GB M5 Air, so the use stays past the target there). |
| `WINMAC_METAL_TEX_MIP_DROP=<0..3>` | Leaves out the finest levels of large textures. The launcher sets 0 on Macs with 32 GB or less: with the two finest levels left out, characters' skin showed coloured noise where the title copies skin parts into textures missing those levels. |
| `WINMAC_METAL_TEX_VIEW_LEVELS=1` | **Experimental, off.** A sampled 2D texture is made from the first level its views show, not whole. The title shows a streamed texture whose finest levels are not loaded from the first level that is, and made whole such a texture took 64 times what could be seen of it. With every level kept: texture heaps 1.6 to 1.7 GiB and a device peak of 12.8 GiB against 2.4 GiB and 13.8 GiB with `MIP_DROP=2`, at the same frame rate. The picture is right standing still and a little garbled in motion. |
| `WINMAC_METAL_LAZY_RESIDENCY=1` | Launcher: on. A title commit of 64 MiB or more is wrapped as steps of 32 MiB that are resident only once something uses them (a lookup of an address in a step, or a page of it named in the page tables). A step nothing uses is not wired, so pages the title never wrote do not exist: 36 to 37 of 93 steps resident and 1.6 GiB less wired (14.1 to 14.3 against 15.9 GiB) in a scripted scene. A step is resident before anything can reach it. `0` turns it off. |
| `WINMAC_METAL_RESIDENCY_DETACH=1` | Launcher: on. The residency set is not attached to the command queue and is asked to be resident after each of its commits instead. Attached, every submission requires the whole set, and macOS's GPU driver, which adds that to what is wired, tries to free memory at every submission once the set passes half its limit (8.9 GiB on a 24 GB Mac); when it can, it unwires 8 to 12 GiB and wires them again, 100 to 240 ms. Detached, runs had none of those stalls and 18 to 21 frames over 100 ms in place of 140; 0.4 to 1.7 GiB more stays wired. `0` turns it off. |
| `WINMAC_METAL_RESIDENCY_KEEP=<1 or ms>` | Asks for the residency set to be resident again after each commit, and every so many ms. Launcher: 250, which `WINMAC_PAGER_ARENA` needs (without it macOS dropped 3 GiB of the residency set for seconds, with a black picture meanwhile). |
| `WINMAC_METAL_COMMIT_LOG=1` | Diagnostics, with `WINMAC_METAL_HITCH_MS`: a line for every commit of the residency set, every submission (its kernel and GPU times) and every bridge call of 5 ms or more, in one clock. It is how the 100 to 240 ms stalls above were traced to macOS's GPU driver freeing 8 to 12 GiB of wired memory in a submission's prepare step and wiring it again (above about 9 GiB wired; `sysctl iogpu.disable_wired_collector=1` does not stop it). |
| `WINMAC_METAL_ZERO_SCAN=1` | Diagnostics: once, late in a run, how much of the title memory wired for the GPU was never written (pages that are all zero), with a map by 32 MiB of each large range (2.2 of 7.6 GiB in a scripted scene). With `WINMAC_METAL_HITCH_MS` the frame summary also gets what is wrapped now, by kind. |

With on-card mips, `WINMAC_MIPS_REUSE=1` lets an in-place texture drop detail by narrowing its views. This skips the allocation and copy when retaining the finer levels costs at most 256 KiB per texture. It can raise overall memory use. Compare the mip log's `reused` count, card copies and live bytes on the same route. Off by default.

The launcher's other native Metal memory defaults (`WINMAC_MIPS_ON_CARD`, `WINMAC_METAL_ALIAS_SHARE`, `WINMAC_PAGER_ARENA`, `WINMAC_METAL_TARGET_EVICT`, `WINMAC_METAL_SHADOW_SLABS` and others) are described line by line in `tools/macos/play-main-mac.sh`; residency on 16 GB Macs is measured in [metal/RESIDENCY_16GB.md](metal/RESIDENCY_16GB.md).

`WINMAC_MIPS_DRAIN_MS=4` gives streamed mip commands a soft 4 ms CPU recording budget per frame across submissions. Unset or zero drains everything. A single operation can exceed the budget. The next frame finishes the deferred batch first, and the budget resets after 50 ms if presentation stalls. Check the cumulative deferred operation count and watch for delayed textures and higher staging memory. GPU execution and worker detiling are outside this timer.

### Native Metal: frame time and diagnostics

| Switch | What it does |
| --- | --- |
| `WINMAC_SUBRENDER_WORKERS=<6 to 8>` | Gives the title that many recording threads for its render phases instead of its five (the build it was written for only; it turns the title's async compute off). Launcher: 8 on native Metal. On a 24 GB M5 Pro, in two interleaved pairs: 25.9 against 24.3 fps mean in the world, 60 and 75 % of the 5 s windows at 25 fps or more against 31 %. |
| `WINMAC_FRAME_WAITS=1` | Diagnostics: counts the title's `Sleep` and wait calls by the place in the title that made them (calls, milliseconds a second, the longest, the threads), in a line every 5 s. Where a call asked for a time limit the line adds the milliseconds asked for and the longest a call ran past its limit (a late wake). It shows which of the title's threads stands waiting for which: with five recording threads, the render thread waited 38 ms of a 58 ms frame for them. |
| `WINMAC_METAL_HITCH_MS=<n>`, `WINMAC_METAL_HITCH_STACKS=<n>` | Diagnostics for stutter: a line for every frame longer than `n` ms with what stood in it (waits for the change tracking's lock, the bridge's submit, the GPU's time, uploads, pipelines made), and with the second every thread's stack while a frame is overdue, at most that many times. With the first set, a title that stops for good also gets every thread's stack written after 5 s without a frame and again 5 s later. `tools/macos/play-logged.sh <tag>` plays with the first at 100 and keeps the log in `bench-logs/`. |
| `WINMAC_METAL_GPU_TIMES=1`, `=2`, `=3`, `=4` | Diagnostics for where the GPU time goes: timestamps around every compute and render encoder, printed every 5 s (totals, the five longest encoders, render passes by size, and the compute encoders summed by their first pipeline; the log's "metal: compute pipeline made" lines give each pipeline's program hash). `=2` gives each program an encoder of its own, so the sums are by program. `=3` also describes the first passes on targets 3,000 texels wide or more and says what made a clear of a large target a pass of its own. `=4` prints four whole submissions encoder by encoder, with each one's start and length on the GPU's clock and the copies encoded untimed ahead of it. Indirect dispatches are counted with their own program. At `=2` or above, `0xa8b100` through `0xa8b106` identify the ambient keep, mean, place, gather, raise, air and hold passes in order. |
| `WINMAC_METAL_DUMP_COMPUTE=<folder>[:<hash>,...]` | Diagnostics: writes the translated container of each compute program a native Metal pipeline is made of (all, or those named by the 16 hex digits the log gives), with its root signature, as `<hash>.compute.dxil`, and what the host binds for it as `<hash>.compute.txt`. `DXC_LIB=<D3DMetal's libdxcompiler.dylib> target/dxc-d3dmetal -dumpbin <file>` disassembles one. |
| `WINMAC_METAL_BARRIER_GROUPS=1` | Off. The title's barrier groups are read for the textures they name, so a clear waiting for its target's next pass is not run as a pass of its own at every barrier call. Halves the passes on the 3840x2160 back buffer of the menus and loading screens (0.3 ms a frame); nothing measurable in the world, where the back buffer is 1280x720. |

### Picture

| Switch | What it does |
| --- | --- |
| `WINMAC_UAV_SIZE_LEVEL0=<hash>[,<hash>]` | Makes a size query on a writable image ask for level 0 in the listed programs (16-digit shader hashes, as the log prints them). Default: the title profile's `[shaders]` (the shadow min/max program, which otherwise writes one flat value and gives sun shadows 16x16-tile edges). `=1` does it in every program, which also gave speckles on skin, so the list is the one to use. |
| `WINMAC_NO_DEPTH_WRITE=<hash>,...` | Off by default (opt-in diagnostic switch; `0`, `off`, `false`, or `none` disables). Graphics pipelines whose pixel shader hash is listed (16 hex digits, comma-separated) get no depth write; the depth test, its function and the stencil stay as the title set them. Each changed pipeline is logged once (`pipeline gets no depth write`, with its pixel and vertex shader and old write mask). Previously enabled by default on the letterbox bar fill (`edc1cad8ffb79bc9`), which left cleared far depth under the top letterbox bar and bled outdoor sky/cloud glare into interior cutscenes; pass `WINMAC_NO_DEPTH_WRITE=edc1cad8ffb79bc9` explicitly if diagnosing bar-edge depth-of-field blur. |
| `WINMAC_EXPOSURE_REALTIME=1` | Launcher: on. The auto-exposure (the exposure program: the title profile's `[shaders] exposure`) steps by the time between the last two presents (clamped to 1/60 to 1 s) instead of the title's timer step, which the title clamps to 1/15 s; at low frame rates that made the eye adapt 5 to 13 times too slowly, so the white after some cuts lasted 11 to 13 s. Only that program's translation changes (its own shader cache entry); the title's timers, rate limits and speed stay as they are. A number of seconds instead of `1` (`0.5`) uses that step every frame, for replays and tests. Logged at start (`WINMAC_EXPOSURE_REALTIME=1: ...`). |
| `WINMAC_ALPHA_LIGHT=0` or `<scale>` | Off by default; launcher: `0` (rays off only). The ray-traced alpha light volume (32x16x64 R11G11B10_FLOAT, which lights the fog, glass, hair and particles) is cleared (`0`) or multiplied by the scale (`0.25`) by a small compute pass right after each dispatch of the alpha light's spatial filter, the program that writes it last in a frame. Without built acceleration structures every alpha ray misses and takes the sky probe, so indoors the fog carries open-sky light as a bright veil. The volume is found at the program's table place (1, 24). Alpha surfaces lose that ambient light (all of it with `0`). `1` and `off` change nothing. Logged at start and at the first pass (`WINMAC_ALPHA_LIGHT: first pass ...`). |
| `WINMAC_RAY_SKIP=activate,shadow` | Off by default; launcher: `activate,shadow` (`rays.sh` sets `0`). In frames where the title's acceleration-structure builder is held back (every frame unless `WINMAC_BVH_BUILDER=1` lets it run), leaves out the dispatches of ray passes that read structures that were never built: the screen probes' ray activation (pink and orange noise indoors and glowing hair in tile blocks without it) and the local lights' shadow rays (white radial rays and tile flashes). Their pipelines are still made. `resolve`, `activate` and `shadow` name single parts and combine with commas; `1` is `resolve,activate`; `0`, `off` or unset leave nothing out. Logged at start and with each frame line (dispatches left out per frame). |
| `WINMAC_PRESENT_PLANE=<n>`, `WINMAC_PRESENT_COMPOSITE=1`, `WINMAC_PRESENT_MAX=<W>x<H>` | See "Presented planes". |

### Diagnostics of the picture

All of these are off by default and only log; they change nothing else.

| Switch | What it does |
| --- | --- |
| `WINMAC_DEPTH_TOUCH_LOG=1` | Logs three console list calls that never reach the host, once per frame for each call and resource: `DiscardResource` (0x1b8) of a depth texture or of an object that is not WinMac's, the unknown method 0x470 and the pixel shader depth order call, these two with their raw arguments. A resource is named by its description and host texture address, and also as `#N` while a frame is being recorded. At most 64 lines per call and frame. |
| `WINMAC_MASK_COUNT=1` | Counts the newer lists' method 0x470, which the title uses as a per-draw sample mask (16 bits for each pixel of a 2x2 quad; all ones is full; 25/50/75 % masks in complementary pairs for its dithered level-of-detail fades) and which is ignored for rendering today. Counts recorded direct, indexed and mesh draws under each list's current mask, with a full mask at creation and reset. Each recognized graphics `ExecuteIndirect` counts once regardless of how many GPU draws run. Compute dispatches are excluded. Both backends log one line with their frame summary (about every 5 s), using the summary's frame count: 0x470 calls and draws per mask value, draws under non-full masks, draws before a list's first 0x470, and up to 10 shader-hash pairs ranked by draws under non-full masks. |
| `WINMAC_RENDER_SIZE_LOG=1` | Counts every draw and mesh dispatch by viewport 0's size, the size of the target it draws into (depth target if bound, else the first render target), whether colour and depth are bound, and the upscaler program it runs (a container whose program name holds `Upscale`; each such name is logged once with its hash). Every 5 s one line for the frames presented since (4 frames settle): per frame the scene pass (the viewport with the most draws that has colour and depth bound and no upscaler) and how its size spread over the frames, each upscaler's viewport and target, and the 10 largest shares of all draws by size. Shows whether the title's dynamic resolution draws a smaller viewport into its 2560x1440 targets (Series X). Counts are kept per list and handed over on a new frame, reset or release. |
| `WINMAC_HALVES_REPORT=<hash>,...` or `all` | Translates the listed programs again, past the shader cache, and logs one `halves report` line each: whether the wave64 program kept the walked form (`form=walk`, exact), a lockstep form, or the program as it stands (`form=form`), and for the last how many reads across the 32-lane halves are answered by the reader's own half (an approximation, by reason) and why the walk did not apply. |

### Wine, D3DMetal and Rosetta

| Switch | What it does |
| --- | --- |
| `WINMAC_PATCH_WIDE=<list>` | Splits the 256-bit stores listed by `cargo xtask wide-stores` into 128-bit halves, so fault tracking does not stop Rosetta on them (see "Stores into protected pages"). |
| `WINMAC_MESH_OVER_LIMIT=1` | Makes mesh pipelines whose outputs are over Metal's 32 KiB anyway (refused under Wine by default, as they hang the queue). |
| `WINMAC_STEP_OVER=pool` | Steps over the title's "no free element" traps: an `int3` followed by `xor r, r`, the shape of a full fixed-size pool's allocator, whose caller then gets the NULL it already checks for. The measured title hits one (the instance lists' pool) about 20 minutes into the opening when frames take seconds. A list of hex offsets also works. |
| `WINMAC_WINE_ADDR=1` | Keeps WinMac's own large mappings away from the addresses Wine searches for thread stacks (see "`ntdll-skip-host-mappings.patch`"). |
| `WINMAC_WINE_XBOX_BLE=1` | A build-time switch for `setup.sh` / `tools/macos/build-crossover-wine.sh`: adds `tools/macos/patches-optional/winebus-xbox-ble.patch`, which lists the Xbox One S and Elite 2 Bluetooth LE product IDs (`0x0b20`, `0x0b22`) as Xbox gamepads in winebus, for a controller that connects but gives the title no input. Rebuilds winebus; not tested against a Wine source tree. To drop it again, remove `target/crossover` and run setup without the switch. |
| `WINMAC_WINE_GAME_MODE=1` | A build-time switch as above: adds `tools/macos/patches-optional/ntdll-game-bundle.patch`, which starts Wine's processes from an app bundle that names a game, so that macOS can turn Game Mode on while the title is full screen. `WINMAC_GAME_MODE=0` goes back to the plain loader for one run. Rosetta only: the native ARM64 loader is signed by others and stays as it is. Adapted from earlier GPL-3.0-or-later projects (see NOTICE); on an M5 Pro (Apple family 10) no change in frame rate; not measured on other families. macOS keeps a shader cache of its own for the bundle, so the first start with it can stand still for several seconds as the world loads (7.7 s on the M5 Pro). To drop it again, remove `target/crossover` and run setup without the switch. |

### Windows and sound

| Switch | What it does |
| --- | --- |
| `WINMAC_WINDOW_SECONDARY=1` | Opens the title's window on the only non-primary display. |
| `WINMAC_WINDOW_SECONDARY=x,y` | Opens the title's window on the display that holds the desktop point `x,y`, for layouts with more than one extra display (a Sidecar iPad beside two monitors, say). |
| `WINMAC_AUDIO_FOLLOW_DEFAULT=0` | Pins each playback stream to the output device that was the default when it started, as CrossOver's Wine does, instead of following the Mac's default output when it changes (EarPods, AirPods, speakers). See "`coreaudio-follow-default-output.patch`" and "`coreaudio-vanished-output.patch`". |
| `WINMAC_AUDIO_PRIORITY=0` | Leaves the title's mixer and the audio decoder threads at the priority they start with. By default on native Metal (`tools/macos/play-main-mac.sh` sets `1`) the mixer goes on macOS's real-time policy and the decoders to high priority; `WINMAC_AUDIO_RT=0` keeps the mixer off the real-time policy. With other programs busy on every core of a 15-core M5 Pro the mixer made 90 to 150 of its 187.5 blocks a second without it, and 186 to 188 with it and `WINMAC_PROCESS_PRIORITY` together (either alone: 95 to 165). |
| `WINMAC_PROCESS_PRIORITY=0` | Leaves the process at normal priority. By default on native Metal it runs above normal and out of the efficiency mode. No frame rate or GPU time difference was measured without other load. |
| `WINMAC_AUDIO_CUSHION_MS=<ms>` | A reserve of 1 to 100 ms in front of CoreAudio for the title's output stream, off unless set (`coreaudio-underrun-cushion.patch` above). Needs the Wine built by `./setup.sh` with that patch. |
| `WINMAC_SPATIAL_QUEUE=1` | Try adaptive buffering for 48 kHz static float objects. Adds latency. See Experimental adaptive output above. |
| `WINMAC_AUDIO_DIAG=1` | Diagnostics for sound: `audio diag` (mixer rate and gaps, decode time), `spatial audio diag` (full buffers) and, with the patched Wine, `winmac_coreaudio: ... ran dry` lines. The table under `coreaudio-underrun-cushion.patch` says how to read them. |
| `WINMAC_METALFX_PREWARM=0` | Makes no MetalFX temporal scaler in the background at the first present. By default the one the last start used is made then (its key is kept as `temporal-scaler.key` beside the Metal shader cache), so the first upscale in the world does not wait for it; `<render size>,<output size>` names one instead (`docs/tuning.md`). |
| `WINMAC_SILENT_AUDIO=1` | Routes title playback to WinMac's silent spatial-audio endpoint even when the host has an active output device, keeping the title's playback clock running during muted or automated runs. Hosts without an active render device use the silent endpoint automatically. |

## Checks against your own copy of the Microsoft GDK

If you have the GDK (with its Xbox parts), three checks compare WinMac's code with Microsoft's. They only read the SDK's files where you keep them. Never copy its headers or DLLs into the repository ([asset-policy.md](asset-policy.md)).

```bash
GDK=".../Microsoft GDK/261000"   # your own copy
cargo xtask gdk-slots "$GDK/xbox/include/gen9/d3d12_xs.h"   # our D3D12.X method slots beside the header's
export WINMAC_GDK_BIN="$GDK/GXDK/bin/Scarlett"
tools/macos/test-wine.sh -p winmac-formats --test gdk_bcpack -- --ignored --nocapture   # BCPack.dll packs, we unpack
tools/macos/test-wine.sh -p winmac-hle --test gdk_xg -- --ignored --nocapture           # xg_xs.dll layouts and tiling vs ours
```

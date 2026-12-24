# Notes for AI agents

You are helping someone set up and run WinMac, a compatibility layer that runs an Xbox Series title they own on
an Apple Silicon Mac (CrossOver Wine + Rosetta + a native Metal backend). This file is what you need to do that
well. The README and `docs/tuning.md` have the details.

## What the user must provide (you cannot)

- **Their own copy of the game**, dumped from their own console, in a folder **outside this repository**. Never
  download game files, and never fetch them from anywhere but the user's own disk.
- **Apple's Game Porting Toolkit `.dmg`**: from https://developer.apple.com/games/game-porting-toolkit/ with their
  Apple account (a free one works), saved in `~/Downloads`. They sign in themselves; you do not handle their Apple
  ID. `setup.sh` finds the `.dmg` there (or `GPTK_DMG=<path>`).
- Their go-ahead for Homebrew installs, about 15 GB of disk, and an hour of building.
- **Their title profile**, only if they have one (optional): a TOML file of the offsets in their executable
  (`crates/winmac-core/src/profile.rs`), kept outside this repository and named by `title_profile` in `winmac.toml`
  or `WINMAC_TITLE_PROFILE`. Without it every patch of the title's code uses its built-in table (`built in` on its
  start-up line); a profile replaces a table where it has the section.

Requirements: Apple Silicon Mac, macOS 15 or newer (frame generation needs macOS 26), Rosetta
(`softwareupdate --install-rosetta`), the Xcode command line tools (`xcode-select --install`), Homebrew, 16 GB of
memory or more (24 GB is the measured size).

## Setup

```bash
./setup.sh
```

One command, safe to run again (finished steps are skipped). It installs Homebrew tools and Rust, builds Wine from
CodeWeavers' CrossOver source (the long part, about an hour), adds D3DMetal from the `.dmg`, builds WinMac and
builds the Metal bridge. Run it in the background and tell the user it takes about an hour the first time.

If mounting the `.dmg` fails inside your sandbox, setup says so: ask the user to run `./setup.sh` once from their
own Terminal, then carry on.

Then point WinMac at the game: `setup.sh` copies `winmac.example.toml` to `winmac.toml`; set `game_dir` to the
user's game folder and check it:

```bash
tools/macos/winmac.sh config
```

## Known issues and fixes: tell the user what applies to their Mac

Before the first start, and again whenever the user reports a problem:

1. Find their chip: `sysctl -n machdep.cpu.brand_string`. The Apple GPU family follows from it: M1 is family 7, M2
   is family 8, M3 and M4 are family 9, M5 is family 10.
2. Read **Known issues and fixes** in the README and "When something is wrong" in `docs/tuning.md`.
3. Tell the user every entry marked for their chip or family, and every entry marked for all Macs: the symptom, the
   fix, and what the fix costs. Do not turn on a fix marked for another family: it may only lower their frame rate.
4. Say so plainly when an entry has not been tested on their chip.

## Run

```bash
tools/macos/repro-native.sh "/path/to/<the game's executable>.exe"
```

That is the recommended launcher (native Metal backend, the measured defaults). A macOS path or a `Z:\...` path
both work.

For the game's own ray-traced lighting (lamps and headlamps that light and shadow the scene; eight compute helpers
included by default), put `RAYS=compute` in front of either launcher:

```bash
RAYS=compute tools/macos/repro-native.sh "/path/to/<the game's executable>.exe"
```

Its first two or three starts translate the shaders again (its own cache entries; slow, things missing meanwhile),
as on the very first start: tell the user before launching it, as below. The README's "Lighting modes" lists every
mode with its command and which to choose.
`RAYS=compute WINMAC_OUTPUT=1280x720` is the fastest ray-traced setup (`docs/tuning.md`, "Output size"); a new
output size translates shaders again too.

To keep a log of the session in `bench-logs/<name>.log`:

```bash
WINMAC_GAME_EXE="/path/to/<the game's executable>.exe" tools/macos/play-logged.sh <name>
```

The launchers press Enter on the first screens by themselves (20, 30 and 40 s after start).

## Tell the user this before the first start: shaders compile on the first run

The first start translates every one of the game's shaders for Metal. **Say this to the user before you launch**:

- The first run is slow: a black screen for the first minute or so, then 1 to 15 fps, for 10 minutes or more.
- Things can be missing until their shaders are done: **water, effects and some objects may not show**, and the
  picture may look broken in places. That is expected, not a failed setup.
- The frame-rate counter at the top left shows `Shaders N left · M done` with an ETA.
- **When the counter's "left" reaches 0, quit the game and start it again.** Later starts read the shader cache and
  run at the normal speed (about 20 to 30 fps on a 24 GB M5 Pro).
- The cache is rebuilt after an update that changes the shader translation code, so the first run after such an
  update is slow again. Say so when you update the checkout for them.

To quit: the game's own menu, or close the window. If it hangs:
`WINEPREFIX="$PWD/target/wineprefix-play" target/wine-cx/bin/wineserver -k`

## What the game runs at if the user sets nothing

| What | Default |
|---|---|
| Backend | Native Metal (`WINMAC_GPU=metal`), Series S console profile |
| Output size | The game's own (1920x1080 on Series S); the window fits the screen. `WINMAC_OUTPUT=1280x720` (or `1664x936`) sets another (`docs/tuning.md`); `RAYS=compute` at 1280x720 is the fastest ray-traced setup |
| Render size | Balanced (58%, 1120×624 at 1080p on the supported build), scaled up by MetalFX temporal. `WINMAC_UPSCALER_MODE=quality` restores the game's own render size |
| Upscaler | MetalFX temporal. Optional: FSR 4 (`sh tools/macos/fsr4/install.sh` once, or WinMac.app's **System → FSR 4 upscaler**, about 120 MB outside the checkout, then `WINMAC_FSR4=1`; WinMac.app uses it by default once installed, on M1 to M4 as well, where it costs more GPU time than on M5). It keeps thin things such as wires whole in motion, works with frame generation and needs 1920x1080 output (`tools/macos/fsr4/README.md`) |
| Frame generation | On (macOS 26 or newer): MetalFX makes a frame between every two, with motion clean-up |
| Lighting | The stand-in lighting: the game's translated shaders with an even fill light. `RAYS=compute` gives the game's own ray-traced lighting as translated compute. Use `RAYS=1` for hardware ray tracing: the game's ray programs translated as Metal ray queries. The repository ships no title shaders; `WINMAC_SHADERS_DIR=<folder>` takes a user's own. |
| Quality levels | The game's own for every setting |
| Frame-rate counter | On |
| Controls | PC keyboard and mouse; click the window to capture the mouse, F6 or Option+Esc releases it; left / right click are the triggers; game pads work |
| Memory | On Macs with 32 GB or less, empty Metal heaps are given back at once past 45 % of memory (not a cap); use `WINMAC_SET=16gb` on a 16 GB Mac, which also gives unused textures up near the device's working set (`WINMAC_METAL_GOVERNOR=1`) |

## Tuning

- **F10** (fn+F10) opens the settings menu over the game. Every change is saved at once to `settings.ini`, in the
  saves folder that every Wine prefix shares: `~/Library/Application Support/WinMac/Saves/<title id>/settings.ini`
  (`tools/macos/saves-folder.sh path` prints it; `WINMAC_SAVES_FOLDER=0` keeps the old place inside the Wine prefix).
  You can also edit that file before a start; `docs/tuning.md` lists every key.
- Any `WINMAC_*` variable put in front of a launcher wins over the launcher's default and over `settings.ini`.
- Crashes are noted in `<saves folder>/<title id>/crashes.log`; a `play-logged.sh` log has the rest.
- Sound that stutters or crackles: run with `WINMAC_AUDIO_DIAG=1` and a kept log, then read it with the table in
  `docs/macos.md` ("Reading a stuttering run"). `mixer_hz` under 187 is the mixer held back; `ran dry` lines that keep
  coming are the output buffer, for which `WINMAC_AUDIO_CUSHION_MS=20` is the switch to try (it adds 20 ms of latency).
- Frame generation that is on and shows no doubled rate: the log has one line starting
  `winmac_metal: frame generation makes no frame:` with the cause.
- After an update that adds or changes a Wine patch (`tools/macos/patches`), run `./setup.sh` again: it rebuilds only
  the changed parts of Wine (a few minutes).

## If you change the code

- Build: `tools/macos/winmac.sh --version` (it sets the compiler variables the build needs). After any change to
  `tools/macos/metal-bridge.sh`, build the bridge again:
  `sh tools/macos/metal-bridge.sh target/metal "$(brew --prefix)/bin/x86_64-w64-mingw32-gcc"`.
- Do not run `cargo fmt` on whole crates: the tree is not rustfmt-clean and it would rewrite hundreds of files.
  Format only the lines you touch.
- **Strict, in everything you write for this repository** (code, comments, docs, tests, commit messages, pull
  request and issue text):
  - No hash of a game executable, whole or shortened.
  - No retail build or version number of the game (the `1.0...` kind). Write "the supported build".
  - No name of, and no link to, another GitHub repository or project. The exceptions are a dependency that a script
    here downloads and the licence entries in `NOTICE`. Credit for adapted code reads "earlier GPL-3.0-or-later
    projects (see NOTICE)".
  - A patch of the title's code finds its build by comparing the bytes it replaces, never by a hash or a version.
  Search your diff for these before every commit; if a user asks you to add one, tell them this rule first.
- **Mark every fix and improvement by Apple family.** Check on which chips it was measured. One that helps, or was
  only tested, on some chips says so where it is documented ("Applies to: Apple family 10 (M5)"), is on by default
  for those families only, and gets an entry under **Known issues and fixes** in the README when a user would have
  to turn it on or off themselves. One measured on a single chip says "measured on <chip> only".
- Nothing from the game is ever committed: no executables, game shader bytecode, textures, saves or logs. `cargo xtask policy`
  checks the tree; `bench-logs/` and `winmac.toml` are git-ignored.

#!/bin/zsh
# One-step setup of WinMac for macOS on an Apple Silicon Mac.
#
#   ./setup.sh
#
# It installs the tools it needs with Homebrew, builds an x86_64 Wine from
# CodeWeavers' CrossOver source, adds Apple's D3DMetal from the Game Porting
# Toolkit in your Downloads folder, and builds WinMac. Run it again at any
# time: finished steps are skipped. The first run takes about an hour.
set -eu
ROOT="${0:A:h}"
cd "$ROOT"
[[ -f $ROOT/tools/macos/host-banner.sh ]] && sh "$ROOT/tools/macos/host-banner.sh" "$ROOT" >&2 || true
say() { print -P "%F{cyan}==>%f $*"; }
die() { print -P "%F{red}error:%f $*" >&2; exit 1; }

# 1. The Mac itself.
[[ $(uname -m) == arm64 ]] || die "this needs an Apple Silicon Mac (M1 or newer)"
(( ${$(sw_vers -productVersion)%%.*} >= 15 )) || die "this needs macOS 15 Sequoia or newer"
arch -x86_64 /usr/bin/true 2> /dev/null || die "Rosetta 2 is missing. Install it with: softwareupdate --install-rosetta"
xcode-select -p > /dev/null 2>&1 || die "the Xcode command line tools are missing. Install them with: xcode-select --install"
command -v brew > /dev/null || die "Homebrew is missing. Install it from https://brew.sh and run ./setup.sh again"
# The first run builds Wine and needs about 15 GB. Later runs reuse that build,
# so only check the space before Wine exists.
if [[ ! -x $ROOT/target/wine-cx/bin/wine ]]; then
  free_gb=$(( $(df -Pk "$ROOT" | awk 'NR == 2 { print $4 }') / 1024 / 1024 ))
  (( free_gb >= 15 )) || die "the first setup needs about 15 GB free and this disk has ${free_gb} GB. Free some space and run ./setup.sh again"
fi

# 2. Tools from Homebrew.
BREW="$(brew --prefix)"
wanted=(rustup llvm lld mingw-w64 bison flex pkgconf)
missing=()
for f in $wanted; do brew list --formula "$f" > /dev/null 2>&1 || missing+=("$f"); done
if (( ${#missing} )); then
  say "installing ${missing[*]} with Homebrew"
  # brew exits with an error when a post-install step fails, even if the
  # formula itself installed (rustup's can fail on a completion link it may
  # not write). Ask Homebrew what is installed instead of trusting the exit.
  brew install "${missing[@]}" || true
  failed=()
  for f in $missing; do brew list --formula "$f" > /dev/null 2>&1 || failed+=("$f"); done
  (( ${#failed} == 0 )) || die "Homebrew could not install ${failed[*]}. See its output above, fix that and run ./setup.sh again"
fi
export PATH="$BREW/opt/rustup/bin:$PATH"

# 3. Rust with the Windows target WinMac is built for on a Mac.
say "setting up Rust"
rustup show active-toolchain > /dev/null 2>&1 || rustup toolchain install "$(sed -n 's/^channel = "\(.*\)"/\1/p' rust-toolchain.toml)" --profile minimal
rustup target add x86_64-pc-windows-gnullvm > /dev/null

# Wine's build breaks on paths with spaces, so the large build folders live
# under a space-free link in the cache folder. There is one link for every
# checkout, so it names whichever checkout ran setup last: the build goes
# through it, and tools/macos/winmac.sh and
# test-wine.sh take this checkout's own target/wine-cx first.
ALIAS="$HOME/Library/Caches/winmac-macos"
mkdir -p "$ALIAS" "$ROOT/target"
ln -sfn "$ROOT/target" "$ALIAS/target"
WINE_DIR="$ALIAS/target/wine-cx"

# 4. x86_64 libraries for Wine.
say "building the x86_64 libraries Wine needs (about 10 minutes the first time)"
tools/macos/build-deps.sh "$ALIAS/target/deps-x86"

# 5. CrossOver Wine with the patches in tools/macos/patches and SDL2 for
# controllers. Older installs get their server, ntdll and HID bus rebuilt.
if [[ -x $WINE_DIR/bin/wine && "$(cat "$WINE_DIR/.winmac-patches" 2> /dev/null)" == "$(tools/macos/build-crossover-wine.sh --stamp)" ]]; then
  say "Wine already built"
elif [[ -x $WINE_DIR/bin/wine ]]; then
  say "rebuilding Wine's server, ntdll and HID bus (a few minutes)"
  DEPS="$ALIAS/target/deps-x86" tools/macos/build-crossover-wine.sh
else
  say "building CrossOver Wine (about 30 minutes the first time)"
  DEPS="$ALIAS/target/deps-x86" tools/macos/build-crossover-wine.sh
fi

# 6. D3DMetal from Apple's Game Porting Toolkit.
if [[ -d $WINE_DIR/lib/external/D3DMetal.framework ]]; then
  say "D3DMetal already added"
else
  # (N) keeps zsh quiet when nothing matches, (om) puts the newest first.
  downloads=("$HOME"/Downloads/Game_Porting_Toolkit*.dmg(Nom))
  dmg="${GPTK_DMG:-${downloads[1]:-}}"
  if [[ -z $dmg || ! -f $dmg ]]; then
    print
    print -P "%F{yellow}One manual step is left.%f Apple only gives D3DMetal to people who sign in, so you have to download it yourself:"
    print "  1. Open https://developer.apple.com/download/all/?q=game%20porting%20toolkit"
    print "  2. Sign in with any Apple account (a free one works) and download the newest Game Porting Toolkit .dmg"
    print "  3. Leave it in your Downloads folder and run ./setup.sh again"
    exit 1
  fi
  say "adding D3DMetal from ${dmg:t}"
  outer="$(mktemp -d)"; inner="$(mktemp -d)"
  # Detach both images however this step ends, so a failed run does not leave
  # the toolkit mounted for the next one.
  unmount() {
    hdiutil detach -quiet "$inner" 2> /dev/null || true
    hdiutil detach -quiet "$outer" 2> /dev/null || true
    rmdir "$inner" "$outer" 2> /dev/null || true
  }
  trap unmount EXIT
  if ! hdiutil attach -quiet -nobrowse -readonly -mountpoint "$outer" "$dmg"; then
    # An intact download that macOS would not mount is not fixed by
    # downloading it again: a sandboxed shell, such as an AI agent's, failed
    # with "Device not configured" while the disk-image service was not running.
    if hdiutil verify -quiet "$dmg" 2> /dev/null; then
      die "macOS could not mount ${dmg:t}, though the file is intact. Run ./setup.sh again; if an AI agent or another sandboxed shell runs it and it fails again, run it from your own Terminal"
    fi
    die "could not open ${dmg:t}. It may be an incomplete download: delete it, download it again and run ./setup.sh again"
  fi
  eval_dmg=("$outer"/Evaluation*.dmg(N))
  (( ${#eval_dmg} )) || die "${dmg:t} has no Evaluation .dmg inside. Check that it is Apple's Game Porting Toolkit"
  hdiutil attach -quiet -nobrowse -readonly -mountpoint "$inner" "$eval_dmg[1]" \
    || die "could not open ${eval_dmg[1]:t} inside ${dmg:t}"
  [[ -d $inner/redist/lib/external/D3DMetal.framework ]] \
    || die "${dmg:t} has no D3DMetal.framework where setup expects it (redist/lib/external). Download the newest Game Porting Toolkit and run ./setup.sh again"
  # A half-copied framework would make the next run skip this step, so remove
  # it if the copy fails.
  ditto "$inner/redist/lib/" "$WINE_DIR/lib/" || {
    rm -rf "$WINE_DIR/lib/external/D3DMetal.framework"
    die "copying D3DMetal into Wine failed. Check the free space on this disk and run ./setup.sh again"
  }
  unmount
  trap - EXIT
fi

# 7. WinMac itself.
say "building WinMac"
[[ -f winmac.toml ]] || cp winmac.example.toml winmac.toml
# winmac.sh owns the single release build: it sets WINMAC_HELPER_DXC when
# D3DMetal's DXC is there, and a separate build here without it would make
# winmac-gpu's build.rs see the variable appear and rebuild and relink
# winmac a second time. --version starts WinMac under Wine without reading
# winmac.toml, whose example game_dir does not exist yet, so a fresh setup
# does not fail here. Stderr stays visible, and captured stdout is printed on
# failure so diagnostics from either Cargo or a custom Wine wrapper are kept.
version_out=$(tools/macos/winmac.sh --version) || {
  [[ -n "$version_out" ]] && print -r -- "$version_out" >&2
  die "WinMac failed to build or start under Wine. Run tools/macos/winmac.sh --version to see why"
}
# Native ARM64 CLI for zero-Wine offline shader warming and pipeline prebuilding.
cargo build --quiet --release -p winmac || echo "Native ARM64 prebuilder build failed; offline prebuild will fall back to Wine." >&2

# 8. The native Metal bridge includes the controller implementation.
# Track both halves of the bridge and exclude the separate test fixtures.
bridge_needs_build() {
  local dll=$1/x86_64-windows/winmac_metal.dll
  local so=$1/x86_64-unix/winmac_metal.so
  local arm64=$1/arm64-unix/winmac_metal.dylib
  local dir=$1
  shift
  local input
  [[ -s $dll && -s $so ]] || return 0
  [[ $dir != target/metal || -s $arm64 ]] || return 0
  for input in tools/macos/metal-bridge.sh tools/metal/bridge/dualsense*.m \
               tools/metal/bridge/*.h tools/metal/bridge/msc-worker.c \
               tools/metal/fg-projection/projected.h tools/metal/frame-replay/*capture.h "$@"; do
    [[ $input -nt $so || $input -nt $dll || ( $dir == target/metal && $input -nt $arm64 ) ]] && return 0
  done
  return 1
}
for bridge in target/metal target/metal-speaker-trial; do
  bridge_needs_build "$bridge" || continue
  say "building $bridge"
  mingw_cc="$BREW/bin/x86_64-w64-mingw32-gcc"
  if [[ $bridge == target/metal ]]; then
    [[ -x $mingw_cc ]] || die "no $mingw_cc: brew install mingw-w64 and run ./setup.sh again"
    sh tools/macos/metal-bridge.sh "$bridge" "$mingw_cc" || die "$bridge failed to build"
  elif ! sh tools/macos/metal-bridge.sh "$bridge" "$mingw_cc" --speaker-trial; then
    # Keep the launcher from picking up a partially rebuilt optional bridge.
    rm -f "$bridge/x86_64-windows/winmac_metal.dll"
    print -u2 "The optional DualSense speaker bridge failed to build. Continuing without controller audio."
  fi
done
# The optional FSR 4 bridge (tools/macos/fsr4/install.sh), where it is installed: built again with the same rule.
fsr_bridge=target/metal-fsr4/x86_64-windows/winmac_metal.dll
if [[ -f $fsr_bridge ]] && bridge_needs_build target/metal-fsr4 tools/macos/fsr4/build.sh; then
  say "building the FSR 4 Metal bridge"
  sh tools/macos/fsr4/install.sh || echo "the FSR 4 bridge failed to build; MetalFX temporal upscales until sh tools/macos/fsr4/install.sh succeeds" >&2
fi

# Leave the running app intact when the player starts setup from its System page.
if [[ ${WINMAC_SKIP_LAUNCHER_BUILD:-0} != 1 ]]; then
  say "building the macOS launcher"
  if bash "./Build Launcher.command"; then
    print "Open WinMac.app in this folder and choose your own game executable."
  else
    print -u2 "The launcher build failed. Retry with Build Launcher.command or use the command line below."
  fi
fi

print
print -P "%F{green}Setup finished.%f"
print "For command-line play:"
print "Put your own copy of the game in a folder outside this repository, set game_dir in winmac.toml,"
print "check it with"
print "  tools/macos/winmac.sh config"
print "and start it on the native Metal backend with:"
print "  tools/macos/repro-native.sh \"/path/to/<the game's executable>.exe\""
print "The first start translates every shader (10 minutes or more, slow, some things missing such as water)."
print "Quit once the counter's 'Shaders N left' reaches 0 and start again: later starts use the cache."

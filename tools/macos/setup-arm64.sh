#!/bin/zsh
# Guided, one-command setup for optional Native ARM64 Wine 12 + ARM64EC on
# Apple Silicon Macs (see docs/macos-arm64.md).
#
#   tools/macos/setup-arm64.sh
#
# Safe to run again at any time: finished steps are skipped, and whenever Apple
# requires a manual sign-in download (Metal Shader Converter, provisioning
# profile, or optional GPTK 4.0 beta 4 .dmg) this script prints exact numbered
# instructions and picks up where it left off on the next run.
#
# Existing Rosetta setups (./setup.sh) are left untouched.
set -eu
ROOT="${0:A:h:h:h}"
cd "$ROOT"
say() { print -P "%F{cyan}==>%f $*"; }
warn() { print -P "%F{yellow}note:%f $*" >&2; }
die() { print -P "%F{red}error:%f $*" >&2; exit 1; }

seeded_rosetta_cache=0

# Copy-on-write seed a fresh ARM64 prefix's WinMac cache from an existing
# Rosetta prefix (target/wineprefix-play) so DXIL shaders/ and
# early-pipelines.txt start warm without extra disk usage on APFS. On
# already-populated ARM64 prefixes, never overwrite shaders/ or metal/, and
# merge only missing lines into early-pipelines.txt.
seed_cache_from_rosetta() {
  local pfx="$1"
  local rosetta_pfx="${2:-$ROOT/target/wineprefix-play}"
  [[ ${WINMAC_ARM64_SEED_CACHE:-1} != 0 ]] || return 0
  [[ -d $rosetta_pfx/drive_c/users ]] || return 0

  local src="" cand=""
  local preferred="$rosetta_pfx/drive_c/users/${USER}/AppData/Local/winmac/cache"
  if [[ -d $preferred/shaders || -d $preferred/metal || -s $preferred/early-pipelines.txt ]]; then
    src="$preferred"
  else
    for cand in "$rosetta_pfx"/drive_c/users/*/AppData/Local/winmac/cache(N/); do
      [[ $cand == */Public/AppData/* ]] && continue
      if [[ -d $cand/shaders || -d $cand/metal || -s $cand/early-pipelines.txt ]]; then
        src="$cand"
        break
      fi
    done
  fi
  [[ -n $src ]] || return 0

  local dst_user="$pfx/drive_c/users/${USER}"
  if [[ ! -d $dst_user && -d $pfx/drive_c/users ]]; then
    for cand in "$pfx"/drive_c/users/*(N/); do
      [[ ${cand:t} == Public ]] && continue
      dst_user="$cand"
      break
    done
  fi
  local dst="$dst_user/AppData/Local/winmac/cache"

  # Shader data, Metal archives and pipeline history can warm independently.
  # Only seed empty directories. Never copy the entire Rosetta cache.
  local part
  local -a entries
  for part in shaders metal; do
    [[ -d $src/$part && ! -L $dst/$part ]] || continue
    # Y1 stops at the first entry, including dotfiles with D.
    entries=("$src/$part"/*(NDY1))
    (( ${#entries} )) || continue
    entries=("$dst/$part"/*(NDY1))
    (( ${#entries} == 0 )) || continue
    mkdir -p "$dst/$part"
    cp -cnR "$src/$part/." "$dst/$part/" 2>/dev/null || cp -nR "$src/$part/." "$dst/$part/"
    seeded_rosetta_cache=1
    say "seeded ARM64 $part/ from Rosetta prefix"
  done

  if [[ -s $src/early-pipelines.txt ]]; then
    mkdir -p "$dst"
    local before=0 after=0 tmp=""
    [[ -f $dst/early-pipelines.txt ]] && before=$(wc -l < "$dst/early-pipelines.txt" | tr -d ' ')
    tmp="$(mktemp "$dst/early-pipelines.txt.XXXXXX")"
    if [[ -f $dst/early-pipelines.txt ]]; then
      awk '!seen[$0]++' "$dst/early-pipelines.txt" "$src/early-pipelines.txt" > "$tmp"
    else
      awk '!seen[$0]++' "$src/early-pipelines.txt" > "$tmp"
    fi
    mv "$tmp" "$dst/early-pipelines.txt"
    after=$(wc -l < "$dst/early-pipelines.txt" | tr -d ' ')
    if (( after > before )); then
      seeded_rosetta_cache=1
      say "merged $(( after - before )) new early-pipelines.txt entries from Rosetta prefix"
    fi
  fi
}

[[ ${WINMAC_SETUP_ARM64_SOURCE_ONLY:-0} != 1 ]] || return 0

# 1. Machine and OS checks.
[[ $(uname -m) == arm64 ]] || die "this needs an Apple Silicon Mac (M1 or newer)"
macos_major="${$(sw_vers -productVersion)%%.*}"
if (( macos_major < 27 )); then
  die "native ARM64 Wine requires macOS 27 or newer (for Apple's cross-architecture-support entitlement). On macOS ${macos_major}, use ./setup.sh (Rosetta 2) instead."
fi
xcode-select -p > /dev/null 2>&1 || die "Xcode Command Line Tools are missing. Install them with: xcode-select --install"
command -v brew > /dev/null || die "Homebrew is missing. Install it from https://brew.sh and run tools/macos/setup-arm64.sh again"

ALIAS="$HOME/Library/Caches/winmac-macos-arm64"
mkdir -p "$ALIAS" "$ROOT/target"
ln -sfn "$ROOT/target" "$ALIAS/target"
WINE_DIR="$ALIAS/target/wine-arm64"

if [[ ! -x $WINE_DIR/bin/wine ]]; then
  free_gb=$(( $(df -Pk "$ROOT" | awk 'NR == 2 { print $4 }') / 1024 / 1024 ))
  (( free_gb >= 20 )) || die "first-time ARM64 Wine + FEX setup needs about 20 GB free and this disk has ${free_gb} GB. Free some space and run tools/macos/setup-arm64.sh again"
fi

# 2. Homebrew tools and Rust arm64ec target.
BREW="$(brew --prefix)"
wanted=(rustup cmake ninja bison flex msitools llvm lld pkgconf sdl2 gnutls freetype)
missing=()
for f in $wanted; do brew list --formula "$f" > /dev/null 2>&1 || missing+=("$f"); done
if (( ${#missing} )); then
  say "installing ${missing[*]} with Homebrew"
  brew install "${missing[@]}" || true
  failed=()
  for f in $missing; do brew list --formula "$f" > /dev/null 2>&1 || failed+=("$f"); done
  (( ${#failed} == 0 )) || die "Homebrew could not install ${failed[*]}. Fix the error above and run tools/macos/setup-arm64.sh again"
fi
export PATH="$BREW/opt/rustup/bin:$PATH"

say "setting up Rust (arm64ec-pc-windows-msvc)"
rustup show active-toolchain > /dev/null 2>&1 || rustup toolchain install "$(sed -n 's/^channel = "\(.*\)"/\1/p' rust-toolchain.toml)" --profile minimal
rustup target add arm64ec-pc-windows-msvc > /dev/null

# 3. llvm-mingw (arm64ec-w64-mingw32-clang), downloaded and checksum-verified automatically.
LLVM_MINGW_VER="20261202"
LLVM_MINGW_TAR="llvm-mingw-${LLVM_MINGW_VER}-ucrt-macos-universal.tar.xz"
LLVM_MINGW_URL="https://github.com/mstorsjo/llvm-mingw/releases/download/${LLVM_MINGW_VER}/${LLVM_MINGW_TAR}"
LLVM_MINGW_SHA="cbf33e0d169989c45f250c01e22f6db85471def1c53474a9b408419de2f2e4fa"

LLVM_MINGW="${WINMAC_LLVM_MINGW:-}"
if [[ -z $LLVM_MINGW ]]; then
  for cand in "$ROOT/target/llvm-mingw" "$ALIAS/target/llvm-mingw"; do
    [[ -x $cand/bin/arm64ec-w64-mingw32-clang ]] && { LLVM_MINGW="$cand"; break; }
  done
fi
if [[ -z $LLVM_MINGW || ! -x $LLVM_MINGW/bin/arm64ec-w64-mingw32-clang ]]; then
  LLVM_MINGW="$ROOT/target/llvm-mingw"
  tar_path="$ROOT/target/$LLVM_MINGW_TAR"
  say "downloading llvm-mingw ${LLVM_MINGW_VER} (~120 MB)"
  if [[ ! -f $tar_path ]] || [[ "$(shasum -a 256 "$tar_path" | awk '{print $1}')" != "$LLVM_MINGW_SHA" ]]; then
    curl -fL --retry 3 -o "$tar_path.part" "$LLVM_MINGW_URL" \
      || die "could not download $LLVM_MINGW_URL. Check your internet connection and run tools/macos/setup-arm64.sh again"
    got_sha="$(shasum -a 256 "$tar_path.part" | awk '{print $1}')"
    [[ "$got_sha" == "$LLVM_MINGW_SHA" ]] \
      || { rm -f "$tar_path.part"; die "llvm-mingw download checksum mismatch (got $got_sha)"; }
    mv -f "$tar_path.part" "$tar_path"
  fi
  say "extracting llvm-mingw into target/llvm-mingw"
  rm -rf "$LLVM_MINGW.tmp"
  mkdir -p "$LLVM_MINGW.tmp"
  tar -xf "$tar_path" --strip-components=1 -C "$LLVM_MINGW.tmp" \
    || die "failed to extract $tar_path"
  rm -rf "$LLVM_MINGW"
  mv "$LLVM_MINGW.tmp" "$LLVM_MINGW"
else
  say "llvm-mingw already installed at $LLVM_MINGW"
fi
export LLVM_MINGW WINMAC_LLVM_MINGW="$LLVM_MINGW"

# 4. Microsoft ARM64EC CRT + Windows 11 SDK import libraries.
say "checking Microsoft ARM64EC SDK import libraries"
"$ROOT/tools/macos/fetch-arm64ec-sdk.sh"

# 5. Standalone Apple Metal Shader Converter (arm64/universal), or local CrossOver Preview's fat copy.
MSC_LIB="${WINMAC_MSC_LIB:-/usr/local/lib/libmetalirconverter.dylib}"
if [[ -z ${WINMAC_MSC_LIB:-} ]] && { [[ ! -f $MSC_LIB ]] || ! file -bL "$MSC_LIB" 2>/dev/null | head -n 1 | grep -q 'arm64'; }; then
  for cx_app in "/Applications/CrossOver Preview.app" "$HOME/Applications/CrossOver Preview.app"; do
    cx_msc="$cx_app/Contents/SharedSupport/CrossOver/lib/apple_gptk/external/D3DMetal.framework/Versions/A/Resources/libmetalirconverter.dylib"
    if [[ -f $cx_msc ]] && file -bL "$cx_msc" 2>/dev/null | head -n 1 | grep -q 'arm64'; then
      MSC_LIB="$cx_msc"
      break
    fi
  done
fi
if [[ ! -f $MSC_LIB ]] || ! file -bL "$MSC_LIB" 2>/dev/null | head -n 1 | grep -q 'arm64'; then
  print
  print -P "%F{yellow}Manual step required (Apple sign-in):%f Standalone Apple Metal Shader Converter (arm64)"
  print "  D3DMetal's x86_64 copy of libmetalirconverter.dylib cannot load in an arm64 Wine process."
  pkg_cands=("$HOME"/Downloads/*[Mm]etal*[Ss]hader*[Cc]onverter*.(pkg|dmg)(Nom))
  if (( ${#pkg_cands} )); then
    print "  Found a downloaded package in ~/Downloads: ${pkg_cands[1]}"
    print "  1. Double-click it in Finder to run Apple's installer (installs /usr/local/lib/libmetalirconverter.dylib)"
    print "  2. Run tools/macos/setup-arm64.sh again"
  else
    print "  1. Open https://developer.apple.com/metal/shader-converter/ (sign in with any Apple account)"
    print "  2. Download the macOS Metal Shader Converter installer and double-click it to install"
    print "  3. Run tools/macos/setup-arm64.sh again"
  fi
  exit 1
fi
say "Metal Shader Converter (arm64) ready at $MSC_LIB"

# 6. Build and sign native ARM64 Wine 12 + FEX (using a drop-in signed wine.app loader if
# available, else auto-detecting your Apple Development identity & provisioning profile).
WINE_APP="$WINE_DIR/lib/wine/aarch64-unix/wine.app"
# A build made with another set of Wine patches (build-wine-arm64.sh stamps it) is brought up to date; only what they
# change compiles again. Without a stamp it cannot be told, and the build stays, unless its sound driver is older than
# coreaudio-z-timer-and-level.patch (winmac.sh warns of that one).
WINE_PATCHES=("$ROOT"/tools/macos/patches-wine12/*.patch(N))
WINE_PATCHES_STAMP="$ALIAS/target/wine-arm64-src/.winmac-patches-sha"
wine_patches_current() {
  local driver="$WINE_DIR/lib/wine/aarch64-unix/winecoreaudio.so"
  [[ ! -f $driver ]] || grep -a -q WINMAC_AUDIO_LEVEL "$driver" || return 1
  [[ ! -f $WINE_PATCHES_STAMP ]] || (( ! ${#WINE_PATCHES} )) ||
    [[ $(<"$WINE_PATCHES_STAMP") == "$(cat "${WINE_PATCHES[@]}" | shasum -a 256 | awk '{print $1}')" ]]
}
if [[ ${WINMAC_REBUILD_WINE:-0} != 1 && -x $WINE_DIR/bin/wine && -x $WINE_APP/Contents/MacOS/wine ]] &&
   codesign --verify --deep "$WINE_APP" > /dev/null 2>&1 &&
   WINEDEBUG=-all "$WINE_APP/Contents/MacOS/wine" --version > /dev/null 2>&1 && wine_patches_current; then
  say "native ARM64 Wine 12 already built and signed at $WINE_DIR"
else
  # 6a. Check for a drop-in pre-signed/notarized wine.app loader (no Apple Developer account needed).
  signed_loader="${WINE_SIGNED_LOADER:-}"
  if [[ -z $signed_loader ]]; then
    if [[ -d "$HOME/.config/winmac-macos/wine.app" ]]; then
      signed_loader="$HOME/.config/winmac-macos/wine.app"
    else
      loader_zips=("$HOME"/Downloads/wine-arm64-loader*.zip(Nom))
      if (( ${#loader_zips} )); then
        signed_loader="${loader_zips[1]}"
      else
        for cx_app in "/Applications/CrossOver Preview.app" "$HOME/Applications/CrossOver Preview.app"; do
          cx_loader="$cx_app/Contents/SharedSupport/CrossOver/lib/wine/aarch64-unix/wine.app"
          if [[ -d $cx_loader ]]; then
            signed_loader="$cx_loader"
            break
          fi
        done
      fi
    fi
  fi

  # No loader of the user's own: fetch the signed one (tools/macos/fetch-arm64-loader.sh), so that nobody
  # has to sign anything. WINMAC_ARM64_LOADER_FETCH=0, or a profile given
  # in WINE_PROVISIONING_PROFILE, skips this and goes on to self-signing.
  if [[ -z $signed_loader && -z ${WINE_PROVISIONING_PROFILE:-} && ${WINMAC_ARM64_LOADER_FETCH:-1} != 0 ]]; then
    say "fetching a signed ARM64 Wine loader"
    if fetched="$(bash "$ROOT/tools/macos/fetch-arm64-loader.sh")"; then
      signed_loader="${fetched##*$'\n'}"
    else
      print -r -- "    could not fetch the signed loader; trying a signature of your own" >&2
    fi
  fi

  if [[ -n $signed_loader ]]; then
    if "$ROOT/tools/macos/build-wine-arm64.sh" --check-loader "$signed_loader"; then
      say "using pre-signed wine.app loader: $signed_loader"
      say "building native ARM64 Wine 12 + FEX (about 20 minutes the first time)"
      WINE_SIGNED_LOADER="$signed_loader" \
      LLVM_MINGW="$LLVM_MINGW" \
        "$ROOT/tools/macos/build-wine-arm64.sh"
    else
      die "pre-signed loader check failed for $signed_loader (fix it or unset WINE_SIGNED_LOADER to self-sign)"
    fi
  else
    UDID="$(system_profiler SPHardwareDataType 2>/dev/null | awk '/Provisioning UDID/{print $3; exit}')"

    # 6b. Jointly match a valid code-signing identity (Apple Development or Developer ID
    # Application) with a non-expired cross-architecture-support provisioning profile whose
    # DeveloperCertificates actually contain that identity's certificate SHA-1.
    match_profile() {
    python3 - "$UDID" "${WINE_SIGNING_IDENTITY:-}" "${WINE_PROVISIONING_PROFILE:-}" <<'PY'
import datetime, glob, hashlib, os, plistlib, re, subprocess, sys

udid, explicit_id, explicit_prof = (a.strip() for a in sys.argv[1:4])

try:
    id_out = subprocess.check_output(
        ["security", "find-identity", "-v", "-p", "codesigning"],
        stderr=subprocess.DEVNULL,
        text=True,
    )
except Exception:
    id_out = ""

identities = []
for line in id_out.splitlines():
    m = re.match(r'^\s*\d+\)\s+([0-9A-Fa-f]{40})\s+"([^"]+)"', line)
    if not m:
        continue
    sha1, name = m.group(1).upper(), m.group(2)
    if not (name.startswith("Apple Development:") or name.startswith("Developer ID Application:")):
        continue
    if explicit_id and explicit_id not in (name, sha1) and explicit_id.upper() != sha1:
        continue
    identities.append((sha1, name))

if not identities:
    print("NO_IDENTITIES")
    sys.exit(0)

cands = []
if explicit_prof:
    cands.append(explicit_prof)
else:
    for pat in (
        os.path.expanduser("~/.config/winmac-macos/*.provisionprofile"),
        os.path.expanduser("~/Downloads/*.provisionprofile"),
        os.path.expanduser("~/Library/MobileDevice/Provisioning Profiles/*.provisionprofile"),
        os.path.expanduser("~/Library/Developer/Xcode/UserData/Provisioning Profiles/*.provisionprofile"),
    ):
        cands.extend(sorted(glob.glob(pat), key=os.path.getmtime, reverse=True))

now = datetime.datetime.now(datetime.timezone.utc)
wrong_udid = []
cert_mismatch = []
for path in cands:
    if not os.path.isfile(path):
        continue
    try:
        raw = subprocess.check_output(["security", "cms", "-D", "-i", path], stderr=subprocess.DEVNULL)
        pl = plistlib.loads(raw)
    except Exception:
        continue
    ent = pl.get("Entitlements", {})
    if not ent.get("com.apple.developer.cross-architecture-support"):
        continue
    exp = pl.get("ExpirationDate")
    if exp is not None:
        if exp.tzinfo is None:
            exp = exp.replace(tzinfo=datetime.timezone.utc)
        if exp < now:
            continue
    app_id = ent.get("com.apple.application-identifier", "")
    bundle_id = app_id.split(".", 1)[1] if "." in app_id else app_id
    if not bundle_id or "*" in bundle_id:
        continue
    devices = pl.get("ProvisionedDevices", [])
    if udid and devices and udid not in devices:
        wrong_udid.append(path)
        continue
    profile_sha1s = {hashlib.sha1(c).hexdigest().upper() for c in pl.get("DeveloperCertificates", [])}
    matched = next((name for sha1, name in identities if sha1 in profile_sha1s), None)
    if matched is None:
        cert_mismatch.append(path)
        continue
    print(f"OK\t{path}\t{bundle_id}\t{matched}")
    sys.exit(0)

if cert_mismatch:
    print(f"CERT_MISMATCH\t{cert_mismatch[0]}")
elif wrong_udid:
    print(f"WRONG_UDID\t{wrong_udid[0]}")
else:
    print("MISSING")
PY
    }
    match_info="$(match_profile)"

    # 6c. No usable profile: let Xcode make one with the paid team signed in to it
    # (tools/macos/provision-arm64-loader.sh; App ID com.winmac.wine.<team id>), then
    # look again. Only with WINMAC_AUTO_PROVISION=1 (it registers an App ID and this Mac on the team); a profile given explicitly is never replaced.
    if [[ $match_info != OK$'\t'* && -z ${WINE_PROVISIONING_PROFILE:-} && ${WINMAC_AUTO_PROVISION:-0} == 1 ]] &&
       "$ROOT/tools/macos/provision-arm64-loader.sh"; then
      match_info="$(match_profile)"
    fi

    case "$match_info" in
      OK$'\t'*)
        rest="${match_info#OK	}"
        WINE_PROVISIONING_PROFILE="${rest%%	*}"
        rest="${rest#*	}"
        detected_bundle="${rest%%	*}"
        WINE_SIGNING_IDENTITY="${rest#*	}"
        WINE_BUNDLE_ID="${WINE_BUNDLE_ID:-$detected_bundle}"
        say "using signing identity: $WINE_SIGNING_IDENTITY"
        say "using provisioning profile: ${WINE_PROVISIONING_PROFILE:t} (bundle ID: $WINE_BUNDLE_ID)"
        ;;
      *)
        print
        print -P "%F{yellow}Manual step required:%f Signed ARM64 wine.app loader or macOS Provisioning Profile"
        case "$match_info" in
          NO_IDENTITIES)
            if [[ -n ${WINE_SIGNING_IDENTITY:-} ]]; then
              print "  Signing identity not found in Keychain: $WINE_SIGNING_IDENTITY"
            else
              print "  No Apple Development or Developer ID Application signing certificate found in Keychain."
            fi
            ;;
          CERT_MISMATCH$'\t'*)
            print "  Found ${match_info#CERT_MISMATCH	}, but its embedded certificate does NOT match your Keychain signing identity."
            print "  (Make sure the provisioning profile was created with your Apple Development or Developer ID Application cert.)"
            ;;
          WRONG_UDID$'\t'*)
            print "  Found ${match_info#WRONG_UDID	}, but it does NOT include this Mac's Provisioning UDID."
            print "  (Make sure you register the Provisioning UDID below, not the Hardware UUID.)"
            ;;
        esac
        print
        print -P "  %F{cyan}Option 1 (no Apple Developer account needed):%f Drop-in pre-signed/notarized wine.app"
        print "    Place a notarized ARM64 wine.app at ~/.config/winmac-macos/wine.app (or wine-arm64-loader.zip in ~/Downloads),"
        print "    or re-run with:  WINE_SIGNED_LOADER=/path/to/wine.app tools/macos/setup-arm64.sh"
        print
        print -P "  %F{cyan}Option 2 (self-sign with your own Apple Developer account):%f"
        print "    Easiest: sign in to Xcode -> Settings -> Accounts with a paid Apple Developer team, make an"
        print "    Apple Development certificate there and run tools/macos/setup-arm64.sh again: setup has Xcode"
        print "    register this Mac, the App ID and the profile by itself. Or by hand on the website:"
        print "    1. In Xcode -> Settings -> Accounts -> Manage Certificates, ensure an 'Apple Development' cert is installed"
        print "    2. Open https://developer.apple.com/account/resources/devices/list -> '+' -> register this Mac:"
        print "         Provisioning UDID: ${UDID:-<run: system_profiler SPHardwareDataType | grep 'Provisioning UDID'>}"
        print "    3. Open Identifiers -> '+' -> App IDs -> App -> enter an Explicit Bundle ID (e.g. com.yourname.winmac.wine)"
        print "       and tick 'Cross-Architecture Support' under Additional Capabilities -> Continue -> Register"
        print "    4. Open Profiles -> '+' -> macOS App Development -> pick that App ID, your Apple Development cert, and this Mac"
        print "    5. Download the .provisionprofile into ~/Downloads (or ~/.config/winmac-macos/) and run tools/macos/setup-arm64.sh again"
        exit 1
        ;;
    esac

    say "building native ARM64 Wine 12 + FEX (about 20 minutes the first time)"
    WINE_SIGNING_IDENTITY="$WINE_SIGNING_IDENTITY" \
    WINE_BUNDLE_ID="$WINE_BUNDLE_ID" \
    WINE_PROVISIONING_PROFILE="$WINE_PROVISIONING_PROFILE" \
    LLVM_MINGW="$LLVM_MINGW" \
      "$ROOT/tools/macos/build-wine-arm64.sh"
  fi
fi

# 7. Optional: auto-stage Apple CrossArchitecture.framework from GPTK 4.0 beta 4+ .dmg in ~/Downloads.
has_crossarch=0
if [[ -f $WINE_DIR/lib/wine/aarch64-windows/libcrossarchitecture.dll &&
      -f $WINE_DIR/lib/wine/aarch64-unix/libcrossarchitecture.so &&
      -d $WINE_DIR/lib/external/CrossArchitecture.framework ]]; then
  has_crossarch=1
  say "Apple CrossArchitecture.framework already staged"
else
  downloads=("$HOME"/Downloads/Game_Porting_Toolkit*.dmg(Nom))
  dmg="${GPTK_DMG:-${downloads[1]:-}}"
  if [[ -n $dmg && -f $dmg ]]; then
    say "checking ${dmg:t} for Apple CrossArchitecture.framework (GPTK 4.0 beta 4+)"
    outer="$(mktemp -d)"; inner="$(mktemp -d)"
    unmount_gptk() {
      hdiutil detach -quiet "$inner" 2> /dev/null || true
      hdiutil detach -quiet "$outer" 2> /dev/null || true
      rmdir "$inner" "$outer" 2> /dev/null || true
    }
    trap unmount_gptk EXIT
    if hdiutil attach -quiet -nobrowse -readonly -mountpoint "$outer" "$dmg"; then
      eval_dmg=("$outer"/Evaluation*.dmg(N))
      if (( ${#eval_dmg} )) && hdiutil attach -quiet -nobrowse -readonly -mountpoint "$inner" "$eval_dmg[1]"; then
        ca_fw="$(find "$inner/redist/lib" -maxdepth 3 -name 'CrossArchitecture.framework' -type d 2>/dev/null | head -1 || true)"
        ca_so="$(find "$inner/redist/lib" -maxdepth 4 -name 'libcrossarchitecture.so' -type f 2>/dev/null | head -1 || true)"
        ca_dll="$(find "$inner/redist/lib" -maxdepth 4 -name 'libcrossarchitecture.dll' -type f 2>/dev/null | head -1 || true)"
        if [[ -n $ca_fw && -n $ca_so && -n $ca_dll ]]; then
          say "staging Apple CrossArchitecture.framework into $WINE_DIR"
          mkdir -p "$WINE_DIR/lib/external" "$WINE_DIR/lib/wine/aarch64-unix" "$WINE_DIR/lib/wine/aarch64-windows"
          ditto "$ca_fw" "$WINE_DIR/lib/external/CrossArchitecture.framework"
          ditto "$ca_so" "$WINE_DIR/lib/wine/aarch64-unix/libcrossarchitecture.so"
          ditto "$ca_dll" "$WINE_DIR/lib/wine/aarch64-windows/libcrossarchitecture.dll"
          has_crossarch=1
        else
          warn "${dmg:t} does not include CrossArchitecture.framework (GPTK 4.0 beta 4+ required); continuing with FEX"
        fi
      fi
    else
      warn "could not mount ${dmg:t}; continuing with FEX (re-run from Terminal if needed)"
    fi
    unmount_gptk
    trap - EXIT
  fi
  if (( ! has_crossarch )); then
    for cx_app in "/Applications/CrossOver Preview.app" "$HOME/Applications/CrossOver Preview.app"; do
      cx_lib="$cx_app/Contents/SharedSupport/CrossOver/lib"
      [[ -d $cx_lib ]] || continue
      ca_fw="$(find "$cx_lib" -maxdepth 4 -name 'CrossArchitecture.framework' -type d 2>/dev/null | head -1 || true)"
      ca_so="$(find "$cx_lib" -maxdepth 4 -name 'libcrossarchitecture.so' -type f 2>/dev/null | head -1 || true)"
      ca_dll="$(find "$cx_lib" -maxdepth 4 -name 'libcrossarchitecture.dll' -type f 2>/dev/null | head -1 || true)"
      if [[ -n $ca_fw && -n $ca_so && -n $ca_dll ]]; then
        say "staging Apple CrossArchitecture.framework from ${cx_app:t} into $WINE_DIR"
        mkdir -p "$WINE_DIR/lib/external" "$WINE_DIR/lib/wine/aarch64-unix" "$WINE_DIR/lib/wine/aarch64-windows"
        ditto "$ca_fw" "$WINE_DIR/lib/external/CrossArchitecture.framework"
        ditto "$ca_so" "$WINE_DIR/lib/wine/aarch64-unix/libcrossarchitecture.so"
        ditto "$ca_dll" "$WINE_DIR/lib/wine/aarch64-windows/libcrossarchitecture.dll"
        has_crossarch=1
        break
      fi
    done
  fi
fi

# 8. Initialize ARM64 Wine prefix (CrossArch if staged, else FEX) + enable SDL controller input.
configure_prefix() {
  local pfx="$1" emulator="$2"
  WINEDEBUG=-all "$WINE_APP/Contents/MacOS/wine" --version > /dev/null 2>&1 \
    || die "native ARM64 wine.app failed to start (macOS AMFI rejects mismatched signing cert/provisioning profile; re-run with WINMAC_REBUILD_WINE=1)"
  mkdir -p "$pfx"
  local wine_env=(
    WINEPREFIX="$pfx"
    WINEDEBUG=-all
    WINEMSYNC=1
    LMISXH_AKMOCL_EFLAGS=0
    WINEDLLOVERRIDES="mscoree,mshtml=;winedbg.exe=d"
  )
  if [[ -n $emulator ]]; then
    env "${wine_env[@]}" \
      "$WINE_DIR/bin/wine" reg add 'HKLM\Software\Microsoft\Wow64\amd64' /ve /t REG_SZ /d "$emulator" /f > /dev/null 2>&1 \
      || die "failed to configure ARM64EC emulator ($emulator) in $pfx"
  fi
  env "${wine_env[@]}" \
    "$WINE_DIR/bin/wine" reg add 'HKLM\System\CurrentControlSet\Services\winebus' /v DisableHidraw /t REG_DWORD /d 1 /f > /dev/null 2>&1 || true
}

if (( has_crossarch )); then
  say "configuring CrossArchitecture Wine prefix (target/wineprefix-arm64-play-crossarch)"
  configure_prefix "$ROOT/target/wineprefix-arm64-play-crossarch" "libcrossarchitecture.dll"
  seed_cache_from_rosetta "$ROOT/target/wineprefix-arm64-play-crossarch"
else
  say "configuring FEX Wine prefix (target/wineprefix-arm64-play)"
  configure_prefix "$ROOT/target/wineprefix-arm64-play" "xtajit64.dll"
  seed_cache_from_rosetta "$ROOT/target/wineprefix-arm64-play"
  warn "FEX is ready now. To upgrade to Apple CrossArchitecture.framework later, download Game Porting Toolkit 4.0 beta 4+ from https://developer.apple.com/download/all/?q=game%20porting%20toolkit into ~/Downloads and re-run tools/macos/setup-arm64.sh."
fi

# 9. Build native ARM64 Metal bridge and verify arm64ec winmac.exe starts under ARM64 Wine.
bridge_dll="$ROOT/target/metal-arm64/aarch64-windows/winmac_metal.dll"
bridge_so="$ROOT/target/metal-arm64/aarch64-unix/winmac_metal.so"
bridge_dylib="$ROOT/target/metal-arm64/arm64-unix/winmac_metal.dylib" # the native shader preparation's
if [[ ! -f $bridge_dll || ! -f $bridge_so || ! -f $bridge_dylib || tools/macos/metal-bridge.sh -nt $bridge_dylib || tools/macos/metal-bridge.sh -nt $bridge_so || tools/metal/bridge/arm64-wine.h -nt $bridge_so ]]; then
  say "building the native ARM64 Metal bridge"
  WINMAC_BRIDGE_ARCH=arm64 sh tools/macos/metal-bridge.sh "$ROOT/target/metal-arm64" "$LLVM_MINGW/bin/arm64ec-w64-mingw32-clang" \
    || die "the ARM64 Metal bridge failed to build"
else
  say "native ARM64 Metal bridge already up to date"
fi
fsr_noted="$(cat "$ROOT/target/metal-fsr4/fsr4-root" 2>/dev/null || true)"
fsr_root="${WINMAC_FSR4_ROOT:-${fsr_noted:-$HOME/Library/Application Support/fsr4-native-macos}}"
fsr_arm64_dll="$ROOT/target/metal-arm64-fsr4/aarch64-windows/winmac_metal.dll"
fsr_arm64_dylib="$ROOT/target/metal-arm64-fsr4/arm64-unix/winmac_metal.dylib"
if [[ -d $fsr_root/src && -d $fsr_root/build/fsr412_native_1080 ]] &&
   [[ ! -f $fsr_arm64_dll || ! -f $fsr_arm64_dylib || tools/macos/metal-bridge.sh -nt $fsr_arm64_dylib || tools/macos/metal-bridge.sh -nt $fsr_arm64_dll || tools/macos/fsr4/build.sh -nt $fsr_arm64_dll ]]; then
  say "building the native ARM64 FSR 4 Metal bridge"
  WINMAC_BRIDGE_ARCH=arm64 WINMAC_FSR4_ROOT="$fsr_root" WINMAC_BUILD_FSR4=1 \
    sh tools/macos/metal-bridge.sh "$ROOT/target/metal-arm64-fsr4" "$LLVM_MINGW/bin/arm64ec-w64-mingw32-clang" \
    && printf '%s\n' "$fsr_root" > "$ROOT/target/metal-arm64-fsr4/fsr4-root" \
    || warn "the ARM64 FSR 4 bridge failed to build; MetalFX temporal upscales until sh tools/macos/fsr4/install.sh succeeds"
fi

say "building and smoke-testing WinMac (arm64ec-pc-windows-msvc)"
[[ -f winmac.toml ]] || cp winmac.example.toml winmac.toml
version_out=$(WINMAC_WINE_ARM64=1 WINMAC_GPU=metal WINMAC_MSC_LIB="$MSC_LIB" WINMAC_LLVM_MINGW="$LLVM_MINGW" tools/macos/winmac.sh --version) || {
  [[ -n "$version_out" ]] && print -r -- "$version_out" >&2
  die "WinMac failed to build or start under native ARM64 Wine. Run: WINMAC_WINE_ARM64=1 WINMAC_GPU=metal tools/macos/winmac.sh --version"
}

print
print -P "%F{green}ARM64 setup finished.%f ($version_out)"
if (( has_crossarch )); then
  print "Translator: Apple CrossArchitecture.framework (set WINMAC_ARM64_TRANSLATOR=fex to use FEX instead)."
else
  print "Translator: FEX-darwin (drop GPTK 4.0 beta 4+ .dmg in ~/Downloads and re-run setup-arm64.sh for CrossArchitecture)."
fi
print "Start the title on Native ARM64 Wine + Native Metal with:"
print "  WINMAC_WINE_ARM64=1 tools/macos/repro-native.sh \"/path/to/<the game's executable>.exe\""
if (( seeded_rosetta_cache )); then
  print "Tip: run 'WINMAC_WINE_ARM64=1 tools/macos/winmac.sh prebuild' (or System -> Prepare recent pipelines in WinMac.app) to pre-compile ARM64 Metal pipeline archives from the seeded Rosetta list."
elif [[ -d $ROOT/target/wineprefix-play ]]; then
  print "Tip: to share caches live between Rosetta and ARM64, set WINMAC_CACHE_DIR to a folder outside this checkout and point both at the same universal WINMAC_MSC_LIB (see docs/macos-arm64.md)."
fi

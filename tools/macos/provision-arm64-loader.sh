#!/bin/zsh
# Makes this Mac's provisioning profile for the native ARM64 wine.app loader
# with the Apple account signed in to Xcode, so no one has to visit the
# Apple Developer website:
#   tools/macos/provision-arm64-loader.sh
# It picks a paid team that is signed in to Xcode (Xcode -> Settings ->
# Accounts) and has an Apple Development certificate in the Keychain, makes a
# throwaway Xcode project in a temporary folder and lets xcodebuild register
# this Mac, the App ID with Cross-Architecture Support and the profile
# (-allowProvisioningUpdates -allowProvisioningDeviceRegistration). The
# profile is copied to ~/.config/winmac-macos/, where setup-arm64.sh looks
# first.
#
# The App ID is com.winmac.wine.<team id>: a team ID is unique to its team, so
# no two users ask for the same App ID, and the same account always gets the
# same one, so a second run reuses what the first registered.
#   WINE_TEAM_ID    the team to use when several qualify
#   WINE_BUNDLE_ID  an App ID of your own choosing
# Exit 0 when a profile was made, 1 when it could not be (the caller then
# shows the manual steps).
set -euo pipefail

say() { print -P "%F{cyan}==>%f $*"; }
fail() { print -P "  %F{yellow}automatic provisioning:%f $*" >&2; exit 1; }

command -v xcodebuild > /dev/null && xcodebuild -version > /dev/null 2>&1 \
  || fail "needs Xcode (not only the command line tools)"

# 1. Paid teams of the accounts signed in to Xcode. Free (Personal) teams
# cannot be given the cross-architecture-support entitlement.
paid=($(defaults export com.apple.dt.Xcode - 2> /dev/null | python3 -c '
import plistlib, sys
try:
    prefs = plistlib.loads(sys.stdin.buffer.read())
except Exception:
    sys.exit(0)
for account in prefs.get("IDEProvisioningTeamByIdentifier", {}).values():
    for team in account:
        if not team.get("isFreeProvisioningTeam") and team.get("teamID"):
            print(team["teamID"])' | awk '!seen[$0]++'))
(( ${#paid} )) || fail "no paid Apple Developer team is signed in to Xcode (Xcode -> Settings -> Accounts)"

# 2. Teams with an Apple Development certificate whose private key is in the
# Keychain. The certificate's OU is its team ID.
with_cert=($(python3 - <<'PY'
import re, subprocess
idents = subprocess.run(["security", "find-identity", "-v", "-p", "codesigning"],
                        capture_output=True, text=True).stdout
valid = {m.group(1).upper() for m in re.finditer(r"\b([0-9A-Fa-f]{40})\b", idents)}
out = subprocess.run(["security", "find-certificate", "-a", "-Z", "-c", "Apple Development", "-p"],
                     capture_output=True, text=True).stdout
for sha1, pem in re.findall(r"SHA-1 hash:\s*([0-9A-Fa-f]{40})\n(-----BEGIN CERTIFICATE-----.*?-----END CERTIFICATE-----)", out, re.S):
    if sha1.upper() not in valid:
        continue
    subject = subprocess.run(["openssl", "x509", "-noout", "-subject", "-nameopt", "RFC2253"],
                             input=pem, capture_output=True, text=True).stdout
    m = re.search(r"(?:^|[,=\s])OU=([A-Z0-9]{10})\b", subject)
    if m:
        print(m.group(1))
PY
))

if [[ -n ${WINE_TEAM_ID:-} ]]; then
  team=$WINE_TEAM_ID
  (( ${paid[(Ie)$team]} )) || fail "team $team is not a paid team signed in to Xcode"
else
  team=
  for t in $paid; do
    if (( ${with_cert[(Ie)$t]} )); then team=$t; break; fi
  done
  [[ -n $team ]] || fail "no Apple Development certificate for a paid team (${(j:, :)paid}); make one in Xcode -> Settings -> Accounts -> Manage Certificates"
fi
bundle=${WINE_BUNDLE_ID:-com.winmac.wine.${(L)team}}
say "registering App ID $bundle and this Mac with team $team"

# 3. A throwaway project: one empty app target, signed automatically, that asks
# for the entitlement.
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
proj="$work/WineLoader.xcodeproj"
mkdir -p "$proj"
print 'int main(void) { return 0; }' > "$work/main.c"
cat > "$work/WineLoader.entitlements" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>com.apple.developer.cross-architecture-support</key>
	<true/>
</dict>
</plist>
PLIST
cat > "$proj/project.pbxproj" <<'PBX'
// !$*UTF8*$!
{
	archiveVersion = 1;
	classes = {};
	objectVersion = 56;
	objects = {
		A10000000000000000000001 = {isa = PBXBuildFile; fileRef = A10000000000000000000002; };
		A10000000000000000000002 = {isa = PBXFileReference; lastKnownFileType = sourcecode.c.c; path = main.c; sourceTree = "<group>"; };
		A10000000000000000000003 = {isa = PBXFileReference; explicitFileType = wrapper.application; includeInIndex = 0; path = WineLoader.app; sourceTree = BUILT_PRODUCTS_DIR; };
		A10000000000000000000004 = {isa = PBXGroup; children = (A10000000000000000000002, A10000000000000000000005, ); sourceTree = "<group>"; };
		A10000000000000000000005 = {isa = PBXGroup; children = (A10000000000000000000003, ); name = Products; sourceTree = "<group>"; };
		A10000000000000000000006 = {isa = PBXSourcesBuildPhase; buildActionMask = 2147483647; files = (A10000000000000000000001, ); runOnlyForDeploymentPostprocessing = 0; };
		A10000000000000000000007 = {isa = PBXNativeTarget; buildConfigurationList = A10000000000000000000009; buildPhases = (A10000000000000000000006, ); buildRules = (); dependencies = (); name = WineLoader; productName = WineLoader; productReference = A10000000000000000000003; productType = "com.apple.product-type.application"; };
		A10000000000000000000008 = {isa = PBXProject; attributes = {TargetAttributes = {A10000000000000000000007 = {ProvisioningStyle = Automatic; }; }; }; buildConfigurationList = A1000000000000000000000A; compatibilityVersion = "Xcode 14.0"; mainGroup = A10000000000000000000004; productRefGroup = A10000000000000000000005; projectDirPath = ""; projectRoot = ""; targets = (A10000000000000000000007, ); };
		A10000000000000000000009 = {isa = XCConfigurationList; buildConfigurations = (A1000000000000000000000B, ); defaultConfigurationName = Debug; };
		A1000000000000000000000A = {isa = XCConfigurationList; buildConfigurations = (A1000000000000000000000C, ); defaultConfigurationName = Debug; };
		A1000000000000000000000B = {isa = XCBuildConfiguration; buildSettings = {CODE_SIGN_ENTITLEMENTS = WineLoader.entitlements; CODE_SIGN_IDENTITY = "Apple Development"; CODE_SIGN_STYLE = Automatic; GENERATE_INFOPLIST_FILE = YES; PRODUCT_NAME = WineLoader; }; name = Debug; };
		A1000000000000000000000C = {isa = XCBuildConfiguration; buildSettings = {MACOSX_DEPLOYMENT_TARGET = 15.0; SDKROOT = macosx; }; name = Debug; };
	};
	rootObject = A10000000000000000000008;
}
PBX

# 4. xcodebuild registers what is missing and downloads the profile.
log="$work/xcodebuild.log"
if ! xcodebuild -project "$proj" -target WineLoader -configuration Debug \
    -allowProvisioningUpdates -allowProvisioningDeviceRegistration \
    DEVELOPMENT_TEAM="$team" PRODUCT_BUNDLE_IDENTIFIER="$bundle" \
    SYMROOT="$work/build" OBJROOT="$work/obj" build > "$log" 2>&1; then
  grep -E "error:|warning: .*(provision|sign)" "$log" | sed 's/^/    /' | head -10 >&2 || true
  fail "xcodebuild could not provision $bundle for team $team"
fi

# 5. Keep the profile Xcode embedded where setup-arm64.sh looks first.
embedded="$work/build/Debug/WineLoader.app/Contents/embedded.provisionprofile"
[[ -f $embedded ]] || fail "xcodebuild signed the project but embedded no provisioning profile"
security cms -D -i "$embedded" 2> /dev/null | grep -q "com.apple.developer.cross-architecture-support" \
  || fail "the profile Apple made for $bundle lacks Cross-Architecture Support"
dest="$HOME/.config/winmac-macos/$bundle.provisionprofile"
mkdir -p "${dest:h}"
cp "$embedded" "$dest"
say "provisioning profile saved: $dest"

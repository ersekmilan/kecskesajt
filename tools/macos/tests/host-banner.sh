#!/bin/sh
# Verify the early host/version banner in release-zip, git-checkout, and failing-launch fixtures.
set -eu
root="$(cd "$(dirname "$0")/../../.." && pwd)"
fixture="$(mktemp -d "${TMPDIR:-/tmp}/winmac-host-banner.XXXXXX")"
trap 'rm -rf "$fixture"' EXIT

# 1. Release-style fixture (Cargo.toml only, no .git) under a minimal PATH.
rel="$fixture/release"
mkdir -p "$rel/tools/macos"
cp "$root/tools/macos/host-banner.sh" "$rel/tools/macos/"
cat >"$rel/Cargo.toml" <<'EOF'
[workspace.package]
version = "1.2.3"
EOF
line=$(env -i PATH=/usr/bin:/bin:/usr/sbin:/sbin sh "$rel/tools/macos/host-banner.sh" "$rel")
case "$line" in
    "winmac: v1.2.3 | macOS "*" | "*" GB") ;;
    *) echo "Unexpected release banner: $line" >&2; exit 1 ;;
esac

# 2. Git-checkout fixture (Cargo.toml + commit): includes short SHA after version.
repo="$fixture/git"
mkdir -p "$repo/tools/macos"
cp "$root/tools/macos/host-banner.sh" "$repo/tools/macos/"
cp "$rel/Cargo.toml" "$repo/Cargo.toml"
git -C "$repo" init -q
git -C "$repo" -c user.name=test -c user.email=test@example.com add Cargo.toml
git -C "$repo" -c user.name=test -c user.email=test@example.com commit -q -m "init"
sha=$(git -C "$repo" rev-parse --short HEAD)
git_line=$(env -i PATH=/usr/bin:/bin:/usr/sbin:/sbin sh "$repo/tools/macos/host-banner.sh" "$repo")
case "$git_line" in
    "winmac: v1.2.3 ($sha) | macOS "*" | "*" GB") ;;
    *) echo "Unexpected git banner: $git_line" >&2; exit 1 ;;
esac

# 3. Real repo root matches Cargo.toml version and reports macOS and GB.
real_ver=$(awk -F'"' '/^version = "/ {print $2; exit}' "$root/Cargo.toml")
real_line=$(env -i PATH=/usr/bin:/bin:/usr/sbin:/sbin sh "$root/tools/macos/host-banner.sh" "$root")
case "$real_line" in
    "winmac: v$real_ver"*" | macOS "*" | "*" GB") ;;
    *) echo "Unexpected real repo banner: $real_line" >&2; exit 1 ;;
esac

# 4. Failing play-main-mac.sh launch (mimicking an early Wine failure): banner is line 1 on stderr,
#    before selected lighting and before the Wine error, and stdout stays empty.
cp "$root/tools/macos/play-main-mac.sh" "$rel/tools/macos/"
cat >"$rel/tools/macos/winmac.sh" <<'STUB'
#!/bin/sh
echo "wine: could not load ntdll.so" >&2
exit 1
STUB
chmod +x "$rel/tools/macos/winmac.sh"
if env -i PATH=/usr/bin:/bin:/usr/sbin:/sbin WINMAC_GPU=metal RAYS=0 sh "$rel/tools/macos/play-main-mac.sh" test.exe >"$fixture/out" 2>"$fixture/err"; then
    echo "Expected failing stub winmac.sh to exit non-zero" >&2
    exit 1
fi
test ! -s "$fixture/out" || { echo "Expected empty stdout, got:"; cat "$fixture/out"; exit 1; }
first=$(sed -n '1p' "$fixture/err")
case "$first" in
    "winmac: v1.2.3 | macOS "*" | "*" GB") ;;
    *) echo "Expected banner as stderr line 1, got: $first" >&2; cat "$fixture/err" >&2; exit 1 ;;
esac
light_line=$(grep -n '^play-main-mac\.sh: selected lighting:' "$fixture/err" | head -n 1 | cut -d: -f1)
wine_line=$(grep -n '^wine: could not load ntdll\.so$' "$fixture/err" | head -n 1 | cut -d: -f1)
test -n "$light_line" && test -n "$wine_line" || { cat "$fixture/err" >&2; exit 1; }
test "$light_line" -gt 1 && test "$wine_line" -gt "$light_line" || { cat "$fixture/err" >&2; exit 1; }

echo "Host banner checks passed ($real_line)"

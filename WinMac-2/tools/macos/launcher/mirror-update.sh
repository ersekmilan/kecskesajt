#!/bin/bash
# Called when GitHub did not answer and a mirror has a newer release tag. A mirror has no release ZIP or checksum,
# so the tag must carry an SSH signature by a key in release-signers.txt. The verified sources are packaged like a
# release and handed to update.sh, which also checks that a Git checkout gets the same commit.
# Usage: mirror-update.sh <WinMac folder> <mirror Git URL> <tag> <release-signers.txt file>
set -euo pipefail
export PATH=/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin
# The user's own Git settings must not change how the signature is checked.
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1 GIT_TERMINAL_PROMPT=0
root=$1
url=$2
tag=$3
signers=$4
fail() { echo "$*" >&2; exit 1; }
[[ $tag =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || fail "Invalid release tag."
[[ $url == https://* ]] || fail "The mirror must use HTTPS."
[[ -s $signers ]] || fail "The launcher has no release signing key."
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/winmac-mirror.XXXXXX")
trap 'rm -rf "$work"' EXIT
git init -q --bare "$work/repo.git"
git() { command git -C "$work/repo.git" -c http.lowSpeedLimit=1000 -c http.lowSpeedTime=30 "$@"; }
git fetch -q --no-tags --depth=1 "$url" "+refs/tags/$tag:refs/tags/$tag" ||
    fail "Couldn’t download $tag from the mirror. Try again later."
[[ $(git cat-file -t "refs/tags/$tag") == tag ]] || fail "$tag on the mirror is not signed."
git -c gpg.format=ssh -c gpg.minTrustLevel=fully -c gpg.ssh.allowedSignersFile="$signers" \
    verify-tag "refs/tags/$tag" >/dev/null 2>&1 ||
    fail "$tag on the mirror is not signed by the WinMac release key. Nothing was installed."
# The signed tag object names itself; a tag renamed on the mirror is refused.
[[ $(git cat-file tag "refs/tags/$tag" | sed -n 's/^tag //p') == "$tag" ]] || fail "The mirror's tag name was changed."
commit=$(git rev-parse "refs/tags/$tag^{commit}")
mkdir "$work/build"
git archive --format=tar --prefix=WinMac/ "$commit" | tar -xf - -C "$work/build"
(
    cd "$work/build/WinMac"
    version=$(awk -F'"' '/^version = "/ {print $2; exit}' Cargo.toml)
    [[ $tag == "v$version" ]] || fail "$tag holds version $version."
    bash "./Build Launcher.command" > "$work/launcher.log" 2>&1 ||
        fail "The launcher of $tag could not be built. $(tail -c 300 "$work/launcher.log")"
    rm -rf target
)
ditto -c -k --norsrc --noextattr --noqtn --keepParent "$work/build/WinMac" "$work/update.zip"
rm -rf "$work/build"
bash "$here/update.sh" "$root" "$work/update.zip" "$tag" "$url" "$commit"

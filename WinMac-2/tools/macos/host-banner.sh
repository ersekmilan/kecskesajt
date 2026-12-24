#!/bin/sh
# Prints a one-line WinMac, macOS, and Mac hardware summary for session logs.
# Callers redirect stdout to stderr (>&2) before prewarm or Wine starts so early
# failures still identify the build and host. No paths, usernames, or serials.
set -u

repo="${1:-}"
if [ -z "$repo" ]; then
    repo=$(cd "$(dirname "$0")/../.." 2>/dev/null && pwd || true)
fi

version=
if [ -n "$repo" ] && [ -f "$repo/Cargo.toml" ]; then
    version=$(awk -F'"' '/^version = "/ {print $2; exit}' "$repo/Cargo.toml" 2>/dev/null || true)
fi
ver="${version:+v$version}"
ver="${ver:-unknown}"

sha=
if [ -n "$repo" ] && [ -e "$repo/.git" ] && command -v git >/dev/null 2>&1; then
    sha=$(git -C "$repo" rev-parse --short HEAD 2>/dev/null || true)
fi
if [ -n "$sha" ]; then
    ver="$ver ($sha)"
fi

os_ver=$(sw_vers -productVersion 2>/dev/null || true)
os_build=$(sw_vers -buildVersion 2>/dev/null || true)
os="macOS ${os_ver:-unknown}${os_build:+ ($os_build)}"

chip=$(sysctl -n machdep.cpu.brand_string 2>/dev/null || true)
model=$(sysctl -n hw.model 2>/dev/null || true)
mem=$(sysctl -n hw.memsize 2>/dev/null || true)
mem_gb=
case "$mem" in
    ''|*[!0-9]*) ;;
    *)
        if [ "$mem" -gt 0 ]; then
            mem_gb=$(( (mem + 536870912) / 1073741824 ))
        fi
        ;;
esac

host=
if [ -n "$chip" ] && [ -n "$model" ]; then
    host="$chip ($model)"
elif [ -n "$chip" ]; then
    host="$chip"
elif [ -n "$model" ]; then
    host="$model"
fi
if [ -n "$mem_gb" ]; then
    host="${host:+$host, }${mem_gb} GB"
fi
host="${host:-unknown host}"

printf 'winmac: %s | %s | %s\n' "$ver" "$os" "$host"

#!/bin/bash
# Fetches a signed native ARM64 Wine loader (wine.app, about 4 MB) for tools/macos/setup-arm64.sh, so that
# nobody has to sign one. macOS 27 starts a native ARM64 Wine only from a loader that holds Apple's
# cross-architecture entitlement, which comes with a paid developer signature. This takes the loader from a
# public Developer ID signed and notarized Wine release (see NOTICE): only the loader's six files are read
# out of the release archive by HTTP range requests, not the 1.6 GB around them.
#   tools/macos/fetch-arm64-loader.sh [destination folder]
# The destination (default ~/Library/Caches/winmac-macos-arm64/loader) gets wine.app; its path is printed on
# the last line. Each file is checked against the checksums below, then the bundle against its signature and
# signing team. Nothing in it is run here.
# That loader is linked against the macOS 12 SDK and keeps the first 4 GB reserved; the Wine this checkout
# builds allows for both (patches-wine12/wine-ntdll-macos-arm64-x18-legacy.patch).
# Measured on Apple family 10 only (24 GB M5 Pro, macOS 27.2.1, 19 Dec 2026).
set -eu
URL="${WINMAC_ARM64_LOADER_URL:-https://github.com/metalsharp/MetalSharp-Wine/releases/download/v16.0/MetalSharp-Wine-16.0-arm64.zip}"
INSIDE="MetalSharp-Wine.app/Contents/lib/wine/aarch64-unix/wine.app/"
TEAM="TQK8H7V7RP"
SUMS="c704ccf29a81dce8a3e4cc061868a4e35d3610969d69c1a283abf62b50eaef0c  Contents/_CodeSignature/CodeResources
033cb4f242f1326191ab10522f0e1de3c545b42122b196cc77908d96a5f52dd5  Contents/embedded.provisionprofile
53bbeb823e08344351143e2a35d034ec75b131739fc97c9b0c162f4e4ffe8191  Contents/Info.plist
54c2fb2d1f40400f73ce79fe9da3dd37c59df0ecb1992c07078b377adc7a7a66  Contents/MacOS/wine
73de7669edbb7a26c54e6cec477d9d662976f3d9536437fc694b71095197e385  Contents/Resources/Assets.car
4dd2c490c2208c80fafe1143f62042e96794cbae3296ca44adb378999ad1861f  Contents/Resources/MetalSharp-Wine.icns"

dest="${1:-$HOME/Library/Caches/winmac-macos-arm64/loader}"
app="$dest/wine.app"

verify() {
    [ -x "$1/Contents/MacOS/wine" ] || return 1
    (cd "$1" && printf '%s\n' "$SUMS" | shasum -a 256 -c - > /dev/null 2>&1) || return 1
    [ "$(cd "$1" && find . -type f | wc -l | tr -d ' ')" = 6 ] || return 1
    codesign --verify --deep --strict "$1" > /dev/null 2>&1 || return 1
    codesign -dv "$1" 2>&1 | grep -q "^TeamIdentifier=$TEAM\$"
}

if verify "$app"; then
    echo "$app"
    exit 0
fi

work=$(mktemp -d "${TMPDIR:-/tmp}/winmac-loader.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
echo "fetching the signed ARM64 Wine loader (about 4 MB of a larger archive)" >&2
python3 -I - "$URL" "$INSIDE" "$work/wine.app" <<'PY'
import http.client, io, os, sys, time, urllib.parse, urllib.request, zipfile

# Every network step has a timeout and a few retries: a host that does not answer (one address of a CDN
# that is unreachable from some networks) then costs seconds, not the system's minute-long connect timeout.
# One kept-alive connection serves all range requests; a failed one is dropped and opened again, which
# resolves the host again and so usually lands on another address.
TIMEOUT, TRIES = 10, 6

class Ranged(io.RawIOBase):
    """A remote file read by HTTP range requests."""
    def __init__(self, url):
        for attempt in range(TRIES):
            try:
                head = urllib.request.urlopen(urllib.request.Request(url, method="HEAD"), timeout=TIMEOUT)
                break
            except OSError as error:
                if attempt == TRIES - 1: raise
                print("fetch-arm64-loader: retrying (%s)" % error, file=sys.stderr)
                time.sleep(1)
        self.url, self.size, self.at = head.geturl(), int(head.headers["Content-Length"]), 0
        parts = urllib.parse.urlsplit(self.url)
        self.host, self.path = parts.netloc, parts.path + ("?" + parts.query if parts.query else "")
        self.connection = None
    def seekable(self): return True
    def readable(self): return True
    def tell(self): return self.at
    def seek(self, offset, whence=0):
        self.at = offset if whence == 0 else self.at + offset if whence == 1 else self.size + offset
        return self.at
    def fetch(self, first, last):
        for attempt in range(TRIES):
            try:
                if self.connection is None:
                    self.connection = http.client.HTTPSConnection(self.host, timeout=TIMEOUT)
                self.connection.request("GET", self.path, headers={"Range": "bytes=%d-%d" % (first, last)})
                response = self.connection.getresponse()
                data = response.read()
                if response.status != 206 or len(data) != last - first + 1:
                    raise OSError("HTTP %d, %d of %d bytes" % (response.status, len(data), last - first + 1))
                return data
            except (OSError, http.client.HTTPException) as error:
                if self.connection is not None: self.connection.close()
                self.connection = None
                if attempt == TRIES - 1: raise
                print("fetch-arm64-loader: retrying (%s)" % error, file=sys.stderr)
                time.sleep(1)
    def readinto(self, buffer):
        if self.at >= self.size or not len(buffer): return 0
        last = min(self.size, self.at + len(buffer)) - 1
        data = self.fetch(self.at, last)
        buffer[:len(data)] = data
        self.at += len(data)
        return len(data)

url, inside, out = sys.argv[1:4]
out = os.path.realpath(out)
archive = zipfile.ZipFile(io.BufferedReader(Ranged(url), 4 << 20))
found = 0
for entry in archive.infolist():
    name = entry.filename
    if not name.startswith(inside) or entry.is_dir() or os.path.basename(name).startswith("._"):
        continue
    target = os.path.realpath(os.path.join(out, name[len(inside):]))
    if not target.startswith(out + os.sep) or (entry.external_attr >> 16) & 0o170000 == 0o120000:
        sys.exit("unexpected entry in the archive: " + name)
    os.makedirs(os.path.dirname(target), exist_ok=True)
    with open(target, "wb") as file:
        file.write(archive.read(entry))
    os.chmod(target, 0o755 if (entry.external_attr >> 16) & 0o100 else 0o644)
    found += 1
if not found:
    sys.exit("the archive holds no " + inside)
PY

verify "$work/wine.app" || {
    echo "fetch-arm64-loader: the downloaded loader does not match its checksums or signature" >&2
    exit 1
}
mkdir -p "$dest"
rm -rf "$app"
ditto "$work/wine.app" "$app"
verify "$app" || { echo "fetch-arm64-loader: the installed loader failed its check" >&2; exit 1; }
echo "$app"

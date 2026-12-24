#!/bin/sh
# Selects hardware ray tracing with RAYS=1.
# Usage: tools/macos/play-rays.sh <the title's executable> [more winmac arguments]
# With WINMAC_SHADERS_DIR=<folder>, RAYS_PLUS=1 takes every replacement there, not only the tracing ones (see rays.sh).
# Through repro-native.sh: it chooses the native Metal backend and names the bridge (WINMAC_GPU, WINMAC_METAL_DLL,
# WINEDLLPATH), without which no Metal structure is built, and then calls play-main-mac.sh, which reads rays.sh.
RAYS=1 exec "$(dirname "$0")/repro-native.sh" "$@"

# Asset policy

WinMac is a compatibility layer. It does not contain the title it runs, and
the repository never carries the title's files.

## Never committed

* game files of any kind: packages, archives, textures, models, audio, video,
  shader containers or bytecode taken from the title;
* executables and libraries, the title's or anyone else's (`.exe`, `.dll`,
  PDBs, static libraries, installers);
* memory dumps, crash dumps, GPU captures and replay captures;
* logs, screenshots or traces that carry game data (buffer contents, decoded
  strings, asset names in bulk).

You supply your own legally obtained copy of the title. WinMac reads it from
`game_dir` in `winmac.toml` and writes derived data to `cache_dir`; both live
outside the repository.

## The exception

The repository ships one data file and GPL replacement shader sources.

* `crates/winmac-formats/src/bcpack-tables.bin`: the BCPack texture format's
  constant tables. Nothing decodes without them and they cannot be derived.
  `WINMAC_BCPACK_TABLES=<file>` reads another copy instead.
* `shaders/replace/` holds the replacement shader [format](../shaders/replace/README.md) and one
  include, and no title shader: replacement shaders are a user's own, in a folder of theirs
  (`WINMAC_SHADERS_DIR`).
  Keep compiled output and translations made from your own game files out of the repository.

## Title profiles

The hooks the layer places in the title's code need offsets in its
executable and the bytes found there. WinMac carries them for the supported
build (each patch compares the bytes it replaces before it writes, so another
build is left as it is); a title profile, a TOML file the user writes from
their own copy and keeps outside the repository, takes their place where it
has a section (`WINMAC_TITLE_PROFILE`, `title_profile` in `winmac.toml`, or
`<data_dir>/profiles/`). It names the executable by its BLAKE3, so it is used
only with that build; the format is described in
`crates/winmac-core/src/profile.rs`, the sections in
`crates/winmac-game/src/profile.rs`. WinMac ships no profile, and a profile
is never committed.

## Enforcement

`cargo xtask policy` checks every tracked file and every untracked file that
is not ignored; `cargo xtask policy --staged` checks what is staged, and
`cargo xtask install-hooks` makes every commit run it. A file passes only if
its extension or name is on the allowlist, it is at most 512 KiB, it is text,
it holds no long hex or base64 runs and it starts with none of the signatures
of executables, shader containers, textures, media or archives. The two
exceptions above are listed with their reasons in `xtask/src/policy.rs`;
`shaders/replace/` is exempt as a directory.

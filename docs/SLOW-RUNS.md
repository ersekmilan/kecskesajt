# Slow runs: the wire limit and App Nap

Some runs fall into a slow state partway through and stay slow. Two causes are known, and one macOS setting for each removed it in testing on a MacBook Pro M4 Pro (48 GB): raising `vm.global_user_wire_limit` (0 of 7 runs of a water scene slow, against about 40% before) and turning App Nap off. Neither setting is tested on other Macs, which is why the launcher changes neither system-wide. The measuring rules are in [DEVELOPING.md](../DEVELOPING.md).

**Native Metal backend:** `tools/macos/play-main-mac.sh` sets `WINMAC_METAL_NO_APP_NAP=1`, which turns App Nap off for the title's process alone through a process activity in the Metal bridge, so the system-wide `defaults write -g NSAppSleepDisabled` below is not needed with it. Measured on a Mac mini M5 Pro, 24 GB, in the slow state: 2 of 2 runs with it stayed at 25.7 fps and had no App Nap event; 2 of 2 without it were slow (23.5 and 18.2 fps) with one event each. The wire-limit setting is untested there.

## Optional: the wire limit

Only for Macs with 48 GB or more. Needs `sudo`. Lasts until you restart the Mac.

```sh
sysctl vm.global_user_wire_limit                      # note the current value first
sudo sysctl vm.global_user_wire_limit=68719476736     # 64 GiB, only if the value is lower
```

- Note the current value first. Raise it to 68719476736 (64 GiB) only if it is lower; if it's already 64 GiB or more (Macs with more memory), leave it as it is. Don't set it higher than 64 GiB. On a 64 GB Mac, 64 GiB is all of its memory: untested there, so leave it unless your runs slow down.
- To undo before a restart, set the value you noted.
- It raises the system-wide limit on memory that programs may lock in RAM. It doesn't change how much the title or the GPU uses (`iogpu.wired_limit_mb` stays as it is).
- On Macs with less than 48 GB it is untested, and no value is given. A limit near the Mac's memory lets programs lock almost all of it, and that can hang the Mac.

## Optional: App Nap (system-wide)

Only needed when you run without `WINMAC_METAL_NO_APP_NAP=1` (for example on the D3DMetal path). No `sudo`. It stays until you undo it and takes effect from the title's next launch.

```sh
defaults write -g NSAppSleepDisabled -bool YES     # App Nap off
defaults delete -g NSAppSleepDisabled              # undo
```

- It turns App Nap off for all your apps, not only the title, so apps in the background use a little more power.
- In testing, the first launch after it never entered App Nap and had no low-priority samples (one launch).

## If runs slow down partway

Two signs tell the two causes apart. Run these right after a slow run. Type `/usr/bin/log` in full: in zsh, plain `log` is a different command.

```sh
# Wire limit: above 0 means the GPU driver evicted the title's memory
/usr/bin/log show --last 30m --predicate 'process == "kernel" AND eventMessage CONTAINS "FAILED To Free"' | grep -c "FAILED To Free"
# App Nap: above 0 means macOS throttled the title
/usr/bin/log show --last 30m --predicate 'process == "runningboardd" AND eventMessage CONTAINS "Set AppNap state" AND eventMessage CONTAINS "wine"' | grep -c "cpu:Y"
```

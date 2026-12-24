# Contributing to WinMac

Thank you for wanting to help. WinMac runs an Xbox Series title on an Apple Silicon Mac from a copy the player owns. There is work here for people who know Rust, graphics, Wine, macOS or none of these yet.

## Assets

Nothing from a game, and nothing from Apple's Game Porting Toolkit (D3DMetal, the Metal shader converter), is ever committed: Apple's licence does not allow sharing it, and game files belong to their owners. The only binary-like exceptions are listed in [docs/asset-policy.md](docs/asset-policy.md). `cargo xtask policy` checks the tree; run `cargo xtask install-hooks` once to run it before every commit.

## Getting started

Follow the [README](README.md) to set up your Mac, then check that both test runs pass before you change anything:

```bash
cargo test --workspace
```

```bash
WINEDLLOVERRIDES="d3d12,d3d12core,dxgi=b" tools/macos/test-wine.sh --workspace --no-fail-fast
```

Read [docs/macos.md](docs/macos.md) for how the Mac side works and [docs/architecture.md](docs/architecture.md) for the layer itself.

## Where help is needed

- **Picture correctness on Metal.** Metal and the console GPU disagree in small ways. A test that passes on Windows and fails on the Mac usually points at one; fix it in the translator or the GPU layer and add a test.
- **Speed.** Rosetta, Wine and Metal each cost time. Profiling the frame loop and finding where it goes is valuable.
- **Memory on 16 GB Macs.**
- **Setup and packaging.** A faster or sturdier `setup.sh`, or a Mac app around it.
- **Testing on other Macs.** Results from M1 to M4 machines and other macOS versions: open an issue with your Mac model, macOS version and the output of both test runs.

## Making a change

1. Fork the repository and make a branch.
2. Keep each commit to one fix, with a short subject that says what it changes, such as `gpu: keep the clamp's budget per list`.
3. Put new behaviour behind a `WINMAC_*` switch and say how it was measured.
4. Add or update a test when you change behaviour. GPU behaviour is best tested under Wine, as in the second command above.
5. Run `cargo clippy` and both test runs. Do **not** run `cargo fmt` over whole crates: the tree is not rustfmt-clean and a formatter run buries a change in thousands of unrelated lines. Format only the lines you wrote.
6. Open a pull request that says what changed, why, and how you tested it.

## Reporting a problem

Open an issue with your Mac model, macOS version, Game Porting Toolkit version, and the full output of the command that failed in a code block. Never attach game files, saves, frame recordings or logs that contain game data.

## Licence

GPL-3.0-or-later. By contributing you agree that your work is shared under the same licence.

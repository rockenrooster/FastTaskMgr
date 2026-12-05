# FastTaskMgr

<p align="center">
  <img src="src/FastTaskMgr/Assets/FastTaskMgr.png" alt="FastTaskMgr logo" width="96">
</p>

FastTaskMgr is a fast, lightweight Windows 11 Task Manager alternative written in Rust on plain Win32: one small executable, no runtime to install.

**Status:** early public build. The app is usable, but the parity target is Windows 11 Task Manager and some pages are still partial.

## Features

- Processes page with search, sorting, CPU, memory, and process I/O columns, plus end task, end process tree, and go to details.
- Fast process sampling: one system snapshot call per refresh instead of per-process handle queries, on its own thread.
- Performance page with CPU, memory, disk, network, and GPU tiles and graphs, including the live CPU clock, GPU and SSD temperature, and SSD remaining life. No performance-counter library on the steady path, so data is there from the first second.
- Details page with user, architecture, description, company, command line, priority, and affinity, including set priority, set affinity, and end process tree.
- Users page with per-session process, CPU, and memory rollup plus disconnect and sign off.
- Services page backed by Service Control Manager APIs, with group column and go to details.
- Startup apps page for registry and startup-folder entries and packaged (Store) apps.
- Settings for theme, update speed, always-on-top, admin startup, and end-task confirmation.
- Dark mode throughout (title bar, menus, scroll bars, lists), per-monitor display scaling, tray icon restore when hide-on-minimize is enabled.
- Signed update checks against GitHub Releases.

## Footprint

Measured on a Ryzen 9 5950X (32 threads, about 450 processes), window 1180x760, normal update speed:

| | Previous .NET build | This build |
| --- | --- | --- |
| Launch to first complete frame | about 275 ms | about 70 ms |
| Private memory | about 50 MB | about 7 MB |
| Working set | about 108 MB | about 24 MB |
| CPU, Performance page open | about 11 ms per second | about 5 ms per second |
| Download | 1.3 MB plus the .NET Desktop Runtime | 1.1 MB, nothing else |

On the Processes page most of the remaining cost is the system's own process snapshot (about 7 ms of kernel time per refresh on that machine), which every task manager pays.

## Download

Get the latest build from [GitHub Releases](https://github.com/rockenrooster/FastTaskMgr/releases).

Recommended asset:

- `FastTaskMgr-Setup.exe` - installer, requires admin.

Portable asset:

- `FastTaskMgr.exe` - the whole app in one executable.

FastTaskMgr targets Windows 10 and 11 x64.

## Build From Source

Requirements:

- Windows x64
- [Rust](https://rustup.rs/) (rustup installs the toolchain pinned in `rust/rust-toolchain.toml` on first use)
- Visual Studio Build Tools with the MSVC x64 toolset and a Windows SDK
- Inno Setup 6, only if building the installer locally

Build:

```powershell
cargo build --release --manifest-path rust/Cargo.toml
```

Run:

```powershell
cargo run --release --manifest-path rust/Cargo.toml -p ftm-app
```

Test:

```powershell
cargo test --manifest-path rust/Cargo.toml
```

Run the diagnostic self-check:

```powershell
rust\target\release\FastTaskMgr.exe --self-check
```

Create local release artifacts without incrementing the version:

```powershell
.\build.ps1 -NoIncrement
```

Artifacts are written to `artifacts\`. See [rust/README.md](rust/README.md) for the code layout, development instances, and profiling.

## Release Notes For Maintainers

Release tags use `vX.Y.Z.W`; the version lives in `rust/VERSION`.
Add user-visible changes to the `Unreleased` section of [CHANGELOG.md](CHANGELOG.md) as you go. `release.ps1` promotes those notes to a versioned section, and the release workflow publishes them as the GitHub release notes. If no notes are present, GitHub's auto-generated notes are used instead.

```powershell
.\release.ps1 -Version 0.2.0.0
```

Tagged releases are built by GitHub Actions. Signed update manifests require the `FASTTASKMGR_UPDATE_SIGNING_PRIVATE_KEY_PEM` secret.

## Known Gaps

- Exact Windows Task Manager grouping is not implemented.
- GPU per-process usage, per-process network, startup impact, dump creation, and wait-chain analysis are not implemented yet.
- Some process and service actions require elevation. Access denied is expected for protected or elevated targets.
- The Performance page is painted by the app, so screen readers do not see its figures; every other page uses standard controls.

See [PARITY.md](PARITY.md) for the detailed parity matrix.

## Repository Layout

- `rust/` - the app: `ftm-core` (data, no UI) and `ftm-app` (the Win32 user interface).
- `src/` - the previous C# / WinForms implementation, kept for reference.
- `installer/` - the Inno Setup script.

## Privacy

FastTaskMgr uses native Windows APIs for routine data collection. Network access is limited to GitHub release update checks and user-triggered "search online" actions.

## License

No license file is currently included.

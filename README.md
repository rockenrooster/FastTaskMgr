# FastTaskMgr Rust

<p align="center">
  <img src="src/FastTaskMgr/Assets/FastTaskMgr.png" alt="FastTaskMgr logo" width="96">
</p>

FastTaskMgr Rust is a fast, lightweight Windows 11 Task Manager alternative written in Rust on plain Win32: one small executable, no runtime to install. It is a rewrite of the .NET FastTaskMgr (C# / WinForms) and replaces it: FastTaskMgr Rust is the app developed and released here, and the .NET app's last release is 0.1.0.47. It installs as a separate app, so the two can still be installed side by side, each with its own settings and updates.

**Status:** early public build. The app is usable, but the parity target is Windows 11 Task Manager and some pages are still partial.

## Features

- Processes page with search, sorting, CPU, memory, and process I/O columns, plus end task, end process tree, and go to details.
- Fast process sampling: one system snapshot call per refresh instead of per-process handle queries, on its own thread.
- Performance page with CPU, memory, disk, network, and GPU tiles and graphs, including the live CPU clock, GPU and SSD temperature, and SSD remaining life. No performance-counter library on the steady path, so data is there from the first second.
- Details page with user, working set, private working set, private bytes, architecture, description, company, command line, priority, and affinity, including set priority, set affinity, and end process tree.
- Users page with per-session process, CPU, and memory rollup plus disconnect and sign off.
- Services page backed by Service Control Manager APIs, with group column and go to details.
- Startup apps page for registry and startup-folder entries and packaged (Store) apps.
- Settings for theme, update speed, always-on-top, admin startup, and end-task confirmation.
- Dark mode throughout (title bar, menus, scroll bars, lists), per-monitor display scaling, tray icon restore when hide-on-minimize is enabled.
- Signed update checks against GitHub Releases.

## Beside the .NET FastTaskMgr

FastTaskMgr Rust and the .NET FastTaskMgr can be installed and run at the same time:

| | FastTaskMgr (.NET) | FastTaskMgr Rust |
| --- | --- | --- |
| Program | `C:\Program Files\FastTaskMgr\FastTaskMgr.exe` | `C:\Program Files\FastTaskMgr Rust\FastTaskMgrRust.exe` |
| Settings | `%LocalAppData%\FastTaskMgr` | `%LocalAppData%\FastTaskMgrRust` |
| Updates | none after `v0.1.0.47`, its last release | releases tagged `rust-vX.Y.Z.W`, from `master` |

- Each has its own Start menu entry, uninstaller and window title, and neither mistakes the other for its running copy.
- On its first run FastTaskMgr Rust copies the .NET app's settings (theme, window, sorting, hidden tiles), except "Always start as admin". After that the two keep separate settings.
- Only one program can open on Task Manager shortcuts (Ctrl+Shift+Esc). Turn the setting off in one app before turning it on in the other. Uninstalling FastTaskMgr Rust hands the shortcuts back to Windows if it had them.
- Each app only installs its own updates. FastTaskMgr Rust releases are the repository's latest release, which the .NET app checks but does not install, so it stays at 0.1.0.47. Install FastTaskMgr Rust to keep getting updates.

## Footprint

Both apps measured one after the other on a Ryzen 9 5950X (32 threads, about 460 processes) with the same settings: window 1180x760, Normal update speed. Medians of 10 launches for startup and 3 runs of 15 seconds for the rest (5 December 2026):

| | FastTaskMgr (.NET) 0.1.0.46 | FastTaskMgr Rust 0.2.0.0 |
| --- | --- | --- |
| Launch to first complete frame, Processes page | 265 ms | 75 ms |
| Launch to first complete frame, Performance page | 392 ms | 55 ms |
| Memory (private working set), Processes page | 22.6 MB | 5.1 MB |
| Memory after opening every page | 31.0 MB | 8.8 MB |
| Working set, Processes page | 82.5 MB | 24.1 MB |
| CPU time, Processes page | 29.9 ms per second | 13.3 ms per second |
| CPU time, Performance page | 29.3 ms per second | 5.0 ms per second |
| CPU time, minimized | 9 to 10 ms per second | 1.5 ms per second |
| Handles and threads, Processes page | 545 and 20 | 226 and 7 |
| On disk | 1.25 MB, plus the .NET Desktop Runtime (171 MB) | 0.96 MB, nothing else |

On the Processes, Details and Users pages much of the remaining cost is the Windows process snapshot, which both apps take once a second.

## Download

Get the [latest release](https://github.com/rockenrooster/FastTaskMgr/releases/latest) from GitHub Releases. Releases named "FastTaskMgr Rust" (tag `rust-v…`) are this app; the older releases tagged `v0.1.…` are the .NET app.

Recommended asset:

- `FastTaskMgrRust-Setup.exe` - installer, requires admin.

Portable asset:

- `FastTaskMgrRust.exe` - the whole app in one executable.

FastTaskMgr Rust targets Windows 10 and 11 x64.

## Build From Source

Requirements:

- Windows x64
- [Rust](https://rustup.rs/) (rustup installs the toolchain pinned in `rust/rust-toolchain.toml` on first use)
- Visual Studio Build Tools with the MSVC x64 toolset and a Windows SDK
- Inno Setup 6, only if building the installer locally

Build, run and test from the `rust` folder, where Cargo picks up the pinned toolchain and the static C runtime setting:

```powershell
cd rust
cargo build --release
cargo run --release -p ftm-app
cargo test
```

Run the diagnostic self-check:

```powershell
rust\target\release\FastTaskMgrRust.exe --self-check
```

Create local release artifacts without incrementing the version:

```powershell
.\build.ps1 -NoIncrement
```

Artifacts are written to `artifacts\`. See [rust/README.md](rust/README.md) for the code layout, development instances, and profiling.

## Release Notes For Maintainers

Release FastTaskMgr Rust from `master`. Its tags use `rust-vX.Y.Z.W` (the .NET app's used `vX.Y.Z.W`); the version lives in `rust/VERSION`. Keep the `rust-v` prefix and the asset names: installed copies find their updates by the prefix and the installer's name, and OneClickTools downloads `FastTaskMgrRust.exe` from the newest `rust-v` release (see [oneclicktools.md](oneclicktools.md)).
Add user-visible changes to the `Unreleased` section of [CHANGELOG.md](CHANGELOG.md) as you go. `release.ps1` promotes those notes to a versioned section, and the release workflow publishes them as the GitHub release notes. If no notes are present, GitHub's auto-generated notes are used instead.

```powershell
.\release.ps1 -Version 0.2.0.0   # tags rust-v0.2.0.0
```

Tagged releases are built by GitHub Actions and published as the repository's latest release; rebuilding an older tag leaves Latest alone. Signed update manifests require the `FASTTASKMGR_UPDATE_SIGNING_PRIVATE_KEY_PEM` secret; both apps use the same key, and each accepts only manifests naming its own tag and installer.

## Known Gaps

- Exact Windows Task Manager grouping is not implemented.
- GPU per-process usage, per-process network, startup impact, dump creation, and wait-chain analysis are not implemented yet.
- Some process and service actions require elevation. Access denied is expected for protected or elevated targets.
- The Performance page is painted by the app, so screen readers do not see its figures; every other page uses standard controls.

See [PARITY.md](PARITY.md) for the detailed parity matrix.

## Repository Layout

- `rust/` - the app: `ftm-core` (data, no UI) and `ftm-app` (the Win32 user interface).
- `src/` - the .NET FastTaskMgr (C# / WinForms), kept for reference. It is no longer released; its last release is `v0.1.0.47`.
- `installer/` - the Inno Setup script.

## Privacy

FastTaskMgr Rust uses native Windows APIs for routine data collection. Network access is limited to GitHub release update checks and user-triggered "search online" actions.

## License

No license file is currently included.

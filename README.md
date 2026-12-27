<p align="center">
  <img src="src/FastTaskMgr/Assets/FastTaskMgr.png" alt="FastTaskMgr logo" width="96">
</p>

<h1 align="center">FastTaskMgr</h1>

<p align="center">
  <b>A fast, lightweight Task Manager for Windows 10 and 11.</b><br>
  One small program (about 1 MB) written in Rust on plain Win32. Nothing else to install.
</p>

<p align="center">
  <a href="https://github.com/rockenrooster/FastTaskMgr/releases/latest"><img alt="Download the latest release" src="https://img.shields.io/github/v/release/rockenrooster/FastTaskMgr?label=download&color=2f80ed"></a>
  <img alt="Windows 10 and 11" src="https://img.shields.io/badge/Windows-10%20%7C%2011-0aa5c8">
</p>

<p align="center">
  <img src="docs/images/performance.png" width="860" alt="FastTaskMgr's Performance page in dark mode: a graph for each of 32 logical processors, with memory, disks and the graphics card listed on the left">
</p>

It opens in about 75 ms, uses about 5 MB of memory, and looks and works like Windows 11's Task Manager: Processes,
Performance, Startup apps, Users, Details and Services, in light or dark mode.

## Download

Get it from the [latest release](https://github.com/rockenrooster/FastTaskMgr/releases/latest):

- **`FastTaskMgrRust-Setup.exe`**: the installer (needs administrator rights). Recommended.
- **`FastTaskMgrRust.exe`**: the whole app in one file. Run it from anywhere.

Windows 10 or 11, 64-bit. The app installs and shows itself as **FastTaskMgr Rust**.

> Windows may say "Windows protected your PC" the first time, because the files are not signed with a paid
> certificate. Click **More info**, then **Run anyway**.

**Open it with Ctrl+Shift+Esc:** in Settings, turn on *Use FastTaskMgr Rust for Task Manager shortcuts* (this needs the
app to run as administrator). Uninstalling hands the shortcut back to Windows.

## Features

- **Processes:** search, sorting, CPU, memory, disk I/O and GPU columns; run new task, end task, end process tree, switch
  to, efficiency mode, go to details.
- **Performance:** CPU, memory, disk, network and GPU graphs, with the live CPU clock, GPU and SSD temperatures and SSD
  remaining life. Data is there from the first second.
- **Details:** user, GPU, working set, private working set, private bytes, architecture, description, company, command
  line, priority and affinity; set priority, set affinity, efficiency mode, end process tree.
- **Users:** processes, CPU and memory per signed-in user; disconnect and sign off.
- **Services:** start, stop and restart, with the group column and go to details.
- **Startup apps:** registry and Startup folder entries, and Store apps.
- **Background cores** (off by default): keeps builds and other heavy work on one half of the processor while you use the
  PC, so the screen stays smooth, and gives them all of it while you're away. See [below](#background-cores).
- **Settings:** theme (light, dark or follow Windows), update speed, always on top, start with Windows, start as
  administrator, confirm before ending a task, hide to the tray when minimized.
- Dark mode throughout (title bar, menus, scroll bars, lists), sharp at every display scale.
- Signed updates from GitHub Releases.

## Searching a list

Press **Ctrl+F** to search or replace the current search. **Enter** selects the first match. **Esc** clears the
search from the box or the list and keeps your selection in view.

- Plain text matches part of a name or another field. On Services you can also search by group, and on Users by session number.
- `pid:1234` matches that exact process ID on Processes, Details and Services. A plain `1234` can also match `12345`.
- `status:` searches just the Status column. Try `status:suspended` on Processes, `status:disabled` on Startup apps or
  `status:pending` on Services.

## Background cores

A heavy build can make the whole desktop stutter, even at idle priority: what runs short is not cores but memory
bandwidth and cache. On a processor made of two halves with a cache each, keeping the build on one of them leaves the
other to everything you are doing.

Turn it on in Settings and tick the programs. The list suggests AI agents, backup programs, build tools and whatever else
is busy without a window, with the processor time each uses while you are at the PC. You can also right-click a program on
the Processes page and pick *Keep on background cores*. It is enough to choose the one that starts the others. Then:

- While you use the PC, these programs and everything they start run on the background half only.
- When you lock the PC, the display turns off, or there has been no input for five minutes (adjustable), they get all
  cores. The moment you are back they are limited again.
- A program one of them opens, such as a browser or a game, gets all cores as soon as you use its window.
- The app stays in the notification area when you close its window. The icon's menu can pause the limit for an hour.

On a Ryzen 9 5950X, clean three-minute Rust builds made 12% of the screen's frames late, and 2% this way; they took 10%
longer. Builds of 25 seconds went from 5.0% to 0.3% and took no longer (19 December 2026).

It needs a processor with two L3 caches and at least 6 cores on each, such as a 12- or 16-core Ryzen. How it works, and
what was measured, is in [docs/background-cores.md](docs/background-cores.md).

## How light it is

Measured against the older .NET version of FastTaskMgr on a Ryzen 9 5950X (32 threads, about 460 processes) with the
same settings: window 1180x760, Normal update speed. Medians of 10 launches for startup and 3 runs of 15 seconds for the
rest (5 December 2026):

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

On the Processes, Details and Users pages much of the remaining cost is the Windows process snapshot, which both apps
take once a second.

## Known gaps

The target is Windows 11 Task Manager; some parts are not there yet:

- Windows Task Manager's exact grouping of processes.
- Per-process network usage, startup impact, dump files and wait-chain analysis.
- Some process and service actions need administrator rights; "access denied" is expected for protected or elevated
  targets.
- The Performance page is painted by the app, so screen readers do not see its figures; every other page uses standard
  controls.

See [PARITY.md](PARITY.md) for the detailed comparison.

## Privacy

FastTaskMgr reads its data from Windows itself. It goes online only to check GitHub for updates and when you choose
"search online" for a process. While background cores are on, it keeps the processor time per program in `usage.json` next
to its settings, to suggest programs; the file never leaves your PC.

## Coming from the .NET FastTaskMgr?

This repository used to release a C# / WinForms FastTaskMgr. FastTaskMgr Rust replaces it: the .NET app's last release
is `v0.1.0.47`, and it will not install newer versions. The two are separate apps and can be installed side by side:

| | FastTaskMgr (.NET) | FastTaskMgr Rust |
| --- | --- | --- |
| Program | `C:\Program Files\FastTaskMgr\FastTaskMgr.exe` | `C:\Program Files\FastTaskMgr Rust\FastTaskMgrRust.exe` |
| Settings | `%LocalAppData%\FastTaskMgr` | `%LocalAppData%\FastTaskMgrRust` |
| Updates | none after `v0.1.0.47`, its last release | releases tagged `rust-vX.Y.Z.W`, from `master` |

- Each has its own Start menu entry, uninstaller and window title, and neither mistakes the other for its running copy.
- On its first run FastTaskMgr Rust copies the .NET app's settings (theme, window, sorting, hidden tiles), except
  "Always start as admin". After that the two keep separate settings.
- Only one program can open on Task Manager shortcuts (Ctrl+Shift+Esc). Turn the setting off in one app before turning
  it on in the other.
- Releases named "FastTaskMgr Rust" (tag `rust-v…`) are this app; the older releases tagged `v0.1.…` are the .NET app.

<details>
<summary><b>Build from source</b></summary>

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

Create local release artifacts without incrementing the version (written to `artifacts\`):

```powershell
.\build.ps1 -NoIncrement
```

See [rust/README.md](rust/README.md) for the code layout, development instances and profiling.

Repository layout:

- `rust/` - the app: `ftm-core` (data, no UI) and `ftm-app` (the Win32 user interface).
- `src/` - the .NET FastTaskMgr (C# / WinForms), kept for reference. It is no longer released.
- `installer/` - the Inno Setup script.

</details>

<details>
<summary><b>Release notes for maintainers</b></summary>

Release FastTaskMgr Rust from `master`. Its tags use `rust-vX.Y.Z.W` (the .NET app's used `vX.Y.Z.W`); the version
lives in `rust/VERSION`. Keep the `rust-v` prefix and the asset names: installed copies find their updates by the prefix
and the installer's name, and OneClickTools downloads `FastTaskMgrRust.exe` from the newest `rust-v` release (see
[oneclicktools.md](oneclicktools.md)).

Add user-visible changes to the `Unreleased` section of [CHANGELOG.md](CHANGELOG.md) as you go. `release.ps1` promotes
those notes to a versioned section, and the release workflow publishes them as the GitHub release notes. If no notes are
present, GitHub's auto-generated notes are used instead.

```powershell
.\release.ps1 -Version 0.2.0.5   # tags rust-v0.2.0.5
```

GitHub Actions first runs the tests as administrator, which some of them need. If one fails, nothing is published. If
GitHub itself had a problem, re-run the failed job. Otherwise fix it, remove the tag of the version that was not published
and release that version again; its notes are already in the changelog:

```powershell
git push origin --delete rust-vX.Y.Z.W
git tag -d rust-vX.Y.Z.W
.\release.ps1 -Version X.Y.Z.W
```

To run the tests without releasing, push your changes and use `gh workflow run test.yml`.

Once the tests pass, GitHub Actions builds the release and publishes it as the repository's latest; rebuilding an older
tag leaves Latest alone. Signed update manifests require the `FASTTASKMGR_UPDATE_SIGNING_PRIVATE_KEY_PEM` secret; both apps
use the same key, and each accepts only manifests naming its own tag and installer.

</details>

## License

No license file is currently included.

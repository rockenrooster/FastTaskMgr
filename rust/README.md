# FastTaskMgr Rust

The app, as a Cargo workspace. It installs and runs beside the .NET FastTaskMgr, so every name another program or the system can see differs from the .NET app's: the executable (`FastTaskMgrRust.exe`), window title, settings folder, single-instance mutex and activation message, App Paths key, installer AppId, and release tags (`rust-v…`). The names come from `ftm_core::PRODUCT_NAME` and `PRODUCT_ID`.

- `crates/ftm-core` - everything that is not UI: process and performance sampling, services, users, startup apps, settings, signed updates, and the `--self-check`. Its tests run against the live system, so they also document what each source returns on a real machine.
- `crates/ftm-app` - the Win32 user interface. No GUI framework: windows, a list view for tables, and custom painting for the Performance page.

## Commands

```powershell
cargo build --release                 # rust\target\release\FastTaskMgrRust.exe
cargo test                            # core and UI tests
cargo run --release --example probe   # performance sources next to the PDH counters they replace
cargo run --release --example probe -- timing   # what each sample costs
cargo run --release --example probe -- procs    # the process table as the sampler sees it
```

`rust/VERSION` is the four-part version stamped into the executable; `build.ps1` and `release.ps1` read and write it.

## Running beside an installed copy

The app is single-instance. Set `FASTTASKMGR_DEV` to any name to run a development instance with its own settings folder (`%LocalAppData%\FastTaskMgrRust.<name>`), its own single-instance slot, and `(<name>)` in its title. A development instance starts from default settings and does not check for updates by itself (each check spends GitHub's hourly request allowance, shared with the installed copies):

```powershell
$env:FASTTASKMGR_DEV = "dev"; .\target\release\FastTaskMgrRust.exe
```

`FASTTASKMGR_DEV_DPI` (96 to 480) lays a development instance out at another display scale, for checking layouts on a 100% monitor.

A development instance appends its time to first frame and memory to `dev-timing.log` in that folder. With `FASTTASKMGR_DEV_PROFILE=1` as well, it writes where the UI thread's time went every ten seconds to `dev-profile.log`.

## Design notes

- **Threads.** The UI thread only formats and paints. A sampler thread takes all samples: one request in flight at a time, the row buffer travelling back and forth so steady ticks allocate nothing for the process list. A sensors thread reads temperatures and SSD health only while the Performance page is on screen. One-off work (services, startup apps, update checks, service actions) runs on short-lived task threads whose results come back through the message loop.
- **Startup.** The first sample is requested before the window exists, so the snapshot overlaps window creation, and the window is shown once it holds data. Process paths and Details facts are filled in after the first frame.
- **Sampling cost.** The process snapshot is the floor (several milliseconds of kernel time on a busy machine) and runs only while a page that shows processes is on screen. Performance data avoids the PDH library: disks through `IOCTL_DISK_PERFORMANCE`, the CPU clock through the kernel's performance-state histogram, GPU engines and thermal zones through the PerfLib V2 consumer API, GPU memory and temperature through D3DKMT. `probe` compares each against PDH.
- **Tables.** A list view in owner-data mode; rows are drawn with plain GDI from custom draw, and a refresh repaints only the visible rows whose text changed.
- **Painting.** Custom windows paint in strips through one shared buffer sized by a pixel budget (about 1 MB), released while the window is hidden. Graphs are drawn by a small anti-aliased rasterizer; text goes through GDI, with `ExtTextOut` for lines that fit.
- **Re-entrancy.** Window procedures re-enter (message boxes, menus and `SendMessage` run other handlers), so UI state lives in `Cell`/`RefCell` and no borrow is held across a call that can pump messages.
- **Safety.** Buffers from the kernel, drivers, and files are parsed with bounds-checked readers; malformed input yields "unavailable", never a crash. A panic is logged to `error.log` and reported before the process exits.

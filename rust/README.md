# FastTaskMgr Rust

The app, as a Cargo workspace. It installs and runs beside the .NET FastTaskMgr, so every name another program or the system can see differs from the .NET app's: the executable (`FastTaskMgrRust.exe`), window title, settings folder, single-instance mutex and activation message, App Paths key, installer AppId, and release tags (`rust-v…`). The names come from `ftm_core::PRODUCT_NAME` and `PRODUCT_ID`.

- `crates/ftm-core` - everything that is not UI: process and performance sampling, services, users, startup apps, settings, signed updates, and the `--self-check`. Its tests run against the live system, so they also document what each source returns on a real machine.
- `crates/ftm-app` - the Win32 user interface. No GUI framework: windows, a list view for tables, and custom painting for the Performance page.

## Commands

```powershell
cargo build --release                 # rust\target\release\FastTaskMgrRust.exe
cargo test                            # core and UI tests; as administrator they also cover services and the autostart task
cargo run --release --example probe   # performance sources next to the PDH counters they replace
cargo run --release --example probe -- timing   # what each sample costs
cargo run --release --example probe -- procs    # the process table as the sampler sees it
cargo run --release --example probe -- cores    # the processor's halves, and which programs are limited
cargo run --release --example probe -- suggest  # programs it would suggest for the background cores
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

- **Threads.** The UI thread only formats and paints. Two sampler threads take the samples, one for processes and one for performance data, so a drive or driver that stops answering holds up only its own page (whose title then says "not updating"). Each has one request in flight at a time, and the row buffer travels back and forth so steady ticks allocate nothing for the process list. Calls that can block for minutes have helper threads of their own: `volumes` reads drive letters, capacity and pool membership, `facts` reads account names and version resources. A sensors thread reads temperatures and SSD health only while the Performance page is on screen. One-off work (services, startup apps, update checks, service actions) runs on short-lived task threads whose results come back through the message loop. The first list of services asks for their descriptions from up to six threads: most of that time is waiting for the service control manager, which answers several at once.
- **Startup.** The first sample is requested before the window exists, so the snapshot overlaps creating the window and the first page, and the window is shown once it holds data. Process paths and Details facts are filled in after the first frame. Libraries and text layout that the first window needs anyway are loaded on a `warm-up` thread, and the performance counters, the slowest part of the first performance sample, are opened on one of their own. The icon holds plain bitmaps up to 48 px, because a PNG frame makes Windows load its image codecs.
- **Sampling cost.** The process snapshot is the floor (13 ms of kernel time with 700 processes and 12,000 threads). The kernel goes through every thread even for a buffer that turns out too small, so the size is remembered when the buffer is given back. It runs only while a page that shows processes is on screen; a window that is minimized, on another virtual desktop, or on a display that is off counts as not on screen. Without the Performance page, only what its graphs are drawn from is sampled. Rates are measured over at least a quarter of a second, because the kernel's CPU times advance in steps of 15.6 ms; a refresh sooner than that repeats the last ones. Performance data avoids the PDH library: disks through `IOCTL_DISK_PERFORMANCE`, the CPU clock through the kernel's performance-state histogram, GPU engines and thermal zones through the PerfLib V2 consumer API, GPU memory and temperature through D3DKMT. `probe` compares each against PDH.
- **Tables.** A list view in owner-data mode; rows are drawn with plain GDI from custom draw, and a refresh draws only the visible cells whose text changed, straight to the window. Copying rows that only changed places, instead of drawing their texts again, saved a fifth of the drawing but only 5% of the page's CPU time, too little for the code it took. `WM_SETREDRAW` is avoided: switching it on again repaints the header and frame, which costs more than the rows. Sort values are read once per row before sorting, because the `facts` thread may still be filling them in and Rust's sort panics when an order changes under it.
- **Painting.** Custom windows paint in strips through one shared megabyte of pixels, seen through one bitmap per window width and released while the window is hidden or after a tick in which nothing was painted through it. Graphs are drawn by a small anti-aliased rasterizer whose inner loops are written by hand, because the build optimizes for size and does not vectorize; text goes through GDI, with `ExtTextOut` for lines that fit. Controls are moved with `win::move_window` and scrolled with `win::scroll_contents`, which never leave a neighbour's pixels on a control. `tests/painting.rs` drives the real app on a hidden desktop and compares the window with a full repaint after every step. Opening and closing windows, even hidden ones, makes the screen stutter, so it only checks Settings unless `CI` is set, as it is on GitHub.
- **Background cores.** `ftm_core::cores` limits programs by their affinity mask, which child processes inherit, and the mask is also the only record of who is limited: `docs/background-cores.md` says why. The engine has a thread of its own in the app (`cores.rs`), which exists only while the feature is on. Only one copy of the app limits programs in a session, so a development instance waits while the installed copy does it.
- **Hidden.** In the notification area the app runs in background mode at idle priority, except for the window's thread and the performance thread (`priority.rs`). The order of those changes matters: a thread that is at idle priority for even a moment may not get a busy processor back for seconds.
- **Re-entrancy.** Window procedures re-enter (message boxes, menus and `SendMessage` run other handlers), so UI state lives in `Cell`/`RefCell` and no borrow is held across a call that can pump messages.
- **Libraries.** Every DLL the app uses is part of Windows and is loaded from System32 only (`SetDefaultDllDirectories` and `/DEPENDENTLOADFLAG`), never from the exe's own folder, because the exe may run as administrator from a Downloads folder. Most are delay-loaded.
- **Safety.** Buffers from the kernel, drivers, and files are parsed with bounds-checked readers; malformed input yields "unavailable", never a crash. A panic is logged to `error.log` and reported before the process exits.

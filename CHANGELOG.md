# Changelog

All notable changes to FastTaskMgr are documented here.

## Unreleased

- Add upcoming user-visible changes here before tagging a release.

## 0.2.0.14 - 2027-01-01

### Fixed
- Performance: on a PC with more than one graphics card, such as a laptop with an Intel and an NVIDIA GPU, only one was listed, with the figures of all of them together. Each now has its own graph, memory and temperature.

## 0.2.0.13 - 2026-12-31

### Changed
- The Services page has its list sooner the first time it is opened (after 28 instead of 124 ms with 350 services).

## 0.2.0.12 - 2026-12-26

### Added
- Search shows how many rows match. Use `pid:1234` for an exact process ID on Processes, Details or Services. Use `status:suspended`, `status:disabled` or another status on any list.
- Ctrl+F selects the current search. Enter moves to the first match. Esc clears the search from the box or the list and keeps the selected item in view.
### Changed
- Large selections take less time to keep in place as a list updates. Searches in names and paths with accented or non-Latin letters also take less work.
- Search now includes service PIDs and groups, session numbers on Users and the architecture on Details.
### Fixed
- “Go to details” clears the previous selection if the requested process has gone. It checks the start time so a new owner of the same PID is not selected.
- When Windows cannot confirm a process's start time, FastTaskMgr stops before ending the process or changing its priority, affinity or efficiency mode.

## 0.2.0.11 - 2026-12-23

### Fixed
- Performance: a disk in a StableBit DrivePool pool that also has a drive letter was missing from the pool's graphs and figures. It is now shown there again, and keeps its own graph as well.

## 0.2.0.10 - 2026-12-23

### Fixed
- Performance: hidden network graphs of Hyper-V and WSL came back after every restart of the PC, because Windows gives those adapters a new ID each time. They are now also remembered by name. Open the Performance page once after updating; a graph that is back by then has to be hidden one last time.

## 0.2.0.9 - 2026-12-21

### Added
- Processes and Details have a GPU column: how busy each program keeps the part of the graphics card it uses most, as in Task Manager.
- Efficiency mode, in the right-click menu of a process: idle priority, with the processor told to save power. The Status column shows which programs are in it, such as a browser's background tabs (Windows 11 22H2 and later).
- "Run new task" on the Processes page opens Windows' Run dialog. Programs get the app's own rights, and the dialog says so when those are an administrator's.
- "Switch to" in the right-click menu on Processes brings a program's window to the front.
- Typing in a list jumps to the next name that starts with what you type.
- Pointing at the notification area icon shows how much CPU and memory is in use right now.
- The right-click menu on Details marks the priority a process has.
### Changed
- Network graphs scale to the traffic, and say in the corner what their top stands for, such as "10 Mbps". Before, they were drawn against all the link could carry, which left most of them a flat line.
- Without administrator rights, Path, Description and Company are now also filled in for services and for programs that run as administrator.
- The Services page keeps itself up to date while it is open, loads about 30% faster the first time, and its menu only offers what can be done with the service.
- On a PC with many programs running, the list of processes is there sooner when the app starts or a page is opened (after 14 instead of 26 ms with 700 processes). Windows was asked twice when the list was longer than expected.
- Background cores take over 40% less processor time, and look for new programs once a minute instead of every ten seconds while nobody is at the PC.
### Fixed
- "Minimize on use" and "Confirm before efficiency mode" in Settings did nothing. The first now minimizes the app after "Switch to", the second asks before efficiency mode is turned on.
- Updates were looked for only once, right after the start. An app that runs for weeks in the notification area never heard of a new version, and a check that failed, for example because there was no network yet after signing in, was not repeated. The app now looks once a day, and again an hour after a failed check.
- Restart Explorer also ended the Explorer of other signed-in users when the app ran as administrator.
- Ending many processes at once showed a message for each one that could not be ended. It is now one message for all.
- Ending FastTaskMgr Rust from its own list left the programs on the background cores limited. It now exits as usual, and after the others when it is one of several.
- After "Go to details" for a process that had just ended, the selection could jump to another process that got the same PID later.
- The window comes back on a screen when the monitor it was on is gone.
- The notification area icon's menu said "0 processes on background cores" when the PC was too busy to count them.

## 0.2.0.8 - 2026-12-20

### Fixed
- Settings: scrolling up, or resizing the window while scrolled down, left smeared check boxes and buttons behind. The page now moves as one picture, which also makes scrolling smoother.
- Settings: with the pointer over a drop-down list, the mouse wheel changed its value instead of scrolling the page, which was easy to miss. If you have scrolled through Settings and saved since, check the values in the lists.
- Background cores: after choosing programs, Settings went on saying "no programs are chosen", even once they were saved. It now says that the list is not saved yet, and that the programs are in use as soon as it is.

## 0.2.0.7 - 2026-12-19

### Added
- Background cores: "Choose programs..." is now a list to tick, with suggestions. It recommends AI agents, backup and sync programs, build tools and other long jobs it finds running, and also offers whatever else is busy without a window. "Tick recommended" takes all the recommended ones.
- The list shows how much processor time each program uses. While background cores are on, the app measures that, counting only the time you are at the PC. A compiler's work counts for the build tool or AI agent that started it.
- Services, such as those of backup programs, can be put on the background cores when the app runs as administrator.
### Fixed
- A program that was just starting when the limit changed could keep the old one for up to ten seconds, or, when the app was closed, until it ended.

## 0.2.0.6 - 2026-12-19

### Added
- Background cores, in Settings and off by default: chosen programs, such as a coding agent or a build tool, and everything they start stay on one half of the processor while you use the PC, so a build no longer makes the screen stutter. They get all cores while you're away: when the PC is locked, the display is off, or there has been no input for five minutes (adjustable). Needs a processor with two L3 caches and at least 6 cores on each, such as a 12- or 16-core Ryzen.
- Right-click a program on the Processes or Details page and choose "Keep on background cores" to add it.
- While background cores are on, closing the window leaves the app in the notification area. The icon's menu shows how many processes are limited and can pause the limit for an hour; Exit ends the app and gives every program all cores again.
- "Start with Windows" in Settings opens the app in the notification area at sign-in. Together with "Always start as admin", the installed app uses a scheduled task for it, so Windows does not ask for permission every time.
### Changed
- Hidden in the notification area, the app runs at idle priority, like other background apps. Its window still opens at once when some program is hogging the processor.

## 0.2.0.5 - 2026-12-19

### Changed
- FastTaskMgr Rust replaces the .NET FastTaskMgr as the app released here: it is built from `master`, and its newest release is the repository's latest release. Release tags stay `rust-v…` and the downloads keep their names. The .NET app is no longer released: 0.1.0.47 is its last version, and it does not install FastTaskMgr Rust releases, so install FastTaskMgr Rust to keep getting updates.
- The Performance page uses a third less CPU in a small window and half as much in a large one, and its memory no longer grows with the window: 3 MB instead of 15 MB at 2560x1400.
- Tables redraw only the cells that changed. Refreshing Processes and Details takes the window's thread a fifth of the time when sorted by a steady column such as Name, and about a third less when sorted by CPU.
- The window appears with its data sooner: on a fast PC after 36 ms instead of 64 ms on Processes, 35 instead of 53 ms on Performance, and 43 instead of 108 ms on Details.
- While another page is open or the window is hidden, the Performance page's graphs are kept current for a quarter to a third less CPU, and process sampling also pauses while the window is on another virtual desktop or the display is off.
- A drive, network path or driver that stops answering no longer freezes the whole app: only the figures that depend on it stop, and the page title says "not updating".
- Updates are looked for once a day instead of at every start. Each check loads network libraries that stay in memory (2 to 3 MB).
### Fixed
- Clicking a row in a list sorted by a changing column (CPU, for example) could make the whole list jump to wherever the row had moved.
- Shift+click and Shift+arrow selected from a stale row after the list had re-sorted, so the wrong processes could be ended.
- End process tree also ends processes started while its question was open, and never FastTaskMgr itself.
- New processes show their CPU and disk use in their first second instead of 0.0%, and a refresh right after another one no longer shows made-up spikes.
- After a page was away or the window was hidden, process figures are current within a third of a second instead of showing averages over the whole break.
- Sorting a table while process details were still being filled in could close the app.
- A folder with a non-English name on a disk of a StableBit DrivePool pool could close the app at every start.
- With "Always start as admin", the elevated copy could exit at once when the first one had not finished closing, and starting the app again while it was closing could leave none running.
- The window's position and last page are saved when Windows shuts down or signs out.
- Disks no longer show 100% active time for a moment after the PC wakes up.
- FastTaskMgr no longer lists the folders of every DrivePool member disk each minute, which updated their last-access times.
- Services refresh by themselves until a starting or stopping service has settled, and Restart gives a slow service two minutes to stop instead of leaving it stopped after ten seconds.
- The sidebar of the Performance page keeps its width when the window is minimized, and tables keep their sideways position when it is maximized and restored.
- The notification area icon of a copy running as administrator comes back after Explorer restarts, and the window is never hidden without one.
- Declining the administrator prompt of an update leaves the app open and says so.
- A settings file that cannot be read is kept as `settings.json.bad` instead of being replaced by the defaults.
- Uninstalling closes a running copy first.
### Security
- Windows' own libraries are only loaded from System32. A DLL with the right name in the app's folder (a Downloads folder, say) was loaded and run with the app's rights, as administrator if the app was.

## 0.2.0.4 - 2026-12-06

### Added
- Details has Working set, Private working set and Private bytes columns next to Memory. They come from the same process snapshot as Memory, so they add no cost.

## 0.1.0.47 - 2026-12-06

### Added
- Details has Working set, Private working set and Private bytes columns next to Memory. They come from the same process snapshot as Memory, so they add no cost.

## 0.2.0.3 - 2026-12-05

### Changed
- Performance graphs fill their whole width from the start again, as in the .NET app: the history recorded so far is stretched across the graph until it is full, instead of filling in from the right over the first two minutes.

## 0.2.0.2 - 2026-12-05

### Changed
- The page buttons on the left are filled instead of outlined, as in the .NET app, and the Performance tiles no longer have borders.

## 0.2.0.1 - 2026-12-05

### Fixed
- The page buttons on the left and the Performance tiles have borders, which turn the accent color on hover.

## 0.2.0.0 - 2026-12-05

### Changed
- FastTaskMgr Rust is FastTaskMgr rewritten in Rust on plain Win32. It needs no .NET Desktop Runtime: the app is a single executable of under 1 MB.
- It installs beside the .NET FastTaskMgr as a separate app, `FastTaskMgrRust.exe` in `C:\Program Files\FastTaskMgr Rust`, with its own Start menu entry, settings and updates, and both can run at once. The first run copies the .NET app's settings, except "Always start as admin". Updates come from FastTaskMgr Rust releases (tagged `rust-v…`) only.
- Compared with FastTaskMgr 0.1.0.46 on the same 32-thread machine, it shows its first complete window 3.5 to 7 times sooner: 75 ms after launch instead of 265 ms on the Processes page, and 55 ms instead of 392 ms on the Performance page.
- It uses about a quarter of the memory: 5.1 MB instead of 22.6 MB on the Processes page (Task Manager's Memory column), and 8.8 MB instead of 31 MB after opening every page.
- It uses less CPU time on every page: 5 ms per second instead of 29 on the Performance page, 13 instead of 30 on the Processes page (where most of the cost is the system's own process snapshot), and 1.5 instead of 9 to 10 while minimized.
- Performance data no longer goes through the Windows performance-counter library: disk activity comes from each disk's own counters, the CPU clock from the kernel, and GPU utilization and thermal zones from the counter sets directly. All of it is there from the first second, with no warm-up.
- Graphs keep a fixed time axis with the newest sample on the right, like Task Manager, instead of stretching a short history across the graph.
- The window follows each monitor's display scaling instead of being stretched by Windows on a monitor with a different scale.
- Dark mode also covers the title bar, menus, scroll bars, list headers and drop-down lists.
- The Performance sidebar can be resized by dragging the splitter.
- Ctrl+F jumps to the search box, Esc clears it, and F5 refreshes the current page.
- Startup apps have a right-click menu.
### Fixed
- Tables have a border around them again, as in the .NET app.
- Install is no longer offered when the newest release is older than the running copy.
- Uninstalling no longer leaves Task Manager shortcuts pointing at the deleted program: they go back to Windows Task Manager.
- When another program already opens on Task Manager shortcuts, the setting says which one, instead of "already redirected by another debugger value". A leftover entry for a program that no longer exists is replaced.

## 0.1.0.46 - 2026-11-23

### Fixed
- The layout now follows Windows display scaling. At 125%, 150%, 175% and 200% sizes, spacing and columns grow with the text, so labels, Performance tiles and stats are no longer cut off or overlapping.
- Performance tiles and stats no longer show a stray horizontal scroll bar, and the stats area grows to show every row instead of hiding the last one behind a scroll bar.
- Long Performance stat names end with "..." and show in full on hover, and per-core graph captions stay inside their cell.

## 0.1.0.45 - 2026-11-02

### Added
- Right-click a Performance tile to hide it; right-click the sidebar and use Show hidden items to bring tiles back one at a time or all at once. Hidden tiles are remembered between runs.

## 0.1.0.44 - 2026-10-30

### Added
- The Performance page shows GPU temperature, and SSD temperature and remaining life, on the tiles and in the details. Drive pools show them for each member disk. Hard drives are never polled, so a sleeping disk is not woken.
- CPU temperature appears on systems whose firmware reports an ACPI thermal zone, which covers most laptops and some desktops. It is labeled ACPI because it is a board reading rather than the CPU's own sensor.
### Changed
- CPU speed now shows the real clock including boost, the same figure as Task Manager, instead of stopping at base speed.
- Sensors load in the background only while the Performance page is on screen, so they add nothing to startup and values appear as soon as they are ready. A slow drive cannot hold up the page. SSDs are read every 10 seconds, temperatures every 2 seconds.
### Fixed
- The GPU name no longer ends with a stray character on drivers that store it with an odd length.

## 0.1.0.43 - 2026-10-23

### Changed
- The Performance page keeps sampling in the background at all times, while other pages are open and while the window is minimized or hidden in the tray, so its graphs always show the last two minutes, like Task Manager. Background sampling costs about 1 ms per update; other pages still pause while minimized.

## 0.1.0.42 - 2026-10-21

### Added
- The Startup apps page lists packaged (Microsoft Store/MSIX) apps that start at sign-in, such as Microsoft Teams, Terminal and Phone Link, and can enable or disable them the same way Windows Settings does.
### Changed
- Pages only refresh while they are visible: sampling pauses while the window is minimized or hidden in the tray, and saving settings no longer starts background refresh timers for every page.
- Process tables repaint only the rows whose values changed, and cells no longer redraw the grid lines a second time; a refresh where nothing changed no longer repaints the table at all.
- Tables draw their rows directly with GDI instead of through WinForms owner drawing, with the same colors, selection and hover states. Repainting the Processes table takes about 3 ms instead of 40-50 ms, and the UI thread spends about 6-10 ms per Processes refresh instead of 40-55 ms.
- Only the page being shown is built at startup; the others are built the first time they are opened. Together with the faster tables, the window paints its first page about 110 ms sooner (about 275 ms instead of 385 ms after launch on a 32-thread machine).
- The Performance page draws all per-core CPU graphs in one control instead of one control per core, so with 32 logical processors the CPU view repaints in about 6 ms instead of 15 ms.
- The Details page re-reads processor affinity every 5-10 seconds (and right after Set affinity) instead of opening every process on every refresh, saving about 2 ms per refresh.
- The Performance page caches drive capacity and the network adapter list (refreshed every 10-15 seconds and on network changes), cutting a refresh from about 11 ms to under 1 ms on a machine with many virtual adapters.
- Process sampling allocates about 80% less memory per refresh, and Details page user names are resolved once per account instead of once per process.
- Settings are loaded and saved with source-generated JSON and written atomically, so an interrupted save can no longer reset them.
- The Memory column on the Processes, Details and Users pages now shows the private working set, like Windows Task Manager, instead of the full working set, which also counted memory shared with other processes. Suspended processes show 0, matching Task Manager's "active private working set".
- Enabling or disabling a startup app now uses the same setting as Windows Task Manager and Settings, so the change shows up in all three. Apps disabled with an earlier FastTaskMgr version still show as Disabled, and enabling one puts it back.
- Startup apps are named after their program, as in Task Manager (for example "Java Update Scheduler" instead of "SunJavaUpdateSched"), and shortcuts show their target's name and publisher. Searching still finds an app by its registry or file name.
### Fixed
- Switching between Performance tiles leaked window handles (about 3,000 after 800 switches), which could eventually crash the app.
- End process tree could end unrelated processes whose parent PID had been recycled. End task and End process now also confirm the PID still belongs to the sampled process.
- Starting FastTaskMgr again now brings back the running window, including when it is hidden in the tray or running elevated.
- With "Always start as admin", the elevated copy could exit immediately if the original process still held the single-instance lock.
- Closing while minimized or maximized saved the wrong window size and position. The maximized state is now remembered, and positions on disconnected monitors are ignored.
- Saving settings without admin rights showed "Requested registry access is not allowed" even when the Task Manager shortcut option was unchanged.
- Refresh errors are written to `%LocalAppData%\FastTaskMgr\error.log` instead of raising an error dialog on every tick, and exiting no longer races an in-flight sample.
- CPU percentages are computed against all logical processors even when FastTaskMgr runs with restricted processor affinity.
- The selected Performance tile is readable in dark mode, and tile hover states are easier to see.
- The Services list no longer comes back empty when a service is registered while it loads, and the Startup apps page loads off the UI thread.
- The Startup apps page now lists 32-bit apps that start for all users (registered under WOW6432Node), shows apps disabled in Windows Task Manager or Settings as Disabled instead of Enabled, and no longer lists the startup folder's desktop.ini file.
- Changing a startup app that runs for all users without admin rights now says administrator rights are needed, instead of showing a registry access error.

## 0.1.0.41 - 2026-07-12

### Changed
- The Performance page now opens instantly: performance counters warm up in the background at app start, the last sample is cached for immediate first paint, and all counters are collected through a single PDH query per refresh instead of one query per counter instance (GPU sampling alone previously polled hundreds of instances every tick).

## 0.1.0.40 - 2026-07-11

### Fixed
- Disk activity now tracks physical disks, with disk models and hosted drive letters in the tile names. Fixes zero activity for virtual volumes such as StableBit DrivePool, whose I/O is only visible on the underlying member disks.
- StableBit DrivePool member disks are grouped under their pool's tile: the sidebar shows one tile per pool with combined activity (busiest member) and summed read/write, and the detail pane shows a graph plus live stats for each member disk.

## 0.1.0.38 - 2026-07-09

### Added
- Users page with per-session process, CPU, and memory rollup plus disconnect and sign off actions.
- End process tree on the Processes and Details pages.
- Set affinity dialog on the Details page.
- Go to details navigation from the Processes and Services pages.
- Command line and Company columns on the Details page.
- Suspended process status detection.
- Services group column.
- Tray icon with restore and exit when hide-on-minimize is enabled.
### Changed
- Rewrote process sampling around a single NtQuerySystemInformation snapshot per refresh; sampling is roughly 8x faster and no longer opens handles or scans windows per process every tick.
- Process CPU and I/O deltas are keyed by PID plus create time so recycled PIDs no longer inherit stale counters.
- Service descriptions and groups are cached, so Services refreshes stop re-querying config for every service.
### Fixed
- Horizontal scroll position no longer resets on refresh when a row is selected and the process count changes.
- Hide-on-minimize no longer leaves the app unreachable; the tray icon restores the window.
- Not-responding detection no longer stalls the sampler when an app is hung.
- Restarting a service now waits for it to stop before starting it again.

## 0.1.0.36 - 2026-07-03

### Changed

- Improved GPU utilization sampling to report the busiest engine type instead of summing all GPU counters.
- Moved PID later in the Processes table so the activity columns stay grouped.
- Clarified the signed updater flow and separate install/download states.

### Fixed

- Preserved horizontal scroll position during virtual table refreshes.
- Added a self-check for GPU engine aggregation.

## Earlier releases

Earlier release history is available in Git tags `v0.1.0.2` through `v0.1.0.34`.

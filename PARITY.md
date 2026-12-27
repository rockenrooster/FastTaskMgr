# FastTaskMgr Parity Matrix

Target: Windows 11 Task Manager behavior on Windows 11 x64. Status values track FastTaskMgr implementation, not Windows capability. This is the Rust build; the previous C# build's matrix is in `src/FastTaskMgr/PARITY.md`.

| Windows Task Manager feature | FastTaskMgr status | API/source used | Notes |
| --- | --- | --- | --- |
| Processes page shell | Done | Win32 list view (owner data, rows drawn with GDI) | Left nav, search (Ctrl+F, Esc clears), typing jumps to a name, command bar, virtual rows; only changed rows repaint. |
| Apps/background/Windows process grouping | Partial | Process snapshot + metadata | Exact Windows grouping is undocumented; first pass shows a flat list. |
| Process tree | Partial | Parent PID from SystemProcessInformation snapshot | Parent PID is collected for every row; expand/collapse tree UI is not implemented yet. |
| Process name | Done | NtQuerySystemInformation snapshot | Single syscall for all processes per tick, on the sampler thread. |
| PID | Done | NtQuerySystemInformation snapshot | Direct process ID. |
| Process status | Done | Snapshot thread states + IsHungAppWindow + ProcessPowerThrottling | Running, efficiency mode, not responding, and suspended (all threads wait-suspended). |
| CPU percent | Done | Snapshot kernel+user time deltas | Keyed by PID plus create time to survive PID reuse. |
| Memory usage | Done | Snapshot private working set | Task Manager's Memory (active private working set): the private working set, or 0 while a process is suspended. |
| Disk throughput per process | Partial | Snapshot I/O transfer counters | Process I/O byte delta with no per-process handle opens; exact Task Manager disk-only accounting likely requires ETW. |
| Network throughput per process | Not possible yet | ETW candidate | Public low-overhead per-process accounting is limited. |
| GPU usage per process | Done | PerfLib V2 "GPU Engine" counter set | Utilization of the engine the process uses most, on Processes and Details; read together with the system figure. Blank where the counter set is missing. |
| Power usage | Not possible yet | Heuristic candidate | Not implemented. |
| Process icons | Not possible yet | Shell extraction candidate | Not implemented. |
| Search/filter processes | Done | In-memory row filter | Case-insensitive search, exact PID with `pid:`, status with `status:`, live match count. Enter selects the first result and Esc clears the filter. |
| Sort process columns | Done | Typed comparisons | Activity columns sort largest first on the first click; sort is remembered per page. |
| End task | Needs elevation | OpenProcess + TerminateProcess | Confirms the PID still belongs to the sampled process; Delete key ends the selection. Ending the app itself is the same as Exit. |
| Run new task | Partial | The shell's Run dialog | Programs get the app's own rights, and the dialog says so when those are an administrator's; there is no choice of rights. |
| Switch to | Done | EnumWindows + SetForegroundWindow | Context menu, for processes with a window; "Minimize on use" minimizes this app afterwards. |
| Restart Explorer | Done | Terminate explorer + ShellExecute explorer.exe | Explorer of this session only. |
| Open file location | Done | Explorer select command | Disabled when path unavailable. |
| Properties | Done | Shell properties verb | Disabled when path unavailable. |
| Search online | Done | Default browser URL | Only user-triggered network action. |
| Go to details | Done | In-app navigation | Selects the matching PID and creation time. Clears the selection when the process is gone. |
| Efficiency/suspended status | Done | Snapshot thread states; Get/SetProcessInformation(ProcessPowerThrottling) + idle priority | Both are shown; efficiency mode is turned on and off from the context menu on Processes and Details. |
| Performance page shell | Done | Custom painting, four windows | Clickable sidebar tiles with a right-click menu to hide them, resizable sidebar, detail graphs, stats with tooltips for cut-off names. |
| CPU utilization graph | Done | GetSystemTimes + SystemProcessorPerformanceInformation | Total CPU plus per-logical-processor graphs. |
| CPU speed | Done | Kernel processor performance-state distribution x base speed | The source of "% Processor Performance", read without the counter library; the power API until two samples exist. |
| CPU temperature | Partial | ACPI thermal zones (PerfLib V2 "Thermal Zone Information") | Labeled ACPI; most desktops have none. The CPU's own sensor needs a kernel driver. |
| CPU processes/threads/handles | Done | GetPerformanceInfo | System aggregate values. |
| CPU uptime | Done | GetTickCount64 | Straight OS uptime. |
| CPU base speed/sockets/cores/logical processors | Done | CallNtPowerInformation + GetLogicalProcessorInformation | Base speed, sockets, cores, logical processors, virtualization, and cache totals. |
| Memory usage graph | Done | GlobalMemoryStatusEx | Rolling history, kept while the window is hidden. |
| Memory total/available | Done | GlobalMemoryStatusEx | Direct OS values. |
| Memory committed/cached/pools | Partial | GetPerformanceInfo | Commit, cache, and pools shown; compressed memory is not available. |
| Memory speed/slots | Done | SMBIOS memory devices | Configured speed and populated slots. |
| Disk performance pages | Done | IOCTL_DISK_PERFORMANCE + IOCTL_STORAGE_QUERY_PROPERTY + volume extents | Physical disks: active time, read/write throughput, drive letters, model, capacity/free for lettered volumes. DrivePool member disks group under their pool's tile, and keep their own if they have a drive letter; their folders are only listed when the volumes change. SSD temperature and remaining life come from the NVMe health log (ATA Device Statistics on SATA) on a background thread while the page is visible; hard drives are never polled. |
| Network adapter pages | Partial | GetAdaptersAddresses + GetIfEntry2 + change notifications | Throughput, IPv4, link speed; the graph scales to the traffic. Exact Task Manager adapter details are not complete. |
| GPU performance pages | Partial | PerfLib V2 "GPU Engine" counter set + D3DKMT segment statistics + D3DKMT adapter performance data | Utilization of the busiest engine type, dedicated and shared memory, temperature; one tile per system, not per adapter. |
| Update speed | Done | App setting + one timer | Paused/low/normal/high. Process pages pause while the window cannot be seen (minimized, another virtual desktop, display off); performance history goes on. Holding Ctrl freezes updates while the window is in front. |
| Startup apps page | Done | Registry + startup folders + package manifests | HKCU Run, HKLM Run (64-bit and 32-bit), the user and common startup folders, and packaged app startup tasks, named after their program's file description. |
| Startup enabled/disabled | Done | Explorer\StartupApproved; AppModel\SystemAppData StartupTaskState | Same values as Task Manager and Settings; all-users entries need elevation; policy-managed packaged tasks are read-only; entries disabled by older FastTaskMgr builds still show and can be re-enabled. |
| Startup impact | Not possible yet | Local heuristic/history candidate | Exact Windows impact source is undocumented. |
| Users page | Done | WTSEnumerateSessions + snapshot session IDs | Per-session process count, CPU, and memory rollup with disconnect/sign off actions. |
| Details page shell | Done | Win32 list view | Flat process table. |
| User name | Partial | Process token + LookupAccountSid, cached per SID | Access denied rows are blank. |
| Architecture | Done | IsWow64Process2, cached per process | x86/x64/ARM64 where the API succeeds. |
| Description/company | Done | Version resource, read the way Explorer reads it, cached per path | Description and Company columns, also for processes that cannot be opened: their path comes from SystemProcessIdInformation. |
| Command line | Done | NtQueryInformationProcess(ProcessCommandLineInformation) | Cached per process; blank for protected/elevated targets. |
| UAC virtualization | Not possible yet | Token APIs candidate | Not implemented. |
| Priority | Done | Snapshot base priority / SetPriorityClass | Setting may need elevation; like affinity, it is only changed on the process that was listed, not on a later owner of its PID. |
| Affinity | Done | Get/SetProcessAffinityMask | Affinity dialog with per-CPU check boxes; re-read every 5-10 seconds per process and right after a change. |
| Background cores | Done | SetProcessAffinityMask, found again by the mask | Not in Windows Task Manager. Keeps chosen programs and what they start on one half of a processor with two L3 caches while the PC is in use, and suggests programs by what they are and the processor time they use; see `docs/background-cores.md`. |
| Handles/threads | Done | NtQuerySystemInformation snapshot | Per-process counts for every row. |
| End process / End process tree | Done | OpenProcess + TerminateProcess, parent PID walk | Protected targets may deny access. The tree includes processes started while the question was open. |
| Analyze wait chain | Not possible yet | Wait Chain Traversal API candidate | Not implemented. |
| Create dump file | Not possible yet | MiniDumpWriteDump candidate | Not implemented. |
| Services page | Done | Service Control Manager APIs | Name, PID, description, status, display name, group; read again every 5 seconds while on screen. |
| Service start/stop/restart | Needs elevation | StartService/ControlService | Restart waits for the service to stop before starting. |
| Open Services console | Done | ShellExecute services.msc | User-triggered. |
| Go to details for service process | Done | In-app navigation | Checks the service PID and rejects processes started after the service listing. |
| Settings page | Done | JSON in LocalAppData | `%LocalAppData%\FastTaskMgrRust\settings.json`, in the .NET app's format; the first run copies the .NET app's settings (except "Always start as admin"), then the two are kept apart. |
| Always on top | Done | HWND_TOPMOST | Stored setting. |
| Minimize/hide behavior | Done | Window state + notification area icon | Hide-on-minimize with tray icon restore and exit; the icon comes back after Explorer restarts. While background cores are on, closing the window hides it too. Hidden, the app runs at idle priority. |
| Start with Windows | Done | HKCU Run entry, or a scheduled task to start as administrator | Opens in the notification area. The task is only made for a copy installed in Program Files. |
| Theme light/dark/system | Done | App colors + uxtheme dark mode + DWM dark title bar | Follows the system setting live in System mode. |
| Display scaling | Done | Per-monitor DPI v2 | Fonts and layout follow each monitor's scale. |
| Confirm before ending process | Done | Stored setting | On by default; critical system processes always ask. |
| Remember layout | Done | Settings JSON | Size, position (only while still on a connected monitor), maximized state, start page, update speed, column sorts, hidden Performance tiles. |
| Elevation for admin-only actions | Partial | ShellExecute runas | "Always start as admin" relaunches elevated; per-action elevation is not implemented. |
| Protected/critical process handling | Partial | Critical name warning + access checks | No kernel driver. |
| Single-file publish | Done | Static Rust executable | No runtime or redistributable needed. |

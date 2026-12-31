# Background cores

Status: built as planned here, released in 0.2.0.6 (December 2026); suggestions and services came in 0.2.0.7. The plan was
written against 0.2.0.5. "Checked" means tested on the 5950X with throwaway processes; step 0 below has the measurements
on real builds.

Keep builds and other heavy background work on one half of the CPU while you use the PC, so the screen stays smooth.
Give that work every core again when you walk away.

## Why

On a Ryzen 9 5950X, a heavy build makes the whole desktop stutter even though it runs at idle priority. Windows still
gives foreground apps a core on time. What runs short is memory: late screen frames rose with memory delay, not with a
lack of free cores.

Measured on that PC with a fake build (one or two runs of about 8 seconds per layout):

| Build allowed on | Late screen frames (over 25 ms) | 8-thread game frame | Starting a program | Build speed: compute / memory |
| --- | --- | --- | --- | --- |
| no build running | 0% | 3.6 ms | 25 ms | |
| all 32 threads | 94-100% | 7.0 ms | 64 ms | 100% / 100% |
| all but the 2 fastest cores | 100% | 6.6 ms | 55 ms | 94% / 95% |
| all but the 4 fastest cores | 100% | 6.5 ms | 51 ms | 92% / 96% |
| 16 threads, spread over both halves | 49% | 5.9 ms | 36 ms | 76% / 83% |
| **the slower half only (CPUs 16-31)** | **16-31%** | **4.8 ms** | **31 ms** | **87% / 63%** |

So reserving the "gold" cores barely helps, and not at all with late frames. Keeping the build on one half does. Each half of this CPU has its own
L3 cache and its own link to memory, which is probably why.

**Caveat:** the fake build is harder on memory than a real one. A real build on the same PC made 27% of frames late at
its peak. Step 0 repeats the comparison with real builds.

## What it does

1. You choose programs, such as a coding agent or a build tool.
2. While you use the PC, those programs **and everything they start** run only on the background half.
3. While you are away, they get all cores. When you come back, they are limited again within about a second.
4. Nothing else is limited: not games, not the app in focus, not Windows. The exception is a program opened *from* a
   limited one, such as a browser that an agent opens. Windows passes the limit on, so it starts out limited. It gets
   all cores, for good, once its window is in focus.

Off by default. Offered only on a single processor with exactly two L3 caches and at least 6 cores on each (12- and
16-core Ryzen since Zen 3). Elsewhere the setting is greyed out and says why. Ryzens with 6 or 8 cores before Zen 3 also
have two L3 caches, but halves of 3 or 4 cores that share one link to memory, so the test above says nothing about them.

**Here or away.** Away means any of:

- the display is off (the window already receives this);
- the session is locked;
- no keyboard or mouse input for 5 minutes (adjustable), unless the window in focus fills its screen. That covers films
  and games played with a controller.

Windows' own "keep the display on" flag is not used: keep-awake tools can hold it for hours.

## How it works

**Hard affinity, because children inherit it.** Builds can start 75 to 85 processes a second, far too many to chase.
Checked on this PC:

| | Keeps work off the other half | Passed on to child processes |
| --- | --- | --- |
| `SetProcessAffinityMask` | yes | **yes** |
| `SetProcessDefaultCpuSets` | yes | no |

Limiting the program at the top is enough; what it starts later follows by itself. Switching is cheap: 60 processes took
about 1 ms.

Job objects could switch a whole tree in one call, but a process can never leave a job, and programs that use jobs
themselves could misbehave. Not worth it.

**The mask itself marks the programs.** Following the tree by parent process does not work. When a process in the middle
starts and ends between two passes, nobody can tell where its child came from. Such a child stayed limited after its
tree was released, and one started while you were away was never limited (checked). So while you are away the programs do
not get the full mask, but one that leaves out a single thread. Their children inherit that too:

| | Mask on the 5950X | Runs on |
| --- | --- | --- |
| You are here | `0xFFFF0000` | the background half |
| Away, or paused | `0x7FFFFFFF` | everything but one thread of the slowest core |
| Feature off, or app closed | `0xFFFFFFFF` | everything; no longer marked |

To switch, every process with the old mask gets the new one. There is no list to keep or to lose in a crash. Checked on
a test tree that started 437 processes a second and left many children without a living parent: 54 switches took about
55 ms each (73 at most), and no process was left behind.

**Choosing the half.** Find the two L3 groups with `GetLogicalProcessorInformationEx`. The background half is the one
with the smaller L3 or, when they are equal, the lower average core rank (`SchedulingClass` from
`GetSystemCpuSetInformation`). On the 5950X that is CPUs 16-31, mask `0xFFFF0000`. The thread left out while you are away
belongs to the core with the lowest rank, here CPU 31.

**One switch**, at once when you leave, return or pause, and when the app starts, closes, or has the feature turned off:

1. Read a process snapshot and the mask of every process in your session. Give those with the old marker mask the new
   mask. When the app starts or stops limiting, both marker masks count as old.
2. Repeat until a round finds none (at most 8 times), the way `end_process_tree` already catches processes started
   meanwhile. A process that is just ending refuses the change (error 5) and does not count as found.
3. Look again a second later, and once more at the pass after that. Windows gives a new process its mask some time before
   it lists the process. On the 5950X none was ever late, but on a busy 4-core PC one was. When the app closes or the
   feature is turned off there is no later pass, so it looks again right away, 40 ms apart, until it finds none twice.

**One pass**, every 10 seconds, or once a minute while nobody is at the PC: everything has all cores then, and coming back
brings a pass within a second. Children need no chasing, so it only looks for programs that started since the last one:

1. Read a process snapshot. Only processes with a name from the rules are opened, to look up their path.
2. If a rule matches and the process has all cores, give it the current mask, along with everything it has started so
   far. This is the only walk down the tree.
3. `explorer.exe` and the other refused programs (see Rules) must not stay limited. Otherwise, after an agent restarts
   Explorer, everything you start from it would be limited. If one carries a marker mask, it gets all cores back, along
   with everything it started.
4. Look at the window in front as if it had just come to the front (next paragraph): it may have been there already when
   its program was limited.

Only one copy of the app does this in a session; a second one, such as a development build, waits until the first ends.

**When a window comes to the front** whose program carries a marker mask but matches no rule, that program gets all
cores, along with everything it started. From then on it is left alone. Classic console windows do not count: Windows
names a program inside the console as their owner (checked), so a click on a build's console would release the build.

**Never changed:**

- a process whose mask is neither "all cores" nor one of the two marker masks: someone set that on purpose;
- FastTaskMgr itself, critical processes, and processes in other users' sessions;
- anything outside the limited trees. A switch only opens those for `PROCESS_QUERY_LIMITED_INFORMATION`, as the process
  list does today, so a game's anti-cheat sees nothing new.

**Rules** are a folder plus a program name, matched anywhere below the folder. A full path would break at the next update
of any program that installs into a version folder. Rules for `explorer.exe`, `services.exe` and the like are refused,
because almost everything descends from them.

```json
"BackgroundCores": {
  "Enabled": false,
  "AwayMinutes": 5,
  "Programs": [{ "Folder": "C:\\Users\\you\\AppData\\Roaming\\Claude\\claude-code", "Exe": "claude.exe" }]
}
```

**Services**, such as those of Backblaze or Veeam, can be listed like any other program if the app runs as administrator.
That alone is not enough to change a process of the system account. It takes the debug privilege, which is off until a
program turns it on (checked). Only the engine's thread does so, not the whole app, because the privilege also allows
reading any program's memory.

**Administrator rights** are not needed for programs that run without them. Those that could not be changed are counted
and shown.

## Which programs

The list in Settings is there to be ticked. The programs already chosen come first, then suggestions:

1. **Recommended:** programs known for long work that nobody waits for: AI agents, backup and sync, build tools, and jobs
   such as transcoding (`KNOWN` in `suggest.rs`). "Tick recommended" ticks all of them.
2. **Others that are busy without a window**, from 5 ms of processor time per second: services, programs without any
   window, and programs that hide theirs.

Never suggested: Windows' own programs; runtimes like `java.exe` and `node.exe`, which run all sorts of things under one
name; browsers; game launchers, because games would inherit the limit; input, sound, display and remote control tools;
and anti-cheat software, which is ruled out by name and never opened. Nor is any program of which some copy shows a
window, or that belongs to one that does. All of them can still be added by hand.

**Work counts for the program that started it.** A compiler's time goes to the build tool that started it, or to the AI
agent that started the build. Listing that one covers everything below it.

**Measuring.** While the feature is on, every pass also adds up the processor time each program has used since the last
one, but only while somebody is at the PC: what runs while nobody is there bothers nobody. The totals are kept in
`usage.json` next to the settings. After 40 hours they count half, so they follow what is used now. Until half an hour is
measured, the list goes by the average since each program started. Processes that start and end between two passes are
missed, so the figure for a build is on the low side.

**Priority.** An app that lives in the tray follows the rule for background apps: background mode and idle priority
while the window is hidden, normal priority while it is open. The engine is fast enough that way: with idle-priority
work on every CPU, a switch took at most 92 ms (checked). Two threads are an exception: while hidden, the one that handles
messages and the one that records the Performance graphs stay at time-critical priority. Behind a program hogging the CPU
at normal priority, an idle-priority process waited up to 5.7 seconds; with that thread priority it took 16 ms
(checked). A task manager has to open at exactly that moment. The order counts too: on the way back, the process is
raised before the threads are lowered. The other way round, the finished app took 5 seconds to open behind such a hog;
now it takes 0.2 seconds the first time and 25 ms after that.

## What you see

- **Settings**, section "Background cores": on/off, which CPUs, the programs and what else is recommended, how long until
  you count as away, and what is happening now. "Start with Windows" is under "Windows Integration".
- **"Choose programs..."**: the list to tick, with what each program is and the processor time it uses.
- **Tray**: the tooltip says whether the limit is active. The menu shows "212 processes on background cores", counted when
  it opens, and "Pause for 1 hour" for when a build must run at full speed. The console host of a program counts too.
- **Processes and Details** menus: "Keep on background cores" for the selected program. The rule it makes leaves out
  version folders, so it survives updates of that program.

## Where the code is

| File | Part |
| --- | --- |
| `ftm-core/src/cores/` (new) | `topology.rs` (the two halves), `rules.rs`, `presence.rs` (here or away), `engine.rs` (switch and pass), `tree.rs` (who started whom, who has a window), `usage.rs` (measuring), `suggest.rs` (what to suggest) |
| `ftm-core/src/proc/actions.rs` | Change a mask only if it still has the expected value, in one open. Keeps the PID and create time check |
| `ftm-core/src/settings.rs` | The `BackgroundCores` block above |
| `ftm-core/src/win/tasks.rs` (new) | Scheduled tasks, handed over in memory rather than through a file that could be swapped |
| `ftm-core/src/win/privilege.rs` (new) | The debug privilege, for one thread |
| `ftm-core/examples/probe.rs` | `probe -- suggest`: the suggestions for this PC. `probe -- cores`: show the halves, what the rules match and what carries a marker mask, changing nothing |
| `ftm-app/src/cores.rs` (new) | The engine's own thread. The process sampler cannot be used: it stops while the window is hidden |
| `ftm-app/src/priority.rs` (new) | Background mode while the window is hidden, normal while it is open |
| `ftm-app/src/window.rs` | Display, lock, focus and tray events; closing to the tray |
| `ftm-app/src/main.rs` | `--tray` start; give all cores back on exit, and before a panic closes the app |
| `ftm-app/src/pages/`, `dialogs/programs.rs` | The settings section, the program list and the menu items |
| `ftm-app/src/integration.rs` | Start with Windows, read from the Run entry or task itself; `--uninstall` removes it |

## Steps

**0. Prove it on a real build (no app code).** One command is enough to limit a build, because everything it starts
inherits the limit (checked):

```powershell
cmd /c start /b /wait /low /affinity FFFF0000 cargo build --release
```

Compare three ways: the plain build, the same build with `-j16`, and the build on the background half. The first two use
the same command without `/affinity`; `/low` keeps all three at idle priority, as builds run today. Run each five times,
in a different order each round, always as a clean build and with the same thing on screen. (Two runs are too few: in
the table above, one layout ranges from 16% to 31%.) Late frames are the share of frames over 25 ms during the whole
build. Compare the medians.
*Go on only if late frames at least halve and the build takes at most 25% more time. Stop if not, or if `-j16` alone does
about as well: then set the number of jobs in the build tools instead.*

Result, 2026-12-19, five clean builds of a Rust library and everything it depends on (medians, with the lowest and
highest):

| Build | Late frames | Build time |
| --- | --- | --- |
| none | 0% | |
| plain | 5.0% (4.3 to 5.4) | 24.9 s |
| `-j16` | 4.1% (3.4 to 4.9) | 26.3 s |
| on the background half | **0.3% (0.0 to 0.5)** | **24.1 s** |

The finished app, on clean builds of the whole project (475 packages), which end with a long phase of linking. Five builds
were started from a program that was not listed and four from one that was, in turn, while other work on the PC used 2 to
6 threads (medians, with the lowest and highest):

| Build | Late frames | In the worst 10 seconds | Build time |
| --- | --- | --- | --- |
| all cores | 12.4% (11.8 to 13.0) | 83% | 165 s |
| on the background half | **1.7% (0.0 to 4.9)** | 12% (0 to 51) | 181 s (+10%) |

The two limited builds during which the least else was running had 0.0% and 0.1% late frames. The PC was locked during
all of these builds, so the frames are Windows' own drawing of the lock screen, not an app's.

**1. Engine** in `ftm-core`, with tests and `probe -- cores`. No user interface.

**2. Switch it on.** The app thread, the Settings section, all cores for a program whose window comes to the front, and
giving cores back on exit.

**3. Always there.** The feature only works while the app runs, and today the app neither starts with Windows nor stays
open when closed. So:

- "Start with Windows" opens it in the tray: a `Run` registry entry, or a scheduled task when "Always start as admin" is
  on, so there is no administrator prompt at every sign-in. Three defaults of such a task must be changed: Windows stops
  it after 3 days, does not start it on battery, and runs it below normal priority (checked).
- **Security:** only a copy installed in `Program Files` may create that task (see `integration::installed_path`). If the
  task pointed to an exe in a folder like Downloads, any program could replace that file and run as administrator at the
  next sign-in.
- While the feature is on, the window's X hides it in the tray; "Exit" in the tray menu really quits. Handle `SC_CLOSE`
  for this, not `WM_CLOSE`: the uninstaller closes a running copy by posting `WM_CLOSE`, and that must still end it.
- The tray icon shows whenever the feature is on, not only with "Hide when minimized".
- The app runs at background priority while hidden (see Priority).

**4. Comfort.** The menu items in Processes and Details.

## What could go wrong

| Risk | Answer |
| --- | --- |
| The app crashes and leaves programs limited | A panic gives all cores back before the app closes. After anything worse, the next start finds the marker masks and carries on |
| Builds are slower while you work | Expected: in the test 15% more time for compute and 59% for memory-heavy work. Full speed when away or paused |
| Build timings look wrong | Pause first. The tray always says when a limit is active |
| An agent runs a benchmark on half the CPU without knowing | Agents cannot see the tray. The benchmark script takes all cores first, with the line below. The engine leaves it alone, and what it starts inherits all cores. `start /affinity` cannot do this: it stays within the half (checked) |
| The app is closed and opened again during a build | Programs whose parent has ended by then are not found again: they keep all cores until they end |
| A program pins its own threads to CPUs | Limiting it erases the pins, and releasing does not bring them back. Pinning to a CPU outside the half fails (checked). This affects benchmarks, not builds |
| .NET programs started while limited | They count CPUs once, when they start, so they stay at 16 threads until they end (checked) |
| A build still starts 32 jobs on 16 threads | It works but uses more memory. Set `-j16` in that build |
| WSL, virtual machines, and build daemons started elsewhere | Not covered: the work runs in a process outside the tree. A daemon can get a rule of its own |
| You set exactly one of the marker masks by hand | It counts as marked and changes with the others |
| Extra CPU use | Target: at most 1 ms per second more than 0.2.0.5 with the window hidden. Measured, with the measuring of programs: 1.5 instead of 0.9 ms per second, and no difference while the feature is off |

For benchmark scripts (checked in PowerShell 5.1 and 7):

```powershell
(Get-Process -Id $PID).ProcessorAffinity = [IntPtr]((1L -shl $env:NUMBER_OF_PROCESSORS) - 1)
```

## Tests

- **Topology** from made-up data: two equal halves, one half with a larger L3, a single L3, two halves of 4 cores, two
  processors, more than 64 CPUs.
- **Rules**: version folders, upper and lower case, a similarly named folder next to the right one, refused programs.
- **Here or away** with a fake clock: idle time, full-screen window, lock, display off, return.
- **Live**, like the existing affinity test: a `cmd` that starts another `cmd` later. Limit the parent and check that the
  child has the mask. Release and check both. A hand-set mask stays, and a recycled PID is never changed. Also: a child
  whose parent has ended, a child that gave itself all cores (left alone), and a refused program in the tree (released).
  These tests run side by side, each with masks of its own; with fewer than 16 threads, as on GitHub, one at a time.
- **Busy tree**: switch back and forth while a tree starts hundreds of processes a second. A job object around the tree
  lists what belongs to it; none of that may keep the old mask.
- **As administrator**: limit a program that runs as the system, like a backup service, and create the task for "Start
  with Windows". GitHub runs these before every release.
- **Finished app**: repeat step 0 with the feature on and off, and compare CPU use with the window hidden to 0.2.0.5. Open
  the hidden window while another program hogs every CPU at normal priority.

## Not planned

- Reserving the fastest cores, or pinning games: the first measured almost no gain, the second risks trouble with
  anti-cheat.
- Changing Windows' own services, Defender, or process priorities.
- Limiting suggested programs without being asked. A wrong guess would slow down something you are waiting for.

## Decisions

1. X hides to the tray while the feature is on. Otherwise closing the window would turn it off.
2. A build may take up to 25% more time while you work.

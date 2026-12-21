//! Background cores, the app's side: the engine on a thread of its own, and what the window and
//! the pages ask of it. The process sampler cannot do it, because that stops while the window is
//! hidden. The thread only exists while the feature is on.

use std::cell::{OnceCell, RefCell};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HWND, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows_sys::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};
use windows_sys::Win32::UI::WindowsAndMessaging::{IDYES, MB_ICONQUESTION, MB_YESNO, PostMessageW};

use ftm_core::cores::{Engine, Halves, Rules, Signals, Usage, cpu_ranges, foreground_fills_screen, idle_time, is_away, is_refused, program_for, program_in_front, release_all};
use ftm_core::settings::{BackgroundCores, data_dir};
use ftm_core::win::privilege::ServiceAccess;
use ftm_core::win::{Handle, to_wide};
use ftm_core::{PRODUCT_ID, PRODUCT_NAME, errlog};

use crate::app::{WM_APP_CORES, app};
use crate::ui::menu::Menu;
use crate::ui::win::message_box;

/// Children inherit the limit, so this only has to find programs that were just started.
const PASS: Duration = Duration::from_secs(10);
/// The same while nobody is there: they have all cores anyway. Coming back brings a pass soon.
const AWAY_PASS: Duration = Duration::from_secs(60);
/// The first pass after a switch, which also looks for processes that missed it.
const SOON: Duration = Duration::from_secs(1);
/// How soon the end of an absence without input is noticed.
const BACK: Duration = Duration::from_secs(1);
const PAUSE: Duration = Duration::from_secs(3600);
/// How much of the measured usage a crash can lose.
const SAVE_USAGE: Duration = Duration::from_secs(1800);

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum State {
    #[default]
    Off,
    /// The PC is in use: the listed programs are on the background half.
    Limited,
    /// Nobody is there: they have all cores.
    Away,
    /// The same, because the user asked for it.
    Paused,
    /// Another copy of this app is doing it.
    Elsewhere,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Status {
    pub state: State,
    /// Programs that could not be changed, usually because they run as administrator.
    pub denied: usize,
}

enum Command {
    Settings(BackgroundCores),
    DisplayOff(bool),
    Locked(bool),
    InFront(u32),
    Pause(bool),
    Count(Sender<usize>),
    Usage(Sender<Usage>),
}

struct Worker {
    commands: Sender<Command>,
    thread: JoinHandle<()>,
}

#[derive(Default)]
pub struct Cores {
    halves: OnceCell<Option<Halves>>,
    worker: RefCell<Option<Worker>>,
    status: Arc<Mutex<Status>>,
}

/// Set while programs may be limited, for [`release_before_crash`].
static LIMITING: Mutex<Option<Halves>> = Mutex::new(None);

impl Cores {
    /// This processor's halves; `None` when the feature is not offered on it.
    pub fn halves(&self) -> Option<Halves> {
        *self.halves.get_or_init(Halves::read)
    }

    pub fn is_on(&self) -> bool {
        self.worker.borrow().is_some()
    }

    pub fn status(&self) -> Status {
        *self.status.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Starts, changes or stops limiting. The status goes to `window` as [`WM_APP_CORES`].
    pub fn apply(&self, window: HWND, settings: &BackgroundCores) {
        let Some(halves) = settings.enabled.then(|| self.halves()).flatten() else {
            self.stop();
            return;
        };
        if !self.is_on() {
            let (commands, received) = channel();
            let status = Arc::clone(&self.status);
            let window = window as usize;
            let thread = std::thread::Builder::new().name("cores".into()).spawn(move || Limiter::new(halves, status, window).run(&received));
            *self.worker.borrow_mut() = thread.ok().map(|thread| Worker { commands, thread });
        }
        self.send(Command::Settings(settings.clone()));
    }

    /// Gives all cores back to everything that is limited, and waits for that.
    pub fn stop(&self) {
        let Some(Worker { commands, thread }) = self.worker.take() else {
            return;
        };
        drop(commands); // the thread ends when nobody can send to it any more
        let deadline = Instant::now() + Duration::from_secs(5);
        while !thread.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn send(&self, command: Command) {
        if let Some(worker) = &*self.worker.borrow() {
            let _ = worker.commands.send(command);
        }
    }

    pub fn display_off(&self, off: bool) {
        self.send(Command::DisplayOff(off));
    }

    pub fn locked(&self, locked: bool) {
        self.send(Command::Locked(locked));
    }

    /// The window that just came to the front belongs to this process.
    pub fn in_front(&self, pid: u32) {
        self.send(Command::InFront(pid));
    }

    pub fn pause(&self, pause: bool) {
        self.send(Command::Pause(pause));
    }

    /// How many processes are limited, counted now. `None` when that takes too long: the engine runs
    /// at idle priority while the window is hidden, and a menu is waiting for this.
    pub fn count(&self) -> Option<usize> {
        let (reply, answer) = channel();
        self.send(Command::Count(reply));
        answer.recv_timeout(Duration::from_millis(200)).ok()
    }

    /// The processor time programs have used while somebody was at the PC. While the feature is
    /// off, it is what was measured before.
    pub fn usage(&self) -> Usage {
        let (reply, answer) = channel();
        self.send(Command::Usage(reply));
        answer.recv_timeout(Duration::from_millis(500)).unwrap_or_else(|_| Usage::load(&usage_file()))
    }
}

fn usage_file() -> PathBuf {
    data_dir().join("usage.json")
}

/// For the panic hook: gives all cores back before the app is gone. Works from any thread.
pub fn release_before_crash() {
    let halves = LIMITING.try_lock().ok().and_then(|halves| *halves);
    if let Some(halves) = halves {
        release_all(&halves);
    }
}

/// Only one copy of this app may limit programs in a session: a development build and the
/// installed app would keep undoing each other's work.
struct Slot {
    name: Vec<u16>,
    mutex: Handle,
    owned: bool,
}

impl Slot {
    fn new(name: &str) -> Slot {
        Slot { name: to_wide(&format!("Local\\{PRODUCT_ID}.{name}")), mutex: Handle::invalid(), owned: false }
    }

    /// Takes the slot if it is free. It belongs to the calling thread.
    fn take(&mut self) -> bool {
        if !self.mutex.is_valid() {
            // Null when the other copy runs as administrator and this one does not.
            self.mutex = Handle::new(unsafe { CreateMutexW(std::ptr::null(), 0, self.name.as_ptr()) });
        }
        self.owned = self.owned || (self.mutex.is_valid() && matches!(unsafe { WaitForSingleObject(self.mutex.raw(), 0) }, WAIT_OBJECT_0 | WAIT_ABANDONED));
        self.owned
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        if self.owned {
            unsafe { ReleaseMutex(self.mutex.raw()) };
        }
    }
}

struct Limiter {
    engine: Engine,
    halves: Halves,
    status: Arc<Mutex<Status>>,
    window: usize,
    settings: BackgroundCores,
    new_settings: bool,
    signals: Signals,
    paused_until: Option<Instant>,
    somebody_there: bool,
    /// What the limited programs have now; `None` until this copy has taken over.
    away: Option<bool>,
    next_pass: Instant,
    next_save: Instant,
}

impl Limiter {
    fn new(halves: Halves, status: Arc<Mutex<Status>>, window: usize) -> Limiter {
        Limiter {
            engine: Engine::new(halves),
            halves,
            status,
            window,
            settings: BackgroundCores::default(),
            new_settings: false,
            signals: Signals::default(),
            paused_until: None,
            somebody_there: true,
            away: None,
            next_pass: Instant::now(),
            next_save: Instant::now() + SAVE_USAGE,
        }
    }

    fn run(mut self, commands: &Receiver<Command>) {
        // Backup programs and the like run as services.
        let _services = ServiceAccess::for_this_thread();
        let mut slot = Slot::new("BackgroundCores");
        loop {
            let mut wait = self.next_pass.saturating_duration_since(Instant::now());
            if self.away == Some(true) {
                wait = wait.min(BACK);
            }
            match commands.recv_timeout(wait) {
                Ok(command) => self.handle(command),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }

            let state = if slot.take() { self.update() } else { State::Elsewhere };
            if Instant::now() >= self.next_pass {
                if state != State::Elsewhere {
                    self.engine.pass(self.somebody_there);
                    // Already in front when it was limited: no window comes to the front then.
                    if let Some(pid) = program_in_front() {
                        self.engine.in_front(pid);
                    }
                }
                self.next_pass = Instant::now() + if self.somebody_there || !self.engine.is_settled() { PASS } else { AWAY_PASS };
            }
            if state != State::Elsewhere && Instant::now() >= self.next_save {
                self.save_usage();
            }
            self.report(Status { state, denied: self.engine.denied() });
        }

        if self.away.is_some() {
            self.save_usage();
            self.engine.release();
            *LIMITING.lock().unwrap_or_else(PoisonError::into_inner) = None;
        }
        self.report(Status::default());
    }

    fn save_usage(&mut self) {
        self.next_save = Instant::now() + SAVE_USAGE;
        if let Err(error) = self.engine.usage().save(&usage_file()) {
            errlog::write("Usage save", &error.to_string());
        }
    }

    fn handle(&mut self, command: Command) {
        match command {
            Command::Settings(settings) => {
                self.settings = settings;
                self.new_settings = true;
                self.next_pass = Instant::now();
            }
            Command::DisplayOff(off) => self.signals.display_off = off,
            Command::Locked(locked) => self.signals.locked = locked,
            // Not while another copy does the limiting, by a list of its own.
            Command::InFront(pid) if self.away.is_some() => self.engine.in_front(pid),
            Command::InFront(_) => {}
            Command::Pause(pause) => self.paused_until = pause.then(|| Instant::now() + PAUSE),
            Command::Count(reply) => {
                let _ = reply.send(self.engine.count());
            }
            Command::Usage(reply) => {
                let _ = reply.send(self.engine.usage().clone());
            }
        }
    }

    /// Takes new settings, and switches when somebody has left or come back.
    fn update(&mut self) -> State {
        if std::mem::take(&mut self.new_settings) {
            self.engine.set_programs(&self.settings.programs);
        }
        let paused = self.paused_until.is_some_and(|until| Instant::now() < until);
        let after = Duration::from_secs(self.settings.away_minutes.max(1) as u64 * 60);
        self.signals.idle = idle_time();
        self.signals.full_screen = self.signals.idle >= after && foreground_fills_screen();
        let away = is_away(&self.signals, after);
        let all_cores = paused || away;
        self.somebody_there = !away;
        if self.away.is_none() {
            self.engine.set_usage(Usage::load(&usage_file()));
        }
        if self.away != Some(all_cores) {
            *LIMITING.lock().unwrap_or_else(PoisonError::into_inner) = Some(self.halves);
            self.engine.set_away(all_cores);
            self.away = Some(all_cores);
            self.next_pass = self.next_pass.min(Instant::now() + SOON);
        }
        if paused {
            State::Paused
        } else if away {
            State::Away
        } else {
            State::Limited
        }
    }

    fn report(&self, status: Status) {
        let changed = {
            let mut known = self.status.lock().unwrap_or_else(PoisonError::into_inner);
            std::mem::replace(&mut *known, status) != status
        };
        if changed {
            unsafe { PostMessageW(self.window as HWND, WM_APP_CORES, 0, 0) };
        }
    }
}

// ---- words and menus ------------------------------------------------------------------

/// "process" or "processes", with the number.
pub fn processes(count: usize) -> String {
    format!("{count} process{}", if count == 1 { "" } else { "es" })
}

/// The first line of the notification area icon's menu, with the number of processes if known.
pub fn menu_status(state: State, count: Option<usize>) -> Option<String> {
    let count = count.map(processes);
    let programs = count.as_deref().unwrap_or("programs");
    match state {
        State::Limited => Some(format!("{} on background cores", count.as_deref().unwrap_or("Programs"))),
        State::Paused => Some(format!("Paused: {programs} with all cores")),
        State::Away => Some(format!("You're away: {programs} with all cores")),
        State::Off | State::Elsewhere => None,
    }
}

/// The last line of the notification area icon's tooltip.
pub fn tooltip(state: State) -> Option<&'static str> {
    match state {
        State::Off => None,
        State::Limited => Some("Background cores: limit on"),
        State::Away => Some("Background cores: all cores while you're away"),
        State::Paused => Some("Background cores: paused"),
        State::Elsewhere => Some("Background cores: another copy does it"),
    }
}

/// Adds "Keep on background cores" to a process's menu, checked for a listed program. Left out
/// where the feature is not offered.
pub fn add_menu_item(menu: &Menu, id: u32, path: Option<&str>) {
    if app().cores.halves().is_none() {
        return;
    }
    let program = path.and_then(program_for).filter(|program| !is_refused(&program.exe));
    menu.check(id, "Keep on background cores", path.is_some_and(is_listed), program.is_some());
}

fn is_listed(path: &str) -> bool {
    let settings = app().settings.borrow();
    settings.background_cores.enabled && Rules::new(&settings.background_cores.programs).matches(path)
}

/// The menu item was chosen: lists the program, or takes it off the list.
pub fn toggle_program(owner: HWND, path: &str) {
    let (Some(halves), Some(program)) = (app().cores.halves(), program_for(path)) else {
        return;
    };
    let listed = is_listed(path);
    let mut settings = app().settings.borrow().background_cores.clone();
    if listed {
        settings.programs.retain(|program| !Rules::new(std::slice::from_ref(program)).matches(path));
    } else {
        if !settings.enabled {
            let question = format!(
                "Keep {} and everything it starts on CPUs {} while you use the PC?\n\nThis turns on Background cores (see Settings). Its programs get all cores while you're away, and {PRODUCT_NAME} stays in the notification area when you close its window.",
                program.exe,
                cpu_ranges(halves.background)
            );
            if message_box(owner, &question, "Background cores", MB_YESNO | MB_ICONQUESTION) != IDYES {
                return;
            }
            settings.enabled = true;
        }
        if !Rules::new(&settings.programs).matches(path) {
            settings.programs.push(program);
        }
    }
    app().settings.borrow_mut().background_cores = settings;
    app().window().apply_settings();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_copy_at_a_time() {
        // Not the app's own slot: an installed copy may well have that one.
        let name = format!("BackgroundCores.test{}", std::process::id());
        let another_copy = || std::thread::scope(|scope| scope.spawn(|| Slot::new(&name).take()).join().expect("thread"));
        let mut first = Slot::new(&name);
        assert!(first.take() && first.take());
        assert!(!another_copy(), "taken");
        drop(first);
        assert!(another_copy(), "free again");
    }

    #[test]
    fn the_menu_does_not_make_up_a_number() {
        assert_eq!(menu_status(State::Limited, Some(212)).as_deref(), Some("212 processes on background cores"));
        assert_eq!(menu_status(State::Limited, None).as_deref(), Some("Programs on background cores"));
        assert_eq!(menu_status(State::Paused, Some(1)).as_deref(), Some("Paused: 1 process with all cores"));
        assert_eq!(menu_status(State::Away, None).as_deref(), Some("You're away: programs with all cores"));
        assert_eq!((menu_status(State::Off, None), menu_status(State::Elsewhere, Some(3))), (None, None));
    }

    #[test]
    fn process_counts() {
        assert_eq!(processes(0), "0 processes");
        assert_eq!(processes(1), "1 process");
        assert_eq!(processes(212), "212 processes");
    }
}

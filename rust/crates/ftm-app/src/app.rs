//! Process-wide state of the UI thread.
//!
//! The app is created once at startup and lives until exit. It belongs to the UI thread:
//! [`app`] panics anywhere else, which keeps the `Cell`/`RefCell` state below from ever
//! being touched by the sampler or worker threads.

use std::any::Any;
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use ftm_core::perf::{History, PerfSample, Sensors};
use ftm_core::proc::ProcRow;
use ftm_core::services::ServiceRepository;
use ftm_core::settings::Settings;
use ftm_core::startup::StartupRepository;
use ftm_core::update::{UpdateService, Version};
use ftm_core::users::WtsSession;

use crate::cores::Cores;
use crate::sampler::Sampler;
use crate::ui::theme::{Metrics, Theme};
use crate::window::MainWindow;

/// The sampler has results.
pub const WM_APP_SAMPLED: u32 = WM_APP + 1;
/// Temperatures or drive health changed.
pub const WM_APP_SENSORS: u32 = WM_APP + 2;
/// The update service's state changed.
pub const WM_APP_UPDATES: u32 = WM_APP + 3;
/// A background task finished.
pub const WM_APP_TASK: u32 = WM_APP + 4;
/// Notification area icon events.
pub const WM_APP_TRAY: u32 = WM_APP + 5;
/// The state of the background cores changed.
pub const WM_APP_CORES: u32 = WM_APP + 6;

type TaskDone = Box<dyn FnOnce(Box<dyn Any + Send>)>;
type TaskResult = (u64, Box<dyn Any + Send>);

pub struct App {
    pub exe_path: String,
    pub settings: RefCell<Settings>,
    pub theme: Cell<Theme>,
    pub metrics: Cell<Metrics>,
    pub window: OnceCell<Rc<MainWindow>>,
    pub history: RefCell<History>,
    pub perf: RefCell<Option<Rc<PerfSample>>>,
    pub rows: RefCell<Rc<Vec<ProcRow>>>,
    pub sessions: RefCell<Rc<Vec<WtsSession>>>,
    /// Processes and sessions.
    pub sampler: Sampler,
    /// Performance data, on a thread of its own: its first sample takes longer than the process
    /// snapshot, and a stuck drive or display driver must not freeze the process list.
    pub perf_sampler: Sampler,
    pub sensors: Sensors,
    pub cores: Cores,
    pub updates: Arc<UpdateService>,
    pub services: Arc<Mutex<ServiceRepository>>,
    pub startup: Arc<Mutex<StartupRepository>>,
    tasks: RefCell<HashMap<u64, TaskDone>>,
    task_results: (Sender<TaskResult>, Receiver<TaskResult>),
    next_task: Cell<u64>,
}

thread_local! {
    static APP: Cell<Option<&'static App>> = const { Cell::new(None) };
}

/// The app. Only valid on the UI thread, after [`App::install`].
pub fn app() -> &'static App {
    APP.with(Cell::get).expect("the app is only used on the UI thread")
}

impl App {
    #[allow(clippy::too_many_arguments)]
    pub fn new(version: Version, exe_path: String, settings: Settings, theme: Theme, metrics: Metrics, sampler: Sampler, perf_sampler: Sampler) -> App {
        App {
            exe_path,
            settings: RefCell::new(settings),
            theme: Cell::new(theme),
            metrics: Cell::new(metrics),
            window: OnceCell::new(),
            history: RefCell::new(History::new()),
            perf: RefCell::new(None),
            rows: RefCell::new(Rc::new(Vec::new())),
            sessions: RefCell::new(Rc::new(Vec::new())),
            sampler,
            perf_sampler,
            sensors: Sensors::new(),
            cores: Cores::default(),
            updates: Arc::new(UpdateService::new(version)),
            services: Arc::new(Mutex::new(ServiceRepository::new())),
            startup: Arc::new(Mutex::new(StartupRepository::new())),
            tasks: RefCell::new(HashMap::new()),
            task_results: channel(),
            next_task: Cell::new(1),
        }
    }

    /// Makes the app reachable through [`app`] for the rest of the process.
    pub fn install(self) -> &'static App {
        let app: &'static App = Box::leak(Box::new(self));
        APP.with(|slot| slot.set(Some(app)));
        app
    }

    pub fn window(&self) -> &Rc<MainWindow> {
        self.window.get().expect("the main window exists")
    }

    pub fn main_hwnd(&self) -> HWND {
        self.window.get().map_or(std::ptr::null_mut(), |window| window.hwnd())
    }
}

/// Runs `work` on a worker thread and then `done` with its result on the UI thread.
/// Results arrive through [`drain_tasks`], which the main window calls on WM_APP_TASK.
/// False when no thread could be started (out of memory): `done` will not run then.
pub fn run_task<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static, done: impl FnOnce(T) + 'static) -> bool {
    let app = app();
    let id = app.next_task.get();
    app.next_task.set(id + 1);
    app.tasks.borrow_mut().insert(
        id,
        Box::new(move |result: Box<dyn Any + Send>| {
            if let Ok(value) = result.downcast::<T>() {
                done(*value);
            }
        }),
    );

    let sender = app.task_results.0.clone();
    let main = app.main_hwnd() as usize;
    let spawned = std::thread::Builder::new().name("task".into()).spawn(move || {
        let result = work();
        let _ = sender.send((id, Box::new(result)));
        unsafe { PostMessageW(main as HWND, WM_APP_TASK, 0, 0) };
    });
    if spawned.is_err() {
        app.tasks.borrow_mut().remove(&id);
    }
    spawned.is_ok()
}

/// Service actions running on task threads.
pub static SERVICE_ACTIONS: AtomicU32 = AtomicU32::new(0);

/// Exiting ends every thread, and a service whose restart is cut off stays stopped. The window
/// is already gone; a restart gives up by itself in the end.
pub fn finish_service_actions() {
    let deadline = Instant::now() + ftm_core::services::STOP_TIMEOUT + Duration::from_secs(2);
    while SERVICE_ACTIONS.load(Ordering::SeqCst) > 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Delivers finished tasks' results. No borrows are held while a `done` callback runs.
pub fn drain_tasks() {
    let app = app();
    while let Ok((id, result)) = app.task_results.1.try_recv() {
        let done = app.tasks.borrow_mut().remove(&id);
        if let Some(done) = done {
            done(result);
        }
    }
}

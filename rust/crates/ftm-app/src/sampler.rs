//! The sampler threads: one for processes, one for performance data, so a drive or driver that
//! stops answering holds up only its own page. Process snapshots cost several milliseconds of
//! kernel time, so all sampling runs here and the UI thread only formats and paints the results.
//!
//! Requests and results travel over channels; the row buffer goes back and forth with them
//! so a steady tick allocates nothing for the process list.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::os::windows::io::AsRawHandle;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::Threading::SetThreadPriority;
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

use ftm_core::perf::{Detail, PerfSample, PerfSampler};
use ftm_core::proc::{FactReader, ProcIdentity, ProcRow, ProcessSampler, SampleOptions};
use ftm_core::users::{WtsSession, list_sessions};

use crate::app::WM_APP_SAMPLED;

#[derive(Default)]
pub struct SampleRequest {
    pub perf: Option<Detail>,
    pub procs: Option<SampleOptions>,
    pub sessions: bool,
    /// After answering, resolve identities that are still missing (paths, and with `true`
    /// the Details-page facts too) and answer again when anything changed.
    pub resolve_after: Option<bool>,
    /// A buffer to fill, handed back from an earlier result.
    pub rows: Vec<ProcRow>,
    /// Processes this app has just changed.
    pub invalidate: Vec<u32>,
}

pub struct SampleResult {
    pub perf: Option<PerfSample>,
    pub rows: Option<Vec<ProcRow>>,
    pub sessions: Option<Vec<WtsSession>>,
    /// Set on the follow-up answer to `resolve_after`: identities were filled in.
    pub resolved: Option<bool>,
}

pub struct Sampler {
    requests: Sender<SampleRequest>,
    results: Receiver<SampleResult>,
    target: Arc<AtomicUsize>,
    thread: Option<JoinHandle<()>>,
}

impl Sampler {
    /// Starts the thread. Results are announced to the window set with [`Sampler::set_target`].
    pub fn start(name: &str) -> Sampler {
        let (requests, request_receiver) = channel::<SampleRequest>();
        let (result_sender, results) = channel::<SampleResult>();
        let target = Arc::new(AtomicUsize::new(0));
        let thread_target = Arc::clone(&target);
        let thread = std::thread::Builder::new().name(name.into()).spawn(move || run(&request_receiver, &result_sender, &thread_target)).ok();
        Sampler { requests, results, target, thread }
    }

    /// For [`crate::priority`].
    pub fn set_thread_priority(&self, priority: i32) {
        if let Some(thread) = &self.thread {
            unsafe { SetThreadPriority(thread.as_raw_handle(), priority) };
        }
    }

    pub fn set_target(&self, hwnd: HWND) {
        self.target.store(hwnd as usize, Ordering::Release);
    }

    pub fn send(&self, request: SampleRequest) -> bool {
        self.requests.send(request).is_ok()
    }

    pub fn try_receive(&self) -> Option<SampleResult> {
        self.results.try_recv().ok()
    }

    /// Waits for a result: for the first frame, and for a page that needs fresh figures.
    pub fn receive_timeout(&self, timeout: Duration) -> Option<SampleResult> {
        match self.results.recv_timeout(timeout) {
            Ok(result) => Some(result),
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => None,
        }
    }
}

fn announce(target: &AtomicUsize) {
    let hwnd = target.load(Ordering::Acquire);
    if hwnd != 0 {
        unsafe { PostMessageW(hwnd as HWND, WM_APP_SAMPLED, 0, 0) };
    }
}

/// Processes whose facts are still to be read.
type Unread = (Mutex<Vec<Arc<ProcIdentity>>>, Condvar);

/// Account names and version resources, read on a thread of their own: either can block for
/// minutes when a server does not answer, and sampling must go on.
fn read_facts(unread: &Unread, results: &Sender<SampleResult>, target: &AtomicUsize) {
    const TELL_EVERY: Duration = Duration::from_millis(200);
    let mut reader = FactReader::default();
    while let Ok(mut waiting) = unread.0.lock().and_then(|guard| unread.1.wait_while(guard, |waiting| waiting.is_empty())) {
        let mut batch = std::mem::take(&mut *waiting);
        drop(waiting);
        // Programs on a share last, so one that does not answer holds up none of the others.
        batch.sort_by_key(|identity| identity.path().is_some_and(|path| path.starts_with(r"\\")));
        let mut changed = false;
        let mut told = Instant::now();
        let last = batch.len().saturating_sub(1);
        for (index, identity) in batch.iter().enumerate() {
            changed |= reader.read(identity);
            if changed && (index == last || told.elapsed() >= TELL_EVERY) {
                if results.send(SampleResult { perf: None, rows: None, sessions: None, resolved: Some(true) }).is_err() {
                    return;
                }
                announce(target);
                changed = false;
                told = Instant::now();
            }
        }
    }
}

fn start_fact_reader(results: &Sender<SampleResult>, target: &Arc<AtomicUsize>) -> Arc<Unread> {
    let unread: Arc<Unread> = Arc::default();
    let (theirs, results, target) = (Arc::clone(&unread), results.clone(), Arc::clone(target));
    let _ = std::thread::Builder::new().name("facts".into()).spawn(move || read_facts(&theirs, &results, &target));
    unread
}

fn run(requests: &Receiver<SampleRequest>, results: &Sender<SampleResult>, target: &Arc<AtomicUsize>) {
    // Each made when first asked for: the process and the performance thread both run this.
    let mut processes: Option<ProcessSampler> = None;
    let mut perf: Option<PerfSampler> = None;
    let mut facts = None;

    while let Ok(mut request) = requests.recv() {
        if request.perf.is_none() && request.procs.is_none() && !request.sessions {
            // No page shows processes for now; nothing to answer.
            if let Some(processes) = &mut processes {
                processes.release_buffer();
            }
            continue;
        }

        let perf_sample = request.perf.map(|detail| perf.get_or_insert_with(PerfSampler::new).sample(detail));
        // No rows, rather than none listed, when the snapshot fails: the page keeps its last ones.
        let rows = request.procs.and_then(|options| {
            let processes = processes.get_or_insert_with(ProcessSampler::with_unread_facts);
            for pid in request.invalidate.drain(..) {
                processes.invalidate(pid);
            }
            let mut rows = std::mem::take(&mut request.rows);
            processes.sample(options, &mut rows).then_some(rows)
        });
        let sessions = request.sessions.then(list_sessions);
        if results.send(SampleResult { perf: perf_sample, rows, sessions, resolved: None }).is_err() {
            return;
        }
        announce(target);

        let Some(processes) = &mut processes else {
            continue;
        };
        if let Some(details) = request.resolve_after {
            if processes.resolve_pending(details) || details {
                if results.send(SampleResult { perf: None, rows: None, sessions: None, resolved: Some(details) }).is_err() {
                    return;
                }
                announce(target);
            }
        }
        let mut unread = processes.take_unread();
        if !unread.is_empty() {
            let facts: &Arc<Unread> = facts.get_or_insert_with(|| start_fact_reader(results, target));
            if let Ok(mut waiting) = facts.0.lock() {
                waiting.append(&mut unread);
            }
            facts.1.notify_one();
        }
    }
}

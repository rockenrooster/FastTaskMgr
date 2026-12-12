//! The sampler thread. Process snapshots cost several milliseconds of kernel time, so all
//! sampling runs here and the UI thread only formats and paints the results.
//!
//! Requests and results travel over channels; the row buffer goes back and forth with them
//! so a steady tick allocates nothing for the process list.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::Arc;
use std::time::Duration;

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

use ftm_core::perf::{PerfSample, PerfSampler};
use ftm_core::proc::{ProcRow, ProcessSampler, SampleOptions};
use ftm_core::users::{WtsSession, list_sessions};

use crate::app::WM_APP_SAMPLED;

#[derive(Default)]
pub struct SampleRequest {
    pub perf: bool,
    pub procs: Option<SampleOptions>,
    pub sessions: bool,
    /// After answering, resolve identities that are still missing (paths, and with `true`
    /// the Details-page facts too) and answer again when anything changed.
    pub resolve_after: Option<bool>,
    /// A buffer to fill, handed back from an earlier result.
    pub rows: Vec<ProcRow>,
    pub invalidate_affinity: Vec<u32>,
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
}

impl Sampler {
    /// Starts the thread. Results are announced to the window set with [`Sampler::set_target`].
    pub fn start() -> Sampler {
        let (requests, request_receiver) = channel::<SampleRequest>();
        let (result_sender, results) = channel::<SampleResult>();
        let target = Arc::new(AtomicUsize::new(0));
        let thread_target = Arc::clone(&target);
        let _ = std::thread::Builder::new().name("sampler".into()).spawn(move || run(&request_receiver, &result_sender, &thread_target));
        Sampler { requests, results, target }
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

    /// Waits for a result (used once, to put data in the first frame).
    pub fn receive_timeout(&self, timeout: Duration) -> Option<SampleResult> {
        match self.results.recv_timeout(timeout) {
            Ok(result) => Some(result),
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => None,
        }
    }
}

fn run(requests: &Receiver<SampleRequest>, results: &Sender<SampleResult>, target: &AtomicUsize) {
    let mut processes = ProcessSampler::new();
    let mut perf: Option<PerfSampler> = None;
    let announce = || {
        let hwnd = target.load(Ordering::Acquire);
        if hwnd != 0 {
            unsafe { PostMessageW(hwnd as HWND, WM_APP_SAMPLED, 0, 0) };
        }
    };

    while let Ok(mut request) = requests.recv() {
        for pid in request.invalidate_affinity.drain(..) {
            processes.invalidate_affinity(pid);
        }

        let perf_sample = request.perf.then(|| perf.get_or_insert_with(PerfSampler::new).sample());
        let rows = request.procs.map(|options| {
            let mut rows = std::mem::take(&mut request.rows);
            processes.sample(options, &mut rows);
            rows
        });
        let sessions = request.sessions.then(list_sessions);
        if results.send(SampleResult { perf: perf_sample, rows, sessions, resolved: None }).is_err() {
            return;
        }
        announce();

        if let Some(details) = request.resolve_after {
            if processes.resolve_pending(details) || details {
                if results.send(SampleResult { perf: None, rows: None, sessions: None, resolved: Some(details) }).is_err() {
                    return;
                }
                announce();
            }
        }
    }
}

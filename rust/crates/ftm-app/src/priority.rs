//! Hidden in the notification area, this is a background app and runs like one: at idle
//! priority, with the lowest priority for its memory and disk use. Two threads still get a
//! processor at once. The one with the window has to open it the moment it is asked to, which is
//! often when some program is hogging every processor, and the performance thread records that
//! hogging for the graphs. Without this, a hog at normal priority held an idle-priority process
//! up for over five seconds. Each thread needs a millisecond or two a second.

use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, IDLE_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS, PROCESS_MODE_BACKGROUND_BEGIN, PROCESS_MODE_BACKGROUND_END, SetPriorityClass,
    SetThreadPriority, THREAD_PRIORITY_NORMAL, THREAD_PRIORITY_TIME_CRITICAL,
};

use crate::app::app;

/// Call on the window's thread. Programs are only ever started from the open window, so none
/// inherits the low priority.
pub fn set_background(background: bool) {
    // The two threads are raised before everything is lowered and lowered after everything is
    // raised. The other way round, they would for a moment be at idle priority like the rest, and
    // a busy processor does not give them another one for seconds.
    if background {
        set_threads(THREAD_PRIORITY_TIME_CRITICAL);
        set_classes([PROCESS_MODE_BACKGROUND_BEGIN, IDLE_PRIORITY_CLASS]);
    } else {
        set_classes([PROCESS_MODE_BACKGROUND_END, NORMAL_PRIORITY_CLASS]);
        set_threads(THREAD_PRIORITY_NORMAL);
    }
}

fn set_threads(priority: i32) {
    unsafe { SetThreadPriority(GetCurrentThread(), priority) };
    app().perf_sampler.set_thread_priority(priority);
}

fn set_classes(classes: [u32; 2]) {
    for class in classes {
        unsafe { SetPriorityClass(GetCurrentProcess(), class) };
    }
}

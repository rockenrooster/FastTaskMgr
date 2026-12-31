//! Windows services through the Service Control Manager APIs.

use std::collections::HashMap;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::ERROR_MORE_DATA;
use windows_sys::Win32::System::Services::{
    CloseServiceHandle, ControlService, ENUM_SERVICE_STATUS_PROCESSW, EnumServicesStatusExW, OpenSCManagerW, OpenServiceW, QUERY_SERVICE_CONFIGW,
    QueryServiceConfig2W, QueryServiceConfigW, QueryServiceStatusEx, SC_ENUM_PROCESS_INFO, SC_HANDLE, SC_MANAGER_CONNECT, SC_MANAGER_ENUMERATE_SERVICE,
    SC_STATUS_PROCESS_INFO, SERVICE_CONFIG_DESCRIPTION, SERVICE_CONTROL_STOP, SERVICE_DESCRIPTIONW, SERVICE_QUERY_CONFIG, SERVICE_QUERY_STATUS,
    SERVICE_START, SERVICE_STATE_ALL, SERVICE_STATUS, SERVICE_STATUS_PROCESS, SERVICE_STOP, SERVICE_STOPPED, SERVICE_WIN32, StartServiceW,
};

use crate::win::{cmp_ignore_case, from_wide_ptr, last_error, to_wide};
use crate::{Error, Result};

/// Runs on its own thread and holds no lock, so a slow service can have its time: giving up
/// early would leave it stopped instead of restarted.
pub const STOP_TIMEOUT: Duration = Duration::from_secs(125);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceRow {
    pub name: String,
    pub display_name: String,
    pub description: String,
    pub status: &'static str,
    /// Zero unless the service is running.
    pub pid: u32,
    /// Load-order group.
    pub group: String,
}

struct ScHandle(SC_HANDLE);

impl ScHandle {
    fn is_valid(&self) -> bool {
        !self.0.is_null()
    }
}

impl Drop for ScHandle {
    fn drop(&mut self) {
        if self.is_valid() {
            unsafe { CloseServiceHandle(self.0) };
        }
    }
}

fn open_manager(access: u32) -> ScHandle {
    ScHandle(unsafe { OpenSCManagerW(null(), null(), access) })
}

fn open_service(manager: &ScHandle, name: &str, access: u32) -> ScHandle {
    if !manager.is_valid() {
        return ScHandle(null_mut());
    }
    ScHandle(unsafe { OpenServiceW(manager.0, to_wide(name).as_ptr(), access) })
}

#[derive(Default)]
pub struct ServiceRepository {
    // Descriptions and load-order groups rarely change; caching them stops refreshes from
    // re-opening every service for its configuration.
    config_cache: HashMap<String, (String, String)>,
}

impl ServiceRepository {
    pub fn new() -> Self {
        Self::default()
    }

    /// Every Win32 service, sorted by display name.
    pub fn list(&mut self) -> Vec<ServiceRow> {
        let manager = open_manager(SC_MANAGER_ENUMERATE_SERVICE);
        if !manager.is_valid() {
            return Vec::new();
        }

        // The most the call accepts; it holds about 1500 services. Beyond that (many signed-in
        // users, each with their own) the list comes in parts.
        let mut buffer = vec![0u64; 256 * 1024 / 8];
        let mut rows = Vec::new();
        let mut resume = 0u32;
        loop {
            let mut more_needed = 0u32;
            let mut returned = 0u32;
            let ok = unsafe {
                EnumServicesStatusExW(
                    manager.0,
                    SC_ENUM_PROCESS_INFO,
                    SERVICE_WIN32,
                    SERVICE_STATE_ALL,
                    buffer.as_mut_ptr().cast(),
                    (buffer.len() * 8) as u32,
                    &mut more_needed,
                    &mut returned,
                    &mut resume,
                    null(),
                )
            };
            let more = ok == 0 && last_error() == ERROR_MORE_DATA && returned > 0;
            if ok == 0 && !more {
                break;
            }
            self.read_services(&buffer, returned as usize, &mut rows);
            if !more {
                break;
            }
        }

        rows.sort_by(|a, b| cmp_ignore_case(&a.display_name, &b.display_name));
        rows
    }

    fn read_services(&mut self, buffer: &[u64], returned: usize, rows: &mut Vec<ServiceRow>) {
        let count = returned.min(buffer.len() * 8 / size_of::<ENUM_SERVICE_STATUS_PROCESSW>());
        // SAFETY: the SCM wrote `returned` entries at the start of the u64-aligned buffer;
        // their string pointers lead into the same buffer.
        let entries = unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<ENUM_SERVICE_STATUS_PROCESSW>(), count) };
        let names: Vec<String> = entries.iter().map(|entry| unsafe { from_wide_ptr(entry.lpServiceName) }).collect();
        self.read_configs(&names);
        rows.reserve(count);
        for (entry, name) in entries.iter().zip(names) {
            let display_name = unsafe { from_wide_ptr(entry.lpDisplayName) };
            let (description, group) = self.config_cache.get(&name).cloned().unwrap_or_default();
            rows.push(ServiceRow {
                display_name: if display_name.is_empty() { name.clone() } else { display_name },
                name,
                description,
                status: state_name(entry.ServiceStatusProcess.dwCurrentState),
                pid: entry.ServiceStatusProcess.dwProcessId,
                group,
            });
        }
    }

    /// Asks about the services that are not known yet, which the first time is all of them. Most of
    /// that is waiting for the service control manager, and it answers several threads at once.
    fn read_configs(&mut self, names: &[String]) {
        let unknown: Vec<&String> = names.iter().filter(|name| !self.config_cache.contains_key(*name)).collect();
        if unknown.is_empty() {
            return;
        }

        let next = AtomicUsize::new(0);
        let read = || {
            let manager = open_manager(SC_MANAGER_CONNECT);
            let mut found = Vec::new();
            while manager.is_valid() && let Some(name) = unknown.get(next.fetch_add(1, Ordering::Relaxed)) {
                found.push((name.to_string(), query_config(&manager, name)));
            }
            found
        };
        let found = std::thread::scope(|scope| {
            let helpers = (unknown.len() / CONFIGS_PER_THREAD).min(CONFIG_THREADS - 1);
            // One that cannot be started leaves its share to the others.
            let running: Vec<_> = (0..helpers).filter_map(|_| std::thread::Builder::new().name("services".into()).spawn_scoped(scope, read).ok()).collect();
            let mut found = read();
            running.into_iter().for_each(|thread| found.extend(thread.join().unwrap_or_default()));
            found
        });
        self.config_cache.extend(found);
    }
}

/// The most threads that ask for configurations, and how many services make one more worthwhile.
const CONFIG_THREADS: usize = 6;
const CONFIGS_PER_THREAD: usize = 16;

/// (description, load-order group), both empty for a service that cannot be opened.
fn query_config(manager: &ScHandle, service_name: &str) -> (String, String) {
    // One handle serves both queries (each open is an RPC to the service control manager).
    let service = open_service(manager, service_name, SERVICE_QUERY_CONFIG);
    if service.is_valid() { (query_description(&service), query_group(&service)) } else { Default::default() }
}

/// The most both queries below return. Asking for the size first would take as long as the answer,
/// and with hundreds of services that shows.
type ConfigBuffer = [u64; 1024];

fn query_group(service: &ScHandle) -> String {
    let (mut buffer, mut needed): (ConfigBuffer, u32) = ([0; 1024], 0);
    if unsafe { QueryServiceConfigW(service.0, buffer.as_mut_ptr().cast(), size_of_val(&buffer) as u32, &mut needed) } == 0 {
        return String::new();
    }

    // SAFETY: the SCM filled a QUERY_SERVICE_CONFIGW at the start of the aligned buffer.
    let config = unsafe { &*buffer.as_ptr().cast::<QUERY_SERVICE_CONFIGW>() };
    unsafe { from_wide_ptr(config.lpLoadOrderGroup) }
}

fn query_description(service: &ScHandle) -> String {
    let (mut buffer, mut needed): (ConfigBuffer, u32) = ([0; 1024], 0);
    if unsafe { QueryServiceConfig2W(service.0, SERVICE_CONFIG_DESCRIPTION, buffer.as_mut_ptr().cast(), size_of_val(&buffer) as u32, &mut needed) } == 0 {
        return String::new();
    }

    // SAFETY: as above, for SERVICE_DESCRIPTIONW.
    let description = unsafe { &*buffer.as_ptr().cast::<SERVICE_DESCRIPTIONW>() };
    unsafe { from_wide_ptr(description.lpDescription) }
}

pub fn start(service_name: &str) -> Result<()> {
    let manager = open_manager(SC_MANAGER_CONNECT);
    let service = open_service(&manager, service_name, SERVICE_START);
    if !service.is_valid() || unsafe { StartServiceW(service.0, 0, null()) } == 0 {
        return Err(Error::last());
    }
    Ok(())
}

pub fn stop(service_name: &str) -> Result<()> {
    let manager = open_manager(SC_MANAGER_CONNECT);
    let service = open_service(&manager, service_name, SERVICE_STOP | SERVICE_QUERY_STATUS);
    let mut status: SERVICE_STATUS = unsafe { std::mem::zeroed() };
    if !service.is_valid() || unsafe { ControlService(service.0, SERVICE_CONTROL_STOP, &mut status) } == 0 {
        return Err(Error::last());
    }
    Ok(())
}

/// Stops the service, waits for it to report stopped, then starts it again.
pub fn restart(service_name: &str) -> Result<()> {
    stop(service_name)?;
    wait_for_stopped(service_name, STOP_TIMEOUT)?;
    start(service_name)
}

fn wait_for_stopped(service_name: &str, timeout: Duration) -> Result<()> {
    let manager = open_manager(SC_MANAGER_CONNECT);
    let service = open_service(&manager, service_name, SERVICE_QUERY_STATUS);
    if !service.is_valid() {
        return Ok(());
    }

    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let mut status: SERVICE_STATUS_PROCESS = unsafe { std::mem::zeroed() };
        let mut needed = 0u32;
        let ok = unsafe {
            QueryServiceStatusEx(service.0, SC_STATUS_PROCESS_INFO, (&mut status as *mut SERVICE_STATUS_PROCESS).cast(), size_of::<SERVICE_STATUS_PROCESS>() as u32, &mut needed)
        };
        if ok == 0 || status.dwCurrentState == SERVICE_STOPPED {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(250));
    }

    Err(Error::msg(format!("Service {service_name} did not stop within {} seconds.", timeout.as_secs())))
}

fn state_name(state: u32) -> &'static str {
    match state {
        1 => "Stopped",
        2 => "Start pending",
        3 => "Stop pending",
        4 => "Running",
        5 => "Continue pending",
        6 => "Pause pending",
        7 => "Paused",
        _ => "Unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_services_with_cached_configuration() {
        let mut repository = ServiceRepository::new();
        let rows = repository.list();
        assert!(rows.len() > 20);
        // The RPC endpoint mapper runs on every Windows system.
        let rpc = rows.iter().find(|row| row.name.eq_ignore_ascii_case("RpcEptMapper")).expect("RpcEptMapper");
        assert_eq!(rpc.status, "Running");
        assert!(rpc.pid > 0);
        assert!(!rpc.display_name.is_empty());
        assert!(rows.windows(2).all(|pair| cmp_ignore_case(&pair[0].display_name, &pair[1].display_name).is_le()));
        assert!(rows.iter().any(|row| !row.description.is_empty()));

        let cached = repository.config_cache.len();
        assert!(cached > 20);
        assert_eq!(repository.list().len(), rows.len());
        assert_eq!(repository.config_cache.len(), cached);
    }

    #[test]
    fn several_threads_find_what_one_does() {
        let rows = ServiceRepository::new().list();
        assert!(rows.len() / CONFIGS_PER_THREAD > 1, "too few services for a second thread");
        let manager = open_manager(SC_MANAGER_CONNECT);
        for row in rows {
            let alone = query_config(&manager, &row.name);
            // Both are empty for a service that was removed in between.
            if alone != Default::default() {
                assert_eq!((row.description, row.group), alone, "{}", row.name);
            }
        }
    }

    #[test]
    fn controlling_a_missing_service_is_an_error_not_a_panic() {
        assert!(start("FastTaskMgr-No-Such-Service").is_err());
        assert!(stop("FastTaskMgr-No-Such-Service").is_err());
        assert!(restart("FastTaskMgr-No-Such-Service").is_err());
    }
}

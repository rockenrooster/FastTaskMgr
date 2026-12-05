//! Signed-in users: Remote Desktop Services sessions with a per-session process rollup.

use std::collections::HashMap;
use std::ptr::null_mut;

use windows_sys::Win32::System::RemoteDesktop::{
    WTS_SESSION_INFOW, WTSDisconnectSession, WTSDomainName, WTSEnumerateSessionsW, WTSFreeMemory, WTSLogoffSession, WTSQuerySessionInformationW, WTSUserName,
};

use crate::proc::ProcRow;
use crate::win::from_wide_ptr;
use crate::{Error, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WtsSession {
    pub session_id: u32,
    /// `DOMAIN\user`, or just the user name when there is no domain.
    pub user_name: String,
    pub state: &'static str,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UserSessionRow {
    pub user_name: String,
    pub session_id: u32,
    pub state: &'static str,
    pub process_count: u32,
    pub cpu_percent: f64,
    pub memory: u64,
}

/// Sessions that have a user signed in.
pub fn list_sessions() -> Vec<WtsSession> {
    let mut sessions = Vec::new();
    let mut info: *mut WTS_SESSION_INFOW = null_mut();
    let mut count = 0u32;
    if unsafe { WTSEnumerateSessionsW(null_mut(), 0, 1, &mut info, &mut count) } == 0 || info.is_null() {
        return sessions;
    }

    // SAFETY: the system returned `count` entries; they are freed below.
    for entry in unsafe { std::slice::from_raw_parts(info, count as usize) } {
        let user = query_session_string(entry.SessionId, WTSUserName);
        if user.trim().is_empty() {
            continue;
        }

        let domain = query_session_string(entry.SessionId, WTSDomainName);
        sessions.push(WtsSession {
            session_id: entry.SessionId,
            user_name: if domain.trim().is_empty() { user } else { format!("{domain}\\{user}") },
            state: state_name(entry.State),
        });
    }

    unsafe { WTSFreeMemory(info.cast()) };
    sessions
}

fn query_session_string(session_id: u32, info_class: i32) -> String {
    let mut buffer: *mut u16 = null_mut();
    let mut bytes = 0u32;
    if unsafe { WTSQuerySessionInformationW(null_mut(), session_id, info_class, &mut buffer, &mut bytes) } == 0 || buffer.is_null() {
        return String::new();
    }

    let text = if bytes <= 2 { String::new() } else { unsafe { from_wide_ptr(buffer) } };
    unsafe { WTSFreeMemory(buffer.cast()) };
    text
}

pub fn disconnect(session_id: u32) -> Result<()> {
    if unsafe { WTSDisconnectSession(null_mut(), session_id, 0) } == 0 {
        return Err(Error::last());
    }
    Ok(())
}

pub fn logoff(session_id: u32) -> Result<()> {
    if unsafe { WTSLogoffSession(null_mut(), session_id, 0) } == 0 {
        return Err(Error::last());
    }
    Ok(())
}

/// One row per session with its processes' count, CPU and memory summed.
pub fn build_rows(sessions: &[WtsSession], processes: &[ProcRow]) -> Vec<UserSessionRow> {
    let mut rollup: HashMap<u32, (u32, f64, u64)> = HashMap::new();
    for process in processes {
        let entry = rollup.entry(process.session_id).or_default();
        entry.0 += 1;
        entry.1 += process.cpu_percent;
        entry.2 += process.memory;
    }

    sessions
        .iter()
        .map(|session| {
            let (process_count, cpu, memory) = rollup.get(&session.session_id).copied().unwrap_or_default();
            UserSessionRow {
                user_name: session.user_name.clone(),
                session_id: session.session_id,
                state: session.state,
                process_count,
                cpu_percent: cpu.min(100.0),
                memory,
            }
        })
        .collect()
}

fn state_name(state: i32) -> &'static str {
    match state {
        0 => "Active",
        1 => "Connected",
        2 => "Connect query",
        3 => "Shadow",
        4 => "Disconnected",
        5 => "Idle",
        6 => "Listen",
        7 => "Reset",
        8 => "Down",
        9 => "Init",
        _ => "Unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proc::{ProcessSampler, SampleOptions};

    #[test]
    fn the_current_session_is_listed_and_rolled_up() {
        let sessions = list_sessions();
        let mut sampler = ProcessSampler::new();
        let mut processes = Vec::new();
        sampler.sample(SampleOptions::default(), &mut processes);
        let rows = build_rows(&sessions, &processes);
        assert_eq!(rows.len(), sessions.len());

        // Interactive runs have a session; service-hosted test runs may not.
        let me = std::process::id();
        let my_session = processes.iter().find(|process| process.pid == me).map(|process| process.session_id).unwrap_or(0);
        if let Some(row) = rows.iter().find(|row| row.session_id == my_session) {
            assert!(row.process_count >= 1);
            assert!(row.memory > 0);
            assert!(!row.user_name.is_empty());
            assert!((0.0..=100.0).contains(&row.cpu_percent));
        }
    }

    #[test]
    fn sessions_without_processes_roll_up_to_zero() {
        let sessions = [WtsSession { session_id: 4242, user_name: "PC\\ghost".into(), state: "Disconnected" }];
        let rows = build_rows(&sessions, &[]);
        assert_eq!(rows[0].process_count, 0);
        assert_eq!(rows[0].memory, 0);
        assert_eq!(rows[0].state, "Disconnected");
    }
}

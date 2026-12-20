//! The right to change services. An administrator may look at a process of the system account,
//! but not change it without the debug privilege, which every administrator has but which is off
//! until a program turns it on.

use std::marker::PhantomData;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{ERROR_NOT_ALL_ASSIGNED, LUID};
use windows_sys::Win32::Security::{
    AdjustTokenPrivileges, ImpersonateSelf, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, RevertToSelf, SE_DEBUG_NAME, SE_PRIVILEGE_ENABLED, SecurityImpersonation, TOKEN_ADJUST_PRIVILEGES,
    TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows_sys::Win32::System::Threading::{GetCurrentThread, OpenThreadToken};

use super::{Handle, last_error};

/// While it exists, the thread that asked for it may change services. The rest of the app may
/// not: the privilege goes as far as reading any program's memory, so it is kept to where it is
/// needed. One at a time for a thread: the first to go ends the others as well.
pub struct ServiceAccess(PhantomData<*const ()>); // belongs to its thread

impl ServiceAccess {
    /// `None` without administrator rights; everything else works as before then.
    pub fn for_this_thread() -> Option<ServiceAccess> {
        unsafe {
            // Gives the thread a token of its own, a copy of the app's.
            if ImpersonateSelf(SecurityImpersonation) == 0 {
                return None;
            }
            let access = ServiceAccess(PhantomData); // from here on, dropping it goes back
            let mut token = null_mut();
            if OpenThreadToken(GetCurrentThread(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, 1, &mut token) == 0 {
                return None;
            }
            let token = Handle::new(token);
            let mut privilege = LUID { LowPart: 0, HighPart: 0 };
            if LookupPrivilegeValueW(null(), SE_DEBUG_NAME, &mut privilege) == 0 {
                return None;
            }
            let wanted = TOKEN_PRIVILEGES { PrivilegeCount: 1, Privileges: [LUID_AND_ATTRIBUTES { Luid: privilege, Attributes: SE_PRIVILEGE_ENABLED }] };
            // It also "succeeds" for an account that does not have the privilege.
            (AdjustTokenPrivileges(token.raw(), 0, &wanted, 0, null_mut(), null_mut()) != 0 && last_error() != ERROR_NOT_ALL_ASSIGNED).then_some(access)
        }
    }
}

impl Drop for ServiceAccess {
    fn drop(&mut self) {
        unsafe { RevertToSelf() };
    }
}

/// Off is how programs start, except from PowerShell, which turns it on for all it starts.
#[cfg(test)]
pub(crate) fn turn_off_for_tests() {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    let mut token = null_mut();
    let mut privilege = LUID { LowPart: 0, HighPart: 0 };
    unsafe {
        assert_ne!(OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token), 0);
        let token = Handle::new(token);
        assert_ne!(LookupPrivilegeValueW(null(), SE_DEBUG_NAME, &mut privilege), 0);
        let off = TOKEN_PRIVILEGES { PrivilegeCount: 1, Privileges: [LUID_AND_ATTRIBUTES { Luid: privilege, Attributes: 0 }] };
        assert_ne!(AdjustTokenPrivileges(token.raw(), 0, &off, 0, null_mut(), null_mut()), 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win::shell::is_administrator;

    /// Whether this thread has a token of its own.
    fn has_own_token() -> bool {
        let mut token = null_mut();
        let opened = unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut token) } != 0;
        drop(Handle::new(token));
        opened
    }

    #[test]
    fn only_this_thread_gets_it_and_only_for_a_while() {
        assert!(!has_own_token());
        let access = ServiceAccess::for_this_thread();
        assert_eq!(access.is_some(), is_administrator());
        assert_eq!(has_own_token(), access.is_some(), "without the privilege, nothing is left behind");
        assert!(!std::thread::spawn(has_own_token).join().expect("thread"));
        drop(access);
        assert!(!has_own_token());
    }
}

//! Scheduled tasks by name, through the Task Scheduler's COM interfaces. A definition is handed
//! over in memory and never through a file: this runs elevated, and a file in a folder that other
//! programs can write to could be swapped before it is read.

use std::ffi::c_void;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{S_OK, SysAllocString, SysFreeString};
use windows_sys::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows_sys::core::{GUID, HRESULT};

use super::shell::{ComPtr, UnknownVtbl, ensure_com};
use super::{error_message, from_wide_ptr, to_wide};
use crate::{Error, Result};

const CLSID_TASK_SCHEDULER: GUID = GUID::from_u128(0x0f87369f_a4e5_4cfc_bd3e_73e6154572dd);
const IID_TASK_SERVICE: GUID = GUID::from_u128(0x2faba4c7_4da9_4013_9697_20cc3fd40f85);

const TASK_VALIDATE_ONLY: i32 = 1;
const TASK_CREATE_OR_UPDATE: i32 = 6;
const TASK_LOGON_INTERACTIVE_TOKEN: i32 = 3;
#[cfg(test)]
const TASK_LOGON_SERVICE_ACCOUNT: i32 = 5;
const ERROR_FILE_NOT_FOUND: u32 = 2;

/// A VARIANT holding nothing, the only kind passed here.
#[repr(C)]
#[derive(Clone, Copy)]
struct EmptyVariant([u64; 3]);

const EMPTY: EmptyVariant = EmptyVariant([0; 3]);

// The methods before the ones used here only keep their places. Every interface starts with
// IUnknown (3 methods) and IDispatch (4).
#[repr(C)]
struct TaskServiceVtbl {
    unknown: UnknownVtbl,
    dispatch: [usize; 4],
    get_folder: unsafe extern "system" fn(*mut c_void, *const u16, *mut *mut c_void) -> HRESULT,
    get_running_tasks: usize,
    new_task: usize,
    connect: unsafe extern "system" fn(*mut c_void, EmptyVariant, EmptyVariant, EmptyVariant, EmptyVariant) -> HRESULT,
}

#[repr(C)]
struct TaskFolderVtbl {
    unknown: UnknownVtbl,
    dispatch: [usize; 4],
    name_to_delete_folder: [usize; 6],
    get_task: unsafe extern "system" fn(*mut c_void, *const u16, *mut *mut c_void) -> HRESULT,
    get_tasks: usize,
    delete_task: unsafe extern "system" fn(*mut c_void, *const u16, i32) -> HRESULT,
    #[allow(clippy::type_complexity)]
    register_task: unsafe extern "system" fn(*mut c_void, *const u16, *const u16, i32, EmptyVariant, EmptyVariant, i32, EmptyVariant, *mut *mut c_void) -> HRESULT,
}

#[repr(C)]
struct RegisteredTaskVtbl {
    unknown: UnknownVtbl,
    dispatch: [usize; 4],
    name_to_definition: [usize; 13],
    get_xml: unsafe extern "system" fn(*mut c_void, *mut *mut u16) -> HRESULT,
}

/// A COM string, freed on drop.
struct Bstr(*mut u16);

impl Bstr {
    fn new(text: &str) -> Bstr {
        Bstr(unsafe { SysAllocString(to_wide(text).as_ptr()) } as *mut u16)
    }
}

impl Drop for Bstr {
    fn drop(&mut self) {
        unsafe { SysFreeString(self.0) };
    }
}

fn check(status: HRESULT) -> Result<()> {
    if status >= 0 {
        return Ok(());
    }
    // Most are Win32 errors in COM clothing; unwrapped, "access denied" is recognized as such.
    let code = status as u32;
    Err(if code >> 16 == 0x8007 { Error::win32(code & 0xFFFF) } else { Error { code, message: error_message(code) } })
}

/// The folder at the top, where programs put their own tasks.
fn root_folder() -> Result<ComPtr> {
    ensure_com();
    let (mut service, mut folder) = (ComPtr(null_mut()), ComPtr(null_mut()));
    // SAFETY: the interfaces have these methods in this order (taskschd.h).
    unsafe {
        check(CoCreateInstance(&CLSID_TASK_SCHEDULER, null_mut(), CLSCTX_INPROC_SERVER, &IID_TASK_SERVICE, &mut service.0))?;
        check((service.vtbl::<TaskServiceVtbl>().connect)(service.0, EMPTY, EMPTY, EMPTY, EMPTY))?;
        check((service.vtbl::<TaskServiceVtbl>().get_folder)(service.0, Bstr::new("\\").0, &mut folder.0))?;
    }
    Ok(folder)
}

/// The task's definition as XML; an error when there is no such task or it may not be read.
pub fn definition(name: &str) -> Result<String> {
    let folder = root_folder()?;
    let mut task = ComPtr(null_mut());
    let mut xml = Bstr(null_mut());
    unsafe {
        check((folder.vtbl::<TaskFolderVtbl>().get_task)(folder.0, Bstr::new(name).0, &mut task.0))?;
        check((task.vtbl::<RegisteredTaskVtbl>().get_xml)(task.0, &mut xml.0))?;
        Ok(from_wide_ptr(xml.0))
    }
}

/// Creates the task, or replaces it. It runs in the session of the user the definition names.
pub fn register(name: &str, xml: &str) -> Result<()> {
    submit(name, xml, TASK_CREATE_OR_UPDATE, TASK_LOGON_INTERACTIVE_TOKEN)
}

/// For a task that runs as the system account.
#[cfg(test)]
pub(crate) fn register_as_system(name: &str, xml: &str) -> Result<()> {
    submit(name, xml, TASK_CREATE_OR_UPDATE, TASK_LOGON_SERVICE_ACCOUNT)
}

/// Whether the Task Scheduler accepts this definition; creates nothing.
pub fn validate(xml: &str) -> Result<()> {
    submit("", xml, TASK_VALIDATE_ONLY, TASK_LOGON_INTERACTIVE_TOKEN)
}

fn submit(name: &str, xml: &str, flags: i32, logon: i32) -> Result<()> {
    let folder = root_folder()?;
    let mut task = ComPtr(null_mut());
    unsafe {
        check((folder.vtbl::<TaskFolderVtbl>().register_task)(
            folder.0,
            Bstr::new(name).0,
            Bstr::new(xml).0,
            flags,
            EMPTY,
            EMPTY,
            logon,
            EMPTY,
            &mut task.0,
        ))
    }
}

/// Deletes the task. One that does not exist is not an error.
pub fn delete(name: &str) -> Result<()> {
    let folder = root_folder()?;
    match check(unsafe { (folder.vtbl::<TaskFolderVtbl>().delete_task)(folder.0, Bstr::new(name).0, 0) }) {
        Err(error) if error.code == ERROR_FILE_NOT_FOUND => Ok(()),
        result => result,
    }
}

const _: () = assert!(S_OK == 0 && size_of::<EmptyVariant>() == 24);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_task_that_comes_with_windows() {
        // Present on every Windows, and readable without elevation.
        let xml = definition(r"Microsoft\Windows\Time Synchronization\SynchronizeTime").expect("definition");
        assert!(xml.contains("<Task ") && xml.contains("</Task>"), "{xml}");
    }

    #[test]
    fn a_missing_task_is_reported_as_missing() {
        assert_eq!(definition("FastTaskMgr no such task").expect_err("missing").code, ERROR_FILE_NOT_FOUND);
        assert_eq!(delete("FastTaskMgr no such task"), Ok(()));
    }

    #[test]
    fn a_broken_definition_is_refused() {
        assert!(register("FastTaskMgr broken", "<Task").is_err());
        assert!(validate("<Task").is_err());
    }

    #[test]
    fn a_task_comes_and_goes() {
        // Without a trigger it never runs, and needs no administrator to create.
        let xml = r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <Actions><Exec><Command>cmd.exe</Command><Arguments>/c rem FastTaskMgr test</Arguments></Exec></Actions>
</Task>"#;
        let name = format!("FastTaskMgrRust test {}", std::process::id());
        validate(xml).expect("valid");
        assert!(definition(&name).is_err(), "validating creates nothing");
        register(&name, xml).expect("create");
        assert!(definition(&name).is_ok_and(|xml| xml.contains("rem FastTaskMgr test")));
        register(&name, &xml.replace("rem", "echo")).expect("replace");
        assert!(definition(&name).is_ok_and(|xml| xml.contains("echo FastTaskMgr test")));
        delete(&name).expect("delete");
        assert_eq!(definition(&name).expect_err("gone").code, ERROR_FILE_NOT_FOUND);
    }
}

//! The program file of a process that cannot be opened. Without administrator rights those are
//! the services, Windows' own processes and whatever runs as administrator: a quarter of them all.
//! Windows still says which file each was started from, but as a path below a device
//! (`\Device\HarddiskVolume3\Windows\System32\lsass.exe`), which nothing else understands.

use std::time::{Duration, Instant};

use windows_sys::Wdk::System::SystemInformation::NtQuerySystemInformation;
use windows_sys::Win32::Foundation::UNICODE_STRING;
use windows_sys::Win32::Storage::FileSystem::QueryDosDeviceW;

use super::{from_wide, from_wide_nul, to_wide};

const SYSTEM_PROCESS_ID_INFORMATION: i32 = 88;
/// Drives can be added while the app runs, but looking for new ones over and over is no use.
const LOOK_AGAIN: Duration = Duration::from_secs(30);

#[repr(C)]
struct ProcessIdInformation {
    pid: usize,
    name: UNICODE_STRING,
}

/// The devices behind the drive letters.
#[derive(Default)]
pub struct DevicePaths {
    /// ("C:", `\Device\HarddiskVolume3`)
    drives: Vec<(String, String)>,
    read: Option<Instant>,
}

impl DevicePaths {
    /// `None` when there is no such process, or no program file with a drive letter behind it.
    pub fn program_of(&mut self, pid: u32) -> Option<String> {
        let path = device_path_of(pid).filter(|path| path.starts_with(r"\Device\"))?;
        self.to_drive(&path).or_else(|| {
            if self.read.is_some_and(|at| at.elapsed() < LOOK_AGAIN) {
                return None;
            }
            self.read = Some(Instant::now());
            self.drives = read_drives();
            self.to_drive(&path)
        })
    }

    fn to_drive(&self, path: &str) -> Option<String> {
        // Also not the volume whose number only starts with the same digits.
        let below = |device: &str| path.get(..device.len()).is_some_and(|start| start.eq_ignore_ascii_case(device)) && path[device.len()..].starts_with('\\');
        let share = path.strip_prefix(r"\Device\Mup\").map(|rest| format!(r"\\{rest}"));
        share.or_else(|| self.drives.iter().find(|(_, device)| below(device)).map(|(letter, device)| format!("{letter}{}", &path[device.len()..])))
    }
}

fn device_path_of(pid: u32) -> Option<String> {
    let mut buffer = [0u16; 1024];
    let name = UNICODE_STRING { Length: 0, MaximumLength: size_of_val(&buffer) as u16, Buffer: buffer.as_mut_ptr() };
    let mut request = ProcessIdInformation { pid: pid as usize, name };
    let size = size_of::<ProcessIdInformation>() as u32;
    let status = unsafe { NtQuerySystemInformation(SYSTEM_PROCESS_ID_INFORMATION, (&raw mut request).cast(), size, std::ptr::null_mut()) };
    // A path that does not fit is refused. Programs are not started from such depths.
    let length = (request.name.Length / 2) as usize;
    (status >= 0 && length > 0).then(|| from_wide(&buffer[..length.min(buffer.len())]))
}

fn read_drives() -> Vec<(String, String)> {
    ('A'..='Z')
        .filter_map(|letter| {
            let letter = format!("{letter}:");
            let mut device = [0u16; 512];
            let length = unsafe { QueryDosDeviceW(to_wide(&letter).as_ptr(), device.as_mut_ptr(), device.len() as u32) };
            // One that stands for a folder ("subst") starts with \??\ instead.
            (length > 0).then(|| from_wide_nul(&device)).filter(|device| device.starts_with(r"\Device\")).map(|device| (letter, device))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn devices_become_drive_letters() {
        let drives = [("D:", r"\Device\HarddiskVolume1"), ("C:", r"\Device\HarddiskVolume12")];
        let paths = DevicePaths { drives: drives.map(|(letter, device)| (letter.into(), device.into())).into(), read: None };
        assert_eq!(paths.to_drive(r"\Device\HarddiskVolume12\Windows\lsass.exe").as_deref(), Some(r"C:\Windows\lsass.exe"));
        assert_eq!(paths.to_drive(r"\device\harddiskvolume1\a.exe").as_deref(), Some(r"D:\a.exe"));
        assert_eq!(paths.to_drive(r"\Device\Mup\server\share\a.exe").as_deref(), Some(r"\\server\share\a.exe"));
        assert_eq!(paths.to_drive(r"\Device\HarddiskVolume2\a.exe"), None);
        assert_eq!(paths.to_drive(r"\Device\HarddiskVolumeÄ\a.exe"), None);
    }

    #[test]
    fn windows_names_programs_that_cannot_be_opened() {
        let mut paths = DevicePaths::default();
        let own = paths.program_of(std::process::id()).expect("own path");
        assert!(own.eq_ignore_ascii_case(&std::env::current_exe().expect("exe").to_string_lossy()), "{own}");
        // The System process has no program file, and this PID nobody can have.
        assert_eq!((paths.program_of(4), paths.program_of(3)), (None, None));
    }
}

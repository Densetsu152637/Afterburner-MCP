//! Finds the installed Afterburner and starts it with `-ProfileN`, the only
//! argument this server ever passes. The start asks for administrator rights,
//! so Windows asks the user for approval. The rest is up to Afterburner.

use crate::profile_file::Slot;
use std::fmt;
#[cfg(windows)]
use std::path::{Component, Prefix};
use std::path::{Path, PathBuf};

const EXE_NAME: &str = "MSIAfterburner.exe";
/// The shell verb that asks for administrator rights. Afterburner's manifest asks
/// too, but a compatibility setting of the user can switch that off.
const ELEVATE: &str = "runas";
/// `DRIVE_FIXED`: a local disk, not a network or removable drive.
#[cfg(windows)]
const DRIVE_FIXED: u32 = 3;

/// Why the installed Afterburner could not be found.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))]
pub enum InstallError {
    /// The installer's registry entry could not be read; carries the Win32 error code.
    NotInstalled(u32),
    /// The registry entry is not a plain path to Afterburner on a local drive.
    BadInstallPath(PathBuf),
    /// The registry entry names a file that is not there.
    Missing(PathBuf),
    /// Not supported on this platform.
    #[cfg(not(windows))]
    Unsupported,
}

impl fmt::Display for InstallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotInstalled(code) => write!(
                f,
                "Afterburner's install location is not in the registry (Windows error {code}); reinstall MSI Afterburner with its installer"
            ),
            Self::BadInstallPath(path) => write!(
                f,
                "the registry's Afterburner install path is not a plain path to {EXE_NAME} on a local drive: {}",
                path.display()
            ),
            Self::Missing(path) => write!(
                f,
                "the registry names an Afterburner that is not there: {}",
                path.display()
            ),
            #[cfg(not(windows))]
            Self::Unsupported => write!(f, "MSI Afterburner exists only on Windows"),
        }
    }
}

impl std::error::Error for InstallError {}

/// What to start, in the program's own folder.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))]
pub struct Launch {
    pub program: PathBuf,
    pub arguments: String,
    /// The shell verb; `None` for the default one.
    pub verb: Option<&'static str>,
}

impl Launch {
    /// The start that asks Afterburner to load `slot`.
    #[must_use]
    pub fn profile(exe: &Path, slot: Slot) -> Self {
        Self {
            program: exe.to_path_buf(),
            arguments: format!("-Profile{}", slot.number()),
            verb: Some(ELEVATE),
        }
    }
}

/// How far a start got, as Windows reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))]
pub enum Outcome {
    /// Windows allowed the start and the process runs.
    Running,
    /// The process ended, with this exit code if Windows gave it.
    Exited(Option<u32>),
    /// The user declined the prompt, or it closed unanswered.
    Declined,
    /// Windows could not start the program.
    Failed(String),
}

/// A plain path on a drive letter: no network or device prefix, no `..`.
#[cfg(windows)]
fn is_plain(path: &Path) -> bool {
    let mut parts = path.components();
    let on_drive = matches!(
        parts.next(),
        Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_))
    );
    on_drive
        && parts.next() == Some(Component::RootDir)
        && parts.all(|part| matches!(part, Component::Normal(_)))
}

/// Accepts only an existing file with Afterburner's name on a local drive.
/// `drive_type` gives the Windows type of the drive that holds the path.
#[cfg(windows)]
fn checked_exe(path: PathBuf, drive_type: impl Fn(&Path) -> u32) -> Result<PathBuf, InstallError> {
    let named = path
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case(EXE_NAME));
    if !named || !is_plain(&path) || drive_type(&path) != DRIVE_FIXED {
        return Err(InstallError::BadInstallPath(path));
    }
    if path.is_file() {
        Ok(path)
    } else {
        Err(InstallError::Missing(path))
    }
}

/// The installed executable, from the machine-wide key the installer writes.
/// Only administrators can change that key.
#[cfg(windows)]
pub fn installed_exe() -> Result<PathBuf, InstallError> {
    windows::install_path().and_then(|path| checked_exe(path, windows::drive_type))
}

/// The installed executable.
#[cfg(not(windows))]
pub fn installed_exe() -> Result<PathBuf, InstallError> {
    Err(InstallError::Unsupported)
}

/// Starts the program and reports each step. Blocks until the user has answered
/// Windows' prompt, if it shows one, so call it on a thread of its own.
#[cfg(windows)]
pub fn start(launch: &Launch, report: &dyn Fn(Outcome)) {
    windows::start(launch, report);
}

/// Starts the program and reports each step.
#[cfg(not(windows))]
pub fn start(_launch: &Launch, report: &dyn Fn(Outcome)) {
    report(Outcome::Failed(InstallError::Unsupported.to_string()));
}

#[cfg(windows)]
mod windows {
    use super::{InstallError, Launch, Outcome};
    use crate::win::{wide, Handle};
    use std::ffi::{c_void, OsString};
    use std::io;
    use std::os::windows::ffi::OsStringExt;
    use std::path::{Path, PathBuf};
    use windows_sys::Win32::Foundation::{
        GetLastError, ERROR_CANCELLED, ERROR_SUCCESS, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
    use windows_sys::Win32::System::Com::{
        CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
    };
    use windows_sys::Win32::System::Registry::{
        RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6432KEY,
    };
    use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
    use windows_sys::Win32::UI::Shell::{
        ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS,
        SHELLEXECUTEINFOW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    /// Longest path Windows supports, in UTF-16 units.
    const MAX_UNITS: usize = 32_768;
    /// How long to watch the started process for its exit.
    const EXIT_WAIT_MS: u32 = 10_000;

    pub(super) fn install_path() -> Result<PathBuf, InstallError> {
        let (key, value) = (wide("SOFTWARE\\MSI\\Afterburner"), wide("InstallPath"));
        let mut buf = vec![0u16; MAX_UNITS];
        let mut bytes = u32::try_from(buf.len() * 2).unwrap_or(u32::MAX);
        // SAFETY: key and value are NUL-terminated UTF-16 strings that outlive the
        // call; buf is writable for `bytes` bytes, and the call writes no more.
        let code = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                key.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_SZ | RRF_SUBKEY_WOW6432KEY,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast::<c_void>(),
                &mut bytes,
            )
        };
        if code != ERROR_SUCCESS {
            return Err(InstallError::NotInstalled(code));
        }
        let len = buf.iter().position(|&u| u == 0).unwrap_or(buf.len());
        Ok(PathBuf::from(OsString::from_wide(&buf[..len])))
    }

    /// The Windows type of the drive that holds an absolute path.
    pub(super) fn drive_type(path: &Path) -> u32 {
        let root = wide(path.ancestors().last().unwrap_or(path));
        // SAFETY: root is a NUL-terminated UTF-16 string that outlives the call.
        unsafe { GetDriveTypeW(root.as_ptr()) }
    }

    /// COM on this thread, which shell extensions may need; undone on drop.
    struct Com {
        initialised: bool,
    }

    impl Com {
        fn new() -> Self {
            let mode = COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE;
            // SAFETY: the reserved pointer must be null; drop balances a success.
            let result = unsafe { CoInitializeEx(std::ptr::null(), mode as u32) };
            Self {
                initialised: result >= 0,
            }
        }
    }

    impl Drop for Com {
        fn drop(&mut self) {
            if self.initialised {
                // SAFETY: balances the successful CoInitializeEx on this thread.
                unsafe { CoUninitialize() };
            }
        }
    }

    /// Waits for the exit. `None` when it still runs or can't be watched.
    fn exit(process: &Handle) -> Option<Outcome> {
        // SAFETY: process holds an open process handle.
        if unsafe { WaitForSingleObject(process.raw(), EXIT_WAIT_MS) } != WAIT_OBJECT_0 {
            return None;
        }
        let mut code = 0u32;
        // SAFETY: process holds an open process handle and code is writable.
        let known = unsafe { GetExitCodeProcess(process.raw(), &mut code) } != 0;
        Some(Outcome::Exited(known.then_some(code)))
    }

    /// Opens the program with the launch's verb. `Ok(None)` when it
    /// started but Windows gave no process handle.
    fn open(launch: &Launch) -> Result<Option<Handle>, Outcome> {
        let program = wide(&launch.program);
        let arguments = wide(&launch.arguments);
        let folder = launch.program.parent().map(wide);
        let verb = launch.verb.map(wide);
        // SAFETY: SHELLEXECUTEINFOW is plain data; all-zero is a valid value.
        let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
        info.cbSize = u32::try_from(std::mem::size_of::<SHELLEXECUTEINFOW>()).unwrap_or(0);
        // NO_UI turns off error boxes, not the administrator prompt. NOASYNC: this
        // thread has no message loop and may end right after the call.
        info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI;
        info.lpVerb = verb.as_ref().map_or(std::ptr::null(), |v| v.as_ptr());
        info.lpFile = program.as_ptr();
        info.lpParameters = arguments.as_ptr();
        info.lpDirectory = folder.as_ref().map_or(std::ptr::null(), |f| f.as_ptr());
        info.nShow = SW_SHOWNORMAL;
        // SAFETY: info is fully initialised, and its strings are NUL-terminated and
        // outlive the call.
        if unsafe { ShellExecuteExW(&mut info) } == 0 {
            // SAFETY: GetLastError has no preconditions.
            return Err(match unsafe { GetLastError() } {
                ERROR_CANCELLED => Outcome::Declined,
                code => Outcome::Failed(io::Error::from_raw_os_error(code as i32).to_string()),
            });
        }
        // SAFETY: with SEE_MASK_NOCLOSEPROCESS a non-null handle is open and ours.
        Ok((!info.hProcess.is_null()).then(|| unsafe { Handle::from_raw(info.hProcess) }))
    }

    pub(super) fn start(launch: &Launch, report: &dyn Fn(Outcome)) {
        let _com = Com::new();
        match open(launch) {
            Err(outcome) => report(outcome),
            Ok(process) => {
                report(Outcome::Running);
                if let Some(exited) = process.as_ref().and_then(exit) {
                    report(exited);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    const FOLDER: &str = r"C:\Tools\Afterburner";
    #[cfg(not(windows))]
    const FOLDER: &str = "/tools/afterburner";

    #[test]
    fn a_profile_launch_is_elevated_with_one_profile_argument() {
        let exe = Path::new(FOLDER).join(EXE_NAME);
        for slot in Slot::all() {
            let launch = Launch::profile(&exe, slot);
            assert_eq!(launch.program, exe);
            assert_eq!(launch.arguments, format!("-Profile{}", slot.number()));
            assert_eq!(launch.verb, Some("runas"));
        }
    }

    #[cfg(windows)]
    #[test]
    fn install_path_must_be_a_plain_local_path_to_afterburner() {
        for bad in [
            EXE_NAME,
            "",
            r"C:MSIAfterburner.exe",
            r"\Tools\MSIAfterburner.exe",
            r"C:\Tools\other.exe",
            r"C:\Tools\MSIAfterburner.exe:stream",
            r"C:\Tools\..\Other\MSIAfterburner.exe",
            r"\\server\share\MSIAfterburner.exe",
            r"\\?\C:\Tools\MSIAfterburner.exe",
            r"\\.\C:\Tools\MSIAfterburner.exe",
        ] {
            assert_eq!(
                checked_exe(bad.into(), |_| DRIVE_FIXED),
                Err(InstallError::BadInstallPath(bad.into()))
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn install_path_must_exist_on_a_local_disk() {
        let folder =
            std::env::temp_dir().join(format!("afterburner-mcp-test-{}", std::process::id()));
        // An empty file: it could not run, and nothing here starts it.
        let exe = folder.join("msiafterburner.EXE");
        std::fs::create_dir_all(&folder).expect("folder");
        std::fs::write(&exe, b"").expect("file");
        let present = checked_exe(exe.clone(), windows::drive_type);
        // Unknown, no root, removable, network, CD and RAM disk.
        let elsewhere = [0, 1, 2, 4, 5, 6].map(|kind| checked_exe(exe.clone(), |_| kind));
        std::fs::remove_dir_all(&folder).expect("clean up");
        assert_eq!(present, Ok(exe.clone()));
        for refused in elsewhere {
            assert_eq!(refused, Err(InstallError::BadInstallPath(exe.clone())));
        }
        assert_eq!(
            checked_exe(exe.clone(), windows::drive_type),
            Err(InstallError::Missing(exe))
        );
    }

    /// Runs the real shell call, never with the verb that shows a prompt.
    /// `program` must not need elevation.
    #[cfg(windows)]
    fn outcomes(program: PathBuf) -> Vec<Outcome> {
        let seen = std::cell::RefCell::new(Vec::new());
        let launch = Launch {
            program,
            arguments: String::new(),
            verb: None,
        };
        assert_ne!(launch.verb, Some(ELEVATE), "a test must not show a prompt");
        start(&launch, &|outcome| seen.borrow_mut().push(outcome));
        seen.into_inner()
    }

    #[cfg(windows)]
    fn system_folder() -> PathBuf {
        PathBuf::from(std::env::var_os("SystemRoot").expect("SystemRoot")).join("System32")
    }

    #[cfg(windows)]
    #[test]
    fn a_started_program_is_reported_running_then_exited() {
        // Without arguments rundll32 does nothing, shows nothing and ends.
        let seen = outcomes(system_folder().join("rundll32.exe"));
        assert_eq!(seen.first(), Some(&Outcome::Running));
        assert!(
            matches!(seen.last(), Some(Outcome::Exited(Some(_)))),
            "{seen:?}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_missing_program_is_reported_failed() {
        let seen = outcomes(system_folder().join("afterburner-mcp-no-such-program.exe"));
        assert!(matches!(seen[..], [Outcome::Failed(_)]), "{seen:?}");
    }
}

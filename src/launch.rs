//! Finds the installed Afterburner and starts it with `-ProfileN`, the only
//! argument this server ever passes. Afterburner itself does the rest.

use crate::profile_file::Slot;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const EXE_NAME: &str = "MSIAfterburner.exe";
/// `ERROR_ELEVATION_REQUIRED`: the program's manifest asks for administrator rights.
const ELEVATION_REQUIRED: i32 = 740;
/// How long to wait for the started process to hand over and exit.
const EXIT_WAIT: Duration = Duration::from_secs(3);
const EXIT_POLL: Duration = Duration::from_millis(50);

/// Why Afterburner could not be found or started. Nothing was changed.
#[derive(Debug)]
#[cfg_attr(not(windows), allow(dead_code))]
pub enum LaunchError {
    /// The installer's registry entry could not be read; carries the Win32 error code.
    NotInstalled(u32),
    /// The registry entry does not name an absolute path to Afterburner.
    BadInstallPath(PathBuf),
    /// Windows wants administrator rights that this server does not have.
    NeedsElevation,
    /// Windows refused to start the program for another reason.
    Start(io::Error),
    /// Not supported on this platform.
    #[cfg(not(windows))]
    Unsupported,
}

impl fmt::Display for LaunchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotInstalled(code) => write!(
                f,
                "Afterburner's install location is not in the registry (Windows error {code}); reinstall MSI Afterburner with its installer"
            ),
            Self::BadInstallPath(path) => write!(
                f,
                "the registry's Afterburner install path is not {EXE_NAME}: {}",
                path.display()
            ),
            Self::NeedsElevation => write!(
                f,
                "Windows requires administrator rights to start {EXE_NAME}, and this server does not have them, so no profile was loaded. Ask the user to load the slot in Afterburner itself (profile button and Apply, tray menu or hotkey). Running the MCP client as administrator lets this server start it, but gives every tool in that client administrator rights"
            ),
            Self::Start(err) => write!(f, "could not start {EXE_NAME}: {err}"),
            #[cfg(not(windows))]
            Self::Unsupported => write!(f, "MSI Afterburner exists only on Windows"),
        }
    }
}

impl std::error::Error for LaunchError {}

/// What became of the started process within the wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Started {
    Exited(Option<i32>),
    StillRunning,
}

/// Accepts only an absolute path to a file with Afterburner's name.
#[cfg_attr(not(windows), allow(dead_code))]
fn checked_exe(path: PathBuf) -> Result<PathBuf, LaunchError> {
    let named = path
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case(EXE_NAME));
    if path.is_absolute() && named {
        Ok(path)
    } else {
        Err(LaunchError::BadInstallPath(path))
    }
}

/// The command that asks Afterburner to load `slot`. Its streams are closed:
/// this server's stdout carries the protocol.
#[must_use]
pub fn command(exe: &Path, slot: Slot) -> Command {
    let mut command = Command::new(exe);
    command
        .arg(format!("-Profile{}", slot.number()))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(folder) = exe.parent() {
        command.current_dir(folder);
    }
    command
}

fn start_error(err: io::Error) -> LaunchError {
    if err.raw_os_error() == Some(ELEVATION_REQUIRED) {
        LaunchError::NeedsElevation
    } else {
        LaunchError::Start(err)
    }
}

/// Starts the command and waits briefly for it to exit. A process that stays is
/// left alone: it may be Afterburner itself.
pub fn start(mut command: Command) -> Result<Started, LaunchError> {
    let mut child = command.spawn().map_err(start_error)?;
    let deadline = Instant::now() + EXIT_WAIT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(Started::Exited(status.code())),
            Ok(None) if Instant::now() < deadline => thread::sleep(EXIT_POLL),
            // It was started, so a failed wait must not read as "nothing happened".
            Ok(None) | Err(_) => return Ok(Started::StillRunning),
        }
    }
}

/// The installed executable, from the machine-wide key the installer writes.
/// Only administrators can change that key.
#[cfg(windows)]
pub fn installed_exe() -> Result<PathBuf, LaunchError> {
    windows::install_path().and_then(checked_exe)
}

/// The installed executable.
#[cfg(not(windows))]
pub fn installed_exe() -> Result<PathBuf, LaunchError> {
    Err(LaunchError::Unsupported)
}

#[cfg(windows)]
mod windows {
    use super::LaunchError;
    use std::ffi::{c_void, OsString};
    use std::os::windows::ffi::OsStringExt;
    use std::path::PathBuf;
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6432KEY,
    };

    /// Longest path Windows supports, in UTF-16 units.
    const MAX_UNITS: usize = 32_768;

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub(super) fn install_path() -> Result<PathBuf, LaunchError> {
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
            return Err(LaunchError::NotInstalled(code));
        }
        let len = buf.iter().position(|&u| u == 0).unwrap_or(buf.len());
        Ok(PathBuf::from(OsString::from_wide(&buf[..len])))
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
    fn command_is_the_executable_with_one_profile_argument() {
        let exe = Path::new(FOLDER).join(EXE_NAME);
        for slot in Slot::all() {
            let command = command(&exe, slot);
            let args: Vec<_> = command.get_args().collect();
            assert_eq!(command.get_program(), exe.as_os_str());
            assert_eq!(args, [format!("-Profile{}", slot.number()).as_str()]);
            assert_eq!(command.get_current_dir(), Some(Path::new(FOLDER)));
        }
    }

    #[test]
    fn install_path_must_be_absolute_and_afterburner() {
        let good = Path::new(FOLDER).join("msiafterburner.EXE");
        assert_eq!(checked_exe(good.clone()).expect("accepted"), good);
        for bad in [
            PathBuf::from(EXE_NAME),
            Path::new(FOLDER).join("other.exe"),
            PathBuf::new(),
        ] {
            assert!(matches!(
                checked_exe(bad),
                Err(LaunchError::BadInstallPath(_))
            ));
        }
    }

    #[test]
    fn elevation_is_told_apart_from_other_failures() {
        let elevation = start_error(io::Error::from_raw_os_error(ELEVATION_REQUIRED));
        assert!(matches!(elevation, LaunchError::NeedsElevation));
        let text = elevation.to_string();
        assert!(text.contains("administrator") && text.contains("no profile was loaded"));
        let missing = start_error(io::Error::from(io::ErrorKind::NotFound));
        assert!(matches!(missing, LaunchError::Start(_)));
    }

    #[test]
    fn starting_a_missing_program_is_an_error() {
        let folder = std::env::temp_dir();
        let missing = Command::new(folder.join("afterburner-mcp-no-such-program.exe"));
        assert!(matches!(start(missing), Err(LaunchError::Start(_))));
    }
}

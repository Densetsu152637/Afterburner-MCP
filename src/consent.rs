//! Whether Windows will ask the user before Afterburner starts. Without that
//! question a tool call alone would change the hardware, so it is refused.

use std::fmt;

/// Why no administrator prompt is expected.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))]
pub enum NoPrompt {
    /// This server already has administrator rights, so Windows won't ask.
    Elevated,
    /// User Account Control is off.
    UacOff,
    /// The policy raises administrators without asking.
    SilentPolicy,
    /// One of the facts could not be read or has an unknown value.
    Unknown(String),
}

impl fmt::Display for NoPrompt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "no profile was requested, because Windows would not ask the user for approval: "
        )?;
        match self {
            Self::Elevated => write!(
                f,
                "this server runs with administrator rights; start the MCP client without them"
            ),
            Self::UacOff => write!(f, "User Account Control is off"),
            Self::SilentPolicy => write!(
                f,
                "the User Account Control policy is set to elevate without prompting"
            ),
            Self::Unknown(what) => write!(f, "this could not be ruled out: {what}"),
        }?;
        write!(f, ". The user can load the slot in Afterburner itself")
    }
}

impl std::error::Error for NoPrompt {}

/// What decides whether Windows asks; each value or why it could not be read.
#[derive(Debug, Clone)]
#[cfg_attr(not(windows), allow(dead_code))]
struct Facts {
    elevated: Result<bool, String>,
    /// `EnableLUA`: 0 turns User Account Control off.
    enable_lua: Result<u32, String>,
    /// `ConsentPromptBehaviorAdmin`: 0 elevates silently, 1 to 5 ask.
    admin_behaviour: Result<u32, String>,
}

#[cfg_attr(not(windows), allow(dead_code))]
fn judge(facts: Facts) -> Result<(), NoPrompt> {
    if facts.elevated.map_err(NoPrompt::Unknown)? {
        return Err(NoPrompt::Elevated);
    }
    match facts.enable_lua.map_err(NoPrompt::Unknown)? {
        0 => return Err(NoPrompt::UacOff),
        1 => {}
        other => return Err(NoPrompt::Unknown(format!("EnableLUA is {other}"))),
    }
    match facts.admin_behaviour.map_err(NoPrompt::Unknown)? {
        0 => Err(NoPrompt::SilentPolicy),
        1..=5 => Ok(()),
        other => Err(NoPrompt::Unknown(format!(
            "ConsentPromptBehaviorAdmin is {other}"
        ))),
    }
}

/// `Ok` when Windows is expected to ask the user before an elevated start.
#[cfg(windows)]
pub fn prompt_expected() -> Result<(), NoPrompt> {
    judge(windows::facts())
}

/// `Ok` when Windows is expected to ask the user before an elevated start.
#[cfg(not(windows))]
pub fn prompt_expected() -> Result<(), NoPrompt> {
    Err(NoPrompt::Unknown("this is not Windows".into()))
}

#[cfg(windows)]
mod windows {
    use super::Facts;
    use crate::win::{wide, Handle};
    use std::ffi::c_void;
    use std::io;
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::Security::{
        GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
    };
    use windows_sys::Win32::System::Registry::{
        RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_SUBKEY_WOW6464KEY,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    pub(super) fn facts() -> Facts {
        Facts {
            elevated: elevated().map_err(|err| format!("this process's rights: {err}")),
            enable_lua: policy("EnableLUA"),
            admin_behaviour: policy("ConsentPromptBehaviorAdmin"),
        }
    }

    fn elevated() -> io::Result<bool> {
        let mut raw = std::ptr::null_mut();
        // SAFETY: GetCurrentProcess needs no closing, and raw is writable.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: OpenProcessToken succeeded, so raw is an open handle owned here.
        let token = unsafe { Handle::from_raw(raw) };
        let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let size = u32::try_from(std::mem::size_of::<TOKEN_ELEVATION>()).unwrap_or(0);
        let mut wrote = 0u32;
        // SAFETY: elevation is writable for `size` bytes, the type this class gives.
        let read = unsafe {
            GetTokenInformation(
                token.raw(),
                TokenElevation,
                std::ptr::from_mut(&mut elevation).cast::<c_void>(),
                size,
                &mut wrote,
            )
        };
        if read == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(elevation.TokenIsElevated != 0)
    }

    /// One number from the machine's User Account Control policy.
    fn policy(name: &str) -> Result<u32, String> {
        let key = wide("SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Policies\\System");
        let value = wide(name);
        let mut number = 0u32;
        let mut bytes = u32::try_from(std::mem::size_of::<u32>()).unwrap_or(0);
        // SAFETY: key and value are NUL-terminated UTF-16 strings that outlive the
        // call; number is writable for `bytes` bytes, and the call writes no more.
        let code = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                key.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_DWORD | RRF_SUBKEY_WOW6464KEY,
                std::ptr::null_mut(),
                std::ptr::from_mut(&mut number).cast::<c_void>(),
                &mut bytes,
            )
        };
        if code == ERROR_SUCCESS {
            Ok(number)
        } else {
            Err(format!("the policy value {name} (Windows error {code})"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn default_windows() -> Facts {
        Facts {
            elevated: Ok(false),
            enable_lua: Ok(1),
            admin_behaviour: Ok(5),
        }
    }

    #[test]
    fn a_normal_client_on_a_prompting_policy_is_asked() {
        for behaviour in 1..=5 {
            let facts = Facts {
                admin_behaviour: Ok(behaviour),
                ..default_windows()
            };
            assert_eq!(judge(facts), Ok(()), "behaviour {behaviour}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn the_facts_can_be_read_on_this_machine() {
        let facts = windows::facts();
        assert!(facts.elevated.is_ok(), "{facts:?}");
        assert!(facts.enable_lua.is_ok(), "{facts:?}");
        assert!(facts.admin_behaviour.is_ok(), "{facts:?}");
    }

    #[test]
    fn silent_elevation_is_refused() {
        let elevated = Facts {
            elevated: Ok(true),
            ..default_windows()
        };
        assert_eq!(judge(elevated), Err(NoPrompt::Elevated));
        let uac_off = Facts {
            enable_lua: Ok(0),
            ..default_windows()
        };
        assert_eq!(judge(uac_off), Err(NoPrompt::UacOff));
        let silent = Facts {
            admin_behaviour: Ok(0),
            ..default_windows()
        };
        assert_eq!(judge(silent), Err(NoPrompt::SilentPolicy));
    }

    #[test]
    fn anything_unreadable_or_unknown_is_refused_with_the_reason() {
        let unreadable = || Err::<u32, _>("made-up reason".to_owned());
        for facts in [
            Facts {
                elevated: Err("made-up reason".into()),
                ..default_windows()
            },
            Facts {
                enable_lua: unreadable(),
                ..default_windows()
            },
            Facts {
                admin_behaviour: unreadable(),
                ..default_windows()
            },
        ] {
            let refusal = judge(facts).expect_err("refused").to_string();
            assert!(refusal.contains("made-up reason"), "{refusal}");
        }
        for (unknown, value) in [
            (
                Facts {
                    admin_behaviour: Ok(6),
                    ..default_windows()
                },
                "ConsentPromptBehaviorAdmin is 6",
            ),
            (
                Facts {
                    enable_lua: Ok(2),
                    ..default_windows()
                },
                "EnableLUA is 2",
            ),
        ] {
            assert_eq!(judge(unknown), Err(NoPrompt::Unknown(value.into())));
        }
    }
}

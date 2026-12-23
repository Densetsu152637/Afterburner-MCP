//! Command-line options. Without any, the server is read-only.

use std::ffi::OsString;
use std::fmt;

/// Registers the profile tools, the only ones that can change the hardware.
const ALLOW_PROFILES: &str = "--allow-profiles";

/// What the command line asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    pub allow_profiles: bool,
}

/// An argument this server does not know.
#[derive(Debug, PartialEq, Eq)]
pub struct UnknownArgument(String);

impl fmt::Display for UnknownArgument {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "unknown argument \"{}\"\nusage: afterburner-mcp [{ALLOW_PROFILES}]",
            self.0
        )
    }
}

impl std::error::Error for UnknownArgument {}

/// Parses the arguments after the program name.
pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Options, UnknownArgument> {
    args.into_iter().try_fold(
        Options {
            allow_profiles: false,
        },
        |_, arg| {
            if arg == ALLOW_PROFILES {
                Ok(Options {
                    allow_profiles: true,
                })
            } else {
                Err(UnknownArgument(arg.to_string_lossy().into_owned()))
            }
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(args: &[&str]) -> Result<Options, UnknownArgument> {
        parse(args.iter().map(OsString::from))
    }

    #[test]
    fn profiles_need_the_exact_flag() {
        assert!(!parsed(&[]).expect("no arguments").allow_profiles);
        assert!(
            parsed(&["--allow-profiles"])
                .expect("the flag")
                .allow_profiles
        );
    }

    #[test]
    fn anything_else_is_refused_by_name() {
        for bad in [
            "--allow-profile",
            "--allow-profiles=1",
            "--ALLOW-PROFILES",
            "",
        ] {
            let err = parsed(&["--allow-profiles", bad]).expect_err("refused");
            assert!(err.to_string().contains(&format!("\"{bad}\"")), "{err}");
            assert!(err.to_string().contains("usage:"), "{err}");
        }
    }
}

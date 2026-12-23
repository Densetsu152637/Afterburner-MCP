//! Small helpers for the Windows calls in this crate.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};

/// NUL-terminated UTF-16, as the wide Windows functions take it.
#[must_use]
pub fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// Closes its kernel handle on drop.
pub struct Handle(HANDLE);

impl Handle {
    /// Takes ownership of `raw`.
    ///
    /// # Safety
    /// `raw` must be a valid open handle that nothing else closes.
    #[must_use]
    pub unsafe fn from_raw(raw: HANDLE) -> Self {
        Self(raw)
    }

    #[must_use]
    pub fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: from_raw's caller gave this value the only ownership.
        unsafe { CloseHandle(self.0) };
    }
}

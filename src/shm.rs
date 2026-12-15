//! Copies Afterburner's monitoring mapping into a local buffer. Read-only: the
//! mapping is opened with `FILE_MAP_READ` and nothing is ever written to it.

use crate::layout::{parse, LayoutError, Snapshot};
use std::fmt;

/// Why the mapping could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))]
pub enum ShmError {
    /// No mapping: Afterburner is not running (or runs in another session).
    NotRunning,
    /// The OS refused an operation; carries the Win32 error code.
    Os { call: &'static str, code: u32 },
    /// The mapped pages are not committed and readable (not Afterburner's mapping).
    NotReadable,
    /// The view is smaller than the header claims.
    TooSmall { need: usize, have: usize },
    /// The header could not be parsed.
    Layout(crate::layout::LayoutError),
    /// Not supported on this platform.
    #[cfg(not(windows))]
    Unsupported,
}

impl fmt::Display for ShmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotRunning => write!(
                f,
                "MSI Afterburner is not running, or its monitoring is off: no {} mapping",
                crate::layout::MAPPING_NAME
            ),
            Self::Os { call, code } => write!(f, "{call} failed with Windows error {code}"),
            Self::NotReadable => write!(
                f,
                "the {} mapping is not readable memory",
                crate::layout::MAPPING_NAME
            ),
            Self::TooSmall { need, have } => {
                write!(f, "shared memory view is {have} bytes, header needs {need}")
            }
            Self::Layout(err) => err.fmt(f),
            #[cfg(not(windows))]
            Self::Unsupported => write!(f, "MSI Afterburner shared memory exists only on Windows"),
        }
    }
}

impl std::error::Error for ShmError {}

/// Reads and parses the mapping. Retries once when the copy is shorter than its
/// own header says: Afterburner resized the mapping between the two copies.
pub fn snapshot(read: fn() -> Result<Vec<u8>, ShmError>) -> Result<Snapshot, ShmError> {
    let attempt = || read().and_then(|buf| parse(&buf).map_err(ShmError::Layout));
    match attempt() {
        Err(ShmError::Layout(LayoutError::Truncated { .. })) => attempt(),
        other => other,
    }
}

/// Copies the whole mapping as the header sizes it.
#[cfg(windows)]
pub fn read() -> Result<Vec<u8>, ShmError> {
    windows::read()
}

/// Copies the whole mapping as the header sizes it.
#[cfg(not(windows))]
pub fn read() -> Result<Vec<u8>, ShmError> {
    Err(ShmError::Unsupported)
}

#[cfg(windows)]
mod windows {
    use super::ShmError;
    use crate::layout::{parse_header, HEADER_LEN, MAPPING_NAME};
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_FILE_NOT_FOUND, HANDLE};
    use windows_sys::Win32::System::Memory::{
        MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, VirtualQuery, FILE_MAP_READ,
        MEMORY_BASIC_INFORMATION, MEMORY_MAPPED_VIEW_ADDRESS, MEM_COMMIT, PAGE_GUARD,
        PAGE_NOACCESS,
    };

    /// Closes the mapping handle on drop.
    struct Mapping(HANDLE);

    impl Drop for Mapping {
        fn drop(&mut self) {
            // SAFETY: self.0 is a valid handle from OpenFileMappingW, closed once here.
            unsafe { CloseHandle(self.0) };
        }
    }

    /// Unmaps the view on drop; `len` is the readable size VirtualQuery reported.
    struct View {
        base: MEMORY_MAPPED_VIEW_ADDRESS,
        len: usize,
    }

    impl Drop for View {
        fn drop(&mut self) {
            // SAFETY: self.base came from MapViewOfFile and is unmapped once here.
            unsafe { UnmapViewOfFile(self.base) };
        }
    }

    impl View {
        /// Copies `len` bytes from the start of the view.
        fn copy(&self, len: usize) -> Result<Vec<u8>, ShmError> {
            if len > self.len {
                return Err(ShmError::TooSmall {
                    need: len,
                    have: self.len,
                });
            }
            let mut out = vec![0u8; len];
            // SAFETY: the view is committed and readable for self.len >= len bytes
            // (checked above and in map, from VirtualQuery) and stays mapped while self lives. Afterburner
            // may write concurrently; the copy may then mix two polls, which the
            // parser tolerates (every field is plain data, every size is re-validated).
            unsafe {
                std::ptr::copy_nonoverlapping(self.base.Value.cast::<u8>(), out.as_mut_ptr(), len)
            };
            Ok(out)
        }
    }

    fn last_error(call: &'static str) -> ShmError {
        // SAFETY: GetLastError has no preconditions.
        let code = unsafe { GetLastError() };
        if code == ERROR_FILE_NOT_FOUND {
            ShmError::NotRunning
        } else {
            ShmError::Os { call, code }
        }
    }

    fn open() -> Result<Mapping, ShmError> {
        let name: Vec<u16> = MAPPING_NAME
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: name is a NUL-terminated UTF-16 string that outlives the call.
        let handle = unsafe { OpenFileMappingW(FILE_MAP_READ, 0, name.as_ptr()) };
        if handle.is_null() {
            return Err(last_error("OpenFileMappingW"));
        }
        Ok(Mapping(handle))
    }

    fn map(mapping: &Mapping) -> Result<View, ShmError> {
        // SAFETY: mapping.0 is a valid mapping handle; size 0 maps the whole object.
        let base = unsafe { MapViewOfFile(mapping.0, FILE_MAP_READ, 0, 0, 0) };
        if base.Value.is_null() {
            return Err(last_error("MapViewOfFile"));
        }
        let mut view = View { base, len: 0 };
        // SAFETY: MEMORY_BASIC_INFORMATION is plain data; all-zero is a valid value.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<MEMORY_BASIC_INFORMATION>();
        // SAFETY: base is a mapped address and info is a writable buffer of `size` bytes.
        let wrote = unsafe { VirtualQuery(view.base.Value.cast::<c_void>(), &mut info, size) };
        if wrote == 0 {
            return Err(last_error("VirtualQuery"));
        }
        let committed = info.State == MEM_COMMIT;
        let readable = info.Protect & (PAGE_NOACCESS | PAGE_GUARD) == 0 && info.Protect != 0;
        if !committed || !readable {
            return Err(ShmError::NotReadable);
        }
        view.len = info.RegionSize;
        Ok(view)
    }

    pub(super) fn read() -> Result<Vec<u8>, ShmError> {
        let mapping = open()?;
        let view = map(&mapping)?;
        let header = parse_header(&view.copy(HEADER_LEN)?).map_err(ShmError::Layout)?;
        view.copy(header.total_len())
    }
}

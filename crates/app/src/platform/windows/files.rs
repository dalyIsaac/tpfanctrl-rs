use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::null;

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Storage::FileSystem::ReplaceFileW;

use super::{last_error, os_error};

/// Puts `new` in the place of `path`, which keeps its permissions and named streams, unlike with a
/// rename. This takes two steps, and the second can fail. The old file is then at `backup`. Without
/// that name, it would be gone.
pub fn replace_file(new: &Path, path: &Path, backup: &Path) -> io::Result<()> {
    let [path, new, backup] =
        [path, new, backup].map(|p| p.as_os_str().encode_wide().chain([0]).collect::<Vec<u16>>());
    // SAFETY: null-terminated strings, and the reserved parameters are null.
    let replaced = unsafe {
        ReplaceFileW(
            path.as_ptr(),
            new.as_ptr(),
            backup.as_ptr(),
            0,
            null(),
            null(),
        )
    };
    if replaced == 0 {
        return Err(os_error(last_error()));
    }
    Ok(())
}

/// Another program, such as a virus scanner, may have the file open for a moment.
pub fn is_file_busy(error: &io::Error) -> bool {
    let code = error.raw_os_error().map(|code| code as u32);
    matches!(
        code,
        Some(
            ERROR_SHARING_VIOLATION
                | ERROR_LOCK_VIOLATION
                | ERROR_ACCESS_DENIED
                | ERROR_UNABLE_TO_REMOVE_REPLACED
                | ERROR_UNABLE_TO_MOVE_REPLACEMENT
                | ERROR_UNABLE_TO_MOVE_REPLACEMENT_2
        )
    )
}

//! Windows passes every inheritable handle on CreateProcess, including the
//! original pipes used to capture the launcher. Redirecting the child's stdio
//! alone leaves those extra pipe writers open until the dashboard exits.
use std::io;
use windows_sys::Win32::{
    Foundation::{HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation},
    Storage::FileSystem::{FILE_TYPE_DISK, FILE_TYPE_PIPE, GetFileType},
    System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE},
};

pub(super) fn isolate_stdio() -> io::Result<()> {
    for slot in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: these are process-owned standard handles. We change only
        // their inheritance bit. We neither close nor retain a handle. Rust
        // duplicates the child's explicitly configured log and NUL streams
        // separately at spawn time. An absent console is valid for a shortcut.
        unsafe {
            let handle = GetStdHandle(slot);
            if !handle.is_null()
                && handle != INVALID_HANDLE_VALUE
                && matches!(GetFileType(handle), FILE_TYPE_PIPE | FILE_TYPE_DISK)
                && SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) == 0
            {
                return Err(io::Error::last_os_error());
            }
        }
    }
    Ok(())
}

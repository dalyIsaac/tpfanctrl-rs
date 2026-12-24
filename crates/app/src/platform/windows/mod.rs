mod files;
mod pawnio;
mod system;
mod tray;

pub use files::*;
pub use pawnio::{open_ec, run_watchdog};
pub use system::*;
pub use tray::Tray;

pub const HAS_TRAY: bool = true;

/// Null-terminated UTF-16.
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn os_error(code: u32) -> std::io::Error {
    std::io::Error::from_raw_os_error(code as i32)
}

fn last_error() -> u32 {
    // SAFETY: no preconditions.
    unsafe { windows_sys::Win32::Foundation::GetLastError() }
}

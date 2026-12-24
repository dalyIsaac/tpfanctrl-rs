//! Everything that depends on the operating system. Only Windows can control a real fan; other
//! systems get just enough to develop the UI with `--demo`.

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

#[cfg(not(windows))]
mod stub;
#[cfg(not(windows))]
pub use stub::*;

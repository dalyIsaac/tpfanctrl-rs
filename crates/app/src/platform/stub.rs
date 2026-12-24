use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::time::{Duration, SystemTime};
use std::{fs, io};

use futures_channel::mpsc::UnboundedSender;
use gpui::Window;
use tpfan_core::Config;

use crate::controller::{BoxedEc, Msg, Update};
use crate::ui::UiEvent;

/// Without a tray icon, closing the window has to end the program.
pub const HAS_TRAY: bool = false;

const UNSUPPORTED: &str = "Fan control needs Windows. Use --demo to try the interface.";

pub struct Tray;

impl Tray {
    pub fn spawn(_: Sender<Msg>, _: UnboundedSender<UiEvent>, _: PathBuf) -> Self {
        Self
    }

    pub fn update(&self, _: &Update) {}
}

pub fn open_ec(_: bool) -> Result<BoxedEc, String> {
    Err(UNSUPPORTED.into())
}

pub fn run_watchdog() -> bool {
    false
}

pub fn install_startup(_: &[String]) -> Result<String, String> {
    Err(UNSUPPORTED.into())
}

pub fn uninstall_startup() -> Result<String, String> {
    Err(UNSUPPORTED.into())
}

pub fn message(text: &str) {
    println!("{text}");
}

pub fn relaunch_elevated(_: &[String]) -> bool {
    false
}

pub fn claim_single_instance() -> bool {
    true
}

pub fn set_priority(_: u8) {}

pub fn start_delay(_: &Config) -> Duration {
    Duration::ZERO
}

pub fn beep(_: u32, _: u32) {}

/// UTC, as the standard library knows no time zones.
pub fn local_time() -> String {
    let seconds = SystemTime::UNIX_EPOCH
        .elapsed()
        .map_or(0, |elapsed| elapsed.as_secs())
        % 86_400;
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}

pub fn open_file(path: &Path) {
    let _ = std::process::Command::new("xdg-open").arg(path).spawn();
}

pub fn replace_file(new: &Path, path: &Path, _backup: &Path) -> io::Result<()> {
    fs::rename(new, path)
}

pub fn is_file_busy(_: &io::Error) -> bool {
    false
}

pub fn prepare_window(_: &Window, _: bool) {}

pub fn show_window(window: &Window) {
    window.activate_window();
}

pub fn hide_window(window: &Window) {
    window.minimize_window();
}

pub fn is_window_visible(_: &Window) -> bool {
    true
}

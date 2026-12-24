use std::path::Path;
use std::ptr::{null, null_mut};
use std::time::Duration;

use gpui::Window;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use tpfan_core::{Config, startup};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::Diagnostics::Debug::Beep;
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::System::SystemInformation::{GetLocalTime, GetTickCount64};
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::UI::Shell::{IsUserAnAdmin, ShellExecuteW};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use super::{tray, wide};

pub fn message(text: &str) {
    let (text, title) = (wide(text), wide("tpfanctrl"));
    // SAFETY: null-terminated strings.
    unsafe {
        MessageBoxW(
            null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_SETFOREGROUND,
        );
    }
}

/// Starts an elevated copy if necessary. Returns whether this process should end.
pub fn relaunch_elevated() -> bool {
    // SAFETY: no preconditions.
    if unsafe { IsUserAnAdmin() } != 0 {
        return false;
    }
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let arguments: Vec<_> = std::env::args().skip(1).map(|a| quote(&a)).collect();
    let started = shell_execute("runas", &exe.to_string_lossy(), &arguments.join(" "));
    // If the user declined, go on; the window will explain what is missing.
    started
}

/// Quotes an argument the way `CommandLineToArgvW` undoes it.
fn quote(argument: &str) -> String {
    let mut quoted = String::from('"');
    let mut backslashes = 0;
    for c in argument.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                quoted.extend(std::iter::repeat_n('\\', backslashes + 1));
                backslashes = 0;
            }
            _ => backslashes = 0,
        }
        quoted.push(c);
    }
    quoted.extend(std::iter::repeat_n('\\', backslashes));
    quoted.push('"');
    quoted
}

fn shell_execute(verb: &str, file: &str, arguments: &str) -> bool {
    let [verb, file, arguments] = [verb, file, arguments].map(wide);
    // SAFETY: null-terminated strings.
    let result = unsafe {
        ShellExecuteW(
            null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            arguments.as_ptr(),
            null(),
            SW_SHOWNORMAL,
        )
    };
    result as usize > 32
}

/// Opens a file in Notepad rather than in the associated program, which would run elevated.
pub fn open_file(path: &Path) {
    shell_execute(
        "open",
        &format!(r"{}\notepad.exe", system_directory()),
        &quote(&path.to_string_lossy()),
    );
}

fn system_directory() -> String {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    format!(r"{root}\System32")
}

/// Returns false if another instance, or the original TPFanControl, is running.
pub fn claim_single_instance() -> bool {
    // The original's mutex, so that the two exclude each other.
    let name = wide("TPFanControlMutex01");
    // SAFETY: null-terminated name. The handle is kept until the process ends.
    let claimed = unsafe {
        let mutex = CreateMutexW(null(), 0, name.as_ptr());
        !mutex.is_null()
            && matches!(
                WaitForSingleObject(mutex, 0),
                WAIT_OBJECT_0 | WAIT_ABANDONED
            )
    };
    if !claimed && !tray::show_running_instance() {
        message("TPFanControl is already running. Please exit it first.");
    }
    claimed
}

pub fn set_priority(priority: u8) {
    let class = match priority {
        0 => IDLE_PRIORITY_CLASS,
        1 => BELOW_NORMAL_PRIORITY_CLASS,
        3 => ABOVE_NORMAL_PRIORITY_CLASS,
        4 => HIGH_PRIORITY_CLASS,
        5 => REALTIME_PRIORITY_CLASS,
        _ => return,
    };
    // SAFETY: valid pseudo handle.
    unsafe { SetPriorityClass(GetCurrentProcess(), class) };
}

/// How long to wait before accessing the EC, shortly after the computer has started.
pub fn start_delay(config: &Config) -> Duration {
    // SAFETY: no preconditions.
    let uptime = unsafe { GetTickCount64() } / 1000;
    if uptime < config.start_delay_uptime_secs {
        Duration::from_secs(config.start_delay_secs)
    } else {
        Duration::ZERO
    }
}

pub fn beep(frequency: u32, duration: u32) {
    // SAFETY: no preconditions.
    unsafe { Beep(frequency, duration) };
}

pub fn local_time() -> String {
    let mut t = SYSTEMTIME::default();
    // SAFETY: valid out pointer.
    unsafe { GetLocalTime(&mut t) };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    )
}

/// Reads a string from `HKEY_LOCAL_MACHINE`.
pub fn registry_string(key: &str, value: &str) -> Option<String> {
    let (key, value) = (wide(key), wide(value));
    let mut buffer = [0u16; 256];
    let mut bytes = size_of_val(&buffer) as u32;
    // SAFETY: null-terminated strings, and a buffer of the size given.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    let text = String::from_utf16_lossy(&buffer[..bytes as usize / 2]);
    Some(text.trim_end_matches('\0').trim().to_string())
}

/// Adds or removes the scheduled task that starts the program at logon.
pub fn set_startup(enabled: bool) -> Result<(), String> {
    if !enabled {
        return schtasks(&["/Delete", "/F", "/TN", startup::TASK_NAME]);
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let variable = |name| std::env::var(name).map_err(|_| format!("{name} is not set"));
    let user = format!(r"{}\{}", variable("USERDOMAIN")?, variable("USERNAME")?);
    let xml = startup::task_xml(&exe.to_string_lossy(), &user);
    let bytes: Vec<u8> = format!("\u{feff}{xml}")
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();

    let file = exe.with_file_name("startup-task.xml");
    std::fs::write(&file, bytes).map_err(|e| format!("Cannot write {}: {e}", file.display()))?;
    let path = file.to_string_lossy();
    let result = schtasks(&["/Create", "/F", "/TN", startup::TASK_NAME, "/XML", &path]);
    let _ = std::fs::remove_file(&file);
    result
}

fn schtasks(arguments: &[&str]) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    let output = std::process::Command::new(format!(r"{}\schtasks.exe", system_directory()))
        .args(arguments)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("Cannot run schtasks: {e}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_string())
    }
}

fn hwnd(window: &Window) -> HWND {
    match HasWindowHandle::window_handle(window).map(|h| h.as_raw()) {
        Ok(RawWindowHandle::Win32(handle)) => handle.hwnd.get() as HWND,
        _ => null_mut(),
    }
}

/// Called once, right after the window was created.
pub fn prepare_window(window: &Window, stay_on_top: bool) {
    let hwnd = hwnd(window);
    tray::set_main_window(hwnd);
    if stay_on_top {
        // SAFETY: a null window makes this fail harmlessly.
        unsafe {
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
        };
    }
}

pub fn show_window(window: &Window) {
    let hwnd = hwnd(window);
    // SAFETY: as above.
    unsafe {
        let how = if IsIconic(hwnd) != 0 {
            SW_RESTORE
        } else {
            SW_SHOW
        };
        ShowWindowAsync(hwnd, how);
    }
    window.activate_window();
}

pub fn hide_window(window: &Window) {
    // SAFETY: as above.
    unsafe { ShowWindowAsync(hwnd(window), SW_HIDE) };
}

pub fn is_window_visible(window: &Window) -> bool {
    tray::is_visible(hwnd(window))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_arguments() {
        assert_eq!(quote("--demo"), r#""--demo""#);
        assert_eq!(quote(r"C:\my dir\"), r#""C:\my dir\\""#);
        assert_eq!(quote(r#"a\"b"#), r#""a\\\"b""#);
    }

    #[test]
    fn reads_the_registry() {
        let key = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
        assert!(
            registry_string(key, "ProductName")
                .unwrap()
                .contains("Windows")
        );
        assert_eq!(registry_string(key, "NoSuchValue"), None);
    }

    #[test]
    fn formats_the_time() {
        let time = local_time();
        assert_eq!(time.len(), 19);
        assert!(time.starts_with("20"), "{time}");
    }
}

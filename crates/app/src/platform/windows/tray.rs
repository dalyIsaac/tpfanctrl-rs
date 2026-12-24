//! The notification area icon. It runs on its own thread with its own hidden window, so it keeps
//! working whatever the UI does. The same window receives hotkeys and power events.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::mpsc::{Sender, channel, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use futures_channel::mpsc::UnboundedSender;
use tpfan_core::config::Config;
use tpfan_core::icon::{self, Rgb};
use tpfan_core::tray::{self, Action, Item};
use tpfan_core::{Command, Snapshot};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Power::*;
use windows_sys::Win32::System::SystemServices::GUID_LIDSWITCH_STATE_CHANGE;
use windows_sys::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow, GetSystemMetricsForDpi};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use super::wide;
use crate::controller::{Msg, Update};
use crate::ui::{SHUTDOWN_TIMEOUT, UiEvent};

const CLASS_NAME: &str = "tpfanctrl-tray";
const ICON_ID: u32 = 1;

const WM_ICON: u32 = WM_APP;
const WM_UPDATE: u32 = WM_APP + 1;
const WM_SHOW_INSTANCE: u32 = WM_APP + 2;
const WM_REMOVE_ICON: u32 = WM_APP + 3;

/// Windows allows about this long before it suspends regardless.
const POWER_TIMEOUT: Duration = Duration::from_millis(1800);

static MAIN_WINDOW: AtomicIsize = AtomicIsize::new(0);

pub fn set_main_window(hwnd: HWND) {
    MAIN_WINDOW.store(hwnd as isize, Ordering::Relaxed);
}

pub fn is_visible(hwnd: HWND) -> bool {
    // SAFETY: invalid handles are reported as invisible.
    unsafe { IsWindowVisible(hwnd) != 0 && IsIconic(hwnd) == 0 }
}

/// Asks an already running tpfanctrl to show its window.
pub fn show_running_instance() -> bool {
    let class = wide(CLASS_NAME);
    // SAFETY: null-terminated class name.
    unsafe {
        let hwnd = FindWindowW(class.as_ptr(), null());
        !hwnd.is_null() && PostMessageW(hwnd, WM_SHOW_INSTANCE, 0, 0) != 0
    }
}

type Shared = Arc<Mutex<Option<(Snapshot, Arc<Config>)>>>;

pub struct Tray {
    shared: Shared,
    hwnd: isize,
}

impl Tray {
    pub fn spawn(
        to_controller: Sender<Msg>,
        to_ui: UnboundedSender<UiEvent>,
        config_path: PathBuf,
    ) -> Self {
        let shared = Shared::default();
        let (ready, created) = channel();
        let for_thread = shared.clone();
        let make_state = move || State {
            shared: for_thread,
            to_controller,
            to_ui,
            config_path,
            icon: Cell::new(null_mut()),
            removed: Cell::new(false),
            drawn: RefCell::default(),
            current: RefCell::default(),
            // SAFETY: null-terminated string.
            taskbar_created: unsafe { RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()) },
        };
        thread::spawn(move || {
            run(make_state(), |hwnd| {
                let _ = ready.send(hwnd as isize);
            })
        });
        Self {
            shared,
            hwnd: created.recv().unwrap_or(0),
        }
    }

    pub fn update(&self, update: &Update) {
        *self.shared.lock().unwrap() = Some((update.snapshot.clone(), update.config.clone()));
        // SAFETY: a stale window makes this fail harmlessly.
        unsafe { PostMessageW(self.hwnd as HWND, WM_UPDATE, 0, 0) };
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        // Otherwise the icon would stay until the mouse moves over it.
        // SAFETY: a stale window makes this fail harmlessly.
        unsafe {
            SendMessageTimeoutW(
                self.hwnd as HWND,
                WM_REMOVE_ICON,
                0,
                0,
                SMTO_ABORTIFHUNG,
                1000,
                null_mut(),
            )
        };
    }
}

struct State {
    shared: Shared,
    to_controller: Sender<Msg>,
    to_ui: UnboundedSender<UiEvent>,
    config_path: PathBuf,
    icon: Cell<HICON>,
    /// The program is about to end.
    removed: Cell<bool>,
    /// What the icon currently shows, to avoid redrawing it every cycle.
    drawn: RefCell<Option<(String, i32, Rgb, Rgb)>>,
    current: RefCell<Option<(Snapshot, Arc<Config>)>>,
    /// Sent when Explorer restarts and has forgotten all icons.
    taskbar_created: u32,
}

thread_local! {
    static STATE: RefCell<Option<&'static State>> = const { RefCell::new(None) };
}

fn run(state: State, ready: impl FnOnce(HWND)) {
    // Lives as long as the program: menus run nested message loops that also need it.
    let state: &'static State = Box::leak(Box::new(state));
    STATE.set(Some(state));
    let class = wide(CLASS_NAME);

    // SAFETY: plain window setup and message loop, with all pointers valid for the calls.
    unsafe {
        let instance = GetModuleHandleW(null());
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            lpszClassName: class.as_ptr(),
            ..Default::default()
        });
        // Not a message-only window: those do not receive broadcasts.
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class.as_ptr(),
            class.as_ptr(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            instance,
            null(),
        );
        // Explorer is not elevated, so its broadcast needs explicit permission to reach us.
        ChangeWindowMessageFilterEx(hwnd, state.taskbar_created, MSGFLT_ALLOW, null_mut());
        RegisterPowerSettingNotification(
            hwnd as HANDLE,
            &GUID_LIDSWITCH_STATE_CHANGE,
            DEVICE_NOTIFY_WINDOW_HANDLE,
        );
        // With Modern Standby, only programs that ask for it are told about a suspend.
        RegisterSuspendResumeNotification(hwnd as HANDLE, DEVICE_NOTIFY_WINDOW_HANDLE);
        state.refresh(hwnd);
        ready(hwnd);

        let mut message = MSG::default();
        while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let handled = STATE
        .with_borrow(|state| *state)
        .and_then(|state| state.on_message(hwnd, message, wparam, lparam));
    // SAFETY: forwards what we were given.
    handled.unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, message, wparam, lparam) })
}

impl State {
    fn on_message(
        &self,
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<LRESULT> {
        match message {
            WM_ICON => match lparam as u32 & 0xFFFF {
                NIN_SELECT => self.to_ui(UiEvent::ToggleWindow),
                // Activated with the keyboard
                e if e == NIN_SELECT | NINF_KEY => self.to_ui(UiEvent::ToggleWindow),
                WM_CONTEXTMENU => {
                    let x = i32::from(wparam as u16 as i16);
                    let y = i32::from((wparam >> 16) as u16 as i16);
                    self.show_menu(hwnd, x, y);
                }
                _ => {}
            },
            WM_UPDATE => self.refresh(hwnd),
            WM_SHOW_INSTANCE => self.to_ui(UiEvent::ShowWindow),
            WM_HOTKEY => {
                let current = self.current.borrow();
                let hotkey = current
                    .as_ref()
                    .and_then(|(_, config)| config.hotkeys.get(wparam));
                if let Some(hotkey) = hotkey {
                    self.command(Command::Hotkey(hotkey.action));
                }
            }
            WM_POWERBROADCAST => {
                match wparam as u32 {
                    PBT_APMSUSPEND => self.sync(Command::Suspend { suspended: true }),
                    PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND => {
                        self.command(Command::Suspend { suspended: false })
                    }
                    PBT_POWERSETTINGCHANGE => {
                        // SAFETY: Windows passes a valid structure with this event.
                        let setting = unsafe { &*(lparam as *const POWERBROADCAST_SETTING) };
                        if same_guid(&setting.PowerSetting, &GUID_LIDSWITCH_STATE_CHANGE) {
                            let closed = setting.Data[0] == 0;
                            self.command(Command::Lid { closed });
                        }
                    }
                    _ => {}
                }
                return Some(1);
            }
            WM_QUERYENDSESSION => return Some(1),
            WM_ENDSESSION if wparam != 0 => {
                // The process may be killed as soon as this returns.
                let (ack, done) = sync_channel(1);
                let _ = self.to_controller.send(Msg::Shutdown(Some(ack)));
                let _ = done.recv_timeout(SHUTDOWN_TIMEOUT);
            }
            // From another program. The window is needed until the program ends.
            WM_CLOSE => {
                let _ = self.to_controller.send(Msg::Shutdown(None));
            }
            WM_REMOVE_ICON => {
                self.removed.set(true);
                let data = self.icon_data(hwnd);
                // SAFETY: valid structure.
                unsafe { Shell_NotifyIconW(NIM_DELETE, &data) };
            }
            m if m == self.taskbar_created => self.add_icon(hwnd),
            _ => return None,
        }
        Some(0)
    }

    fn command(&self, command: Command) {
        let _ = self.to_controller.send(Msg::Command(command));
    }

    /// Waits until the fan has been set.
    fn sync(&self, command: Command) {
        let (ack, done) = sync_channel(1);
        let _ = self.to_controller.send(Msg::Sync(command, ack));
        let _ = done.recv_timeout(POWER_TIMEOUT);
    }

    fn to_ui(&self, event: UiEvent) {
        let _ = self.to_ui.unbounded_send(event);
    }

    /// Shows the latest snapshot.
    fn refresh(&self, hwnd: HWND) {
        if self.removed.get() {
            return;
        }
        let latest = self.shared.lock().unwrap().clone();
        let previous = self.current.replace(latest.clone());
        let config = latest.as_ref().map(|(_, config)| config.clone());

        let old_config = previous.as_ref().map(|(_, config)| config);
        if old_config.map(|c| &c.hotkeys) != config.as_ref().map(|c| &c.hotkeys) {
            let count = old_config.map_or(0, |c| c.hotkeys.len());
            self.register_hotkeys(hwnd, count, config.as_deref());
        }

        let (snapshot, config) = match latest {
            Some((snapshot, config)) => (snapshot, config),
            None => Default::default(),
        };
        let (background, foreground) = icon::colors(&snapshot, &config);
        let size = icon_size();
        let look = (icon::text(&snapshot), size, background, foreground);
        if self.drawn.borrow().as_ref() != Some(&look) {
            let new = draw_icon(&look.0, size, background, foreground);
            self.drawn.replace(Some(look));
            let old = self.icon.replace(new);
            self.show_icon(hwnd);
            // SAFETY: the shell has its own copy of the previous icon, and now the new one.
            unsafe { DestroyIcon(old) };
        } else {
            self.show_icon(hwnd);
        }

        let old_fault = previous.and_then(|(snapshot, _)| snapshot.fault);
        if config.balloons
            && snapshot.fault != old_fault
            && let Some(fault) = &snapshot.fault
        {
            self.notify(NIM_MODIFY, hwnd, Some(fault));
        }
    }

    fn register_hotkeys(&self, hwnd: HWND, old_count: usize, config: Option<&Config>) {
        // SAFETY: `hwnd` belongs to this thread. A hotkey already taken elsewhere just fails.
        unsafe {
            for id in 0..old_count {
                UnregisterHotKey(hwnd, id as i32);
            }
            for (id, key) in config.iter().flat_map(|c| &c.hotkeys).enumerate() {
                RegisterHotKey(
                    hwnd,
                    id as i32,
                    key.modifiers | MOD_NOREPEAT,
                    key.virtual_key,
                );
            }
        }
    }

    fn icon_data(&self, hwnd: HWND) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: ICON_ID,
            ..Default::default()
        }
    }

    fn show_icon(&self, hwnd: HWND) {
        // Adding it can fail while Explorer is busy, as at logon.
        if !self.notify(NIM_MODIFY, hwnd, None) {
            self.add_icon(hwnd);
        }
    }

    fn add_icon(&self, hwnd: HWND) {
        self.notify(NIM_ADD, hwnd, None);
        let mut data = self.icon_data(hwnd);
        data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        // SAFETY: valid structure.
        unsafe { Shell_NotifyIconW(NIM_SETVERSION, &data) };
    }

    fn notify(&self, action: NOTIFY_ICON_MESSAGE, hwnd: HWND, balloon: Option<&str>) -> bool {
        let tooltip = match &*self.current.borrow() {
            Some((snapshot, config)) => tray::tooltip(snapshot, config),
            None => "tpfanctrl".into(),
        };
        let mut data = self.icon_data(hwnd);
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
        data.uCallbackMessage = WM_ICON;
        data.hIcon = self.icon.get();
        copy_wide(&mut data.szTip, &tooltip);
        if let Some(text) = balloon {
            data.uFlags |= NIF_INFO;
            data.dwInfoFlags = NIIF_WARNING;
            copy_wide(&mut data.szInfoTitle, "tpfanctrl");
            copy_wide(&mut data.szInfo, text);
        }
        // SAFETY: valid structure.
        unsafe { Shell_NotifyIconW(action, &data) != 0 }
    }

    fn show_menu(&self, hwnd: HWND, x: i32, y: i32) {
        let (snapshot, config) = self.current.borrow().clone().unwrap_or_default();
        let visible = is_visible(MAIN_WINDOW.load(Ordering::Relaxed) as HWND);
        let items = tray::menu(&snapshot, &config, visible);
        let mut actions = vec![];

        // SAFETY: the menu is created, used and destroyed here. Without the foreground call it
        // would not close when the user clicks elsewhere.
        let chosen = unsafe {
            let menu = build_menu(&items, &mut actions);
            SetForegroundWindow(hwnd);
            let chosen = TrackPopupMenuEx(
                menu,
                TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
                x,
                y,
                hwnd,
                null(),
            );
            DestroyMenu(menu);
            chosen
        };
        // Zero means that nothing was chosen.
        let Some(action) = (chosen as usize)
            .checked_sub(1)
            .and_then(|i| actions.get(i))
        else {
            return;
        };
        match action {
            Action::Engine(command) => self.command(command.clone()),
            Action::ToggleWindow => self.to_ui(UiEvent::ToggleWindow),
            Action::OpenConfig => super::open_file(&self.config_path),
            Action::ReloadConfig => {
                let _ = self.to_controller.send(Msg::ReloadConfig);
            }
            Action::Exit => {
                let _ = self.to_controller.send(Msg::Shutdown(None));
            }
        }
    }
}

/// Command identifiers are positions in `actions`, plus one.
unsafe fn build_menu(items: &[Item], actions: &mut Vec<Action>) -> HMENU {
    let flags = |checked: bool, enabled: bool| {
        MF_STRING | if checked { MF_CHECKED } else { 0 } | if enabled { 0 } else { MF_GRAYED }
    };
    // "&" would mark a keyboard shortcut.
    let text = |label: &str| wide(&label.replace('&', "&&"));
    unsafe {
        let menu = CreatePopupMenu();
        for item in items {
            match item {
                Item::Separator => AppendMenuW(menu, MF_SEPARATOR, 0, null()),
                Item::Label(label) => {
                    // Not greyed out, as these are meant to be read. Choosing one does nothing.
                    AppendMenuW(menu, MF_STRING, 0, text(label).as_ptr())
                }
                Item::Action {
                    label,
                    action,
                    checked,
                    enabled,
                } => {
                    actions.push(action.clone());
                    AppendMenuW(
                        menu,
                        flags(*checked, *enabled),
                        actions.len(),
                        text(label).as_ptr(),
                    )
                }
                Item::Submenu {
                    label,
                    checked,
                    enabled,
                    items,
                } => {
                    let submenu = build_menu(items, actions);
                    AppendMenuW(
                        menu,
                        MF_POPUP | flags(*checked, *enabled),
                        submenu as usize,
                        text(label).as_ptr(),
                    )
                }
            };
        }
        menu
    }
}

/// Depends on the scaling of the display with the taskbar, which can change at any time.
fn icon_size() -> i32 {
    // SAFETY: an invalid window is reported as zero.
    unsafe {
        let taskbar = FindWindowW(wide("Shell_TrayWnd").as_ptr(), null());
        let dpi = match GetDpiForWindow(taskbar) {
            0 => GetDpiForSystem(),
            dpi => dpi,
        };
        GetSystemMetricsForDpi(SM_CXSMICON, dpi).max(16)
    }
}

fn draw_icon(text: &str, size: i32, background: Rgb, foreground: Rgb) -> HICON {
    let coverage = text_coverage(text, size);
    let pixels = icon::compose(size as usize, &coverage, background, foreground);
    // With an alpha channel the mask is unused but still required. Rows are padded to 16 bits.
    let mask = vec![0u8; (size as usize).div_ceil(16) * 2 * size as usize];
    // SAFETY: both bitmaps have the size that the buffers were made for.
    unsafe {
        let color = CreateBitmap(size, size, 1, 32, pixels.as_ptr().cast());
        let mask = CreateBitmap(size, size, 1, 1, mask.as_ptr().cast());
        let icon = CreateIconIndirect(&ICONINFO {
            fIcon: 1,
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask,
            hbmColor: color,
        });
        DeleteObject(color);
        DeleteObject(mask);
        icon
    }
}

/// Renders text, centred in a square, to a mask of one byte per pixel.
fn text_coverage(text: &str, size: i32) -> Vec<u8> {
    let count = (size * size) as usize;
    let mut text = wide(text);
    text.pop();
    let height = if text.len() <= 2 {
        size * 7 / 8
    } else {
        size * 5 / 8
    };
    let font_name = wide("Segoe UI Semibold");

    // SAFETY: every object is released again, and `bits` points to `count` 32-bit pixels for as
    // long as `bitmap` exists.
    unsafe {
        let dc = CreateCompatibleDC(null_mut());
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size,
                biHeight: -size, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = null_mut();
        let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        if bitmap.is_null() {
            DeleteDC(dc);
            return vec![0; count];
        }
        let font = CreateFontW(
            -height,
            0,
            0,
            0,
            FW_SEMIBOLD as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            OUT_DEFAULT_PRECIS as u32,
            CLIP_DEFAULT_PRECIS as u32,
            // Not ClearType: we need one coverage value, not one per colour.
            ANTIALIASED_QUALITY as u32,
            (DEFAULT_PITCH | FF_DONTCARE) as u32,
            font_name.as_ptr(),
        );
        let old_bitmap = SelectObject(dc, bitmap);
        let old_font = SelectObject(dc, font);
        SetTextColor(dc, 0x00FF_FFFF);
        SetBkMode(dc, TRANSPARENT as i32);
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: size,
            bottom: size,
        };
        DrawTextW(
            dc,
            text.as_ptr(),
            text.len() as i32,
            &mut rect,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOCLIP | DT_NOPREFIX,
        );
        GdiFlush();
        let coverage = std::slice::from_raw_parts(bits.cast::<u32>(), count)
            .iter()
            .map(|pixel| (pixel >> 8) as u8)
            .collect();
        SelectObject(dc, old_font);
        SelectObject(dc, old_bitmap);
        DeleteObject(font);
        DeleteObject(bitmap);
        DeleteDC(dc);
        coverage
    }
}

/// Copies as much as fits, always null-terminated.
fn copy_wide(target: &mut [u16], text: &str) {
    let max = target.len() - 1;
    let mut length = 0;
    for c in text.chars() {
        if length + c.len_utf16() > max {
            break;
        }
        length += c.encode_utf16(&mut target[length..]).len();
    }
    target[length] = 0;
}

fn same_guid(a: &windows_sys::core::GUID, b: &windows_sys::core::GUID) -> bool {
    (a.data1, a.data2, a.data3, a.data4) == (b.data1, b.data2, b.data3, b.data4)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_text_safely() {
        let mut buffer = [0xFFFF; 4];
        copy_wide(&mut buffer, "abcdef");
        assert_eq!(buffer, [97, 98, 99, 0]);
        copy_wide(&mut buffer, "ab💥");
        assert_eq!(buffer[..3], [97, 98, 0], "never half a character");
    }

    #[test]
    fn renders_text() {
        for size in [16, 24, 32] {
            let one = text_coverage("1", size);
            let many = text_coverage("88", size);
            let ink = |mask: &[u8]| mask.iter().map(|&c| u32::from(c)).sum::<u32>();
            assert_eq!(one.len(), (size * size) as usize);
            assert!(ink(&one) > 0);
            assert!(ink(&many) > ink(&one));
        }
    }

    #[test]
    fn creates_icons() {
        let icon = draw_icon("72", 16, Rgb(1, 2, 3), Rgb(255, 255, 255));
        assert!(!icon.is_null());
        // SAFETY: created above.
        unsafe { DestroyIcon(icon) };
    }

    #[test]
    fn builds_native_menus() {
        let items = tray::menu(&Snapshot::default(), &Config::default(), false);
        let mut actions = vec![];
        // SAFETY: the menu is only inspected and then destroyed.
        unsafe {
            let menu = build_menu(&items, &mut actions);
            assert_eq!(GetMenuItemCount(menu), items.len() as i32);
            DestroyMenu(menu);
        }
        assert_eq!(actions.last(), Some(&Action::Exit));
    }
}

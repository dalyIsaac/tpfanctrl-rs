//! Installs, starts and talks to `tpfan_ec.sys`.

use std::path::Path;
use std::ptr::{null, null_mut};
use std::time::Duration;

use tpfan_core::{Ec, EcFailure};
use tpfan_ec::abi;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Storage::FileSystem::{CreateFileW, OPEN_EXISTING};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Services::*;
use windows_sys::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};

use super::{last_error, os_error, wide};
use crate::controller::BoxedEc;

/// Names under which other hardware tools coordinate EC access.
const EC_MUTEXES: [&str; 2] = ["Access_Thinkpad_EC", r"Global\Access_EC"];

pub fn open_ec(force: bool) -> Result<BoxedEc, String> {
    if !force {
        check_machine()?;
    }
    // Declared first so that it is dropped last: the device must be closed before the stop.
    let service = Service::start()?;
    let device = Device::open()?;
    let version = device.version()?;
    if version != abi::VERSION {
        return Err(format!(
            "The {} driver has interface version {version}, but this program needs {}. \
             Use the files from the same release.",
            abi::DRIVER_FILE,
            abi::VERSION
        ));
    }
    Ok(Box::new(DriverEc {
        device,
        mutexes: EC_MUTEXES
            .iter()
            .filter_map(|name| Mutex::create(name))
            .collect(),
        _service: service,
    }))
}

/// Other laptops use the same registers for something else.
fn check_machine() -> Result<(), String> {
    let read = |value| super::system::registry_string(r"HARDWARE\DESCRIPTION\System\BIOS", value);
    let maker = read("SystemManufacturer").unwrap_or_default();
    let names = ["SystemVersion", "SystemFamily", "SystemProductName"].map(read);
    let is_thinkpad = names
        .iter()
        .flatten()
        .any(|name| name.to_ascii_lowercase().contains("thinkpad"));
    if maker.eq_ignore_ascii_case("LENOVO") && is_thinkpad {
        return Ok(());
    }
    let name = names.into_iter().flatten().next().unwrap_or_default();
    Err(format!(
        "This does not look like a ThinkPad ({maker} {name}). Controlling the fan could do harm \
         here. Start with --force if you are sure."
    ))
}

struct ScHandle(SC_HANDLE);

impl Drop for ScHandle {
    fn drop(&mut self) {
        // SAFETY: we own the handle.
        unsafe { CloseServiceHandle(self.0) };
    }
}

/// The driver's service entry. It exists only while the program runs.
struct Service(ScHandle);

impl Service {
    fn start() -> Result<Self, String> {
        let path = std::env::current_exe()
            .map_err(|e| e.to_string())?
            .with_file_name(abi::DRIVER_FILE);
        if !path.exists() {
            return Err(format!("The driver {} is missing", path.display()));
        }
        let service = Self::register(&path)?;
        // SAFETY: valid handle, no arguments.
        if unsafe { StartServiceW(service.0.0, 0, null()) } == 0 {
            let code = last_error();
            if code != ERROR_SERVICE_ALREADY_RUNNING {
                return Err(start_error(code));
            }
        }
        Ok(service)
    }

    fn register(path: &Path) -> Result<Self, String> {
        let fail = |code: u32| format!("Cannot register the driver: {}", os_error(code));
        let name = wide(abi::SERVICE_NAME);
        let path = wide(&path.to_string_lossy());

        // SAFETY: all strings are null-terminated and outlive the calls.
        unsafe {
            let manager = OpenSCManagerW(null(), null(), SC_MANAGER_CREATE_SERVICE);
            if manager.is_null() {
                return Err(match last_error() {
                    ERROR_ACCESS_DENIED => "Administrator rights are required".into(),
                    code => fail(code),
                });
            }
            let manager = ScHandle(manager);

            for _ in 0..20 {
                let service = CreateServiceW(
                    manager.0,
                    name.as_ptr(),
                    name.as_ptr(),
                    SERVICE_ALL_ACCESS,
                    SERVICE_KERNEL_DRIVER,
                    SERVICE_DEMAND_START,
                    SERVICE_ERROR_NORMAL,
                    path.as_ptr(),
                    null(),
                    null_mut(),
                    null(),
                    null(),
                    null(),
                );
                if !service.is_null() {
                    return Ok(Self(ScHandle(service)));
                }
                match last_error() {
                    ERROR_SERVICE_EXISTS => {}
                    // Left over from a moment ago; Windows removes it shortly.
                    ERROR_SERVICE_MARKED_FOR_DELETE => {
                        std::thread::sleep(Duration::from_millis(100));
                        continue;
                    }
                    code => return Err(fail(code)),
                }

                // Left over from a crash, possibly with another path.
                let service = OpenServiceW(manager.0, name.as_ptr(), SERVICE_ALL_ACCESS);
                if service.is_null() {
                    return Err(fail(last_error()));
                }
                let service = Self(ScHandle(service));
                let changed = ChangeServiceConfigW(
                    service.0.0,
                    SERVICE_NO_CHANGE,
                    SERVICE_NO_CHANGE,
                    SERVICE_NO_CHANGE,
                    path.as_ptr(),
                    null(),
                    null_mut(),
                    null(),
                    null(),
                    null(),
                    null(),
                );
                if changed != 0 {
                    return Ok(service);
                }
                match last_error() {
                    ERROR_SERVICE_MARKED_FOR_DELETE => {
                        drop(service);
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    code => return Err(fail(code)),
                }
            }
        }
        Err(fail(ERROR_SERVICE_MARKED_FOR_DELETE))
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        let mut status = SERVICE_STATUS::default();
        // SAFETY: valid handle and out pointer. Failure leaves an idle driver behind, which the
        // next start picks up.
        unsafe {
            ControlService(self.0.0, SERVICE_CONTROL_STOP, &mut status);
            DeleteService(self.0.0);
        }
    }
}

fn start_error(code: u32) -> String {
    match code {
        ERROR_INVALID_IMAGE_HASH => format!(
            "Windows refuses to load {} because it is not signed by a trusted publisher. \
             See \"Installing the driver\" in the README.",
            abi::DRIVER_FILE
        ),
        ERROR_DRIVER_BLOCKED => format!("A security policy blocks {}", abi::DRIVER_FILE),
        _ => format!("Cannot start the driver: {}", os_error(code)),
    }
}

struct Device(HANDLE);

// SAFETY: a file handle may be used from any thread.
unsafe impl Send for Device {}

impl Device {
    fn open() -> Result<Self, String> {
        let path = wide(abi::DEVICE_PATH);
        // SAFETY: the path is null-terminated.
        let handle = unsafe {
            CreateFileW(
                path.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                null(),
                OPEN_EXISTING,
                0,
                null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(match last_error() {
                ERROR_ACCESS_DENIED => "The driver denied access. It accepts one program at a \
                                        time, with administrator rights."
                    .into(),
                code => format!("Cannot open the driver: {}", os_error(code)),
            });
        }
        Ok(Self(handle))
    }

    fn request<const OUT: usize>(&self, code: u32, input: &[u8]) -> Result<[u8; OUT], u32> {
        let mut output = [0u8; OUT];
        let mut returned = 0;
        // SAFETY: the buffers are valid for the lengths given, and the call is synchronous.
        let ok = unsafe {
            DeviceIoControl(
                self.0,
                code,
                input.as_ptr().cast(),
                input.len() as u32,
                output.as_mut_ptr().cast(),
                OUT as u32,
                &mut returned,
                null_mut(),
            )
        };
        match ok {
            0 => Err(last_error()),
            _ if returned as usize != OUT => Err(ERROR_BAD_LENGTH),
            _ => Ok(output),
        }
    }

    fn version(&self) -> Result<u32, String> {
        self.request(abi::IOCTL_VERSION, &[])
            .map(u32::from_le_bytes)
            .map_err(|code| format!("The driver does not respond: {}", os_error(code)))
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: we own the handle.
        unsafe { CloseHandle(self.0) };
    }
}

struct Mutex(HANDLE);

// SAFETY: the handle may be used from any thread. Ownership of the mutex belongs to a thread, but
// `Ec::lock` and `unlock` are always called by the controller thread.
unsafe impl Send for Mutex {}

impl Mutex {
    fn create(name: &str) -> Option<Self> {
        let name = wide(name);
        // SAFETY: the name is null-terminated.
        let handle = unsafe { CreateMutexW(null(), 0, name.as_ptr()) };
        (!handle.is_null()).then_some(Self(handle))
    }

    fn lock(&self) -> bool {
        // An abandoned mutex (its owner crashed) is ours as well.
        // SAFETY: valid handle.
        matches!(
            unsafe { WaitForSingleObject(self.0, 2000) },
            WAIT_OBJECT_0 | WAIT_ABANDONED
        )
    }

    fn unlock(&self) {
        // SAFETY: valid handle; releasing a mutex we do not own fails harmlessly.
        unsafe { ReleaseMutex(self.0) };
    }
}

impl Drop for Mutex {
    fn drop(&mut self) {
        // SAFETY: we own the handle.
        unsafe { CloseHandle(self.0) };
    }
}

/// Fields drop in order: the device handle closes, which makes the driver hand the fan back, and
/// only then is the service stopped.
struct DriverEc {
    device: Device,
    mutexes: Vec<Mutex>,
    _service: Service,
}

// SAFETY: service handles may be used from any thread.
unsafe impl Send for Service {}

fn failure(what: String, code: u32) -> EcFailure {
    EcFailure(match code {
        ERROR_SEM_TIMEOUT => format!("{what}: the EC did not respond"),
        _ => format!("{what}: {}", os_error(code)),
    })
}

impl Ec for DriverEc {
    fn read(&mut self, register: u8) -> Result<u8, EcFailure> {
        self.device
            .request(abi::IOCTL_READ, &[register])
            .map(|[value]| value)
            .map_err(|code| failure(format!("read {register:#04x}"), code))
    }

    fn write(&mut self, register: u8, value: u8) -> Result<(), EcFailure> {
        self.device
            .request(abi::IOCTL_WRITE, &[register, value])
            .map(|[]| ())
            .map_err(|code| failure(format!("write {register:#04x}"), code))
    }

    fn read_twr(&mut self) -> Result<[u8; 16], EcFailure> {
        self.device
            .request(abi::IOCTL_READ_TWR, &[])
            .map_err(|code| failure("read two-way registers".into(), code))
    }

    fn sleep_ms(&mut self, ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }

    fn lock(&mut self) -> Result<(), EcFailure> {
        for (i, mutex) in self.mutexes.iter().enumerate() {
            if !mutex.lock() {
                self.mutexes[..i].iter().for_each(Mutex::unlock);
                return Err(EcFailure("another program is using the EC".into()));
            }
        }
        Ok(())
    }

    fn unlock(&mut self) {
        self.mutexes.iter().for_each(Mutex::unlock);
    }
}

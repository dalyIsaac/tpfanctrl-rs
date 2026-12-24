//! EC access through [PawnIO](https://pawnio.eu), a signed driver that runs small signed modules.
//!
//! We speak its device interface (`pawnio_um.h`) directly, without its library.

use std::io::{self, Write};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use tpfan_core::{Ec, EcFailure};
use tpfan_ec::{EcBus, EcError, Interface, PortIo};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Services::*;
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CreateMutexW, ReleaseMutex, WaitForSingleObject,
};

use super::{last_error, os_error, wide};
use crate::args;
use crate::controller::BoxedEc;
use crate::watchdog::{self, GuardedBus, Watchdog};

/// Names under which other hardware tools coordinate EC access.
const EC_MUTEXES: [&str; 2] = ["Access_Thinkpad_EC", r"Global\Access_EC"];

const SERVICE_NAME: &str = "PawnIO";
/// The second is deprecated, but some versions only have that one.
const DEVICE_PATHS: [&str; 2] = [r"\\.\GLOBALROOT\Device\PawnIO", r"\\.\PawnIO"];

/// `CTL_CODE` with PawnIO's device type, `METHOD_BUFFERED` and `FILE_ANY_ACCESS`.
const fn ctl(function: u32) -> u32 {
    41394 << 16 | function << 2
}
const IOCTL_LOAD_BINARY: u32 = ctl(0x821);
const IOCTL_EXECUTE_FN: u32 = ctl(0x841);
/// Function names are padded with zeros to this length; 64-bit arguments follow.
const FN_NAME_LENGTH: usize = 32;

const NOT_INSTALLED: &str = "The PawnIO driver is not installed. Get it from https://pawnio.eu, \
                             or run: winget install namazso.PawnIO";

pub fn open_ec(force: bool) -> Result<BoxedEc, String> {
    if !force {
        check_machine()?;
    }
    Ok(Box::new(PawnEc {
        bus: GuardedBus::new(Ports::open()?, Watchdog::new(spawn_watchdog)),
        mutexes: Mutexes::create(),
    }))
}

fn spawn_watchdog() -> io::Result<Box<dyn Write + Send>> {
    let mut child = Command::new(std::env::current_exe()?)
        .arg(args::WATCHDOG)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()?;
    let pipe = child.stdin.take().ok_or(io::ErrorKind::BrokenPipe)?;
    Ok(Box::new(pipe))
}

/// The second process; see [`watchdog`]. Returns false if it could not hand the fan back.
pub fn run_watchdog() -> bool {
    if !watchdog::wait(io::stdin()) {
        return true;
    }
    let give_up = Instant::now() + Duration::from_secs(300);
    loop {
        if hand_back_after_crash() {
            return true;
        }
        if Instant::now() >= give_up {
            return false;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

fn hand_back_after_crash() -> bool {
    let Ok(ports) = Ports::open() else {
        return false;
    };
    let mutexes = Mutexes::create();
    // Go ahead even if another program keeps the EC for itself: a stopped fan is worse.
    let locked = mutexes.lock();
    let done = EcBus::new(ports).restore_bios().is_ok();
    if locked {
        mutexes.unlock();
    }
    done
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

/// The driver starts on demand, and it is up to its users to demand it.
fn start_service() {
    let name = wide(SERVICE_NAME);
    // SAFETY: null-terminated name, handles checked. If this fails, opening the device will too.
    unsafe {
        let manager = OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT);
        if manager.is_null() {
            return;
        }
        let manager = ScHandle(manager);
        let service = OpenServiceW(manager.0, name.as_ptr(), SERVICE_START);
        if !service.is_null() {
            let service = ScHandle(service);
            StartServiceW(service.0, 0, null());
        }
    }
}

struct ScHandle(SC_HANDLE);

impl Drop for ScHandle {
    fn drop(&mut self) {
        // SAFETY: we own the handle.
        unsafe { CloseServiceHandle(self.0) };
    }
}

/// One open handle to the driver. Each can load one module.
struct Device(HANDLE);

// SAFETY: a file handle may be used from any thread.
unsafe impl Send for Device {}

impl Device {
    fn open() -> Result<Self, String> {
        Self::try_open()
            .or_else(|_| {
                start_service();
                Self::try_open()
            })
            .map_err(|code| match code {
                ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => NOT_INSTALLED.into(),
                ERROR_ACCESS_DENIED => "Administrator rights are required".into(),
                code => format!("Cannot open the PawnIO driver: {}", os_error(code)),
            })
    }

    fn try_open() -> Result<Self, u32> {
        let mut error = ERROR_FILE_NOT_FOUND;
        for path in DEVICE_PATHS {
            let path = wide(path);
            // SAFETY: the path is null-terminated.
            let handle = unsafe {
                CreateFileW(
                    path.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    null(),
                    OPEN_EXISTING,
                    0,
                    null_mut(),
                )
            };
            if handle != INVALID_HANDLE_VALUE {
                return Ok(Self(handle));
            }
            match last_error() {
                ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => {}
                code => error = code,
            }
        }
        Err(error)
    }

    fn control(&self, code: u32, input: &[u8], output: &mut [u64]) -> Result<(), u32> {
        let size = size_of_val(output) as u32;
        let mut returned = 0;
        // SAFETY: the buffers are valid for the lengths given, and the call is synchronous.
        let ok = unsafe {
            DeviceIoControl(
                self.0,
                code,
                input.as_ptr().cast(),
                input.len() as u32,
                output.as_mut_ptr().cast(),
                size,
                &mut returned,
                null_mut(),
            )
        };
        match ok {
            0 => Err(last_error()),
            _ if returned != size => Err(ERROR_BAD_LENGTH),
            _ => Ok(()),
        }
    }

    fn execute(&self, function: &str, input: &[u64], output: &mut [u64]) -> Result<(), u32> {
        self.control(IOCTL_EXECUTE_FN, &encode_call(function, input), output)
    }

    fn load(&self, module: &Path) -> Result<(), String> {
        let blob = std::fs::read(module).map_err(|e| e.to_string())?;
        self.control(IOCTL_LOAD_BINARY, &blob, &mut [])
            .map_err(|code| os_error(code).to_string())
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: we own the handle.
        unsafe { CloseHandle(self.0) };
    }
}

fn encode_call(function: &str, input: &[u64]) -> Vec<u8> {
    debug_assert!(function.len() < FN_NAME_LENGTH);
    let mut call = function.as_bytes().to_vec();
    call.resize(FN_NAME_LENGTH, 0);
    call.extend(input.iter().flat_map(|value| value.to_le_bytes()));
    call
}

/// The modules only let us at the ports of one interface each.
struct Ports {
    lpc: Option<Device>,
    acpi: Option<Device>,
}

impl Ports {
    fn open() -> Result<Self, String> {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        Self::open_modules(exe.parent().unwrap_or(Path::new(".")))
    }

    fn open_modules(directory: &Path) -> Result<Self, String> {
        let mut problems = vec![];
        let mut open = |file: &str| -> Result<Option<Device>, String> {
            let device = Device::open()?;
            Ok(match device.load(&directory.join(file)) {
                Ok(()) => Some(device),
                Err(error) => {
                    problems.push(format!("{file}: {error}"));
                    None
                }
            })
        };
        // The first refuses machines without that interface.
        let lpc = open("LpcThinkpadEC.bin")?;
        let acpi = open("LpcACPIEC.bin")?;
        if lpc.is_none() && acpi.is_none() {
            return Err(format!(
                "PawnIO did not accept its modules, which must be next to the program. {}",
                problems.join("; ")
            ));
        }
        Ok(Self { lpc, acpi })
    }

    fn device(&self, port: u16) -> Result<&Device, EcError> {
        match port {
            0x1600..=0x161F => &self.lpc,
            _ => &self.acpi,
        }
        .as_ref()
        .ok_or(EcError::Port(ERROR_NOT_SUPPORTED))
    }
}

impl PortIo for Ports {
    fn supports(&self, interface: Interface) -> bool {
        self.device(interface.control()).is_ok()
    }

    fn inb(&mut self, port: u16) -> Result<u8, EcError> {
        let mut value = [0];
        self.device(port)?
            .execute("ioctl_pio_read", &[port.into()], &mut value)
            .map_err(EcError::Port)?;
        Ok(value[0] as u8)
    }

    fn outb(&mut self, port: u16, value: u8) -> Result<(), EcError> {
        self.device(port)?
            .execute("ioctl_pio_write", &[port.into(), value.into()], &mut [])
            .map_err(EcError::Port)
    }

    fn stall_us(&mut self, us: u32) {
        let end = Instant::now() + Duration::from_micros(us.into());
        while Instant::now() < end {
            std::hint::spin_loop();
        }
    }

    fn sleep_ms(&mut self, ms: u32) {
        std::thread::sleep(Duration::from_millis(ms.into()));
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

struct Mutexes(Vec<Mutex>);

impl Mutexes {
    fn create() -> Self {
        Self(
            EC_MUTEXES
                .iter()
                .filter_map(|name| Mutex::create(name))
                .collect(),
        )
    }

    /// Takes all of them or none.
    fn lock(&self) -> bool {
        for (i, mutex) in self.0.iter().enumerate() {
            if !mutex.lock() {
                self.0[..i].iter().for_each(Mutex::unlock);
                return false;
            }
        }
        true
    }

    fn unlock(&self) {
        self.0.iter().for_each(Mutex::unlock);
    }
}

struct PawnEc {
    bus: GuardedBus<Ports>,
    mutexes: Mutexes,
}

impl Ec for PawnEc {
    fn read(&mut self, register: u8) -> Result<u8, EcFailure> {
        self.bus.read(register)
    }

    fn write(&mut self, register: u8, value: u8) -> Result<(), EcFailure> {
        self.bus.write(register, value)
    }

    fn read_twr(&mut self) -> Result<[u8; 16], EcFailure> {
        self.bus.read_twr()
    }

    fn sleep_ms(&mut self, ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }

    fn lock(&mut self) -> Result<(), EcFailure> {
        self.bus.check_watchdog()?;
        if self.mutexes.lock() {
            Ok(())
        } else {
            Err(EcFailure("another program is using the EC".into()))
        }
    }

    fn unlock(&mut self) {
        self.mutexes.unlock();
    }
}

impl Drop for PawnEc {
    fn drop(&mut self) {
        let locked = self.mutexes.lock();
        self.bus.hand_back();
        if locked {
            self.mutexes.unlock();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_pawnios_interface() {
        // Values of CTL_CODE() in PawnIO's pawnio_um.h.
        assert_eq!(IOCTL_LOAD_BINARY, 0xA1B2_2084);
        assert_eq!(IOCTL_EXECUTE_FN, 0xA1B2_2104);
        let call = encode_call("ioctl_pio_write", &[0x1604, 0x80]);
        assert_eq!(call.len(), 48);
        assert_eq!(&call[..16], b"ioctl_pio_write\0");
        assert_eq!(call[32..34], [0x04, 0x16]);
        assert_eq!(call[40], 0x80);
    }

    /// CI runs this with the real, signed driver. A virtual machine has no EC, so nothing answers,
    /// but it shows that the driver loads, accepts a signed module and executes our calls.
    #[test]
    #[ignore = "needs PawnIO and administrator rights"]
    fn works_with_the_installed_driver() {
        let modules = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../pawnio");
        let mut ports = Ports::open_modules(&modules).unwrap();
        assert!(ports.supports(Interface::Acpi));
        let status = ports.inb(Interface::Acpi.control()).unwrap();
        println!("status of the ACPI EC port: {status:#04x}");

        let acpi = ports.acpi.as_ref().unwrap();
        let forbidden = acpi.execute("ioctl_pio_read", &[0x70], &mut [0]);
        assert_eq!(forbidden, Err(ERROR_ACCESS_DENIED));

        if check_machine().is_err() {
            assert!(!ports.supports(Interface::Lpc), "not a ThinkPad");
            assert!(matches!(ports.inb(0x1604), Err(EcError::Port(_))));
        }
        assert!(Ports::open_modules(Path::new("nowhere")).is_err());
    }
}

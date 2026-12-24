//! `tpfan_ec.sys`: the only part of tpfanctrl that runs in the kernel.
//!
//! It deliberately does very little:
//! * administrators only, one client at a time;
//! * no raw port or memory access is exposed, only EC register reads and fan register writes;
//! * when the client goes away for any reason, crash included, the fan is handed back to the
//!   firmware.

#![no_std]
#![no_main]

mod nt;

use core::cell::UnsafeCell;
use core::panic::PanicInfo;
use core::ptr::{null, null_mut};

use nt::*;
use tpfan_ec::abi::{self, RequestError};
use tpfan_ec::{EcBus, EcError, PortIo};

struct Ports;

impl PortIo for Ports {
    fn inb(&mut self, port: u16) -> u8 {
        let value: u8;
        // SAFETY: the EC crate only touches the EC's own ports, and we run in ring 0.
        unsafe {
            core::arch::asm!("in al, dx", in("dx") port, out("al") value,
                options(nomem, nostack, preserves_flags));
        }
        value
    }

    fn outb(&mut self, port: u16, value: u8) {
        // SAFETY: as above.
        unsafe {
            core::arch::asm!("out dx, al", in("dx") port, in("al") value,
                options(nomem, nostack, preserves_flags));
        }
    }

    fn stall_us(&mut self, us: u32) {
        // SAFETY: callable at any IRQL.
        unsafe { KeStallExecutionProcessor(us) }
    }

    fn sleep_ms(&mut self, ms: u32) {
        // Negative means relative, in units of 100 ns.
        let interval = -i64::from(ms) * 10_000;
        // SAFETY: every caller runs at PASSIVE_LEVEL or holds only a KMUTEX (APC_LEVEL at most).
        unsafe {
            KeDelayExecutionThread(KERNEL_MODE, 0, &interval);
        }
    }
}

struct Global {
    mutex: UnsafeCell<KMutex>,
    ec: UnsafeCell<EcBus<Ports>>,
}

// SAFETY: `ec` is only reached through `with_ec`, which holds `mutex`.
unsafe impl Sync for Global {}

static GLOBAL: Global = Global {
    mutex: UnsafeCell::new(KMutex::zeroed()),
    ec: UnsafeCell::new(EcBus::new(Ports)),
};

/// Runs `f` with exclusive access to the EC. Must be called at PASSIVE_LEVEL and not be nested.
fn with_ec<R>(f: impl FnOnce(&mut EcBus<Ports>) -> R) -> R {
    // SAFETY: the mutex was initialised in `driver_entry` before any request could arrive, and it
    // makes the mutable borrow unique.
    unsafe {
        KeWaitForSingleObject(GLOBAL.mutex.get().cast(), 0, KERNEL_MODE, 0, null());
        let result = f(&mut *GLOBAL.ec.get());
        KeReleaseMutex(GLOBAL.mutex.get(), 0);
        result
    }
}

fn hand_back_fan() {
    with_ec(|ec| {
        if ec.is_overridden() {
            let _ = ec.restore_bios();
        }
    });
}

/// # Safety
/// Called once by the kernel with a valid driver object.
#[unsafe(no_mangle)]
unsafe extern "system" fn driver_entry(
    driver: *mut DriverObject,
    _registry_path: *const UnicodeString,
) -> NtStatus {
    unsafe {
        KeInitializeMutex(GLOBAL.mutex.get(), 0);

        let name = UnicodeString::new(&DEVICE_NAME);
        let link = UnicodeString::new(&LINK_NAME);
        let mut device = null_mut();
        let status = IoCreateDevice(
            driver,
            0,
            &name,
            abi::DEVICE_TYPE,
            FILE_DEVICE_SECURE_OPEN,
            1, // exclusive
            &mut device,
        );
        if status < 0 {
            return status;
        }
        let status = IoCreateSymbolicLink(&link, &name);
        if status < 0 {
            IoDeleteDevice(device);
            return status;
        }

        (*driver).major_function[IRP_MJ_CREATE] = Some(on_create);
        (*driver).major_function[IRP_MJ_CLOSE] = Some(on_close);
        (*driver).major_function[IRP_MJ_CLEANUP] = Some(on_cleanup);
        (*driver).major_function[IRP_MJ_DEVICE_CONTROL] = Some(on_device_control);
        (*driver).driver_unload = Some(on_unload);
    }
    STATUS_SUCCESS
}

unsafe extern "system" fn on_unload(driver: *mut DriverObject) {
    hand_back_fan();
    unsafe {
        IoDeleteSymbolicLink(&UnicodeString::new(&LINK_NAME));
        IoDeleteDevice((*driver).device_object);
    }
}

unsafe extern "system" fn on_create(_: *mut DeviceObject, irp: *mut Irp) -> NtStatus {
    let status = if caller_is_admin() {
        STATUS_SUCCESS
    } else {
        STATUS_ACCESS_DENIED
    };
    unsafe { complete(irp, status, 0) }
}

unsafe extern "system" fn on_close(_: *mut DeviceObject, irp: *mut Irp) -> NtStatus {
    unsafe { complete(irp, STATUS_SUCCESS, 0) }
}

/// The last handle was closed, by the client or by Windows cleaning up after it.
unsafe extern "system" fn on_cleanup(_: *mut DeviceObject, irp: *mut Irp) -> NtStatus {
    hand_back_fan();
    unsafe { complete(irp, STATUS_SUCCESS, 0) }
}

unsafe extern "system" fn on_device_control(_: *mut DeviceObject, irp: *mut Irp) -> NtStatus {
    unsafe {
        let request = (*(*irp).current_stack_location).device_io_control;
        let input_len = request.input_buffer_length as usize;
        let output_len = request.output_buffer_length as usize;
        let system_buffer = (*irp).system_buffer;
        // METHOD_BUFFERED: the I/O manager allocated max(input, output) bytes and copied the
        // input in. The buffer is null when both lengths are zero.
        let buffer = if system_buffer.is_null() {
            &mut [][..]
        } else {
            core::slice::from_raw_parts_mut(system_buffer, input_len.max(output_len))
        };

        let result =
            with_ec(|ec| abi::dispatch(ec, request.io_control_code, buffer, input_len, output_len));
        match result {
            Ok(written) => complete(irp, STATUS_SUCCESS, written),
            Err(error) => complete(irp, to_status(error), 0),
        }
    }
}

fn to_status(error: RequestError) -> NtStatus {
    match error {
        RequestError::UnknownCode => STATUS_INVALID_DEVICE_REQUEST,
        RequestError::BadLength => STATUS_INVALID_PARAMETER,
        RequestError::Ec(EcError::Timeout) => STATUS_IO_TIMEOUT,
        RequestError::Ec(EcError::Denied) => STATUS_ACCESS_DENIED,
    }
}

/// The device's default security descriptor would let ordinary users in.
fn caller_is_admin() -> bool {
    unsafe {
        let mut subject = SecuritySubjectContext::zeroed();
        SeCaptureSubjectContext(&mut subject);
        SeLockSubjectContext(&mut subject);
        let token = if subject.client_token.is_null() {
            subject.primary_token
        } else {
            subject.client_token
        };
        let admin = SeTokenIsAdmin(token) != 0;
        SeUnlockSubjectContext(&mut subject);
        SeReleaseSubjectContext(&mut subject);
        admin
    }
}

unsafe fn complete(irp: *mut Irp, status: NtStatus, information: usize) -> NtStatus {
    unsafe {
        (*irp).io_status.status = status;
        (*irp).io_status.information = information;
        IofCompleteRequest(irp, 0);
    }
    status
}

const fn utf16<const N: usize>(text: &str) -> [u16; N] {
    let bytes = text.as_bytes();
    assert!(bytes.len() == N);
    let mut out = [0; N];
    let mut i = 0;
    while i < N {
        assert!(bytes[i].is_ascii());
        out[i] = bytes[i] as u16;
        i += 1;
    }
    out
}

static DEVICE_NAME: [u16; abi::NT_DEVICE_NAME.len()] = utf16(abi::NT_DEVICE_NAME);
static LINK_NAME: [u16; abi::DOS_DEVICE_NAME.len()] = utf16(abi::DOS_DEVICE_NAME);

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    // MANUALLY_INITIATED_CRASH1, with "TPFN" as the first parameter to identify us in a dump.
    unsafe { KeBugCheckEx(0xDEAD_DEAD, 0x5450_464E, 0, 0, 0) }
}

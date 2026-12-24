//! The handful of kernel declarations we need, so that the build does not require the WDK.
//!
//! Layouts are x64 only and are checked twice: below at compile time, and in CI against the real
//! WDK headers by `tests/layout.c`.

use core::ffi::c_void;
use core::mem::offset_of;

#[cfg(not(target_arch = "x86_64"))]
compile_error!("the driver only supports x64");

pub type NtStatus = i32;

pub const STATUS_SUCCESS: NtStatus = 0;
pub const STATUS_INVALID_PARAMETER: NtStatus = 0xC000_000D_u32 as i32;
pub const STATUS_INVALID_DEVICE_REQUEST: NtStatus = 0xC000_0010_u32 as i32;
pub const STATUS_ACCESS_DENIED: NtStatus = 0xC000_0022_u32 as i32;
pub const STATUS_IO_TIMEOUT: NtStatus = 0xC000_00B5_u32 as i32;

pub const IRP_MJ_CREATE: usize = 0x00;
pub const IRP_MJ_CLOSE: usize = 0x02;
pub const IRP_MJ_DEVICE_CONTROL: usize = 0x0E;
pub const IRP_MJ_CLEANUP: usize = 0x12;

pub const FILE_DEVICE_SECURE_OPEN: u32 = 0x100;
pub const KERNEL_MODE: i8 = 0;

#[repr(C)]
pub struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *const u16,
}

impl UnicodeString {
    pub const fn new(text: &'static [u16]) -> Self {
        let bytes = (text.len() * 2) as u16;
        Self {
            length: bytes,
            maximum_length: bytes,
            buffer: text.as_ptr(),
        }
    }
}

/// Opaque; only its size and alignment matter.
#[repr(C, align(8))]
pub struct KMutex([u8; 0x38]);

impl KMutex {
    pub const fn zeroed() -> Self {
        Self([0; 0x38])
    }
}

pub enum DeviceObject {}

pub type Dispatch = unsafe extern "system" fn(*mut DeviceObject, *mut Irp) -> NtStatus;

#[repr(C)]
pub struct DriverObject {
    _type_size: u64,
    pub device_object: *mut DeviceObject,
    _reserved: [u8; 0x58],
    pub driver_unload: Option<unsafe extern "system" fn(*mut DriverObject)>,
    pub major_function: [Option<Dispatch>; 28],
}

#[repr(C)]
pub struct IoStatusBlock {
    pub status: NtStatus,
    pub information: usize,
}

/// Leading part of `IRP`.
#[repr(C)]
pub struct Irp {
    _head: [u8; 0x18],
    pub system_buffer: *mut u8,
    _list: [u8; 0x10],
    pub io_status: IoStatusBlock,
    _middle: [u8; 0x78],
    pub current_stack_location: *mut IoStackLocation,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DeviceIoControl {
    pub output_buffer_length: u32,
    _pad0: u32,
    pub input_buffer_length: u32,
    _pad1: u32,
    pub io_control_code: u32,
    _pad2: u32,
}

/// Leading part of `IO_STACK_LOCATION`.
#[repr(C)]
pub struct IoStackLocation {
    _head: u64,
    pub device_io_control: DeviceIoControl,
}

#[repr(C)]
pub struct SecuritySubjectContext {
    pub client_token: *mut c_void,
    _impersonation_level: i32,
    pub primary_token: *mut c_void,
    _process_audit_id: *mut c_void,
}

impl SecuritySubjectContext {
    pub const fn zeroed() -> Self {
        Self {
            client_token: core::ptr::null_mut(),
            _impersonation_level: 0,
            primary_token: core::ptr::null_mut(),
            _process_audit_id: core::ptr::null_mut(),
        }
    }
}

// Keep in sync with tests/layout.c.
const _: () = {
    assert!(offset_of!(DriverObject, device_object) == 0x08);
    assert!(offset_of!(DriverObject, driver_unload) == 0x68);
    assert!(offset_of!(DriverObject, major_function) == 0x70);
    assert!(size_of::<DriverObject>() == 0x150);
    assert!(offset_of!(Irp, system_buffer) == 0x18);
    assert!(offset_of!(Irp, io_status) == 0x30);
    assert!(offset_of!(IoStatusBlock, information) == 0x08);
    assert!(offset_of!(Irp, current_stack_location) == 0xB8);
    assert!(offset_of!(IoStackLocation, device_io_control) == 0x08);
    assert!(offset_of!(DeviceIoControl, input_buffer_length) == 0x08);
    assert!(offset_of!(DeviceIoControl, io_control_code) == 0x10);
    assert!(offset_of!(SecuritySubjectContext, primary_token) == 0x10);
    assert!(size_of::<SecuritySubjectContext>() == 0x20);
    assert!(size_of::<KMutex>() == 0x38);
    assert!(size_of::<UnicodeString>() == 0x10);
};

#[link(name = "ntoskrnl.exe", kind = "raw-dylib", modifiers = "+verbatim")]
unsafe extern "system" {
    pub fn IoCreateDevice(
        driver: *mut DriverObject,
        extension_size: u32,
        name: *const UnicodeString,
        device_type: u32,
        characteristics: u32,
        exclusive: u8,
        device: *mut *mut DeviceObject,
    ) -> NtStatus;
    pub fn IoDeleteDevice(device: *mut DeviceObject);
    pub fn IoCreateSymbolicLink(
        link: *const UnicodeString,
        target: *const UnicodeString,
    ) -> NtStatus;
    pub fn IoDeleteSymbolicLink(link: *const UnicodeString) -> NtStatus;
    pub fn IofCompleteRequest(irp: *mut Irp, priority_boost: i8);

    pub fn KeInitializeMutex(mutex: *mut KMutex, level: u32);
    pub fn KeReleaseMutex(mutex: *mut KMutex, wait: u8) -> i32;
    pub fn KeWaitForSingleObject(
        object: *mut c_void,
        reason: i32,
        mode: i8,
        alertable: u8,
        timeout: *const i64,
    ) -> NtStatus;
    pub fn KeDelayExecutionThread(mode: i8, alertable: u8, interval: *const i64) -> NtStatus;
    pub fn KeBugCheckEx(code: u32, p1: usize, p2: usize, p3: usize, p4: usize) -> !;

    pub fn SeCaptureSubjectContext(context: *mut SecuritySubjectContext);
    pub fn SeLockSubjectContext(context: *mut SecuritySubjectContext);
    pub fn SeUnlockSubjectContext(context: *mut SecuritySubjectContext);
    pub fn SeReleaseSubjectContext(context: *mut SecuritySubjectContext);
    pub fn SeTokenIsAdmin(token: *mut c_void) -> u8;
}

// The compiler emits calls to these; the kernel provides them.
#[allow(dead_code)]
#[link(name = "ntoskrnl.exe", kind = "raw-dylib", modifiers = "+verbatim")]
unsafe extern "C" {
    fn memcpy(dest: *mut c_void, src: *const c_void, len: usize) -> *mut c_void;
    fn memset(dest: *mut c_void, value: i32, len: usize) -> *mut c_void;
}

// Lives in the HAL on Windows 10 before 2004; later versions forward it to the kernel.
#[link(name = "HAL.dll", kind = "raw-dylib", modifiers = "+verbatim")]
unsafe extern "system" {
    pub fn KeStallExecutionProcessor(microseconds: u32);
}

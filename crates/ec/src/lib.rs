//! ThinkPad embedded controller (EC) access.
//!
//! This crate is `no_std` and has no dependencies because it runs inside the kernel driver. All
//! hardware access goes through [`PortIo`], so the same code is tested on any host.

#![no_std]
#![forbid(unsafe_code)]

#[cfg(test)]
extern crate std;

pub mod abi;
mod bus;

pub use bus::{EcBus, EcError, Interface, PortIo};

/// EC registers used for fan control.
pub mod reg {
    /// Fan control: bit 7 = automatic (BIOS), bit 6 = full speed, bits 0-2 = level.
    pub const FAN: u8 = 0x2F;
    /// Selects which fan [`FAN`] and [`FAN_RPM_LO`] refer to: 0 or 1.
    pub const FAN_SELECT: u8 = 0x31;
    pub const FAN_RPM_LO: u8 = 0x84;
    pub const FAN_RPM_HI: u8 = 0x85;
    /// First of eight temperature sensors.
    pub const TEMP0: u8 = 0x78;
    /// First of four extended temperature sensors.
    pub const TEMP1: u8 = 0xC0;
}

/// Fan control value that hands the fan back to the firmware.
pub const FAN_BIOS: u8 = 0x80;

/// The only register writes the driver will perform.
///
/// The EC also controls charging, power and lighting, so everything unrelated to the fan is
/// refused in the kernel, no matter what the caller asks for.
pub const fn write_allowed(register: u8, value: u8) -> bool {
    match register {
        reg::FAN => true,
        reg::FAN_SELECT => value <= 1,
        _ => false,
    }
}

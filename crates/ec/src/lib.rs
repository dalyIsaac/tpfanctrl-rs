//! ThinkPad embedded controller (EC) access.
//!
//! All hardware access goes through [`PortIo`], so the protocol is tested without any hardware.

#![forbid(unsafe_code)]

mod bus;

pub use bus::{EcBus, EcError, Interface, PortIo};

/// EC registers used for fan control.
pub mod reg {
    /// Fan control: bit 7 = automatic (BIOS), bit 6 = full speed, bits 0-2 = level.
    pub const FAN: u8 = 0x2F;
    /// Bit 0 selects which fan [`FAN`] and [`FAN_RPM_LO`] refer to. The other bits belong to the
    /// firmware; [`EcBus::write`](crate::EcBus::write) keeps them.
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

/// The only register writes that are ever sent.
///
/// The EC also controls charging, power and lighting, so a mistake elsewhere in the program must
/// not be able to reach those registers.
pub const fn write_allowed(register: u8, value: u8) -> bool {
    match register {
        reg::FAN => true,
        reg::FAN_SELECT => value <= 1,
        _ => false,
    }
}

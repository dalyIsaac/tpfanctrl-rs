//! The contract between the app and the kernel driver.

use crate::{EcBus, EcError, PortIo};

/// Bumped on every incompatible change; the app refuses a driver with another version.
pub const VERSION: u32 = 1;

pub const SERVICE_NAME: &str = "TpFanEc";
pub const DRIVER_FILE: &str = "tpfan_ec.sys";
/// Path that user mode opens.
pub const DEVICE_PATH: &str = r"\\.\TpFanEc";
pub const NT_DEVICE_NAME: &str = r"\Device\TpFanEc";
pub const DOS_DEVICE_NAME: &str = r"\DosDevices\TpFanEc";

/// First device type available to third parties.
pub const DEVICE_TYPE: u32 = 0x8000;

/// `CTL_CODE` with `METHOD_BUFFERED` and read + write access.
const fn ctl(function: u32) -> u32 {
    DEVICE_TYPE << 16 | 3 << 14 | (0x800 + function) << 2
}

/// Out: `VERSION` as little-endian `u32`.
pub const IOCTL_VERSION: u32 = ctl(0);
/// In: register. Out: value.
pub const IOCTL_READ: u32 = ctl(1);
/// In: register, value.
pub const IOCTL_WRITE: u32 = ctl(2);
/// Out: 16 bytes from the two-way registers.
pub const IOCTL_READ_TWR: u32 = ctl(3);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestError {
    UnknownCode,
    /// The input or output buffer has the wrong size.
    BadLength,
    Ec(EcError),
}

impl From<EcError> for RequestError {
    fn from(error: EcError) -> Self {
        Self::Ec(error)
    }
}

/// Executes one request. `buffer` holds the input and receives the output, as with
/// `METHOD_BUFFERED`. Returns the number of output bytes.
pub fn dispatch<P: PortIo>(
    ec: &mut EcBus<P>,
    code: u32,
    buffer: &mut [u8],
    input_len: usize,
    output_len: usize,
) -> Result<usize, RequestError> {
    let (want_in, want_out) = match code {
        IOCTL_VERSION => (0, 4),
        IOCTL_READ => (1, 1),
        IOCTL_WRITE => (2, 0),
        IOCTL_READ_TWR => (0, 16),
        _ => return Err(RequestError::UnknownCode),
    };
    if input_len != want_in || output_len != want_out {
        return Err(RequestError::BadLength);
    }
    let buffer = buffer
        .get_mut(..want_in.max(want_out))
        .ok_or(RequestError::BadLength)?;

    match (code, &mut *buffer) {
        (IOCTL_READ, [byte]) => *byte = ec.read(*byte)?,
        (IOCTL_WRITE, [register, value]) => ec.write(*register, *value)?,
        (IOCTL_READ_TWR, out) => out.copy_from_slice(&ec.read_twr()?),
        (_, out) => out.copy_from_slice(&VERSION.to_le_bytes()),
    }
    Ok(want_out)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dead;
    impl PortIo for Dead {
        fn inb(&mut self, _: u16) -> u8 {
            0xFF
        }
        fn outb(&mut self, _: u16, _: u8) {}
        fn stall_us(&mut self, _: u32) {}
        fn sleep_ms(&mut self, _: u32) {}
    }

    #[test]
    fn control_codes_are_stable() {
        assert_eq!(IOCTL_VERSION, 0x8000_E000);
        assert_eq!(IOCTL_READ, 0x8000_E004);
        assert_eq!(IOCTL_WRITE, 0x8000_E008);
        assert_eq!(IOCTL_READ_TWR, 0x8000_E00C);
    }

    #[test]
    fn answers_the_version_query() {
        let mut buffer = [0; 4];
        let result = dispatch(&mut EcBus::new(Dead), IOCTL_VERSION, &mut buffer, 0, 4);
        assert_eq!(result, Ok(4));
        assert_eq!(u32::from_le_bytes(buffer), VERSION);
    }

    #[test]
    fn rejects_malformed_requests() {
        let mut ec = EcBus::new(Dead);
        let mut buf = [0; 64];
        for code in [IOCTL_VERSION, IOCTL_READ, IOCTL_WRITE, IOCTL_READ_TWR] {
            assert_eq!(
                dispatch(&mut ec, code, &mut buf, 64, 64),
                Err(RequestError::BadLength)
            );
            assert_eq!(
                dispatch(&mut ec, code, &mut [], 0, 0),
                Err(RequestError::BadLength)
            );
        }
        // Lengths that do not match the real buffer must not panic: this runs in the kernel.
        assert_eq!(
            dispatch(&mut ec, IOCTL_VERSION, &mut [], 0, 4),
            Err(RequestError::BadLength)
        );
        assert_eq!(
            dispatch(&mut ec, 0x1234, &mut buf, 0, 0),
            Err(RequestError::UnknownCode)
        );
    }

    #[test]
    fn write_allowlist_applies_to_requests() {
        let mut buf = [0x3B, 0x10];
        assert_eq!(
            dispatch(&mut EcBus::new(Dead), IOCTL_WRITE, &mut buf, 2, 0),
            Err(RequestError::Ec(EcError::Denied))
        );
    }
}

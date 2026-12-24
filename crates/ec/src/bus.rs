use crate::{FAN_BIOS, reg, write_allowed};

const OBF: u8 = 0x01; // output buffer full: the EC has a byte for us
const IBF: u8 = 0x02; // input buffer full: the EC has not consumed our last byte

const CMD_READ: u8 = 0x80;
const CMD_WRITE: u8 = 0x81;

const TWR_BASE: u16 = 0x1610;
const TWR_LAST: u16 = 0x161F;
const TWR_STATUS: u16 = 0x1604;

/// Raw port access plus the two ways of waiting.
pub trait PortIo {
    /// Whether the ports of `interface` can be reached at all.
    fn supports(&self, _interface: Interface) -> bool {
        true
    }
    fn inb(&mut self, port: u16) -> Result<u8, EcError>;
    fn outb(&mut self, port: u16, value: u8) -> Result<(), EcError>;
    /// Busy-wait. Only used for very short delays.
    fn stall_us(&mut self, us: u32);
    /// Yield the CPU.
    fn sleep_ms(&mut self, ms: u32);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EcError {
    /// The EC did not respond in time.
    Timeout,
    /// The register or value is not on the fan-control allowlist.
    Denied,
    /// The EC took a write, but did not act on it.
    Ignored,
    /// The driver refused a port access. Contains the operating system's error code.
    Port(u32),
}

/// The two port pairs on which ThinkPads expose the EC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Interface {
    /// ThinkPad-specific LPC channel. Preferred, as Windows' own ACPI driver does not use it.
    Lpc,
    /// Standard ACPI EC ports.
    Acpi,
}

impl Interface {
    pub const fn control(self) -> u16 {
        match self {
            Interface::Lpc => 0x1604,
            Interface::Acpi => 0x66,
        }
    }

    pub const fn data(self) -> u16 {
        match self {
            Interface::Lpc => 0x1600,
            Interface::Acpi => 0x62,
        }
    }

    const fn other(self) -> Self {
        match self {
            Interface::Lpc => Interface::Acpi,
            Interface::Acpi => Interface::Lpc,
        }
    }
}

/// Runs EC transactions, finds the working interface, and remembers whether a fan is currently
/// overridden so that it can be handed back to the firmware.
pub struct EcBus<P> {
    io: P,
    interface: Interface,
    /// Whether the last read on `interface` succeeded. Writes check that first.
    verified: bool,
    /// How many failed reads in a row it takes to try the other interface.
    patience: u8,
    /// `None` if a selection has failed halfway.
    selected_fan: Option<u8>,
    /// Selecting the second fan has worked before, so it has to work again.
    keeps_selection: bool,
    /// Whether each fan may be at a level other than the firmware's because of us.
    overridden: [bool; 2],
    /// Whether each fan was told to follow the firmware since, but has not confirmed that yet.
    released: [bool; 2],
}

impl<P: PortIo> EcBus<P> {
    pub fn new(io: P) -> Self {
        let interface = if io.supports(Interface::Lpc) {
            Interface::Lpc
        } else {
            Interface::Acpi
        };
        Self {
            io,
            interface,
            verified: false,
            patience: 1,
            selected_fan: None,
            keeps_selection: false,
            overridden: [false; 2],
            released: [false; 2],
        }
    }

    pub fn interface(&self) -> Interface {
        self.interface
    }

    pub fn io(&mut self) -> &mut P {
        &mut self.io
    }

    /// Whether a fan may still be at a level we have set. Writing [`FAN_BIOS`] is not enough to
    /// change that: the EC must also report it when [`reg::FAN`] is read afterwards.
    pub fn is_overridden(&self) -> bool {
        self.overridden[0] || self.overridden[1]
    }

    pub fn read(&mut self, register: u8) -> Result<u8, EcError> {
        let result = self.read_raw(register);
        match result {
            Ok(value) => {
                if register == reg::FAN
                    && value & FAN_BIOS != 0
                    && let Some(fan) = self.selected_fan.map(usize::from)
                    && self.released[fan]
                {
                    self.overridden[fan] = false;
                }
                self.verified = true;
                // An interface that has worked is not given up because of a single timeout.
                self.patience = 3;
            }
            Err(_) => {
                self.verified = false;
                self.patience = self.patience.saturating_sub(1);
                if self.patience == 0 && self.io.supports(self.interface.other()) {
                    self.interface = self.interface.other();
                }
            }
        }
        result
    }

    pub fn write(&mut self, register: u8, value: u8) -> Result<(), EcError> {
        if !write_allowed(register, value) {
            return Err(EcError::Denied);
        }
        if !self.verified {
            // Never write to ports that have not proved to be an EC.
            self.read(reg::FAN)?;
        }
        if register == reg::FAN_SELECT {
            return self.select_fan(value);
        }
        if self.selected_fan.is_none() {
            self.select_fan(0)?;
        }
        let fan = usize::from(self.selected_fan.unwrap_or(0));
        let release = value & FAN_BIOS != 0;
        // Even a write that fails may have landed.
        self.released[fan] = release;
        self.overridden[fan] |= !release;
        self.write_raw(register, value)
    }

    /// Success means that two readings agree on the selection: a level that goes to the wrong fan
    /// would look right when it is read back.
    fn select_fan(&mut self, fan: u8) -> Result<(), EcError> {
        self.selected_fan = None;
        for attempt in 0..4 {
            if attempt >= 2 {
                self.io.sleep_ms(10); // in case the EC is slow to show the change
            }
            let current = self.read(reg::FAN_SELECT)?;
            if self.read(reg::FAN_SELECT)? != current {
                continue; // one of them is wrong, and must not be written back
            }
            if current & 1 == fan {
                self.selected_fan = Some(fan);
                self.keeps_selection |= fan == 1;
                return Ok(());
            }
            if attempt < 3 {
                // Only bit 0 selects the fan; the rest is the firmware's.
                self.write_raw(reg::FAN_SELECT, current & !1 | fan)?;
            }
        }
        if fan == 1 && !self.keeps_selection {
            // Some models with one fan do not keep the bit. What is meant for the second fan then
            // goes to the first, which does no harm.
            self.selected_fan = Some(0);
            return Ok(());
        }
        Err(EcError::Ignored)
    }

    /// Hands both fans back to the firmware. Retries, as this is the last line of defence when the
    /// app disappears.
    pub fn restore_bios(&mut self) -> Result<(), EcError> {
        let mut result = Err(EcError::Timeout);
        for attempt in 0..5 {
            if attempt > 0 {
                self.io.sleep_ms(100);
            }
            // One fan failing must not keep the other from being handed back.
            let [second, first] = [1, 0].map(|fan| self.restore_fan(fan));
            result = match (first, second) {
                (Ok(true), Ok(true)) => return Ok(()),
                // Models with one fan may report anything for the second. As far as we know it is
                // still overridden, though.
                (Ok(true), Ok(false)) if attempt == 4 => return Ok(()),
                (Err(error), _) | (_, Err(error)) => Err(error),
                _ => Err(EcError::Ignored),
            };
        }
        result
    }

    /// Returns whether the fan reports that the firmware is in control.
    fn restore_fan(&mut self, fan: u8) -> Result<bool, EcError> {
        self.write(reg::FAN_SELECT, fan)?;
        self.write(reg::FAN, FAN_BIOS)?;
        // The EC may need time to act on it before the other fan is selected.
        self.io.sleep_ms(100);
        Ok(self.read(reg::FAN)? & FAN_BIOS != 0 && self.selected_fan == Some(fan))
    }

    /// Reads 16 bytes through the two-way registers used by some older models (`UseTWR=1`).
    pub fn read_twr(&mut self) -> Result<[u8; 16], EcError> {
        for _ in 0..2 {
            for _ in 0..100 {
                let status = self.io.inb(TWR_STATUS)?;
                if status == 0 {
                    break;
                }
                if status & 0x50 != 0 {
                    self.io.inb(TWR_LAST)?; // discard output nobody collected
                }
                self.io.sleep_ms(10);
            }

            self.io.outb(TWR_BASE, 0x20)?;
            if self.io.inb(TWR_STATUS)? & 0x20 == 0 {
                continue;
            }
            for port in TWR_BASE + 1..=TWR_LAST {
                self.io.outb(port, 0)?;
            }

            let mut ready = false;
            for _ in 0..1000 {
                if self.io.inb(TWR_STATUS)? == 0x50 {
                    ready = true;
                    break;
                }
                self.io.stall_us(10);
            }
            if ready {
                let mut out = [0; 16];
                for (port, byte) in (TWR_BASE..).zip(out.iter_mut()) {
                    *byte = self.io.inb(port)?;
                }
                return Ok(out);
            }
        }
        Err(EcError::Timeout)
    }

    fn read_raw(&mut self, register: u8) -> Result<u8, EcError> {
        self.begin()?;
        self.io.outb(self.interface.control(), CMD_READ)?;
        self.wait(IBF, false)?;
        self.io.outb(self.interface.data(), register)?;
        self.wait(IBF, false)?;
        // Without this wait a slow EC would hand us the previous byte: a wrong temperature.
        self.wait(OBF, true)?;
        self.io.inb(self.interface.data())
    }

    fn write_raw(&mut self, register: u8, value: u8) -> Result<(), EcError> {
        self.begin()?;
        self.io.outb(self.interface.control(), CMD_WRITE)?;
        self.wait(IBF, false)?;
        self.io.outb(self.interface.data(), register)?;
        self.wait(IBF, false)?;
        self.io.outb(self.interface.data(), value)?;
        self.wait(IBF, false)
    }

    fn begin(&mut self) -> Result<(), EcError> {
        let result = self.wait(IBF | OBF, false);
        if result == Err(EcError::Timeout)
            && self.io.inb(self.interface.control())? & (IBF | OBF) == OBF
        {
            // A byte has been sitting there for the whole timeout, so its reader is gone.
            // Drop it, or the interface would stay blocked for good.
            self.io.inb(self.interface.data())?;
        }
        result
    }

    /// Waits up to about a second for all `flags` to be clear, or any to be set.
    fn wait(&mut self, flags: u8, set: bool) -> Result<(), EcError> {
        // The EC normally answers within microseconds, so spin briefly before sleeping.
        for attempt in 0..200 {
            if (self.io.inb(self.interface.control())? & flags != 0) == set {
                return Ok(());
            }
            if attempt < 100 {
                self.io.stall_us(10);
            } else {
                self.io.sleep_ms(10);
            }
        }
        Err(EcError::Timeout)
    }
}

#[cfg(kani)]
mod proofs;

#[cfg(test)]
mod tests {
    use super::*;
    /// An EC behind one or both port pairs, modelled at the level of its status flags.
    struct FakeEc {
        regs: [u8; 256],
        lpc: bool,
        acpi: bool,
        input: Vec<u8>,
        output: Option<u8>,
        ibf_polls: u32,
        obf_polls: u32,
        latency: u32,
        writes: Vec<(u8, u8)>,
        slept_ms: u32,
        twr_active: bool,
        /// The driver gives no access to the LPC ports.
        acpi_only: bool,
    }

    impl FakeEc {
        fn new(lpc: bool, acpi: bool) -> Self {
            let mut regs = [0; 256];
            regs[usize::from(reg::FAN)] = FAN_BIOS;
            regs[usize::from(reg::TEMP0)] = 47;
            Self {
                regs,
                lpc,
                acpi,
                input: Vec::new(),
                output: None,
                ibf_polls: 0,
                obf_polls: 0,
                latency: 3,
                writes: Vec::new(),
                slept_ms: 0,
                twr_active: false,
                acpi_only: false,
            }
        }

        fn decode(&self, port: u16) -> Option<bool> {
            match port {
                0x1604 if self.lpc => Some(true),
                0x1600 if self.lpc => Some(false),
                0x66 if self.acpi => Some(true),
                0x62 if self.acpi => Some(false),
                _ => None,
            }
        }

        fn process(&mut self) {
            match self.input[..] {
                [CMD_READ, r] => {
                    self.output = Some(self.regs[usize::from(r)]);
                    self.obf_polls = self.latency;
                    self.input.clear();
                }
                [CMD_WRITE, r, v] => {
                    self.regs[usize::from(r)] = v;
                    self.writes.push((r, v));
                    self.input.clear();
                }
                _ => {}
            }
        }
    }

    impl PortIo for FakeEc {
        fn supports(&self, interface: Interface) -> bool {
            interface == Interface::Acpi || !self.acpi_only
        }

        fn inb(&mut self, port: u16) -> Result<u8, EcError> {
            if self.twr_active {
                return Ok(match port {
                    TWR_STATUS => 0x50,
                    TWR_BASE..=TWR_LAST => (port - TWR_BASE) as u8 + 40,
                    _ => 0xFF,
                });
            }
            Ok(match self.decode(port) {
                Some(true) => {
                    let mut status = 0;
                    if self.ibf_polls > 0 {
                        self.ibf_polls -= 1;
                        status |= IBF;
                    } else if self.output.is_some() {
                        if self.obf_polls > 0 {
                            self.obf_polls -= 1;
                        } else {
                            status |= OBF;
                        }
                    }
                    status
                }
                Some(false) if self.obf_polls > 0 => 0xEE, // the previous byte
                Some(false) => self.output.take().unwrap_or(0xEE),
                None => 0xFF,
            })
        }

        fn outb(&mut self, port: u16, value: u8) -> Result<(), EcError> {
            if let Some(is_control) = self.decode(port) {
                assert_eq!(self.ibf_polls, 0, "wrote while the input buffer was full");
                assert_eq!(is_control, self.input.is_empty(), "command/data mix-up");
                self.input.push(value);
                self.ibf_polls = self.latency;
                self.process();
            }
            Ok(())
        }

        fn stall_us(&mut self, _: u32) {}

        fn sleep_ms(&mut self, ms: u32) {
            self.slept_ms += ms;
        }
    }

    #[test]
    fn reads_a_register_and_waits_for_the_answer() {
        let mut ec = EcBus::new(FakeEc::new(true, true));
        assert_eq!(ec.read(reg::TEMP0), Ok(47));
        assert_eq!(ec.interface(), Interface::Lpc);
        assert_eq!(ec.io().slept_ms, 0, "a responsive EC must not cost a sleep");
    }

    #[test]
    fn falls_back_to_the_acpi_ports() {
        let mut ec = EcBus::new(FakeEc::new(false, true));
        assert_eq!(ec.read(reg::TEMP0), Err(EcError::Timeout));
        assert_eq!(ec.read(reg::TEMP0), Ok(47));
        assert_eq!(ec.interface(), Interface::Acpi);
    }

    #[test]
    fn uses_only_ports_the_driver_offers() {
        let mut fake = FakeEc::new(false, true);
        fake.acpi_only = true;
        let mut ec = EcBus::new(fake);
        assert_eq!(ec.read(reg::TEMP0), Ok(47));
        ec.io().acpi = false;
        assert_eq!(ec.read(reg::TEMP0), Err(EcError::Timeout));
        assert_eq!(ec.interface(), Interface::Acpi);
    }

    #[test]
    fn selecting_a_fan_keeps_the_firmwares_bits() {
        let mut fake = FakeEc::new(true, true);
        fake.regs[usize::from(reg::FAN_SELECT)] = 0xA4;
        let mut ec = EcBus::new(fake);
        ec.read(reg::FAN).unwrap();
        ec.write(reg::FAN_SELECT, 0).unwrap();
        assert!(ec.io().writes.is_empty(), "already selected");
        ec.write(reg::FAN_SELECT, 1).unwrap();
        ec.write(reg::FAN_SELECT, 0).unwrap();
        assert_eq!(
            ec.io().writes,
            [(reg::FAN_SELECT, 0xA5), (reg::FAN_SELECT, 0xA4)]
        );
    }

    #[test]
    fn missing_ec_times_out_within_a_second() {
        let mut ec = EcBus::new(FakeEc::new(false, false));
        assert_eq!(ec.read(reg::TEMP0), Err(EcError::Timeout));
        assert!(ec.io().slept_ms <= 1000);
    }

    #[test]
    fn finds_the_ec_before_the_first_write() {
        let mut ec = EcBus::new(FakeEc::new(false, true));
        assert_eq!(ec.write(reg::FAN, 0), Err(EcError::Timeout));
        assert!(ec.io().writes.is_empty(), "nothing answered on these ports");
        ec.write(reg::FAN, 0).unwrap();
        assert_eq!(ec.io().writes, [(reg::FAN, 0)]);
    }

    #[test]
    fn each_fan_gets_time_to_be_handed_back() {
        let mut ec = EcBus::new(FakeEc::new(true, true));
        ec.restore_bios().unwrap();
        assert!(ec.io().slept_ms >= 200);
    }

    #[test]
    fn single_timeouts_do_not_change_the_interface() {
        let mut ec = EcBus::new(FakeEc::new(true, true));
        ec.read(reg::TEMP0).unwrap();
        ec.io().lpc = false;
        assert!(ec.read(reg::TEMP0).is_err());
        ec.io().lpc = true;
        assert_eq!(ec.read(reg::TEMP0), Ok(47));
        assert_eq!(ec.interface(), Interface::Lpc);
        ec.io().lpc = false;
        for _ in 0..3 {
            assert!(ec.read(reg::TEMP0).is_err());
        }
        assert_eq!(ec.read(reg::TEMP0), Ok(47));
        assert_eq!(ec.interface(), Interface::Acpi);
    }

    #[test]
    fn only_fan_registers_are_writable() {
        for register in 0..=255u8 {
            let allowed = matches!(register, reg::FAN | reg::FAN_SELECT);
            assert_eq!(write_allowed(register, 0), allowed, "{register:#x}");
        }
        assert!(!write_allowed(reg::FAN_SELECT, 2));

        let mut ec = EcBus::new(FakeEc::new(true, true));
        ec.read(reg::FAN).unwrap();
        assert_eq!(ec.write(0x3B, 0xFF), Err(EcError::Denied));
        assert!(ec.io().writes.is_empty());
    }

    #[test]
    fn tracks_overrides_per_fan() {
        let mut ec = EcBus::new(FakeEc::new(true, true));
        ec.read(reg::FAN).unwrap();
        assert!(!ec.is_overridden());
        ec.write(reg::FAN_SELECT, 1).unwrap();
        ec.write(reg::FAN, 3).unwrap();
        ec.write(reg::FAN_SELECT, 0).unwrap();
        ec.write(reg::FAN, FAN_BIOS).unwrap();
        ec.read(reg::FAN).unwrap();
        assert!(ec.is_overridden(), "fan 2 is still overridden");
        ec.write(reg::FAN_SELECT, 1).unwrap();
        ec.write(reg::FAN, FAN_BIOS).unwrap();
        assert!(ec.is_overridden(), "not confirmed yet");
        ec.read(reg::FAN).unwrap();
        assert!(!ec.is_overridden());
    }

    #[test]
    fn only_a_fan_we_have_released_can_confirm_that() {
        let mut ec = EcBus::new(FakeEc::new(true, true));
        ec.write(reg::FAN, 3).unwrap();
        // Something else has changed the level, or the reading is wrong.
        ec.io().regs[usize::from(reg::FAN)] = FAN_BIOS;
        ec.read(reg::FAN).unwrap();
        assert!(ec.is_overridden());
    }

    #[test]
    fn restore_hands_both_fans_back() {
        let mut ec = EcBus::new(FakeEc::new(false, true));
        let _ = ec.read(reg::FAN);
        ec.read(reg::FAN).unwrap();
        ec.write(reg::FAN, 0).unwrap();
        ec.io().writes.clear();
        ec.restore_bios().unwrap();
        assert_eq!(
            ec.io().writes,
            [
                (reg::FAN_SELECT, 1),
                (reg::FAN, FAN_BIOS),
                (reg::FAN_SELECT, 0),
                (reg::FAN, FAN_BIOS)
            ]
        );
        assert!(!ec.is_overridden());
    }

    #[test]
    fn recovers_from_a_byte_nobody_collected() {
        let mut fake = FakeEc::new(true, false);
        fake.output = Some(99);
        let mut ec = EcBus::new(fake);
        assert_eq!(ec.read(reg::TEMP0), Err(EcError::Timeout)); // LPC blocked, gets drained
        assert_eq!(ec.read(reg::TEMP0), Err(EcError::Timeout)); // no ACPI pair here
        assert_eq!(ec.read(reg::TEMP0), Ok(47));
    }

    #[test]
    fn reads_the_two_way_registers() {
        let mut fake = FakeEc::new(false, false);
        assert_eq!(
            EcBus::new(FakeEc::new(true, true)).read_twr(),
            Err(EcError::Timeout)
        );
        // 0x50 has bit 0x20 clear; model an EC that acknowledges and then has data.
        struct Twr(FakeEc, u32);
        impl PortIo for Twr {
            fn inb(&mut self, port: u16) -> Result<u8, EcError> {
                if port == TWR_STATUS {
                    self.1 += 1;
                    return Ok(match self.1 {
                        1 => 0,
                        2 => 0x20,
                        _ => 0x50,
                    });
                }
                self.0.inb(port)
            }
            fn outb(&mut self, _: u16, _: u8) -> Result<(), EcError> {
                Ok(())
            }
            fn stall_us(&mut self, _: u32) {}
            fn sleep_ms(&mut self, _: u32) {}
        }
        fake.twr_active = true;
        let out = EcBus::new(Twr(fake, 0)).read_twr().unwrap();
        assert_eq!(out[0], 40);
        assert_eq!(out[15], 55);
    }
}

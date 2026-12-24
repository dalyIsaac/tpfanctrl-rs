//! Proofs with [Kani](https://model-checking.github.io/kani/): `cargo kani -p tpfan-ec`.
//!
//! The EC is modelled at the level of its ports. Any port access may fail, and any register write
//! may get lost. What is proved for one operation from *every* state that satisfies the invariant
//! holds for every sequence of operations.

use super::*;

struct Model {
    fans: [u8; 2],
    select: u8,
    /// Models with one fan may not keep the bit that selects the second.
    keeps_selection: bool,
    /// Whether we have set the fan to a level of our own since the firmware last had it.
    ours: [bool; 2],
    command: u8,
    register: Option<u8>,
    output: Option<u8>,
    failures: u8,
    lost_writes: u8,
}

impl Model {
    fn any(failures: u8, lost_writes: u8) -> Self {
        let select = kani::any();
        let keeps_selection = kani::any();
        kani::assume(keeps_selection || select & 1 == 0);
        Self {
            fans: kani::any(),
            select,
            keeps_selection,
            ours: kani::any(),
            command: 0,
            register: None,
            output: None,
            failures,
            lost_writes,
        }
    }

    fn selected(&self) -> usize {
        usize::from(self.select & 1)
    }

    fn fails(&mut self) -> bool {
        if self.failures == 0 || !kani::any::<bool>() {
            return false;
        }
        self.failures -= 1;
        self.register = None;
        self.output = None;
        true
    }

    fn write(&mut self, register: u8, value: u8) {
        assert!(
            register == reg::FAN || register == reg::FAN_SELECT,
            "only the fan registers are ever written"
        );
        if register == reg::FAN_SELECT {
            assert!(
                (value ^ self.select) & !1 == 0,
                "the firmware's bits are kept"
            );
        }
        if self.lost_writes > 0 && kani::any() {
            self.lost_writes -= 1;
        } else if register == reg::FAN {
            self.fans[self.selected()] = value;
            self.ours[self.selected()] = value & FAN_BIOS == 0;
        } else if self.keeps_selection {
            self.select = value;
        }
    }
}

impl PortIo for Model {
    fn supports(&self, interface: Interface) -> bool {
        interface == Interface::Lpc
    }

    fn inb(&mut self, port: u16) -> Result<u8, EcError> {
        if self.fails() {
            return Err(EcError::Port(5));
        }
        if port == Interface::Lpc.control() {
            return Ok(if self.output.is_some() { OBF } else { 0 });
        }
        Ok(self.output.take().unwrap())
    }

    fn outb(&mut self, port: u16, value: u8) -> Result<(), EcError> {
        if self.fails() {
            return Err(EcError::Port(5));
        }
        if port == Interface::Lpc.control() {
            self.command = value;
            self.register = None;
            return Ok(());
        }
        match (self.command, self.register) {
            (CMD_READ, _) => {
                self.output = Some(match value {
                    reg::FAN => self.fans[self.selected()],
                    reg::FAN_SELECT => self.select,
                    _ => kani::any(),
                });
            }
            (_, None) => self.register = Some(value),
            (_, Some(register)) => {
                self.register = None;
                self.write(register, value);
            }
        }
        Ok(())
    }

    fn stall_us(&mut self, _: u32) {}
    fn sleep_ms(&mut self, _: u32) {}
}

/// A bus in any state in which it may be between two operations.
fn any_bus(failures: u8, lost_writes: u8) -> EcBus<Model> {
    let mut bus = EcBus::new(Model::any(failures, lost_writes));
    bus.verified = kani::any();
    bus.patience = kani::any();
    bus.selected_fan = kani::any();
    bus.keeps_selection = kani::any();
    bus.overridden = kani::any();
    bus.released = kani::any();
    kani::assume(invariant(&bus));
    bus
}

/// `is_overridden` never says "no" while a fan is at a level of ours: a fan at such a level is known to be overridden, and the selected fan is the one we think.
fn invariant(bus: &EcBus<Model>) -> bool {
    let known = |fan: usize| !bus.io.ours[fan] || bus.overridden[fan];
    let selection = bus.selected_fan.is_none_or(|fan| fan == bus.io.select & 1);
    // `ours` says what we did, `fans` what the level is now.
    let consistent = |fan: usize| !bus.io.ours[fan] || bus.io.fans[fan] & FAN_BIOS == 0;
    // Otherwise the second fan could not have been set.
    let second = bus.keeps_selection || !bus.overridden[1] && bus.selected_fan != Some(1);
    second && known(0) && known(1) && selection && consistent(0) && consistent(1)
}

#[kani::proof]
fn a_new_bus_satisfies_the_invariant() {
    let mut model = Model::any(0, 0);
    model.ours = [false; 2];
    assert!(invariant(&EcBus::new(model)));
}

#[kani::proof]
#[kani::unwind(6)]
fn other_registers_are_never_written() {
    let mut bus = any_bus(0, 0);
    let (register, value) = (kani::any(), kani::any());
    kani::assume(!write_allowed(register, value));
    assert!(bus.write(register, value) == Err(EcError::Denied));
    assert!(register != reg::FAN);
}

// The next ones include that the firmware's bits are kept: see `Model::write`.

#[kani::proof]
#[kani::unwind(6)]
fn selecting_a_fan_keeps_the_invariant() {
    let mut bus = any_bus(1, 4);
    let _ = bus.write(reg::FAN_SELECT, kani::any());
    assert!(invariant(&bus));
}

#[kani::proof]
#[kani::unwind(6)]
fn setting_the_selected_fan_keeps_the_invariant() {
    let mut bus = any_bus(1, 1);
    kani::assume(bus.selected_fan.is_some());
    let _ = bus.write(reg::FAN, kani::any());
    assert!(invariant(&bus));
}

#[kani::proof]
#[kani::unwind(6)]
fn setting_a_fan_selects_one_first() {
    let mut bus = any_bus(1, 1);
    bus.selected_fan = None;
    let _ = bus.write(reg::FAN, kani::any());
    assert!(invariant(&bus));
}

#[kani::proof]
#[kani::unwind(6)]
fn reading_keeps_the_invariant() {
    let mut bus = any_bus(1, 0);
    let _ = bus.read(kani::any());
    assert!(invariant(&bus));
}

#[kani::proof]
#[kani::unwind(6)]
fn success_of_a_write_means_the_right_fan() {
    let mut bus = any_bus(0, 4);
    kani::assume(bus.io.keeps_selection);
    let fan: u8 = kani::any();
    kani::assume(fan <= 1);
    if bus.write(reg::FAN_SELECT, fan).is_ok() && bus.selected_fan == Some(fan) {
        assert!(bus.io.select & 1 == fan);
    }
}

/// The retries around this are tested with every possible pair of faults in `tpfan-core`.
#[kani::proof]
#[kani::unwind(6)]
fn a_confirmed_hand_back_is_real() {
    let mut bus = any_bus(0, 4);
    let fan: u8 = kani::any();
    kani::assume(fan <= 1);
    if bus.restore_fan(fan) == Ok(true) {
        assert!(bus.io.fans[usize::from(fan)] & FAN_BIOS != 0);
        assert!(!bus.overridden[usize::from(fan)]);
    }
}

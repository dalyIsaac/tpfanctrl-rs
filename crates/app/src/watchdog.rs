//! Hands the fan back to the firmware if the program crashes or is killed.
//!
//! A second process waits at the other end of a pipe. Before the fan is taken from the firmware it
//! is told so, and again when the fan has been handed back. The pipe closes when the program ends
//! for whatever reason; if the fan was not handed back by then, the second process does it.

use std::io::{self, Read, Write};

use tpfan_core::EcFailure;
use tpfan_ec::{EcBus, EcError, FAN_BIOS, PortIo, reg};

const HANDED_BACK: u8 = 0;
const OVERRIDDEN: u8 = 1;

type Pipe = Box<dyn Write + Send>;

/// The program's end of the pipe.
pub struct Watchdog {
    spawn: Box<dyn FnMut() -> io::Result<Pipe> + Send>,
    pipe: Option<Pipe>,
}

impl Watchdog {
    /// `spawn` starts the second process. It is not called before the fan is first overridden.
    pub fn new(spawn: impl FnMut() -> io::Result<Pipe> + Send + 'static) -> Self {
        Self {
            spawn: Box::new(spawn),
            pipe: None,
        }
    }

    fn tell(&mut self, overridden: bool) -> io::Result<()> {
        let state = [if overridden { OVERRIDDEN } else { HANDED_BACK }];
        if let Some(pipe) = &mut self.pipe {
            if pipe.write_all(&state).is_ok() {
                return Ok(());
            }
            // The second process is gone.
            self.pipe = None;
        }
        if overridden {
            let mut pipe = (self.spawn)()?;
            pipe.write_all(&state)?;
            self.pipe = Some(pipe);
        }
        Ok(())
    }
}

/// The second process: returns once `pipe` closes, and whether the fan has to be handed back.
pub fn wait(mut pipe: impl Read) -> bool {
    let mut state = HANDED_BACK;
    let mut buffer = [0; 64];
    loop {
        match pipe.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => state = buffer[n - 1],
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    state != HANDED_BACK
}

/// An EC bus that never overrides the fan without a watchdog.
pub struct GuardedBus<P: PortIo> {
    bus: EcBus<P>,
    watchdog: Watchdog,
}

impl<P: PortIo> GuardedBus<P> {
    pub fn new(io: P, watchdog: Watchdog) -> Self {
        Self {
            bus: EcBus::new(io),
            watchdog,
        }
    }

    pub fn read(&mut self, register: u8) -> Result<u8, EcFailure> {
        self.bus
            .read(register)
            .map_err(|e| failure(format!("read {register:#04x}"), e))
    }

    pub fn read_twr(&mut self) -> Result<[u8; 16], EcFailure> {
        self.bus
            .read_twr()
            .map_err(|e| failure("read two-way registers".into(), e))
    }

    pub fn write(&mut self, register: u8, value: u8) -> Result<(), EcFailure> {
        if register == reg::FAN && value & FAN_BIOS == 0 {
            self.watchdog.tell(true).map_err(no_watchdog)?;
        }
        let result = self
            .bus
            .write(register, value)
            .map_err(|e| failure(format!("write {register:#04x}"), e));
        self.check_watchdog()?;
        result
    }

    /// Replaces a watchdog that has died, or stands it down if it is no longer needed.
    pub fn check_watchdog(&mut self) -> Result<(), EcFailure> {
        self.watchdog
            .tell(self.bus.is_overridden())
            .map_err(no_watchdog)
    }

    /// Does nothing if the firmware is already in control.
    pub fn hand_back(&mut self) {
        if self.bus.is_overridden() && self.bus.restore_bios().is_ok() {
            let _ = self.check_watchdog();
        }
        // Otherwise the watchdog keeps trying once this process has ended.
    }
}

fn no_watchdog(error: io::Error) -> EcFailure {
    EcFailure(format!("cannot start the watchdog: {error}"))
}

fn failure(what: String, error: EcError) -> EcFailure {
    EcFailure(match error {
        EcError::Timeout => format!("{what}: the EC did not respond"),
        EcError::Denied => format!("{what}: not allowed"),
        EcError::Port(code) => {
            let error = io::Error::from_raw_os_error(code as i32);
            format!("{what}: {error}")
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Debug, PartialEq)]
    enum Event {
        Spawn,
        Tell(u8),
        Fan(u8),
    }
    use Event::*;

    #[derive(Default)]
    struct World {
        events: Vec<Event>,
        watchdog_dead: bool,
        cannot_spawn: bool,
        ec_dead: bool,
    }
    type Shared = Arc<Mutex<World>>;

    struct TestPipe(Shared);
    impl Write for TestPipe {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let mut world = self.0.lock().unwrap();
            if std::mem::take(&mut world.watchdog_dead) {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            world.events.extend(bytes.iter().map(|&b| Tell(b)));
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// A minimal EC that answers at once.
    struct TestPorts {
        world: Shared,
        input: Vec<u8>,
        output: Option<u8>,
        regs: [u8; 256],
    }
    impl PortIo for TestPorts {
        fn inb(&mut self, port: u16) -> Result<u8, EcError> {
            if self.world.lock().unwrap().ec_dead {
                return Err(EcError::Port(5));
            }
            Ok(match port {
                0x1604 => self.output.is_some().into(),
                _ => self.output.take().unwrap_or(0xFF),
            })
        }
        fn outb(&mut self, _: u16, value: u8) -> Result<(), EcError> {
            self.input.push(value);
            match self.input[..] {
                [0x80, register] => {
                    self.output = Some(self.regs[usize::from(register)]);
                    self.input.clear();
                }
                [0x81, register, value] => {
                    self.regs[usize::from(register)] = value;
                    if register == reg::FAN {
                        self.world.lock().unwrap().events.push(Fan(value));
                    }
                    self.input.clear();
                }
                _ => {}
            }
            Ok(())
        }
        fn stall_us(&mut self, _: u32) {}
        fn sleep_ms(&mut self, _: u32) {}
    }

    fn setup() -> (GuardedBus<TestPorts>, Shared) {
        let world = Shared::default();
        let shared = world.clone();
        let watchdog = Watchdog::new(move || {
            let mut world = shared.lock().unwrap();
            if world.cannot_spawn {
                return Err(io::ErrorKind::NotFound.into());
            }
            world.events.push(Spawn);
            Ok(Box::new(TestPipe(shared.clone())) as Pipe)
        });
        let ports = TestPorts {
            world: world.clone(),
            input: vec![],
            output: None,
            regs: [0; 256],
        };
        let mut bus = GuardedBus::new(ports, watchdog);
        bus.read(reg::FAN).unwrap();
        (bus, world)
    }

    fn events(world: &Shared) -> Vec<Event> {
        std::mem::take(&mut world.lock().unwrap().events)
    }

    #[test]
    fn watchdog_is_told_before_the_fan_is_overridden() {
        let (mut bus, world) = setup();
        bus.write(reg::FAN, 3).unwrap();
        assert_eq!(events(&world), [Spawn, Tell(1), Fan(3), Tell(1)]);
        bus.write(reg::FAN, FAN_BIOS).unwrap();
        assert_eq!(events(&world), [Fan(FAN_BIOS), Tell(0)]);
    }

    #[test]
    fn no_watchdog_is_needed_while_the_firmware_is_in_control() {
        let (mut bus, world) = setup();
        bus.write(reg::FAN_SELECT, 1).unwrap();
        bus.write(reg::FAN, FAN_BIOS).unwrap();
        bus.check_watchdog().unwrap();
        bus.hand_back();
        assert_eq!(events(&world), [Fan(FAN_BIOS)]);
    }

    #[test]
    fn fan_is_not_overridden_without_a_watchdog() {
        let (mut bus, world) = setup();
        world.lock().unwrap().cannot_spawn = true;
        assert!(bus.write(reg::FAN, 0).is_err());
        assert_eq!(events(&world), []);
    }

    #[test]
    fn dead_watchdog_is_replaced() {
        let (mut bus, world) = setup();
        bus.write(reg::FAN, 0).unwrap();
        events(&world);
        world.lock().unwrap().watchdog_dead = true;
        bus.check_watchdog().unwrap();
        assert_eq!(events(&world), [Spawn, Tell(1)]);
    }

    #[test]
    fn watchdog_stays_on_guard_if_handing_back_fails() {
        let (mut bus, world) = setup();
        bus.write(reg::FAN, 0).unwrap();
        events(&world);
        world.lock().unwrap().ec_dead = true;
        bus.hand_back();
        assert_eq!(events(&world), []);
        world.lock().unwrap().ec_dead = false;
        bus.hand_back();
        assert_eq!(events(&world).last(), Some(&Tell(0)));
    }

    #[test]
    fn second_process_acts_on_the_last_state() {
        assert!(!wait(&[][..]), "never overridden");
        assert!(wait(&[OVERRIDDEN][..]));
        assert!(!wait(&[OVERRIDDEN, OVERRIDDEN, HANDED_BACK][..]));
        let long: Vec<u8> = [HANDED_BACK, OVERRIDDEN].repeat(100);
        assert!(wait(&long[..]));
    }
}

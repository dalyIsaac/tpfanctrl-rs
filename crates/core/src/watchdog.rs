//! Hands the fan back to the firmware if the program crashes or is killed.
//!
//! A second process waits at the other end of a pipe. Before the fan is taken from the firmware it
//! is told so, and again when the fan has been handed back. The pipe closes when the program ends
//! for whatever reason; if the fan was not handed back by then, the second process does it. It also
//! does it if the program hangs.

use std::io::{self, Read, Write};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::thread;
use std::time::Duration;

use tpfan_ec::{EcBus, EcError, FAN_BIOS, PortIo, reg};

use crate::{Ec, EcFailure};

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

/// The second process: watches over the program at the other end of `pipe` until that ends, and
/// returns whether the fan has to be handed back then.
///
/// The program reports in every cycle. If it goes silent for `patience` while the fan is
/// overridden, it hangs, and `hand_back` is called. Should it wake up again, it takes the fan back.
pub fn watch(
    mut pipe: impl Read + Send + 'static,
    patience: Duration,
    mut hand_back: impl FnMut() -> bool,
) -> bool {
    let (send, receive) = channel();
    thread::spawn(move || {
        let mut buffer = [0; 64];
        loop {
            match pipe.read(&mut buffer) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if send.send(buffer[n - 1]).is_err() {
                        break;
                    }
                }
            }
        }
    });

    let mut state = HANDED_BACK;
    let mut wait = patience;
    loop {
        match receive.recv_timeout(wait) {
            Ok(new) => {
                state = new;
                wait = patience;
            }
            Err(RecvTimeoutError::Disconnected) => return state != HANDED_BACK,
            Err(RecvTimeoutError::Timeout) => {
                let done = state == HANDED_BACK || hand_back();
                wait = if done { patience } else { patience.min(RETRY) };
            }
        }
    }
}

const RETRY: Duration = Duration::from_secs(1);

/// Coordinates EC access with other programs.
pub trait SharedLock {
    fn lock(&self) -> bool;
    fn unlock(&self);
}

/// An EC that never overrides the fan without a watchdog, and hands it back when dropped.
pub struct GuardedEc<P: PortIo, L: SharedLock> {
    bus: EcBus<P>,
    watchdog: Watchdog,
    shared: L,
}

impl<P: PortIo, L: SharedLock> GuardedEc<P, L> {
    pub fn new(io: P, watchdog: Watchdog, shared: L) -> Self {
        Self {
            bus: EcBus::new(io),
            watchdog,
            shared,
        }
    }

    /// Replaces a watchdog that has died, or stands it down if it is no longer needed.
    fn update_watchdog(&mut self) -> Result<(), EcFailure> {
        self.watchdog
            .tell(self.bus.is_overridden())
            .map_err(|e| EcFailure(format!("cannot start the watchdog: {e}")))
    }
}

impl<P: PortIo, L: SharedLock> Ec for GuardedEc<P, L> {
    fn read(&mut self, register: u8) -> Result<u8, EcFailure> {
        let guarded = self.bus.is_overridden();
        let result = self
            .bus
            .read(register)
            .map_err(|e| failure(format!("read {register:#04x}"), e));
        if guarded && !self.bus.is_overridden() {
            // The fans have just confirmed that the firmware is in control.
            let _ = self.update_watchdog();
        }
        result
    }

    fn read_twr(&mut self) -> Result<[u8; 16], EcFailure> {
        self.bus
            .read_twr()
            .map_err(|e| failure("read two-way registers".into(), e))
    }

    fn write(&mut self, register: u8, value: u8) -> Result<(), EcFailure> {
        if register == reg::FAN && value & FAN_BIOS == 0 {
            self.watchdog
                .tell(true)
                .map_err(|e| EcFailure(format!("cannot start the watchdog: {e}")))?;
        }
        self.bus
            .write(register, value)
            .map_err(|e| failure(format!("write {register:#04x}"), e))
    }

    fn sleep_ms(&mut self, ms: u64) {
        self.bus.io().sleep_ms(ms as u32);
    }

    fn lock(&mut self) -> Result<(), EcFailure> {
        let watched = self.update_watchdog();
        let locked = self.shared.lock();
        if watched.is_err() {
            // Without a watchdog the fan must not stay overridden, whoever has the lock.
            let _ = self.bus.restore_bios();
        }
        if locked {
            Ok(())
        } else {
            Err(EcFailure("another program is using the EC".into()))
        }
    }

    fn unlock(&mut self) {
        self.shared.unlock();
    }
}

impl<P: PortIo, L: SharedLock> Drop for GuardedEc<P, L> {
    fn drop(&mut self) {
        if !self.bus.is_overridden() {
            return;
        }
        let locked = self.shared.lock();
        if self.bus.restore_bios().is_ok() {
            let _ = self.update_watchdog();
        }
        // Otherwise the watchdog keeps trying once this process has ended.
        if locked {
            self.shared.unlock();
        }
    }
}

fn failure(what: String, error: EcError) -> EcFailure {
    EcFailure(match error {
        EcError::Timeout => format!("{what}: the EC did not respond"),
        EcError::Denied => format!("{what}: not allowed"),
        EcError::Ignored => format!("{what}: the EC did not act on it"),
        EcError::Port(code) => {
            let error = io::Error::from_raw_os_error(code as i32);
            format!("{what}: {error}")
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Command, Config, Engine, Mode};
    use std::sync::{Arc, Mutex};

    #[derive(Debug, PartialEq)]
    enum Event {
        Spawn,
        Tell(u8),
        /// Fan, value
        Fan(usize, u8),
    }
    use Event::*;

    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    enum SecondFan {
        #[default]
        Real,
        /// The EC does not keep the bit that selects it.
        Unselectable,
        /// It can be selected, but the registers always have this value.
        Constant(u8),
    }

    #[derive(Default)]
    struct World {
        events: Vec<Event>,
        watchdog_dead: bool,
        cannot_spawn: bool,
        ec_dead: bool,
        /// Port accesses to refuse.
        failures: u32,
        /// Port accesses so far, and those that go wrong: reads and commands fail, and register
        /// writes get lost.
        accesses: u32,
        faults: Vec<u32>,
        /// What the watchdog was told last. `None` if it is not running.
        watchdog: Option<u8>,
        second_fan_dead: bool,
        second_fan: SecondFan,
        /// How many of the next writes to get lost: levels for the second fan, and selections.
        lost_levels: u32,
        lost_selections: u32,
        /// The port access that delivers a wrong byte, and what is wrong with it.
        garbled: Option<(u32, u8)>,
        lock_taken: bool,
        cpu: u8,
        fans: [u8; 2],
        selected: u8,
    }
    type Shared = Arc<Mutex<World>>;

    impl World {
        fn goes_wrong(&mut self) -> bool {
            self.accesses += 1;
            self.faults.contains(&self.accesses)
        }

        /// Whether nothing would hand the fan back if the program disappeared now.
        fn is_abandoned(&self) -> bool {
            let real = if self.second_fan == SecondFan::Real {
                2
            } else {
                1
            };
            let ours = self.fans[..real].iter().any(|fan| fan & FAN_BIOS == 0);
            ours && (self.watchdog != Some(OVERRIDDEN) || self.watchdog_dead)
        }
    }

    struct TestPipe(Shared);
    impl Write for TestPipe {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let mut world = self.0.lock().unwrap();
            if std::mem::take(&mut world.watchdog_dead) {
                world.watchdog = None;
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            world.events.extend(bytes.iter().map(|&b| Tell(b)));
            world.watchdog = bytes.last().copied();
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// An EC with two fans that answers at once.
    struct TestPorts {
        world: Shared,
        input: Vec<u8>,
        output: Option<u8>,
    }
    impl PortIo for TestPorts {
        fn inb(&mut self, port: u16) -> Result<u8, EcError> {
            let mut world = self.world.lock().unwrap();
            if world.ec_dead || world.failures > 0 {
                world.failures = world.failures.saturating_sub(1);
                return Err(EcError::Port(5));
            }
            if world.goes_wrong() {
                return Err(EcError::Port(5));
            }
            Ok(match port {
                0x1604 => self.output.is_some().into(),
                0x1600 => {
                    let wrong = world
                        .garbled
                        .filter(|(access, _)| *access == world.accesses);
                    self.output.take().unwrap_or(0xFF) ^ wrong.map_or(0, |(_, bits)| bits)
                }
                _ => 0xFF,
            })
        }
        fn outb(&mut self, port: u16, value: u8) -> Result<(), EcError> {
            let mut world = self.world.lock().unwrap();
            if port == 0x1604 {
                self.input.clear();
                self.output = None;
            }
            self.input.push(value);
            if world.goes_wrong() {
                // The third byte of a command completes a register write.
                return match self.input.len() {
                    3 => Ok(()),
                    _ => Err(EcError::Port(5)),
                };
            }
            let selected = usize::from(world.selected & 1);
            match self.input[..] {
                [0x80, register] => {
                    let fan = world.fans[selected];
                    self.output = Some(match (register, world.second_fan) {
                        (
                            reg::FAN | reg::FAN_RPM_LO | reg::FAN_RPM_HI,
                            SecondFan::Constant(value),
                        ) if selected == 1 => value,
                        (register, _) => match register {
                            reg::FAN => fan,
                            reg::FAN_SELECT => world.selected,
                            reg::FAN_RPM_HI if fan & 0x7F != 0 => 0x0B,
                            reg::TEMP0 => world.cpu,
                            _ => 0,
                        },
                    });
                }
                [0x81, reg::FAN_SELECT, value] => {
                    if world.lost_selections > 0 {
                        world.lost_selections -= 1;
                    } else if world.second_fan != SecondFan::Unselectable {
                        world.selected = value;
                    }
                }
                [0x81, reg::FAN, value] => {
                    if selected == 1 && world.second_fan_dead {
                        return Err(EcError::Port(5));
                    }
                    if selected == 1 && world.lost_levels > 0 {
                        world.lost_levels -= 1;
                        return Ok(());
                    }
                    world.fans[selected] = value;
                    world.events.push(Fan(selected, value));
                }
                _ => {}
            }
            Ok(())
        }
        fn stall_us(&mut self, _: u32) {}
        fn sleep_ms(&mut self, _: u32) {}
    }

    struct TestLock(Shared);
    impl SharedLock for TestLock {
        fn lock(&self) -> bool {
            !self.0.lock().unwrap().lock_taken
        }
        fn unlock(&self) {}
    }

    type TestEc = GuardedEc<TestPorts, TestLock>;

    fn setup() -> (TestEc, Shared) {
        let world = Shared::default();
        world.lock().unwrap().fans = [FAN_BIOS; 2];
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
        };
        let ec = GuardedEc::new(ports, watchdog, TestLock(world.clone()));
        (ec, world)
    }

    fn events(world: &Shared) -> Vec<Event> {
        std::mem::take(&mut world.lock().unwrap().events)
    }

    #[test]
    fn watchdog_is_told_before_the_fan_is_overridden() {
        let (mut ec, world) = setup();
        ec.write(reg::FAN, 3).unwrap();
        assert_eq!(events(&world), [Spawn, Tell(1), Fan(0, 3)]);
        ec.write(reg::FAN, FAN_BIOS).unwrap();
        assert_eq!(events(&world), [Fan(0, FAN_BIOS)]);
        ec.read(reg::FAN).unwrap();
        assert_eq!(events(&world), [Tell(0)]);
    }

    #[test]
    fn no_watchdog_is_needed_while_the_firmware_is_in_control() {
        let (mut ec, world) = setup();
        ec.write(reg::FAN_SELECT, 1).unwrap();
        ec.write(reg::FAN, FAN_BIOS).unwrap();
        ec.lock().unwrap();
        drop(ec);
        assert_eq!(events(&world), [Fan(1, FAN_BIOS)]);
    }

    #[test]
    fn fan_is_not_overridden_without_a_watchdog() {
        let (mut ec, world) = setup();
        world.lock().unwrap().cannot_spawn = true;
        assert!(ec.write(reg::FAN, 0).is_err());
        assert_eq!(events(&world), []);
    }

    #[test]
    fn dead_watchdog_is_replaced() {
        let (mut ec, world) = setup();
        ec.write(reg::FAN, 0).unwrap();
        events(&world);
        world.lock().unwrap().watchdog_dead = true;
        ec.lock().unwrap();
        assert_eq!(events(&world), [Spawn, Tell(1)]);
    }

    #[test]
    fn fan_is_handed_back_if_the_watchdog_cannot_be_replaced() {
        let (mut ec, world) = setup();
        ec.write(reg::FAN, 0).unwrap();
        {
            let mut world = world.lock().unwrap();
            world.watchdog_dead = true;
            world.cannot_spawn = true;
        }
        ec.lock().unwrap();
        // Not in the assertion, as `ec` could not be dropped if that fails.
        let fans = world.lock().unwrap().fans;
        assert_eq!(fans, [FAN_BIOS; 2]);
    }

    #[test]
    fn it_is_even_handed_back_without_the_lock() {
        let (mut ec, world) = setup();
        ec.write(reg::FAN, 0).unwrap();
        {
            let mut world = world.lock().unwrap();
            world.watchdog_dead = true;
            world.cannot_spawn = true;
            world.lock_taken = true;
        }
        assert!(ec.lock().is_err());
        let fans = world.lock().unwrap().fans;
        assert_eq!(fans, [FAN_BIOS; 2]);
    }

    #[test]
    fn dropping_hands_the_fan_back() {
        let (mut ec, world) = setup();
        ec.write(reg::FAN, 0).unwrap();
        world.lock().unwrap().lock_taken = true;
        drop(ec);
        assert_eq!(world.lock().unwrap().fans, [FAN_BIOS; 2]);
        assert_eq!(events(&world).last(), Some(&Tell(0)));
    }

    #[test]
    fn watchdog_stays_on_guard_if_handing_back_fails() {
        let (mut ec, world) = setup();
        ec.write(reg::FAN, 0).unwrap();
        events(&world);
        world.lock().unwrap().ec_dead = true;
        drop(ec);
        assert_eq!(events(&world), []);
    }

    // The real engine on top of the real EC protocol.

    fn engine(config: &str) -> (Engine<TestEc>, Shared) {
        let (ec, world) = setup();
        let text = format!("Level=50 0\nLevel=60 3\nLevel=80 7\nMaxReadErrors=3\n{config}");
        (Engine::new(ec, Config::parse(&text).0), world)
    }

    fn tick_at(engine: &mut Engine<TestEc>, world: &Shared, cpu: u8) -> [u8; 2] {
        world.lock().unwrap().cpu = cpu;
        engine.tick();
        world.lock().unwrap().fans
    }

    #[test]
    fn works_from_a_cold_start() {
        let (mut e, world) = engine("");
        assert_eq!(tick_at(&mut e, &world, 65), [3, 3]);
        assert_eq!(e.snapshot().fault, None);
        assert_eq!(tick_at(&mut e, &world, 85), [7, 7]);
        assert!(e.shut_down());
        assert_eq!(world.lock().unwrap().fans, [FAN_BIOS; 2]);
    }

    #[test]
    fn recovers_from_a_failed_port_access() {
        let (mut e, world) = engine("");
        assert_eq!(tick_at(&mut e, &world, 45), [0, 0]);
        for failures in 1..8 {
            world.lock().unwrap().failures = failures;
            tick_at(&mut e, &world, 95);
            tick_at(&mut e, &world, 95);
            assert_eq!(tick_at(&mut e, &world, 95), [7, 7], "{failures}");
            assert_eq!(tick_at(&mut e, &world, 45), [0, 0], "{failures}");
        }
    }

    #[test]
    fn guards_a_level_left_over_from_an_earlier_run() {
        let (mut e, world) = engine("");
        world.lock().unwrap().fans = [7, 7];
        assert_eq!(tick_at(&mut e, &world, 85), [7, 7]);
        assert!(events(&world).contains(&Tell(OVERRIDDEN)));
    }

    #[test]
    fn suspend_works_without_sensors() {
        let (mut e, world) = engine("");
        assert_eq!(tick_at(&mut e, &world, 45), [0, 0]);
        e.handle(Command::Suspend { suspended: true });
        assert_eq!(tick_at(&mut e, &world, 0), [FAN_BIOS; 2]);
    }

    #[test]
    fn suspend_works_while_another_program_has_the_lock() {
        let (mut e, world) = engine("");
        assert_eq!(tick_at(&mut e, &world, 45), [0, 0]);
        world.lock().unwrap().lock_taken = true;
        e.handle(Command::Suspend { suspended: true });
        assert_eq!(tick_at(&mut e, &world, 45), [FAN_BIOS; 2]);
    }

    #[test]
    fn a_failed_second_fan_is_retried() {
        let (mut e, world) = engine("");
        assert_eq!(tick_at(&mut e, &world, 45), [0, 0]);
        world.lock().unwrap().second_fan_dead = true;
        assert_eq!(tick_at(&mut e, &world, 95), [7, 0]);
        assert!(e.snapshot().fault.is_some());
        world.lock().unwrap().second_fan_dead = false;
        assert_eq!(tick_at(&mut e, &world, 95), [7, 7]);
        assert_eq!(e.snapshot().fault, None);
    }

    #[test]
    fn a_dead_second_fan_does_not_keep_the_first_from_the_firmware() {
        let (mut e, world) = engine("");
        assert_eq!(tick_at(&mut e, &world, 45), [0, 0]);
        world.lock().unwrap().second_fan_dead = true;
        assert!(!e.shut_down());
        assert_eq!(world.lock().unwrap().fans, [FAN_BIOS, 0]);
    }

    #[test]
    fn switching_to_monitoring_hands_the_fan_back() {
        let (mut e, world) = engine("Active=3\nManFanSpeed=0");
        assert_eq!(tick_at(&mut e, &world, 45), [0, 0]);
        let reload = |text: &str| Command::Reload(Box::new(Config::parse(text).0));
        e.handle(reload("Active=0"));
        assert_eq!(tick_at(&mut e, &world, 45), [FAN_BIOS; 2]);
        events(&world);
        tick_at(&mut e, &world, 95);
        let writes = events(&world).iter().any(|e| matches!(e, Fan(..)));
        assert!(!writes, "it is left alone from then on");
        e.handle(reload("Active=2\nLevel=50 0\nLevel=60 5"));
        assert_eq!(e.snapshot().mode, Mode::Smart);
        assert_eq!(tick_at(&mut e, &world, 65), [5, 5]);
    }

    /// Exhaustive, unlike the properties below.
    #[test]
    fn no_two_faults_prevent_handing_back() {
        let hand_back = |faults: Vec<u32>| {
            let (mut ec, world) = setup();
            for fan in [1, 0] {
                ec.write(reg::FAN_SELECT, fan).unwrap();
                ec.write(reg::FAN, 0).unwrap();
            }
            {
                let mut world = world.lock().unwrap();
                assert_eq!(world.fans, [0, 0]);
                world.accesses = 0;
                world.faults = faults.clone();
            }
            drop(ec);
            let world = world.lock().unwrap();
            assert_eq!(world.fans, [FAN_BIOS; 2], "{faults:?}");
            assert_eq!(world.watchdog, Some(HANDED_BACK), "{faults:?}");
            world.accesses
        };
        for first in 1..=hand_back(vec![]) {
            for second in first + 1..=hand_back(vec![first]) {
                hand_back(vec![first, second]);
            }
        }
    }

    #[test]
    fn no_wrong_byte_prevents_handing_back() {
        let hand_back = |garbled: Option<(u32, u8)>| {
            let (mut ec, world) = setup();
            for fan in [1, 0] {
                ec.write(reg::FAN_SELECT, fan).unwrap();
                ec.write(reg::FAN, 0).unwrap();
            }
            {
                let mut world = world.lock().unwrap();
                world.accesses = 0;
                world.garbled = garbled;
            }
            drop(ec);
            let world = world.lock().unwrap();
            assert_eq!(world.fans, [FAN_BIOS; 2], "{garbled:02x?}");
            world.accesses
        };
        for access in 1..=hand_back(None) {
            for bits in [1, FAN_BIOS, 0xFF] {
                hand_back(Some((access, bits)));
            }
        }
    }

    #[test]
    fn a_second_fan_that_never_turned_is_not_forgotten() {
        for lost in 1..5 {
            let (mut e, world) = engine("");
            assert_eq!(tick_at(&mut e, &world, 45), [0, 0]);
            world.lock().unwrap().lost_levels = lost;
            e.handle(Command::SetMode(Mode::Bios));
            assert_eq!(tick_at(&mut e, &world, 95), [FAN_BIOS; 2], "{lost}");
        }
    }

    /// The second process knows nothing about what has worked before.
    #[test]
    fn a_watchdog_does_not_take_one_fan_for_the_other() {
        for lost in 0..12 {
            let (ec, world) = setup();
            drop(ec);
            {
                let mut world = world.lock().unwrap();
                world.fans = [0, 0];
                world.lost_selections = lost;
            }
            let ports = TestPorts {
                world: world.clone(),
                input: vec![],
                output: None,
            };
            EcBus::new(ports).restore_bios().unwrap();
            assert_eq!(world.lock().unwrap().fans, [FAN_BIOS; 2], "{lost}");
        }
    }

    #[test]
    fn a_watchdog_is_content_with_the_only_fan() {
        for kind in [SecondFan::Constant(0), SecondFan::Unselectable] {
            let (ec, world) = setup();
            drop(ec);
            {
                let mut world = world.lock().unwrap();
                world.fans = [0, 0];
                world.second_fan = kind;
            }
            let ports = TestPorts {
                world: world.clone(),
                input: vec![],
                output: None,
            };
            assert_eq!(EcBus::new(ports).restore_bios(), Ok(()), "{kind:?}");
            assert_eq!(world.lock().unwrap().fans[0], FAN_BIOS);
        }
    }

    #[test]
    fn a_second_fan_that_could_be_selected_must_stay_selectable() {
        let (mut ec, world) = setup();
        ec.write(reg::FAN_SELECT, 1).unwrap();
        ec.write(reg::FAN_SELECT, 0).unwrap();
        world.lock().unwrap().lost_selections = 3;
        assert!(ec.write(reg::FAN_SELECT, 1).is_err());
    }

    #[test]
    fn models_with_one_fan_work() {
        let kinds = [0, 7, FAN_BIOS, 0xFF].map(SecondFan::Constant);
        for kind in kinds.into_iter().chain([SecondFan::Unselectable]) {
            let (mut e, world) = engine("");
            world.lock().unwrap().second_fan = kind;
            for (temp, level) in [(65, 3), (85, 7), (45, 0)] {
                assert_eq!(tick_at(&mut e, &world, temp)[0], level, "{kind:?}");
                assert_eq!(e.snapshot().fault, None, "{kind:?}");
                events(&world);
                tick_at(&mut e, &world, temp);
                let wrote = events(&world).iter().any(|e| matches!(e, Fan(..)));
                assert!(!wrote, "{kind:?}");
            }
            assert!(e.shut_down(), "{kind:?}");
            assert_eq!(world.lock().unwrap().fans[0], FAN_BIOS, "{kind:?}");
        }
    }

    #[test]
    fn a_wrong_byte_is_not_a_second_fan() {
        for kind in [0, 7].map(SecondFan::Constant) {
            // Returns the number of port accesses in the cycle with the wrong byte.
            let run = |garbled: Option<(u32, u8)>| {
                let (mut e, world) = engine("");
                world.lock().unwrap().second_fan = kind;
                tick_at(&mut e, &world, 65);
                {
                    let mut world = world.lock().unwrap();
                    world.accesses = 0;
                    world.garbled = garbled;
                }
                tick_at(&mut e, &world, 85);
                let accesses = world.lock().unwrap().accesses;
                tick_at(&mut e, &world, 85);
                assert_eq!(tick_at(&mut e, &world, 45)[0], 0, "{kind:?}, {garbled:?}");
                assert_eq!(e.snapshot().fault, None, "{kind:?}, {garbled:?}");
                assert!(e.shut_down(), "{kind:?}, {garbled:?}");
                accesses
            };
            for access in 1..=run(None) {
                run(Some((access, 5)));
            }
        }
    }

    #[test]
    fn a_wrong_byte_does_not_change_the_firmwares_bits() {
        let select = |garbled| {
            let (mut ec, world) = setup();
            {
                let mut world = world.lock().unwrap();
                world.selected = 0xA4;
                world.garbled = garbled;
            }
            for fan in [1, 0, 1] {
                ec.write(reg::FAN_SELECT, fan).unwrap();
            }
            let world = world.lock().unwrap();
            assert_eq!(world.selected, 0xA5, "{garbled:?}");
            world.accesses
        };
        for access in 1..=select(None) {
            for bits in [1, 0x54, 0xFF] {
                select(Some((access, bits)));
            }
        }
    }

    #[test]
    fn failing_to_hand_back_is_shown_when_only_monitoring() {
        let (mut e, world) = engine("");
        assert_eq!(tick_at(&mut e, &world, 45), [0, 0]);
        world.lock().unwrap().lost_levels = u32::MAX;
        e.handle(Command::Reload(Box::new(Config::parse("Active=0").0)));
        tick_at(&mut e, &world, 45);
        assert!(e.snapshot().fault.is_some());
        world.lock().unwrap().lost_levels = 0;
        assert_eq!(tick_at(&mut e, &world, 45), [FAN_BIOS; 2]);
        assert_eq!(e.snapshot().fault, None);
    }

    mod properties {
        use super::*;
        use crate::Command;
        use proptest::prelude::*;

        #[derive(Clone, Debug)]
        enum Step {
            Tick,
            Heat(u8),
            Do(Command),
            Reload(&'static str),
            /// Port accesses from now that go wrong.
            Faults(Vec<u32>),
            KillWatchdog,
            HoldLock(bool),
        }

        const CONFIGS: [&str; 5] = [
            "Active=0",
            "Active=1",
            "Active=3\nManFanSpeed=2",
            "Level=50 0\nLevel=60 3 5\nLevel=80 7 2 4\nLevel=90 128",
            "Level=40 1\nLevel=70 5\nLevel=70 7\nLevel=85 64\nLevel2=30 2\nMaxReadErrors=1",
        ];

        fn second_fan() -> impl Strategy<Value = SecondFan> {
            prop_oneof![
                4 => Just(SecondFan::Real),
                1 => Just(SecondFan::Unselectable),
                1 => prop::sample::select(&[0, 7, 0x80, 0xFF][..]).prop_map(SecondFan::Constant),
            ]
        }

        fn command() -> impl Strategy<Value = Command> {
            prop_oneof![
                prop_oneof![Just(Mode::Bios), Just(Mode::Smart), Just(Mode::Manual)]
                    .prop_map(Command::SetMode),
                (0..=7u8).prop_map(Command::SetManual),
                (0..3usize).prop_map(Command::SetProfile),
                any::<bool>().prop_map(|closed| Command::Lid { closed }),
                any::<bool>().prop_map(|suspended| Command::Suspend { suspended }),
            ]
        }

        fn step() -> impl Strategy<Value = Step> {
            prop_oneof![
                4 => Just(Step::Tick),
                4 => (20..110u8).prop_map(Step::Heat),
                3 => command().prop_map(Step::Do),
                1 => prop::sample::select(&CONFIGS[..]).prop_map(Step::Reload),
                3 => prop::collection::vec(1..400u32, 0..20).prop_map(Step::Faults),
                1 => Just(Step::KillWatchdog),
                1 => any::<bool>().prop_map(Step::HoldLock),
            ]
        }

        fn run(e: &mut Engine<TestEc>, world: &Shared, step: Step) {
            let mut w = world.lock().unwrap();
            match step {
                Step::Tick => {}
                Step::Heat(temp) => w.cpu = temp,
                Step::Do(command) => e.handle(command),
                Step::Reload(text) => {
                    e.handle(Command::Reload(Box::new(Config::parse(text).0)));
                }
                Step::Faults(faults) => {
                    w.accesses = 0;
                    w.faults = faults;
                }
                Step::KillWatchdog => w.watchdog_dead = w.watchdog.is_some(),
                Step::HoldLock(held) => w.lock_taken = held,
            }
            drop(w);
            e.tick();
        }

        /// Without the curve that `engine` adds.
        fn start(config: &str, second_fan: SecondFan) -> (Engine<TestEc>, Shared) {
            let (ec, world) = setup();
            world.lock().unwrap().second_fan = second_fan;
            (Engine::new(ec, Config::parse(config).0), world)
        }

        fn calm(world: &Shared) {
            let mut world = world.lock().unwrap();
            world.faults.clear();
            world.lock_taken = false;
        }

        proptest! {
            #![proptest_config(ProptestConfig {
                cases: 2000,
                failure_persistence: None,
                ..ProptestConfig::default()
            })]

            /// Whatever happens, there is always someone left to hand the fan back.
            #[test]
            fn fan_is_never_abandoned(
                config in prop::sample::select(&CONFIGS[..]),
                second_fan in second_fan(),
                steps in prop::collection::vec(step(), 1..40),
            ) {
                let (mut e, world) = start(config, second_fan);
                for step in steps {
                    run(&mut e, &world, step.clone());
                    let w = world.lock().unwrap();
                    prop_assert!(!w.is_abandoned(), "after {step:?}: {:02x?}", w.fans);
                }
                e.shut_down();
                drop(e);
                let w = world.lock().unwrap();
                prop_assert!(!w.is_abandoned(), "after the end: {:02x?}", w.fans);
            }

            /// Once the faults end, the fan soon does what the mode, lid and temperature demand.
            #[test]
            fn recovers_from_everything(
                config in prop::sample::select(&CONFIGS[..]),
                second_fan in second_fan(),
                steps in prop::collection::vec(step(), 0..30),
                temp in 20..110u8,
            ) {
                let (mut e, world) = start(config, second_fan);
                for step in steps {
                    run(&mut e, &world, step);
                }
                calm(&world);
                for _ in 0..4 {
                    tick_at(&mut e, &world, temp);
                }
                let fans = tick_at(&mut e, &world, temp);
                let s = e.snapshot();
                prop_assert_eq!(s.read_errors, 0);
                prop_assert_eq!(s.max_temp, Some(i32::from(temp)));
                prop_assert_eq!(&s.fault.as_ref().filter(|f| f.contains("accept")), &None);
                if second_fan == SecondFan::Real {
                    prop_assert_eq!(fans[0], fans[1]);
                    if fans[0] == FAN_BIOS {
                        let told = world.lock().unwrap().watchdog;
                        prop_assert_ne!(told, Some(OVERRIDDEN), "there is nothing left to guard");
                    }
                }
                if s.held || s.mode == Mode::Bios {
                    prop_assert_eq!(fans[0], FAN_BIOS);
                } else if s.mode == Mode::Manual {
                    prop_assert_eq!(fans[0], s.manual_level);
                } else {
                    let levels = &e.config().profiles[s.profile].levels;
                    // 64 and 128 are the fastest here, in this order at the end of the curves.
                    let due = levels.iter().rfind(|l| i32::from(temp) >= l.temp + l.hyst_up);
                    let due = due.map_or(0, |l| l.fan);
                    prop_assert!(fans[0] >= due, "level {} instead of {due}", fans[0]);
                }

                events(&world);
                tick_at(&mut e, &world, temp);
                let wrote = events(&world).iter().any(|e| matches!(e, Fan(..)));
                prop_assert!(!wrote, "the fan is left alone while nothing changes");
            }

            #[test]
            fn suspend_hands_the_fan_back_at_once(
                config in prop::sample::select(&CONFIGS[..]),
                second_fan in second_fan(),
                steps in prop::collection::vec(step(), 0..30),
                locked: bool,
            ) {
                let (mut e, world) = start(config, second_fan);
                for step in steps {
                    run(&mut e, &world, step);
                }
                calm(&world);
                world.lock().unwrap().lock_taken = locked;
                e.handle(Command::Suspend { suspended: true });
                e.tick();
                let fans = world.lock().unwrap().fans;
                prop_assert_eq!(fans[0], FAN_BIOS);
                if second_fan == SecondFan::Real {
                    prop_assert_eq!(fans[1], FAN_BIOS);
                }
            }
        }
    }

    const LONG: Duration = Duration::from_secs(60);

    #[test]
    fn second_process_acts_on_the_last_state() {
        let watch = |told: &[u8]| {
            let told = io::Cursor::new(told.to_vec());
            watch(told, LONG, || panic!("it does not hang"))
        };
        assert!(!watch(&[]), "never overridden");
        assert!(watch(&[OVERRIDDEN]));
        assert!(!watch(&[OVERRIDDEN, OVERRIDDEN, HANDED_BACK]));
        assert!(watch(&[HANDED_BACK, OVERRIDDEN].repeat(100)));
    }

    #[test]
    fn second_process_acts_if_the_program_hangs() {
        struct Hanging(Option<u8>, std::sync::mpsc::Receiver<()>);
        impl Read for Hanging {
            fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
                if let Some(state) = self.0.take() {
                    buffer[0] = state;
                    return Ok(1);
                }
                let _ = self.1.recv(); // until the program ends
                Ok(0)
            }
        }
        let (program, pipe) = channel();
        let mut program = Some(program);
        let mut attempts = 0;
        let patience = Duration::from_millis(20);
        let unfinished = watch(Hanging(Some(OVERRIDDEN), pipe), patience, || {
            attempts += 1;
            if attempts == 3 {
                program = None;
            }
            attempts >= 2
        });
        assert!(unfinished);
        assert!(
            attempts >= 3,
            "tries again if that fails, and later in any case"
        );

        let (program, pipe) = channel::<()>();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            drop(program);
        });
        let idle = Hanging(Some(HANDED_BACK), pipe);
        assert!(!watch(idle, patience, || panic!("nothing to hand back")));
    }
}

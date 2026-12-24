//! Reads the EC, decides what the fan should do, and does it.

use std::time::{Duration, Instant};

use tpfan_ec::reg;

use crate::config::{Config, HotkeyAction, SENSOR_COUNT};
use crate::smart::{self, BIOS, Level};
use crate::units::Unit;

/// An EC access failed. The message is for the log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EcFailure(pub String);

/// Register-level access to the embedded controller.
pub trait Ec {
    fn read(&mut self, register: u8) -> Result<u8, EcFailure>;
    fn write(&mut self, register: u8, value: u8) -> Result<(), EcFailure>;
    fn read_twr(&mut self) -> Result<[u8; 16], EcFailure>;
    fn sleep_ms(&mut self, ms: u64);
    /// Keeps other programs that know the shared EC mutex away until `unlock`.
    fn lock(&mut self) -> Result<(), EcFailure> {
        Ok(())
    }
    fn unlock(&mut self) {}
}

impl<T: Ec + ?Sized> Ec for Box<T> {
    fn read(&mut self, register: u8) -> Result<u8, EcFailure> {
        (**self).read(register)
    }
    fn write(&mut self, register: u8, value: u8) -> Result<(), EcFailure> {
        (**self).write(register, value)
    }
    fn read_twr(&mut self) -> Result<[u8; 16], EcFailure> {
        (**self).read_twr()
    }
    fn sleep_ms(&mut self, ms: u64) {
        (**self).sleep_ms(ms);
    }
    fn lock(&mut self) -> Result<(), EcFailure> {
        (**self).lock()
    }
    fn unlock(&mut self) {
        (**self).unlock();
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Bios,
    Smart,
    Manual,
}

impl Mode {
    pub fn label(self) -> &'static str {
        match self {
            Mode::Bios => "BIOS",
            Mode::Smart => "Smart",
            Mode::Manual => "Manual",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    SetMode(Mode),
    /// Switches to smart mode with the given profile.
    SetProfile(usize),
    /// Switches to manual mode with the given fan level.
    SetManual(u8),
    Hotkey(HotkeyAction),
    /// While the lid is closed the firmware controls the fan.
    Lid {
        closed: bool,
    },
    /// While the system sleeps the firmware controls the fan.
    Suspend {
        suspended: bool,
    },
    Reload(Box<Config>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SensorReading {
    pub name: String,
    pub register: u8,
    /// In °C, `None` if the sensor is not present.
    pub temp: Option<i32>,
    /// Not considered for the maximum.
    pub ignored: bool,
}

/// What the UI and the tray icon show.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    /// Whether there are current readings.
    pub ready: bool,
    pub sensors: Vec<SensorReading>,
    pub max_temp: Option<i32>,
    pub max_sensor: Option<usize>,
    pub fan_ctrl: u8,
    pub rpm: [u16; 2],
    pub mode: Mode,
    pub profile: usize,
    pub manual_level: u8,
    /// Changes are not allowed (`Active=0`).
    pub read_only: bool,
    /// The firmware has temporary control because the lid is closed or the system is suspending.
    pub held: bool,
    pub read_errors: u32,
    /// A problem the user should know about.
    pub fault: Option<String>,
    pub unit: Unit,
}

impl Snapshot {
    pub fn max_sensor_name(&self) -> &str {
        self.max_sensor
            .and_then(|i| self.sensors.get(i))
            .map_or("", |s| &s.name)
    }
}

/// One consistent set of EC readings.
struct Sample {
    fan_ctrl: [u8; 2],
    rpm: [u16; 2],
    temps: [u8; SENSOR_COUNT],
}

/// Speeds above this are glitches while the EC updates the two bytes.
const MAX_RPM: u16 = 0x1FFF;

/// How long to control the fan without readings, unless `MaxReadErrors` ends that earlier.
const BLIND_TIME: Duration = Duration::from_secs(60);

pub struct Engine<E> {
    ec: E,
    config: Config,
    snapshot: Snapshot,
    /// Smart level chosen last; `None` right after entering smart mode.
    last_level: Option<usize>,
    /// `last_level` was chosen on another curve.
    curve_changed: bool,
    lid_closed: bool,
    suspended: bool,
    /// We may have taken a fan from the firmware and not handed it back yet.
    ours: bool,
    /// The last attempt to set the fans did not succeed for both, or nothing has been set yet since
    /// the mode was entered.
    unfinished: bool,
    fan2_ctrl: Option<u8>,
    fan2_rpm: u16,
    /// How often level or speed of the second fan have changed. On a model with one fan the
    /// registers may contain anything, but that does not change.
    fan2_changes: u8,
    /// The last time everything could be read.
    last_good: Instant,
    /// The fan has been handed back because reading fails.
    gave_up: bool,
    /// Do not clear the fault before the user changes something.
    kept_fault: Option<String>,
    /// Effective mode in the previous cycle.
    previous: Option<Mode>,
    log: Vec<String>,
    beep: bool,
}

impl<E: Ec> Engine<E> {
    pub fn new(ec: E, config: Config) -> Self {
        let mut engine = Self {
            ec,
            snapshot: Snapshot {
                mode: start_mode(&config),
                manual_level: config.manual_level,
                ..Snapshot::default()
            },
            config,
            last_level: None,
            curve_changed: false,
            lid_closed: false,
            suspended: false,
            ours: false,
            unfinished: false,
            fan2_ctrl: None,
            fan2_rpm: 0,
            fan2_changes: 0,
            last_good: Instant::now(),
            gave_up: false,
            kept_fault: None,
            previous: None,
            log: vec![],
            beep: false,
        };
        engine.apply_config();
        engine
    }

    pub fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn ec(&mut self) -> &mut E {
        &mut self.ec
    }

    /// Log messages since the last call.
    pub fn take_log(&mut self) -> Vec<String> {
        std::mem::take(&mut self.log)
    }

    /// Whether the fan level changed since the last call.
    pub fn take_beep(&mut self) -> bool {
        std::mem::take(&mut self.beep)
    }

    /// Applies a command. It takes effect with the next [`tick`](Self::tick).
    pub fn handle(&mut self, command: Command) {
        self.handle_at(command, Instant::now());
    }

    fn handle_at(&mut self, command: Command, now: Instant) {
        let was_held = self.held();
        self.apply(command);
        if was_held && !self.held() {
            // The firmware was in control, so nothing has gone wrong yet.
            self.last_good = now;
            self.snapshot.read_errors = 0;
        }
    }

    fn apply(&mut self, command: Command) {
        match command {
            Command::Lid { closed } => {
                if self.lid_closed != closed {
                    self.lid_closed = closed;
                    self.log(if closed { "Lid closed" } else { "Lid opened" });
                }
            }
            Command::Suspend { suspended } => {
                if self.suspended != suspended {
                    self.suspended = suspended;
                    self.log(if suspended { "Suspending" } else { "Resumed" });
                }
            }
            Command::Reload(config) => {
                let config = *config;
                if self.snapshot.read_only || config.manual_level != self.config.manual_level {
                    self.snapshot.manual_level = config.manual_level;
                }
                let old_curve = std::mem::replace(&mut self.config, config)
                    .profiles
                    .swap_remove(self.snapshot.profile);
                if self.snapshot.read_only {
                    self.snapshot.mode = start_mode(&self.config);
                }
                self.apply_config();
                if self.snapshot.read_only {
                    // This is now the reason for the mode, not the read errors.
                    self.kept_fault = None;
                }
                self.move_to_new_curve(&old_curve.levels);
                self.log("Configuration reloaded");
            }
            _ if self.snapshot.read_only => {
                self.log("Ignored: Active=0 only allows monitoring");
            }
            command => {
                self.kept_fault = None;
                self.change_mode(command);
            }
        }
    }

    /// Keeps the position on the curve if hysteresis is what keeps the fan there. Otherwise a fan
    /// that is cooling down would stop too early. Without hysteresis, the last temperature gives
    /// the position. It counts even if it is a bit cooler by the next reading.
    fn move_to_new_curve(&mut self, old: &[Level]) {
        let new = &self.config.profiles[self.snapshot.profile].levels;
        if new == old {
            return;
        }
        self.curve_changed = true;
        let from_the_bottom = |levels| {
            smart::decide(&smart::Input {
                levels,
                temp: self.snapshot.max_temp?,
                current: 0,
                last: None,
                full_speed_is_normal: self.config.full_speed_is_normal,
            })
        };
        self.last_level = self.last_level.and_then(|last| {
            let last = old.get(last)?;
            if from_the_bottom(old).is_some_and(|i| old[i].fan == last.fan) {
                return from_the_bottom(new);
            }
            // Without a step for this fan level, it has probably got another one.
            let distance = |i: &usize| (new[*i].fan != last.fan, new[*i].temp.abs_diff(last.temp));
            (0..new.len()).min_by_key(distance)
        });
    }

    fn change_mode(&mut self, command: Command) {
        match command {
            Command::SetMode(mode) => self.set_mode(mode),
            Command::SetProfile(profile) => self.set_profile(profile),
            Command::SetManual(level) => {
                self.snapshot.manual_level = level;
                self.set_mode(Mode::Manual);
            }
            Command::Hotkey(action) => self.hotkey(action),
            Command::Lid { .. } | Command::Suspend { .. } | Command::Reload(_) => {}
        }
    }

    fn hotkey(&mut self, action: HotkeyAction) {
        let toggle = |engine: &mut Self, a, b| {
            let target = if engine.snapshot.mode == a { b } else { a };
            engine.set_mode(target);
        };
        match action {
            HotkeyAction::Bios => self.set_mode(Mode::Bios),
            HotkeyAction::Smart => self.set_mode(Mode::Smart),
            HotkeyAction::Manual => self.set_mode(Mode::Manual),
            HotkeyAction::Smart1 => self.set_profile(0),
            HotkeyAction::Smart2 => self.set_profile(1),
            HotkeyAction::ToggleBiosSmart => toggle(self, Mode::Bios, Mode::Smart),
            HotkeyAction::ToggleBiosManual => toggle(self, Mode::Bios, Mode::Manual),
            HotkeyAction::ToggleManualSmart => toggle(self, Mode::Manual, Mode::Smart),
            HotkeyAction::ToggleProfiles => self.set_profile(1 - self.snapshot.profile.min(1)),
        }
    }

    fn set_mode(&mut self, mode: Mode) {
        if self.snapshot.mode != mode {
            let from = self.snapshot.mode.label();
            self.log(format!("Mode: {from} -> {}", mode.label()));
            self.snapshot.mode = mode;
        }
    }

    fn set_profile(&mut self, profile: usize) {
        let Some(selected) = self.config.profiles.get(profile) else {
            return;
        };
        if self.snapshot.profile != profile {
            let message = format!("Profile: {}", selected.name);
            self.log(message);
            self.snapshot.profile = profile;
            self.last_level = None;
        }
        self.set_mode(Mode::Smart);
    }

    fn apply_config(&mut self) {
        let snapshot = &mut self.snapshot;
        snapshot.unit = self.config.unit;
        snapshot.read_only = self.config.active == 0;
        if snapshot.read_only {
            snapshot.mode = Mode::Bios;
        }
        if snapshot.profile >= self.config.profiles.len() {
            snapshot.profile = 0;
        }
    }

    /// One control cycle: read everything, then adjust the fan if necessary.
    pub fn tick(&mut self) {
        self.tick_at(Instant::now());
    }

    fn tick_at(&mut self, now: Instant) {
        self.snapshot.held = self.held();
        // This must not depend on whether the sensors can be read.
        if self.effective_mode() == Mode::Bios
            && (self.ours || self.unfinished && !self.snapshot.read_only)
        {
            self.set_fan("BIOS", BIOS);
        }
        let sample = match self.read_sample() {
            Ok(sample) => sample,
            Err(EcFailure(reason)) => {
                self.on_read_error(&reason, now);
                if self.gave_up {
                    self.forget_readings();
                }
                return;
            }
        };
        self.update_snapshot(sample);
        if self.snapshot.max_temp.is_none() {
            // Taking "no reading" for "cold" would stop the fan on a hot machine.
            return self.on_read_error("no sensor reports a temperature", now);
        }

        self.last_good = now;
        self.gave_up = false;
        self.snapshot.read_errors = 0;
        self.snapshot.ready = true;
        self.control();
    }

    /// Returns the fan to the firmware for good. Reports whether that worked.
    pub fn shut_down(&mut self) -> bool {
        self.snapshot.read_only && !self.ours || self.set_fan("Exit", BIOS)
    }

    /// Once this has been established, it stays: a fan that is off must not be forgotten.
    fn has_second_fan(&self) -> bool {
        self.fan2_changes >= 3
    }

    fn note_second_fan(&mut self, ctrl: u8) {
        let before = self.fan2_ctrl.replace(ctrl);
        if before.is_some_and(|before| !matches(before, ctrl)) {
            // Levels are set by us, so one that changes is proof enough.
            self.fan2_changes = 3;
        }
    }

    /// Takes two readings, as a single one can be wrong.
    fn note_second_speed(&mut self, first: u16, second: u16) {
        let changed = |rpm| rpm <= MAX_RPM && rpm != self.fan2_rpm;
        if changed(first) && changed(second) {
            self.fan2_rpm = second;
            self.fan2_changes = self.fan2_changes.saturating_add(1);
        }
    }

    fn held(&self) -> bool {
        self.lid_closed || self.suspended
    }

    fn effective_mode(&self) -> Mode {
        if self.held() {
            Mode::Bios
        } else {
            self.snapshot.mode
        }
    }

    fn on_read_error(&mut self, reason: &str, now: Instant) {
        let errors = self.snapshot.read_errors.saturating_add(1);
        self.snapshot.read_errors = errors;
        self.log(format!("Reading the EC failed ({errors}): {reason}"));

        // The fan must not stay at a fixed level for minutes, whatever the length of a cycle. A
        // few errors are needed in any case, as Windows may not have told us that it slept.
        let too_long = errors > 2 && now.saturating_duration_since(self.last_good) >= BLIND_TIME;
        if self.gave_up || errors > self.config.max_read_errors || too_long {
            if self.snapshot.mode != Mode::Bios {
                self.set_mode(Mode::Bios);
                self.kept_fault = Some(format!(
                    "Switched to BIOS mode after {errors} read errors: {reason}"
                ));
                self.snapshot.fault.clone_from(&self.kept_fault);
            } else if self.snapshot.fault.is_none() {
                self.snapshot.fault = Some(format!("Cannot read the EC: {reason}"));
            }
            let first = !self.gave_up;
            self.gave_up = true;
            // From then on, `tick` keeps trying if necessary.
            if !self.snapshot.read_only && first {
                self.set_fan("Read errors", BIOS);
            }
        }
    }

    /// Old values must not look like current ones.
    fn forget_readings(&mut self) {
        let snapshot = &mut self.snapshot;
        snapshot.ready = false;
        snapshot.max_temp = None;
        snapshot.max_sensor = None;
        snapshot.rpm = [0; 2];
        for sensor in &mut snapshot.sensors {
            sensor.temp = None;
        }
    }

    fn control(&mut self) {
        if self.snapshot.mode == Mode::Manual
            && self.snapshot.max_temp > Some(self.config.manual_exit_temp)
        {
            self.log("Too hot for manual mode");
            self.set_mode(Mode::Smart);
        }

        let mode = self.effective_mode();
        if self.previous != Some(mode) {
            self.last_level = None;
            self.previous = Some(mode);
            // Write even if the fan already has the right level: only then it is ours to guard.
            self.unfinished |= mode != Mode::Bios;
        }
        const REFUSED: &str = "The EC did not accept the fan level";
        if self.snapshot.read_only {
            // Our level can still be there if handing back has failed.
            self.snapshot.fault = self.ours.then(|| REFUSED.into());
            return;
        }

        let ok = match mode {
            Mode::Bios => self.ensure_fan("BIOS", BIOS),
            Mode::Manual => self.ensure_fan("Manual", self.snapshot.manual_level),
            Mode::Smart => self.smart(),
        };
        self.snapshot.fault = if ok {
            self.kept_fault.clone()
        } else {
            Some(REFUSED.into())
        };
    }

    fn smart(&mut self) -> bool {
        let mut current = self.snapshot.fan_ctrl;
        let Some(temp) = self.snapshot.max_temp else {
            return false;
        };
        let levels = &self.config.profiles[self.snapshot.profile].levels;
        // If something else has changed the fan, our hysteresis must not keep it that way. On a
        // changed curve, the fan level of the step that we are on may be yet to be set.
        self.last_level = self.last_level.filter(|&i| {
            levels
                .get(i)
                .is_some_and(|l| self.curve_changed || matches(l.fan, current))
        });
        if let Some(last) = self.last_level {
            // The EC can report BIOS mode in more than one way.
            current = levels[last].fan;
        }
        let decide = |last| {
            let decision = smart::decide(&smart::Input {
                levels,
                temp,
                current,
                last,
                full_speed_is_normal: self.config.full_speed_is_normal,
            });
            decision.or(last)
        };
        let Some(mut index) = decide(self.last_level) else {
            return true;
        };
        // `hyst_up` must not hold back a fan that has not come here on this curve.
        if self.curve_changed
            && let Some(due) = decide(None)
            && levels[due].fan > levels[index].fan
        {
            index = due;
        }
        let fan = levels[index].fan;
        let ok = self.ensure_fan("Smart", fan);
        if ok {
            self.last_level = Some(index);
            self.curve_changed = false;
        }
        ok
    }

    /// Sets the fans unless both are known to be at `level`.
    fn ensure_fan(&mut self, reason: &str, level: u8) -> bool {
        let done = !self.unfinished
            && matches(level, self.snapshot.fan_ctrl)
            && (!self.has_second_fan() || self.fan2_ctrl.is_some_and(|f| matches(level, f)));
        done || self.set_fan(reason, level)
    }

    /// Sets both fans and verifies the result.
    fn set_fan(&mut self, reason: &str, level: u8) -> bool {
        self.unfinished = true;
        self.ours |= level & BIOS == 0;
        let mut use_lock = true;
        let mut problem = String::new();
        for attempt in 0..5 {
            if attempt > 0 {
                self.ec.sleep_ms(300);
            }
            if use_lock && let Err(EcFailure(error)) = self.ec.lock() {
                problem = error;
                if level != BIOS {
                    continue;
                }
                // Whoever has the lock does not give it back. A fan left at some fixed level is
                // worse than disturbing them.
                use_lock = false;
            }
            // Fan 1 last, so that it stays selected.
            let [second, first] = [1, 0].map(|fan| self.write_level(fan, level));
            if use_lock {
                self.ec.unlock();
            }

            if let Ok(value) = first {
                self.snapshot.fan_ctrl = value;
            }
            if let Ok(value) = second {
                self.note_second_fan(value);
            }
            match (first, second) {
                (Err(EcFailure(error)), _) | (_, Err(EcFailure(error))) => problem = error,
                (Ok(first), Ok(second)) => {
                    let ignore_second = !self.has_second_fan() && attempt >= 1;
                    if matches(level, first) && (matches(level, second) || ignore_second) {
                        self.unfinished = false;
                        self.ours = level & BIOS == 0;
                        break;
                    }
                    problem = format!("the fans report {first:#04x} and {second:#04x}");
                }
            }
        }

        let temp = self.snapshot.max_temp.map_or(String::new(), |t| {
            format!(" at {}", self.config.unit.format(t))
        });
        let description = smart::describe_level(level);
        if self.unfinished {
            self.log(format!(
                "{reason}: setting fan to {description}{temp} FAILED: {problem}"
            ));
        } else {
            self.log(format!("{reason}: fan set to {description}{temp}"));
            self.beep = true;
        }
        !self.unfinished
    }

    /// Returns what the fan reports afterwards.
    fn write_level(&mut self, fan: u8, level: u8) -> Result<u8, EcFailure> {
        self.ec.write(reg::FAN_SELECT, fan)?;
        self.ec.write(reg::FAN, level)?;
        self.ec.sleep_ms(100);
        // One wrong byte must not look like a second fan.
        let value = self.ec.read(reg::FAN)?;
        if self.ec.read(reg::FAN)? != value {
            return Err(EcFailure("readings are inconsistent".into()));
        }
        Ok(value)
    }

    fn read_sample(&mut self) -> Result<Sample, EcFailure> {
        self.locked(|engine| {
            let mut error = EcFailure(String::new());
            for attempt in 0..3 {
                if attempt > 0 {
                    engine.ec.sleep_ms(200);
                }
                // Other EC traffic can disturb a reading, so only trust two that agree.
                let pair = engine
                    .read_once()
                    .and_then(|first| Ok((first, engine.read_once()?)));
                match pair {
                    Ok((first, second)) => match engine.disagreement(&first, &second) {
                        None => {
                            engine.note_second_speed(first.rpm[1], second.rpm[1]);
                            return Ok(second);
                        }
                        Some(register) => {
                            error = EcFailure(format!(
                                "readings of register {register:#04x} are inconsistent"
                            ));
                        }
                    },
                    Err(e) => error = e,
                }
            }
            Err(error)
        })
    }

    /// The first register for which two readings differ too much. Ignored sensors do not count, as
    /// they may not be temperatures at all.
    fn disagreement(&self, a: &Sample, b: &Sample) -> Option<u8> {
        if a.fan_ctrl != b.fan_ctrl {
            return Some(reg::FAN);
        }
        (0..SENSOR_COUNT)
            .find(|&i| !self.config.is_ignored(i) && a.temps[i].abs_diff(b.temps[i]) > 10)
            .map(sensor_register)
    }

    fn read_once(&mut self) -> Result<Sample, EcFailure> {
        let ec = &mut self.ec;
        let mut rpm = [0; 2];
        let mut fan_ctrl = [0; 2];
        // Fan 1 last, so that it stays selected.
        for fan in [1u8, 0] {
            ec.write(reg::FAN_SELECT, fan)?;
            let lo = ec.read(reg::FAN_RPM_LO)?;
            let hi = ec.read(reg::FAN_RPM_HI)?;
            rpm[usize::from(fan)] = u16::from_le_bytes([lo, hi]);
            fan_ctrl[usize::from(fan)] = ec.read(reg::FAN)?;
        }

        let mut temps = [0; SENSOR_COUNT];
        if self.config.use_twr {
            let raw = ec.read_twr()?;
            // The two-way registers have gaps at 5 and 7.
            for (temp, source) in temps
                .iter_mut()
                .zip([0, 1, 2, 3, 4, 6, 8, 9, 10, 11, 12, 13])
            {
                *temp = raw[source];
            }
        } else {
            for (i, temp) in temps.iter_mut().enumerate() {
                if i < 8 || !self.config.no_ext_sensors {
                    *temp = ec.read(sensor_register(i))?;
                }
            }
        }
        Ok(Sample {
            fan_ctrl,
            rpm,
            temps,
        })
    }

    fn update_snapshot(&mut self, sample: Sample) {
        self.note_second_fan(sample.fan_ctrl[1]);
        let config = &self.config;
        let snapshot = &mut self.snapshot;
        snapshot.fan_ctrl = sample.fan_ctrl[0];
        for (shown, rpm) in snapshot.rpm.iter_mut().zip(sample.rpm) {
            if rpm <= MAX_RPM {
                *shown = rpm;
            }
        }
        snapshot.sensors = sample
            .temps
            .iter()
            .enumerate()
            .map(|(i, &raw)| {
                // 0 and 0x80 mean "not present"; anything above cannot be a temperature.
                let temp = (1..0x80).contains(&raw).then(|| {
                    let raw = i32::from(raw);
                    if config.use_offsets {
                        config.sensor_offsets[i].apply(raw)
                    } else {
                        raw
                    }
                });
                SensorReading {
                    name: config.sensor_names[i].clone(),
                    register: sensor_register(i),
                    temp,
                    ignored: config.is_ignored(i),
                }
            })
            .collect();

        let hottest = snapshot
            .sensors
            .iter()
            .enumerate()
            .filter(|(_, s)| !s.ignored)
            .filter_map(|(i, s)| Some((i, s.temp?)))
            // On a tie the first sensor wins.
            .rev()
            .max_by_key(|&(_, temp)| temp);
        snapshot.max_sensor = hottest.map(|(i, _)| i);
        snapshot.max_temp = hottest.map(|(_, temp)| temp);
    }

    fn locked<T>(
        &mut self,
        f: impl FnOnce(&mut Self) -> Result<T, EcFailure>,
    ) -> Result<T, EcFailure> {
        self.ec.lock()?;
        let result = f(self);
        self.ec.unlock();
        result
    }

    fn log(&mut self, message: impl Into<String>) {
        self.log.push(message.into());
    }
}

fn sensor_register(index: usize) -> u8 {
    match index {
        0..8 => reg::TEMP0 + index as u8,
        _ => reg::TEMP1 + (index - 8) as u8,
    }
}

fn start_mode(config: &Config) -> Mode {
    match config.active {
        2 => Mode::Smart,
        3 => Mode::Manual,
        _ => Mode::Bios,
    }
}

/// In automatic mode the EC may use the lower bits for itself.
fn matches(wanted: u8, actual: u8) -> bool {
    if wanted & BIOS != 0 {
        actual & BIOS != 0
    } else {
        actual == wanted
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    /// Plain registers with injectable faults.
    struct Fake {
        regs: [u8; 256],
        fans: [u8; 2],
        selected: usize,
        broken: bool,
        reject_writes: bool,
        /// Values the CPU sensor returns before falling back to `regs`.
        glitches: VecDeque<u8>,
        writes: Vec<(usize, u8)>,
        locked: bool,
    }

    impl Fake {
        fn new(cpu: u8) -> Self {
            let mut regs = [0; 256];
            regs[0x78] = cpu;
            regs[0x7B] = 40;
            regs[0x79] = 0x80;
            Self {
                regs,
                fans: [BIOS; 2],
                selected: 0,
                broken: false,
                reject_writes: false,
                glitches: VecDeque::new(),
                writes: vec![],
                locked: false,
            }
        }
    }

    impl Ec for Fake {
        fn read(&mut self, register: u8) -> Result<u8, EcFailure> {
            assert!(self.locked);
            if self.broken {
                return Err(EcFailure("broken".into()));
            }
            Ok(match register {
                reg::FAN => self.fans[self.selected],
                reg::FAN_RPM_LO => 0x10,
                reg::FAN_RPM_HI => 0x0B + self.selected as u8,
                0x78 => self.glitches.pop_front().unwrap_or(self.regs[0x78]),
                _ => self.regs[usize::from(register)],
            })
        }

        fn write(&mut self, register: u8, value: u8) -> Result<(), EcFailure> {
            assert!(self.locked);
            assert!(tpfan_ec::write_allowed(register, value));
            if self.broken {
                return Err(EcFailure("broken".into()));
            }
            match register {
                reg::FAN_SELECT => self.selected = value.into(),
                _ => {
                    self.writes.push((self.selected, value));
                    if !self.reject_writes {
                        self.fans[self.selected] = value;
                    }
                }
            }
            Ok(())
        }

        fn read_twr(&mut self) -> Result<[u8; 16], EcFailure> {
            Ok(std::array::from_fn(|i| 30 + i as u8))
        }

        fn sleep_ms(&mut self, _: u64) {}

        fn lock(&mut self) -> Result<(), EcFailure> {
            assert!(!self.locked);
            self.locked = true;
            Ok(())
        }

        fn unlock(&mut self) {
            self.locked = false;
        }
    }

    const CURVE: &str = "Level=50 0\nLevel=60 3\nLevel=80 7\n";

    fn engine(cpu: u8, config: &str) -> Engine<Fake> {
        let (config, warnings) = Config::parse(&format!("{CURVE}{config}"));
        assert!(warnings.is_empty(), "{warnings:?}");
        Engine::new(Fake::new(cpu), config)
    }

    fn tick_at(engine: &mut Engine<Fake>, cpu: u8) -> [u8; 2] {
        engine.ec().regs[0x78] = cpu;
        engine.tick();
        engine.ec().fans
    }

    #[test]
    fn reads_everything() {
        let mut e = engine(55, "");
        e.tick();
        let s = e.snapshot();
        assert!(s.ready);
        assert_eq!(s.rpm, [0x0B10, 0x0C10]);
        assert_eq!((s.max_temp, s.max_sensor), (Some(55), Some(0)));
        assert_eq!(s.max_sensor_name(), "cpu");
        assert_eq!(s.sensors[3].temp, Some(40));
        assert_eq!(s.sensors[1].temp, None, "0x80 means not present");
        assert_eq!(s.sensors[2].temp, None, "0 means not present");
        assert_eq!(s.sensors[8].register, 0xC0);
    }

    #[test]
    fn smart_mode_sets_both_fans() {
        let mut e = engine(65, "Active=2");
        assert_eq!(tick_at(&mut e, 65), [3, 3]);
        assert_eq!(tick_at(&mut e, 85), [7, 7]);
        assert_eq!(tick_at(&mut e, 45), [0, 0]);
        assert!(e.take_log().iter().any(|l| l.contains("Level 7 at 85 °C")));
        assert!(e.take_beep());
    }

    #[test]
    fn leaves_the_fan_alone_when_nothing_changes() {
        let mut e = engine(65, "Active=2");
        e.tick();
        e.ec().writes.clear();
        e.tick();
        assert_eq!(e.ec().writes, []);
    }

    #[test]
    fn bios_mode_does_not_write_needlessly() {
        let mut e = engine(65, "Active=1");
        e.ec().fans = [0x84, 0x84];
        e.tick();
        assert_eq!(e.ec().writes, []);
        e.ec().fans = [0, 0];
        e.tick();
        assert_eq!(e.ec().fans, [BIOS, BIOS]);
    }

    #[test]
    fn monitoring_only_never_writes() {
        let mut e = engine(95, "Active=0");
        e.handle(Command::SetManual(0));
        e.handle(Command::SetMode(Mode::Smart));
        e.handle(Command::Hotkey(HotkeyAction::Smart));
        e.tick();
        e.ec().broken = true;
        (0..20).for_each(|_| e.tick());
        assert!(e.shut_down());
        assert_eq!(e.ec().writes, []);
        assert_eq!(e.snapshot().mode, Mode::Bios);
    }

    #[test]
    fn manual_mode_ends_when_too_hot() {
        let mut e = engine(50, "Active=3\nManFanSpeed=1\nManModeExit=78");
        assert_eq!(tick_at(&mut e, 78), [1, 1]);
        assert_eq!(tick_at(&mut e, 81), [7, 7]);
        assert_eq!(e.snapshot().mode, Mode::Smart);
        assert_eq!(
            tick_at(&mut e, 40),
            [0, 0],
            "and does not come back by itself"
        );
    }

    #[test]
    fn entering_smart_mode_always_recalculates() {
        let mut e = engine(65, "Active=3\nManFanSpeed=7");
        assert_eq!(tick_at(&mut e, 65), [7, 7]);
        e.handle(Command::SetMode(Mode::Smart));
        assert_eq!(tick_at(&mut e, 65), [3, 3]);
    }

    #[test]
    fn profiles() {
        let mut e = engine(65, "Level2=40 2\nLevel2=70 7");
        assert_eq!(tick_at(&mut e, 65), [3, 3]);
        e.handle(Command::SetProfile(1));
        assert_eq!(tick_at(&mut e, 65), [2, 2]);
        e.handle(Command::Hotkey(HotkeyAction::ToggleProfiles));
        assert_eq!(tick_at(&mut e, 65), [3, 3]);
        e.handle(Command::SetProfile(9));
        assert_eq!(e.snapshot().profile, 0);
    }

    #[test]
    fn toggles() {
        let mut e = engine(65, "Active=1");
        let mut after = |action| {
            e.handle(Command::Hotkey(action));
            e.snapshot().mode
        };
        assert_eq!(after(HotkeyAction::ToggleBiosSmart), Mode::Smart);
        assert_eq!(after(HotkeyAction::ToggleBiosSmart), Mode::Bios);
        assert_eq!(after(HotkeyAction::ToggleBiosManual), Mode::Manual);
        assert_eq!(after(HotkeyAction::ToggleManualSmart), Mode::Smart);
        assert_eq!(after(HotkeyAction::ToggleManualSmart), Mode::Manual);
        assert_eq!(
            after(HotkeyAction::ToggleProfiles),
            Mode::Manual,
            "only one profile"
        );
    }

    #[test]
    fn lid_and_suspend_hand_over_to_the_bios() {
        let mut e = engine(65, "");
        e.tick();
        e.handle(Command::Lid { closed: true });
        assert_eq!(tick_at(&mut e, 65), [BIOS, BIOS]);
        assert!(e.snapshot().held);
        e.handle(Command::Suspend { suspended: true });
        e.handle(Command::Lid { closed: false });
        assert_eq!(tick_at(&mut e, 65), [BIOS, BIOS], "still suspended");
        e.handle(Command::Suspend { suspended: false });
        assert_eq!(tick_at(&mut e, 65), [3, 3]);
        assert_eq!(e.snapshot().mode, Mode::Smart);
    }

    #[test]
    fn ignored_sensors_may_contain_anything() {
        for (config, usable) in [("IgnoreSensors=cpu", true), ("", false)] {
            let mut e = engine(65, config);
            e.ec().glitches = [10, 90].repeat(3).into();
            e.tick();
            assert_eq!(e.snapshot().read_errors == 0, usable);
            let log = e.take_log().concat();
            assert_eq!(log.contains("register 0x78"), !usable, "{log}");
        }
    }

    #[test]
    fn sleeping_does_not_count_as_read_errors() {
        let mut e = engine(65, "");
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        e.tick_at(start);
        e.handle_at(Command::Suspend { suspended: true }, at(1));
        e.tick_at(at(1));
        e.handle_at(Command::Suspend { suspended: false }, at(30_000));
        e.ec().broken = true;
        (0..6).for_each(|i| e.tick_at(at(30_000 + 5 * i)));
        assert_eq!(e.snapshot().mode, Mode::Smart);
        e.ec().broken = false;
        e.tick_at(at(30_035));
        assert_eq!(e.ec().fans, [3, 3]);
        assert_eq!(e.snapshot().fault, None);
    }

    #[test]
    fn repeated_read_errors_switch_to_bios() {
        let mut e = engine(65, "MaxReadErrors=2");
        e.tick();
        e.ec().broken = true;
        e.tick();
        e.tick();
        assert_eq!(e.snapshot().mode, Mode::Smart);
        assert!(e.snapshot().fault.is_none());
        e.tick();
        assert_eq!(e.snapshot().mode, Mode::Bios);
        assert!(e.snapshot().fault.as_ref().unwrap().contains("broken"));

        e.ec().broken = false;
        e.tick();
        assert_eq!(e.ec().fans, [BIOS, BIOS], "retried once the EC is back");
        assert!(e.snapshot().fault.is_some(), "says why the mode changed");
        e.handle(Command::SetMode(Mode::Smart));
        e.tick();
        assert_eq!(e.snapshot().fault, None);
    }

    #[test]
    fn long_cycles_do_not_wait_for_many_read_errors() {
        let mut e = engine(65, "Cycle=60");
        let start = Instant::now();
        let at = |minutes| start + Duration::from_secs(60) * minutes;
        e.tick_at(start);
        e.ec().broken = true;
        e.tick_at(at(100));
        e.tick_at(at(100));
        assert_eq!(e.snapshot().mode, Mode::Smart, "may just have woken up");
        assert_eq!(e.snapshot().max_temp, Some(65));
        e.tick_at(at(101));
        assert_eq!(e.snapshot().mode, Mode::Bios);
        assert_eq!(e.snapshot().max_temp, None, "no longer true");
        assert!(!e.snapshot().ready);
    }

    #[test]
    fn faults_end_while_only_monitoring() {
        let mut e = engine(65, "Active=0\nMaxReadErrors=0");
        e.ec().broken = true;
        e.tick();
        assert!(e.snapshot().fault.is_some());
        e.ec().broken = false;
        e.tick();
        assert_eq!(e.snapshot().fault, None);
    }

    #[test]
    fn occasional_errors_are_forgiven() {
        let mut e = engine(65, "MaxReadErrors=1");
        for _ in 0..5 {
            e.ec().broken = true;
            e.tick();
            e.ec().broken = false;
            e.tick();
        }
        assert_eq!(e.snapshot().mode, Mode::Smart);
        assert_eq!(e.snapshot().read_errors, 0);
    }

    #[test]
    fn missing_sensors_do_not_stop_the_fan() {
        let mut e = engine(85, "MaxReadErrors=1\nIgnoreSensors=gpu");
        assert_eq!(tick_at(&mut e, 85), [7, 7]);
        assert_eq!(tick_at(&mut e, 0), [7, 7]);
        assert_eq!(tick_at(&mut e, 0), [BIOS, BIOS]);
    }

    #[test]
    fn a_single_glitch_is_filtered() {
        let mut e = engine(85, "");
        e.tick();
        e.ec().glitches = [20].into();
        assert_eq!(tick_at(&mut e, 85), [7, 7]);
        assert_eq!(e.snapshot().max_temp, Some(85));
    }

    #[test]
    fn rejected_writes_are_reported() {
        let mut e = engine(65, "");
        e.ec().reject_writes = true;
        e.tick();
        assert!(e.snapshot().fault.is_some());
        assert!(e.take_log().iter().any(|l| l.contains("FAILED")));
        assert!(!e.take_beep());
        assert_eq!(e.ec().writes.len(), 10, "five attempts, two fans");

        e.ec().reject_writes = false;
        e.tick();
        assert_eq!(e.ec().fans, [3, 3]);
        assert_eq!(e.snapshot().fault, None);
    }

    #[test]
    fn exit_restores_the_bios() {
        let mut e = engine(65, "");
        e.tick();
        assert!(e.shut_down());
        assert_eq!(e.ec().fans, [BIOS, BIOS]);
        e.ec().broken = true;
        assert!(!e.shut_down());
    }

    #[test]
    fn offsets_are_applied_once_and_ignored_sensors_skipped() {
        let mut e = engine(75, "ShowBiasedTemps=1\nSensorOffset1=10");
        e.tick();
        assert_eq!(e.snapshot().max_temp, Some(65));

        let mut e = engine(75, "SensorOffset1=10\nIgnoreSensors=cpu");
        e.tick();
        assert_eq!(
            e.snapshot().sensors[0].temp,
            Some(75),
            "still shown, no offset"
        );
        assert_eq!(e.snapshot().max_temp, Some(40));
        assert_eq!(e.snapshot().max_sensor_name(), "gpu");
    }

    #[test]
    fn two_way_registers() {
        let mut e = engine(0, "UseTWR=1");
        e.tick();
        let temps: Vec<_> = e
            .snapshot()
            .sensors
            .iter()
            .map(|s| s.temp.unwrap())
            .collect();
        assert_eq!(temps, [30, 31, 32, 33, 34, 36, 38, 39, 40, 41, 42, 43]);
    }

    #[test]
    fn extended_sensors_can_be_disabled() {
        let mut e = engine(50, "NoExtSensor=1");
        e.ec().regs[0xC0] = 99;
        e.tick();
        assert_eq!(e.snapshot().max_temp, Some(50));
    }

    #[test]
    fn reload_applies_the_manual_level() {
        let mut e = engine(65, "Active=0\nManFanSpeed=3");
        let reload = |text: &str| Command::Reload(Box::new(Config::parse(text).0));
        e.handle(reload("Active=3\nManFanSpeed=7"));
        assert_eq!(tick_at(&mut e, 65), [7, 7]);
        e.handle(Command::SetManual(5));
        e.handle(reload("Active=3\nManFanSpeed=7\nCycle=9"));
        assert_eq!(tick_at(&mut e, 65), [5, 5], "not what was changed");
        e.handle(reload("Active=3\nManFanSpeed=6"));
        assert_eq!(tick_at(&mut e, 65), [6, 6]);
    }

    #[test]
    fn reload_applies_the_new_curve() {
        let mut e = engine(65, "Level2=40 1");
        e.handle(Command::SetProfile(1));
        e.tick();
        let (config, _) = Config::parse("Level=50 5");
        e.handle(Command::Reload(Box::new(config)));
        e.tick();
        assert_eq!(e.snapshot().profile, 0);
        assert_eq!(e.ec().fans, [5, 5]);
    }

    fn reload(e: &mut Engine<Fake>, text: &str) {
        e.handle(Command::Reload(Box::new(Config::parse(text).0)));
    }

    const COOLING: &str = "Level=50 0\nLevel=70 3 0 10\nLevel=80 7";

    /// At 68 °C and level 7: from the bottom of the curve, the fan would be off.
    fn cooling(second: &str) -> Engine<Fake> {
        let mut e = Engine::new(
            Fake::new(85),
            Config::parse(&format!("{COOLING}\n{second}")).0,
        );
        assert_eq!(tick_at(&mut e, 85), [7, 7]);
        assert_eq!(tick_at(&mut e, 68), [7, 7]);
        e
    }

    #[test]
    fn reload_keeps_the_position_on_an_unchanged_curve() {
        let mut e = cooling("Level2=40 1");
        reload(&mut e, &format!("{COOLING}\nLevel2=45 2\nCycle=9"));
        assert_eq!(tick_at(&mut e, 68), [7, 7]);
        assert_eq!(tick_at(&mut e, 60), [3, 3]);

        // `hyst_up` still counts, too.
        let text = "Level=50 0\nLevel=60 3\nLevel=70 5 8\nLevel=80 7\n";
        let mut e = Engine::new(Fake::new(75), Config::parse(text).0);
        assert_eq!(tick_at(&mut e, 75), [5, 5], "entering smart mode");
        assert_eq!(tick_at(&mut e, 60), [3, 3]);
        assert_eq!(tick_at(&mut e, 75), [3, 3]);
        reload(&mut e, &format!("{text}Cycle=9"));
        assert_eq!(tick_at(&mut e, 75), [3, 3]);
    }

    #[test]
    fn reload_continues_at_a_similar_place_of_a_changed_curve() {
        let mut e = cooling("");
        reload(&mut e, "Level=50 0\nLevel=71 3 0 10\nLevel=82 7");
        assert_eq!(tick_at(&mut e, 68), [7, 7]);
        assert_eq!(tick_at(&mut e, 61), [3, 3]);

        // Of several with this fan level, it is the nearest.
        let mut e = cooling("");
        reload(&mut e, "Level=40 7\nLevel=50 0\nLevel=60 3 0 5\nLevel=78 7");
        assert_eq!(e.last_level, Some(3));
        reload(&mut e, "Level=50 0\nLevel=60 3");
        assert_eq!(e.last_level, Some(1), "the step is gone");
        assert_eq!(tick_at(&mut e, 68), [3, 3]);
    }

    #[test]
    fn reload_applies_a_new_fan_level_of_the_step_in_use() {
        let old = "Level=50 0\nLevel=60 3\nLevel=70 5\nLevel=80 7";
        for (peak, temp, new, fan) in [
            (65, 55, "Level=50 0\nLevel=60 4\nLevel=70 5\nLevel=80 7", 4),
            (75, 62, "Level=50 0\nLevel=60 3\nLevel=70 6\nLevel=80 7", 6),
            (65, 55, "Level=50 0\nLevel=61 2\nLevel=70 5\nLevel=80 7", 2),
            // Others change, too.
            (
                65,
                55,
                "Level=50 0\nLevel=61 4\nLevel=70 5\nLevel=75 6\nLevel=80 7",
                4,
            ),
            (65, 55, "Level=40 0\nLevel=50 0\nLevel=60 4\nLevel=70 7", 4),
            // Without the step, nothing keeps the fan running.
            (65, 55, "Level=50 0\nLevel=70 5\nLevel=80 7", 0),
        ] {
            let mut e = Engine::new(Fake::new(peak), Config::parse(old).0);
            tick_at(&mut e, peak);
            tick_at(&mut e, temp);
            reload(&mut e, new);
            assert_eq!(tick_at(&mut e, temp), [fan; 2], "{new}");
            assert_eq!(tick_at(&mut e, temp), [fan; 2], "{new}");
            assert_eq!(tick_at(&mut e, 50), [0, 0], "{new}");
        }
    }

    #[test]
    fn reload_continues_on_the_first_curve_if_the_second_is_gone() {
        // At 60 °C, only the second one has hysteresis that keeps the fan running.
        for (second, temp, fan) in [
            ("Level2=40 1\nLevel2=65 7 0 10", 60, 3),
            ("Level2=40 1\nLevel2=65 7", 68, 0),
        ] {
            let mut e = cooling(second);
            e.handle(Command::SetProfile(1));
            assert_eq!(tick_at(&mut e, 68), [7, 7]);
            assert_eq!(tick_at(&mut e, temp), [7, 7]);
            reload(&mut e, COOLING);
            assert_eq!(e.snapshot().profile, 0);
            assert_eq!(tick_at(&mut e, temp), [fan; 2]);
        }
    }

    #[test]
    fn reload_starts_afresh_if_no_hysteresis_keeps_the_fan_running() {
        for (old, temp, before, new, after) in [
            // The nearest step is one that has never been reached.
            (
                "Level=50 0\nLevel=60 3\nLevel=80 7",
                48,
                0,
                "Level=44 1\nLevel=55 3\nLevel=75 7",
                1,
            ),
            (
                "Level=50 0\nLevel=60 3\nLevel=80 7",
                48,
                0,
                "Level=40 1\nLevel=54 5\nLevel=80 7",
                1,
            ),
            // The user finds 7 too loud for this temperature.
            (
                "Level=50 0\nLevel=60 7",
                67,
                7,
                "Level=50 0\nLevel=65 3\nLevel=85 7",
                3,
            ),
            (
                "Level=50 0\nLevel=60 128",
                67,
                BIOS,
                "Level=50 0\nLevel=65 3\nLevel=85 128",
                3,
            ),
        ] {
            let mut e = Engine::new(Fake::new(temp), Config::parse(old).0);
            assert_eq!(tick_at(&mut e, temp), [before; 2], "{old}");
            assert_eq!(tick_at(&mut e, temp), [before; 2], "{old}");
            reload(&mut e, new);
            assert_eq!(tick_at(&mut e, temp), [after; 2], "{new}");
            assert_eq!(tick_at(&mut e, temp), [after; 2], "{new}");
        }
    }

    #[test]
    fn the_temperature_can_fall_just_before_the_new_curve_takes_effect() {
        let curve = "Level=50 0\nLevel=60 1\nLevel=66 2\nLevel=72 4\nLevel=80 7\n";
        for (before, after, fan) in [(60, 59, 1), (72, 71, 4), (80, 73, 7), (72, 60, 1)] {
            for new in ["", "Level=92 128", "Level=90 128"] {
                let mut e = Engine::new(Fake::new(before), Config::parse(curve).0);
                tick_at(&mut e, before);
                tick_at(&mut e, before);
                reload(&mut e, &format!("{curve}{new}"));
                assert_eq!(tick_at(&mut e, after), [fan; 2], "{before} {after} {new}");
            }
        }
    }

    #[test]
    fn a_bios_step_does_not_flap_if_the_ec_reports_other_bits() {
        let config = "Level=50 0\nLevel=80 7\nLevel=92 128 3";
        let mut e = Engine::new(Fake::new(95), Config::parse(config).0);
        tick_at(&mut e, 95);
        for temp in [94, 95, 94, 92] {
            e.ec().fans = [0x84; 2];
            assert_eq!(tick_at(&mut e, temp), [0x84; 2], "{temp}: nothing to do");
        }
    }

    #[test]
    fn reload_keeps_the_position_until_the_curve_has_taken_effect() {
        for (is_refused, new, fan) in [
            (false, "Level=60 3", 3),
            (false, "Level=60 5", 5),
            (true, "Level=60 3", 3),
            (true, "Level=60 5", 5),
        ] {
            let curve = |step| format!("Level=50 0\n{step}\nLevel=80 7");
            let mut e = Engine::new(Fake::new(65), Config::parse(&curve("Level=60 3")).0);
            tick_at(&mut e, 65);
            tick_at(&mut e, 55);
            reload(&mut e, &curve("Level=60 4"));
            if is_refused {
                e.ec().reject_writes = true;
                assert_eq!(tick_at(&mut e, 55), [3, 3]);
                e.ec().reject_writes = false;
            }
            reload(&mut e, &curve(new));
            assert_eq!(tick_at(&mut e, 55), [fan; 2], "{is_refused} {new}");
        }
    }

    #[test]
    fn hysteresis_counts_again_after_a_reload() {
        let mut e = engine(65, "");
        tick_at(&mut e, 65);
        reload(&mut e, "Level=50 0\nLevel=60 3\nLevel=70 7 5");
        assert_eq!(tick_at(&mut e, 65), [3, 3]);
        assert_eq!(tick_at(&mut e, 74), [3, 3]);
        assert_eq!(tick_at(&mut e, 75), [7, 7]);
    }

    /// The EC may have accepted a level although it has not confirmed that.
    #[test]
    fn an_unconfirmed_level_is_handed_back() {
        let mut e = engine(65, "");
        e.ec().reject_writes = true;
        e.tick();
        reload(&mut e, "Active=0");
        e.ec().reject_writes = false;
        e.ec().fans = [3, 3];
        e.shut_down();
        assert_eq!(e.ec().fans, [BIOS, BIOS]);
    }

    #[test]
    fn a_step_with_hysteresis_does_not_flap() {
        for (config, fan) in [
            ("Level=50 0\nLevel=80 7\nLevel=92 128 3", BIOS),
            (
                "Level=50 0\nLevel=80 7\nLevel=92 64 3\nLev64Norm=0",
                smart::FULL_SPEED,
            ),
            (
                "Level=50 0\nLevel=80 7\nLevel=92 64 3\nLev64Norm=1",
                smart::FULL_SPEED,
            ),
        ] {
            let mut e = Engine::new(Fake::new(85), Config::parse(config).0);
            tick_at(&mut e, 85);
            assert_eq!(tick_at(&mut e, 94), [7, 7], "{config}");
            for temp in [95, 94, 95, 92, 93] {
                assert_eq!(tick_at(&mut e, temp), [fan; 2], "{config}, {temp}");
            }
        }
    }

    #[test]
    fn a_changed_curve_is_not_held_back_by_its_hysteresis() {
        let mut e = engine(75, "");
        assert_eq!(tick_at(&mut e, 75), [3, 3]);
        reload(&mut e, "Level=50 0\nLevel=60 3\nLevel=70 7 20");
        e.ec().reject_writes = true;
        assert_eq!(tick_at(&mut e, 75), [3, 3]);
        e.ec().reject_writes = false;
        assert_eq!(tick_at(&mut e, 75), [7, 7]);
    }

    #[test]
    fn reload_keeps_the_reason_for_the_mode() {
        let fault = |e: &Engine<Fake>| e.snapshot().fault.clone().unwrap_or_default();
        let mut e = engine(65, "MaxReadErrors=0");
        e.ec().broken = true;
        e.tick();
        e.ec().broken = false;
        reload(&mut e, "Cycle=9");
        e.tick();
        assert_eq!(e.snapshot().mode, Mode::Bios);
        assert!(fault(&e).contains("Switched to BIOS"), "{}", fault(&e));
        // Now there is another reason.
        reload(&mut e, "Active=0");
        e.tick();
        assert_eq!(fault(&e), "");
        reload(&mut e, "Active=2");
        e.tick();
        assert_eq!((e.snapshot().mode, fault(&e)), (Mode::Smart, String::new()));
    }

    mod properties {
        use super::*;
        use crate::config::Profile;
        use proptest::prelude::*;

        /// In ascending order, but the fan can do anything.
        fn curve() -> impl Strategy<Value = Vec<Level>> {
            let fan = prop::sample::select(vec![0, 1, 3, 5, 7, 64, BIOS]);
            let level = (40..90, fan, 0..15, 0..15);
            prop::collection::vec(level, 1..6).prop_map(|levels| {
                let mut levels: Vec<_> = levels
                    .into_iter()
                    .map(|(temp, fan, hyst_up, hyst_down)| Level {
                        temp,
                        fan,
                        hyst_up,
                        hyst_down,
                    })
                    .collect();
                levels.sort_by_key(|l| l.temp);
                levels
            })
        }

        fn config(curves: &[&Vec<Level>], full_speed_is_normal: bool) -> Config {
            let profile = |levels: &&Vec<Level>| Profile {
                name: String::new(),
                levels: levels.to_vec(),
            };
            Config {
                profiles: curves.iter().map(profile).collect(),
                full_speed_is_normal,
                manual_exit_temp: 200,
                ..Config::default()
            }
        }

        proptest! {
            #![proptest_config(ProptestConfig {
                cases: 2000,
                failure_persistence: None,
                ..ProptestConfig::default()
            })]

            #[test]
            fn reload_is_never_too_slow(
                (old, new, other) in (curve(), curve(), curve()),
                temps in prop::collection::vec(30..100u8, 1..6),
                temp in 30..100u8,
                (normal, second, second_goes) in any::<(bool, bool, bool)>(),
            ) {
                let start = |config| {
                    let mut e = Engine::new(Fake::new(30), config);
                    e.handle(Command::SetProfile(second.into()));
                    e
                };
                let before = |curve| if second { config(&[&other, curve], normal) } else { config(&[curve, &other], normal) };

                // The curve in use stays: the same as without reload.
                let mut e = start(before(&old));
                let mut same = start(before(&old));
                for &temp in &temps {
                    tick_at(&mut e, temp);
                    tick_at(&mut same, temp);
                }
                let changed = if second { config(&[&new, &old], normal) } else { config(&[&old], normal) };
                e.handle(Command::Reload(Box::new(changed)));
                prop_assert_eq!(tick_at(&mut e, temp), tick_at(&mut same, temp));

                // It changes: at least as fast as from the start.
                let mut e = start(before(&old));
                for &temp in &temps {
                    tick_at(&mut e, temp);
                }
                prop_assume!(old != new);
                let changed = if second_goes { config(&[&new], normal) } else { before(&new) };
                e.handle(Command::Reload(Box::new(changed)));
                let fan = tick_at(&mut e, temp)[0];
                let fresh = tick_at(&mut Engine::new(Fake::new(30), config(&[&new], normal)), temp)[0];
                prop_assert!(fan >= fresh, "{} instead of {}", fan, fresh);
            }
        }
    }
}

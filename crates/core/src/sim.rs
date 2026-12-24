//! A simulated ThinkPad for `--demo` and for closed-loop tests.

use tpfan_ec::{FAN_BIOS, reg};

use crate::{Ec, EcFailure};

pub struct SimEc {
    fans: [u8; 2],
    selected: usize,
    rpm: [f32; 2],
    cpu: f32,
    gpu: f32,
    chassis: f32,
    seconds: f32,
    /// Overrides the built-in load pattern, 0.0-1.0.
    pub load: Option<f32>,
}

impl Default for SimEc {
    fn default() -> Self {
        Self {
            fans: [FAN_BIOS; 2],
            selected: 0,
            rpm: [0.0; 2],
            cpu: 48.0,
            gpu: 44.0,
            chassis: 38.0,
            seconds: 0.0,
            load: None,
        }
    }
}

impl SimEc {
    pub fn cpu_temp(&self) -> f32 {
        self.cpu
    }

    /// Lets time pass.
    pub fn advance(&mut self, seconds: f32) {
        // Small steps keep the simulation stable for any interval.
        let steps = (seconds / 0.5).ceil().max(1.0);
        for _ in 0..steps as u32 {
            self.step(seconds / steps);
        }
    }

    fn step(&mut self, dt: f32) {
        self.seconds += dt;
        let load = self.load.unwrap_or_else(|| {
            // Idle, with a longer job now and then.
            let t = self.seconds;
            let busy = (t % 150.0 / 150.0 - 0.35).clamp(0.0, 0.05) * 20.0;
            let idle_again = ((t % 150.0 - 110.0) / 10.0).clamp(0.0, 1.0);
            0.12 + 0.05 * (t / 7.0).sin() + 0.65 * busy * (1.0 - idle_again)
        });

        for fan in 0..2 {
            let target = self.target_rpm(fan);
            self.rpm[fan] += (target - self.rpm[fan]) * (dt / 3.0).min(1.0);
        }
        let airflow = (self.rpm[0] + self.rpm[1]) / 9000.0;
        let approach = |value: &mut f32, target: f32, time: f32| {
            *value += (target - *value) * (dt / time).min(1.0);
        };
        approach(&mut self.chassis, 32.0 + 22.0 * load - 6.0 * airflow, 60.0);
        let rise = 70.0 * load / (1.0 + 1.3 * airflow);
        approach(&mut self.cpu, self.chassis + 8.0 + rise, 8.0);
        approach(&mut self.gpu, self.chassis + 5.0 + rise * 0.6, 14.0);
    }

    fn target_rpm(&self, fan: usize) -> f32 {
        let full = [4600.0, 4300.0][fan];
        match self.fans[fan] {
            0 => 0.0,
            level if level & FAN_BIOS != 0 => ((self.cpu - 50.0) / 40.0).clamp(0.0, 1.0) * full,
            64 => full * 1.2,
            level => full * (0.35 + 0.65 * f32::from(level.min(7)) / 7.0),
        }
    }

    fn sensor(&self, register: u8) -> u8 {
        let temp = match register {
            0x78 => self.cpu,
            0x79 => self.chassis,
            0x7B => self.gpu,
            0x7E => self.chassis - 4.0,
            0xC0 => self.chassis + 3.0,
            0xC2 => self.chassis + 6.0,
            _ => return 0x80,
        };
        temp.round().clamp(1.0, 120.0) as u8
    }
}

impl Ec for SimEc {
    fn read(&mut self, register: u8) -> Result<u8, EcFailure> {
        let rpm = self.rpm[self.selected] as u16;
        Ok(match register {
            reg::FAN => self.fans[self.selected],
            reg::FAN_SELECT => self.selected as u8,
            reg::FAN_RPM_LO => rpm.to_le_bytes()[0],
            reg::FAN_RPM_HI => rpm.to_le_bytes()[1],
            _ => self.sensor(register),
        })
    }

    fn write(&mut self, register: u8, value: u8) -> Result<(), EcFailure> {
        match register {
            reg::FAN => self.fans[self.selected] = value,
            reg::FAN_SELECT => self.selected = usize::from(value & 1),
            _ => return Err(EcFailure(format!("register {register:#04x} is read-only"))),
        }
        Ok(())
    }

    fn read_twr(&mut self) -> Result<[u8; 16], EcFailure> {
        Err(EcFailure(
            "the simulated EC has no two-way registers".into(),
        ))
    }

    fn sleep_ms(&mut self, _: u64) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Config, Engine};

    fn run(engine: &mut Engine<SimEc>, load: f32, minutes: u32) -> f32 {
        engine.ec().load = Some(load);
        for _ in 0..minutes * 12 {
            engine.ec().advance(5.0);
            engine.tick();
        }
        engine.ec().cpu_temp()
    }

    fn smart() -> Engine<SimEc> {
        let (config, _) = Config::parse(include_str!("../../../TPFanControl.ini"));
        let mut engine = Engine::new(SimEc::default(), config);
        engine.handle(crate::Command::SetProfile(0));
        engine
    }

    #[test]
    fn shipped_curve_controls_the_temperature() {
        let mut engine = smart();
        run(&mut engine, 0.05, 10);
        assert_eq!(engine.snapshot().fan_ctrl, 0, "silent when idle");
        let loaded = run(&mut engine, 0.9, 10);
        assert!(engine.snapshot().rpm[0] > 1000);

        let mut fanless = SimEc {
            fans: [0, 0],
            load: Some(0.9),
            ..SimEc::default()
        };
        fanless.advance(600.0);
        assert!(loaded + 10.0 < fanless.cpu_temp());
    }

    #[test]
    fn steady_load_does_not_make_the_fan_hunt() {
        let mut engine = smart();
        run(&mut engine, 0.5, 15);
        engine.take_log();
        run(&mut engine, 0.5, 15);
        let changes = engine.take_log().len();
        assert!(changes <= 30, "{changes} changes in 15 minutes");
    }
}

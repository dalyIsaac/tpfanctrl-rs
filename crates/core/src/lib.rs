//! Everything tpfanctrl decides, without any OS or UI dependency.

#![forbid(unsafe_code)]

pub mod config;
pub mod csv;
pub mod curve;
pub mod engine;
pub mod icon;
pub mod sim;
pub mod smart;
pub mod startup;
pub mod tray;
pub mod units;
pub mod watchdog;

pub use config::Config;
pub use engine::{Command, Ec, EcFailure, Engine, Mode, SensorReading, Snapshot};

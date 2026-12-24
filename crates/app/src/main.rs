#![cfg_attr(windows, windows_subsystem = "windows")]

mod args;
mod controller;
mod platform;
mod replace;
mod ui;

use std::path::PathBuf;
use std::sync::mpsc::channel;
use std::thread;
use std::time::{Duration, Instant};

use futures_channel::mpsc::unbounded;
use tpfan_core::sim::SimEc;
use tpfan_core::{Config, Ec, EcFailure, config};

use args::{Action, Args};
use controller::{BoxedEc, Controller};
use ui::UiEvent;

fn main() {
    let args = match Args::parse(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(error) => {
            platform::message(&format!("{error}\n\n{}", args::USAGE));
            std::process::exit(2);
        }
    };
    if args.action == Action::Help {
        platform::message(args::USAGE);
        return;
    }
    if args.action == Action::Watchdog {
        std::process::exit(if platform::run_watchdog() { 0 } else { 1 });
    }
    // The driver and scheduled tasks need administrator rights.
    let options = args.to_options();
    let action = match args.action {
        Action::InstallStartup => Some(args::INSTALL_STARTUP),
        Action::UninstallStartup => Some(args::UNINSTALL_STARTUP),
        _ => None,
    };
    if !args.demo {
        let mut options = options.clone();
        options.extend(action.map(String::from));
        if platform::relaunch_elevated(&options) {
            return;
        }
    }
    let result = match args.action {
        Action::InstallStartup => platform::install_startup(&options),
        Action::UninstallStartup => platform::uninstall_startup(),
        _ => return run(args),
    };
    match result {
        Ok(text) => platform::message(&text),
        Err(error) => {
            platform::message(&error);
            std::process::exit(1);
        }
    }
}

fn run(args: Args) {
    // Two programs adjusting the fan would fight each other. In demo mode there is no conflict.
    if !args.demo && !platform::claim_single_instance() {
        return;
    }

    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));
    let config_path = args
        .config
        .unwrap_or_else(|| exe_dir.join(config::FILE_NAME));
    let loaded = controller::load_config(&config_path);
    let config_error = loaded.as_ref().err().cloned();
    let (config, log) = loaded.unwrap_or_else(|error| {
        // The file may well say that the fan is not to be touched.
        let config = Config {
            active: 0,
            ..controller::default_config()
        };
        (config, vec![format!("{error}. Only monitoring.")])
    });

    platform::set_priority(config.process_priority);
    let start_delay = platform::start_delay(&config);

    let (to_controller, messages) = channel();
    let (to_ui, ui_events) = unbounded();
    let tray = platform::Tray::spawn(to_controller.clone(), to_ui.clone(), config_path.clone());

    let options = ui::Options {
        start_hidden: args.minimized || config.start_minimized,
        stay_on_top: config.stay_on_top,
        config_path: config_path.clone(),
    };
    let force = args.force;
    let demo = args.demo;
    let controller = thread::spawn(move || {
        Controller {
            config_path,
            log_dir: exe_dir,
            config,
            config_error,
            log,
            start_delay,
            open_ec: move || {
                if demo {
                    Ok(Box::new(DemoEc::new()) as BoxedEc)
                } else {
                    platform::open_ec(force)
                }
            },
            publish: {
                let to_ui = to_ui.clone();
                move |update: controller::Update| {
                    tray.update(&update);
                    let _ = to_ui.unbounded_send(UiEvent::Update(update));
                }
            },
        }
        .run(messages);
        let _ = to_ui.unbounded_send(UiEvent::Exited);
        // The UI cannot react if another program has closed gpui's hidden window. The fan is back with the firmware, so nothing is lost by just ending.
        thread::spawn(|| {
            thread::sleep(Duration::from_secs(3));
            std::process::exit(0);
        });
    });

    ui::run(options, to_controller.clone(), ui_events);
    // Normally the controller has already ended. If the UI quit for another reason, make sure the
    // fan is still handed back.
    let _ = to_controller.send(controller::Msg::Shutdown(None));
    let _ = controller.join();
}

/// The simulator, running three times as fast as real time to give something to look at.
struct DemoEc {
    sim: SimEc,
    last: Instant,
}

impl DemoEc {
    fn new() -> Self {
        Self {
            sim: SimEc::default(),
            last: Instant::now(),
        }
    }
}

impl Ec for DemoEc {
    fn read(&mut self, register: u8) -> Result<u8, EcFailure> {
        self.sim.read(register)
    }
    fn write(&mut self, register: u8, value: u8) -> Result<(), EcFailure> {
        self.sim.write(register, value)
    }
    fn read_twr(&mut self) -> Result<[u8; 16], EcFailure> {
        self.sim.read_twr()
    }
    fn sleep_ms(&mut self, _: u64) {}
    fn lock(&mut self) -> Result<(), EcFailure> {
        self.sim.advance(self.last.elapsed().as_secs_f32() * 3.0);
        self.last = Instant::now();
        Ok(())
    }
}

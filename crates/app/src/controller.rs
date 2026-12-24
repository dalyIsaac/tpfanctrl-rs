//! The thread that owns the EC. EC access takes tens to hundreds of milliseconds, so neither the
//! UI nor the tray may do it themselves; both only send messages here.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender};
use std::thread;
use std::time::{Duration, Instant};

use futures_channel::oneshot;
use tpfan_core::config::{Config, decode};
use tpfan_core::smart::Level;
use tpfan_core::{Command, Ec, Engine, Snapshot, csv, curve};

use crate::platform;
use crate::replace::{recover, replace_file, resolve};

pub type BoxedEc = Box<dyn Ec + Send>;

const DEFAULT_CONFIG: &str = include_str!("../../../TPFanControl.ini");

/// How often to look for the EC driver again after it could not be opened.
const RETRY_INTERVAL: Duration = Duration::from_secs(30);
/// How often to read at least while that fails.
const ERROR_INTERVAL: Duration = Duration::from_secs(5);

#[cfg_attr(not(windows), allow(dead_code))]
pub enum Msg {
    Command(Command),
    /// Like `Command`, but reports when the fan has been set.
    Sync(Command, SyncSender<()>),
    ReloadConfig,
    SaveCurve(SaveCurve),
    /// Try to open the EC again.
    Retry,
    /// Hand the fan back to the firmware and end the thread.
    Shutdown(Option<SyncSender<()>>),
}

pub struct SaveCurve {
    pub profile: usize,
    /// The curve that is to be replaced.
    pub original: Vec<Level>,
    pub levels: Vec<Level>,
    /// Gets the configuration now in effect, or why nothing was changed.
    pub reply: oneshot::Sender<Result<Arc<Config>, String>>,
}

#[derive(Clone, Debug)]
pub struct Update {
    pub snapshot: Snapshot,
    pub config: Arc<Config>,
    pub log: Vec<String>,
    /// The EC could not be opened.
    pub disconnected: bool,
}

pub fn default_config() -> Config {
    Config::parse(DEFAULT_CONFIG).0
}

/// Returns the configuration and notes for the log.
pub fn load_config(path: &Path) -> Result<(Config, Vec<String>), String> {
    // A new file must not take the place of one that is only out of the way.
    let restored =
        recover(&resolve(path)).map_err(|e| format!("Cannot restore {}: {e}", path.display()))?;
    let text = match fs::read(path) {
        Ok(bytes) => decode(&bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            // Leave a commented file for the user to edit.
            let note = match fs::write(path, DEFAULT_CONFIG) {
                Ok(()) => format!("Created {}", path.display()),
                Err(e) => format!("Using defaults; cannot create {}: {e}", path.display()),
            };
            return Ok((default_config(), vec![note]));
        }
        Err(e) => return Err(format!("Cannot read {}: {e}", path.display())),
    };
    let (config, mut notes) = Config::parse(&text);
    if restored {
        notes.push(format!("Restored {}", path.display()));
    }
    Ok((config, notes))
}

/// Writes a changed curve to the file and returns the new contents.
fn save_curve(path: &Path, request: &SaveCurve) -> Result<Vec<u8>, String> {
    // Through a link, change the file itself instead of replacing the link.
    let target = resolve(path);
    let old = fs::read(&target).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => {
            format!("{} does not exist. Put it back, or Reload to start again with the default settings.", path.display())
        }
        _ => format!("Cannot read {}: {error}", path.display()),
    })?;
    let new = curve::save(&old, request.profile, &request.original, &request.levels)?;
    replace_file(&target, &new)
        .map_err(|error| format!("Cannot write {}: {error}", path.display()))?;
    Ok(new)
}

pub struct Controller<O, P> {
    pub config_path: PathBuf,
    /// Where log files go.
    pub log_dir: PathBuf,
    pub config: Config,
    /// Why the configuration is not the one in the file. Shown until it could be read.
    pub config_error: Option<String>,
    /// Messages from before the controller started.
    pub log: Vec<String>,
    /// How long to leave the EC alone at first (`SecStartDelay`).
    pub start_delay: Duration,
    pub open_ec: O,
    pub publish: P,
}

impl<O, P> Controller<O, P>
where
    O: FnMut() -> Result<BoxedEc, String>,
    P: FnMut(Update),
{
    /// Runs until [`Msg::Shutdown`] arrives or all senders are gone.
    pub fn run(mut self, messages: Receiver<Msg>) {
        if !self.start_delay.is_zero() {
            self.log
                .push(format!("Waiting {} s", self.start_delay.as_secs()));
        }
        let start = Instant::now() + self.start_delay;
        let mut last_error = None;
        let mut csv_started = false;
        // Windows reports these only once, so remember them for engines created later.
        let mut lid_closed = false;
        let mut suspended = false;
        let mut engine: Option<Engine<BoxedEc>> = None;
        let mut acks: Vec<SyncSender<()>> = vec![];

        let shutdown_ack = 'main: loop {
            let delay = start.saturating_duration_since(Instant::now());
            if !delay.is_zero() {
                let snapshot = Snapshot {
                    read_only: true,
                    unit: self.config.unit,
                    ..Snapshot::default()
                };
                self.emit(snapshot, false);
            } else if engine.is_none() {
                match (self.open_ec)() {
                    Ok(ec) => {
                        last_error = None;
                        let mut new = Engine::new(ec, self.config.clone());
                        new.handle(Command::Lid { closed: lid_closed });
                        new.handle(Command::Suspend { suspended });
                        engine = Some(new);
                    }
                    Err(error) => {
                        let snapshot = Snapshot {
                            fault: Some(error.clone()),
                            read_only: true,
                            unit: self.config.unit,
                            ..Snapshot::default()
                        };
                        if last_error.as_ref() != Some(&error) {
                            self.log.push(error.clone());
                            last_error = Some(error);
                        }
                        self.emit(snapshot, true);
                    }
                }
            }
            let mut wait = if delay.is_zero() {
                RETRY_INTERVAL
            } else {
                delay
            };
            if let Some(engine) = &mut engine {
                engine.tick();
                self.log.extend(engine.take_log());
                if let Some((frequency, duration)) = self.config.beep
                    && engine.take_beep()
                {
                    // This takes as long as the sound.
                    thread::spawn(move || platform::beep(frequency, duration));
                }
                let snapshot = engine.snapshot().clone();
                if self.config.log_to_csv && snapshot.ready {
                    if !csv_started {
                        self.start_csv();
                        csv_started = true;
                    }
                    self.write_csv(&snapshot);
                }
                self.emit(snapshot, false);
                wait = Duration::from_secs(self.config.cycle_secs);
                if engine.snapshot().read_errors > 0 {
                    // Do not stay blind for longer than necessary.
                    wait = wait.min(ERROR_INTERVAL);
                }
            }
            for ack in acks.drain(..) {
                let _ = ack.try_send(());
            }

            // Wait for the next cycle, or for messages. Take all that are queued: a tick is slow.
            let deadline = Instant::now() + wait;
            let mut received = messages.recv_timeout(deadline.duration_since(Instant::now()));
            loop {
                if let Ok(Msg::Command(command) | Msg::Sync(command, _)) = &received {
                    match *command {
                        Command::Lid { closed } => lid_closed = closed,
                        Command::Suspend { suspended: value } => suspended = value,
                        _ => {}
                    }
                }
                match received {
                    Ok(Msg::Shutdown(ack)) => break 'main ack,
                    Err(RecvTimeoutError::Disconnected) => break 'main None,
                    Err(RecvTimeoutError::Timeout) => break,
                    // Asked for, so answer even if the error is the same.
                    Ok(Msg::Retry) => last_error = None,
                    Ok(Msg::ReloadConfig) => match load_config(&self.config_path) {
                        Ok(loaded) => self.apply(loaded, engine.as_mut()),
                        Err(error) => {
                            self.log.push(format!("{error}. Nothing changed."));
                            self.config_error = Some(error);
                        }
                    },
                    Ok(Msg::SaveCurve(request)) => {
                        let result = save_curve(&self.config_path, &request).map(|file| {
                            self.apply(Config::parse(&decode(&file)), engine.as_mut());
                            let profile = self.config.profiles.get(request.profile);
                            let name = profile.map_or("", |p| &p.name);
                            self.log.push(format!("Curve of {name} saved"));
                            Arc::new(self.config.clone())
                        });
                        if let Err(error) = &result {
                            self.log.push(format!("Curve not saved: {error}"));
                        }
                        let _ = request.reply.send(result);
                    }
                    Ok(Msg::Command(command)) => {
                        if let Some(engine) = &mut engine {
                            engine.handle(command);
                        }
                    }
                    Ok(Msg::Sync(command, ack)) => {
                        if let Some(engine) = &mut engine {
                            engine.handle(command);
                        }
                        acks.push(ack);
                    }
                }
                received = messages.recv_timeout(Duration::ZERO);
            }
        };

        if let Some(mut engine) = engine {
            // If this fails, it is tried again when the EC is closed, and then by the watchdog.
            engine.shut_down();
            self.log.extend(engine.take_log());
            let snapshot = engine.snapshot().clone();
            self.emit(snapshot, false);
        }
        if let Some(ack) = shutdown_ack {
            let _ = ack.try_send(());
        }
    }

    /// Puts a configuration that was just read into effect.
    fn apply(
        &mut self,
        (config, warnings): (Config, Vec<String>),
        engine: Option<&mut Engine<BoxedEc>>,
    ) {
        self.log.extend(warnings);
        self.config = config.clone();
        self.config_error = None;
        if let Some(engine) = engine {
            engine.handle(Command::Reload(Box::new(config)));
            self.log.extend(engine.take_log());
        }
    }

    fn emit(&mut self, mut snapshot: Snapshot, disconnected: bool) {
        if snapshot.fault.is_none() {
            snapshot.fault.clone_from(&self.config_error);
        }
        let time = platform::local_time();
        let log: Vec<_> = self
            .log
            .drain(..)
            .map(|line| format!("{time}  {line}"))
            .collect();
        if self.config.log_to_file {
            append(&self.log_dir.join("TPFanControl.log"), &log);
        }
        (self.publish)(Update {
            snapshot,
            config: Arc::new(self.config.clone()),
            log,
            disconnected,
        });
    }

    fn start_csv(&self) {
        let path = self.log_dir.join(csv::FILE_NAME);
        let _ = fs::rename(&path, self.log_dir.join(csv::LAST_FILE_NAME));
        append(&path, &[csv::header(&self.config)]);
    }

    fn write_csv(&self, snapshot: &Snapshot) {
        let time = platform::local_time();
        let time = time.split(' ').next_back().unwrap_or_default();
        append(
            &self.log_dir.join(csv::FILE_NAME),
            &[csv::row(time, snapshot)],
        );
    }
}

/// Logging is a convenience: failing to do it must not affect fan control.
fn append(path: &Path, lines: &[String]) {
    if lines.is_empty() {
        return;
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = file.write_all((lines.join("\r\n") + "\r\n").as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{Sender, channel, sync_channel};
    use std::sync::{Mutex, atomic::AtomicUsize, atomic::Ordering};
    use tpfan_core::sim::SimEc;
    use tpfan_core::{EcFailure, Mode};

    const TIMEOUT: Duration = Duration::from_secs(10);

    /// Shares the simulator with the test.
    struct Shared(Arc<Mutex<SimEc>>);
    impl Ec for Shared {
        fn read(&mut self, register: u8) -> Result<u8, EcFailure> {
            self.0.lock().unwrap().read(register)
        }
        fn write(&mut self, register: u8, value: u8) -> Result<(), EcFailure> {
            self.0.lock().unwrap().write(register, value)
        }
        fn read_twr(&mut self) -> Result<[u8; 16], EcFailure> {
            self.0.lock().unwrap().read_twr()
        }
        fn sleep_ms(&mut self, _: u64) {}
    }

    fn temp_dir() -> PathBuf {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        let n = COUNT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("tpfanctrl-test-{}-{n}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    struct Fixture {
        dir: PathBuf,
        ec: Arc<Mutex<SimEc>>,
        send: Sender<Msg>,
        updates: Receiver<Update>,
        thread: thread::JoinHandle<()>,
    }

    fn start(config: &str, mut failures: usize) -> Fixture {
        let dir = temp_dir();
        let config_path = dir.join("test.ini");
        fs::write(&config_path, config).unwrap();
        let ec = Arc::new(Mutex::new(SimEc::default()));
        let (send, messages) = channel();
        let (publish, updates) = channel();
        let (shared, log_dir) = (ec.clone(), dir.clone());
        let thread = thread::spawn(move || {
            Controller {
                config: load_config(&config_path).unwrap().0,
                config_path,
                log_dir,
                config_error: None,
                log: vec![],
                start_delay: Duration::ZERO,
                open_ec: move || {
                    if failures > 0 {
                        failures -= 1;
                        return Err("no driver".into());
                    }
                    Ok(Box::new(Shared(shared.clone())) as BoxedEc)
                },
                publish: move |update| {
                    let _ = publish.send(update);
                },
            }
            .run(messages);
        });
        Fixture {
            dir,
            ec,
            send,
            updates,
            thread,
        }
    }

    impl Fixture {
        fn next(&self) -> Update {
            self.updates.recv_timeout(TIMEOUT).unwrap()
        }

        fn fan(&self) -> u8 {
            self.ec.lock().unwrap().read(0x2F).unwrap()
        }

        fn stop(self) {
            let (ack, done) = sync_channel(1);
            self.send.send(Msg::Shutdown(Some(ack))).unwrap();
            done.recv_timeout(TIMEOUT).unwrap();
            assert_eq!(self.fan(), 0x80, "the fan must go back to the firmware");
            self.thread.join().unwrap();
            fs::remove_dir_all(self.dir).unwrap();
        }
    }

    #[test]
    fn commands_take_effect_at_once_and_exit_restores_the_fan() {
        // With this cycle time only the command itself can cause the second update.
        let f = start("Cycle=60\nLevel=30 1\n", 0);
        assert_eq!(f.next().snapshot.mode, Mode::Smart);
        assert_eq!(f.fan(), 1);
        f.send.send(Msg::Command(Command::SetManual(5))).unwrap();
        assert_eq!(f.next().snapshot.fan_ctrl, 5);
        f.stop();
    }

    #[test]
    fn dropping_all_senders_also_restores_the_fan() {
        let f = start("Cycle=60\nLevel=30 1\n", 0);
        f.next();
        drop(f.send);
        f.thread.join().unwrap();
        assert_eq!(f.ec.lock().unwrap().read(0x2F).unwrap(), 0x80);
        fs::remove_dir_all(f.dir).unwrap();
    }

    #[test]
    fn suspend_is_acknowledged_once_the_fan_is_handed_back() {
        let f = start("Cycle=60\nLevel=30 1\n", 0);
        f.next();
        let (ack, done) = sync_channel(1);
        let suspend = Command::Suspend { suspended: true };
        f.send.send(Msg::Sync(suspend, ack)).unwrap();
        done.recv_timeout(TIMEOUT).unwrap();
        assert_eq!(f.fan(), 0x80);
        f.stop();
    }

    #[test]
    fn missing_driver_is_reported_and_can_be_retried() {
        let f = start("Cycle=60\n", 1);
        let update = f.next();
        assert!(update.disconnected);
        assert_eq!(update.snapshot.fault.as_deref(), Some("no driver"));
        f.send.send(Msg::Retry).unwrap();
        let update = f.next();
        assert!(!update.disconnected);
        assert!(update.snapshot.ready);
        f.stop();
    }

    #[test]
    fn reloads_the_file() {
        let f = start("Cycle=60\nLevel=30 1\n", 0);
        f.next();
        fs::write(
            f.dir.join("test.ini"),
            "Cycle=60\nLevel=30 6\nLevel=95 99\n",
        )
        .unwrap();
        f.send.send(Msg::ReloadConfig).unwrap();
        let update = f.next();
        assert_eq!(update.snapshot.fan_ctrl, 6);
        assert!(
            update.log.iter().any(|l| l.contains("Line 3")),
            "{update:?}"
        );
        f.stop();
    }

    #[test]
    fn unreadable_file_changes_nothing() {
        let f = start("Cycle=60\nLevel=30 6\n", 0);
        f.next();
        let path = f.dir.join("test.ini");
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        f.send.send(Msg::ReloadConfig).unwrap();
        let update = f.next();
        assert_eq!(update.config.cycle_secs, 60);
        assert_eq!(update.snapshot.fan_ctrl, 6);
        assert!(update.log[0].contains("Nothing changed"), "{update:?}");
        assert!(update.snapshot.fault.is_some());

        fs::remove_dir(&path).unwrap();
        fs::write(&path, "Cycle=60\nLevel=30 5\n").unwrap();
        f.send.send(Msg::ReloadConfig).unwrap();
        assert_eq!(f.next().snapshot.fault, None);
        f.stop();
    }

    #[test]
    fn remembers_the_lid_until_the_ec_is_open() {
        let f = start("Cycle=60\nLevel=30 1\n", 1);
        assert!(f.next().disconnected);
        let lid = Command::Lid { closed: true };
        f.send.send(Msg::Command(lid)).unwrap();
        let update = f.next();
        assert!(update.snapshot.held);
        assert_eq!(f.fan(), 0x80);
        f.stop();
    }

    #[test]
    fn can_exit_during_the_start_delay() {
        let (send, messages) = channel();
        send.send(Msg::Shutdown(None)).unwrap();
        Controller {
            config_path: PathBuf::new(),
            log_dir: PathBuf::new(),
            config: Config::default(),
            config_error: None,
            log: vec![],
            start_delay: Duration::from_secs(600),
            open_ec: || panic!("too early"),
            publish: |_| {},
        }
        .run(messages);
    }

    #[test]
    fn writes_logs() {
        let f = start("Cycle=60\nLog2csv=1\nLog2File=1\nLevel=30 1\n", 0);
        f.next();
        let csv = fs::read_to_string(f.dir.join(csv::FILE_NAME)).unwrap();
        assert!(csv.starts_with("time;cpu;"));
        assert_eq!(csv.lines().count(), 2);
        let log = fs::read_to_string(f.dir.join("TPFanControl.log")).unwrap();
        assert!(log.contains("fan set to Level 1"), "{log}");
        f.stop();
    }

    #[test]
    fn creates_a_missing_config() {
        let dir = temp_dir();
        let path = dir.join("new.ini");
        let (config, notes) = load_config(&path).unwrap();
        assert_eq!(notes.len(), 1);
        assert_eq!(load_config(&path), Ok((config, vec![])));
        fs::remove_dir_all(dir).unwrap();
    }

    impl Fixture {
        fn save(&self, original: &[Level], levels: &[Level]) -> Result<Arc<Config>, String> {
            let (reply, result) = oneshot::channel();
            self.send
                .send(Msg::SaveCurve(SaveCurve {
                    profile: 0,
                    original: original.to_vec(),
                    levels: levels.to_vec(),
                    reply,
                }))
                .unwrap();
            wait(result)
        }

        fn files(&self) -> Vec<String> {
            let mut names: Vec<_> = fs::read_dir(&self.dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        }
    }

    fn wait<T>(mut receiver: oneshot::Receiver<T>) -> T {
        let end = Instant::now() + TIMEOUT;
        while Instant::now() < end {
            if let Some(value) = receiver.try_recv().unwrap() {
                return value;
            }
            thread::sleep(Duration::from_millis(5));
        }
        panic!("no answer");
    }

    const OLD: [Level; 1] = [Level::new(30, 1)];
    const NEW: [Level; 1] = [Level::new(31, 5)];

    #[test]
    fn saves_a_curve_and_uses_it() {
        let f = start("// Mein K\u{fc}hler\r\nCycle=60\r\nLevel=30 1\r\n", 0);
        f.next();
        assert_eq!(f.fan(), 1);
        let config = f.save(&OLD, &NEW).unwrap();
        assert_eq!(config.profiles[0].levels, NEW);
        let update = f.next();
        assert_eq!(update.config, config);
        assert_eq!(update.snapshot.fan_ctrl, 5);
        assert_eq!(f.fan(), 5);
        let saved = "Curve of Smart 1 saved";
        assert!(update.log.iter().any(|l| l.ends_with(saved)), "{update:?}");
        let text = fs::read_to_string(f.dir.join("test.ini")).unwrap();
        assert!(text.starts_with("// Mein K\u{fc}hler\r\nCycle=60\r\nLevel=31 5"));
        assert_eq!(f.files(), ["test.ini"], "nothing is left behind");
        f.stop();
    }

    #[test]
    fn saving_keeps_a_legacy_encoding() {
        let f = start("", 0);
        f.next();
        let path = f.dir.join("test.ini");
        fs::write(
            &path,
            b"MenuLabelSM1=K\xFChl/\r\nCycle=60\r\nLevel=30 1\r\n",
        )
        .unwrap();
        let config = f.save(&OLD, &NEW).unwrap();
        assert_eq!(config.profiles[0].name, "K\u{fc}hl");
        let update = f.next();
        assert!(
            update
                .log
                .iter()
                .any(|l| l.contains("Curve of K\u{fc}hl saved"))
        );
        let bytes = fs::read(path).unwrap();
        assert!(bytes.starts_with(b"MenuLabelSM1=K\xFChl/\r\nCycle=60\r\nLevel=31 5"));
        f.stop();
    }

    #[test]
    fn does_not_overwrite_a_curve_changed_in_the_file() {
        let f = start("Cycle=60\nLevel=30 1\n", 0);
        f.next();
        let path = f.dir.join("test.ini");
        fs::write(&path, "Cycle=60\nLevel=30 6\n").unwrap();
        f.save(&OLD, &NEW).unwrap_err();
        let update = f.next();
        assert_eq!(update.config.profiles[0].levels, OLD, "nothing changes");
        assert_eq!(f.fan(), 1);
        assert!(update.log.iter().any(|l| l.contains("Curve not saved")));
        assert_eq!(update.snapshot.fault, None);
        assert_eq!(fs::read_to_string(path).unwrap(), "Cycle=60\nLevel=30 6\n");
        assert_eq!(f.files(), ["test.ini"]);
        f.stop();
    }

    #[test]
    fn errors_while_saving_change_nothing() {
        let f = start("Cycle=60\nLevel=30 1\n", 0);
        f.next();
        let path = f.dir.join("test.ini");
        let old = fs::read(&path).unwrap();

        let writable = fs::metadata(&path).unwrap().permissions();
        let mut read_only = writable.clone();
        read_only.set_readonly(true);
        fs::set_permissions(&path, read_only).unwrap();
        let error = f.save(&OLD, &NEW).unwrap_err();
        assert!(error.contains("read-only"), "{error}");
        assert_eq!(f.next().config.profiles[0].levels, OLD);
        assert_eq!(fs::read(&path).unwrap(), old);
        fs::set_permissions(&path, writable).unwrap();

        // The temporary file cannot be written.
        let temporary = f.dir.join("test.ini.tmp");
        fs::create_dir(&temporary).unwrap();
        let error = f.save(&OLD, &NEW).unwrap_err();
        assert!(error.starts_with("Cannot write"), "{error}");
        assert_eq!(f.next().config.profiles[0].levels, OLD);
        assert_eq!(fs::read(&path).unwrap(), old);
        fs::remove_dir(&temporary).unwrap();

        fs::remove_file(&path).unwrap();
        let error = f.save(&OLD, &NEW).unwrap_err();
        assert!(error.contains("does not exist"), "{error}");
        assert_eq!(f.next().snapshot.fault, None);
        assert_eq!(f.files(), [""; 0], "it is not created either");
        assert_eq!(f.fan(), 1);

        // Once the file is back, so is saving.
        fs::write(&path, old).unwrap();
        f.save(&OLD, &NEW).unwrap();
        assert_eq!(f.next().snapshot.fan_ctrl, 5);
        f.stop();
    }

    #[test]
    fn a_crash_while_saving_does_not_lose_the_file() {
        let dir = temp_dir();
        let path = dir.join("test.ini");
        // What is left between the two steps of replacing the file on Windows.
        fs::write(dir.join("test.ini.tmp-old"), "Level=30 1\n").unwrap();
        fs::write(dir.join("test.ini.tmp"), "Level=31 5\n").unwrap();
        assert_eq!(load_config(&path).unwrap().0.profiles[0].levels, OLD);
        assert_eq!(fs::read_to_string(&path).unwrap(), "Level=30 1\n");
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_crash_while_saving_through_a_link_does_not_lose_the_file() {
        let dir = temp_dir();
        let (path, link) = (dir.join("test.ini"), dir.join("link.ini"));
        std::os::unix::fs::symlink("test.ini", &link).unwrap();
        fs::write(dir.join("test.ini.tmp-old"), "Level=30 1\n").unwrap();
        let (config, notes) = load_config(&link).unwrap();
        assert_eq!(config.profiles[0].levels, OLD);
        assert!(notes.iter().any(|n| n.starts_with("Restored")), "{notes:?}");
        assert_eq!(fs::read_to_string(&path).unwrap(), "Level=30 1\n");
        assert_eq!(load_config(&link).unwrap().1, Vec::<String>::new());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn saves_without_a_driver() {
        let f = start("Cycle=60\nLevel=30 1\n", 1);
        assert!(f.next().disconnected);
        f.save(&OLD, &NEW).unwrap();
        // It tries to open the driver again, which works now.
        let update = f.next();
        assert_eq!(update.config.profiles[0].levels, NEW);
        assert_eq!(update.snapshot.fan_ctrl, 5);
        f.stop();
    }

    #[test]
    fn saves_during_the_start_delay_and_when_only_monitoring() {
        let dir = temp_dir();
        let config_path = dir.join("test.ini");
        fs::write(&config_path, "Active=0\nCycle=60\nLevel=30 1\n").unwrap();
        for start_delay in [600, 0] {
            let (send, messages) = channel();
            let (reply, mut result) = oneshot::channel();
            let loaded = load_config(&config_path).unwrap().0;
            let mut levels = loaded.profiles[0].levels.clone();
            levels[0].temp += 1;
            send.send(Msg::SaveCurve(SaveCurve {
                profile: 0,
                original: loaded.profiles[0].levels.clone(),
                levels: levels.clone(),
                reply,
            }))
            .unwrap();
            send.send(Msg::Shutdown(None)).unwrap();
            Controller {
                config_path: config_path.clone(),
                log_dir: dir.clone(),
                config: loaded,
                config_error: None,
                log: vec![],
                start_delay: Duration::from_secs(start_delay),
                open_ec: || {
                    assert_eq!(start_delay, 0, "too early");
                    Ok(Box::new(SimEc::default()) as BoxedEc)
                },
                publish: |_| {},
            }
            .run(messages);
            let config = result.try_recv().unwrap().unwrap().unwrap();
            assert_eq!(config.profiles[0].levels, levels);
            assert_eq!(*config, load_config(&config_path).unwrap().0);
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn saving_keeps_links_and_permissions() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = temp_dir();
        let (file, link) = (dir.join("real.ini"), dir.join("link.ini"));
        fs::write(&file, "Level=30 1\n").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
        symlink(&file, &link).unwrap();
        let (reply, _result) = oneshot::channel();
        let request = SaveCurve {
            profile: 0,
            original: OLD.to_vec(),
            levels: NEW.to_vec(),
            reply,
        };
        save_curve(&link, &request).unwrap();
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert!(fs::read_to_string(&file).unwrap().contains("31 5"));
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o640
        );
        fs::remove_dir_all(dir).unwrap();
    }
}

//! The service manager (ADR 0020), started by `init`: it starts the enabled services of
//! `/etc/service.d`, restarts them as their definitions say, and carries out what the
//! `service` command asks. A service's output goes to `/var/log/NAME.log`.
//!
//! Requests are files in `/run/service/req` (a directory only root can write to), one line
//! `ACTION NAME`, named after the asking process; the answer appears in `/run/service/rep`.
use std::collections::BTreeMap;
use std::fs;
use std::os::rustos::fs::chmod;
use std::os::rustos::process::{CommandExt, setsid, sig, signal};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use svc::{Backoff, Restart, Unit};

const TICK: Duration = Duration::from_millis(50);
/// How long a service may take to leave after `SIGTERM`.
const STOP_PATIENCE: Duration = Duration::from_secs(5);
/// A log longer than this is started over when its service starts.
const MAX_LOG: u64 = 64 * 1024;

fn log(line: &str) {
    use std::io::Write;
    if let Ok(mut f) = fs::OpenOptions::new().append(true).create(true).open("/var/log/serviced.log") {
        let _ = writeln!(f, "{line}");
    }
}

/// What the status file says, written so that a reader never sees half of it.
fn set_status(name: &str, text: &str) {
    let path = format!("{}/status/{name}", svc::RUN);
    let tmp = format!("{path}.new");
    if fs::write(&tmp, format!("{text}\n")).and_then(|()| fs::rename(&tmp, &path)).is_err() {
        log(&format!("{name}: cannot write its status"));
    }
}

enum State {
    Stopped,
    Running(Child, Instant),
    /// Exited; to be started again at this time.
    Waiting(Instant),
}

struct Service {
    unit: Unit,
    state: State,
    backoff: Backoff,
}

fn load(name: &str) -> Result<Unit, String> {
    if !svc::valid_name(name) {
        return Err(format!("'{name}' is not a service name"));
    }
    let path = format!("{}/{name}.service", svc::DIR);
    let text = fs::read_to_string(&path).map_err(|_| format!("no such service: {name}"))?;
    svc::parse_unit(&text).map_err(|e| format!("{path}: {e}"))
}

fn spawn(name: &str, unit: &Unit) -> Result<Child, String> {
    let path = format!("/var/log/{name}.log");
    let long = fs::metadata(&path).is_ok_and(|m| m.len() > MAX_LOG);
    let open = || fs::OpenOptions::new().write(true).append(!long).truncate(long).create(true).open(&path);
    let out = open().map_err(|e| format!("{path}: {}", utils::msg(&e)))?;
    let err = out.try_clone().map_err(|e| format!("{path}: {}", utils::msg(&e)))?;
    Command::new(&unit.exec[0])
        .args(&unit.exec[1..])
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        .process_group(0)
        .spawn()
        .map_err(|e| format!("{}: {}", unit.exec[0], utils::msg(&e)))
}

/// Ask the process group `group` to leave and kill it if it does not. The whole group: whatever
/// the service started goes with it.
fn stop_group(name: &str, group: u32, mut alive: impl FnMut() -> bool) {
    let group = -(group as i64);
    let _ = signal(group, sig::TERM);
    let patience = Instant::now() + STOP_PATIENCE;
    while alive() {
        if Instant::now() >= patience {
            log(&format!("{name}: does not stop, killing it"));
            let _ = signal(group, sig::KILL);
            break;
        }
        std::thread::sleep(TICK);
    }
}

/// Stop the services that an earlier manager left running (it was killed), so that none is
/// started twice. Process ids are not reused, so the ones in the status files are still theirs.
fn stop_leftovers() {
    let Ok(dir) = fs::read_dir(format!("{}/status", svc::RUN)) else { return };
    for entry in dir.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let status = fs::read_to_string(entry.path()).unwrap_or_default();
        let Some(pid) = svc::running_pid(&status) else { continue };
        if signal(-(pid as i64), 0).is_ok() {
            log(&format!("{name}: left over from an earlier manager, stopping pid {pid}"));
            stop_group(&name, pid, || signal(-(pid as i64), 0).is_ok());
        }
    }
}

#[derive(Default)]
struct Manager {
    services: BTreeMap<String, Service>,
}

impl Manager {
    fn start(&mut self, name: &str) -> Result<String, String> {
        if let Some(Service { state: State::Running(..), .. }) = self.services.get(name) {
            return Ok(format!("{name} is already running"));
        }
        let unit = load(name)?;
        let child = spawn(name, &unit)?;
        set_status(name, &svc::running_status(child.id()));
        log(&format!("{name}: started, pid {}", child.id()));
        let service = Service { unit, state: State::Running(child, Instant::now()), backoff: Backoff::default() };
        self.services.insert(name.into(), service);
        Ok(format!("started {name}"))
    }

    fn stop(&mut self, name: &str) -> Result<String, String> {
        let Some(service) = self.services.get_mut(name) else {
            load(name)?;
            return Ok(format!("{name} is not running"));
        };
        let state = std::mem::replace(&mut service.state, State::Stopped);
        let was = !matches!(state, State::Stopped);
        if let State::Running(mut child, _) = state {
            let group = child.id();
            stop_group(name, group, || child.try_wait().is_ok_and(|s| s.is_none()));
            let _ = child.wait();
        }
        set_status(name, "stopped");
        log(&format!("{name}: stopped"));
        Ok(if was { format!("stopped {name}") } else { format!("{name} is not running") })
    }

    fn handle(&mut self, request: &str) -> Result<String, String> {
        let (action, name) = request.trim().split_once(' ').ok_or("bad request")?;
        match action {
            "start" => self.start(name),
            "stop" => self.stop(name),
            "restart" => {
                load(name)?; // a broken definition leaves the running service alone
                self.stop(name)?;
                self.start(name).map(|_| format!("restarted {name}"))
            }
            _ => Err(format!("unknown request {action}")),
        }
    }

    /// Notice exits and start what is due.
    fn watch(&mut self) {
        let mut due = Vec::new();
        for (name, service) in &mut self.services {
            match &mut service.state {
                State::Running(child, since) => {
                    let Ok(Some(status)) = child.try_wait() else { continue };
                    let code = status.code().unwrap_or(-1);
                    let ran = since.elapsed().as_millis() as u64;
                    match service.backoff.exited(service.unit.restart, code != 0, ran) {
                        Some(ms) => {
                            service.state = State::Waiting(Instant::now() + Duration::from_millis(ms));
                            set_status(name, &format!("restarting (exited with status {code})"));
                            log(&format!("{name}: exited with status {code}, restarting in {ms} ms"));
                        }
                        None => {
                            service.state = State::Stopped;
                            let failed = code != 0 && service.unit.restart != Restart::No && service.backoff.gave_up();
                            if failed {
                                eprintln!("serviced: {name} keeps failing; see /var/log/{name}.log");
                            }
                            let what = if failed { "failed" } else { "stopped" };
                            set_status(name, &format!("{what} (exited with status {code})"));
                            log(&format!("{name}: {what} (status {code})"));
                        }
                    }
                }
                State::Waiting(at) if Instant::now() >= *at => due.push(name.clone()),
                _ => {}
            }
        }
        for name in due {
            let Some(service) = self.services.get_mut(&name) else { continue };
            match spawn(&name, &service.unit) {
                Ok(child) => {
                    set_status(&name, &svc::running_status(child.id()));
                    service.state = State::Running(child, Instant::now());
                }
                Err(e) => {
                    log(&format!("{name}: {e}"));
                    set_status(&name, "failed (cannot start)");
                    service.state = State::Stopped;
                }
            }
        }
    }

    fn serve(&mut self) {
        let requests = format!("{}/req", svc::RUN);
        let Ok(dir) = fs::read_dir(&requests) else { return };
        for entry in dir.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            // Only complete requests (they are renamed into place), named by a pid.
            if name.parse::<u32>().is_err() {
                continue;
            }
            let request = fs::read_to_string(entry.path()).unwrap_or_default();
            let _ = fs::remove_file(entry.path());
            let answer = match self.handle(&request) {
                Ok(m) => format!("ok {m}\n"),
                Err(m) => format!("error {m}\n"),
            };
            let reply = format!("{}/rep/{name}", svc::RUN);
            let tmp = format!("{reply}.new");
            if fs::write(&tmp, answer).and_then(|()| fs::rename(&tmp, &reply)).is_err() {
                log(&format!("cannot answer {name}"));
            }
        }
    }
}

fn running_manager() -> Option<u32> {
    let pid: u32 = fs::read_to_string(format!("{}/pid", svc::RUN)).ok()?.trim().parse().ok()?;
    (pid != std::process::id() && signal(pid as i64, 0).is_ok()).then_some(pid)
}

fn prepare() -> std::io::Result<()> {
    for (dir, mode) in [("", 0o755), ("/req", 0o700), ("/rep", 0o755), ("/status", 0o755)] {
        let path = format!("{}{dir}", svc::RUN);
        let _ = fs::remove_dir_all(if dir.is_empty() { String::new() } else { path.clone() });
        fs::create_dir_all(&path)?;
        chmod(&path, mode)?;
    }
    fs::write(format!("{}/pid", svc::RUN), format!("{}\n", std::process::id()))
}

fn main() {
    utils::require_root("serviced");
    if let Some(pid) = running_manager() {
        utils::fail("serviced", &format!("already running (pid {pid})"));
    }
    // Away from the console's foreground group: Ctrl-C there is not meant for services.
    let _ = setsid();
    stop_leftovers();
    if let Err(e) = prepare() {
        utils::fail("serviced", &format!("{}: {}", svc::RUN, utils::msg(&e)));
    }
    let mut manager = Manager::default();
    for name in svc::enabled_list(&fs::read_to_string(svc::ENABLED).unwrap_or_default()) {
        if let Err(e) = manager.start(&name) {
            eprintln!("serviced: {name}: {e}");
            log(&format!("{name}: {e}"));
            set_status(&name, "failed (cannot start)");
        }
    }
    loop {
        manager.serve();
        manager.watch();
        std::thread::sleep(TICK);
    }
}

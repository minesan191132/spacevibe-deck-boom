use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::*;
use crate::channels;
use crate::process::table::{Row, Table};
use crate::pty::stream::QUEUE_MAX_BYTES;

/// Generous: a cold PowerShell with a profile is not fast.
const PATIENCE: Duration = Duration::from_secs(40);

#[test]
fn spawn_and_resize_payloads_are_validated_as_electron_validates_them() {
    let manager = PtyManager::new("2.13.0".into());
    let host = Host::new(&manager);
    for (payload, message) in [
        (json!(null), "Invalid spawn_shell payload."),
        (
            json!({ "cols": 0, "rows": 24, "cwd": null }),
            "Invalid spawn_shell cols.",
        ),
        (
            json!({ "cols": 80.5, "rows": 24, "cwd": null }),
            "Invalid spawn_shell cols.",
        ),
        (
            json!({ "cols": 80, "rows": 32768, "cwd": null }),
            "Invalid spawn_shell rows.",
        ),
        (
            json!({ "cols": 80, "rows": "24", "cwd": null }),
            "Invalid spawn_shell rows.",
        ),
        (
            json!({ "cols": 80, "rows": 24 }),
            "Invalid spawn_shell cwd.",
        ),
        (
            json!({ "cols": 80, "rows": 24, "cwd": 5 }),
            "Invalid spawn_shell cwd.",
        ),
    ] {
        assert_eq!(
            host.try_spawn("main", &payload),
            Err(message.into()),
            "{payload}"
        );
    }
    for (payload, message) in [
        (json!(7), "Invalid resize_pty payload."),
        (
            json!({ "id": 0, "cols": 80, "rows": 24 }),
            "Invalid resize_pty id.",
        ),
        (
            json!({ "id": 1, "cols": -1, "rows": 24 }),
            "Invalid resize_pty cols.",
        ),
        (
            json!({ "id": 1, "cols": 80, "rows": 0 }),
            "Invalid resize_pty rows.",
        ),
        (
            json!({ "id": 1, "cols": 80, "rows": 24 }),
            "Pane #1 is not registered",
        ),
    ] {
        assert_eq!(
            manager.resize("main", &payload),
            Err(message.into()),
            "{payload}"
        );
    }
    assert_eq!(
        manager.write("main", &json!({ "id": 9, "data": "x" })),
        Err("Pane #9 is not registered".into())
    );
    // A pane that is already gone is killed already.
    assert_eq!(host.kill("main", 9), Ok(None));
    for payload in [
        json!(null),
        json!({ "ids": 1 }),
        json!({ "ids": [0] }),
        json!({ "ids": ["1"] }),
    ] {
        assert_eq!(
            manager.cwds(&payload),
            Err("pty_cwds requires an array of positive integer ids".into()),
            "{payload}"
        );
    }
}

/// The channel runs on the thread that releases every call in order; ending a
/// process tree must not hold it.
#[cfg(windows)]
#[test]
fn killing_a_pane_answers_from_another_thread() {
    let host = Host::fresh();
    let id = host.spawn("main", Value::Null);
    let (sender, answered) = mpsc::channel();
    let page: Arc<dyn Emit> = host.page.clone();
    route(
        &host.manager,
        page,
        "main",
        "kill_pty",
        &json!({ "id": id }),
        Box::new(move |reply| {
            let _ = sender.send((reply, std::thread::current().id()));
        }),
    );
    let (reply, thread) = answered.recv_timeout(PATIENCE).unwrap();
    assert_eq!(reply, Ok(None));
    assert_ne!(thread, std::thread::current().id());
}

/// A poll with nothing to ask about must not cost a reading.
#[test]
fn pty_info_of_no_live_pane_answers_without_the_process_table() {
    let manager = PtyManager::with_table(Table::with_source(PATIENCE, || {
        || -> Result<Vec<Row>, String> { panic!("the table was read") }
    }));
    let host = Host::new(&manager);
    assert_eq!(host.info(&json!({ "ids": [] })), Ok(Some(json!([]))),);
    assert_eq!(
        host.info(&json!({ "ids": [7, "x"], "agents": [] })),
        Ok(Some(json!([]))),
    );
    assert_eq!(
        host.info(&json!({})),
        Err("pty_info requires an array of ids".into())
    );
}

#[test]
fn dirs_exist_answers_positionally() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("f");
    std::fs::write(&file, "x").unwrap();
    let paths = json!({ "paths": [dir.path(), file, dir.path().join("no"), 5] });
    assert_eq!(
        dirs_exist(&paths),
        Ok(Some(json!([true, false, false, false])))
    );
    assert!(dirs_exist(&json!({})).is_err());
}

#[derive(Default)]
struct Recorder {
    events: Mutex<Vec<(String, String, Value)>>,
    /// A page that is dead or reloading takes output and says nothing.
    silent: AtomicBool,
    manager: Mutex<Option<Arc<PtyManager>>>,
}

impl Emit for Recorder {
    fn labels(&self) -> Vec<String> {
        vec!["main".into()]
    }
    fn emit_to(&self, label: &str, event: &str, payload: &Value) -> bool {
        assert!(
            channels::is_event(event),
            "{event} is not an Electron event"
        );
        self.events
            .lock()
            .unwrap()
            .push((label.into(), event.into(), payload.clone()));
        true
    }
    fn emit_output(&self, label: &str, payload: &Value, bytes: usize) -> bool {
        self.emit_to(label, "pty:output", payload);
        if !self.silent.load(Ordering::SeqCst) {
            let manager = self.manager.lock().unwrap().clone().unwrap();
            manager.acknowledge(label, payload["id"].as_u64().unwrap(), bytes);
        }
        true
    }
}

struct Host {
    manager: Arc<PtyManager>,
    page: Arc<Recorder>,
}

impl Drop for Host {
    fn drop(&mut self) {
        self.manager.kill_all();
    }
}

impl Host {
    fn new(manager: &Arc<PtyManager>) -> Host {
        let page = Arc::new(Recorder::default());
        *page.manager.lock().unwrap() = Some(manager.clone());
        Host {
            manager: manager.clone(),
            page,
        }
    }

    /// Panes on Windows PowerShell 5.1, whose children join the pane's job.
    /// Those of a PowerShell installed from the Store never do, so it cannot
    /// show what the job does to them.
    fn inbox() -> Host {
        let system = std::env::var_os("SystemRoot").unwrap();
        Host::new(&PtyManager::with_shell(
            std::path::PathBuf::from(system)
                .join(r"System32\WindowsPowerShell\v1.0\powershell.exe"),
        ))
    }

    fn fresh() -> Host {
        Host::new(&PtyManager::new("2.13.0".into()))
    }

    fn start(&self, window: &str, payload: &Value) -> mpsc::Receiver<Reply> {
        let (sender, receiver) = mpsc::channel();
        let page: Arc<dyn Emit> = self.page.clone();
        self.manager.spawn(
            page,
            window,
            payload,
            Box::new(move |reply| {
                let _ = sender.send(reply);
            }),
        );
        receiver
    }

    fn try_spawn(&self, window: &str, payload: &Value) -> Result<u64, String> {
        let reply = self
            .start(window, payload)
            .recv_timeout(PATIENCE)
            .unwrap()?;
        Ok(reply.unwrap().as_u64().unwrap())
    }

    /// A pane as the bridge makes one: spawned, then attached.
    fn spawn(&self, window: &str, cwd: Value) -> u64 {
        let id = self
            .try_spawn(window, &json!({ "cols": 100, "rows": 30, "cwd": cwd }))
            .unwrap();
        self.manager.acknowledge(window, id, 0);
        id
    }

    /// `pty_info`, sent as the renderer sends it, with where its answer goes.
    fn ask_info(&self, payload: &Value) -> mpsc::Receiver<Reply> {
        let (sender, receiver) = mpsc::channel();
        let page: Arc<dyn Emit> = self.page.clone();
        route(
            &self.manager,
            page,
            "main",
            "pty_info",
            payload,
            Box::new(move |reply| {
                let _ = sender.send(reply);
            }),
        );
        receiver
    }

    fn info(&self, payload: &Value) -> Reply {
        self.ask_info(payload).recv_timeout(PATIENCE).unwrap()
    }

    /// `kill_pty`, waited for: it answers from the reaper.
    fn kill(&self, window: &str, id: u64) -> Reply {
        let (sender, answered) = mpsc::channel();
        self.manager.kill(
            window,
            &json!({ "id": id }),
            Box::new(move |reply| {
                let _ = sender.send(reply);
            }),
        );
        answered.recv_timeout(PATIENCE).unwrap()
    }

    fn type_line(&self, id: u64, line: &str) {
        assert_eq!(
            self.manager
                .write("main", &json!({ "id": id, "data": format!("{line}\r") })),
            Ok(None)
        );
    }

    fn output(&self, id: u64) -> String {
        self.page
            .events
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, event, payload)| event == "pty:output" && payload["id"] == id)
            .map(|(_, _, payload)| payload["data"].as_str().unwrap().to_string())
            .collect()
    }

    fn events(&self, id: u64) -> Vec<(String, Value)> {
        self.page
            .events
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, _, payload)| payload["id"] == id)
            .map(|(_, event, payload)| (event.clone(), payload.clone()))
            .collect()
    }

    fn wait(&self, what: &str, mut done: impl FnMut(&Host) -> bool) {
        let deadline = Instant::now() + PATIENCE;
        while !done(self) {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn ready(&self, id: u64) {
        self.wait("a prompt", |host| {
            host.events(id).iter().any(|(e, _)| e == "pty:prompt-ready")
        });
    }

    fn exit_of(&self, id: u64) -> Value {
        let mut exit = None;
        self.wait("pty:exit", |host| {
            exit = host.events(id).into_iter().find(|(e, _)| e == "pty:exit");
            exit.is_some()
        });
        exit.unwrap().1
    }
}

#[cfg(windows)]
mod real_shell {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, TerminateProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    };

    use super::*;

    fn alive(pid: u32) -> bool {
        // SAFETY: a handle opened here and closed here.
        unsafe {
            let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
            if handle.is_null() {
                return false;
            }
            let running = WaitForSingleObject(handle, 0) == WAIT_TIMEOUT;
            CloseHandle(handle);
            running
        }
    }

    /// Starts a long-lived grandchild and answers its pid.
    fn grandchild(host: &Host, id: u64) -> u32 {
        host.type_line(
            id,
            "$p = Start-Process powershell -ArgumentList '-NoProfile','-Command','Start-Sleep 120' \
             -WindowStyle Hidden -PassThru; \"CHILD={0}=\" -f $p.Id",
        );
        let mut pid = None;
        host.wait("the grandchild's pid", |host| {
            let output = host.output(id);
            pid = output
                .match_indices("CHILD=")
                .filter_map(|(at, _)| {
                    let rest = &output[at + 6..];
                    rest[..rest.find('=')?].parse::<u32>().ok()
                })
                .next();
            pid.is_some()
        });
        pid.unwrap()
    }

    #[test]
    fn a_powershell_echo_round_trip_reports_prompt_and_directory() {
        let host = Host::fresh();
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_string_lossy().into_owned();
        let id = host.spawn("main", json!(cwd));
        host.ready(id);
        host.type_line(
            id,
            "'DECK-{0} {1} {2}' -f (6*7), $env:DECK_PANE_ID, $env:TERM_PROGRAM",
        );
        host.wait("the echo", |host| {
            host.output(id)
                .contains(&format!("DECK-42 {id} SpaceVibeDeck"))
        });
        assert!(!host.output(id).contains("\u{1b}[6n"));
        host.wait("the cwd", |host| {
            let rows = host
                .manager
                .cwds(&json!({ "ids": [id, 999] }))
                .unwrap()
                .unwrap();
            rows.as_array().unwrap().len() == 1
                && rows[0]["cwd"]
                    .as_str()
                    .is_some_and(|c| c.eq_ignore_ascii_case(&cwd))
        });
        let info = host.info(&json!({ "ids": [id] })).unwrap().unwrap();
        // The directory is the one the shell reported over OSC 9;9.
        assert!(info[0]["cwd"]
            .as_str()
            .is_some_and(|c| c.eq_ignore_ascii_case(&cwd)));
        assert_eq!(
            host.manager
                .resize("main", &json!({ "id": id, "cols": 60, "rows": 20 })),
            Ok(None)
        );
        host.type_line(id, "'W={0}=' -f $Host.UI.RawUI.WindowSize.Width");
        host.wait("the new width", |host| host.output(id).contains("W=60="));
    }

    #[test]
    fn output_precedes_exit_and_the_pane_is_forgotten() {
        let host = Host::fresh();
        let id = host.spawn("main", Value::Null);
        host.ready(id);
        host.type_line(id, "'LAST-{0}' -f 'LINE'; exit 7");
        assert_eq!(host.exit_of(id), json!({ "id": id, "exitCode": 7 }));
        std::thread::sleep(Duration::from_millis(300));
        let events = host.events(id);
        assert_eq!(events.last().unwrap().0, "pty:exit", "nothing after exit");
        assert!(host.output(id).contains("LAST-LINE"));
        assert_eq!(
            host.manager
                .write("main", &json!({ "id": id, "data": "x" })),
            Err(format!("Pane #{id} is not registered"))
        );
        assert_eq!(
            host.manager.cwds(&json!({ "ids": [id] })),
            Ok(Some(json!([])))
        );
    }

    #[test]
    fn ids_start_at_one_and_are_never_reused() {
        let host = Host::fresh();
        assert_eq!(host.spawn("main", Value::Null), 1);
        let missing = r"C:\deck-no-such-folder";
        assert_eq!(
            host.try_spawn("main", &json!({ "cols": 80, "rows": 24, "cwd": missing })),
            Err(format!(
                "The requested working directory is unavailable: {missing}"
            ))
        );
        assert_eq!(host.kill("main", 1), Ok(None));
        host.exit_of(1);
        // A failed spawn used 2.
        assert_eq!(host.spawn("main", Value::Null), 3);
    }

    #[test]
    fn a_pane_command_from_another_window_is_refused() {
        let host = Host::fresh();
        let id = host.spawn("main", Value::Null);
        let refused = Err(format!("Pane #{id} belongs to window main"));
        assert_eq!(
            host.manager
                .write("deck-1", &json!({ "id": id, "data": "exit\r" })),
            refused
        );
        assert_eq!(
            host.manager
                .resize("deck-1", &json!({ "id": id, "cols": 10, "rows": 10 })),
            refused
        );
        assert_eq!(host.kill("deck-1", id), refused);
        host.manager.close_window("deck-1");
        host.ready(id);
        assert!(alive(host.manager.pid_of(id).unwrap()));
    }

    fn row_of(host: &Host, id: u64) -> Value {
        let reply = host
            .info(&json!({ "ids": [id], "agents": [], "waitForCwd": false }))
            .unwrap()
            .unwrap();
        assert_eq!(reply.as_array().unwrap().len(), 1);
        reply[0].clone()
    }

    #[test]
    fn a_real_pane_reports_idle_then_busy_then_idle() {
        for host in [Host::fresh(), Host::inbox()] {
            let id = host.spawn("main", Value::Null);
            host.ready(id);
            let shell = host.manager.pid_of(id).unwrap();
            let mut row = Value::Null;
            host.wait("an idle shell", |host| {
                row = row_of(host, id);
                row["kind"] == "idle-shell"
            });
            assert_eq!(row["id"], id);
            assert_eq!(row["processId"], shell);
            let process = row["process"].as_str().unwrap().to_lowercase();
            assert!(
                ["pwsh.exe", "powershell.exe"].contains(&process.as_str()),
                "{process}"
            );
            assert_eq!(row["agent"], Value::Null);
            assert_eq!(row.as_object().unwrap().len(), 6, "{row}");
            host.type_line(id, "ping -n 5 127.0.0.1");
            host.wait("ping in front", |host| {
                row = row_of(host, id);
                row["process"]
                    .as_str()
                    .is_some_and(|name| name.eq_ignore_ascii_case("ping.exe"))
            });
            assert_eq!(row["kind"], "busy");
            assert_ne!(row["processId"], shell);
            host.wait("the shell again", |host| {
                row_of(host, id)["kind"] == "idle-shell"
            });
        }
    }

    type ScriptedRows = Arc<Mutex<Result<Vec<Row>, String>>>;

    /// A table the test writes, read as the machine's would be.
    fn scripted(pause: Duration) -> (Host, ScriptedRows, Arc<AtomicUsize>) {
        let rows = Arc::new(Mutex::new(Ok(Vec::new())));
        let queries = Arc::new(AtomicUsize::new(0));
        let (read, counted) = (rows.clone(), queries.clone());
        let table = Table::with_source(PATIENCE, move || {
            move || {
                counted.fetch_add(1, Ordering::SeqCst);
                std::thread::sleep(pause);
                read.lock().unwrap().clone()
            }
        });
        (Host::new(&PtyManager::with_table(table)), rows, queries)
    }

    #[test]
    fn an_agent_row_carries_what_the_renderer_asked_for() {
        let (host, rows, _) = scripted(Duration::ZERO);
        let id = host.spawn("main", Value::Null);
        let shell = host.manager.pid_of(id).unwrap();
        let below = |name: &str| {
            Ok(vec![
                Row::new(shell, 0, 1, "pwsh.exe", "pwsh.exe -NoExit"),
                Row::new(7, shell, 2, name, name),
            ])
        };
        let ask = json!({
            "ids": [id],
            "agents": [{ "binary": "aider", "agent": "Aider" }],
            "waitForCwd": true,
        });
        let answered = || host.info(&ask).unwrap().unwrap()[0].to_string();
        *rows.lock().unwrap() = below(r"C:\x\codex.exe");
        let cwd = Value::from(host.manager.pane(id).unwrap().cwd());
        assert_eq!(
            answered(),
            format!(
                "{{\"id\":{id},\"processId\":7,\"cwd\":{cwd},\"process\":\"codex.exe\",\
                 \"kind\":\"agent\",\"agent\":\"codex\",\"codexSessionId\":null}}"
            )
        );
        *rows.lock().unwrap() = below("aider.exe");
        let row = host.info(&ask).unwrap().unwrap()[0].clone();
        assert_eq!(row["agent"], "Aider");
        assert!(row.get("codexSessionId").is_none());
    }

    #[test]
    fn a_failing_process_table_rejects_pty_info() {
        let (host, rows, _) = scripted(Duration::ZERO);
        let id = host.spawn("main", Value::Null);
        *rows.lock().unwrap() = Err("no service".into());
        assert_eq!(
            host.info(&json!({ "ids": [id] })),
            Err("Deck: the process table could not be read: no service".into())
        );
    }

    #[test]
    fn ten_polls_at_once_cost_at_most_two_readings() {
        let (host, rows, queries) = scripted(Duration::from_millis(300));
        let id = host.spawn("main", Value::Null);
        *rows.lock().unwrap() = Ok(vec![Row::new(1, 0, 0, "a.exe", "")]);
        let waiting: Vec<_> = (0..10)
            .map(|_| host.ask_info(&json!({ "ids": [id] })))
            .collect();
        for answered in waiting {
            answered.recv_timeout(PATIENCE).unwrap().unwrap();
        }
        let made = queries.load(Ordering::SeqCst);
        assert!((1..=2).contains(&made), "{made}");
    }

    /// Both arrive on the thread that orders calls: a slow table must not hold
    /// a keystroke.
    #[test]
    fn a_write_sent_after_a_slow_pty_info_is_answered_first() {
        let (host, rows, _) = scripted(Duration::from_secs(2));
        let id = host.spawn("main", Value::Null);
        *rows.lock().unwrap() = Ok(vec![Row::new(1, 0, 0, "a.exe", "")]);
        let (sender, answered) = mpsc::channel();
        let started = Instant::now();
        for (channel, payload) in [
            ("pty_info", json!({ "ids": [id] })),
            ("write_pty", json!({ "id": id, "data": "x" })),
        ] {
            let sender = sender.clone();
            let page: Arc<dyn Emit> = host.page.clone();
            route(
                &host.manager,
                page,
                "main",
                channel,
                &payload,
                Box::new(move |reply| {
                    let _ = sender.send((channel, reply.is_ok()));
                }),
            );
        }
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "{:?}",
            started.elapsed()
        );
        let next = || answered.recv_timeout(PATIENCE).unwrap();
        assert_eq!(next(), ("write_pty", true));
        assert_eq!(next(), ("pty_info", true));
        assert!(started.elapsed() >= Duration::from_secs(2));
    }

    /// Classification and the control caller check both walk down from
    /// `pid_of`, so it has to be the shell itself, whichever PowerShell the
    /// machine runs (one from the Store starts through an alias).
    #[test]
    fn a_panes_pid_is_the_pid_its_shell_prints() {
        for host in [Host::fresh(), Host::inbox()] {
            let id = host.spawn("main", Value::Null);
            host.ready(id);
            let printed = pid_printed_by(&host, id, "SHELL", "'SHELL={0}=' -f $PID");
            assert_eq!(host.manager.pid_of(id), Some(printed));
        }
    }

    #[test]
    fn killing_leaves_no_child() {
        let host = Host::fresh();
        let id = host.spawn("main", Value::Null);
        host.ready(id);
        let shell = host.manager.pid_of(id).unwrap();
        let child = grandchild(&host, id);
        assert!(alive(shell) && alive(child));
        assert_eq!(host.kill("main", id), Ok(None));
        host.exit_of(id);
        host.wait("the shell to die", |_| !alive(shell));
        host.wait("the grandchild to die", |_| !alive(child));
    }

    /// Ends a process a test left running on purpose.
    fn end(pid: u32) {
        // SAFETY: a handle opened here and closed here.
        unsafe {
            let handle = OpenProcess(PROCESS_TERMINATE, 0, pid);
            if !handle.is_null() {
                TerminateProcess(handle, 1);
                CloseHandle(handle);
            }
        }
    }

    /// Types `script`, which must print `<tag>=<pid>=`, and answers the pid.
    fn pid_printed_by(host: &Host, id: u64, tag: &str, script: &str) -> u32 {
        host.type_line(id, script);
        let mut pid = None;
        host.wait(tag, |host| {
            let output = host.output(id);
            pid = output
                .match_indices(&format!("{tag}="))
                .find_map(|(at, _)| {
                    let rest = &output[at + tag.len() + 1..];
                    rest[..rest.find('=')?].parse::<u32>().ok()
                });
            pid.is_some()
        });
        pid.unwrap()
    }

    /// `[Diagnostics.Process]::Start` without the shell: the child is a member
    /// of the pane's job (a `Start-Process` child is not) and has a console of
    /// its own, so closing the pane's console does not reach it.
    fn start_info(program: &str, arguments: &str) -> String {
        format!(
            "$i = [Diagnostics.ProcessStartInfo]::new('{program}', '{arguments}'); \
             $i.UseShellExecute = $false; $i.CreateNoWindow = $true; \
             $c = [Diagnostics.Process]::Start($i)"
        )
    }

    #[test]
    fn a_shell_that_exits_by_itself_leaves_what_it_started() {
        let host = Host::inbox();
        let id = host.spawn("main", Value::Null);
        host.ready(id);
        let child = pid_printed_by(
            &host,
            id,
            "KEPT",
            &format!(
                "{}; 'KEPT={{0}}=' -f $c.Id",
                start_info("ping.exe", "-n 60 127.0.0.1")
            ),
        );
        host.type_line(id, "exit");
        host.exit_of(id);
        std::thread::sleep(Duration::from_millis(500));
        let survived = alive(child);
        end(child);
        assert!(survived);
    }

    /// `taskkill /T` follows parent links, so it never reaches a process whose
    /// parent has already gone.
    #[test]
    fn killing_a_pane_spares_what_no_parent_link_reaches() {
        let host = Host::inbox();
        let id = host.spawn("main", Value::Null);
        host.ready(id);
        let orphan = pid_printed_by(
            &host,
            id,
            "ORPHAN",
            &format!(
                "{}; $c.WaitForExit(); 'ORPHAN={{0}}=' -f (Get-CimInstance Win32_Process \
                 -Filter \"ParentProcessId=$($c.Id) and Name='PING.EXE'\").ProcessId",
                start_info("cmd.exe", "/c start /b ping -n 60 127.0.0.1")
            ),
        );
        let shell = host.manager.pid_of(id).unwrap();
        host.manager.kill_all();
        host.wait("the shell", |_| !alive(shell));
        std::thread::sleep(Duration::from_millis(500));
        let survived = alive(orphan);
        end(orphan);
        assert!(survived);
    }

    #[test]
    fn closing_a_window_kills_its_panes_only() {
        let host = Host::fresh();
        let mine = host.spawn("main", Value::Null);
        let other = host.spawn("deck-1", Value::Null);
        let pids = (
            host.manager.pid_of(mine).unwrap(),
            host.manager.pid_of(other).unwrap(),
        );
        host.manager.close_window("deck-1");
        host.wait("the closed window's shell", |_| !alive(pids.1));
        assert!(alive(pids.0));
        host.manager.kill_all();
        host.wait("every shell", |_| !alive(pids.0));
    }

    #[test]
    fn a_window_closed_while_a_shell_is_starting_leaves_none() {
        let host = Host::fresh();
        let reply = host.start("main", &json!({ "cols": 80, "rows": 24, "cwd": null }));
        host.manager.close_window("main");
        let id = reply.recv_timeout(PATIENCE).unwrap().unwrap().unwrap();
        let id = id.as_u64().unwrap();
        host.exit_of(id);
        assert_eq!(host.manager.pid_of(id), None);
    }

    #[test]
    fn a_page_that_never_acknowledges_cannot_wedge_a_kill() {
        let host = Host::fresh();
        host.page.silent.store(true, Ordering::SeqCst);
        let id = host.spawn("main", Value::Null);
        host.ready(id);
        let shell = host.manager.pid_of(id).unwrap();
        host.type_line(id, "while ($true) { 'x' * 200 }");
        // Sending stops at the mark and not before, so wait for the mark
        // itself: on a busy machine the loop is slow to get there.
        host.wait("a backlog", |host| host.output(id).len() >= QUEUE_MAX_BYTES);
        std::thread::sleep(Duration::from_millis(300));
        let held = host.output(id).len();
        std::thread::sleep(Duration::from_secs(1));
        // Backpressure: without acknowledgements the output stops at the
        // high-water mark, well short of what the loop could print.
        assert_eq!(host.output(id).len(), held);
        assert!(held < 700 * 1024, "{held}");
        let started = Instant::now();
        host.manager.kill_all();
        host.exit_of(id);
        host.wait("the shell", |_| !alive(shell));
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn hostile_output_arrives_as_data() {
        let host = Host::fresh();
        let id = host.spawn("main", Value::Null);
        host.ready(id);
        host.type_line(
            id,
            "'H{0}' -f ('\"),alert(1)//</script>' + [char]0x2028 + [char]0x1EBF)",
        );
        host.wait("the hostile line", |host| {
            host.output(id)
                .contains("H\"),alert(1)//</script>\u{2028}\u{1ebf}")
        });
    }
}

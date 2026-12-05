//! PTY channels: `electron/pty/` and the pane commands of `electron/main.ts`.
//!
//! Every pane command is checked against the window that owns the pane before
//! it reaches the PTY, and none of them waits for a PTY: a spawn answers from
//! the pane's own thread, writes and resizes join its queue.

#[cfg(windows)]
mod conpty;
pub mod probe;
pub mod session;
pub mod shell;
pub mod stream;
#[cfg(windows)]
pub mod tree;
#[cfg(not(windows))]
mod unix;

/// The pseudoconsole and the processes on it.
#[cfg(windows)]
use conpty as console;
#[cfg(not(windows))]
use unix as console;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use serde_json::{json, Value};

use crate::dispatch::{Emit, Reply};
use crate::process::classify::{self, Matcher};
use crate::process::table::{Row, Table};
use session::{Input, Pane, Request};
use stream::{Flow, Limits};

/// Answers one call, from whichever thread has the answer.
pub type Respond = Box<dyn FnOnce(Reply) + Send>;

/// ConPTY stores both dimensions in signed 16-bit coordinates.
const MAX_DIMENSION: u64 = 32_767;

/// `Number.MAX_SAFE_INTEGER`.
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// How long quitting waits for kills already under way.
const REAP_LIMIT: Duration = Duration::from_secs(5);

type Reaping = Box<dyn FnOnce() + Send>;

/// The thread that ends process trees, so that no thread ordering calls does.
/// If it cannot be started, its work is done by whoever asked.
fn reaper() -> Sender<Reaping> {
    let (sender, jobs) = mpsc::channel::<Reaping>();
    let started = thread::Builder::new()
        .name("deck-pty-reap".into())
        .spawn(move || {
            for job in jobs {
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)).is_err() {
                    eprintln!("Deck: ending a pane failed in the host");
                }
            }
        });
    if let Err(error) = started {
        eprintln!("Deck: panes will be ended on the calling thread: {error}");
    }
    sender
}

/// Every live pane. Ids count from 1 and are never reused: a stale message
/// must not land on a new pane.
pub struct PtyManager {
    version: String,
    /// Run instead of the shell the machine would choose.
    shell: Option<PathBuf>,
    next_id: AtomicU64,
    panes: Mutex<BTreeMap<u64, Arc<Pane>>>,
    reaper: Sender<Reaping>,
    /// Where `pty_info` reads what runs in the panes.
    table: Table,
}

/// What of a pane `pty_info` carries to the table's thread.
struct Snapshot {
    id: u64,
    pid: u32,
    cwd: Option<String>,
}

/// The rows of `buildPtyInfo`. `rows` is `None` where this host cannot
/// classify, and every pane is then what `unknownInfo` of `info.ts` reports.
fn info_rows(panes: &[Snapshot], rows: Option<&[Row]>, matchers: &[Matcher]) -> Value {
    let described = panes.iter().map(|pane| {
        // No row at all is the same answer as a shell missing from the table.
        let found = classify::pane(rows.unwrap_or_default(), pane.pid, matchers);
        let mut row = json!({
            "id": pane.id,
            "processId": found.process_id,
            // `Win32_Process` has no working directory: the shell's own
            // report is the only one.
            "cwd": pane.cwd,
            "process": found.process,
            "kind": found.kind.name(),
            "agent": found.agent,
        });
        if found.agent.as_deref() == Some("codex") {
            // Which thread it runs is not known on Windows.
            row["codexSessionId"] = Value::Null;
        }
        row
    });
    Value::from(described.collect::<Vec<_>>())
}

/// A JavaScript number that is a positive safe integer.
fn positive_integer(value: Option<&Value>) -> Option<u64> {
    value
        .and_then(Value::as_f64)
        .filter(|n| n.fract() == 0.0 && *n >= 1.0 && *n <= MAX_SAFE_INTEGER)
        .map(|n| n as u64)
}

fn dimension(payload: &Value, field: &str, command: &str) -> Result<u16, String> {
    positive_integer(payload.get(field))
        .filter(|n| *n <= MAX_DIMENSION)
        .map(|n| n as u16)
        .ok_or_else(|| format!("Invalid {command} {field}."))
}

fn object<'a>(payload: &'a Value, command: &str) -> Result<&'a Value, String> {
    if payload.is_object() || payload.is_array() {
        Ok(payload)
    } else {
        Err(format!("Invalid {command} payload."))
    }
}

/// `validateSpawnOptions` of `spawn.ts`.
fn spawn_options(version: &str, payload: &Value) -> Result<Request, String> {
    let payload = object(payload, "spawn_shell")?;
    let cols = dimension(payload, "cols", "spawn_shell")?;
    let rows = dimension(payload, "rows", "spawn_shell")?;
    let cwd = match payload.get("cwd") {
        Some(Value::Null) => None,
        Some(Value::String(path)) => Some(path.clone()),
        _ => return Err("Invalid spawn_shell cwd.".into()),
    };
    Ok(Request {
        version: version.to_string(),
        cols,
        rows,
        cwd,
        shell: None,
    })
}

fn not_registered(id: Option<&Value>) -> String {
    let shown = match id {
        None => "undefined".to_string(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
    };
    format!("Pane #{shown} is not registered")
}

impl PtyManager {
    /// `version` is what a pane sees as `TERM_PROGRAM_VERSION`.
    pub fn new(version: String) -> Arc<Self> {
        Self::build(version, None, Table::system())
    }

    /// For a test that needs one particular shell.
    #[cfg(test)]
    fn with_shell(shell: PathBuf) -> Arc<Self> {
        Self::build("2.13.0".into(), Some(shell), Table::system())
    }

    /// For a test that says what the process table holds.
    #[cfg(test)]
    fn with_table(table: Table) -> Arc<Self> {
        Self::build("2.13.0".into(), None, table)
    }

    fn build(version: String, shell: Option<PathBuf>, table: Table) -> Arc<Self> {
        Arc::new(PtyManager {
            version,
            shell,
            next_id: AtomicU64::new(1),
            panes: Mutex::default(),
            reaper: reaper(),
            table,
        })
    }

    fn panes(&self) -> MutexGuard<'_, BTreeMap<u64, Arc<Pane>>> {
        self.panes.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn pane(&self, id: u64) -> Option<Arc<Pane>> {
        self.panes().get(&id).cloned()
    }

    fn forget(&self, id: u64) {
        self.panes().remove(&id);
    }

    /// The pane `payload.id` names, if `window` owns it
    /// (`coordinator.assertAccess`).
    fn owned(&self, window: &str, payload: &Value) -> Result<Arc<Pane>, String> {
        let id = payload.get("id");
        let pane = positive_integer(id)
            .and_then(|id| self.pane(id))
            .ok_or_else(|| not_registered(id))?;
        if pane.owner != window {
            return Err(format!(
                "Pane #{} belongs to window {}",
                pane.id, pane.owner
            ));
        }
        Ok(pane)
    }

    pub fn spawn(
        self: &Arc<Self>,
        emit: Arc<dyn Emit>,
        window: &str,
        payload: &Value,
        respond: Respond,
    ) {
        let mut request = match spawn_options(&self.version, payload) {
            Ok(request) => request,
            Err(message) => return respond(Err(message)),
        };
        request.shell = self.shell.clone();
        // Allocated before the spawn: the shell's environment carries it.
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (input, queued) = session::input_queue();
        let pane = Arc::new(Pane::new(id, window, input, Flow::new(Limits::default())));
        // Registered at once, so closing the window reaches a shell that is
        // still starting.
        self.panes().insert(id, pane.clone());
        session::start(self.clone(), pane, queued, request, emit, respond);
    }

    pub fn write(&self, window: &str, payload: &Value) -> Reply {
        let pane = self.owned(window, payload)?;
        let data = payload
            .get("data")
            .and_then(Value::as_str)
            .ok_or("Invalid write_pty data.")?;
        queue(&pane, Input::Write(data.as_bytes().to_vec()))
    }

    pub fn resize(&self, window: &str, payload: &Value) -> Reply {
        let payload = object(payload, "resize_pty")?;
        positive_integer(payload.get("id")).ok_or("Invalid resize_pty id.")?;
        let cols = dimension(payload, "cols", "resize_pty")?;
        let rows = dimension(payload, "rows", "resize_pty")?;
        let pane = self.owned(window, payload)?;
        queue(&pane, Input::Resize { cols, rows })
    }

    /// Answers once the pane's processes have been ended, from the reaper. A
    /// pane that is already gone is killed already: every window close asks for
    /// exactly that.
    pub fn kill(&self, window: &str, payload: &Value, respond: Respond) {
        let live = positive_integer(payload.get("id"))
            .and_then(|id| self.pane(id))
            .is_some();
        if !live {
            return respond(Ok(None));
        }
        match self.owned(window, payload) {
            Ok(pane) => self.reap(vec![pane], move || respond(Ok(None))),
            Err(message) => respond(Err(message)),
        }
    }

    /// Kill `panes` without waiting, then run `then`.
    fn reap(&self, panes: Vec<Arc<Pane>>, then: impl FnOnce() + Send + 'static) {
        for pane in &panes {
            pane.request_kill();
        }
        self.run_on_reaper(Box::new(move || {
            for pane in &panes {
                pane.end_processes();
            }
            then();
        }));
    }

    fn run_on_reaper(&self, job: Reaping) {
        if let Err(mpsc::SendError(job)) = self.reaper.send(job) {
            job();
        }
    }

    /// The live panes among `ids`, in the order asked.
    fn snapshots(&self, ids: &[Value]) -> Vec<Arc<Pane>> {
        ids.iter()
            .filter_map(|id| positive_integer(Some(id)))
            .filter_map(|id| self.pane(id))
            .filter(|pane| pane.pid().is_some())
            .collect()
    }

    pub fn cwds(&self, payload: &Value) -> Reply {
        let ids = payload
            .get("ids")
            .and_then(Value::as_array)
            .filter(|ids| ids.iter().all(|id| positive_integer(Some(id)).is_some()))
            .ok_or("pty_cwds requires an array of positive integer ids")?;
        let rows = self
            .snapshots(ids)
            .iter()
            .map(|pane| json!({ "id": pane.id, "cwd": pane.cwd() }))
            .collect::<Vec<_>>();
        Ok(Some(Value::from(rows)))
    }

    /// What runs in each pane (`ptyInfo` of `info.ts`). Answers at once for no
    /// live pane, otherwise from the table's thread; a reading that fails
    /// rejects, since all-`unknown` would not block a quit. `waitForCwd` of the
    /// payload has nothing to wait for here.
    pub fn info(&self, payload: &Value, respond: Respond) {
        let Some(ids) = payload.get("ids").and_then(Value::as_array) else {
            return respond(Err("pty_info requires an array of ids".into()));
        };
        let panes: Vec<Snapshot> = self
            .snapshots(ids)
            .iter()
            .filter_map(|pane| {
                Some(Snapshot {
                    id: pane.id,
                    pid: pane.pid()?,
                    cwd: pane.cwd(),
                })
            })
            .collect();
        // Only Windows has a process table here; elsewhere nothing is known.
        if panes.is_empty() || !cfg!(windows) {
            return respond(Ok(Some(info_rows(&panes, None, &[]))));
        }
        let matchers = classify::validate_matchers(payload.get("agents").unwrap_or(&Value::Null));
        self.table.after_now(move |reading| {
            respond(crate::guarded("pty_info", || {
                reading.map(|rows| Some(info_rows(&panes, Some(&rows), &matchers)))
            }));
        });
    }

    /// The page of `window` took `bytes` of a pane's output; zero says only
    /// that it knows the pane now.
    pub fn acknowledge(&self, window: &str, id: u64, bytes: usize) {
        if let Some(pane) = self.pane(id).filter(|pane| pane.owner == window) {
            pane.flow.ack(bytes);
        }
    }

    /// Kill what a window owned: it is gone, or shows a new document that
    /// knows none of it.
    pub fn close_window(&self, window: &str) {
        let owned: Vec<_> = self
            .panes()
            .values()
            .filter(|pane| pane.owner == window)
            .cloned()
            .collect();
        self.reap(owned, || {});
    }

    /// For quitting: every pane's processes are ended, and every job
    /// released, before this returns. The process may be gone right after.
    pub fn kill_all(&self) {
        let all: Vec<_> = self.panes().values().cloned().collect();
        for pane in all {
            pane.kill();
        }
        // A pane already forgotten may still be on the reaper.
        let (done, reaped) = mpsc::channel();
        self.run_on_reaper(Box::new(move || {
            let _ = done.send(());
        }));
        let _ = reaped.recv_timeout(REAP_LIMIT);
    }

    /// The pid of a pane's shell, the root of everything it runs.
    pub fn pid_of(&self, id: u64) -> Option<u32> {
        self.pane(id).and_then(|pane| pane.pid())
    }
}

fn queue(pane: &Pane, input: Input) -> Reply {
    pane.input
        .send(input)
        .map(|()| None)
        .map_err(|_| format!("Terminal session #{} not found", pane.id))
}

/// Which of `paths` are existing directories, positionally (`dirsExist`).
pub fn dirs_exist(payload: &Value) -> Reply {
    let paths = payload
        .get("paths")
        .and_then(Value::as_array)
        .ok_or("dirs_exist requires an array of paths")?;
    let found: Vec<bool> = paths
        .iter()
        .map(|path| {
            path.as_str()
                .is_some_and(|path| std::path::Path::new(path).is_dir())
        })
        .collect();
    Ok(Some(json!(found)))
}

/// The channels answered on the ordering thread itself, ahead of any store
/// write or dialog queued behind it.
pub fn is_pty_channel(channel: &str) -> bool {
    matches!(
        channel,
        "spawn_shell" | "write_pty" | "resize_pty" | "kill_pty" | "pty_cwds" | "pty_info"
    )
}

/// Answer one PTY channel. Never blocks.
pub fn route(
    manager: &Arc<PtyManager>,
    emit: Arc<dyn Emit>,
    window: &str,
    channel: &str,
    payload: &Value,
    respond: Respond,
) {
    let reply = match channel {
        "spawn_shell" => return manager.spawn(emit, window, payload, respond),
        "write_pty" => manager.write(window, payload),
        "resize_pty" => manager.resize(window, payload),
        "kill_pty" => return manager.kill(window, payload, respond),
        "pty_cwds" => manager.cwds(payload),
        "pty_info" => return manager.info(payload, respond),
        _ => Err(crate::dispatch::unported_channel(channel)),
    };
    respond(reply);
}

#[cfg(test)]
mod tests;

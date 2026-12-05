//! One pane: a shell in a PTY and the four threads that serve it.
//!
//! - the pane thread spawns the shell, then is the pane's one ordered writer,
//!   so nothing that types or resizes waits behind another channel;
//! - the reader drains the PTY into the pane's `Flow`;
//! - the watcher waits on the process, because output does not end when the
//!   shell does on Windows;
//! - the emitter sends every event of the pane, so `pty:output` always
//!   precedes `pty:exit`. Anything that could make it wait on a disk is given
//!   to a fifth, the cwd probe.
//!
//! Spawn and shutdown follow `native/src/terminal/session.rs` of the native
//! rewrite.

use std::io::{ErrorKind, Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;

use super::console::{self, Console, Process as Shell, Spawned, Tree};
use super::probe::CwdProbe;
use super::stream::{
    validate_cwd_candidates, Flow, ShellEvent, ShellIntegration, Step, Utf8Stream,
};
use super::{shell, PtyManager, Respond};
use crate::dispatch::Emit;

/// The least time between two `pty:output` of one pane: a program that writes
/// in small pieces would otherwise cost one script per piece. The first output
/// after a pause, a keystroke's echo, is not delayed.
const OUTPUT_PACE: Duration = Duration::from_millis(4);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub enum Input {
    Write(Vec<u8>),
    Resize { cols: u16, rows: u16 },
}

/// What the rest of the host holds of a pane.
pub struct Pane {
    pub id: u64,
    /// The window that asked for the pane; only it may act on it.
    pub owner: String,
    pub input: Sender<Input>,
    pub flow: Arc<Flow>,
    /// Asked for, perhaps before there was anything to kill.
    kill_requested: AtomicBool,
    /// Held while its processes are being ended, so quitting waits for that.
    tree: Mutex<Option<Tree>>,
    pid: AtomicU32,
    cwd: Mutex<Option<String>>,
}

impl Pane {
    pub fn new(id: u64, owner: &str, input: Sender<Input>, flow: Flow) -> Pane {
        Pane {
            id,
            owner: owner.to_string(),
            input,
            flow: Arc::new(flow),
            kill_requested: AtomicBool::new(false),
            tree: Mutex::default(),
            pid: AtomicU32::new(0),
            cwd: Mutex::new(None),
        }
    }

    /// The shell's pid once it has spawned.
    pub fn pid(&self) -> Option<u32> {
        Some(self.pid.load(Ordering::SeqCst)).filter(|pid| *pid != 0)
    }

    /// The last directory the shell reported that exists.
    pub fn cwd(&self) -> Option<String> {
        lock(&self.cwd).clone()
    }

    /// The first half of a kill, which never waits: the pane's output is no
    /// longer wanted and a shell not yet running will not be left to run.
    pub fn request_kill(&self) {
        self.kill_requested.store(true, Ordering::SeqCst);
        self.flow.close();
    }

    /// The second half: end the shell and what it started. Walks the process
    /// table, so it belongs off any thread that orders calls.
    pub fn end_processes(&self) {
        let mut tree = lock(&self.tree);
        if let Some(tree) = tree.take() {
            end(tree);
        }
    }

    /// Both halves, for a caller that must not return before the second.
    pub fn kill(&self) {
        self.request_kill();
        self.end_processes();
    }

    fn adopt(&self, tree: Tree) {
        let mut held = lock(&self.tree);
        if self.kill_requested.load(Ordering::SeqCst) {
            end(tree);
        } else {
            *held = Some(tree);
        }
    }

    /// The shell has exited by itself: whatever it left behind stays.
    fn release(&self) {
        if let Some(tree) = lock(&self.tree).take() {
            tree.release();
        }
    }
}

fn end(mut tree: Tree) {
    tree.terminate();
    tree.release();
}

pub struct Request {
    pub version: String,
    pub cols: u16,
    pub rows: u16,
    pub cwd: Option<String>,
    /// Run instead of the shell the machine would choose.
    pub shell: Option<PathBuf>,
}

type Master = Arc<Mutex<Option<Console>>>;

/// Start the pane thread: spawn, answer, then write until the pane is gone.
pub fn start(
    manager: Arc<PtyManager>,
    pane: Arc<Pane>,
    queued: Receiver<Input>,
    request: Request,
    emit: Arc<dyn Emit>,
    respond: Respond,
) {
    // The answer is shared with the failure path of the thread spawn itself.
    let respond = Arc::new(Mutex::new(Some(respond)));
    let answer = |respond: &Mutex<Option<Respond>>, reply| {
        if let Some(respond) = lock(respond).take() {
            respond(reply);
        }
    };
    let id = pane.id;
    let spawned = thread::Builder::new()
        .name(format!("deck-pty-{id}"))
        .spawn({
            let respond = respond.clone();
            let manager = manager.clone();
            move || match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                open(&manager, &pane, &request, emit)
            }))
            .unwrap_or_else(|_| {
                pane.kill();
                Err("Deck: channel \"spawn_shell\" failed in the host".into())
            }) {
                Ok((master, writer)) => {
                    answer(&respond, Ok(Some(json!(id))));
                    // The writer must not keep the pane, and so this queue,
                    // alive: the manager forgetting the pane ends the loop.
                    drop(pane);
                    write_until_closed(queued, &master, writer);
                }
                Err(message) => {
                    manager.forget(id);
                    answer(&respond, Err(message));
                }
            }
        });
    if let Err(error) = spawned {
        manager.forget(id);
        answer(
            &respond,
            Err(format!("Deck: could not start a pane: {error}")),
        );
    }
}

fn open(
    manager: &Arc<PtyManager>,
    pane: &Arc<Pane>,
    request: &Request,
    emit: Arc<dyn Emit>,
) -> Result<(Master, Box<dyn Write + Send>), String> {
    let mut command = shell::command(&request.version, pane.id, request.cwd.as_deref())?;
    if let Some(program) = &request.shell {
        command.program = program.clone();
    }
    let failed = |error: &dyn std::fmt::Display| format!("Deck: could not start a shell: {error}");
    let Spawned {
        reader,
        writer,
        console,
        process,
        tree,
    } = console::spawn(&command, request.cols, request.rows).map_err(|e| failed(&e))?;
    pane.adopt(tree);
    pane.pid.store(process.pid(), Ordering::SeqCst);
    let master: Master = Arc::new(Mutex::new(Some(console)));

    let threads = || -> std::io::Result<()> {
        let flow = pane.flow.clone();
        thread::Builder::new()
            .name(format!("deck-pty-{}-read", pane.id))
            .spawn(move || read_to_end(reader, &flow))?;
        let watched = pane.clone();
        let closing = master.clone();
        thread::Builder::new()
            .name(format!("deck-pty-{}-wait", pane.id))
            .spawn(move || watch(process, &watched, &closing))?;
        let emitting = pane.clone();
        let manager = manager.clone();
        thread::Builder::new()
            .name(format!("deck-pty-{}-emit", pane.id))
            .spawn(move || emit_until_exit(&manager, &emitting, emit.as_ref()))?;
        Ok(())
    };
    if let Err(error) = threads() {
        pane.kill();
        return Err(failed(&error));
    }
    Ok((master, writer))
}

fn write_until_closed(queued: Receiver<Input>, master: &Master, mut writer: Box<dyn Write + Send>) {
    for input in queued {
        let result = match input {
            Input::Write(bytes) => writer
                .write_all(&bytes)
                .and_then(|()| writer.flush())
                .map_err(|e| e.to_string()),
            Input::Resize { cols, rows } => match lock(master).as_ref() {
                Some(console) => console.resize(cols, rows).map_err(|e| e.to_string()),
                None => Ok(()),
            },
        };
        // A shell that has just exited refuses both; its exit is on the way.
        if let Err(error) = result {
            eprintln!("Deck: a pane refused input: {error}");
        }
    }
}

/// Ends at end of output. A killed pane's `Flow` discards without blocking, so
/// closing the pseudoconsole, which waits for its output to drain, can finish.
fn read_to_end(mut reader: Box<dyn Read + Send>, flow: &Flow) {
    let mut buffer = [0; 8192];
    loop {
        let count = match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => count,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        flow.push(buffer[..count].to_vec());
    }
    flow.end_of_output();
}

fn watch(mut process: Shell, pane: &Pane, master: &Master) {
    let code = process.wait();
    pane.flow.exited(code);
    pane.release();
    // Closing the pseudoconsole flushes what is left and ends the output. It
    // blocks until that is read, so no lock is held across it.
    let closing = lock(master).take();
    drop(closing);
}

/// The thread that checks what a pane's shell says its directory is. It holds
/// the pane weakly: a probe stuck on a dead share must not keep it alive.
fn probe_for(pane: &Arc<Pane>) -> Option<CwdProbe> {
    let weak = Arc::downgrade(pane);
    CwdProbe::start(
        format!("deck-pty-{}-cwd", pane.id),
        validate_cwd_candidates,
        move |cwd| {
            if let Some(pane) = weak.upgrade() {
                *lock(&pane.cwd) = Some(cwd);
            }
        },
    )
    .inspect_err(|error| eprintln!("Deck: a pane cannot follow its directory: {error}"))
    .ok()
}

fn emit_until_exit(manager: &PtyManager, pane: &Arc<Pane>, emit: &dyn Emit) {
    let mut decoder = Utf8Stream::default();
    let mut integration = ShellIntegration::default();
    let id = pane.id;
    let send = |data: String, bytes: usize| {
        if !emit.emit_output(&pane.owner, &json!({ "id": id, "data": data }), bytes) {
            // No window to acknowledge it.
            pane.flow.ack(bytes);
        }
    };
    let mut sent_at: Option<Instant> = None;
    let mut probe: Option<CwdProbe> = None;
    loop {
        if let Some(at) = sent_at {
            thread::sleep(OUTPUT_PACE.saturating_sub(at.elapsed()));
        }
        match pane.flow.next() {
            Step::Output(bytes) => {
                let text = decoder.decode(&bytes);
                if text.is_empty() {
                    pane.flow.ack(bytes.len());
                    continue;
                }
                let mut directories = Vec::new();
                for event in integration.parse(&text) {
                    match event {
                        // In step with the batch it arrived in, and ahead of
                        // it, as `consumeShellIntegration` orders them.
                        ShellEvent::PromptReady => {
                            emit.emit_to(&pane.owner, "pty:prompt-ready", &json!({ "id": id }));
                        }
                        ShellEvent::CurrentDirectory(path) => directories.push(path),
                    }
                }
                if !directories.is_empty() {
                    if probe.is_none() {
                        probe = probe_for(pane);
                    }
                    if let Some(probe) = &probe {
                        probe.submit(directories);
                    }
                }
                send(text, bytes.len());
                sent_at = Some(Instant::now());
            }
            Step::Exit(code) => {
                let tail = decoder.flush();
                if !tail.is_empty() {
                    send(tail, 0);
                }
                // Flush, forget, announce: `handleExit` of `manager.ts`.
                manager.forget(id);
                let payload = match code {
                    Some(code) => json!({ "id": id, "exitCode": code }),
                    None => json!({ "id": id }),
                };
                emit.emit_to(&pane.owner, "pty:exit", &payload);
                return;
            }
        }
    }
}

/// A channel for a new pane's input.
pub fn input_queue() -> (Sender<Input>, Receiver<Input>) {
    mpsc::channel()
}

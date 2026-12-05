//! A shell in a PTY, feeding an [`Engine`].

use std::io::{ErrorKind, Read};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use anyhow::{anyhow, Result};
use portable_pty::{native_pty_system, Child, ChildKiller, CommandBuilder, MasterPty, PtySize};

use super::input::{input_queue, InputSender};
use super::Engine;

pub const SCROLLBACK_LINES: usize = 10_000;

/// Replies the program has not read yet; more than any honest query needs.
const REPLY_BUDGET: usize = 64 * 1024;

/// How long a shell has to die when asked before it is forced to.
const KILL_GRACE: Duration = Duration::from_millis(500);

/// ConPTY stores both dimensions in signed 16-bit coordinates.
const MAX_DIMENSION: u16 = i16::MAX as u16;

/// How long dropping a session waits for the shell to die, and again for the
/// PTY to close, before leaving the rest to the background threads.
const SHUTDOWN_LIMIT: Duration = Duration::from_secs(2);

/// Variables that name the agent Deck itself may have been started from. A pane
/// that inherited them would look like a nested agent.
const INHERITED_AGENT_MARKS: [&str; 5] = [
    "DECK_AGENT_ID",
    "DECK_AGENT_NESTED",
    "DECK_AGENT_PID",
    "CLAUDECODE",
    "CLAUDE_PID",
];

type Wake = Arc<Mutex<Box<dyn Fn() + Send>>>;

pub struct Session {
    engine: Arc<Mutex<Engine>>,
    /// Feeds the writer thread, so that no caller ever blocks on a full pipe.
    input: InputSender,
    /// Present until the session is dropped.
    master: Option<Box<dyn MasterPty + Send>>,
    killer: Box<dyn ChildKiller + Send + Sync>,
    #[cfg(unix)]
    shell_pid: Option<u32>,
    size: (u16, u16),
    /// The last size the PTY refused, not retried until another is asked for.
    refused_size: Option<(u16, u16)>,
    exited: Arc<AtomicBool>,
    closing: Arc<AtomicBool>,
    reaped: mpsc::Receiver<()>,
}

fn pty_size((rows, cols): (u16, u16)) -> PtySize {
    PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    }
}

/// The emulator's minimum is also the PTY's, so the two never disagree.
fn clamp_size(rows: u16, cols: u16) -> (u16, u16) {
    (rows.clamp(1, MAX_DIMENSION), cols.clamp(2, MAX_DIMENSION))
}

fn lock<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Session {
    /// Starts the user's shell. `wake` is called from a background thread
    /// whenever the screen may have changed or the shell has exited.
    pub fn spawn(rows: u16, cols: u16, wake: impl Fn() + Send + 'static) -> Result<Session> {
        let size = clamp_size(rows, cols);
        let command = shell_command()?;
        let pair = native_pty_system().openpty(pty_size(size))?;
        let mut reader = pair.master.try_clone_reader()?;
        let writer = pair.master.take_writer()?;

        let engine = Arc::new(Mutex::new(Engine::new(size.0, size.1, SCROLLBACK_LINES)));
        let wake: Wake = Arc::new(Mutex::new(Box::new(wake)));
        let exited = Arc::new(AtomicBool::new(false));
        let closing = Arc::new(AtomicBool::new(false));
        let (input, queued) = input_queue(REPLY_BUDGET);

        thread::Builder::new()
            .name("terminal-input".into())
            .spawn(move || queued.write_to(writer))?;

        // This thread ends when the PTY reports EOF or an error, which takes
        // every process holding the slave side to be gone; it and the writer,
        // whose queue it keeps open, then close their copies of the master.
        // Dropping the session kills the shell, but on Unix a process that
        // outlives it and kept the terminal (a daemon, a job ignoring `SIGHUP`)
        // leaves both threads parked until it exits. They are detached and hold
        // up nothing.
        thread::Builder::new()
            .name("terminal-output".into())
            .spawn({
                let engine = engine.clone();
                let wake = wake.clone();
                let closing = closing.clone();
                let replies_to = input.clone();
                move || {
                    let mut buffer = [0; 8192];
                    loop {
                        let count = match reader.read(&mut buffer) {
                            Ok(0) => break,
                            Ok(count) => count,
                            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                            Err(_) => break,
                        };
                        // Closing the PTY can block until its output is drained, so
                        // keep reading but touch nothing.
                        if closing.load(Ordering::SeqCst) {
                            continue;
                        }
                        let replies = {
                            let mut engine = lock(&engine);
                            engine.feed(&buffer[..count]);
                            engine.take_replies()
                        };
                        // ConPTY opens with a cursor position query and shows
                        // nothing until it is answered.
                        if !replies.is_empty() {
                            replies_to.reply(replies);
                        }
                        lock(&wake)();
                    }
                }
            })?;

        // Output does not end when the shell does on Windows, so exit is
        // watched on the process itself. The watcher starts first: if it cannot,
        // there is no shell yet to leak.
        let (child_sender, child_receiver) = mpsc::channel::<Box<dyn Child + Send + Sync>>();
        let (reaped_sender, reaped) = mpsc::channel();
        thread::Builder::new().name("terminal-exit".into()).spawn({
            let exited = exited.clone();
            let closing = closing.clone();
            move || {
                let Ok(mut child) = child_receiver.recv() else {
                    return;
                };
                let _ = child.wait();
                exited.store(true, Ordering::SeqCst);
                let _ = reaped_sender.send(());
                if !closing.load(Ordering::SeqCst) {
                    lock(&wake)();
                }
            }
        })?;

        let child = pair.slave.spawn_command(command)?;
        drop(pair.slave);
        let killer = child.clone_killer();
        #[cfg(unix)]
        let shell_pid = child.process_id();
        if let Err(mpsc::SendError(mut child)) = child_sender.send(child) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(anyhow!("The terminal could not watch its shell"));
        }

        Ok(Session {
            engine,
            input,
            master: Some(pair.master),
            killer,
            #[cfg(unix)]
            shell_pid,
            size,
            refused_size: None,
            exited,
            closing,
            reaped,
        })
    }

    /// Queues input for the shell.
    pub fn send(&self, bytes: &[u8]) -> Result<()> {
        if self.input.send(bytes.to_vec()) {
            Ok(())
        } else {
            Err(anyhow!("The terminal no longer accepts input"))
        }
    }

    /// Resizes the screen and the PTY. Cheap when the size has not changed.
    pub fn resize(&mut self, rows: u16, cols: u16) -> Result<()> {
        let master = self.master.as_deref();
        let engine = &self.engine;
        // The engine lock is not held across the PTY call: the reader needs it
        // to keep draining output.
        apply_resize(
            clamp_size(rows, cols),
            &mut self.size,
            &mut self.refused_size,
            |size| match master {
                Some(master) => master.resize(pty_size(size)),
                None => Ok(()),
            },
            |size| lock(engine).resize(size.0, size.1),
        )
    }

    /// The screen. Output stalls while the guard is held, so keep it briefly.
    pub fn engine(&self) -> MutexGuard<'_, Engine> {
        let mut engine = lock(&self.engine);
        engine.flush_expired_sync();
        let replies = engine.take_replies();
        if !replies.is_empty() {
            self.input.reply(replies);
        }
        engine
    }

    pub fn has_exited(&self) -> bool {
        self.exited.load(Ordering::SeqCst)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.closing.store(true, Ordering::SeqCst);
        if !self.has_exited() {
            #[cfg(unix)]
            let hard = {
                let shell = self.shell_pid;
                let master = self.master.as_deref();
                move || kill_groups(shell, master.and_then(|pty| pty.process_group_leader()))
            };
            // Windows terminates outright; there is nothing harder to try.
            #[cfg(not(unix))]
            let hard = || {};
            let killer = &mut self.killer;
            stop(
                || {
                    let _ = killer.kill();
                },
                hard,
                &self.reaped,
                KILL_GRACE,
                SHUTDOWN_LIMIT - KILL_GRACE,
            );
        }
        let Some(master) = self.master.take() else {
            return;
        };
        // `ClosePseudoConsole` can block, and the reader may be inside `wake`
        // waiting on something this thread holds, so close from another thread.
        let (closed, done) = mpsc::channel();
        let closer = thread::Builder::new()
            .name("terminal-close".into())
            .spawn(move || {
                drop(master);
                let _ = closed.send(());
            });
        if closer.is_ok() {
            let _ = done.recv_timeout(SHUTDOWN_LIMIT);
        }
    }
}

fn shell_command() -> Result<CommandBuilder> {
    #[cfg(windows)]
    let mut command = {
        let path = find_powershell(|name| std::env::var_os(name), |path| path.is_file())
            .ok_or_else(|| {
                anyhow!("No PowerShell found. Install PowerShell 7 or enable Windows PowerShell.")
            })?;
        let mut command = CommandBuilder::new(path);
        command.arg("-NoLogo");
        command
    };
    #[cfg(not(windows))]
    let mut command = {
        let shell = std::env::var_os("SHELL").unwrap_or_else(|| "/bin/sh".into());
        let mut command = CommandBuilder::new(shell);
        command.arg("-l");
        command
    };
    command.env("TERM", "xterm-256color");
    command.env("COLORTERM", "truecolor");
    command.env("TERM_PROGRAM", "SpaceVibeDeck");
    command.env("TERM_PROGRAM_VERSION", env!("CARGO_PKG_VERSION"));
    for name in INHERITED_AGENT_MARKS {
        command.env_remove(name);
    }
    Ok(command)
}

/// `pwsh.exe`, else `powershell.exe`, from `PATH` or its usual install folder.
#[cfg(windows)]
fn find_powershell(
    var: impl Fn(&str) -> Option<std::ffi::OsString>,
    is_file: impl Fn(&std::path::Path) -> bool,
) -> Option<std::path::PathBuf> {
    use std::path::PathBuf;

    let search_path = var("PATH").unwrap_or_default();
    [
        ("pwsh.exe", "ProgramFiles", r"PowerShell\7"),
        (
            "powershell.exe",
            "SystemRoot",
            r"System32\WindowsPowerShell\v1.0",
        ),
    ]
    .into_iter()
    .find_map(|(name, root, folder)| {
        let installed = var(root).map(|root| PathBuf::from(root).join(folder));
        std::env::split_paths(&search_path)
            .chain(installed)
            .map(|directory| directory.join(name))
            .find(|path| path.is_absolute() && is_file(path))
    })
}

type Size = (u16, u16);

/// Resizes the PTY, then the engine only if the PTY took the size, so the two
/// never disagree. A size the PTY refused is reported once and not tried
/// again until a different size is asked for, since the view asks every frame.
fn apply_resize(
    size: Size,
    current: &mut Size,
    refused: &mut Option<Size>,
    pty: impl FnOnce(Size) -> Result<()>,
    engine: impl FnOnce(Size),
) -> Result<()> {
    if size == *current || *refused == Some(size) {
        return Ok(());
    }
    if let Err(error) = pty(size) {
        *refused = Some(size);
        return Err(error);
    }
    engine(size);
    *current = size;
    *refused = None;
    Ok(())
}

#[cfg(test)]
mod resize_tests {
    use std::cell::RefCell;

    use anyhow::anyhow;

    use super::{apply_resize, Size};

    struct Pane {
        current: Size,
        refused: Option<Size>,
        pty_calls: RefCell<Vec<Size>>,
        engine: RefCell<Size>,
    }

    impl Pane {
        fn new() -> Pane {
            Pane {
                current: (24, 80),
                refused: None,
                pty_calls: RefCell::new(Vec::new()),
                engine: RefCell::new((24, 80)),
            }
        }

        fn resize(&mut self, size: Size, pty_accepts: bool) -> bool {
            let pty_calls = &self.pty_calls;
            let engine = &self.engine;
            apply_resize(
                size,
                &mut self.current,
                &mut self.refused,
                |size| {
                    pty_calls.borrow_mut().push(size);
                    if pty_accepts {
                        Ok(())
                    } else {
                        Err(anyhow!("refused"))
                    }
                },
                |size| *engine.borrow_mut() = size,
            )
            .is_ok()
        }
    }

    #[test]
    fn an_accepted_size_reaches_the_engine_once() {
        let mut pane = Pane::new();
        assert!(pane.resize((30, 100), true));
        assert!(pane.resize((30, 100), true));
        assert_eq!(*pane.pty_calls.borrow(), [(30, 100)]);
        assert_eq!(*pane.engine.borrow(), (30, 100));
    }

    #[test]
    fn a_refused_size_leaves_the_engine_alone_and_is_not_retried() {
        let mut pane = Pane::new();
        assert!(!pane.resize((30, 100), false));
        assert_eq!(*pane.engine.borrow(), (24, 80));
        // The next frames ask for the same size: no new attempt, no new error.
        assert!(pane.resize((30, 100), false));
        assert_eq!(pane.pty_calls.borrow().len(), 1);
        // Another size is tried again, and success clears the refusal.
        assert!(pane.resize((31, 100), true));
        assert_eq!(*pane.engine.borrow(), (31, 100));
        assert!(pane.resize((30, 100), true));
        assert_eq!(*pane.engine.borrow(), (30, 100));
    }
}

/// Asks the shell to die, forces it if it is not reaped within `grace`, then
/// waits at most `limit` more.
fn stop(
    soft: impl FnOnce(),
    hard: impl FnOnce(),
    reaped: &mpsc::Receiver<()>,
    grace: Duration,
    limit: Duration,
) {
    soft();
    if reaped.recv_timeout(grace).is_err() {
        hard();
        let _ = reaped.recv_timeout(limit);
    }
}

/// `SIGKILL` for the shell's process group and the foreground job's. The PTY
/// layer calls `setsid` before exec, so the shell's pid is its group id. Its own
/// killer only sends `SIGHUP`, which a program may ignore. `kill(1)` saves a
/// dependency on `libc` for one call.
#[cfg(unix)]
fn kill_groups(shell: Option<u32>, foreground: Option<i32>) {
    let shell = shell.and_then(|pid| i32::try_from(pid).ok());
    // Group 1 and below would signal far more than this pane.
    for group in [shell, foreground]
        .into_iter()
        .flatten()
        .filter(|id| *id > 1)
    {
        let _ = std::process::Command::new("kill")
            .args(["-s", "KILL", "--", &format!("-{group}")])
            .status();
    }
}

#[cfg(test)]
mod stop_tests {
    use std::cell::RefCell;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use super::stop;

    #[test]
    fn a_shell_that_dies_politely_is_not_forced() {
        let (died, reaped) = mpsc::channel();
        let mut forced = false;
        stop(
            || died.send(()).unwrap(),
            || forced = true,
            &reaped,
            Duration::from_secs(5),
            Duration::from_secs(5),
        );
        assert!(!forced);
    }

    #[test]
    fn a_shell_that_ignores_the_request_is_forced_and_reaped() {
        let (died, reaped) = mpsc::channel();
        let calls = RefCell::new(Vec::new());
        let started = Instant::now();
        stop(
            || calls.borrow_mut().push("soft"),
            || {
                calls.borrow_mut().push("hard");
                died.send(()).unwrap();
            },
            &reaped,
            Duration::from_millis(100),
            Duration::from_secs(5),
        );
        assert_eq!(*calls.borrow(), ["soft", "hard"]);
        assert!(started.elapsed() >= Duration::from_millis(100));
        assert!(started.elapsed() < Duration::from_secs(4));
        assert!(reaped.try_recv().is_err(), "the reap was waited for");
    }

    #[test]
    fn an_unkillable_shell_does_not_hang_the_caller() {
        let (_never, reaped) = mpsc::channel();
        let mut forced = false;
        let started = Instant::now();
        stop(
            || {},
            || forced = true,
            &reaped,
            Duration::from_millis(50),
            Duration::from_millis(100),
        );
        assert!(forced);
        assert!(started.elapsed() >= Duration::from_millis(150));
        assert!(started.elapsed() < Duration::from_secs(4));
    }
}

#[cfg(all(test, windows))]
mod tests {
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};

    use super::find_powershell;

    fn find(installed: &[&str]) -> Option<PathBuf> {
        let var = |name: &str| {
            let value = match name {
                "PATH" => r"relative;C:\tools",
                "ProgramFiles" => r"C:\Program Files",
                "SystemRoot" => r"C:\Windows",
                _ => return None,
            };
            Some(OsString::from(value))
        };
        find_powershell(var, |path: &Path| {
            installed.iter().any(|file| path == Path::new(file))
        })
    }

    const INBOX: &str = r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe";

    #[test]
    fn pwsh_wins_over_windows_powershell() {
        let pwsh = r"C:\Program Files\PowerShell\7\pwsh.exe";
        assert_eq!(find(&[r"C:\tools\powershell.exe", pwsh]), Some(pwsh.into()));
        assert_eq!(
            find(&[r"C:\tools\pwsh.exe", pwsh]),
            Some(r"C:\tools\pwsh.exe".into())
        );
    }

    #[test]
    fn windows_powershell_is_the_fallback() {
        assert_eq!(find(&[INBOX]), Some(INBOX.into()));
    }

    #[test]
    fn nothing_else_is_ever_chosen() {
        assert_eq!(find(&[r"C:\tools\cmd.exe", r"relative\pwsh.exe"]), None);
    }
}

//! A shell in a PTY, feeding an [`Engine`].

use std::io::{ErrorKind, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use anyhow::{anyhow, Result};
use portable_pty::{native_pty_system, ChildKiller, CommandBuilder, MasterPty, PtySize};

use super::Engine;

pub const SCROLLBACK_LINES: usize = 10_000;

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
    input: mpsc::Sender<Vec<u8>>,
    /// Present until the session is dropped.
    master: Option<Box<dyn MasterPty + Send>>,
    killer: Box<dyn ChildKiller + Send + Sync>,
    size: (u16, u16),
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
        let mut writer = pair.master.take_writer()?;

        let engine = Arc::new(Mutex::new(Engine::new(size.0, size.1, SCROLLBACK_LINES)));
        let wake: Wake = Arc::new(Mutex::new(Box::new(wake)));
        let exited = Arc::new(AtomicBool::new(false));
        let closing = Arc::new(AtomicBool::new(false));
        let (input, queued) = mpsc::channel::<Vec<u8>>();

        thread::Builder::new()
            .name("terminal-input".into())
            .spawn(move || {
                for bytes in queued {
                    if writer
                        .write_all(&bytes)
                        .and_then(|()| writer.flush())
                        .is_err()
                    {
                        break;
                    }
                }
            })?;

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
                            let _ = replies_to.send(replies);
                        }
                        lock(&wake)();
                    }
                }
            })?;

        let mut child = pair.slave.spawn_command(command)?;
        drop(pair.slave);
        let killer = child.clone_killer();

        // Output does not end when the shell does on Windows, so exit is
        // watched on the process itself.
        let (reaped_sender, reaped) = mpsc::channel();
        thread::Builder::new().name("terminal-exit".into()).spawn({
            let exited = exited.clone();
            let closing = closing.clone();
            move || {
                let _ = child.wait();
                exited.store(true, Ordering::SeqCst);
                let _ = reaped_sender.send(());
                if !closing.load(Ordering::SeqCst) {
                    lock(&wake)();
                }
            }
        })?;

        Ok(Session {
            engine,
            input,
            master: Some(pair.master),
            killer,
            size,
            exited,
            closing,
            reaped,
        })
    }

    /// Queues input for the shell.
    pub fn send(&self, bytes: &[u8]) -> Result<()> {
        self.input
            .send(bytes.to_vec())
            .map_err(|_| anyhow!("The terminal no longer accepts input"))
    }

    /// Resizes the screen and the PTY. Cheap when the size has not changed.
    pub fn resize(&mut self, rows: u16, cols: u16) -> Result<()> {
        let size = clamp_size(rows, cols);
        if size == self.size {
            return Ok(());
        }
        // The engine lock is released before the PTY call: the reader needs it
        // to keep draining output.
        lock(&self.engine).resize(size.0, size.1);
        if let Some(master) = &self.master {
            master.resize(pty_size(size))?;
        }
        self.size = size;
        Ok(())
    }

    /// The screen. Output stalls while the guard is held, so keep it briefly.
    pub fn engine(&self) -> MutexGuard<'_, Engine> {
        let mut engine = lock(&self.engine);
        engine.flush_expired_sync();
        let replies = engine.take_replies();
        if !replies.is_empty() {
            let _ = self.input.send(replies);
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
            let _ = self.killer.kill();
            let _ = self.reaped.recv_timeout(SHUTDOWN_LIMIT);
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

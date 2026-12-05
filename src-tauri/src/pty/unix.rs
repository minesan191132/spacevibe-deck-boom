//! The Unix PTY through `portable-pty`, with the interface of `conpty.rs`.
//! Not yet exercised: the macOS host comes later.

use std::io::{Error, Read, Result, Write};

use portable_pty::{native_pty_system, ChildKiller, CommandBuilder, MasterPty, PtySize};

use super::shell::ShellCommand;

pub struct Spawned {
    pub reader: Box<dyn Read + Send>,
    pub writer: Box<dyn Write + Send>,
    pub console: Console,
    pub process: Process,
    pub tree: Tree,
}

fn size(cols: u16, rows: u16) -> PtySize {
    PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    }
}

fn failed(error: impl std::fmt::Display) -> Error {
    Error::other(error.to_string())
}

pub struct Console(Box<dyn MasterPty + Send>);

impl Console {
    pub fn resize(&self, cols: u16, rows: u16) -> Result<()> {
        self.0.resize(size(cols, rows)).map_err(failed)
    }
}

pub struct Process(Box<dyn portable_pty::Child + Send + Sync>);

impl Process {
    pub fn pid(&self) -> u32 {
        self.0.process_id().unwrap_or(0)
    }

    pub fn wait(&mut self) -> Option<u32> {
        self.0.wait().ok().map(|status| status.exit_code())
    }
}

/// The PTY's own killer is all there is until process groups arrive.
pub struct Tree(Box<dyn ChildKiller + Send + Sync>);

impl Tree {
    pub fn terminate(&mut self) {
        let _ = self.0.kill();
    }

    pub fn release(self) {}
}

pub fn spawn(command: &ShellCommand, cols: u16, rows: u16) -> Result<Spawned> {
    let mut builder = CommandBuilder::new(&command.program);
    builder.args(&command.args);
    builder.cwd(&command.cwd);
    builder.env_clear();
    for (name, value) in &command.env {
        builder.env(name, value);
    }
    let pair = native_pty_system()
        .openpty(size(cols, rows))
        .map_err(failed)?;
    let reader = pair.master.try_clone_reader().map_err(failed)?;
    let writer = pair.master.take_writer().map_err(failed)?;
    let child = pair.slave.spawn_command(builder).map_err(failed)?;
    drop(pair.slave);
    let tree = Tree(child.clone_killer());
    Ok(Spawned {
        reader,
        writer,
        console: Console(pair.master),
        process: Process(child),
        tree,
    })
}
